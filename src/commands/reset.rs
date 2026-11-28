use crate::avd::{self, SnapshotMode};
use crate::lifecycle::{self, VerifiedEmulator};
use crate::managed::{self, ClearTarget, Layout};
use crate::{platform, slim};
use std::io;

const USAGE: &str = "usage: emutrim reset <AVD_NAME> [--yes] [--reservation-port=N]";

pub fn run(args: Vec<String>) -> io::Result<()> {
    let (name, yes, reservation_port) = parse_args(&args)?;
    if yes {
        return Ok(crate::control::reset(
            name,
            reservation_port,
            &lifecycle::print_progress,
        )?);
    }
    reset_avd(name, false, reservation_port, &lifecycle::print_progress)
}

/// Reset shared by the CLI and the fleet control API; without `yes` it only validates and
/// prints the plan. A confirmed reset is recorded as the AVD's operation.
pub(crate) fn reset_avd(
    name: &str,
    yes: bool,
    reservation_port: Option<u16>,
    progress: lifecycle::Sink<'_>,
) -> io::Result<()> {
    let layout = Layout::resolve()?;
    if !yes {
        let _lock = managed::lock_avd(&layout, name)?;
        return reset_locked(&layout, name, false, reservation_port, progress);
    }
    let operation = managed::operation::begin(&layout, name, managed::operation::Operation::Reset)?;
    operation.finish(reset_locked(
        &layout,
        name,
        true,
        reservation_port,
        progress,
    ))
}

fn reset_locked(
    layout: &Layout,
    name: &str,
    yes: bool,
    reservation_port: Option<u16>,
    progress: lifecycle::Sink<'_>,
) -> io::Result<()> {
    let layout = layout.clone();
    let pending = managed::reset::validate_named(&layout, name)?;
    let target = managed::resolve_managed_avd(&layout, name).map_err(|error| {
        if pending {
            io::Error::new(
                error.kind(),
                format!("pending reset for {name:?} cannot be resumed because managed ownership no longer validates: {error}; use emutrim managed clean --yes only if abandoning this environment is intended"),
            )
        } else {
            error
        }
    })?;
    let pending = managed::reset::validate_existing(&layout, &target)?;
    managed::check_target_not_running(&target, &layout, &managed::SystemClearOps)?;
    let info = avd::inspect_mode(name, true)?;
    avd::validate_ram(&info, info.ram_mb)?;
    if !info.image.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("managed system image not found: {}", info.image.display()),
        ));
    }
    let emulator = avd::emulator_path(&layout.sdk);
    if !emulator.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Emulator binary not found: {}", emulator.display()),
        ));
    }
    if !platform::supports_verified_integrated_start() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "reset requires verified process-to-console identity support",
        ));
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    avd::available_console_port()?;
    progress(lifecycle::Progress::ResetPlan { avd: name });
    if !yes {
        println!("No changes made. Re-run with --yes to reset.");
        return Ok(());
    }
    if pending {
        progress(lifecycle::Progress::RetryingPendingReset { avd: name });
    }
    let _launch_slot = managed::fleet::admit(&layout, name)?;
    execute_reset(
        &target,
        &SystemResetOps {
            layout: &layout,
            target: &target,
            reservation_port,
            progress,
        },
        progress,
    )
}

fn parse_args(args: &[String]) -> io::Result<(&str, bool, Option<u16>)> {
    let usage = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
    let (mut name, mut yes, mut port) = (None, false, None);
    for arg in args {
        if arg == "--yes" && !yes {
            yes = true;
        } else if let Some(value) = arg.strip_prefix("--reservation-port=") {
            let value: u16 = value.parse().map_err(|_| usage())?;
            if port.is_some() || !crate::reservation_schema::valid_port(value) {
                return Err(usage());
            }
            port = Some(value);
        } else if name.is_none() && safe_cli_name(arg) {
            name = Some(arg.as_str());
        } else {
            return Err(usage());
        }
    }
    Ok((name.ok_or_else(usage)?, yes, port))
}

fn safe_cli_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

trait ResetOps {
    fn persist_marker(&self) -> io::Result<()>;
    fn launch(&self) -> io::Result<VerifiedEmulator>;
    fn guest_state_absent(&self, serial: &str) -> io::Result<bool>;
    fn stop(&self, launched: &VerifiedEmulator) -> io::Result<()>;
    fn clear_marker(&self) -> io::Result<()>;
}

