//! Managed instance admission: caps concurrently running or launching managed emulators.

use super::{
    avd_lock_id, emulator_processes, invalid_manifest, lock_dir, lock_file, lock_manifest,
    prepare_manifest, process_avds, process_table, read_manifest, replace_file, Layout,
};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Hard safety ceiling for concurrent managed emulator instances (ET-13).
pub(crate) const CEILING: usize = 10;
const LIMIT_ENV: &str = "EMUTRIM_MAX_INSTANCES";
const LIMIT_KEY: &str = "max_instances";
const LAUNCHES: &str = "launches";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Limits {
    /// Persistent per-environment limit from the manifest; the ceiling when unset.
    pub configured: usize,
    /// Optional stricter limit for this command only.
    pub command: Option<usize>,
}

impl Limits {
    pub fn effective(&self) -> usize {
        self.command
            .map_or(self.configured, |command| command.min(self.configured))
    }
}

fn limits(layout: &Layout) -> io::Result<Limits> {
    Ok(Limits {
        configured: configured(layout)?,
        command: parse_command_limit(std::env::var_os(LIMIT_ENV))?,
    })
}

fn parse_command_limit(value: Option<OsString>) -> io::Result<Option<usize>> {
    value
        .map(|value| {
            value
                .to_str()
                .and_then(|text| text.trim().parse::<usize>().ok())
                .filter(|limit| (1..=CEILING).contains(limit))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "{LIMIT_ENV} must be an integer from 1 to {CEILING}; got {value:?}"
                        ),
                    )
                })
        })
        .transpose()
}

/// Missing manifest means no managed environment: the default applies. Any other unreadable
/// manifest or invalid stored value fails closed.
fn configured(layout: &Layout) -> io::Result<usize> {
    let manifest = match read_manifest(layout) {
        Ok(manifest) => manifest,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(CEILING),
        Err(error) => return Err(error),
    };
    match manifest.get(LIMIT_KEY) {
        None => Ok(CEILING),
        Some(value) => value
            .as_u64()
            .and_then(|limit| usize::try_from(limit).ok())
            .filter(|limit| (1..=CEILING).contains(limit))
            .ok_or_else(|| {
                invalid_manifest(format!(
                    "manifest {LIMIT_KEY} must be an integer from 1 to {CEILING}"
                ))
            }),
    }
}

/// `emutrim managed limit [N|default]`.
pub(crate) fn run_limit(layout: &Layout, args: &[String]) -> io::Result<()> {
    match args {
        [] => {}
        [value] => {
            let limit = if value == "default" {
                None
            } else {
                Some(
                    value
                        .parse::<usize>()
                        .ok()
                        .filter(|limit| (1..=CEILING).contains(limit))
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("managed limit must be an integer from 1 to {CEILING} or default; got {value:?}"),
                            )
                        })?,
                )
            };
            crate::control::configure_limit(layout, limit)?;
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: emutrim managed limit [1-10|default]",
            ))
        }
    }
    let limits = limits(layout)?;
    println!("{}", describe(&limits));
    Ok(())
}

