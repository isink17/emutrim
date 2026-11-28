#[cfg(not(windows))]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const RETAIN: usize = 8;
static NEXT_ATTEMPT: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Attempt {
    dir: PathBuf,
}

pub(crate) struct LaunchRecord<'a> {
    pub avd: &'a str,
    pub result: &'a str,
    pub pid: Option<u32>,
    pub start_identity: Option<&'a str>,
    pub ports: Option<(u16, u16)>,
    pub args: &'a [String],
    pub exit: Option<u32>,
}

pub(crate) fn observed_exit_code(error: &io::Error) -> Option<u32> {
    let message = error.to_string();
    let value = message.split("exit code 0x").nth(1)?.split_once(" / ")?.1;
    value.split(')').next()?.parse().ok()
}

impl Attempt {
    pub(crate) fn begin(layout: &crate::managed::Layout, avd: &str) -> io::Result<Self> {
        let safe = safe_name(avd);
        let root = layout.root.join("logs").join(safe);
        fs::create_dir_all(&root)?;
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let sequence = NEXT_ATTEMPT.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("{millis}-{}-{sequence}", std::process::id()));
        fs::create_dir(&dir)?;
        let attempt = Self { dir };
        attempt.metadata(&LaunchRecord {
            avd,
            result: "starting",
            pid: None,
            start_identity: None,
            ports: None,
            args: &[],
            exit: None,
        })?;
        retain(&root, &attempt.dir)?;
        Ok(attempt)
    }

    #[cfg(not(windows))]
    pub(crate) fn stdout(&self) -> io::Result<File> {
        open_log(self.dir.join("stdout.log"))
    }

    #[cfg(not(windows))]
    pub(crate) fn stderr(&self) -> io::Result<File> {
        open_log(self.dir.join("stderr.log"))
    }

    #[cfg(windows)]
    pub(crate) fn stdout_path(&self) -> PathBuf {
        self.dir.join("stdout.log")
    }

    #[cfg(windows)]
    pub(crate) fn stderr_path(&self) -> PathBuf {
        self.dir.join("stderr.log")
    }

    pub(crate) fn finish(&self, record: &LaunchRecord<'_>) -> io::Result<()> {
        self.metadata(record)
    }

    fn metadata(&self, record: &LaunchRecord<'_>) -> io::Result<()> {
        let LaunchRecord {
            avd,
            result,
            pid,
            start_identity,
            ports,
            args,
            exit,
        } = record;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let started = self
            .dir
            .file_name()
            .and_then(|v| v.to_str())
            .and_then(|v| v.split('-').next())
            .and_then(|v| v.parse::<u128>().ok());
        let safe_args = sanitize_args(args);
        let file = File::create(self.dir.join("metadata.json"))?;
        serde_json::to_writer_pretty(
            file,
            &serde_json::json!({
                "avd": avd, "pid": pid, "process_start_identity": start_identity,
                "started_at_unix_ms": started, "updated_at_unix": now, "console_port": ports.map(|p| p.0),
                "adb_port": ports.map(|p| p.1), "arguments": safe_args,
                "lifecycle_result": result, "child_exit_status": exit
            }),
        )?;
        Ok(())
    }
}

fn sanitize_args(args: &[String]) -> Vec<String> {
    let mut redact_next = false;
    args.iter()
        .map(|arg| {
            if redact_next {
                redact_next = false;
                return "<redacted>".into();
            }
            let lower = arg.to_ascii_lowercase();
            let sensitive = ["token", "password", "secret", "credential", "key"]
                .iter()
                .any(|needle| lower.contains(needle));
            if arg == "-datadir" {
                redact_next = true;
                "-datadir".into()
            } else if sensitive && !arg.contains('=') {
                redact_next = true;
                "<redacted-argument>".into()
            } else if sensitive {
                format!(
                    "{}=<redacted>",
                    arg.split('=').next().unwrap_or("<redacted>")
                )
            } else {
                arg.clone()
            }
        })
        .collect()
}

pub(crate) fn run(args: Vec<String>) -> io::Result<()> {
    if args.len() != 1 || args[0].is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: emutrim logs <AVD>",
        ));
    }
    let root = crate::managed::Layout::resolve()?
        .root
        .join("logs")
        .join(safe_name(&args[0]));
    let latest = fs::read_dir(&root).ok().and_then(|entries| {
        entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .max()
    });
    match latest {
        Some(path) => println!("{}", path.display()),
        None => println!("no launch diagnostics for {}", args[0]),
    }
    Ok(())
}

fn safe_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() {
        "avd".into()
    } else {
        safe
    }
}

#[cfg(not(windows))]
fn open_log(path: PathBuf) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

fn retain(root: &Path, current: &Path) -> io::Result<()> {
    let mut dirs: Vec<_> = fs::read_dir(root)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    let remove = dirs.len().saturating_sub(RETAIN);
    for path in dirs.into_iter().take(remove) {
        if path != current {
            fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempt_persists_metadata_and_retains_latest_eight() {
        let temp = crate::test_support::temp_root("launch-diagnostics");
        let layout = crate::managed::Layout {
            root: temp.to_path_buf(),
            managed: temp.join("managed"),
            sdk: temp.join("sdk"),
            avd: temp.join("avd"),
            tmp: temp.join("tmp"),
            manifest: temp.join("manifest.json"),
        };
        let mut last = PathBuf::new();
        let args = vec!["-avd".into(), "B".into()];
        for _ in 0..9 {
            let attempt = Attempt::begin(&layout, "B").unwrap();
            #[cfg(not(windows))]
            {
                use std::io::Write;
                writeln!(attempt.stdout().unwrap(), "stdout evidence").unwrap();
                writeln!(attempt.stderr().unwrap(), "stderr evidence").unwrap();
            }
            attempt
                .finish(&LaunchRecord {
                    avd: "B",
                    result: "failed",
                    pid: Some(123),
                    start_identity: Some("identity"),
                    ports: Some((5554, 5555)),
                    args: &args,
                    exit: Some(2),
                })
                .unwrap();
            last = attempt.dir;
        }
        let json: serde_json::Value =
            serde_json::from_slice(&fs::read(last.join("metadata.json")).unwrap()).unwrap();
        assert_eq!(json["lifecycle_result"], "failed");
        assert_eq!(json["child_exit_status"], 2);
        assert_eq!(json["process_start_identity"], "identity");
        #[cfg(not(windows))]
        {
            assert!(fs::read_to_string(last.join("stdout.log"))
                .unwrap()
                .contains("stdout evidence"));
            assert!(fs::read_to_string(last.join("stderr.log"))
                .unwrap()
                .contains("stderr evidence"));
        }
        assert_eq!(
            fs::read_dir(layout.root.join("logs/B")).unwrap().count(),
            RETAIN
        );
    }

    #[test]
    fn arguments_redact_paths_and_secrets() {
        assert_eq!(
            sanitize_args(&[
                "-datadir".into(),
                "/Users/alice/avd".into(),
                "--password=abc".into()
            ]),
            ["-datadir", "<redacted>", "--password=<redacted>"]
        );
    }
}
