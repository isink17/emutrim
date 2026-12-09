#[cfg(any(
    windows,
    all(target_os = "macos", target_arch = "aarch64"),
    not(any(windows, all(target_os = "macos", target_arch = "aarch64")))
))]
use crate::adb::protocol::remaining_until;
#[cfg(any(
    windows,
    all(target_os = "macos", target_arch = "aarch64"),
    not(any(windows, all(target_os = "macos", target_arch = "aarch64")))
))]
use crate::adb::shell::shell_v2_with_timeout;
#[cfg(any(
    windows,
    all(target_os = "macos", target_arch = "aarch64"),
    not(any(windows, all(target_os = "macos", target_arch = "aarch64")))
))]
use crate::{adb, slim};
use crate::{avd, platform};
use std::io;
use std::process::Child;
use std::thread;
use std::time::{Duration, Instant};

pub(crate) struct VerifiedEmulator {
    pub name: String,
    pub serial: String,
    pub port: u16,
    pub launch_pid: u32,
    pub timing: crate::StartupTiming,
}

/// Lifecycle progress for whoever drives the launch: the CLI prints it, other callers may
/// ignore it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Progress<'a> {
    Launched { avd: &'a str, serial: &'a str },
    WaitingForTransport,
    WaitingForBoot,
    ResetPlan { avd: &'a str },
    RetryingPendingReset { avd: &'a str },
    ResetComplete { avd: &'a str },
}

pub(crate) type Sink<'s> = &'s dyn Fn(Progress<'_>);

/// The CLI's progress output.
pub(crate) fn print_progress(event: Progress<'_>) {
    match event {
        Progress::Launched { avd, serial } => println!("started {avd} as {serial}"),
        Progress::WaitingForTransport => println!("waiting for ADB transport..."),
        Progress::WaitingForBoot => println!("waiting for Android boot..."),
        Progress::ResetPlan { avd } => {
            println!("Reset plan for managed AVD {avd:?}:");
            println!("  preserve AVD definition, managed SDK/system image, and SD-card image");
            println!("  launch with -wipe-data -no-snapshot-load");
            println!("  wait for verified boot; prove EmuTrim guest state is absent");
            println!("  stop exact emulator and leave AVD stopped");
        }
        Progress::RetryingPendingReset { avd } => println!("retrying pending reset for {avd}"),
        Progress::ResetComplete { avd } => println!("reset complete; {avd} is stopped"),
    }
}

pub(crate) struct LaunchOptions<'s> {
    pub progress: Sink<'s>,
    pub snapshot: avd::SnapshotMode,
    pub headless: bool,
    pub managed: bool,
    pub verify_process: bool,
    pub timings: bool,
    pub reservation_port: Option<u16>,
    pub reservation_sha256: Option<String>,
}

pub(crate) fn launch_and_wait(
    name: &str,
    requested_ram: Option<u32>,
    options: LaunchOptions,
) -> io::Result<VerifiedEmulator> {
    let LaunchOptions {
        progress,
        snapshot,
        headless,
        managed,
        verify_process,
        timings,
        reservation_port,
        reservation_sha256,
    } = options;
    let diagnostics = if managed {
        match crate::managed::Layout::resolve()
            .and_then(|layout| crate::launch_diagnostics::Attempt::begin(&layout, name))
        {
            Ok(attempt) => Some(attempt),
            Err(error) => {
                eprintln!("launch diagnostics unavailable: {error}");
                None
            }
        }
    } else {
        None
    };
    let result = (|| {
        let info = avd::inspect_mode(name, managed)?;
        let ram = requested_ram.unwrap_or(info.ram_mb);
        if (verify_process || cfg!(all(target_os = "macos", target_arch = "aarch64")))
            && !platform::supports_verified_integrated_start()
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "integrated launch requires verified process-to-console identity support",
            ));
        }
        #[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
        {
            let prepared = avd::prepare_start_mode(name, ram, snapshot, headless, managed)
                .map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("launch preparation failed before reservation intent: {error}"),
                    )
                })?;
            let config_path = avd::config_path_mode(name, managed)
                .and_then(|path| path.canonicalize())
                .map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("AVD reservation identity failed before intent: {error}"),
                    )
                })?;
            run_reserved_launch(
                prepared,
                name,
                &config_path,
                timings,
                progress,
                reservation_port,
                reservation_sha256.as_deref(),
                diagnostics.as_ref(),
            )
        }
        #[cfg(not(any(windows, all(target_os = "macos", target_arch = "aarch64"))))]
        {
            if reservation_port.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "exact reservation-port selection requires the native reservation backend",
                ));
            }
            if reservation_sha256.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "reservation record hash authorization requires the Windows backend",
                ));
            }
            let prepared = avd::prepare_start_mode(name, ram, snapshot, headless, managed)?;
            let port = avd::available_console_port()?;
            let serial = format!("emulator-{port}");
            let command = prepared.command(port, diagnostics.as_ref())?;
            let args = command.args();
            if let Some(attempt) = diagnostics.as_ref() {
                attempt.launch_args(port, &args);
            }
            run_owned_launch(
                || {
                    let child = command.spawn()?;
                    if let Some(attempt) = diagnostics.as_ref() {
                        attempt.process(child.id(), None);
                        attempt.process_group(child.id());
                    }
                    Ok(child)
                },
                |child| {
                    wait_for_launch(
                        child,
                        name,
                        serial,
                        port,
                        verify_process,
                        |owner, launch| {
                            if verify_process {
                                platform::belongs_to_launch(owner, launch)
                            } else {
                                Ok(true)
                            }
                        },
                        timings,
                        progress,
                        diagnostics.as_ref(),
                    )
                },
            )
        }
    })();
    if let Some(attempt) = diagnostics.as_ref() {
        attempt.finish(result)
    } else {
        result
    }
}

