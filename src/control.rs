//! ET-14 fleet status model and control API shared by the CLI and future dashboard controls.
//!
//! Status is derived from independent evidence: managed Emulator processes, ADB transports
//! with authenticated console names, reservation records, pending reset markers, per-AVD
//! operation records and the instance limit. Each source is read separately, so a status is
//! not an atomic snapshot. Missing or conflicting evidence yields `Unknown`, never `Stopped`.
//! Controls act only on managed AVDs, call the same functions as the CLI commands, and report
//! progress through a caller-supplied sink instead of stdout.

use crate::lifecycle::Sink;
use crate::managed::operation::{self, ActiveOperation, LastOperation};
use crate::managed::{self, fleet, Layout};
use crate::reservation::InventoryItem;
use serde::Serialize;
use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Observed {
    Stopped,
    /// Emulator process present, no ADB transport yet.
    Starting,
    Booting,
    Ready,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Lifecycle {
    Stopped,
    Starting,
    Booting,
    Ready,
    Stopping,
    Restarting,
    Resetting,
    Failed,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Control {
    Start,
    Stop,
    Restart,
    Reset,
    Clear,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct Availability {
    pub operation: Control,
    pub available: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct ReservationView {
    pub console_port: u16,
    pub state: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Instance {
    pub avd: String,
    pub ownership: &'static str,
    pub api: Option<String>,
    pub ram_mb: Option<u32>,
    pub observed: Observed,
    pub lifecycle: Lifecycle,
    /// Why `observed` or `lifecycle` is not simply what the evidence suggests.
    pub reasons: Vec<String>,
    pub serial: Option<String>,
    pub console_port: Option<u16>,
    pub adb_state: Option<String>,
    pub boot_completed: Option<bool>,
    pub process_pids: Vec<u32>,
    pub reservations: Vec<ReservationView>,
    pub pending_reset: bool,
    pub active_operation: Option<ActiveOperation>,
    pub last_operation: Option<LastOperation>,
    pub operations: Vec<Availability>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct LimitStatus {
    pub effective: usize,
    pub configured: usize,
    pub command: Option<usize>,
    pub ceiling: usize,
    pub in_use: usize,
    pub active: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct FleetStatus {
    pub schema_version: u32,
    pub adb_available: bool,
    pub limit: Option<LimitStatus>,
    pub instances: Vec<Instance>,
    /// Evidence that could not be gathered; affected instances report `unknown`.
    pub errors: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct AdbTarget {
    pub serial: String,
    pub state: String,
    pub console_port: Option<u16>,
    /// AVD name from the authenticated console; `None` when it could not be read.
    pub console_name: Option<String>,
    pub boot_completed: Option<Result<bool, String>>,
}

/// Everything status derivation reads, gathered once so derivation is testable without a
/// host. Sources are read one after another; they are not one atomic observation.
#[derive(Clone, Debug)]
pub(crate) struct Evidence {
    pub managed: Result<Vec<String>, String>,
    pub external: Vec<String>,
    pub processes: Result<Vec<(u32, Vec<String>)>, String>,
    pub adb: Result<Vec<AdbTarget>, String>,
    pub reservations: Result<Vec<InventoryItem>, String>,
    pub pending_resets: Result<Vec<String>, String>,
    pub operations: BTreeMap<String, operation::View>,
    pub limit: Result<LimitStatus, String>,
    /// AVD config metadata keyed by `(ownership, name)`; absent when unreadable.
    pub metadata: BTreeMap<(&'static str, String), crate::avd::InventoryMetadata>,
}

fn adb_addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5037)
}

/// Reads host state without changing it. Never waits for an admission in progress: the
/// instance limit is then reported unavailable.
pub(crate) fn gather(layout: &Layout) -> Evidence {
    let managed = managed::managed_avd_names(layout).map_err(|error| error.to_string());
    let external_base = crate::avd::avd_base().ok().filter(|base| {
        base.canonicalize().ok() != layout.avd.canonicalize().ok() || !layout.avd.exists()
    });
    let external = external_base
        .as_ref()
        .and_then(|base| crate::avd::list_mode_at(base, false).ok())
        .unwrap_or_default();
    let mut metadata = BTreeMap::new();
    for name in managed.iter().flatten() {
        if let Ok(found) = crate::avd::inventory_metadata_at(&layout.avd, name, true) {
            metadata.insert(("managed", name.clone()), found);
        }
    }
    for name in &external {
        if let Some(found) = external_base
            .as_ref()
            .and_then(|base| crate::avd::inventory_metadata_at(base, name, false).ok())
        {
            metadata.insert(("external", name.clone()), found);
        }
    }
    let operations = managed
        .iter()
        .flatten()
        .map(|name| (name.clone(), operation::observe(layout, name)))
        .collect();
    let limit = fleet::usage(layout, std::time::Duration::ZERO)
        .map(|(limits, active)| LimitStatus {
            effective: limits.effective(),
            configured: limits.configured,
            command: limits.command,
            ceiling: fleet::CEILING,
            in_use: active.len(),
            active: active.into_iter().collect(),
        })
        .map_err(|error| error.to_string());
    Evidence {
        managed,
        external,
        processes: managed::managed_processes(layout).map_err(|error| error.to_string()),
        adb: adb_targets(adb_addr()),
        reservations: crate::reservation::inspect()
            .map(crate::reservation::inventory_items)
            .map_err(|error| error.to_string()),
        pending_resets: managed::reset::pending_names(layout).map_err(|error| error.to_string()),
        operations,
        limit,
        metadata,
    }
}

fn adb_targets(addr: SocketAddr) -> Result<Vec<AdbTarget>, String> {
    let devices = crate::adb::track::devices(addr).map_err(|error| error.to_string())?;
    Ok(devices
        .into_iter()
        .map(|device| {
            let console_port = crate::avd::console_port(&device.serial);
            let console_name = console_port
                .filter(|port| {
                    crate::platform::console_owner_pid(*port)
                        .ok()
                        .flatten()
                        .is_some()
                })
                .and_then(|port| crate::avd::console::avd_name(port).ok());
            let boot_completed = (device.state == "device" && console_port.is_some()).then(|| {
                crate::adb::shell::boot_completed(addr, &device.serial)
                    .map_err(|error| error.to_string())
            });
            AdbTarget {
                serial: device.serial,
                state: device.state,
                console_port,
                console_name,
                boot_completed,
            }
        })
        .collect())
}

pub(crate) fn status() -> io::Result<FleetStatus> {
    Ok(derive(&gather(&Layout::resolve()?)))
}

pub(crate) fn derive(evidence: &Evidence) -> FleetStatus {
    let mut errors = Vec::new();
    for (source, result) in [
        ("managed manifest", evidence.managed.as_ref().err()),
        ("managed processes", evidence.processes.as_ref().err()),
        ("ADB", evidence.adb.as_ref().err()),
        ("reservations", evidence.reservations.as_ref().err()),
        ("pending resets", evidence.pending_resets.as_ref().err()),
        ("instance limit", evidence.limit.as_ref().err()),
    ] {
        if let Some(error) = result {
            errors.push(format!("{source}: {error}"));
        }
    }
    let managed: &[String] = evidence.managed.as_deref().unwrap_or_default();
    let mut instances: Vec<Instance> = managed
        .iter()
        .map(|name| derive_managed(name, evidence))
        .collect();
    instances.extend(
        evidence
            .external
            .iter()
            .map(|name| derive_external(name, managed, evidence)),
    );
    instances.sort_by(|a, b| a.avd.cmp(&b.avd).then(a.ownership.cmp(b.ownership)));
    FleetStatus {
        schema_version: 1,
        adb_available: evidence.adb.is_ok(),
        limit: evidence.limit.as_ref().ok().cloned(),
        instances,
        errors,
    }
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn targets_for<'a>(name: &str, evidence: &'a Evidence) -> Vec<&'a AdbTarget> {
    evidence
        .adb
        .iter()
        .flatten()
        .filter(|target| {
            target
                .console_name
                .as_deref()
                .is_some_and(|avd| same(avd, name))
        })
        .collect()
}

/// Reservation records naming this AVD whose state leaves the instance uncertain or live.
const LIVE_RESERVATIONS: [&str; 5] = [
    "reserved",
    "sockets-confirmed",
    "launch-intent",
    "spawned-unverified",
    "verified-active",
];

fn derive_managed(name: &str, evidence: &Evidence) -> Instance {
    let mut reasons = Vec::new();
    let pids: Option<Vec<u32>> = match &evidence.processes {
        Ok(processes) => Some(
            processes
                .iter()
                .filter(|(_, avds)| avds.iter().any(|avd| same(avd, name)))
                .map(|(pid, _)| *pid)
                .collect(),
        ),
        Err(_) => {
            reasons.push("managed processes could not be inspected".to_owned());
            None
        }
    };
    let unidentified: Vec<u32> = evidence
        .processes
        .iter()
        .flatten()
        .filter(|(_, avds)| avds.is_empty())
        .map(|(pid, _)| *pid)
        .collect();
    let targets = targets_for(name, evidence);
    let target = match targets.as_slice() {
        [] => None,
        [target] => Some(*target),
        _ => {
            reasons.push("several ADB transports report this AVD".to_owned());
            None
        }
    };
    let reservations: Vec<&InventoryItem> = evidence
        .reservations
        .iter()
        .flatten()
        .filter(|item| item.avd_name.as_deref().is_some_and(|avd| same(avd, name)))
        .filter(|item| LIVE_RESERVATIONS.contains(&item.state.as_str()) || item.quarantined)
        .collect();
    let pending_reset = match &evidence.pending_resets {
        Ok(names) => names.iter().any(|pending| same(pending, name)),
        Err(_) => {
            reasons.push("pending reset state could not be read".to_owned());
            true
        }
    };

    let observed = if targets.len() > 1 {
        Observed::Unknown
    } else {
        match &pids {
            None => Observed::Unknown,
            Some(pids) if pids.is_empty() => {
                let live: Vec<_> = reservations
                    .iter()
                    .filter(|item| LIVE_RESERVATIONS.contains(&item.state.as_str()))
                    .collect();
                if target.is_some() {
                    reasons.push(
                        "ADB reports this AVD but no managed Emulator process runs it".to_owned(),
                    );
                    Observed::Unknown
                } else if let Some(item) = live.first() {
                    reasons.push(format!(
                        "reservation emulator-{} is {} without a managed Emulator process",
                        item.console_port, item.state
                    ));
                    Observed::Unknown
                } else if !unidentified.is_empty() {
                    reasons.push(format!(
                        "managed Emulator process(es) without an identifiable AVD: {unidentified:?}"
                    ));
                    Observed::Unknown
                } else {
                    Observed::Stopped
                }
            }
            Some(_) => match (&evidence.adb, target) {
                (Err(_), _) => {
                    reasons.push("Emulator process runs but ADB is unavailable".to_owned());
                    Observed::Unknown
                }
                (Ok(_), None) => Observed::Starting,
                (Ok(_), Some(target)) if target.state != "device" => Observed::Booting,
                (Ok(_), Some(target)) => match &target.boot_completed {
                    Some(Ok(true)) => Observed::Ready,
                    Some(Ok(false)) => Observed::Booting,
                    Some(Err(error)) => {
                        reasons.push(format!("boot state unreadable: {error}"));
                        Observed::Unknown
                    }
                    None => Observed::Unknown,
                },
            },
        }
    };
    for item in reservations.iter().filter(|item| item.quarantined) {
        reasons.push(format!(
            "reservation emulator-{} is quarantined and is not reused",
            item.console_port
        ));
    }

    let view = evidence.operations.get(name).cloned().unwrap_or_default();
    let lifecycle = lifecycle(observed, &view, &mut reasons);
    let limit = evidence.limit.as_ref().ok();
    let operations = availability(name, observed, &view, pending_reset, limit, &evidence.limit);
    let metadata = evidence.metadata.get(&("managed", name.to_owned()));
    Instance {
        avd: name.to_owned(),
        ownership: "managed",
        api: metadata.and_then(|metadata| metadata.api.clone()),
        ram_mb: metadata.and_then(|metadata| metadata.ram_mb),
        observed,
        lifecycle,
        reasons,
        serial: target.map(|target| target.serial.clone()),
        console_port: target.and_then(|target| target.console_port),
        adb_state: target.map(|target| target.state.clone()),
        boot_completed: target.and_then(|target| target.boot_completed.clone()?.ok()),
        process_pids: pids.unwrap_or_default(),
        reservations: reservations
            .iter()
            .map(|item| ReservationView {
                console_port: item.console_port,
                state: item.state.clone(),
            })
            .collect(),
        pending_reset,
        active_operation: view.active.clone(),
        last_operation: view.last.clone(),
        operations,
    }
}

fn lifecycle(observed: Observed, view: &operation::View, reasons: &mut Vec<String>) -> Lifecycle {
    match &view.active {
        Some(ActiveOperation::Recorded { operation, .. }) => match operation {
            operation::Operation::Start => match observed {
                Observed::Booting | Observed::Ready => Lifecycle::Booting,
                _ => Lifecycle::Starting,
            },
            operation::Operation::Stop => Lifecycle::Stopping,
            operation::Operation::Restart => Lifecycle::Restarting,
            operation::Operation::Reset => Lifecycle::Resetting,
            operation::Operation::Clear => from_observed(observed),
        },
        Some(ActiveOperation::Unknown) => {
            reasons.push("AVD lock is held by an operation that has not recorded itself".into());
            Lifecycle::Unknown
        }
        None => match &view.last {
            Some(last) if last.result != "succeeded" && observed != Observed::Stopped => {
                reasons.push(format!(
                    "last {:?} {}; the instance is still {:?}",
                    last.operation, last.result, observed
                ));
                Lifecycle::Failed
            }
            _ => from_observed(observed),
        },
    }
}

fn from_observed(observed: Observed) -> Lifecycle {
    match observed {
        Observed::Stopped => Lifecycle::Stopped,
        Observed::Starting => Lifecycle::Starting,
        Observed::Booting => Lifecycle::Booting,
        Observed::Ready => Lifecycle::Ready,
        Observed::Unknown => Lifecycle::Unknown,
    }
}

fn availability(
    name: &str,
    observed: Observed,
    view: &operation::View,
    pending_reset: bool,
    limit: Option<&LimitStatus>,
    limit_result: &Result<LimitStatus, String>,
) -> Vec<Availability> {
    let busy = view
        .active
        .as_ref()
        .map(|_| "another lifecycle operation holds this AVD".to_owned());
    let capacity = match (limit, limit_result) {
        (Some(limit), _)
            if limit.in_use >= limit.effective
                && !limit.active.iter().any(|active| same(active, name)) =>
        {
            Some(format!(
                "managed instance limit reached ({} of {})",
                limit.in_use, limit.effective
            ))
        }
        (None, Err(error)) => Some(format!("instance limit unavailable: {error}")),
        _ => None,
    };
    let not_stopped =
        (observed != Observed::Stopped).then(|| format!("instance is not stopped ({observed:?})"));
    let stopped = (observed == Observed::Stopped).then(|| "instance is stopped".to_owned());
    let pending = pending_reset.then(|| "pending reset; run reset to finish it".to_owned());
    let pick = |operation, reasons: [&Option<String>; 3]| {
        let reason = reasons.into_iter().flatten().next().cloned();
        Availability {
            operation,
            available: reason.is_none(),
            reason,
        }
    };
    vec![
        pick(
            Control::Start,
            [&busy, &pending, &not_stopped.clone().or(capacity.clone())],
        ),
        pick(Control::Stop, [&busy, &stopped, &None]),
        pick(Control::Restart, [&busy, &pending, &stopped]),
        pick(Control::Reset, [&busy, &not_stopped, &capacity]),
        pick(Control::Clear, [&busy, &not_stopped, &None]),
    ]
}

fn derive_external(name: &str, managed: &[String], evidence: &Evidence) -> Instance {
    let mut reasons = Vec::new();
    let targets = targets_for(name, evidence);
    let shared = managed.iter().any(|managed| same(managed, name));
    let observed = match (&evidence.adb, targets.as_slice()) {
        (Err(_), _) => {
            reasons.push("ADB is unavailable".to_owned());
            Observed::Unknown
        }
        (Ok(_), [_]) if shared => {
            reasons.push("a managed AVD has the same name; ADB identity is ambiguous".into());
            Observed::Unknown
        }
        (Ok(_), [target]) if target.state != "device" => Observed::Booting,
        (Ok(_), [target]) => match &target.boot_completed {
            Some(Ok(true)) => Observed::Ready,
            Some(Ok(false)) => Observed::Booting,
            _ => Observed::Unknown,
        },
        (Ok(targets), []) => {
            let unnamed = targets
                .iter()
                .any(|target| target.console_port.is_some() && target.console_name.is_none());
            if unnamed {
                reasons.push("an emulator transport could not be authenticated".to_owned());
                Observed::Unknown
            } else {
                Observed::Stopped
            }
        }
        (Ok(_), _) => {
            reasons.push("several ADB transports report this AVD".to_owned());
            Observed::Unknown
        }
    };
    let target = (targets.len() == 1 && !shared).then(|| targets[0]);
    let read_only = Some("external AVDs are read-only".to_owned());
    let metadata = evidence.metadata.get(&("external", name.to_owned()));
    Instance {
        avd: name.to_owned(),
        ownership: "external",
        api: metadata.and_then(|metadata| metadata.api.clone()),
        ram_mb: metadata.and_then(|metadata| metadata.ram_mb),
        observed,
        lifecycle: from_observed(observed),
        reasons,
        serial: target.map(|target| target.serial.clone()),
        console_port: target.and_then(|target| target.console_port),
        adb_state: target.map(|target| target.state.clone()),
        boot_completed: target.and_then(|target| target.boot_completed.clone()?.ok()),
        process_pids: Vec::new(),
        reservations: Vec::new(),
        pending_reset: false,
        active_operation: None,
        last_operation: None,
        operations: [
            Control::Start,
            Control::Stop,
            Control::Restart,
            Control::Reset,
            Control::Clear,
        ]
        .into_iter()
        .map(|operation| Availability {
            operation,
            available: false,
            reason: read_only.clone(),
        })
        .collect(),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ErrorKind {
    NotFound,
    ReadOnly,
    Busy,
    LimitReached,
    Refused,
    InvalidInput,
    Failed,
}

#[derive(Debug, Serialize)]
pub(crate) struct ControlError {
    pub kind: ErrorKind,
    pub message: String,
    /// Instances counted against the limit when `kind` is `limit-reached`.
    pub in_use: Option<Vec<String>>,
    pub limit: Option<usize>,
}

impl From<io::Error> for ControlError {
    fn from(error: io::Error) -> Self {
        if let Some(reached) = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<fleet::LimitReached>())
        {
            return Self {
                kind: ErrorKind::LimitReached,
                message: error.to_string(),
                in_use: Some(reached.in_use.clone()),
                limit: Some(reached.limit),
            };
        }
        let kind = match error.kind() {
            io::ErrorKind::NotFound => ErrorKind::NotFound,
            io::ErrorKind::WouldBlock => ErrorKind::Busy,
            io::ErrorKind::PermissionDenied => ErrorKind::Refused,
            io::ErrorKind::InvalidInput => ErrorKind::InvalidInput,
            _ => ErrorKind::Failed,
        };
        Self {
            kind,
            message: error.to_string(),
            in_use: None,
            limit: None,
        }
    }
}

impl From<ControlError> for io::Error {
    fn from(error: ControlError) -> Self {
        let kind = match error.kind {
            ErrorKind::NotFound => io::ErrorKind::NotFound,
            ErrorKind::Busy | ErrorKind::LimitReached => io::ErrorKind::WouldBlock,
            ErrorKind::ReadOnly | ErrorKind::Refused => io::ErrorKind::PermissionDenied,
            ErrorKind::InvalidInput => io::ErrorKind::InvalidInput,
            ErrorKind::Failed => io::ErrorKind::Other,
        };
        io::Error::new(kind, error.message)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct Started {
    pub avd: String,
    pub serial: String,
    pub console_port: u16,
    /// `already-applied`, `slimmed`, or `not-modified` (`no_slim`).
    pub guest: &'static str,
}

// ponytail: no in-tree caller until the dashboard wires its controls.
#[allow(dead_code)]
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct Stopped {
    pub avd: String,
    /// `None` when the AVD was already stopped.
    pub console_port: Option<u16>,
}

/// Controls refuse anything but a manifest-listed managed AVD; an external AVD of that name is
/// reported as read-only.
fn require_managed(layout: &Layout, name: &str, external: &[String]) -> Result<(), ControlError> {
    match managed::resolve_managed_avd(layout, name) {
        Ok(_) => Ok(()),
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && external.iter().any(|external| external == name) =>
        {
            Err(ControlError {
                kind: ErrorKind::ReadOnly,
                message: format!(
                    "{name:?} is an external AVD; fleet controls are read-only for it"
                ),
                in_use: None,
                limit: None,
            })
        }
        Err(error) => Err(error.into()),
    }
}

fn external_names() -> Vec<String> {
    crate::avd::avd_base()
        .ok()
        .and_then(|base| crate::avd::list_mode_at(&base, false).ok())
        .unwrap_or_default()
}

/// Re-derives availability immediately before queuing a dashboard operation. The browser's
/// disabled state is only presentation; this closes duplicate and stale-state submissions.
pub(crate) fn authorize_operation(name: &str, operation: Control) -> Result<(), ControlError> {
    let layout = Layout::resolve()?;
    require_managed(&layout, name, &external_names())?;
    let status = derive(&gather(&layout));
    let instance = status
        .instances
        .iter()
        .find(|instance| instance.ownership == "managed" && instance.avd == name)
        .ok_or_else(|| ControlError {
            kind: ErrorKind::NotFound,
            message: format!("managed AVD {name:?} was not observed"),
            in_use: None,
            limit: None,
        })?;
    let available = instance
        .operations
        .iter()
        .find(|availability| availability.operation == operation)
        .is_some_and(|availability| availability.available);
    if available {
        Ok(())
    } else {
        Err(ControlError {
            kind: ErrorKind::Busy,
            message: format!("{operation:?} is unavailable for {name:?}"),
            in_use: None,
            limit: None,
        })
    }
}

// ponytail: no in-tree caller until the dashboard wires its controls.
#[allow(dead_code)]
pub(crate) fn start(
    options: &crate::StartArgs,
    progress: Sink<'_>,
) -> Result<Started, ControlError> {
    require_managed(&Layout::resolve()?, &options.name, &external_names())?;
    Ok(started(options, crate::start_avd(options, true, progress)?))
}

fn started(options: &crate::StartArgs, report: crate::StartReport) -> Started {
    Started {
        avd: options.name.clone(),
        serial: report.serial,
        console_port: report.port,
        guest: match report.slim {
            Some(crate::SlimResult::AlreadyApplied) => "already-applied",
            Some(crate::SlimResult::Slimmed(_)) => "slimmed",
            None => "not-modified",
        },
    }
}

// ponytail: no in-tree caller until the dashboard wires its controls.
#[allow(dead_code)]
pub(crate) fn stop(name: &str) -> Result<Stopped, ControlError> {
    require_managed(&Layout::resolve()?, name, &external_names())?;
    Ok(stopped(name, crate::commands::stop::stop_avd(name)?))
}

// ponytail: no in-tree caller until the dashboard wires its controls.
#[allow(dead_code)]
fn stopped(name: &str, outcome: crate::commands::stop::StopOutcome) -> Stopped {
    Stopped {
        avd: name.to_owned(),
        console_port: match outcome {
            crate::commands::stop::StopOutcome::Stopped { port, .. } => Some(port),
            crate::commands::stop::StopOutcome::AlreadyStopped { .. } => None,
        },
    }
}

/// Stop, then start with the same admission as any start, under one hold of the AVD lock so
/// no other start, stop, reset or clear of this AVD runs in between. Another AVD may still
/// take the freed capacity first: the start then fails with `limit-reached` and the AVD stays
/// stopped.
pub(crate) fn restart(
    options: &crate::StartArgs,
    progress: Sink<'_>,
) -> Result<Started, ControlError> {
    let layout = Layout::resolve()?;
    require_managed(&layout, &options.name, &external_names())?;
    let launch = restart_locked(
        &layout,
        &options.name,
        || crate::commands::stop::stop_locked(&options.name),
        || crate::launch_locked(&layout, options, true, progress),
    )?;
    Ok(started(options, crate::finish_start(options, launch)?))
}

fn restart_locked<S, T>(
    layout: &Layout,
    name: &str,
    stop: impl FnOnce() -> io::Result<S>,
    start: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let operation = operation::begin(layout, name, operation::Operation::Restart)?;
    operation.finish(stop().and_then(|_| start()))
}

/// Confirmed reset; it leaves the AVD stopped.
pub(crate) fn reset(
    name: &str,
    reservation_port: Option<u16>,
    progress: Sink<'_>,
) -> Result<(), ControlError> {
    require_managed(&Layout::resolve()?, name, &external_names())?;
    Ok(crate::commands::reset::reset_avd(
        name,
        true,
        reservation_port,
        progress,
    )?)
}

// ponytail: no in-tree caller until the dashboard wires its controls.
#[allow(dead_code)]
/// Confirmed clear of one stopped managed AVD's resources.
pub(crate) fn clear(name: &str) -> Result<(), ControlError> {
    let layout = Layout::resolve()?;
    require_managed(&layout, name, &external_names())?;
    let plan = managed::plan_clear(&layout, Some(name))?;
    plan.check_running(&managed::SystemClearOps)?;
    Ok(crate::commands::clear::execute(
        plan,
        &managed::SystemClearOps,
    )?)
}

/// Explicitly authorized recovery of one managed AVD's exact verified-active reservation.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) fn recover_orphan(name: &str, requested_port: Option<u16>) -> Result<u16, ControlError> {
    let layout = Layout::resolve()?;
    require_managed(&layout, name, &external_names())?;
    let _avd_lock = managed::lock_avd(&layout, name)?;
    let target = managed::resolve_managed_avd(&layout, name)?;
    let candidates: Vec<_> = crate::reservation::inspect()?
        .into_iter()
        .filter_map(|item| item.record)
        .filter(|record| record.state == crate::reservation_schema::State::VerifiedActive)
        .filter(|record| requested_port.is_none_or(|port| record.port == port))
        .filter(|record| {
            record
                .avd
                .as_ref()
                .is_some_and(|avd| avd.name == name && avd.path == target.avd_dir())
        })
        .collect();
    let record = match candidates.as_slice() {
        [record] => record,
        [] => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no exact VERIFIED_ACTIVE managed reservation record",
            )
            .into())
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "multiple matching reservations; specify --reservation-port",
            )
            .into())
        }
    };
    if requested_port.is_some_and(|port| port != record.port) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "requested reservation port does not match a managed record",
        )
        .into());
    }
    let port = record.port;
    let mut authority = crate::reservation_acquisition::open_orphan_recovery(port, record)?;
    authority.recover_orphaned()?;
    Ok(port)
}

