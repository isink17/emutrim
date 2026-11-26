//! Managed instance admission: caps concurrently running or launching managed emulators.

use super::{
    avd_lock_id, emulator_processes, lock_dir, lock_file, open_lock_no_follow, process_avds,
    process_table, Layout,
};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

/// Hard safety ceiling for concurrent managed emulator instances (ET-13).
pub(crate) const CEILING: usize = 10;
const LIMIT_ENV: &str = "EMUTRIM_MAX_INSTANCES";
const LAUNCHES: &str = "launches";

pub(crate) fn limit() -> io::Result<usize> {
    parse_limit(std::env::var_os(LIMIT_ENV))
}

fn parse_limit(value: Option<OsString>) -> io::Result<usize> {
    let Some(value) = value else {
        return Ok(CEILING);
    };
    value
        .to_str()
        .and_then(|text| text.trim().parse::<usize>().ok())
        .filter(|limit| (1..=CEILING).contains(limit))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{LIMIT_ENV} must be an integer from 1 to {CEILING}; got {value:?}"),
            )
        })
}

/// Reserves a managed instance slot for `name`. The returned launch marker must be held
/// until the launched emulator is visible as a process, or until the launch is abandoned.
/// Callers already hold the AVD lock for `name`.
pub(crate) fn admit(layout: &Layout, name: &str) -> io::Result<fs::File> {
    let limit = limit()?;
    let emulator_dir = layout.sdk.join("emulator");
    admit_with(layout, name, limit, || {
        Ok(emulator_processes(
            &process_table(&emulator_dir)?,
            &emulator_dir,
        ))
    })
}

fn admit_with(
    layout: &Layout,
    name: &str,
    limit: usize,
    processes: impl FnOnce() -> io::Result<Vec<(String, String)>>,
) -> io::Result<fs::File> {
    let launches = lock_dir(layout, LAUNCHES)?;
    let _fleet = lock_fleet(layout)?;
    let active = active_instances(&processes()?, &launches)?;
    if !active.contains(&name.to_ascii_lowercase()) && active.len() >= limit {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!(
                "managed instance limit reached: {} of {limit} in use ({}); stop a managed emulator first, or raise {LIMIT_ENV} (at most {CEILING})",
                active.len(),
                active.into_iter().collect::<Vec<_>>().join(", ")
            ),
        ));
    }
    lock_file(
        &launches.join(format!("{}.lock", avd_lock_id(name))),
        &format!("managed AVD {name:?} is already launching; retry when it finishes"),
    )
}

/// Configured limit and active instances, for diagnostics.
pub(crate) fn usage(layout: &Layout) -> io::Result<(usize, BTreeSet<String>)> {
    let limit = limit()?;
    let emulator_dir = layout.sdk.join("emulator");
    let processes = emulator_processes(&process_table(&emulator_dir)?, &emulator_dir);
    let launches = lock_dir(layout, LAUNCHES)?;
    let _fleet = lock_fleet(layout)?;
    let active = active_instances(&processes, &launches)?;
    Ok((limit, active))
}

/// Admission is short; wait for a concurrent admission instead of failing it.
fn lock_fleet(layout: &Layout) -> io::Result<fs::File> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match lock_file(
            &layout.root.join("fleet.lock"),
            "another EmuTrim command is admitting a managed instance; retry",
        ) {
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {}
            result => return result,
        }
    }
}

/// One entry per running or launching managed emulator. Helper processes of one emulator
/// share its AVD name; a process whose AVD is unknown counts on its own (conservative).
fn active_instances(
    processes: &[(String, String)],
    launches: &Path,
) -> io::Result<BTreeSet<String>> {
    let mut active = BTreeSet::new();
    for (pid, command) in processes {
        let Some(avds) = process_avds(command) else {
            continue;
        };
        if avds.is_empty() || avds.iter().any(|avd| avd.is_empty()) {
            active.insert(format!("unidentified PID {pid}"));
        }
        active.extend(
            avds.iter()
                .filter(|avd| !avd.is_empty())
                .map(|avd| avd.to_ascii_lowercase()),
        );
    }
    let entries = match fs::read_dir(launches) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(active),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let path = entry?.path();
        if marker_held(&path)? {
            let file = path.file_name().unwrap_or_default().to_string_lossy();
            active.insert(
                decode_marker(&file).unwrap_or_else(|| format!("unidentified launch {file}")),
            );
        }
    }
    Ok(active)
}

fn decode_marker(file: &str) -> Option<String> {
    let hex = file.strip_suffix(".lock")?;
    if hex.is_empty() || hex.len() % 2 != 0 {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(hex.get(index..index + 2)?, 16).ok())
        .collect::<Option<Vec<_>>>()?;
    String::from_utf8(bytes).ok()
}

