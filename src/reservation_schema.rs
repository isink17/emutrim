use serde::{Deserialize, Serialize};
#[cfg(any(test, windows, all(target_os = "macos", target_arch = "aarch64")))]
use std::io;
use std::path::PathBuf;

pub(crate) const FIRST_CONSOLE_PORT: u16 = 5554;
pub(crate) const LAST_CONSOLE_PORT: u16 = 5682;
#[cfg(any(test, windows, all(target_os = "macos", target_arch = "aarch64")))]
pub(crate) const CONSOLE_PORT_COUNT: usize = 65;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum State {
    Reserved,
    SocketsConfirmed,
    LaunchIntent,
    SpawnedUnverified,
    VerifiedActive,
    SafeAbort,
    Retired,
    Quarantined,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AvdIdentity {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub schema_version: u32,
    pub port: u16,
    pub serial: String,
    pub avd: Option<AvdIdentity>,
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_job: Option<WindowsJobIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub macos_process: Option<MacosProcessIdentity>,
}

/// The verified console owner of a macOS launch; `start_time` is `native-v1:<sec>.<usec>`
/// or, in records written before it, a legacy `ps -o lstart=` string.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MacosProcessIdentity {
    pub pid: u32,
    pub start_time: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WindowsJobIdentity {
    pub generation: String,
    pub process_id: Option<u32>,
    pub process_creation_ticks: Option<u64>,
}

#[cfg(any(test, windows, all(target_os = "macos", target_arch = "aarch64")))]
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn valid_port(port: u16) -> bool {
    (FIRST_CONSOLE_PORT..=LAST_CONSOLE_PORT).contains(&port) && port.is_multiple_of(2)
}

#[cfg(any(test, windows, all(target_os = "macos", target_arch = "aarch64")))]
impl Record {
    /// Windows reuses RETIRED only on Job identity, so it never accepts a macOS process.
    fn has_foreign_identity(&self, windows: bool) -> bool {
        windows && self.macos_process.is_some()
    }

    pub(crate) fn parse(bytes: &[u8], port: u16) -> io::Result<Self> {
        if bytes.len() > 16 * 1024 {
            return Err(invalid("reservation record exceeds size limit"));
        }
        let record: Self =
            serde_json::from_slice(bytes).map_err(|_| invalid("invalid reservation record"))?;
        if !valid_port(port)
            || record.schema_version != 1
            || record.port != port
            || record.serial != format!("emulator-{port}")
            || (record.avd.is_none() && record.state != State::SafeAbort)
        {
            return Err(invalid("reservation identity or schema mismatch"));
        }
        if let Some(avd) = &record.avd {
            if avd.name.is_empty()
                || avd.name.len() > 128
                || !avd
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                || avd.name == "."
                || avd.name == ".."
                || !avd.path.is_absolute()
                || avd
                    .path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(invalid("invalid requested AVD identity"));
            }
        }
        if let Some(job) = &record.windows_job {
            if job.generation.len() != 32
                || !job
                    .generation
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                || job.process_id.is_some() != job.process_creation_ticks.is_some()
                || job.process_id == Some(0)
                || job.process_creation_ticks == Some(0)
                || (record.state == State::LaunchIntent && job.process_id.is_some())
                || (matches!(
                    record.state,
                    State::SpawnedUnverified | State::VerifiedActive
                ) && job.process_id.is_none())
                || (record.state == State::Retired && job.process_id.is_none())
                || matches!(
                    record.state,
                    State::Reserved | State::SocketsConfirmed | State::SafeAbort
                )
            {
                return Err(invalid("invalid Windows Job ownership metadata"));
            }
        }
        if let Some(process) = &record.macos_process {
            if record.windows_job.is_some()
                || process.pid == 0
                || process.pid > i32::MAX as u32
                || process.start_time.is_empty()
                || process.start_time.len() > 64
                || !process
                    .start_time
                    .bytes()
                    .all(|byte| byte.is_ascii_graphic() || byte == b' ')
                || !matches!(
                    record.state,
                    State::VerifiedActive | State::Retired | State::Quarantined
                )
            {
                return Err(invalid("invalid macOS process ownership metadata"));
            }
        }
        if record.has_foreign_identity(cfg!(windows)) {
            return Err(invalid("launch identity is not native to this platform"));
        }
        if record.state == State::Retired
            && record.windows_job.is_none()
            && record.macos_process.is_none()
        {
            return Err(invalid("retired record lacks launch process identity"));
        }
        Ok(record)
    }
}

#[cfg(test)]
#[path = "reservation/schema_tests.rs"]
mod tests;
