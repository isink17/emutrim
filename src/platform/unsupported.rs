use super::{ProcessSample, ProcessStats};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn diagnostic_process_start_identity(pid: u32) -> io::Result<Option<String>> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let fields = stat
        .rsplit_once(')')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid process stat"))?
        .1
        .split_whitespace()
        .collect::<Vec<_>>();
    let start_ticks = fields.get(19).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "process start identity missing")
    })?;
    Ok(Some(format!("linux-proc-v1:{start_ticks}")))
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn diagnostic_process_start_identity(_pid: u32) -> io::Result<Option<String>> {
    Ok(None)
}

pub(crate) fn diagnostic_process_alive(pid: u32, identity: &str) -> io::Result<Option<bool>> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        match diagnostic_process_start_identity(pid) {
            Ok(Some(current)) => Ok(Some(current == identity)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Some(false)),
            Err(_) => Ok(None),
            Ok(None) => Ok(None),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (pid, identity);
        Ok(None)
    }
}

pub(crate) fn diagnostic_process_id_alive(pid: u32) -> io::Result<Option<bool>> {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        let result = unsafe { kill(pid as i32, 0) };
        if result == 0 {
            return Ok(Some(true));
        }
        return match io::Error::last_os_error().raw_os_error() {
            Some(3) => Ok(Some(false)),
            _ => Ok(None),
        };
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Ok(None)
    }
}

pub fn tcp_listener_image(_port: u16) -> io::Result<Option<(u32, PathBuf)>> {
    Ok(None)
}

pub fn console_owner_pid(_port: u16) -> io::Result<Option<u32>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process-to-console identity verification is unsupported on this host",
    ))
}

pub struct ProcessWatch;

impl ProcessWatch {
    pub fn open(_pid: u32) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "process liveness checks are unsupported on this host",
        ))
    }

    pub fn is_alive(&self) -> io::Result<bool> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "process liveness checks are unsupported on this host",
        ))
    }
}

pub fn process_parent_pid(_pid: u32) -> io::Result<Option<u32>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process parent lookup is unsupported on this host",
    ))
}

pub fn shutdown_helper_pids(_pid: u32, _deadline: Instant) -> io::Result<Vec<u32>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Emulator shutdown helper lookup is unsupported on this host",
    ))
}

pub fn terminate_launch_descendants(_launch_pid: u32, _timeout: Duration) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "launch descendant cleanup is unsupported on this host",
    ))
}

pub fn belongs_to_launch(_owner_pid: u32, _launch_pid: u32) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process-to-console identity verification is unsupported on this host",
    ))
}

pub fn process_stats(_pid: u32) -> io::Result<ProcessStats> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "native process stats are currently supported on Windows only",
    ))
}

pub fn process_sample(_pid: u32) -> io::Result<ProcessSample> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process metrics are not implemented on this platform",
    ))
}

#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
#[test]
fn diagnostic_process_identity_tracks_current_process() {
    let pid = std::process::id();
    let identity = diagnostic_process_start_identity(pid).unwrap().unwrap();
    assert_eq!(
        diagnostic_process_alive(pid, &identity).unwrap(),
        Some(true)
    );
    assert_eq!(
        diagnostic_process_alive(pid, "linux-proc-v1:wrong").unwrap(),
        Some(false)
    );
}