#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
#[allow(clippy::too_many_arguments)]
fn run_reserved_launch(
    prepared: avd::PreparedLaunch,
    name: &str,
    config_path: &std::path::Path,
    timings: bool,
    progress: Sink<'_>,
    requested_port: Option<u16>,
    expected_record_sha256: Option<&str>,
    diagnostics: Option<&crate::launch_diagnostics::Attempt>,
) -> io::Result<VerifiedEmulator> {
    use crate::reservation_acquisition::{native_namespace_path, Namespace};
    use crate::reservation_schema::AvdIdentity;

    let namespace_path = native_namespace_path().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("reservation namespace unavailable or unsafe: {error}"),
        )
    })?;
    let namespace = Namespace::open(&namespace_path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("reservation namespace unsafe: {error}"),
        )
    })?;
    let identity = AvdIdentity {
        name: name.into(),
        path: config_path
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "AVD config has no parent"))?
            .to_path_buf(),
    };
    let mut skipped = SkippedPairs::default();
    let candidates = reservation_candidates(requested_port);
    for port in candidates.iter().copied() {
        #[cfg(windows)]
        let acquisition = match expected_record_sha256 {
            Some(hash) => namespace.acquire_authorized(port, identity.clone(), hash),
            None => namespace.acquire(port, identity.clone()),
        };
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let acquisition = if expected_record_sha256.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "reservation record hash authorization requires the Windows backend",
            ));
        } else {
            namespace.acquire(port, identity.clone())
        };
        let mut reservation = match acquisition {
            Ok(reservation) => reservation,
            Err(error) if expected_record_sha256.is_some() => {
                return Err(io::Error::new(
                    error.kind(),
                    format!(
                        "authorized exact-pair acquisition refused; no fallback attempted: {error}"
                    ),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                skipped.count(&error);
                continue;
            }
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("reservation namespace unsafe: {error}"),
                ))
            }
        };
        if !confirm_reserved_candidate(
            &mut reservation,
            |reservation| reservation.confirm_sockets(),
            |reservation| reservation.abort_before_intent(),
            &mut skipped.socket_occupied,
            |reservation, error| quarantine_error(reservation, error),
        )? {
            continue;
        }
        let serial = format!("emulator-{port}");
        #[cfg(windows)]
        {
            let command = prepared.command(port, diagnostics)?;
            let args = command.args();
            if let Some(attempt) = diagnostics {
                attempt.launch_args(port, &args);
            }
            let job = platform::PersistentJob::create_unique()?;
            if let Some(attempt) = diagnostics {
                attempt.job_generation(job.generation());
            }
            return run_reserved_job_transaction(
                &mut reservation,
                &job,
                || {
                    let child = command.spawn_in_job(&job, timings)?;
                    if let Some(attempt) = diagnostics {
                        attempt.process(child.id(), Some(child.creation_ticks().to_string()));
                    }
                    Ok(child)
                },
                |child| {
                    wait_for_job_launch(
                        child,
                        name,
                        serial,
                        port,
                        &job,
                        timings,
                        progress,
                        diagnostics,
                    )
                },
            );
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let command = prepared.command(port, diagnostics)?;
            let args = command.args();
            if let Some(attempt) = diagnostics {
                attempt.launch_args(port, &args);
            }
            return run_reserved_transaction(
                &mut reservation,
                || {
                    let child = command.spawn()?;
                    if let Some(attempt) = diagnostics {
                        let identity = platform::ProcessWatch::open(child.id())
                            .ok()
                            .map(|watch| watch.start_time().to_owned());
                        attempt.process(child.id(), identity);
                        attempt.process_group(child.id());
                    }
                    Ok(child)
                },
                |child| {
                    let verified = wait_for_launch(
                        child,
                        name,
                        serial,
                        port,
                        true,
                        platform::belongs_to_launch,
                        timings,
                        progress,
                        diagnostics,
                    )?;
                    let owner = platform::launch_console_owner(port, verified.launch_pid)?;
                    let owner = crate::reservation_schema::MacosProcessIdentity {
                        pid: owner.pid(),
                        start_time: owner.start_time().into(),
                    };
                    Ok((verified, owner))
                },
            );
        }
    }
    Err(skipped.exhausted(requested_port.is_some(), candidates.len()))
}

/// Pairs skipped during one acquisition pass, by the reason acquisition proved.
#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
#[derive(Debug, Default)]
struct SkippedPairs {
    quarantined: usize,
    lock_held: usize,
    post_intent: usize,
    unclassified: usize,
    socket_occupied: usize,
}

#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
impl SkippedPairs {
    fn count(&mut self, error: &io::Error) {
        use crate::reservation_acquisition::Unavailable;
        *match Unavailable::of(error) {
            Some(Unavailable::Quarantined) => &mut self.quarantined,
            Some(Unavailable::LockHeld) => &mut self.lock_held,
            Some(Unavailable::PostIntent) => &mut self.post_intent,
            None => &mut self.unclassified,
        } += 1;
    }

    fn exhausted(&self, explicit: bool, candidates: usize) -> io::Error {
        let scope = if explicit {
            "the explicitly requested pair"
        } else {
            "the supported pool"
        };
        let mut reasons = format!(
            "{} quarantined, {} locked by another reservation holder, {} socket-occupied",
            self.quarantined, self.lock_held, self.socket_occupied
        );
        if self.post_intent > 0 {
            reasons.push_str(&format!(", {} post-intent", self.post_intent));
        }
        if self.unclassified > 0 {
            reasons.push_str(&format!(
                ", {} unavailable (unclassified)",
                self.unclassified
            ));
        }
        let mut message = format!(
            "no safe Emulator console/ADB reservation available in {scope} ({candidates} pair(s): {reasons})"
        );
        if self.quarantined > 0 {
            message.push_str(
                "; quarantined reservations were not reclaimed automatically (inspect with `emutrim devices`)",
            );
        }
        io::Error::new(io::ErrorKind::AddrNotAvailable, message)
    }
}

#[cfg(any(test, windows, all(target_os = "macos", target_arch = "aarch64")))]
fn confirm_reserved_candidate<R>(
    reservation: &mut R,
    confirm: impl FnOnce(&mut R) -> io::Result<()>,
    abort: impl FnOnce(&mut R) -> io::Result<()>,
    occupied: &mut usize,
    quarantine: impl FnOnce(&mut R, io::Error) -> io::Error,
) -> io::Result<bool> {
    match confirm(reservation) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            *occupied += 1;
            abort(reservation)?;
            Ok(false)
        }
        Err(error) => Err(quarantine(
            reservation,
            io::Error::new(
                error.kind(),
                format!("socket confirmation failed; pair quarantined: {error}"),
            ),
        )),
    }
}

#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
fn reservation_candidates(requested_port: Option<u16>) -> Vec<u16> {
    requested_port.map_or_else(
        || {
            (crate::reservation_schema::FIRST_CONSOLE_PORT
                ..=crate::reservation_schema::LAST_CONSOLE_PORT)
                .step_by(2)
                .collect()
        },
        |port| vec![port],
    )
}

#[cfg(windows)]
fn run_reserved_job_transaction<T>(
    reservation: &mut crate::reservation_acquisition::Reservation<'_>,
    job: &platform::PersistentJob,
    spawn: impl FnOnce() -> io::Result<platform::OwnedProcess>,
    verify: impl FnOnce(&mut platform::OwnedProcess) -> io::Result<T>,
) -> io::Result<T> {
    let mut launch = match persist_intent_then_spawn(
        || reservation.launch_intent_for_job(job.generation()),
        spawn,
    ) {
        Ok(launch) => launch,
        Err(IntentSpawnError::Intent(primary) | IntentSpawnError::Spawn(primary)) => {
            return Err(quarantine_error(reservation, primary));
        }
    };
    if let Err(primary) =
        reservation.spawned_unverified_with_identity(launch.id(), launch.creation_ticks())
    {
        let cleanup = cleanup_owned_launch(&mut launch);
        return Err(quarantine_error(
            reservation,
            append_error(primary, cleanup.err()),
        ));
    }
    match verify(&mut launch) {
        Ok(value) => match reservation.verified_active() {
            Ok(()) => Ok(value),
            Err(primary) => {
                let cleanup = cleanup_owned_launch(&mut launch);
                Err(quarantine_error(
                    reservation,
                    append_error(primary, cleanup.err()),
                ))
            }
        },
        Err(primary) => {
            let cleanup = cleanup_owned_launch(&mut launch);
            Err(quarantine_error(
                reservation,
                append_error(primary, cleanup.err()),
            ))
        }
    }
}