/// Stores the limit in the manifest. Lowering it never stops running emulators.
fn set_configured(layout: &Layout, limit: Option<usize>) -> io::Result<()> {
    let _lock = lock_manifest(layout)?;
    let mut manifest = read_manifest(layout)?;
    let object = manifest
        .as_object_mut()
        .ok_or_else(|| invalid_manifest("manifest must be an object"))?;
    match limit {
        Some(limit) => object.insert(LIMIT_KEY.into(), limit.into()),
        None => object.remove(LIMIT_KEY),
    };
    let temp = prepare_manifest(&layout.manifest, &manifest)?;
    replace_file(&temp, &layout.manifest).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

pub(crate) fn describe(limits: &Limits) -> String {
    format!(
        "managed instance limit: effective {}; configured {}; {LIMIT_ENV} {}; ceiling {CEILING}",
        limits.effective(),
        limits.configured,
        limits
            .command
            .map_or_else(|| "unset".to_owned(), |limit| limit.to_string()),
    )
}

/// Reserves a managed instance slot for `name`. The returned launch marker must be held
/// until the launched emulator is visible as a process, or until the launch is abandoned.
/// Callers already hold the AVD lock for `name`.
pub(crate) fn admit(layout: &Layout, name: &str) -> io::Result<fs::File> {
    let command = parse_command_limit(std::env::var_os(LIMIT_ENV))?;
    let emulator_dir = layout.sdk.join("emulator");
    admit_with(layout, name, command, || {
        Ok(emulator_processes(
            &process_table(&emulator_dir)?,
            &emulator_dir,
        ))
    })
}

fn admit_with(
    layout: &Layout,
    name: &str,
    command: Option<usize>,
    processes: impl FnOnce() -> io::Result<Vec<(String, String)>>,
) -> io::Result<fs::File> {
    let launches = lock_dir(layout, LAUNCHES)?;
    let _fleet = lock_fleet(layout, ADMISSION_WAIT)?;
    // Read under the fleet lock so a limit change applies to the next admission.
    let limits = Limits {
        configured: configured(layout)?,
        command,
    };
    let limit = limits.effective();
    let active = active_instances(&launches, processes)?;
    if !active.contains(&name.to_ascii_lowercase()) && active.len() >= limit {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            LimitReached {
                in_use: active.into_iter().collect(),
                limit,
                limits: describe(&limits),
            },
        ));
    }
    lock_file(
        &launches.join(format!("{}.lock", avd_lock_id(name))),
        &format!("managed AVD {name:?} is already launching; retry when it finishes"),
    )
}

/// Admission refusal, kept typed inside the `io::Error` so callers can report it structurally.
#[derive(Debug)]
pub(crate) struct LimitReached {
    pub in_use: Vec<String>,
    pub limit: usize,
    limits: String,
}

impl std::fmt::Display for LimitReached {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "managed instance limit reached: {} of {} in use ({}); stop a managed emulator first ({})",
            self.in_use.len(),
            self.limit,
            self.in_use.join(", "),
            self.limits
        )
    }
}

impl std::error::Error for LimitReached {}

/// Stores the limit (`None` restores the default) and returns the resulting limits.
pub(crate) fn configure(layout: &Layout, limit: Option<usize>) -> io::Result<Limits> {
    if let Some(limit) = limit.filter(|limit| !(1..=CEILING).contains(limit)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("managed limit must be an integer from 1 to {CEILING}; got {limit}"),
        ));
    }
    set_configured(layout, limit)?;
    limits(layout)
}

/// Limits and active instances, for diagnostics. Creates nothing but the fleet lock. Waits at
/// most `wait` for a concurrent admission, then reports the count as busy.
pub(crate) fn usage(layout: &Layout, wait: Duration) -> io::Result<(Limits, BTreeSet<String>)> {
    let limits = limits(layout)?;
    let emulator_dir = layout.sdk.join("emulator");
    let processes = || {
        Ok(emulator_processes(
            &process_table(&emulator_dir)?,
            &emulator_dir,
        ))
    };
    let launches = layout.root.join(LAUNCHES);
    let active = if launches.is_dir() {
        let _fleet = lock_fleet(layout, wait)?;
        active_instances(&lock_dir(layout, LAUNCHES)?, processes)?
    } else {
        active_instances(&launches, processes)?
    };
    Ok((limits, active))
}

/// A non-managed start must not reach the managed SDK or a managed AVD through
/// `ANDROID_SDK_ROOT`, `ANDROID_AVD_HOME` or an `.ini` path: that launch would skip admission.
pub(crate) fn refuse_unmanaged_start(layout: &Layout, name: &str) -> io::Result<()> {
    refuse_unmanaged_with(
        layout,
        crate::avd::sdk_dir().ok(),
        crate::avd::avd_base().ok(),
        name,
    )
}

