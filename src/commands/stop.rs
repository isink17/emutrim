use crate::{adb, avd, managed, platform};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::thread;
use std::time::{Duration, Instant};

const STOP_TIMEOUT: Duration = Duration::from_secs(30);
// Each poll runs lsof, which scans every process; 100 ms polling cost ~27% CPU during stop.
const SHUTDOWN_POLL: Duration = Duration::from_millis(250);
// Console reuse check while the emulator still runs; completion always uses a fresh check.
const LIVE_CONSOLE_POLL: Duration = Duration::from_secs(1);

trait ProcessLiveness {
    fn is_alive(&mut self) -> io::Result<bool>;
    #[cfg(target_os = "macos")]
    fn recorded_identity(&self) -> Option<&str> {
        None
    }
}

struct WatchedProcess<'a> {
    pid: u32,
    role: ProcessRole,
    watch: Box<dyn ProcessLiveness + 'a>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProcessRole {
    ConsoleOwner,
    CapturedParent,
    #[cfg(target_os = "macos")]
    PersistentController,
    ShutdownHelper,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProcessState {
    Alive,
    Exited,
}

impl std::fmt::Display for ProcessState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Alive => "alive",
            Self::Exited => "exited",
        })
    }
}

struct ProcessWatches<'a>(Vec<WatchedProcess<'a>>);

impl ProcessLiveness for platform::ProcessWatch {
    fn is_alive(&mut self) -> io::Result<bool> {
        platform::ProcessWatch::is_alive(self)
    }
    #[cfg(target_os = "macos")]
    fn recorded_identity(&self) -> Option<&str> {
        Some(self.start_time())
    }
}

trait StopOps {
    fn devices(&self) -> io::Result<Vec<adb::track::DeviceState>>;
    fn shell_v2(&self, serial: &str, command: &str) -> io::Result<adb::shell::ShellOutput>;
    fn avd_name(&self, port: u16) -> io::Result<String>;
    fn shutdown(&self, port: u16, deadline: Instant) -> io::Result<()>;
    fn console_owner_pid(&self, port: u16) -> io::Result<Option<u32>>;
    /// Owners of every listening console port in one query, or `None` to scan port by port.
    fn console_owners(&self) -> io::Result<Option<Vec<(u16, u32)>>> {
        Ok(None)
    }
    /// macOS reads the console about once a second and ADB only after an exit while the
    /// emulator still runs; other platforms read both on every shutdown poll.
    fn sparse_shutdown_polls(&self) -> bool {
        false
    }
    fn process_parent_pid(&self, pid: u32) -> io::Result<Option<u32>>;
    #[cfg(target_os = "macos")]
    fn process_is_persistent_controller(&self, _pid: u32, _start_time: &str) -> io::Result<bool> {
        Ok(false)
    }
    fn shutdown_helper_pids(&self, pid: u32, deadline: Instant) -> io::Result<Vec<u32>>;
    fn watch_process(&self, pid: u32) -> io::Result<Box<dyn ProcessLiveness + '_>>;
    fn avd_exists(&self, name: &str) -> bool;
    fn retirement_authority(
        &self,
        _port: u16,
        _serial: &str,
        _name: &str,
        _owner_pid: u32,
    ) -> io::Result<Option<Box<dyn StopRetirement + '_>>> {
        Ok(None)
    }
}

trait StopRetirement {
    fn recheck(&self, port: u16, owner_pid: u32) -> io::Result<()>;
    fn retire(&mut self) -> io::Result<()>;
}

struct SystemStopOps;

impl StopOps for SystemStopOps {
    fn devices(&self) -> io::Result<Vec<adb::track::DeviceState>> {
        adb::track::devices(adb_addr())
    }
    fn shell_v2(&self, serial: &str, command: &str) -> io::Result<adb::shell::ShellOutput> {
        adb::shell::shell_v2(adb_addr(), serial, command)
    }
    fn avd_name(&self, port: u16) -> io::Result<String> {
        avd::console::avd_name(port)
    }
    fn shutdown(&self, port: u16, deadline: Instant) -> io::Result<()> {
        avd::console::shutdown_until(port, deadline)
    }
    fn console_owner_pid(&self, port: u16) -> io::Result<Option<u32>> {
        platform::console_owner_pid(port)
    }
    #[cfg(target_os = "macos")]
    fn console_owners(&self) -> io::Result<Option<Vec<(u16, u32)>>> {
        platform::console_owners().map(Some)
    }
    #[cfg(target_os = "macos")]
    fn sparse_shutdown_polls(&self) -> bool {
        true
    }
    fn process_parent_pid(&self, pid: u32) -> io::Result<Option<u32>> {
        platform::process_parent_pid(pid)
    }
    #[cfg(target_os = "macos")]
    fn process_is_persistent_controller(&self, pid: u32, start_time: &str) -> io::Result<bool> {
        platform::process_is_persistent_controller(pid, start_time)
    }
    fn shutdown_helper_pids(&self, pid: u32, deadline: Instant) -> io::Result<Vec<u32>> {
        platform::shutdown_helper_pids(pid, deadline)
    }
    fn watch_process(&self, pid: u32) -> io::Result<Box<dyn ProcessLiveness + '_>> {
        Ok(Box::new(platform::ProcessWatch::open(pid)?))
    }
    fn avd_exists(&self, name: &str) -> bool {
        avd::config_path_mode(name, false).is_ok() || avd::config_path_mode(name, true).is_ok()
    }
    fn retirement_authority(
        &self,
        port: u16,
        serial: &str,
        name: &str,
        owner_pid: u32,
    ) -> io::Result<Option<Box<dyn StopRetirement + '_>>> {
        #[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
        if let Some(authority) = crate::reservation_acquisition::open_retirement_authority(
            port, serial, name, owner_pid,
        )? {
            return Ok(Some(Box::new(authority)));
        }
        let _ = (port, serial, name, owner_pid);
        Ok(None)
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl StopRetirement for crate::reservation_acquisition::Retirement {
    fn recheck(&self, port: u16, owner_pid: u32) -> io::Result<()> {
        crate::reservation_acquisition::Retirement::recheck(self, port, owner_pid)
    }
    fn retire(&mut self) -> io::Result<()> {
        crate::reservation_acquisition::Retirement::retire(self)
    }
}

#[cfg(windows)]
impl StopRetirement for crate::reservation_acquisition::WindowsRetirementAuthority {
    fn recheck(&self, port: u16, owner_pid: u32) -> io::Result<()> {
        self.recheck_console(port, owner_pid)
    }
    fn retire(&mut self) -> io::Result<()> {
        crate::reservation_acquisition::WindowsRetirementAuthority::retire(self)
    }
}

fn adb_addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5037)
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum StopOutcome {
    Stopped { port: u16, name: String },
    AlreadyStopped { name: String },
}

pub fn run(args: Vec<String>) -> io::Result<()> {
    if args.len() != 1 || args[0].starts_with('-') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: stop <SERIAL|AVD>",
        ));
    }
    match stop_avd(&args[0])? {
        StopOutcome::Stopped { port, name } => println!("Stopped emulator-{port} ({name})."),
        StopOutcome::AlreadyStopped { name } => println!("{name} is already stopped."),
    }
    Ok(())
}