#[cfg(any(test, windows, all(target_os = "macos", target_arch = "aarch64")))]
enum IntentSpawnError {
    Intent(io::Error),
    Spawn(io::Error),
}

#[cfg(any(test, windows))]
fn persist_intent_then_spawn<T>(
    persist_intent: impl FnOnce() -> io::Result<()>,
    spawn: impl FnOnce() -> io::Result<T>,
) -> Result<T, IntentSpawnError> {
    persist_intent_then_spawn_with_hook(persist_intent, spawn, || {})
}

#[cfg(any(test, windows, all(target_os = "macos", target_arch = "aarch64")))]
fn persist_intent_then_spawn_with_hook<T>(
    persist_intent: impl FnOnce() -> io::Result<()>,
    spawn: impl FnOnce() -> io::Result<T>,
    before_spawn: impl FnOnce(),
) -> Result<T, IntentSpawnError> {
    persist_intent().map_err(IntentSpawnError::Intent)?;
    before_spawn();
    spawn().map_err(IntentSpawnError::Spawn)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) fn run_reserved_transaction<L: OwnedLaunch, T>(
    reservation: &mut crate::reservation_acquisition::Reservation<'_>,
    spawn: impl FnOnce() -> io::Result<L>,
    verify: impl FnOnce(&mut L) -> io::Result<(T, crate::reservation_schema::MacosProcessIdentity)>,
) -> io::Result<T> {
    run_reserved_transaction_with_hook(reservation, spawn, verify, || {})
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) fn run_reserved_transaction_with_hook<L: OwnedLaunch, T>(
    reservation: &mut crate::reservation_acquisition::Reservation<'_>,
    spawn: impl FnOnce() -> io::Result<L>,
    verify: impl FnOnce(&mut L) -> io::Result<(T, crate::reservation_schema::MacosProcessIdentity)>,
    before_spawn: impl FnOnce(),
) -> io::Result<T> {
    let mut launch = match persist_intent_then_spawn_with_hook(
        || reservation.launch_intent(),
        spawn,
        before_spawn,
    ) {
        Ok(launch) => launch,
        Err(IntentSpawnError::Intent(primary)) => {
            return Err(quarantine_error(
                reservation,
                io::Error::new(
                    primary.kind(),
                    format!("failed to persist launch intent; Emulator was not spawned: {primary}"),
                ),
            ));
        }
        Err(IntentSpawnError::Spawn(primary)) => {
            return Err(quarantine_error(reservation, primary));
        }
    };
    if let Err(primary) = reservation.spawned_unverified() {
        let cleanup = cleanup_owned_launch(&mut launch);
        return Err(quarantine_error(
            reservation,
            append_error(primary, cleanup.err()),
        ));
    }
    match verify(&mut launch) {
        Ok((verified, owner)) => match reservation.verified_active(owner) {
            Ok(()) => Ok(verified),
            Err(primary) => {
                let cleanup = cleanup_owned_launch(&mut launch);
                Err(quarantine_error(
                    reservation,
                    append_error(primary, cleanup.err()),
                ))
            }
        },
        Err(primary) => {
            let cleanup = cleanup_owned_launch(&mut launch);
            Err(quarantine_error(
                reservation,
                append_error(primary, cleanup.err()),
            ))
        }
    }
}

#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
fn append_error(primary: io::Error, secondary: Option<io::Error>) -> io::Error {
    match secondary {
        Some(secondary) => io::Error::new(primary.kind(), format!("{primary}; {secondary}")),
        None => primary,
    }
}

#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
fn quarantine_error(
    reservation: &mut crate::reservation_acquisition::Reservation<'_>,
    primary: io::Error,
) -> io::Error {
    match reservation.quarantine() {
        Ok(()) => io::Error::new(
            primary.kind(),
            format!("{primary}; reservation quarantined"),
        ),
        Err(quarantine) => io::Error::new(
            primary.kind(),
            format!("{primary}; quarantine persistence failed: {quarantine}"),
        ),
    }
}

const LAUNCH_CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);

/// Process tree created by one `emulator` spawn; only this launch's own processes are targeted.
pub(crate) trait OwnedLaunch {
    fn terminate_descendants(&mut self) -> io::Result<()>;
    fn terminate_launcher(&mut self) -> io::Result<()>;
}

impl OwnedLaunch for Child {
    fn terminate_descendants(&mut self) -> io::Result<()> {
        // The unreleased Child handle keeps the launch PID from being reused.
        platform::terminate_launch_descendants(self.id(), LAUNCH_CLEANUP_TIMEOUT)
    }

    fn terminate_launcher(&mut self) -> io::Result<()> {
        if self.try_wait()?.is_none() {
            if let Err(error) = self.kill() {
                if self.try_wait()?.is_none() {
                    return Err(error);
                }
            }
        }
        let deadline = Instant::now() + LAUNCH_CLEANUP_TIMEOUT;
        while self.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("launched emulator process {} did not exit", self.id()),
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    not(any(windows, all(target_os = "macos", target_arch = "aarch64")))
))]
trait LaunchProcess {
    fn id(&self) -> u32;
    fn is_running(&mut self) -> io::Result<bool>;
    fn exit_status(&mut self) -> io::Result<Option<crate::launch_diagnostics::ChildExitStatus>>;
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    not(any(windows, all(target_os = "macos", target_arch = "aarch64")))
))]
impl LaunchProcess for Child {
    fn id(&self) -> u32 {
        Child::id(self)
    }
    fn is_running(&mut self) -> io::Result<bool> {
        Ok(self.try_wait()?.is_none())
    }
    fn exit_status(&mut self) -> io::Result<Option<crate::launch_diagnostics::ChildExitStatus>> {
        let Some(status) = self.try_wait()? else {
            return Ok(None);
        };
        let status = if let Some(code) = status.code() {
            crate::launch_diagnostics::ChildExitStatus::Code(code as u32)
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                status
                    .signal()
                    .map(crate::launch_diagnostics::ChildExitStatus::Signal)
                    .unwrap_or(crate::launch_diagnostics::ChildExitStatus::Unknown)
            }
            #[cfg(not(unix))]
            {
                crate::launch_diagnostics::ChildExitStatus::Unknown
            }
        };
        Ok(Some(status))
    }
}

#[cfg(windows)]
impl OwnedLaunch for platform::OwnedProcess {
    fn terminate_descendants(&mut self) -> io::Result<()> {
        self.terminate_job()?;
        let deadline = Instant::now() + LAUNCH_CLEANUP_TIMEOUT;
        while self.active_job_processes()? != 0 {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "persistent Job did not quiesce after termination",
                ));
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn terminate_launcher(&mut self) -> io::Result<()> {
        let deadline = Instant::now() + LAUNCH_CLEANUP_TIMEOUT;
        while self.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("launched emulator process {} did not exit", self.id()),
                ));
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}

