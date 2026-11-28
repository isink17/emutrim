use std::io;

#[cfg(unix)]
pub(crate) fn diagnostic_process_group_alive(pgid: u32) -> io::Result<Option<bool>> {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let result = unsafe { kill(-(pgid as i32), 0) };
    if result == 0 {
        return Ok(Some(true));
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(1) => Ok(Some(true)),
        Some(3) => Ok(Some(false)),
        _ => Ok(None),
    }
}

#[cfg(not(unix))]
pub(crate) fn diagnostic_process_group_alive(_pgid: u32) -> io::Result<Option<bool>> {
    Ok(None)
}

#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(not(any(windows, target_os = "macos")))]
mod unsupported;

#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(not(any(windows, target_os = "macos")))]
pub use unsupported::*;
#[cfg(windows)]
pub use windows::*;

#[cfg(windows)]
pub(crate) fn diagnostic_process_alive(pid: u32, identity: &str) -> io::Result<Option<bool>> {
    match windows::diagnostic_process_alive(pid, identity)? {
        Some(alive) => Ok(Some(alive)),
        None => windows::diagnostic_process_id_alive(pid),
    }
}

#[cfg(windows)]
pub(crate) fn diagnostic_job_has_processes(generation: &str) -> io::Result<Option<bool>> {
    windows::PersistentJob::diagnostic_has_processes(generation)
}

#[cfg(target_os = "macos")]
pub(crate) fn diagnostic_process_alive(pid: u32, identity: &str) -> io::Result<Option<bool>> {
    let watch = macos::ProcessWatch::recorded(pid, identity);
    match watch.is_alive() {
        Ok(alive) => Ok(Some(alive)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Some(false)),
        Err(_) => Ok(None),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn diagnostic_process_id_alive(pid: u32) -> io::Result<Option<bool>> {
    match macos::ProcessWatch::open(pid).and_then(|watch| watch.is_alive()) {
        Ok(alive) => Ok(Some(alive)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Some(false)),
        Err(_) => Ok(None),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn diagnostic_process_alive(_pid: u32, _identity: &str) -> io::Result<Option<bool>> {
    unsupported::diagnostic_process_alive(_pid, _identity)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn diagnostic_process_id_alive(pid: u32) -> io::Result<Option<bool>> {
    unsupported::diagnostic_process_id_alive(pid)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn diagnostic_process_start_identity(pid: u32) -> io::Result<Option<String>> {
    unsupported::diagnostic_process_start_identity(pid)
}

pub const fn supports_verified_integrated_start() -> bool {
    cfg!(any(
        windows,
        all(target_os = "macos", target_arch = "aarch64")
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn integrated_start_capability_matches_supported_hosts() {
        assert_eq!(
            super::supports_verified_integrated_start(),
            cfg!(any(
                windows,
                all(target_os = "macos", target_arch = "aarch64")
            ))
        );
    }
}

/// One reading of a process for dashboard metrics. `start` identifies the process instance
/// (start time), so a reused PID is never attributed to an earlier process.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessSample {
    pub start: String,
    /// User plus system CPU time consumed since the process started, across all threads.
    pub cpu_seconds: f64,
    /// Host physical memory resident for the process (macOS resident size, Windows working set).
    pub resident_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessStats {
    pub pid: u32,
    pub working_set_bytes: u64,
    pub private_bytes: u64,
    pub cpu_seconds: f64,
    pub thread_count: u32,
    pub handle_count: Option<u32>,
}