fn refuse_unmanaged_with(
    layout: &Layout,
    sdk: Option<PathBuf>,
    base: Option<PathBuf>,
    name: &str,
) -> io::Result<()> {
    let Ok(managed) = layout.managed.canonicalize() else {
        return Ok(());
    };
    let mut paths: Vec<PathBuf> = sdk.into_iter().collect();
    if let Some(base) = base {
        paths.push(base.join(format!("{name}.avd")));
        if let Ok(ini) = fs::read_to_string(base.join(format!("{name}.ini"))) {
            paths.extend(
                ini.lines()
                    .filter_map(|line| line.strip_prefix("path="))
                    .map(|path| PathBuf::from(path.trim())),
            );
        }
    }
    if paths.iter().any(|path| {
        path.canonicalize()
            .is_ok_and(|path| path.starts_with(&managed))
    }) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{name:?} resolves to the EmuTrim-managed SDK or AVD home; start it with --managed so the managed instance limit applies"),
        ));
    }
    Ok(())
}

/// Admission is short; an admission waits for a concurrent one instead of failing.
pub(crate) const ADMISSION_WAIT: Duration = Duration::from_secs(30);

fn lock_fleet(layout: &Layout, wait: Duration) -> io::Result<fs::File> {
    let deadline = Instant::now() + wait;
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
///
/// Markers are inspected before processes are listed. A launcher releases its marker only
/// after its emulator is visible, so an instance whose marker is already free here is
/// visible in the later process listing; the reverse order could miss it entirely.
fn active_instances(
    launches: &Path,
    processes: impl FnOnce() -> io::Result<Vec<(String, String)>>,
) -> io::Result<BTreeSet<String>> {
    let mut active = BTreeSet::new();
    match fs::read_dir(launches) {
        Ok(entries) => {
            for entry in entries {
                let path = entry?.path();
                if super::lock_held(&path) {
                    let file = path.file_name().unwrap_or_default().to_string_lossy();
                    active.insert(
                        decode_marker(&file)
                            .unwrap_or_else(|| format!("unidentified launch {file}")),
                    );
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    for (pid, command) in processes()? {
        let Some(avds) = process_avds(&command) else {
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

    fn with_manifest(layout: &Layout) {
        fs::create_dir_all(&layout.managed).unwrap();
        fs::write(
            &layout.manifest,
            br#"{"schema":1,"avds":["B"],"keep":true}"#,
        )
        .unwrap();
    }

    #[test]
    fn command_limit_is_optional_and_accepts_one_through_ten() {
        assert_eq!(parse_command_limit(None).unwrap(), None);
        assert_eq!(parse_command_limit(Some("1".into())).unwrap(), Some(1));
        assert_eq!(parse_command_limit(Some(" 4 ".into())).unwrap(), Some(4));
        assert_eq!(parse_command_limit(Some("10".into())).unwrap(), Some(10));
    }

    #[test]
    fn default_limit_is_the_ceiling() {
        let layout = layout();
        assert_eq!(configured(&layout).unwrap(), CEILING);
        with_manifest(&layout);
        assert_eq!(configured(&layout).unwrap(), CEILING);
    }

    #[test]
    fn configured_limit_persists_in_manifest_and_default_removes_it() {
        let layout = layout();
        with_manifest(&layout);
        set_configured(&layout, Some(3)).unwrap();
        assert_eq!(configured(&layout).unwrap(), 3);
        let manifest = read_manifest(&layout).unwrap();
        assert_eq!(manifest["max_instances"], 3);
        assert_eq!(manifest["keep"], true);
        assert_eq!(manifest["avds"], serde_json::json!(["B"]));
        set_configured(&layout, None).unwrap();
        assert_eq!(configured(&layout).unwrap(), CEILING);
        assert!(read_manifest(&layout)
            .unwrap()
            .get("max_instances")
            .is_none());
    }

    #[test]
    fn setting_a_limit_without_managed_environment_fails() {
        let layout = layout();
        assert!(set_configured(&layout, Some(2)).is_err());
        assert!(!layout.manifest.exists());
    }

    #[test]
    fn invalid_stored_limit_fails_closed() {
        let layout = layout();
        fs::create_dir_all(&layout.managed).unwrap();
        for value in ["0", "11", "-1", "2.5", "\"3\"", "null"] {
            fs::write(
                &layout.manifest,
                format!(r#"{{"schema":1,"avds":[],"max_instances":{value}}}"#),
            )
            .unwrap();
            let error = configured(&layout).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{value}");
            assert!(admit_with(&layout, "A", None, || Ok(Vec::new())).is_err());
        }
    }

    #[test]
    fn limit_command_rejects_invalid_values_without_writing() {
        let layout = layout();
        with_manifest(&layout);
        let before = fs::read(&layout.manifest).unwrap();
        for value in ["0", "11", "x", ""] {
            assert!(run_limit(&layout, &[value.to_owned()]).is_err(), "{value}");
        }
        assert!(run_limit(&layout, &["1".to_owned(), "2".to_owned()]).is_err());
        assert_eq!(fs::read(&layout.manifest).unwrap(), before);
    }

    #[test]
    fn command_limit_only_lowers_the_configured_limit() {
        assert_eq!(
            Limits {
                configured: 2,
                command: Some(5)
            }
            .effective(),
            2
        );
        assert_eq!(
            Limits {
                configured: 5,
                command: Some(2)
            }
            .effective(),
            2
        );
        assert_eq!(
            Limits {
                configured: 4,
                command: None
            }
            .effective(),
            4
        );
        let layout = layout();
        with_manifest(&layout);
        set_configured(&layout, Some(1)).unwrap();
        let error = admit_with(&layout, "C", Some(10), || Ok(running(&["B"]))).unwrap_err();
        assert!(error.to_string().contains("1 of 1 in use (b)"));
    }

    #[test]
    fn commands_with_different_environment_limits_share_the_configured_limit() {
        let layout = layout();
        with_manifest(&layout);
        set_configured(&layout, Some(2)).unwrap();
        let strict = admit_with(&layout, "C", Some(1), || Ok(running(&["B"]))).unwrap_err();
        assert!(strict.to_string().contains("1 of 1 in use"));
        let _c = admit_with(&layout, "C", None, || Ok(running(&["B"]))).unwrap();
        let error = admit_with(&layout, "D", Some(10), || Ok(running(&["B"]))).unwrap_err();
        assert!(error.to_string().contains("2 of 2 in use (b, c)"));
    }

    #[test]
    fn limit_change_applies_to_next_admission_and_stops_nothing() {
        let layout = layout();
        with_manifest(&layout);
        set_configured(&layout, Some(1)).unwrap();
        admit_with(&layout, "A", None, || Ok(running(&["B"]))).unwrap_err();
        set_configured(&layout, Some(2)).unwrap();
        drop(admit_with(&layout, "A", None, || Ok(running(&["B"]))).unwrap());
        set_configured(&layout, Some(1)).unwrap();
        let error = admit_with(&layout, "C", None, || Ok(running(&["A", "B"]))).unwrap_err();
        assert!(error.to_string().contains("2 of 1 in use (a, b)"));
    }

    #[test]
    fn concurrent_admissions_with_mixed_environment_limits_stay_under_configured() {
        let layout = Arc::new(layout());
        with_manifest(&layout);
        set_configured(&layout, Some(3)).unwrap();
        let barrier = Arc::new(Barrier::new(8));
        let results: Vec<_> = (0..8)
            .map(|index| {
                let (layout, barrier) = (layout.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    let command = [None, Some(10), Some(5)][index % 3];
                    admit_with(&layout, &format!("avd{index}"), command, || {
                        Ok(running(&["B"]))
                    })
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 2);
    }

    #[test]
    fn unmanaged_start_cannot_reach_managed_sdk_or_avd() {
        let layout = layout();
        with_manifest(&layout);
        fs::create_dir_all(layout.sdk.join("emulator")).unwrap();
        fs::create_dir_all(layout.avd.join("B.avd")).unwrap();
        let external = layout.root.join("external");
        fs::create_dir_all(external.join("sdk")).unwrap();
        fs::create_dir_all(external.join("avd/E.avd")).unwrap();
        let refuse = |sdk: &Path, base: &Path, name| {
            refuse_unmanaged_with(&layout, Some(sdk.to_owned()), Some(base.to_owned()), name)
        };
        refuse(&external.join("sdk"), &external.join("avd"), "E").unwrap();
        let error = refuse(&layout.sdk, &external.join("avd"), "E").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        refuse(&external.join("sdk"), &layout.avd, "B").unwrap_err();
        fs::write(
            external.join("avd/B.ini"),
            format!("path={}\n", layout.avd.join("B.avd").display()),
        )
        .unwrap();
        refuse(&external.join("sdk"), &external.join("avd"), "B").unwrap_err();
        refuse_unmanaged_with(&layout, None, None, "B").unwrap();
    }

    #[test]
    fn unmanaged_start_without_managed_environment_is_unaffected() {
        let layout = layout();
        refuse_unmanaged_with(
            &layout,
            Some(layout.sdk.clone()),
            Some(layout.avd.clone()),
            "B",
        )
        .unwrap();
    }

    #[test]
    fn command_limit_rejects_invalid_values() {
        for value in [
            "",
            "0",
            "11",
            "-1",
            "4.5",
            "four",
            "99999999999999999999999",
        ] {
            let error = parse_command_limit(Some(value.into())).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{value}");
            assert!(error.to_string().contains("from 1 to 10"));
        }
    }

    #[test]
    fn helpers_and_qemu_children_count_once_per_avd() {
        let layout = layout();
        let active =
            active_instances(&layout.root.join(LAUNCHES), || Ok(running(&["A", "b"]))).unwrap();
        assert_eq!(active.into_iter().collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn unidentified_processes_count_conservatively() {
        let layout = layout();
        let processes = vec![
            ("7".to_owned(), "/emulator -list-avds".to_owned()),
            ("8".to_owned(), "/emulator -avd".to_owned()),
        ];
        let active = active_instances(&layout.root.join(LAUNCHES), || Ok(processes)).unwrap();
        assert_eq!(active.len(), 2);
    }

    #[test]
    fn custom_limit_refuses_new_avd_but_not_running_one() {
        let layout = layout();
        let error = admit_with(&layout, "C", Some(2), || Ok(running(&["A", "B"]))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(error.to_string().contains("2 of 2 in use (a, b)"));
        admit_with(&layout, "a", Some(2), || Ok(running(&["A", "B"]))).unwrap();
        admit_with(&layout, "C", Some(3), || Ok(running(&["A", "B"]))).unwrap();
    }

    #[test]
    fn lowered_limit_refuses_new_launches_without_touching_running_ones() {
        let layout = layout();
        let processes = running(&["A", "B", "C"]);
        let error = admit_with(&layout, "D", Some(1), || Ok(processes.clone())).unwrap_err();
        assert!(error.to_string().contains("3 of 1 in use"));
        assert_eq!(processes, running(&["A", "B", "C"]));
    }

    #[test]
    fn in_progress_launch_holds_its_slot_until_released() {
        let layout = layout();
        let marker = admit_with(&layout, "A", Some(1), || Ok(Vec::new())).unwrap();
        let error = admit_with(&layout, "B", Some(1), || Ok(Vec::new())).unwrap_err();
        assert!(error.to_string().contains("1 of 1 in use (a)"));
        // Failed launch: marker dropped and no process left behind.
        drop(marker);
        let marker = admit_with(&layout, "B", Some(1), || Ok(Vec::new())).unwrap();
        drop(marker);
        // Verified launch: process now visible, so the slot stays taken after the marker drops.
        admit_with(&layout, "C", Some(1), || Ok(running(&["B"]))).unwrap_err();
        // Stop: process gone, capacity reused.
        admit_with(&layout, "C", Some(1), || Ok(Vec::new())).unwrap();
    }

    /// Old order: process snapshot (A not yet visible), then A became visible, finished and
    /// released its marker, then marker inspection found it free: A was never counted.
    #[test]
    fn marker_released_during_process_snapshot_is_still_counted() {
        let layout = layout();
        let marker = std::cell::Cell::new(Some(
            admit_with(&layout, "A", Some(2), || Ok(Vec::new())).unwrap(),
        ));
        let error = admit_with(&layout, "B", Some(1), || {
            // B's listing predates A's process; A then appears, finishes and releases its marker.
            drop(marker.take());
            Ok(Vec::new())
        })
        .unwrap_err();
        assert!(error.to_string().contains("1 of 1 in use (a)"));
    }

    #[test]
    fn markers_are_inspected_before_processes_are_listed() {
        let layout = layout();
        let marker = std::cell::Cell::new(Some(
            admit_with(&layout, "A", Some(2), || Ok(Vec::new())).unwrap(),
        ));
        let active = active_instances(&layout.root.join(LAUNCHES), || {
            drop(marker.take());
            Ok(Vec::new())
        })
        .unwrap();
        assert_eq!(active.into_iter().collect::<Vec<_>>(), ["a"]);
    }

    #[test]
    fn launcher_killed_after_spawn_leaves_emulator_counted_by_process() {
        let layout = layout();
        let marker = admit_with(&layout, "A", Some(1), || Ok(Vec::new())).unwrap();
        // The launcher dies: the OS releases its lock, the spawned emulator keeps running.
        drop(marker);
        let error = admit_with(&layout, "B", Some(1), || Ok(running(&["A"]))).unwrap_err();
        assert!(error.to_string().contains("1 of 1 in use (a)"));
    }

    #[test]
    fn limit_read_once_under_fleet_lock_and_never_above_ceiling() {
        let layout = layout();
        with_manifest(&layout);
        set_configured(&layout, Some(2)).unwrap();
        // A concurrent `managed limit 1` landing after the read applies to the next admission.
        let _a = admit_with(&layout, "A", None, || {
            set_configured(&layout, Some(1)).unwrap();
            Ok(running(&["B"]))
        })
        .unwrap();
        admit_with(&layout, "C", None, || Ok(running(&["B"]))).unwrap_err();
        let mut manifest = read_manifest(&layout).unwrap();
        manifest["max_instances"] = 11.into();
        fs::write(&layout.manifest, serde_json::to_vec(&manifest).unwrap()).unwrap();
        admit_with(&layout, "C", Some(10), || Ok(Vec::new())).unwrap_err();
    }

    #[test]
    fn status_usage_does_not_wait_for_an_admission() {
        let layout = layout();
        lock_dir(&layout, LAUNCHES).unwrap();
        let _admission = lock_fleet(&layout, Duration::ZERO).unwrap();
        let started = Instant::now();
        let error = usage(&layout, Duration::ZERO).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn limit_refusal_is_structured_for_the_control_api() {
        let layout = layout();
        let error = admit_with(&layout, "C", Some(2), || Ok(running(&["A", "B"]))).unwrap_err();
        let message = error.to_string();
        let error = crate::control::ControlError::from(error);
        assert_eq!(error.kind, crate::control::ErrorKind::LimitReached);
        assert_eq!(error.in_use.unwrap(), ["a", "b"]);
        assert_eq!(error.limit, Some(2));
        assert_eq!(error.message, message);
        let back = io::Error::from(crate::control::ControlError::from(
            admit_with(&layout, "C", Some(2), || Ok(running(&["A", "B"]))).unwrap_err(),
        ));
        assert_eq!(back.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(back.to_string(), message);
    }

    #[test]
    fn launching_and_running_same_avd_count_once() {
        let layout = layout();
        let _marker = admit_with(&layout, "A", Some(2), || Ok(Vec::new())).unwrap();
        admit_with(&layout, "B", Some(2), || Ok(running(&["A"]))).unwrap();
    }

    #[test]
    fn stale_unlocked_markers_do_not_hold_capacity() {
        let layout = layout();
        let launches = lock_dir(&layout, LAUNCHES).unwrap();
        fs::write(launches.join(format!("{}.lock", avd_lock_id("old"))), b"").unwrap();
        fs::write(launches.join("garbage"), b"").unwrap();
        admit_with(&layout, "A", Some(1), || Ok(Vec::new())).unwrap();
    }

    #[test]
    fn unreadable_marker_counts_as_held() {
        let layout = layout();
        let launches = lock_dir(&layout, LAUNCHES).unwrap();
        fs::create_dir(launches.join("6f6464.lock")).unwrap();
        let error = admit_with(&layout, "A", Some(1), || Ok(Vec::new())).unwrap_err();
        assert!(error.to_string().contains("1 of 1"));
    }

    #[test]
    fn process_inspection_failure_refuses_admission() {
        let layout = layout();
        let error = admit_with(&layout, "A", Some(10), || {
            Err(io::Error::other("ps failed"))
        })
        .unwrap_err();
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
                    admit_with(&layout, &format!("avd{index}"), Some(3), || {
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