/// `None` restores the default limit. Lowering it never stops running instances.
pub(crate) fn configure_limit(
    layout: &Layout,
    limit: Option<usize>,
) -> Result<LimitStatus, ControlError> {
    fleet::configure(layout, limit)?;
    let (limits, active) = fleet::usage(layout, fleet::ADMISSION_WAIT)?;
    Ok(LimitStatus {
        effective: limits.effective(),
        configured: limits.configured,
        command: limits.command,
        ceiling: fleet::CEILING,
        in_use: active.len(),
        active: active.into_iter().collect(),
    })
}

/// `emutrim fleet [--json]`.
pub(crate) fn run(args: Vec<String>) -> io::Result<()> {
    if let [name, confirm] = args.as_slice() {
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let _ = name;
        if confirm == "--recover-orphan" {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                let port = recover_orphan(name, None).map_err(io::Error::from)?;
                println!("recovered orphan reservation for {name} on emulator-{port}");
                return Ok(());
            }
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "orphan recovery requires Apple Silicon macOS",
            ));
        }
    }
    if args.len() == 4 && args[1] == "--recover-orphan" && args[2] == "--reservation-port" {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let port = args[3].parse().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid reservation port")
            })?;
            let recovered = recover_orphan(&args[0], Some(port)).map_err(io::Error::from)?;
            println!(
                "recovered orphan reservation for {} on emulator-{recovered}",
                args[0]
            );
            return Ok(());
        }
    }
    let json = args.as_slice() == ["--json"];
    if !args.is_empty() && !json {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: fleet [--json]",
        ));
    }
    let status = status()?;
    if json {
        crate::output::success(status);
        return Ok(());
    }
    if let Some(limit) = &status.limit {
        println!(
            "managed instances: {} of {} in use (configured {}, ceiling {})",
            limit.in_use, limit.effective, limit.configured, limit.ceiling
        );
    }
    for instance in &status.instances {
        let operation = match &instance.active_operation {
            Some(ActiveOperation::Recorded { operation, .. }) => format!("{operation:?}"),
            Some(ActiveOperation::Unknown) => "unknown".into(),
            None => "-".into(),
        };
        println!(
            "{}\t{}\t{:?}\t{}\toperation {}{}",
            instance.avd,
            instance.ownership,
            instance.lifecycle,
            instance.serial.as_deref().unwrap_or("-"),
            operation,
            if instance.pending_reset {
                "\tpending reset"
            } else {
                ""
            }
        );
        for reason in &instance.reasons {
            println!("  {reason}");
        }
    }
    for error in &status.errors {
        println!("unavailable: {error}");
    }
    Ok(())
}

/// `emutrim restart <AVD> [--headless]`: managed AVDs only.
pub(crate) fn run_restart(args: Vec<String>) -> io::Result<()> {
    let (name, headless) = match args.as_slice() {
        [name] if !name.starts_with('-') => (name, false),
        [name, flag] if !name.starts_with('-') && flag == "--headless" => (name, true),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: restart <AVD> [--headless]",
            ))
        }
    };
    let started = restart(
        &crate::StartArgs {
            name: name.clone(),
            headless,
            ..Default::default()
        },
        &crate::lifecycle::print_progress,
    )?;
    println!("restarted {} as {}", started.avd, started.serial);
    Ok(())
}

#[cfg(test)]
mod tests;