/// Spawn failures own nothing; failures after spawn clean up the owned launch and keep the
/// launch error primary.
#[cfg(any(
    test,
    not(any(windows, all(target_os = "macos", target_arch = "aarch64")))
))]
fn run_owned_launch<L: OwnedLaunch, T>(
    spawn: impl FnOnce() -> io::Result<L>,
    wait: impl FnOnce(&mut L) -> io::Result<T>,
) -> io::Result<T> {
    let mut launch = spawn()?;
    wait(&mut launch).map_err(|primary| match cleanup_owned_launch(&mut launch) {
        Ok(()) => {
            eprintln!("stopped emulator processes from failed launch");
            primary
        }
        Err(cleanup) => io::Error::new(
            primary.kind(),
            format!("{primary}; failed launch cleanup error: {cleanup}"),
        ),
    })
}

fn cleanup_owned_launch(launch: &mut impl OwnedLaunch) -> io::Result<()> {
    let descendants = launch.terminate_descendants();
    let launcher = launch.terminate_launcher();
    let stragglers = if descendants.is_ok() {
        launch.terminate_descendants()
    } else {
        Ok(())
    };
    let errors: Vec<_> = [descendants, launcher, stragglers]
        .into_iter()
        .filter_map(Result::err)
        .collect();
    match errors.as_slice() {
        [] => Ok(()),
        [first, ..] => Err(io::Error::new(
            first.kind(),
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; "),
        )),
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    not(any(windows, all(target_os = "macos", target_arch = "aarch64")))
))]
#[allow(clippy::too_many_arguments)]
fn wait_for_launch<P: LaunchProcess>(
    child: &mut P,
    name: &str,
    serial: String,
    port: u16,
    verify_process: bool,
    owns_process: impl Fn(u32, u32) -> io::Result<bool>,
    timings: bool,
    progress: Sink<'_>,
    diagnostics: Option<&crate::launch_diagnostics::Attempt>,
) -> io::Result<VerifiedEmulator> {
    let launch_pid = child.id();
    let process_start_identity = {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            platform::ProcessWatch::open(launch_pid)
                .ok()
                .map(|watch| watch.start_time().to_owned())
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                platform::diagnostic_process_start_identity(launch_pid)
                    .ok()
                    .flatten()
            }
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            {
                None
            }
        }
    };
    if let Some(attempt) = diagnostics {
        attempt.process(launch_pid, process_start_identity.clone());
    }
    let mut timing = crate::StartupTiming {
        capture: timings,
        launched: Some(Instant::now()),
        ..crate::StartupTiming::default()
    };
    progress(Progress::Launched {
        avd: name,
        serial: &serial,
    });
    progress(Progress::WaitingForTransport);
    let deadline = Instant::now() + Duration::from_secs(120);
    let ready = crate::wait_for_transport_with(
        &serial,
        deadline,
        |deadline| adb::track::devices_with_timeout(crate::default_adb_addr(), deadline),
        || {
            if !verify_process {
                return Ok(Some(true));
            }
            match platform::console_owner_pid(port)? {
                Some(owner) => Ok(Some(owns_process(owner, launch_pid)?)),
                None => Ok(None),
            }
        },
        |deadline| {
            let running = child.is_running()?;
            let console = remaining_until(deadline).is_ok()
                && avd::console::avd_name_until(port, deadline).is_ok_and(|actual| actual == name);
            Ok((running, console))
        },
        |remaining| thread::sleep(remaining.min(Duration::from_millis(500))),
        &mut timing,
    );
    let ready = match ready {
        Ok(ready) => ready,
        Err(error) => {
            if let Ok(Some(status)) = child.exit_status() {
                let detail = match status {
                    crate::launch_diagnostics::ChildExitStatus::Code(code) => {
                        if let Some(attempt) = diagnostics {
                            attempt
                                .child_exit(crate::launch_diagnostics::ChildExitStatus::Code(code));
                        }
                        format!(" (exit code 0x{code:08x} / {code})")
                    }
                    crate::launch_diagnostics::ChildExitStatus::Signal(signal) => {
                        if let Some(attempt) = diagnostics {
                            attempt.child_exit(crate::launch_diagnostics::ChildExitStatus::Signal(
                                signal,
                            ));
                        }
                        format!(" (terminated by signal {signal})")
                    }
                    crate::launch_diagnostics::ChildExitStatus::Unknown => {
                        if let Some(attempt) = diagnostics {
                            attempt.child_exit(crate::launch_diagnostics::ChildExitStatus::Unknown);
                        }
                        String::new()
                    }
                };
                return Err(io::Error::new(error.kind(), format!("{error}{detail}")));
            }
            return Err(error);
        }
    };
    if timing.console.is_none() {
        if timings {
            eprintln!("startup timing: {}", timing.format());
        }
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("timed out waiting for authenticated console for {name}"),
        ));
    }
    if !ready {
        if timings {
            eprintln!("startup timing: {}", timing.format());
        }
        return Err(crate::transport_timeout_error(
            &serial,
            child.is_running()?,
            timing.state.as_deref(),
            timing.error.as_deref(),
        ));
    }
    let qemu = shell_v2_with_timeout(
        crate::default_adb_addr(),
        &serial,
        "getprop ro.kernel.qemu",
        Instant::now() + Duration::from_secs(3),
    )?;
    if qemu.status != 0 || !slim::is_emulator(&serial, &qemu.stdout) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("requested launch did not verify as emulator transport {serial}"),
        ));
    }

    progress(Progress::WaitingForBoot);
    let deadline = Instant::now() + Duration::from_secs(120);
    let boot = crate::wait_for_boot_until(
        &serial,
        deadline,
        |deadline| {
            let ready = crate::adb::shell::boot_completed_with_timeout(
                crate::default_adb_addr(),
                &serial,
                deadline,
            );
            if matches!(&ready, Ok(true)) {
                timing.boot = Some(Instant::now());
            }
            ready
        },
        || child.is_running(),
        |remaining| thread::sleep(remaining.min(Duration::from_millis(500))),
        || {},
    )?;
    match boot {
        crate::BootWait::Ready => {}
        crate::BootWait::TimedOut => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("Android boot timed out on {serial}; guest was not modified"),
            ));
        }
        crate::BootWait::ProcessExited => {
            if let Some(status) = child.exit_status().ok().flatten() {
                let detail = match &status {
                    crate::launch_diagnostics::ChildExitStatus::Code(code) => {
                        format!(" (exit code 0x{code:08x} / {code})")
                    }
                    crate::launch_diagnostics::ChildExitStatus::Signal(signal) => {
                        format!(" (terminated by signal {signal})")
                    }
                    crate::launch_diagnostics::ChildExitStatus::Unknown => String::new(),
                };
                if let Some(attempt) = diagnostics {
                    attempt.child_exit(status);
                }
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "emulator process exited before Android boot completed on {serial}{detail}"
                    ),
                ));
            }
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("emulator process exited before Android boot completed on {serial}"),
            ));
        }
    }
    Ok(VerifiedEmulator {
        name: name.into(),
        serial,
        port,
        launch_pid,
        timing,
    })
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn wait_for_job_launch(
    child: &mut platform::OwnedProcess,
    name: &str,
    serial: String,
    port: u16,
    job: &platform::PersistentJob,
    timings: bool,
    progress: Sink<'_>,
    diagnostics: Option<&crate::launch_diagnostics::Attempt>,
) -> io::Result<VerifiedEmulator> {
    let launch_pid = child.id();
    let process_start_identity = Some(child.creation_ticks().to_string());
    if let Some(attempt) = diagnostics {
        attempt.process(launch_pid, process_start_identity.clone());
    }
    let mut timing = crate::StartupTiming {
        capture: timings,
        launched: Some(Instant::now()),
        ..crate::StartupTiming::default()
    };
    progress(Progress::Launched {
        avd: name,
        serial: &serial,
    });
    progress(Progress::WaitingForTransport);
    let deadline = Instant::now() + Duration::from_secs(120);
    let ready = wait_for_job_transport_with(
        &serial,
        deadline,
        |deadline| adb::track::devices_with_timeout(crate::default_adb_addr(), deadline),
        || Ok(Some(true)),
        |deadline| {
            let status = child.try_wait()?;
            let console = remaining_until(deadline).is_ok()
                && avd::console::avd_name_until(port, deadline).is_ok_and(|actual| actual == name);
            Ok((status, console))
        },
        |remaining| thread::sleep(remaining.min(Duration::from_millis(500))),
        &mut timing,
    )
    .map_err(|error| {
        let tail = child
            .diagnostic_tail()
            .or_else(|| diagnostics.and_then(|attempt| attempt.output_tail().ok()));
        with_job_diagnostic_tail(error, tail, child.diagnostic_read_error())
    });
    let ready = match ready {
        Ok(ready) => ready,
        Err(error) => {
            if let Ok(Some(code)) = child.try_wait() {
                if let Some(attempt) = diagnostics {
                    attempt.child_exit(crate::launch_diagnostics::ChildExitStatus::Code(code));
                }
            }
            return Err(error);
        }
    };
    if timing.console.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("timed out waiting for authenticated console for {name}"),
        ));
    }
    if !ready {
        return match child.try_wait()? {
            Some(exit_code) => {
                if let Some(attempt) = diagnostics {
                    attempt.child_exit(crate::launch_diagnostics::ChildExitStatus::Code(exit_code));
                }
                let error = job_launch_exit_error(&serial, exit_code);
                let tail = child
                    .diagnostic_tail()
                    .or_else(|| diagnostics.and_then(|attempt| attempt.output_tail().ok()));
                Err(with_job_diagnostic_tail(
                    error,
                    tail,
                    child.diagnostic_read_error(),
                ))
            }
            None => Err(crate::transport_timeout_error(
                &serial,
                true,
                timing.state.as_deref(),
                timing.error.as_deref(),
            )),
        };
    }
    let listener = child
        .listener_identity(port)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "console listener disappeared"))?;
    if !listener.belongs_to(job)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "authenticated console listener is outside this launch Job",
        ));
    }
    if !child.listener_still_owned(port, &listener)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "authenticated console listener ownership changed during verification",
        ));
    }
    let qemu = shell_v2_with_timeout(
        crate::default_adb_addr(),
        &serial,
        "getprop ro.kernel.qemu",
        Instant::now() + Duration::from_secs(3),
    )?;
    if qemu.status != 0 || !slim::is_emulator(&serial, &qemu.stdout) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("requested launch did not verify as emulator transport {serial}"),
        ));
    }

    progress(Progress::WaitingForBoot);
    let deadline = Instant::now() + Duration::from_secs(120);
    let boot = wait_for_job_boot_with(
        &serial,
        deadline,
        |deadline| {
            let ready = crate::adb::shell::boot_completed_with_timeout(
                crate::default_adb_addr(),
                &serial,
                deadline,
            );
            if matches!(&ready, Ok(true)) {
                timing.boot = Some(Instant::now());
            }
            ready
        },
        || child.try_wait(),
        |remaining| thread::sleep(remaining.min(Duration::from_millis(500))),
        || {},
    )
    .map_err(|error| {
        let tail = child
            .diagnostic_tail()
            .or_else(|| diagnostics.and_then(|attempt| attempt.output_tail().ok()));
        with_job_diagnostic_tail(error, tail, child.diagnostic_read_error())
    });
    let boot = match boot {
        Ok(boot) => boot,
        Err(error) => {
            if let Ok(Some(code)) = child.try_wait() {
                if let Some(attempt) = diagnostics {
                    attempt.child_exit(crate::launch_diagnostics::ChildExitStatus::Code(code));
                }
            }
            return Err(error);
        }
    };
    match boot {
        crate::BootWait::Ready => {}
        crate::BootWait::TimedOut => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("Android boot timed out on {serial}; guest was not modified"),
            ));
        }
        crate::BootWait::ProcessExited => {
            if let Some(code) = child.try_wait()? {
                if let Some(attempt) = diagnostics {
                    attempt.child_exit(crate::launch_diagnostics::ChildExitStatus::Code(code));
                }
            }
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("emulator process exited before Android boot completed on {serial}"),
            ));
        }
    }
    Ok(VerifiedEmulator {
        name: name.into(),
        serial,
        port,
        launch_pid,
        timing,
    })
}