/// Stop shared by the CLI and the fleet control API. A managed target's stop holds its AVD
/// lock and is recorded as that AVD's operation.
pub(crate) fn stop_avd(target: &str) -> io::Result<StopOutcome> {
    let (expected, operation) = managed_avd_operation(target)?;
    let result = stop_target(target, expected.as_deref(), &SystemStopOps, STOP_TIMEOUT);
    match operation {
        Some(operation) => operation.finish(result),
        None => result,
    }
}

/// Stop of a managed AVD whose lock the caller already holds.
pub(crate) fn stop_locked(name: &str) -> io::Result<StopOutcome> {
    stop_target(name, None, &SystemStopOps, STOP_TIMEOUT)
}

/// Takes the per-AVD lock of a managed target so an external stop cannot race start, reset or
/// clear of that AVD. For a serial it returns the AVD name the lock was chosen for.
fn managed_avd_operation(
    target: &str,
) -> io::Result<(Option<String>, Option<managed::operation::Guard>)> {
    let (name, expected) = match avd::console_port(target) {
        Some(port) => {
            if SystemStopOps.console_owner_pid(port)?.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no emulator console owns {target}"),
                ));
            }
            let name = SystemStopOps.avd_name(port)?;
            (name.clone(), Some(name))
        }
        None => (target.to_owned(), None),
    };
    let Ok(layout) = managed::Layout::resolve() else {
        return Ok((expected, None));
    };
    if managed::resolve_managed_avd(&layout, &name).is_err() {
        return Ok((expected, None));
    }
    Ok((
        expected,
        Some(managed::operation::begin(
            &layout,
            &name,
            managed::operation::Operation::Stop,
        )?),
    ))
}

pub(crate) fn stop_launched(serial: &str, expected_name: &str, launch_pid: u32) -> io::Result<()> {
    let port = avd::console_port(serial).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid launched emulator serial",
        )
    })?;
    let ops = SystemStopOps;
    let owner = ops.console_owner_pid(port)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "launched emulator console disappeared",
        )
    })?;
    if !platform::belongs_to_launch(owner, launch_pid)? || ops.avd_name(port)? != expected_name {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "emulator console no longer matches reset launch identity",
        ));
    }
    verify_identity(port, serial, &ops)?;
    stop_authenticated(port, serial, owner, expected_name, &ops, STOP_TIMEOUT)
}

/// `expected` pins a serial target to the AVD name its per-AVD lock was taken for.
fn stop_target(
    target: &str,
    expected: Option<&str>,
    ops: &impl StopOps,
    timeout: Duration,
) -> io::Result<StopOutcome> {
    let by_serial = avd::console_port(target).is_some();
    let devices = ops.devices()?;
    if known_physical_serial(target, by_serial, &devices) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{target} is an ADB device serial, not an emulator console serial; refusing stop"
            ),
        ));
    }
    let candidates = if by_serial {
        let port = avd::console_port(target).unwrap();
        let owner = ops.console_owner_pid(port)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("no emulator console owns {target}"),
            )
        })?;
        let name = ops.avd_name(port)?;
        if expected.is_some_and(|expected| !same_avd_name(&name, expected)) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{target} now runs AVD {name:?}, not the AVD selected for locking; refusing stop"),
            ));
        }
        verify_identity(port, target, ops)?;
        vec![(port, owner, name)]
    } else {
        let mut matches = Vec::new();
        let batched = ops.console_owners()?;
        for port in (crate::reservation_schema::FIRST_CONSOLE_PORT
            ..=crate::reservation_schema::LAST_CONSOLE_PORT)
            .step_by(2)
        {
            let owner = match &batched {
                Some(owners) => owners
                    .iter()
                    .find(|(listening, _)| *listening == port)
                    .map(|(_, owner)| *owner),
                None => ops.console_owner_pid(port)?,
            };
            let Some(owner) = owner else {
                continue;
            };
            let name = ops.avd_name(port).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("cannot authenticate console on {port}: {error}"),
                )
            })?;
            if same_avd_name(&name, target) {
                verify_identity(port, &format!("emulator-{port}"), ops)?;
                matches.push((port, owner, name));
            }
        }
        matches
    };
    let selected = match select_candidate(candidates, by_serial, target)? {
        Some(selected) => selected,
        None => {
            if !ops.avd_exists(target) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("AVD {target:?} not found"),
                ));
            }
            return Ok(StopOutcome::AlreadyStopped {
                name: target.into(),
            });
        }
    };
    let (port, owner, name) = selected;
    stop_authenticated(
        port,
        &format!("emulator-{port}"),
        owner,
        &name,
        ops,
        timeout,
    )?;
    Ok(StopOutcome::Stopped { port, name })
}

fn stop_authenticated(
    port: u16,
    serial: &str,
    owner_pid: u32,
    name: &str,
    ops: &impl StopOps,
    timeout: Duration,
) -> io::Result<()> {
    let owner_process = ops.watch_process(owner_pid)?;
    let mut processes = ProcessWatches(vec![WatchedProcess {
        pid: owner_pid,
        role: ProcessRole::ConsoleOwner,
        watch: owner_process,
    }]);
    if !processes.0[0].watch.is_alive()? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "authenticated emulator process exited before shutdown; refusing stop",
        ));
    }
    if let Some(parent_pid) = ops.process_parent_pid(owner_pid)? {
        let parent = ops.watch_process(parent_pid)?;
        if !processes.0[0].watch.is_alive()?
            || ops.process_parent_pid(owner_pid)? != Some(parent_pid)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "emulator process ancestry changed before shutdown; refusing stop",
            ));
        }
        #[cfg(target_os = "macos")]
        let role = if parent_pid == 1 || parent_pid == std::process::id() {
            ProcessRole::CapturedParent
        } else if ops.process_is_persistent_controller(
            parent_pid,
            parent.recorded_identity().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "captured parent identity unavailable",
                )
            })?,
        )? {
            ProcessRole::PersistentController
        } else {
            ProcessRole::CapturedParent
        };
        #[cfg(not(target_os = "macos"))]
        let role = ProcessRole::CapturedParent;
        processes.0.push(WatchedProcess {
            pid: parent_pid,
            role,
            watch: parent,
        });
    }
    if ops.console_owner_pid(port)? != Some(owner_pid) || ops.avd_name(port)? != name {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "emulator console identity changed before shutdown; refusing stop",
        ));
    }
    let mut retirement = ops.retirement_authority(port, serial, name, owner_pid)?;
    if let Some(authority) = retirement.as_ref() {
        if !processes.0[0].watch.is_alive()? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "authenticated emulator process exited before retirement-authorized shutdown",
            ));
        }
        authority.recheck(port, owner_pid)?;
    }
    let deadline = Instant::now() + timeout;
    ops.shutdown(port, Instant::now() + Duration::from_secs(3))?;
    wait_until_stopped(port, serial, owner_pid, deadline, ops, &mut processes)?;
    if let Some(authority) = retirement.as_mut() {
        authority.retire().map_err(|error| io::Error::new(
            error.kind(),
            format!("emulator stopped, but reservation retirement failed; pair remains unavailable: {error}"),
        ))?;
    }
    Ok(())
}

type Candidate = (u16, u32, String);

fn known_physical_serial(
    target: &str,
    emulator_serial: bool,
    devices: &[adb::track::DeviceState],
) -> bool {
    !emulator_serial && devices.iter().any(|device| device.serial == target)
}

fn same_avd_name(actual: &str, requested: &str) -> bool {
    actual == requested
}

