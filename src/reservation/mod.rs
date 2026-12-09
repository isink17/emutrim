//! Read-only ET-23 observer for the reservation schema. It cannot create,
//! lock, repair, or mutate reservation state.

use crate::reservation_schema::{Record, State};
use serde::Serialize;
#[cfg(not(any(windows, all(target_os = "macos", target_arch = "aarch64"))))]
use std::io;
use std::path::PathBuf;

mod recovery;
#[allow(unused_imports)]
pub(crate) use recovery::{
    validate as validate_recovery, Evidence as RecoveryEvidence, OriginalIdentity,
};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "observer_macos.rs"]
mod macos;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use macos::inspect;
#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
pub(crate) use macos::inspect_at;

#[cfg(windows)]
pub(crate) use crate::reservation_acquisition::inspect_windows as inspect;

#[cfg(not(any(windows, all(target_os = "macos", target_arch = "aarch64"))))]
pub(crate) fn inspect() -> io::Result<Vec<ReservationInfo>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "reservation namespace ownership/ACL validation is not established on this platform",
    ))
}

#[derive(Clone, Debug)]
pub(crate) struct ReservationInfo {
    pub port: u16,
    pub adb_port: u16,
    pub record: Option<Record>,
    pub locked: Option<bool>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct InventoryItem {
    pub console_port: u16,
    pub adb_port: u16,
    pub state: String,
    pub schema_version: Option<u32>,
    pub locked: Option<bool>,
    pub avd_name: Option<String>,
    pub avd_path: Option<PathBuf>,
    pub quarantined: bool,
    pub reason: Option<String>,
}

pub(crate) fn inventory_items(records: Vec<ReservationInfo>) -> Vec<InventoryItem> {
    records
        .into_iter()
        .map(|item| {
            let (state, schema_version, avd_name, avd_path, quarantined) = match item.record {
                Some(record) => (
                    match (record.state, record.avd.is_none()) {
                        (State::SafeAbort, true) => "unused",
                        (State::Reserved, _) => "reserved",
                        (State::SocketsConfirmed, _) => "sockets-confirmed",
                        (State::LaunchIntent, _) => "launch-intent",
                        (State::SpawnedUnverified, _) => "spawned-unverified",
                        (State::VerifiedActive, _) => "verified-active",
                        (State::SafeAbort, false) => "safe-abort",
                        (State::Retired, _) => "retired",
                        (State::Quarantined, _) => "quarantined",
                    }
                    .into(),
                    Some(record.schema_version),
                    record.avd.as_ref().map(|avd| avd.name.clone()),
                    record.avd.map(|avd| avd.path),
                    record.state == State::Quarantined,
                ),
                None => (
                    if item
                        .reason
                        .as_deref()
                        .is_some_and(|reason| reason.starts_with("invalid:"))
                    {
                        "invalid"
                    } else {
                        "inaccessible"
                    }
                    .into(),
                    None,
                    None,
                    None,
                    false,
                ),
            };
            InventoryItem {
                console_port: item.port,
                adb_port: item.adb_port,
                state,
                schema_version,
                locked: item.locked,
                avd_name,
                avd_path,
                quarantined,
                reason: item.reason,
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "observer_tests.rs"]
mod tests;