#[cfg(any(windows, test))]
fn wait_for_job_transport_with(
    serial: &str,
    deadline: Instant,
    snapshot: impl FnMut(Instant) -> io::Result<Vec<crate::adb::track::DeviceState>>,
    owns_port: impl FnMut() -> io::Result<Option<bool>>,
    mut process_and_console: impl FnMut(Instant) -> io::Result<(Option<u32>, bool)>,
    pause: impl FnMut(Duration),
    timing: &mut crate::StartupTiming,
) -> io::Result<bool> {
    let mut observed_exit_code = None;
    let result = crate::wait_for_transport_with(
        serial,
        deadline,
        snapshot,
        owns_port,
        |deadline| {
            let (status, console_ready) = process_and_console(deadline)?;
            if let Some(exit_code) = status {
                observed_exit_code = Some(exit_code);
            }
            Ok((status.is_none(), console_ready))
        },
        pause,
        timing,
    );
    match result {
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && error.to_string()
                    == "emulator process exited before ADB transport became ready" =>
        {
            match observed_exit_code {
                Some(exit_code) => Err(job_launch_exit_error(serial, exit_code)),
                None => Err(error),
            }
        }
        result => result,
    }
}

#[cfg(any(windows, test))]
fn job_launch_exit_error(serial: &str, exit_code: u32) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!(
            "{serial}: emulator process exited before ADB transport became ready (exit code 0x{exit_code:08x} / {exit_code})"
        ),
    )
}