fn select_candidate(
    candidates: Vec<Candidate>,
    by_serial: bool,
    target: &str,
) -> io::Result<Option<Candidate>> {
    match candidates.as_slice() {
        [] if by_serial => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{target} is not a running emulator"),
        )),
        [] => Ok(None),
        [one] => Ok(Some(one.clone())),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "multiple running emulators report AVD name {target:?}; refusing ambiguous stop"
            ),
        )),
    }
}

fn wait_until_stopped<'a>(
    port: u16,
    serial: &str,
    owner_pid: u32,
    deadline: Instant,
    ops: &'a impl StopOps,
    processes: &mut ProcessWatches<'a>,
) -> io::Result<()> {
    let mut process_exit_at = None;
    let mut next_helper_check = Instant::now();
    let mut shutdown_helpers = Vec::new();
    let mut helpers_clear_since = None;
    let mut next_console_check = Instant::now();
    let mut console_owner = None;
    let mut adb_state: Option<String> = None;
    let mut adb_checked = false;
    let sparse = ops.sparse_shutdown_polls();
    loop {
        let now = Instant::now();
        if now >= next_helper_check {
            shutdown_helpers = ops.shutdown_helper_pids(owner_pid, deadline)?;
            for pid in &shutdown_helpers {
                if !processes.0.iter().any(|process| process.pid == *pid) {
                    match ops.watch_process(*pid) {
                        Ok(watch) => processes.0.push(WatchedProcess {
                            pid: *pid,
                            role: ProcessRole::ShutdownHelper,
                            watch,
                        }),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error),
                    }
                }
            }
            next_helper_check = now + Duration::from_millis(500);
        }
        let process_states = processes.states()?;
        let owner_alive = role_alive(&process_states, ProcessRole::ConsoleOwner);
        let process_alive = process_states.iter().any(|(role, pid, state)| {
            *state == ProcessState::Alive && process_required_for_completion(*role, *pid)
        });
        if process_alive {
            process_exit_at = None;
        } else {
            process_exit_at.get_or_insert_with(Instant::now);
        }
        // Sparse (macOS): ADB matters only once the owner or every required process has
        // exited, and the console (an lsof scan) is read every poll only while completion is
        // possible: no required process runs, no shutdown helper is listed and no ADB
        // transport remains. Otherwise it is read once a second to catch port reuse and a
        // console left behind by an exited owner. Completion and that ambiguity use only a
        // fresh reading. Elsewhere the console and then ADB are read on every poll.
        let read_console = || -> io::Result<Option<u32>> {
            let console_owner = ops.console_owner_pid(port)?;
            if let Some(pid) = console_owner.filter(|pid| *pid != owner_pid) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "console port {port} was reused by PID {pid} after shutdown began; refusing to follow it"
                    ),
                ));
            }
            Ok(console_owner)
        };
        if !sparse {
            console_owner = read_console()?;
        }
        if !sparse || !owner_alive || !process_alive {
            adb_checked = true;
            adb_state = ops
                .devices()?
                .into_iter()
                .find(|device| device.serial == serial)
                .map(|device| device.state);
        }
        let completion_possible =
            !process_alive && shutdown_helpers.is_empty() && adb_state.is_none();
        let console_fresh = !sparse || completion_possible || now >= next_console_check;
        if sparse && console_fresh {
            console_owner = read_console()?;
            next_console_check = now + LIVE_CONSOLE_POLL;
        }
        if console_fresh
            && !owner_alive
            && console_owner == Some(owner_pid)
            && process_exit_at.is_some_and(|exited| exited.elapsed() >= Duration::from_secs(1))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "console-owner process {owner_pid} exited but console port {port} still reports its PID; refusing ambiguous shutdown completion"
                ),
            ));
        }
        if process_alive || !shutdown_helpers.is_empty() {
            helpers_clear_since = None;
        } else {
            helpers_clear_since.get_or_insert_with(Instant::now);
        }
        if !process_alive
            && console_fresh
            && console_owner.is_none()
            && adb_state.is_none()
            && helpers_clear_since.is_some_and(|clear| clear.elapsed() >= Duration::from_secs(1))
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "emulator-{port} shutdown timed out: {}; console listener {}; exact ADB transport {}; helper enumeration {}; current shutdown helper PIDs {}",
                    format_process_states(&process_states),
                    if console_owner.is_some() { "still present" } else { "absent" },
                    if adb_checked {
                        adb_state.as_deref().unwrap_or("absent")
                    } else {
                        "not checked while the emulator runs"
                    },
                    if shutdown_helpers.is_empty() { "clear" } else { "active" },
                    format_pid_list(&shutdown_helpers)
                ),
            ));
        }
        thread::sleep(SHUTDOWN_POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

impl ProcessWatches<'_> {
    fn states(&mut self) -> io::Result<Vec<(ProcessRole, u32, ProcessState)>> {
        self.0
            .iter_mut()
            .map(|process| {
                Ok((
                    process.role,
                    process.pid,
                    if process.watch.is_alive()? {
                        ProcessState::Alive
                    } else {
                        ProcessState::Exited
                    },
                ))
            })
            .collect()
    }
}

