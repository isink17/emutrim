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