fn execute_reset(
    target: &ClearTarget,
    ops: &impl ResetOps,
    progress: lifecycle::Sink<'_>,
) -> io::Result<()> {
    ops.persist_marker()?;
    let launched = ops.launch()?;
    if launched.name != target.name() || avd::console_port(&launched.serial) != Some(launched.port)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "reset launch identity does not match managed target",
        ));
    }
    if !ops.guest_state_absent(&launched.serial)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "EmuTrim guest state remains after wipe; pending reset retained",
        ));
    }
    ops.stop(&launched)?;
    ops.clear_marker()?;
    progress(lifecycle::Progress::ResetComplete {
        avd: &launched.name,
    });
    Ok(())
}

struct SystemResetOps<'a> {
    layout: &'a Layout,
    target: &'a ClearTarget,
    reservation_port: Option<u16>,
    progress: lifecycle::Sink<'a>,
}

impl ResetOps for SystemResetOps<'_> {
    fn persist_marker(&self) -> io::Result<()> {
        managed::reset::create_or_verify(self.layout, self.target)
    }
    fn launch(&self) -> io::Result<VerifiedEmulator> {
        lifecycle::launch_and_wait(
            self.target.name().as_str(),
            None,
            lifecycle::LaunchOptions {
                progress: self.progress,
                snapshot: SnapshotMode::Reset,
                headless: false,
                managed: true,
                verify_process: true,
                timings: false,
                reservation_port: self.reservation_port,
                reservation_sha256: None,
            },
        )
    }
    fn guest_state_absent(&self, serial: &str) -> io::Result<bool> {
        state_is_absent(slim::inspect_state(crate::default_adb_addr(), serial)?)
    }
    fn stop(&self, launched: &VerifiedEmulator) -> io::Result<()> {
        crate::commands::stop::stop_launched(
            &launched.serial,
            &launched.name,
            launched.launch_pid,
        )?;
        if crate::platform::console_owner_pid(avd::console_port(&launched.serial).ok_or_else(
            || io::Error::new(io::ErrorKind::InvalidInput, "invalid reset emulator serial"),
        )?)?
        .is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "reset emulator console remains after shutdown",
            ));
        }
        Ok(())
    }
    fn clear_marker(&self) -> io::Result<()> {
        managed::reset::remove_after_success(self.layout, self.target)
    }
}