fn format_process_states(states: &[(ProcessRole, u32, ProcessState)]) -> String {
    if states.is_empty() {
        return "captured processes none".into();
    }
    states
        .iter()
        .map(|(role, pid, state)| format!("{} PID {pid} {state}", role.label()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn role_alive(states: &[(ProcessRole, u32, ProcessState)], role: ProcessRole) -> bool {
    states
        .iter()
        .any(|(process_role, _, state)| *process_role == role && *state == ProcessState::Alive)
}

fn process_required_for_completion(role: ProcessRole, pid: u32) -> bool {
    #[cfg(target_os = "macos")]
    if role == ProcessRole::PersistentController {
        return false;
    }
    #[cfg(target_os = "macos")]
    if role == ProcessRole::CapturedParent {
        if pid == 1 {
            // QEMU is reparented to launchd after EmuTrim exits. PID 1 is not
            // an instance-owned process and cannot be a meaningful condition.
            return false;
        }
        if pid == std::process::id() {
            // Integrated reset calls stop in the launcher's process; waiting
            // for that caller to exit would make stop completion impossible.
            return false;
        }
    }
    let _ = (role, pid);
    true
}

fn format_pid_list(pids: &[u32]) -> String {
    if pids.is_empty() {
        "none".into()
    } else {
        pids.iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }
}

impl ProcessRole {
    fn label(self) -> &'static str {
        match self {
            Self::ConsoleOwner => "console-owner",
            Self::CapturedParent => "captured-parent",
            #[cfg(target_os = "macos")]
            Self::PersistentController => "persistent-controller",
            Self::ShutdownHelper => "shutdown-helper",
        }
    }
}

fn verify_identity(port: u16, serial: &str, ops: &impl StopOps) -> io::Result<()> {
    if avd::console_port(serial) != Some(port) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("console port {port} does not match exact serial {serial}"),
        ));
    }
    let devices = ops.devices()?;
    if let Some(device) = devices.iter().find(|device| device.serial == serial) {
        if device.state == "device" {
            let qemu = ops.shell_v2(serial, "getprop ro.kernel.qemu")?;
            if qemu.status != 0 || qemu.stdout.trim() != "1" {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("{serial} does not prove emulator identity (ro.kernel.qemu != 1)"),
                ));
            }
        } else if device.state != "offline" {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{serial} transport state {:?} does not prove a stoppable emulator",
                    device.state
                ),
            ));
        }
    } else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("exact ADB transport {serial} not found; refusing console-only stop"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::rc::Rc;

    #[derive(Default)]
    struct FakeOps {
        devices: Vec<adb::track::DeviceState>,
        qemu: HashMap<String, (String, u32)>,
        names: HashMap<u16, String>,
        auth_fail: HashSet<u16>,
        owners: RefCell<HashMap<u16, VecDeque<Option<u32>>>>,
        post_kill_devices: RefCell<VecDeque<Vec<adb::track::DeviceState>>>,
        process_states: RefCell<VecDeque<bool>>,
        shutdown_helpers: RefCell<VecDeque<Vec<u32>>>,
        helper_timeout: bool,
        parent_pid: Option<u32>,
        #[cfg(target_os = "macos")]
        persistent_controller: bool,
        #[cfg(target_os = "macos")]
        controller_checks: RefCell<u32>,
        parent_process_states: RefCell<VecDeque<bool>>,
        watched_pids: RefCell<Vec<u32>>,
        exists: HashSet<String>,
        kill_fails: bool,
        kills: RefCell<Vec<u16>>,
        shells: RefCell<Vec<(String, String)>>,
        auth_calls: RefCell<Vec<u16>>,
        owner_events: RefCell<Vec<(u16, Option<u32>)>>,
        events: RefCell<Vec<&'static str>>,
        retirement_enabled: bool,
        retirement_fails: bool,
        retirement_events: Rc<RefCell<Vec<&'static str>>>,
        sparse_polls: bool,
        post_kill_devices_fail: bool,
    }

    impl StopOps for FakeOps {
        fn devices(&self) -> io::Result<Vec<adb::track::DeviceState>> {
            self.events.borrow_mut().push("devices");
            if self.post_kill_devices_fail && !self.kills.borrow().is_empty() {
                return Err(io::Error::other("fake ADB inspection failed"));
            }
            if !self.kills.borrow().is_empty() {
                return Ok(self
                    .post_kill_devices
                    .borrow_mut()
                    .pop_front()
                    .unwrap_or_default());
            }
            Ok(self.devices.clone())
        }

        fn shell_v2(&self, serial: &str, command: &str) -> io::Result<adb::shell::ShellOutput> {
            self.shells
                .borrow_mut()
                .push((serial.into(), command.into()));
            let (stdout, status) = self.qemu.get(serial).cloned().unwrap_or_default();
            Ok(adb::shell::ShellOutput {
                stdout,
                status,
                ..Default::default()
            })
        }

        fn avd_name(&self, port: u16) -> io::Result<String> {
            self.auth_calls.borrow_mut().push(port);
            if self.auth_fail.contains(&port) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "fake console authentication failed",
                ));
            }
            self.names.get(&port).cloned().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "fake console authentication failed",
                )
            })
        }

        fn shutdown(&self, port: u16, _deadline: Instant) -> io::Result<()> {
            self.events.borrow_mut().push("kill");
            self.kills.borrow_mut().push(port);
            if self.kill_fails {
                Err(io::Error::other("fake console kill failed"))
            } else {
                Ok(())
            }
        }

        fn console_owner_pid(&self, port: u16) -> io::Result<Option<u32>> {
            let owner = self
                .owners
                .borrow_mut()
                .get_mut(&port)
                .and_then(VecDeque::pop_front)
                .unwrap_or(None);
            self.owner_events.borrow_mut().push((port, owner));
            self.events.borrow_mut().push("owner");
            Ok(owner)
        }

        fn process_parent_pid(&self, _pid: u32) -> io::Result<Option<u32>> {
            Ok(self.parent_pid)
        }

        #[cfg(target_os = "macos")]
        fn process_is_persistent_controller(
            &self,
            _pid: u32,
            _start_time: &str,
        ) -> io::Result<bool> {
            *self.controller_checks.borrow_mut() += 1;
            Ok(self.persistent_controller)
        }

        fn sparse_shutdown_polls(&self) -> bool {
            self.sparse_polls
        }

        fn shutdown_helper_pids(&self, _pid: u32, _deadline: Instant) -> io::Result<Vec<u32>> {
            self.events.borrow_mut().push("helper");
            if self.helper_timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "helper enumeration timed out",
                ));
            }
            Ok(self
                .shutdown_helpers
                .borrow_mut()
                .pop_front()
                .unwrap_or_default())
        }

        fn watch_process(&self, pid: u32) -> io::Result<Box<dyn ProcessLiveness + '_>> {
            self.events.borrow_mut().push("watch");
            self.watched_pids.borrow_mut().push(pid);
            Ok(Box::new(FakeProcessLiveness { ops: self, pid }))
        }

        fn avd_exists(&self, name: &str) -> bool {
            self.exists.contains(name)
        }

        fn retirement_authority(
            &self,
            _port: u16,
            _serial: &str,
            _name: &str,
            _owner_pid: u32,
        ) -> io::Result<Option<Box<dyn StopRetirement + '_>>> {
            if self.retirement_enabled {
                Ok(Some(Box::new(FakeRetirement {
                    events: Rc::clone(&self.retirement_events),
                    fails: self.retirement_fails,
                })))
            } else {
                Ok(None)
            }
        }
    }

    struct FakeRetirement {
        events: Rc<RefCell<Vec<&'static str>>>,
        fails: bool,
    }

    impl StopRetirement for FakeRetirement {
        fn recheck(&self, _port: u16, _owner_pid: u32) -> io::Result<()> {
            self.events.borrow_mut().push("recheck");
            Ok(())
        }
        fn retire(&mut self) -> io::Result<()> {
            self.events.borrow_mut().push("retire");
            if self.fails {
                Err(io::Error::other("synthetic persistence failure"))
            } else {
                Ok(())
            }
        }
    }

    struct FakeProcessLiveness<'a> {
        ops: &'a FakeOps,
        pid: u32,
    }

    impl ProcessLiveness for FakeProcessLiveness<'_> {
        fn is_alive(&mut self) -> io::Result<bool> {
            self.ops.events.borrow_mut().push("process");
            let states = if self.pid == 42 {
                &self.ops.process_states
            } else {
                &self.ops.parent_process_states
            };
            Ok(states
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| self.ops.kills.borrow().is_empty()))
        }

        #[cfg(target_os = "macos")]
        fn recorded_identity(&self) -> Option<&str> {
            Some("native-v1:1.000000")
        }
    }

    fn device(serial: &str, state: &str) -> adb::track::DeviceState {
        adb::track::DeviceState {
            serial: serial.into(),
            state: state.into(),
        }
    }

    fn fake_shell(stdout: &str, status: u32) -> (String, u32) {
        (stdout.into(), status)
    }

    fn serial_fake(name: &str, state: &str) -> FakeOps {
        let ops = FakeOps {
            devices: vec![device("emulator-5554", state)],
            names: HashMap::from([(5554, name.into())]),
            ..Default::default()
        };
        owners(&ops, 5554, [Some(42), Some(42), None]);
        ops
    }

    fn process_watches(ops: &FakeOps, pid: u32) -> ProcessWatches<'_> {
        ProcessWatches(vec![WatchedProcess {
            pid,
            role: ProcessRole::ConsoleOwner,
            watch: Box::new(FakeProcessLiveness { ops, pid }),
        }])
    }

    #[test]
    fn timeout_diagnostics_classify_owner_parent_helpers_listener_and_adb() {
        let ops = FakeOps {
            process_states: RefCell::new([false].into()),
            parent_process_states: RefCell::new([true].into()),
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        owners(&ops, 5554, [None]);
        let mut processes = ProcessWatches(vec![
            WatchedProcess {
                pid: 42,
                role: ProcessRole::ConsoleOwner,
                watch: Box::new(FakeProcessLiveness { ops: &ops, pid: 42 }),
            },
            WatchedProcess {
                pid: 84,
                role: ProcessRole::CapturedParent,
                watch: Box::new(FakeProcessLiveness { ops: &ops, pid: 84 }),
            },
        ]);
        let error = wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            Instant::now(),
            &ops,
            &mut processes,
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("console-owner PID 42 exited"), "{message}");
        assert!(
            message.contains("captured-parent PID 84 alive"),
            "{message}"
        );
        assert!(message.contains("console listener absent"), "{message}");
        assert!(message.contains("exact ADB transport absent"), "{message}");
        assert!(message.contains("helper enumeration clear"), "{message}");
        assert!(message.contains("shutdown helper PIDs none"), "{message}");
    }

    #[test]
    fn role_liveness_is_separate_and_diagnostics_do_not_change_completion_policy() {
        let states = [
            (ProcessRole::ConsoleOwner, 42, ProcessState::Exited),
            (ProcessRole::CapturedParent, 84, ProcessState::Alive),
            (ProcessRole::ShutdownHelper, 88, ProcessState::Exited),
        ];
        assert!(!role_alive(&states, ProcessRole::ConsoleOwner));
        assert!(role_alive(&states, ProcessRole::CapturedParent));
        assert!(!role_alive(&states, ProcessRole::ShutdownHelper));
        assert!(format_process_states(&states).contains("captured-parent PID 84 alive"));
    }

    #[test]
    fn macos_reparented_qemu_does_not_wait_for_launchd_to_exit() {
        let ops = FakeOps {
            process_states: RefCell::new([false].into()),
            parent_process_states: RefCell::new(std::iter::repeat_n(true, 20).collect()),
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        owners(&ops, 5554, [None]);
        let mut processes = ProcessWatches(vec![
            WatchedProcess {
                pid: 42,
                role: ProcessRole::ConsoleOwner,
                watch: Box::new(FakeProcessLiveness { ops: &ops, pid: 42 }),
            },
            WatchedProcess {
                pid: 1,
                role: ProcessRole::CapturedParent,
                watch: Box::new(FakeProcessLiveness { ops: &ops, pid: 1 }),
            },
        ]);
        let result = wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            Instant::now() + Duration::from_secs(3),
            &ops,
            &mut processes,
        );
        #[cfg(target_os = "macos")]
        assert!(result.is_ok(), "{result:?}");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn parent_completion_exemption_is_limited_to_macos_system_or_caller_parent() {
        let current_pid = std::process::id();
        #[cfg(target_os = "macos")]
        {
            assert!(!process_required_for_completion(
                ProcessRole::CapturedParent,
                1
            ));
            assert!(!process_required_for_completion(
                ProcessRole::CapturedParent,
                current_pid
            ));
            assert!(process_required_for_completion(
                ProcessRole::CapturedParent,
                84
            ));
            assert!(process_required_for_completion(
                ProcessRole::ConsoleOwner,
                1
            ));
            assert!(process_required_for_completion(
                ProcessRole::ShutdownHelper,
                1
            ));
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert!(process_required_for_completion(
                ProcessRole::CapturedParent,
                1
            ));
            assert!(process_required_for_completion(
                ProcessRole::CapturedParent,
                current_pid
            ));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn verified_persistent_controller_does_not_block_separate_cli_stop() {
        let ops = FakeOps {
            process_states: RefCell::new([true, true, false].into()),
            names: HashMap::from([(5554, "Pixel".into())]),
            parent_pid: Some(84),
            persistent_controller: true,
            parent_process_states: RefCell::new(std::iter::repeat_n(true, 20).collect()),
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        owners(&ops, 5554, [Some(42), Some(42), None]);
        let result = stop_authenticated(
            5554,
            "emulator-5554",
            42,
            "Pixel",
            &ops,
            Duration::from_secs(3),
        );
        assert!(result.is_ok(), "{result:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn system_and_current_parent_exemptions_skip_controller_inspection() {
        for parent_pid in [1, std::process::id()] {
            let ops = FakeOps {
                process_states: RefCell::new([true, true, false].into()),
                names: HashMap::from([(5554, "Pixel".into())]),
                parent_pid: Some(parent_pid),
                ..Default::default()
            };
            owners(&ops, 5554, [Some(42), Some(42), None]);
            stop_authenticated(
                5554,
                "emulator-5554",
                42,
                "Pixel",
                &ops,
                Duration::from_secs(3),
            )
            .unwrap();
            assert_eq!(*ops.controller_checks.borrow(), 0);
        }
    }

    fn owners(ops: &FakeOps, port: u16, sequence: impl IntoIterator<Item = Option<u32>>) {
        ops.owners
            .borrow_mut()
            .insert(port, sequence.into_iter().collect());
    }

    fn no_kill(ops: &FakeOps) {
        assert!(
            ops.kills.borrow().is_empty(),
            "unexpected kill: {:?}",
            ops.kills.borrow()
        );
    }

    #[test]
    fn refuses_known_physical_device_serial() {
        let devices = [adb::track::DeviceState {
            serial: "R58M123456A".into(),
            state: "device".into(),
        }];
        assert!(known_physical_serial("R58M123456A", false, &devices));
        assert!(!known_physical_serial("emulator-5554", true, &devices));
        assert!(!known_physical_serial("other", false, &devices));
    }

    #[test]
    fn avd_match_is_exact_and_unique() {
        assert!(same_avd_name("Pixel_9_API_36", "Pixel_9_API_36"));
        assert!(!same_avd_name("Pixel_9_API_36_copy", "Pixel_9_API_36"));
        let one = (5554, 12, "Pixel".to_owned());
        assert_eq!(
            select_candidate(vec![one.clone()], false, "Pixel").unwrap(),
            Some(one.clone())
        );
        assert!(select_candidate(vec![], true, "emulator-5554").is_err());
        assert!(select_candidate(vec![], false, "Pixel").unwrap().is_none());
        assert!(select_candidate(
            vec![one.clone(), (5556, 13, "Pixel".into())],
            false,
            "Pixel"
        )
        .is_err());
    }

    #[test]
    fn console_and_adb_disappearance_do_not_override_live_original_process() {
        let ops = FakeOps {
            process_states: RefCell::new([true, false].into()),
            post_kill_devices: RefCell::new(
                [vec![device("emulator-5554", "device")], vec![]].into(),
            ),
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        owners(&ops, 5554, [None, None]);
        let mut processes = process_watches(&ops, 42);
        wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            Instant::now() + Duration::from_secs(3),
            &ops,
            &mut processes,
        )
        .unwrap();
        assert_eq!(ops.process_states.borrow().len(), 0);
    }

    #[test]
    fn shutdown_over_ten_seconds_can_complete_within_thirty_second_bound() {
        let ops = FakeOps {
            process_states: RefCell::new(std::iter::repeat_n(true, 102).chain([false]).collect()),
            sparse_polls: true,
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        // While the process runs the console is read about once a second, not every poll.
        owners(&ops, 5554, std::iter::repeat_n(Some(42), 20).chain([None]));
        let mut processes = process_watches(&ops, 42);
        let start = Instant::now();
        wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            start + STOP_TIMEOUT,
            &ops,
            &mut processes,
        )
        .unwrap();
        assert!(start.elapsed() > Duration::from_secs(10));
    }

    #[test]
    fn running_emulator_is_not_polled_through_adb_and_console_only_once_a_second() {
        let ops = FakeOps {
            process_states: RefCell::new(std::iter::repeat_n(true, 12).chain([false]).collect()),
            sparse_polls: true,
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        owners(&ops, 5554, std::iter::repeat_n(Some(42), 3).chain([None]));
        let mut processes = process_watches(&ops, 42);
        let start = Instant::now();
        wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            start + Duration::from_secs(10),
            &ops,
            &mut processes,
        )
        .unwrap();
        let events = ops.events.borrow();
        let exit = events.iter().position(|event| *event == "devices").unwrap();
        // About 3 s of running polls: console at most once a second, ADB never.
        let running_owner_checks = events[..exit]
            .iter()
            .filter(|event| **event == "owner")
            .count();
        assert!(
            (3..=5).contains(&running_owner_checks),
            "{running_owner_checks}"
        );
        // Completion still needed fresh console and ADB checks after the exit.
        let settled = &events[exit..];
        assert!(settled.iter().filter(|event| **event == "devices").count() >= 4);
        assert!(settled.iter().filter(|event| **event == "owner").count() >= 4);
    }

    #[test]
    fn lingering_adb_transport_slows_console_reads_and_completion_reads_it_fresh() {
        let ops = FakeOps {
            process_states: RefCell::new([false].into()),
            post_kill_devices: RefCell::new(
                std::iter::repeat_n(vec![device("emulator-5554", "offline")], 12).collect(),
            ),
            sparse_polls: true,
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        let mut processes = process_watches(&ops, 42);
        wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            Instant::now() + Duration::from_secs(10),
            &ops,
            &mut processes,
        )
        .unwrap();
        let events = ops.events.borrow();
        let polls: Vec<&[&str]> = events.split(|event| *event == "devices").skip(1).collect();
        // 12 polls (about 3 s) with the transport still listed: one console read a second.
        let lingering = polls[..12]
            .iter()
            .filter(|poll| poll.contains(&"owner"))
            .count();
        assert!((3..=4).contains(&lingering), "{lingering}");
        // Every poll after the transport went away read the console, including the last.
        assert!(polls[12..].iter().all(|poll| poll.contains(&"owner")));
    }

    #[test]
    fn running_shutdown_helper_keeps_console_reads_at_one_a_second() {
        let ops = FakeOps {
            process_states: RefCell::new([false].into()),
            shutdown_helpers: RefCell::new(std::iter::repeat_n(vec![77], 6).collect()),
            sparse_polls: true,
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        let mut processes = process_watches(&ops, 42);
        wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            Instant::now() + Duration::from_secs(10),
            &ops,
            &mut processes,
        )
        .unwrap();
        let events = ops.events.borrow();
        let polls: Vec<&[&str]> = events.split(|event| *event == "devices").skip(1).collect();
        // The listed helper (about 3 s of enumerations) blocks completion.
        let helper_polls = polls
            .iter()
            .take(10)
            .filter(|poll| poll.contains(&"owner"))
            .count();
        assert!((2..=4).contains(&helper_polls), "{helper_polls}");
        // The completing poll read the console fresh.
        assert!(polls.last().unwrap().contains(&"owner"));
    }

    fn conservative_and_sparse(build: impl Fn(bool) -> FakeOps) -> [FakeOps; 2] {
        [build(false), build(true)]
    }

    #[test]
    fn conservative_policy_reads_console_then_adb_on_every_poll() {
        let ops = FakeOps {
            process_states: RefCell::new(std::iter::repeat_n(true, 6).chain([false]).collect()),
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        owners(&ops, 5554, std::iter::repeat_n(Some(42), 4).chain([None]));
        let mut processes = process_watches(&ops, 42);
        wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            Instant::now() + Duration::from_secs(10),
            &ops,
            &mut processes,
        )
        .unwrap();
        let events = ops.events.borrow();
        let polls: Vec<&[&str]> = events.split(|event| *event == "process").skip(1).collect();
        let observations: Vec<Vec<&str>> = polls
            .iter()
            .map(|poll| {
                poll.iter()
                    .copied()
                    .filter(|event| *event == "owner" || *event == "devices")
                    .collect()
            })
            .filter(|observed: &Vec<&str>| !observed.is_empty())
            .collect();
        assert!(observations.len() >= 7, "{observations:?}");
        assert!(
            observations
                .iter()
                .all(|observed| observed.as_slice() == ["owner", "devices"]),
            "{observations:?}"
        );
    }

    #[test]
    fn sparse_policy_is_off_by_default_and_on_for_macos_system_ops() {
        assert!(!FakeOps::default().sparse_shutdown_polls());
        assert_eq!(
            SystemStopOps.sparse_shutdown_polls(),
            cfg!(target_os = "macos")
        );
    }

    #[test]
    fn reused_console_is_refused_under_both_policies() {
        for ops in conservative_and_sparse(|sparse_polls| FakeOps {
            process_states: RefCell::new([false].into()),
            sparse_polls,
            ..Default::default()
        }) {
            ops.kills.borrow_mut().push(5554);
            owners(&ops, 5554, [Some(99)]);
            let mut processes = process_watches(&ops, 42);
            let error = wait_until_stopped(
                5554,
                "emulator-5554",
                42,
                Instant::now() + Duration::from_secs(5),
                &ops,
                &mut processes,
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(error.to_string().contains("reused by PID 99"), "{error}");
        }
    }

    #[test]
    fn adb_inspection_failure_fails_closed_under_both_policies() {
        for ops in conservative_and_sparse(|sparse_polls| FakeOps {
            process_states: RefCell::new([false].into()),
            post_kill_devices_fail: true,
            sparse_polls,
            ..Default::default()
        }) {
            ops.kills.borrow_mut().push(5554);
            let mut processes = process_watches(&ops, 42);
            let error = wait_until_stopped(
                5554,
                "emulator-5554",
                42,
                Instant::now() + Duration::from_secs(5),
                &ops,
                &mut processes,
            )
            .unwrap_err();
            assert!(error.to_string().contains("fake ADB inspection failed"));
        }
    }

    #[test]
    fn completing_poll_reads_console_and_adb_fresh_under_both_policies() {
        for ops in conservative_and_sparse(|sparse_polls| FakeOps {
            process_states: RefCell::new([true, true, false].into()),
            sparse_polls,
            ..Default::default()
        }) {
            ops.kills.borrow_mut().push(5554);
            owners(&ops, 5554, [Some(42), Some(42)]);
            let mut processes = process_watches(&ops, 42);
            wait_until_stopped(
                5554,
                "emulator-5554",
                42,
                Instant::now() + Duration::from_secs(10),
                &ops,
                &mut processes,
            )
            .unwrap();
            let events = ops.events.borrow();
            let last_poll = events.rsplit(|event| *event == "process").next().unwrap();
            assert!(last_poll.contains(&"owner") && last_poll.contains(&"devices"));
        }
    }

    #[test]
    fn exited_owner_still_holding_the_console_is_checked_every_poll() {
        let ops = FakeOps {
            process_states: RefCell::new([true, false].into()),
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        owners(&ops, 5554, std::iter::repeat_n(Some(42), 100));
        let mut processes = process_watches(&ops, 42);
        let start = Instant::now();
        let error = wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            start + Duration::from_secs(10),
            &ops,
            &mut processes,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn adb_offline_must_disappear_and_stale_entry_times_out() {
        let ops = FakeOps {
            post_kill_devices: RefCell::new(
                [vec![device("emulator-5554", "offline")], vec![]].into(),
            ),
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        owners(&ops, 5554, [None, None]);
        let mut processes = process_watches(&ops, 42);
        wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            Instant::now() + Duration::from_secs(3),
            &ops,
            &mut processes,
        )
        .unwrap();

        let stale = FakeOps {
            post_kill_devices: RefCell::new(vec![vec![device("emulator-5554", "offline")]].into()),
            ..Default::default()
        };
        stale.kills.borrow_mut().push(5554);
        let mut processes = process_watches(&stale, 42);
        let error = wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            Instant::now(),
            &stale,
            &mut processes,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(error.to_string().contains("exact ADB transport offline"));
    }

    #[test]
    fn serial_stop_refuses_console_that_changed_avd_after_locking() {
        let ops = serial_fake("Pixel", "device");
        owners(&ops, 5554, [Some(42)]);
        let error = stop_target("emulator-5554", Some("Locked"), &ops, Duration::ZERO).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("\"Pixel\""), "{error}");
        assert!(ops.kills.borrow().is_empty());
    }

    #[test]
    fn different_listener_after_shutdown_is_never_adopted() {
        let ops = serial_fake("Pixel", "offline");
        owners(&ops, 5554, [Some(42), Some(42), Some(99)]);
        let error = stop_target("emulator-5554", None, &ops, Duration::from_secs(1)).unwrap_err();
        assert!(error.to_string().contains("reused by PID 99"));
        assert_eq!(&*ops.kills.borrow(), &[5554]);
    }

    #[test]
    fn waits_for_original_emulator_parent_after_qemu_exits() {
        let ops = FakeOps {
            devices: vec![device("emulator-5554", "offline")],
            names: HashMap::from([(5554, "Pixel".into())]),
            parent_pid: Some(84),
            process_states: RefCell::new([true, true].into()),
            parent_process_states: RefCell::new([true, false].into()),
            ..Default::default()
        };
        owners(&ops, 5554, [Some(42), Some(42), None, None]);
        let result = stop_target("emulator-5554", None, &ops, Duration::from_secs(3));
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(&*ops.watched_pids.borrow(), &[42, 84]);
    }

    #[test]
    fn waits_for_emulator_shutdown_helper_bound_to_captured_qemu_pid() {
        let ops = FakeOps {
            parent_process_states: RefCell::new([true, false].into()),
            shutdown_helpers: RefCell::new([vec![], vec![88], vec![88], vec![]].into()),
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        owners(&ops, 5554, [None]);
        let mut processes = ProcessWatches(vec![WatchedProcess {
            pid: 42,
            role: ProcessRole::ConsoleOwner,
            watch: Box::new(FakeProcessLiveness { ops: &ops, pid: 42 }),
        }]);
        let started = Instant::now();
        wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            started + STOP_TIMEOUT,
            &ops,
            &mut processes,
        )
        .unwrap();
        assert!(started.elapsed() >= Duration::from_secs(2));
        assert_eq!(&*ops.watched_pids.borrow(), &[88]);
    }

    #[test]
    fn helper_enumeration_timeout_fails_closed() {
        let ops = FakeOps {
            helper_timeout: true,
            ..Default::default()
        };
        ops.kills.borrow_mut().push(5554);
        let mut processes = process_watches(&ops, 42);
        let start = Instant::now();
        let error = wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            start + Duration::from_millis(200),
            &ops,
            &mut processes,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_millis(200));
        assert_eq!(&*ops.events.borrow(), &["helper"]);
        assert!(ops.watched_pids.borrow().is_empty());
    }

    #[test]
    fn clean_shutdown_settles_with_few_console_probes() {
        let ops = FakeOps::default();
        ops.kills.borrow_mut().push(5554);
        let mut processes = process_watches(&ops, 42);
        ops.process_states.borrow_mut().push_back(false);
        wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            Instant::now() + Duration::from_secs(5),
            &ops,
            &mut processes,
        )
        .unwrap();
        assert!(ops.owner_events.borrow().len() <= 6);
    }

    #[test]
    fn same_pid_listener_after_captured_process_exit_is_ambiguous() {
        let ops = FakeOps::default();
        ops.kills.borrow_mut().push(5554);
        owners(&ops, 5554, std::iter::repeat_n(Some(42), 20));
        let mut processes = process_watches(&ops, 42);
        ops.process_states.borrow_mut().push_back(false);
        let error = wait_until_stopped(
            5554,
            "emulator-5554",
            42,
            Instant::now() + Duration::from_secs(2),
            &ops,
            &mut processes,
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("refusing ambiguous shutdown completion"));
    }

    #[test]
    fn serial_console_auth_failure_never_kills_or_falls_back() {
        let ops = FakeOps {
            devices: vec![device("emulator-5554", "device")],
            ..Default::default()
        };
        owners(&ops, 5554, [Some(1)]);
        let error = stop_target("emulator-5554", None, &ops, Duration::ZERO).unwrap_err();
        assert!(error
            .to_string()
            .contains("fake console authentication failed"));
        assert_eq!(&*ops.auth_calls.borrow(), &[5554]);
        no_kill(&ops);
    }

    #[test]
    fn process_that_exits_before_kill_is_not_stopped() {
        let ops = serial_fake("Pixel", "offline");
        ops.process_states.borrow_mut().push_back(false);
        assert_eq!(
            stop_target("emulator-5554", None, &ops, Duration::ZERO)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        no_kill(&ops);
    }

    #[test]
    fn absent_host_listener_owner_refuses_before_console_or_kill() {
        let ops = FakeOps {
            devices: vec![device("emulator-5554", "offline")],
            ..Default::default()
        };
        let error = stop_target("emulator-5554", None, &ops, Duration::ZERO).unwrap_err();
        assert!(error
            .to_string()
            .contains("no emulator console owns emulator-5554"));
        assert!(ops.auth_calls.borrow().is_empty());
        no_kill(&ops);
    }

    #[test]
    fn serial_qemu_contradiction_or_shell_failure_never_kills() {
        for evidence in [fake_shell("0\n", 0), fake_shell("1\n", 1)] {
            let mut ops = serial_fake("Pixel", "device");
            ops.qemu.insert("emulator-5554".into(), evidence);
            let error = stop_target("emulator-5554", None, &ops, Duration::ZERO).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(
                &*ops.shells.borrow(),
                &[("emulator-5554".into(), "getprop ro.kernel.qemu".into())]
            );
            no_kill(&ops);
        }
    }

    #[test]
    fn offline_exact_transport_skips_qemu_then_kills_and_waits_for_disappearance() {
        let ops = serial_fake("Pixel", "offline");
        let outcome = stop_target("emulator-5554", None, &ops, Duration::from_secs(3)).unwrap();
        assert_eq!(
            outcome,
            StopOutcome::Stopped {
                port: 5554,
                name: "Pixel".into()
            }
        );
        assert!(ops.shells.borrow().is_empty(), "offline path queried QEMU");
        assert_eq!(&*ops.kills.borrow(), &[5554]);
        assert_eq!(ops.owner_events.borrow().last(), Some(&(5554, None)));
        let events = ops.events.borrow();
        let kill = events.iter().position(|event| *event == "kill").unwrap();
        let disappearance = events.iter().rposition(|event| *event == "owner").unwrap();
        assert!(kill < disappearance);
    }

    #[test]
    fn missing_exact_transport_does_not_borrow_unrelated_emulator_evidence() {
        let ops = FakeOps {
            devices: vec![device("emulator-5556", "device")],
            names: HashMap::from([(5554, "Pixel".into())]),
            ..Default::default()
        };
        owners(&ops, 5554, [Some(1)]);
        let error = stop_target("emulator-5554", None, &ops, Duration::ZERO).unwrap_err();
        assert!(error
            .to_string()
            .contains("exact ADB transport emulator-5554 not found"));
        assert!(!ops
            .shells
            .borrow()
            .iter()
            .any(|call| call.0 == "emulator-5556"));
        no_kill(&ops);
    }

    #[test]
    fn unauthorized_transport_refuses_without_qemu_or_kill() {
        let ops = serial_fake("Pixel", "unauthorized");
        assert_eq!(
            stop_target("emulator-5554", None, &ops, Duration::ZERO)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(ops.shells.borrow().is_empty());
        no_kill(&ops);
    }

    #[test]
    fn physical_serial_refuses_before_console_scan() {
        let ops = FakeOps {
            devices: vec![device("R58M123456A", "device")],
            ..Default::default()
        };
        assert_eq!(
            stop_target("R58M123456A", None, &ops, Duration::ZERO)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(ops.auth_calls.borrow().is_empty());
        assert!(ops.owner_events.borrow().is_empty());
        no_kill(&ops);
    }

    #[test]
    fn name_mismatch_survives_and_exact_name_selects_only_matching_console() {
        let ops = FakeOps {
            devices: vec![
                device("emulator-5554", "device"),
                device("emulator-5556", "device"),
            ],
            names: HashMap::from([(5554, "Other_AVD".into()), (5556, "Pixel_9_API_36".into())]),
            qemu: HashMap::from([("emulator-5556".into(), fake_shell("1\n", 0))]),
            ..Default::default()
        };
        owners(&ops, 5554, [Some(10)]);
        owners(&ops, 5556, [Some(11), Some(11), None]);
        assert_eq!(
            stop_target("Pixel_9_API_36", None, &ops, Duration::from_secs(3)).unwrap(),
            StopOutcome::Stopped {
                port: 5556,
                name: "Pixel_9_API_36".into()
            }
        );
        assert_eq!(&*ops.kills.borrow(), &[5556]);
        assert_eq!(
            &*ops.shells.borrow(),
            &[("emulator-5556".into(), "getprop ro.kernel.qemu".into())]
        );
    }

    #[test]
    fn name_scan_auth_failure_fails_closed_without_kill() {
        let mut ops = FakeOps::default();
        ops.auth_fail.insert(5554);
        owners(&ops, 5554, [Some(10)]);
        let error = stop_target("Pixel", None, &ops, Duration::ZERO).unwrap_err();
        assert!(error
            .to_string()
            .contains("cannot authenticate console on 5554"));
        no_kill(&ops);
    }

    #[test]
    fn name_match_with_qemu_contradiction_never_kills() {
        let mut ops = serial_fake("Pixel_9_API_36", "device");
        ops.qemu.insert("emulator-5554".into(), fake_shell("0", 0));
        assert_eq!(
            stop_target("Pixel_9_API_36", None, &ops, Duration::ZERO)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        no_kill(&ops);
    }

    #[test]
    fn shutdown_error_and_timeout_never_report_success() {
        let mut failed = serial_fake("Pixel", "offline");
        failed.kill_fails = true;
        assert!(stop_target("emulator-5554", None, &failed, Duration::ZERO).is_err());
        assert_eq!(&*failed.kills.borrow(), &[5554]);
        assert_eq!(
            failed.owner_events.borrow().len(),
            2,
            "wait ran after failed kill"
        );

        let timeout = FakeOps {
            devices: vec![device("emulator-5554", "offline")],
            process_states: RefCell::new([true, true].into()),
            names: HashMap::from([(5554, "Pixel".into())]),
            ..Default::default()
        };
        owners(&timeout, 5554, [Some(42), Some(42)]);
        assert_eq!(
            stop_target("emulator-5554", None, &timeout, Duration::ZERO)
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(&*timeout.kills.borrow(), &[5554]);
    }

    #[test]
    fn existing_avd_with_only_mismatched_console_is_already_stopped() {
        let ops = FakeOps {
            exists: HashSet::from(["Pixel".into()]),
            names: HashMap::from([(5554, "Other".into())]),
            ..Default::default()
        };
        owners(&ops, 5554, [Some(10)]);
        assert_eq!(
            stop_target("Pixel", None, &ops, Duration::ZERO).unwrap(),
            StopOutcome::AlreadyStopped {
                name: "Pixel".into()
            }
        );
        no_kill(&ops);
    }

    #[test]
    fn multiple_exact_name_matches_refuse_without_kill() {
        let ops = FakeOps {
            devices: vec![
                device("emulator-5554", "offline"),
                device("emulator-5556", "offline"),
            ],
            names: HashMap::from([(5554, "Pixel".into()), (5556, "Pixel".into())]),
            ..Default::default()
        };
        owners(&ops, 5554, [Some(10)]);
        owners(&ops, 5556, [Some(11)]);
        let error = stop_target("Pixel", None, &ops, Duration::ZERO).unwrap_err();
        assert!(error.to_string().contains("multiple running emulators"));
        no_kill(&ops);
    }

    #[test]
    fn authenticated_stop_retires_only_after_shutdown_and_surfaces_retirement_failure() {
        let mut ops = serial_fake("Pixel", "device");
        ops.retirement_enabled = true;
        stop_authenticated(
            5554,
            "emulator-5554",
            42,
            "Pixel",
            &ops,
            Duration::from_secs(4),
        )
        .unwrap();
        assert_eq!(&*ops.retirement_events.borrow(), &["recheck", "retire"]);
        assert_eq!(&*ops.kills.borrow(), &[5554]);

        let mut failed = serial_fake("Pixel", "device");
        failed.retirement_enabled = true;
        failed.retirement_fails = true;
        let error = stop_authenticated(
            5554,
            "emulator-5554",
            42,
            "Pixel",
            &failed,
            Duration::from_secs(4),
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("emulator stopped, but reservation retirement failed"));
        assert_eq!(
            &*failed.kills.borrow(),
            &[5554],
            "authenticated stop completed before persistence error"
        );
        assert_eq!(&*failed.retirement_events.borrow(), &["recheck", "retire"]);
    }

    #[test]
    fn stop_without_matching_retirement_authority_keeps_existing_behavior() {
        let ops = serial_fake("Legacy", "device");
        stop_authenticated(
            5554,
            "emulator-5554",
            42,
            "Legacy",
            &ops,
            Duration::from_secs(4),
        )
        .unwrap();
        assert!(ops.retirement_events.borrow().is_empty());
        assert_eq!(&*ops.kills.borrow(), &[5554]);
    }
}