/// A marker that cannot be opened or locked counts as held (fail closed).
fn marker_held(path: &Path) -> io::Result<bool> {
    let Ok(file) = open_lock_no_follow(path) else {
        return Ok(true);
    };
    // Same grace as `lock_file`: a spawning child may briefly share the descriptor.
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(false),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return Ok(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    fn layout() -> Layout {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "emutrim-fleet-{}-{}",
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

    fn running(names: &[&str]) -> Vec<(String, String)> {
        names
            .iter()
            .enumerate()
            .flat_map(|(index, name)| {
                [
                    (
                        format!("{}", 100 + index),
                        format!("/emulator -avd {name} -port 5554"),
                    ),
                    (
                        format!("{}", 200 + index),
                        format!("/qemu/darwin-aarch64/qemu-system-aarch64 -avd {name}"),
                    ),
                ]
            })
            .chain([
                ("300".into(), "/netsimd --packet-streamer".into()),
                ("301".into(), "/crashpad_handler --database=x".into()),
            ])
            .collect()
    }

    #[test]
    fn limit_defaults_to_ceiling_and_accepts_one_through_ten() {
        assert_eq!(parse_limit(None).unwrap(), CEILING);
        assert_eq!(parse_limit(Some("1".into())).unwrap(), 1);
        assert_eq!(parse_limit(Some(" 4 ".into())).unwrap(), 4);
        assert_eq!(parse_limit(Some("10".into())).unwrap(), 10);
    }

    #[test]
    fn invalid_or_over_ceiling_limit_fails_closed() {
        for value in [
            "",
            "0",
            "11",
            "-1",
            "4.5",
            "four",
            "99999999999999999999999",
        ] {
            let error = parse_limit(Some(value.into())).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{value}");
            assert!(error.to_string().contains("from 1 to 10"));
        }
    }

    #[test]
    fn helpers_and_qemu_children_count_once_per_avd() {
        let layout = layout();
        let active = active_instances(&running(&["A", "b"]), &layout.root.join(LAUNCHES)).unwrap();
        assert_eq!(active.into_iter().collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn unidentified_processes_count_conservatively() {
        let layout = layout();
        let processes = vec![
            ("7".to_owned(), "/emulator -list-avds".to_owned()),
            ("8".to_owned(), "/emulator -avd".to_owned()),
        ];
        let active = active_instances(&processes, &layout.root.join(LAUNCHES)).unwrap();
        assert_eq!(active.len(), 2);
    }

    #[test]
    fn custom_limit_refuses_new_avd_but_not_running_one() {
        let layout = layout();
        let error = admit_with(&layout, "C", 2, || Ok(running(&["A", "B"]))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(error.to_string().contains("2 of 2 in use (a, b)"));
        admit_with(&layout, "a", 2, || Ok(running(&["A", "B"]))).unwrap();
        admit_with(&layout, "C", 3, || Ok(running(&["A", "B"]))).unwrap();
    }

    #[test]
    fn lowered_limit_refuses_new_launches_without_touching_running_ones() {
        let layout = layout();
        let processes = running(&["A", "B", "C"]);
        let error = admit_with(&layout, "D", 1, || Ok(processes.clone())).unwrap_err();
        assert!(error.to_string().contains("3 of 1 in use"));
        assert_eq!(processes, running(&["A", "B", "C"]));
    }

    #[test]
    fn in_progress_launch_holds_its_slot_until_released() {
        let layout = layout();
        let marker = admit_with(&layout, "A", 1, || Ok(Vec::new())).unwrap();
        let error = admit_with(&layout, "B", 1, || Ok(Vec::new())).unwrap_err();
        assert!(error.to_string().contains("1 of 1 in use (a)"));
        // Failed launch: marker dropped and no process left behind.
        drop(marker);
        let marker = admit_with(&layout, "B", 1, || Ok(Vec::new())).unwrap();
        drop(marker);
        // Verified launch: process now visible, so the slot stays taken after the marker drops.
        admit_with(&layout, "C", 1, || Ok(running(&["B"]))).unwrap_err();
        // Stop: process gone, capacity reused.
        admit_with(&layout, "C", 1, || Ok(Vec::new())).unwrap();
    }

    #[test]
    fn launching_and_running_same_avd_count_once() {
        let layout = layout();
        let _marker = admit_with(&layout, "A", 2, || Ok(Vec::new())).unwrap();
        admit_with(&layout, "B", 2, || Ok(running(&["A"]))).unwrap();
    }

    #[test]
    fn stale_unlocked_markers_do_not_hold_capacity() {
        let layout = layout();
        let launches = lock_dir(&layout, LAUNCHES).unwrap();
        fs::write(launches.join(format!("{}.lock", avd_lock_id("old"))), b"").unwrap();
        fs::write(launches.join("garbage"), b"").unwrap();
        admit_with(&layout, "A", 1, || Ok(Vec::new())).unwrap();
    }

    #[test]
    fn unreadable_marker_counts_as_held() {
        let layout = layout();
        let launches = lock_dir(&layout, LAUNCHES).unwrap();
        fs::create_dir(launches.join("6f6464.lock")).unwrap();
        let error = admit_with(&layout, "A", 1, || Ok(Vec::new())).unwrap_err();
        assert!(error.to_string().contains("1 of 1"));
    }

    #[test]
    fn process_inspection_failure_refuses_admission() {
        let layout = layout();
        let error =
            admit_with(&layout, "A", 10, || Err(io::Error::other("ps failed"))).unwrap_err();
        assert_eq!(error.to_string(), "ps failed");
    }

    #[test]
    fn concurrent_admissions_cannot_both_take_the_final_slot() {
        let layout = Arc::new(layout());
        let barrier = Arc::new(Barrier::new(8));
        let results: Vec<_> = (0..8)
            .map(|index| {
                let (layout, barrier) = (layout.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    admit_with(&layout, &format!("avd{index}"), 3, || {
                        Ok(running(&["X", "Y"]))
                    })
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        let admitted = results.iter().filter(|result| result.is_ok()).count();
        assert_eq!(admitted, 1);
        for error in results.iter().filter_map(|result| result.as_ref().err()) {
            assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
            assert!(error.to_string().contains("3 of 3 in use"));
        }
    }

    #[test]
    fn marker_names_round_trip() {
        assert_eq!(
            decode_marker(&format!("{}.lock", avd_lock_id("Pixel_9"))).unwrap(),
            "pixel_9"
        );
        assert_eq!(decode_marker("zz.lock"), None);
        assert_eq!(decode_marker("abc.lock"), None);
    }
}
