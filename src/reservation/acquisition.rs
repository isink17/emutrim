#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "acquisition_macos.rs"]
mod macos;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use macos::{native_namespace_path, Namespace, Reservation};
#[cfg(windows)]
#[path = "acquisition_windows.rs"]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{
    inspect as inspect_windows, native_namespace_path, open_retirement_authority, Namespace,
    Reservation, WindowsRetirementAuthority,
};
#[cfg(not(any(windows, all(target_os = "macos", target_arch = "aarch64"))))]
#[allow(dead_code)]
pub(crate) fn native_namespace_path() -> std::io::Result<std::path::PathBuf> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "ET-12 acquisition is not qualified on this platform",
    ))
}

/// Why acquisition skipped a pair without failing launch. Carried as the payload of a
/// `WouldBlock` error so callers can count reasons without parsing messages.
#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unavailable {
    LockHeld,
    Quarantined,
    /// Windows only: macOS quarantines post-intent records instead of skipping them.
    #[cfg(windows)]
    PostIntent,
}

#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
impl Unavailable {
    pub(crate) fn error(self) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::WouldBlock, self)
    }

    pub(crate) fn of(error: &std::io::Error) -> Option<Self> {
        error.get_ref()?.downcast_ref::<Self>().copied()
    }
}

#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::LockHeld => "port pair reserved by cooperating process",
            Self::Quarantined => "outstanding launch intent quarantines port pair",
            #[cfg(windows)]
            Self::PostIntent => "post-intent port pair remains unavailable",
        })
    }
}

#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
impl std::error::Error for Unavailable {}