fn state_is_absent(state: Option<slim::state::State>) -> io::Result<bool> {
    if state.is_some() {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "EmuTrim guest state remains after wipe; pending reset retained",
        ))
    } else {
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fixture() -> (Layout, ClearTarget) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "emutrim-reset-command-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let managed = root.join("managed");
        let avd = managed.join("avd");
        let sdk = managed.join("sdk");
        fs::create_dir_all(avd.join("Alpha.avd")).unwrap();
        fs::create_dir_all(sdk.join("system-images/image")).unwrap();
        fs::write(
            avd.join("Alpha.ini"),
            format!("path={}\n", avd.join("Alpha.avd").display()),
        )
        .unwrap();
        let layout = Layout {
            root,
            managed: managed.clone(),
            sdk,
            avd,
            tmp: managed.join("tmp"),
            manifest: managed.join("manifest.json"),
        };
        fs::write(&layout.manifest, br#"{"schema":1,"avds":["Alpha"]}"#).unwrap();
        let target = managed::resolve_managed_avd(&layout, "Alpha").unwrap();
        (layout, target)
    }

    struct FakeReset {
        fail: Option<&'static str>,
        state_absent: bool,
        launch_name: &'static str,
        marker: Cell<bool>,
        events: RefCell<Vec<&'static str>>,
    }

    impl FakeReset {
        fn result(&self, stage: &'static str) -> io::Result<()> {
            if self.fail == Some(stage) {
                Err(io::Error::other(format!("injected {stage} failure")))
            } else {
                Ok(())
            }
        }
    }

    impl ResetOps for FakeReset {
        fn persist_marker(&self) -> io::Result<()> {
            self.events.borrow_mut().push("marker");
            self.result("marker")?;
            self.marker.set(true);
            Ok(())
        }
        fn launch(&self) -> io::Result<VerifiedEmulator> {
            self.events.borrow_mut().push("launch");
            self.result("launch")?;
            Ok(VerifiedEmulator {
                name: self.launch_name.into(),
                serial: "emulator-5554".into(),
                port: 5554,
                launch_pid: 42,
                process_start_identity: None,
                timing: crate::StartupTiming::default(),
            })
        }
        fn guest_state_absent(&self, _: &str) -> io::Result<bool> {
            self.events.borrow_mut().push("state");
            self.result("state")?;
            Ok(self.state_absent)
        }
        fn stop(&self, _: &VerifiedEmulator) -> io::Result<()> {
            self.events.borrow_mut().push("stop");
            self.result("stop")
        }
        fn clear_marker(&self) -> io::Result<()> {
            self.events.borrow_mut().push("clear");
            self.result("clear")?;
            self.marker.set(false);
            Ok(())
        }
    }

    fn fake(fail: Option<&'static str>, state_absent: bool) -> FakeReset {
        FakeReset {
            fail,
            state_absent,
            launch_name: "Alpha",
            marker: Cell::new(false),
            events: RefCell::new(Vec::new()),
        }
    }

    #[test]
    fn reset_arguments_require_one_safe_name_and_optional_yes() {
        assert_eq!(
            parse_args(&["Pixel_9".into()]).unwrap(),
            ("Pixel_9", false, None)
        );
        assert_eq!(
            parse_args(&["Pixel_9".into(), "--yes".into()]).unwrap(),
            ("Pixel_9", true, None)
        );
        assert_eq!(
            parse_args(&[
                "Pixel_9".into(),
                "--reservation-port=5574".into(),
                "--yes".into()
            ])
            .unwrap(),
            ("Pixel_9", true, Some(5574))
        );
        for args in [
            vec![],
            vec!["Pixel_9".into(), "--yes".into(), "--yes".into()],
            vec!["Pixel_9".into(), "--reservation-port=5575".into()],
            vec!["Pixel_9".into(), "--reservation-port=1".into()],
            vec!["Pixel_9".into(), "--reservation-port=x".into()],
            vec![
                "Pixel_9".into(),
                "--reservation-port=5574".into(),
                "--reservation-port=5576".into(),
            ],
            vec!["../external".into(), "--yes".into()],
            vec!["Pixel_9".into(), "--force".into()],
            vec!["A".into(), "B".into()],
        ] {
            assert!(parse_args(&args).is_err());
        }
    }

    #[test]
    fn marker_failure_prevents_any_launch() {
        let (layout, target) = fixture();
        let ops = fake(Some("marker"), true);
        assert!(execute_reset(&target, &ops, &|_| {}).is_err());
        assert_eq!(*ops.events.borrow(), ["marker"]);
        assert!(!ops.marker.get());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn reset_clears_marker_only_after_state_proof_and_exact_stop() {
        let (layout, target) = fixture();
        let ops = fake(None, true);
        assert!(execute_reset(&target, &ops, &|_| {}).is_ok());
        assert_eq!(
            *ops.events.borrow(),
            ["marker", "launch", "state", "stop", "clear"]
        );
        assert!(!ops.marker.get());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn mismatched_launch_identity_retains_marker_before_guest_inspection() {
        let (layout, target) = fixture();
        let mut ops = fake(None, true);
        ops.launch_name = "Other";
        assert!(execute_reset(&target, &ops, &|_| {}).is_err());
        assert_eq!(*ops.events.borrow(), ["marker", "launch"]);
        assert!(ops.marker.get());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn only_absent_guest_state_is_reset_proof() {
        assert!(state_is_absent(None).unwrap());
        assert!(state_is_absent(Some(slim::state::State::default())).is_err());
    }

    #[test]
    fn launch_state_stop_and_marker_failures_keep_pending_marker() {
        for (fail, state_absent, expected) in [
            (Some("launch"), true, ["marker", "launch"].as_slice()),
            (
                Some("state"),
                true,
                ["marker", "launch", "state"].as_slice(),
            ),
            (None, false, ["marker", "launch", "state"].as_slice()),
            (
                Some("stop"),
                true,
                ["marker", "launch", "state", "stop"].as_slice(),
            ),
            (
                Some("clear"),
                true,
                ["marker", "launch", "state", "stop", "clear"].as_slice(),
            ),
        ] {
            let (layout, target) = fixture();
            let ops = fake(fail, state_absent);
            assert!(execute_reset(&target, &ops, &|_| {}).is_err());
            assert_eq!(*ops.events.borrow(), expected);
            assert!(ops.marker.get());
            fs::remove_dir_all(layout.root).unwrap();
        }
    }
}
