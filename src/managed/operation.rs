//! Durable record of the lifecycle operation that holds a managed AVD's lock.
//!
//! The per-AVD lock stays the only authority: a record says which operation holds the lock
//! only while the lock is held, and is history otherwise. It never authorizes reservation
//! reuse or proves an emulator stopped.

use super::{avd_lock_id, lock_avd, Layout};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Operation {
    Start,
    Stop,
    /// Stop and start under one hold of the AVD lock.
    Restart,
    Reset,
    Clear,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Outcome {
    Running,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub schema_version: u32,
    pub avd: String,
    pub operation: Operation,
    pub pid: u32,
    pub started_unix: u64,
    pub finished_unix: Option<u64>,
    pub outcome: Outcome,
    pub error: Option<String>,
}

/// Holds the AVD lock for one operation and records how it ended. Dropping it without
/// `finish` (panic, kill) leaves the record `running`, which readers report as interrupted.
pub(crate) struct Guard {
    _lock: fs::File,
    path: PathBuf,
    record: Record,
}

/// Takes the AVD lock, then records the operation. Failing to record aborts before any
/// lifecycle action.
pub(crate) fn begin(layout: &Layout, name: &str, operation: Operation) -> io::Result<Guard> {
    record(layout, name, operation, lock_avd(layout, name)?)
}

/// One operation per AVD. Every lock is taken before any record is written, so a busy AVD
/// leaves no record behind for the others.
pub(crate) fn begin_all(
    layout: &Layout,
    names: &[&str],
    operation: Operation,
) -> io::Result<Vec<Guard>> {
    let locks = names
        .iter()
        .map(|name| lock_avd(layout, name))
        .collect::<io::Result<Vec<_>>>()?;
    let mut guards = Vec::new();
    for (name, lock) in names.iter().zip(locks) {
        match record(layout, name, operation, lock) {
            Ok(guard) => guards.push(guard),
            Err(error) => {
                for guard in guards {
                    let _ =
                        guard.finish::<()>(Err(io::Error::new(error.kind(), error.to_string())));
                }
                return Err(error);
            }
        }
    }
    Ok(guards)
}

fn record(layout: &Layout, name: &str, operation: Operation, lock: fs::File) -> io::Result<Guard> {
    let path = record_path(layout, name);
    let record = Record {
        schema_version: 1,
        avd: name.to_owned(),
        operation,
        pid: std::process::id(),
        started_unix: now(),
        finished_unix: None,
        outcome: Outcome::Running,
        error: None,
    };
    write(&path, &record)?;
    Ok(Guard {
        _lock: lock,
        path,
        record,
    })
}

impl Guard {
    /// Records the result, then releases the lock. A failed write leaves the record
    /// `running`, so readers report the operation as interrupted rather than succeeded.
    pub fn finish<T>(mut self, result: io::Result<T>) -> io::Result<T> {
        self.record.finished_unix = Some(now());
        match &result {
            Ok(_) => self.record.outcome = Outcome::Succeeded,
            Err(error) => {
                self.record.outcome = Outcome::Failed;
                self.record.error = Some(error.to_string());
            }
        }
        let _ = write(&self.path, &self.record);
        result
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub(crate) enum ActiveOperation {
    /// The lock holder recorded this operation.
    Recorded {
        operation: Operation,
        pid: u32,
        started_unix: u64,
    },
    /// The lock is held but the record is missing, unreadable or from an earlier holder.
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct LastOperation {
    pub operation: Operation,
    /// `succeeded`, `failed`, or `interrupted` (lock released while still `running`).
    pub result: &'static str,
    pub finished_unix: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub(crate) struct View {
    pub active: Option<ActiveOperation>,
    pub last: Option<LastOperation>,
}

/// Reads without creating anything. A lock that cannot be probed counts as held.
pub(crate) fn observe(layout: &Layout, name: &str) -> View {
    let lock = layout
        .root
        .join("avd-locks")
        .join(format!("{}.lock", avd_lock_id(name)));
    let held = lock.exists() && super::lock_held(&lock);
    view(held, read(&record_path(layout, name), name))
}

fn view(held: bool, record: Option<Record>) -> View {
    match (held, record) {
        (true, Some(record)) if record.outcome == Outcome::Running => View {
            active: Some(ActiveOperation::Recorded {
                operation: record.operation,
                pid: record.pid,
                started_unix: record.started_unix,
            }),
            last: None,
        },
        (true, record) => View {
            active: Some(ActiveOperation::Unknown),
            last: record.map(last),
        },
        (false, record) => View {
            active: None,
            last: record.map(last),
        },
    }
}

fn last(record: Record) -> LastOperation {
    LastOperation {
        operation: record.operation,
        result: match record.outcome {
            Outcome::Running => "interrupted",
            Outcome::Succeeded => "succeeded",
            Outcome::Failed => "failed",
        },
        finished_unix: record.finished_unix,
        error: record.error,
    }
}

fn record_path(layout: &Layout, name: &str) -> PathBuf {
    layout
        .root
        .join("avd-locks")
        .join(format!("{}.operation.json", avd_lock_id(name)))
}

/// A record for another AVD (case-folded id collision or a copied file) is ignored.
fn read(path: &Path, name: &str) -> Option<Record> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let record: Record = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (record.schema_version == 1 && record.avd.eq_ignore_ascii_case(name)).then_some(record)
}

fn write(path: &Path, record: &Record) -> io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)?;
        file.write_all(&serde_json::to_vec(record).map_err(io::Error::other)?)?;
        file.sync_all()?;
        super::replace_file(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn layout() -> Layout {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "emutrim-operation-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let managed = root.join("managed");
        Layout {
            root,
            sdk: managed.join("sdk"),
            avd: managed.join("avd"),
            tmp: managed.join("tmp"),
            manifest: managed.join("manifest.json"),
            managed,
        }
    }

    #[test]
    fn running_operation_is_visible_while_lock_is_held() {
        let layout = layout();
        assert_eq!(observe(&layout, "A"), View::default());
        let guard = begin(&layout, "A", Operation::Reset).unwrap();
        let view = observe(&layout, "a");
        assert!(matches!(
            view.active,
            Some(ActiveOperation::Recorded { operation: Operation::Reset, pid, .. }) if pid == std::process::id()
        ));
        guard.finish(Ok(())).unwrap();
        let view = observe(&layout, "A");
        assert_eq!(view.active, None);
        assert_eq!(view.last.unwrap().result, "succeeded");
    }

    #[test]
    fn failed_operation_keeps_its_error() {
        let layout = layout();
        let guard = begin(&layout, "A", Operation::Stop).unwrap();
        let error = guard
            .finish::<()>(Err(io::Error::other("console still answers")))
            .unwrap_err();
        assert_eq!(error.to_string(), "console still answers");
        let last = observe(&layout, "A").last.unwrap();
        assert_eq!((last.operation, last.result), (Operation::Stop, "failed"));
        assert_eq!(last.error.as_deref(), Some("console still answers"));
    }

    #[test]
    fn dropped_guard_reads_as_interrupted() {
        let layout = layout();
        drop(begin(&layout, "A", Operation::Start).unwrap());
        let view = observe(&layout, "A");
        assert_eq!(view.active, None);
        assert_eq!(view.last.unwrap().result, "interrupted");
    }

    #[test]
    fn held_lock_with_stale_or_missing_record_is_unknown_activity() {
        let layout = layout();
        begin(&layout, "A", Operation::Start)
            .unwrap()
            .finish(Ok(()))
            .unwrap();
        // Another holder took the lock but has not written its record yet.
        let _lock = lock_avd(&layout, "A").unwrap();
        let view = observe(&layout, "A");
        assert_eq!(view.active, Some(ActiveOperation::Unknown));
        assert_eq!(view.last.unwrap().result, "succeeded");
        let _other = lock_avd(&layout, "B").unwrap();
        assert_eq!(observe(&layout, "B").active, Some(ActiveOperation::Unknown));
    }

    #[test]
    fn corrupt_or_foreign_record_is_ignored() {
        let layout = layout();
        begin(&layout, "A", Operation::Start)
            .unwrap()
            .finish(Ok(()))
            .unwrap();
        let path = record_path(&layout, "A");
        fs::write(&path, b"{not json").unwrap();
        assert_eq!(observe(&layout, "A"), View::default());
        let mut record = read(&record_path(&layout, "A"), "A");
        assert!(record.is_none());
        begin(&layout, "B", Operation::Clear)
            .unwrap()
            .finish(Ok(()))
            .unwrap();
        fs::copy(record_path(&layout, "B"), &path).unwrap();
        record = read(&path, "A");
        assert!(record.is_none());
    }

    #[test]
    fn busy_lock_refuses_before_recording() {
        let layout = layout();
        let guard = begin(&layout, "A", Operation::Start).unwrap();
        let error = begin(&layout, "A", Operation::Reset).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(matches!(
            observe(&layout, "A").active,
            Some(ActiveOperation::Recorded {
                operation: Operation::Start,
                ..
            })
        ));
        drop(guard);
    }

    #[test]
    fn busy_target_leaves_no_record_for_the_others() {
        let layout = layout();
        begin(&layout, "A", Operation::Start)
            .unwrap()
            .finish(Ok(()))
            .unwrap();
        let held = lock_avd(&layout, "B").unwrap();
        let error = begin_all(&layout, &["A", "B"], Operation::Clear)
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        let last = observe(&layout, "A").last.unwrap();
        assert_eq!(
            (last.operation, last.result),
            (Operation::Start, "succeeded")
        );
        assert_eq!(observe(&layout, "B").last, None);
        drop(held);
        let guards = begin_all(&layout, &["A", "B"], Operation::Clear).unwrap();
        assert_eq!(guards.len(), 2);
    }

    #[test]
    fn operation_in_another_process_is_visible() {
        if let Some(root) = std::env::var_os("EMUTRIM_OPERATION_CHILD_ROOT") {
            let mut layout = layout();
            layout.root = PathBuf::from(root);
            let _guard = begin(&layout, "A", Operation::Reset).unwrap();
            println!("ready");
            let mut line = String::new();
            io::stdin().read_line(&mut line).unwrap();
            return;
        }
        let layout = layout();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "managed::operation::tests::operation_in_another_process_is_visible",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("EMUTRIM_OPERATION_CHILD_ROOT", &layout.root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains("ready") {
            line.clear();
            assert_ne!(io::BufRead::read_line(&mut stdout, &mut line).unwrap(), 0);
        }
        let view = observe(&layout, "A");
        assert!(matches!(
            view.active,
            Some(ActiveOperation::Recorded { operation: Operation::Reset, pid, .. }) if pid == child.id()
        ));
        // Kill the holder mid-operation: the OS releases the lock, the record stays running.
        child.kill().unwrap();
        child.wait().unwrap();
        let view = observe(&layout, "A");
        assert_eq!(view.active, None);
        assert_eq!(view.last.unwrap().result, "interrupted");
    }
}