#[cfg(any(windows, test))]
fn wait_for_job_boot_with(
    serial: &str,
    deadline: Instant,
    check_boot: impl FnMut(Instant) -> io::Result<bool>,
    mut process_status: impl FnMut() -> io::Result<Option<u32>>,
    pause: impl FnMut(Duration),
    on_ready: impl FnOnce(),
) -> io::Result<crate::BootWait> {
    let mut observed_exit_code = None;
    let result = crate::wait_for_boot_until(
        serial,
        deadline,
        check_boot,
        || {
            let status = process_status()?;
            if let Some(exit_code) = status {
                observed_exit_code = Some(exit_code);
            }
            Ok(status.is_none())
        },
        pause,
        on_ready,
    );
    match result {
        Ok(crate::BootWait::ProcessExited) => match observed_exit_code {
            Some(exit_code) => Err(job_boot_exit_error(serial, exit_code)),
            None => Ok(crate::BootWait::ProcessExited),
        },
        result => result,
    }
}

#[cfg(any(windows, test))]
fn job_boot_exit_error(serial: &str, exit_code: u32) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!(
            "{serial}: emulator process exited before Android boot completed (exit code 0x{exit_code:08x} / {exit_code})"
        ),
    )
}

#[cfg(any(windows, test))]
fn with_job_diagnostic_tail(
    error: io::Error,
    tail: Option<String>,
    read_error: Option<u32>,
) -> io::Error {
    let message = error.to_string();
    if !message.contains("emulator process exited") {
        return error;
    }
    let mut diagnostic = String::new();
    if let Some(tail) = tail {
        diagnostic.push_str(&format!("; Emulator launch output tail:\n---\n{tail}\n---"));
    }
    if let Some(read_error) = read_error {
        diagnostic.push_str(&format!(
            "; Emulator launch output capture failed (Win32 {read_error})"
        ));
    }
    if diagnostic.is_empty() {
        return error;
    }
    io::Error::new(error.kind(), format!("{message}{diagnostic}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    #[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
    fn explicit_reservation_port_is_the_only_candidate() {
        assert_eq!(reservation_candidates(Some(5574)), [5574]);
        let automatic = reservation_candidates(None);
        assert!(automatic.len() > 1);
        assert_eq!(automatic[0], crate::reservation_schema::FIRST_CONSOLE_PORT);
    }

    #[test]
    fn addr_in_use_candidate_aborts_before_intent_and_allows_one_successor() {
        #[derive(Default)]
        struct FakeReservation {
            events: Vec<&'static str>,
        }

        let candidates = [5574, 5576];
        let mut reservation = FakeReservation::default();
        let mut occupied = 0;
        let mut spawned = 0;
        for (index, _port) in candidates.iter().enumerate() {
            let confirmed = confirm_reserved_candidate(
                &mut reservation,
                |reservation| {
                    reservation.events.push("confirm");
                    if index == 0 {
                        Err(io::Error::new(io::ErrorKind::AddrInUse, "occupied"))
                    } else {
                        Ok(())
                    }
                },
                |reservation| {
                    reservation.events.push("abort_before_intent");
                    Ok(())
                },
                &mut occupied,
                |_reservation, error| error,
            )
            .unwrap();
            if confirmed {
                reservation.events.push("intent");
                reservation.events.push("spawn");
                spawned += 1;
                break;
            }
        }

        assert_eq!(occupied, 1);
        assert_eq!(spawned, 1);
        assert_eq!(
            reservation.events,
            [
                "confirm",
                "abort_before_intent",
                "confirm",
                "intent",
                "spawn"
            ]
        );
    }

    #[test]
    fn non_addr_in_use_confirmation_is_quarantined_and_stops() {
        let mut reservation = ();
        let mut occupied = 0;
        let error = confirm_reserved_candidate(
            &mut reservation,
            |_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied")),
            |_| panic!("abort must not run"),
            &mut occupied,
            |_reservation, error| io::Error::new(error.kind(), format!("quarantined: {error}")),
        )
        .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("quarantined"));
        assert_eq!(occupied, 0);
    }

    #[test]
    fn job_transport_wait_keeps_a_running_process_running() {
        let process_checks = RefCell::new(0);
        let mut timing = crate::StartupTiming::default();
        let result = wait_for_job_transport_with(
            "emulator-5554",
            Instant::now() + Duration::from_millis(10),
            |_| Ok(Vec::new()),
            || Ok(None),
            |_| {
                *process_checks.borrow_mut() += 1;
                Ok((None, false))
            },
            |remaining| thread::sleep(remaining.min(Duration::from_millis(1))),
            &mut timing,
        )
        .unwrap();
        assert!(!result);
        assert!(*process_checks.borrow() > 0);
    }

    #[test]
    fn job_transport_wait_preserves_exact_early_exit_code() {
        let exit_code = 0xc000_0005;
        let mut timing = crate::StartupTiming::default();
        let error = wait_for_job_transport_with(
            "emulator-5564",
            Instant::now() + Duration::from_secs(1),
            |_| Ok(Vec::new()),
            || Ok(None),
            |_| Ok((Some(exit_code), false)),
            |_| {},
            &mut timing,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            error.to_string(),
            "emulator-5564: emulator process exited before ADB transport became ready (exit code 0xc0000005 / 3221225477)"
        );
    }

    #[test]
    fn job_transport_wait_keeps_successful_launch_behavior() {
        let mut timing = crate::StartupTiming::default();
        let ready = wait_for_job_transport_with(
            "emulator-5554",
            Instant::now() + Duration::from_secs(1),
            |_| {
                Ok(vec![crate::adb::track::DeviceState {
                    serial: "emulator-5554".into(),
                    state: "device".into(),
                }])
            },
            || Ok(Some(true)),
            |_| Ok((None, true)),
            |_| {},
            &mut timing,
        )
        .unwrap();
        assert!(ready);
    }

    #[test]
    fn job_boot_wait_keeps_a_running_process_running() {
        let process_checks = RefCell::new(0);
        let result = wait_for_job_boot_with(
            "emulator-5554",
            Instant::now() + Duration::from_millis(10),
            |_| Ok(false),
            || {
                *process_checks.borrow_mut() += 1;
                Ok(None)
            },
            |remaining| thread::sleep(remaining.min(Duration::from_millis(1))),
            || {},
        )
        .unwrap();
        assert_eq!(result, crate::BootWait::TimedOut);
        assert!(*process_checks.borrow() > 0);
    }

    #[test]
    fn job_boot_wait_preserves_exact_early_exit_code() {
        let error = wait_for_job_boot_with(
            "emulator-5564",
            Instant::now() + Duration::from_secs(1),
            |_| Ok(false),
            || Ok(Some(0xc000_0005)),
            |_| {},
            || {},
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            error.to_string(),
            "emulator-5564: emulator process exited before Android boot completed (exit code 0xc0000005 / 3221225477)"
        );
    }

    #[test]
    fn job_boot_wait_keeps_successful_boot_behavior() {
        let ready_called = RefCell::new(false);
        let result = wait_for_job_boot_with(
            "emulator-5554",
            Instant::now() + Duration::from_secs(1),
            |_| Ok(true),
            || Ok(None),
            |_| {},
            || *ready_called.borrow_mut() = true,
        )
        .unwrap();
        assert_eq!(result, crate::BootWait::Ready);
        assert!(*ready_called.borrow());
    }

    #[test]
    fn job_launch_exit_diagnostic_keeps_status_and_appends_tail() {
        let error = with_job_diagnostic_tail(
            job_launch_exit_error("emulator-5566", 1),
            Some("Emulator initialization failed".into()),
            None,
        );
        assert_eq!(
            error.to_string(),
            "emulator-5566: emulator process exited before ADB transport became ready (exit code 0x00000001 / 1); Emulator launch output tail:\n---\nEmulator initialization failed\n---"
        );
    }

    #[test]
    fn job_boot_exit_diagnostic_keeps_status_and_appends_tail() {
        let error = with_job_diagnostic_tail(
            job_boot_exit_error("emulator-5566", 0xc000_0005),
            Some("Emulator boot failure".into()),
            None,
        );
        assert_eq!(
            error.to_string(),
            "emulator-5566: emulator process exited before Android boot completed (exit code 0xc0000005 / 3221225477); Emulator launch output tail:\n---\nEmulator boot failure\n---"
        );
    }

    #[test]
    fn job_launch_exit_reports_diagnostic_reader_failure() {
        let error =
            with_job_diagnostic_tail(job_launch_exit_error("emulator-5566", 1), None, Some(5));
        assert_eq!(
            error.to_string(),
            "emulator-5566: emulator process exited before ADB transport became ready (exit code 0x00000001 / 1); Emulator launch output capture failed (Win32 5)"
        );
    }

    #[test]
    fn launch_intent_is_persisted_before_spawn() {
        let events = RefCell::new(vec!["prepare", "acquire", "confirm"]);
        let result = persist_intent_then_spawn(
            || {
                events.borrow_mut().push("intent persisted");
                Ok(())
            },
            || {
                events.borrow_mut().push("spawn");
                Ok(())
            },
        );
        assert!(result.is_ok());
        assert_eq!(
            *events.borrow(),
            ["prepare", "acquire", "confirm", "intent persisted", "spawn"]
        );
    }

    #[test]
    fn failed_intent_persistence_prevents_spawn() {
        let spawned = RefCell::new(false);
        let result: Result<(), IntentSpawnError> = persist_intent_then_spawn(
            || Err(io::Error::other("read-back failed")),
            || {
                *spawned.borrow_mut() = true;
                Ok(())
            },
        );
        match result {
            Err(IntentSpawnError::Intent(error)) => {
                assert_eq!(error.to_string(), "read-back failed");
            }
            _ => panic!("unexpected intent result"),
        }
        assert!(!*spawned.borrow());
    }

    #[test]
    fn spawn_failure_is_preserved_after_durable_intent() {
        let result: Result<(), IntentSpawnError> =
            persist_intent_then_spawn(|| Ok(()), || Err(io::Error::other("spawn failed")));
        match result {
            Err(IntentSpawnError::Spawn(error)) => {
                assert_eq!(error.to_string(), "spawn failed");
            }
            _ => panic!("unexpected spawn result"),
        }
    }

    #[derive(Default)]
    struct FakeLaunch {
        descendants_fail: bool,
        launcher_fail: bool,
        events: RefCell<Vec<&'static str>>,
    }

    impl OwnedLaunch for &FakeLaunch {
        fn terminate_descendants(&mut self) -> io::Result<()> {
            self.events.borrow_mut().push("descendants");
            if self.descendants_fail {
                Err(io::Error::other("descendant cleanup failed"))
            } else {
                Ok(())
            }
        }

        fn terminate_launcher(&mut self) -> io::Result<()> {
            self.events.borrow_mut().push("launcher");
            if self.launcher_fail {
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "launcher cleanup failed",
                ))
            } else {
                Ok(())
            }
        }
    }

    fn console_timeout() -> io::Error {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "timed out waiting for authenticated console for Alpha",
        )
    }

    #[test]
    fn pre_spawn_failure_has_nothing_to_clean() {
        let waited = RefCell::new(false);
        let error = run_owned_launch::<&FakeLaunch, ()>(
            || Err(io::Error::new(io::ErrorKind::NotFound, "emulator missing")),
            |_| {
                *waited.borrow_mut() = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!*waited.borrow());
    }

    #[test]
    fn post_spawn_failure_cleans_owned_launch_once_and_keeps_primary_error() {
        let launch = FakeLaunch::default();
        let error =
            run_owned_launch(|| Ok(&launch), |_| Err::<(), _>(console_timeout())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            error.to_string(),
            "timed out waiting for authenticated console for Alpha"
        );
        assert_eq!(
            *launch.events.borrow(),
            ["descendants", "launcher", "descendants"]
        );
    }

    #[test]
    fn cleanup_failure_is_surfaced_after_primary_error() {
        for (descendants_fail, launcher_fail, events, cleanup) in [
            (
                true,
                false,
                ["descendants", "launcher"].as_slice(),
                "descendant cleanup failed",
            ),
            (
                false,
                true,
                ["descendants", "launcher", "descendants"].as_slice(),
                "launcher cleanup failed",
            ),
            (
                true,
                true,
                ["descendants", "launcher"].as_slice(),
                "descendant cleanup failed; launcher cleanup failed",
            ),
        ] {
            let launch = FakeLaunch {
                descendants_fail,
                launcher_fail,
                ..FakeLaunch::default()
            };
            let error = run_owned_launch(
                || Ok(&launch),
                |_| Err::<(), _>(io::Error::new(io::ErrorKind::NotFound, "process exited")),
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
            assert_eq!(
                error.to_string(),
                format!("process exited; failed launch cleanup error: {cleanup}")
            );
            assert_eq!(*launch.events.borrow(), events);
        }
    }

    #[test]
    fn cleanup_failure_keeps_launcher_exit_status_as_primary_error() {
        let launch = FakeLaunch {
            descendants_fail: true,
            ..FakeLaunch::default()
        };
        let error = run_owned_launch(
            || Ok(&launch),
            |_| Err::<(), _>(job_launch_exit_error("emulator-5564", 1)),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            error.to_string(),
            "emulator-5564: emulator process exited before ADB transport became ready (exit code 0x00000001 / 1); failed launch cleanup error: descendant cleanup failed"
        );
    }

    #[test]
    fn cleanup_failure_keeps_boot_exit_status_as_primary_error() {
        let launch = FakeLaunch {
            descendants_fail: true,
            ..FakeLaunch::default()
        };
        let error = run_owned_launch(
            || Ok(&launch),
            |_| Err::<(), _>(job_boot_exit_error("emulator-5564", 0xc000_0005)),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            error.to_string(),
            "emulator-5564: emulator process exited before Android boot completed (exit code 0xc0000005 / 3221225477); failed launch cleanup error: descendant cleanup failed"
        );
    }

    #[test]
    fn successful_launch_is_not_cleaned_up() {
        let launch = FakeLaunch::default();
        assert_eq!(run_owned_launch(|| Ok(&launch), |_| Ok(7)).unwrap(), 7);
        assert!(launch.events.borrow().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn failed_launch_stops_owned_process_tree_and_spares_unrelated_process() {
        use std::process::{Command, Stdio};

        fn spawn(program: &str, args: &[&str]) -> Child {
            Command::new(program)
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        }

        let mut unrelated = spawn("ping", &["-n", "60", "127.0.0.1"]);
        let mut owned_descendant = None;
        let error = run_owned_launch(
            || Ok(spawn("cmd", &["/d", "/c", "ping -n 60 127.0.0.1"])),
            |child| {
                let deadline = Instant::now() + Duration::from_secs(10);
                while owned_descendant.is_none() && Instant::now() < deadline {
                    owned_descendant = platform::child_pids(child.id()).unwrap().first().copied();
                    thread::sleep(Duration::from_millis(50));
                }
                Err::<(), _>(console_timeout())
            },
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "timed out waiting for authenticated console for Alpha"
        );
        let owned_descendant = owned_descendant.expect("launch never spawned a descendant");
        assert!(platform::ProcessWatch::open(owned_descendant)
            .map_or(true, |watch| !watch.is_alive().unwrap()));
        let unrelated_alive = unrelated.try_wait().unwrap().is_none();
        unrelated.kill().unwrap();
        unrelated.wait().unwrap();
        assert!(unrelated_alive, "unrelated process was killed");
    }

    #[test]
    #[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
    fn exhausted_pool_counts_each_skip_reason_and_states_quarantine_is_kept() {
        use crate::reservation_acquisition::Unavailable;
        let mut skipped = SkippedPairs::default();
        for error in [
            Unavailable::Quarantined.error(),
            Unavailable::Quarantined.error(),
            Unavailable::LockHeld.error(),
            io::Error::new(io::ErrorKind::WouldBlock, "untyped"),
        ] {
            skipped.count(&error);
        }
        skipped.socket_occupied = 1;
        let error = skipped.exhausted(false, 5);
        assert_eq!(error.kind(), io::ErrorKind::AddrNotAvailable);
        assert_eq!(
            error.to_string(),
            "no safe Emulator console/ADB reservation available in the supported pool (5 pair(s): \
             2 quarantined, 1 locked by another reservation holder, 1 socket-occupied, \
             1 unavailable (unclassified)); quarantined reservations were not reclaimed \
             automatically (inspect with `emutrim devices`)"
        );
    }

    #[test]
    #[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
    fn exhausted_pool_without_quarantine_omits_reclaim_note() {
        let mut skipped = SkippedPairs::default();
        skipped.count(&crate::reservation_acquisition::Unavailable::LockHeld.error());
        assert_eq!(
            skipped.exhausted(true, 1).to_string(),
            "no safe Emulator console/ADB reservation available in the explicitly requested pair \
             (1 pair(s): 0 quarantined, 1 locked by another reservation holder, 0 socket-occupied)"
        );
    }

    #[test]
    #[cfg(windows)]
    fn windows_post_intent_pairs_are_counted_separately_from_quarantine() {
        use crate::reservation_acquisition::Unavailable;
        let mut skipped = SkippedPairs::default();
        skipped.count(&Unavailable::PostIntent.error());
        skipped.count(&Unavailable::Quarantined.error());
        let message = skipped.exhausted(false, 2).to_string();
        assert!(message.contains("(2 pair(s): 1 quarantined, 0 locked by another reservation holder, 0 socket-occupied, 1 post-intent)"));
        assert!(message.contains("not reclaimed automatically"));
    }

    #[test]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn pool_diagnostics_classify_real_candidates_without_reclaiming_quarantine() {
        use crate::reservation_acquisition::{Namespace, Unavailable};
        use crate::reservation_schema::{AvdIdentity, Record, State};

        let root = crate::test_support::temp_root("quarantine-diagnostics");
        let path = root.join("reservations");
        let namespace = Namespace::open(&path).unwrap();
        let avd = AvdIdentity {
            name: "Alpha".into(),
            path: root.join("Alpha.avd"),
        };
        let write = |port: u16, state: State| {
            let record = Record {
                schema_version: 1,
                port,
                serial: format!("emulator-{port}"),
                avd: Some(avd.clone()),
                state,
                windows_job: None,
                macos_process: None,
            };
            std::fs::write(
                path.join(format!("{port}.lock")),
                serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();
        };
        let state = |port: u16| {
            Record::parse(
                &std::fs::read(path.join(format!("{port}.lock"))).unwrap(),
                port,
            )
            .unwrap()
            .state
        };
        write(5554, State::Quarantined);
        write(5556, State::VerifiedActive);
        write(5558, State::LaunchIntent);
        write(5560, State::SpawnedUnverified);
        let held = namespace.acquire(5562, avd.clone()).unwrap();
        std::fs::write(path.join("5566.lock"), b"not a reservation record").unwrap();

        let pass = || {
            let candidates = [5554, 5556, 5558, 5560, 5562];
            let mut skipped = SkippedPairs::default();
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        let concurrent = Namespace::open(&path).unwrap();
                        for port in candidates {
                            let error = concurrent.acquire(port, avd.clone()).err().unwrap();
                            assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "{port}");
                            skipped.count(&error);
                        }
                    })
                    .join()
                    .unwrap();
            });
            assert_eq!(
                skipped.quarantined + skipped.lock_held + skipped.unclassified,
                candidates.len()
            );
            skipped
        };
        for _ in 0..2 {
            let skipped = pass();
            assert_eq!((skipped.quarantined, skipped.lock_held), (4, 1));
            assert_eq!(skipped.unclassified, 0);
            for port in [5554, 5556, 5558, 5560] {
                assert_eq!(state(port), State::Quarantined, "{port}");
            }
        }

        let mut all_quarantined = SkippedPairs::default();
        for port in [5554, 5556, 5558, 5560] {
            all_quarantined.count(&namespace.acquire(port, avd.clone()).err().unwrap());
        }
        assert!(all_quarantined
            .exhausted(false, 4)
            .to_string()
            .contains("(4 pair(s): 4 quarantined, 0 locked by another reservation holder, 0 socket-occupied); quarantined reservations were not reclaimed"));

        let malformed = namespace.acquire(5566, avd.clone()).err().unwrap();
        assert_ne!(malformed.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(Unavailable::of(&malformed), None);
        assert_eq!(
            std::fs::read(path.join("5566.lock")).unwrap(),
            b"not a reservation record"
        );

        let mut skipped = SkippedPairs::default();
        let mut acquired = None;
        for port in [5554, 5564] {
            match namespace.acquire(port, avd.clone()) {
                Ok(reservation) => {
                    acquired = Some((port, reservation));
                    break;
                }
                Err(error) => skipped.count(&error),
            }
        }
        assert_eq!(skipped.quarantined, 1);
        assert_eq!(acquired.as_ref().map(|(port, _)| *port), Some(5564));
        assert_eq!(state(5564), State::Reserved);
        drop(acquired);
        drop(held);
        assert!(namespace.acquire(5562, avd.clone()).is_ok());
        assert_eq!(state(5554), State::Quarantined);
    }
}
