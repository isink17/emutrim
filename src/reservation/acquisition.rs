// ET-12 acquisition remains disconnected from production launch pending lifecycle proof.
#![allow(dead_code)]

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "acquisition_macos.rs"]
mod macos;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[cfg(test)]
pub(crate) use macos::native_namespace_path;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
#[allow(dead_code)]
pub(crate) fn native_namespace_path() -> std::io::Result<std::path::PathBuf> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "ET-12 acquisition is not qualified on this platform",
    ))
}
