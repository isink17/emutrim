use std::env;
use std::fs::{self, OpenOptions};
use std::io;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

pub(crate) mod fleet;
pub(crate) mod operation;
pub(crate) mod reset;
mod setup;

#[derive(Clone, Debug)]
pub struct Layout {
    pub root: PathBuf,
    pub managed: PathBuf,
    pub sdk: PathBuf,
    pub avd: PathBuf,
    pub tmp: PathBuf,
    pub manifest: PathBuf,
}

impl Layout {
    pub fn resolve() -> io::Result<Self> {
        Self::resolve_from(|key| env::var_os(key), env::current_dir()?, cfg!(windows))
    }

    fn resolve_from(
        mut get_env: impl FnMut(&str) -> Option<std::ffi::OsString>,
        cwd: PathBuf,
        windows: bool,
    ) -> io::Result<Self> {
        let root = match get_env("EMUTRIM_HOME") {
            Some(path) if !path.is_empty() => PathBuf::from(path),
            _ => {
                let key = if windows { "USERPROFILE" } else { "HOME" };
                get_env(key)
                    .map(PathBuf::from)
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("{key} unavailable; set EMUTRIM_HOME"),
                        )
                    })?
                    .join(".emutrim")
            }
        };
        let root = if root.is_absolute() {
            root
        } else {
            cwd.join(root)
        };
        let managed = root.join("managed");
        Ok(Self {
            root,
            sdk: managed.join("sdk"),
            avd: managed.join("avd"),
            tmp: managed.join("tmp"),
            manifest: managed.join("manifest.json"),
            managed,
        })
    }
}

pub(crate) fn ensure_emulator_home(layout: &Layout) -> io::Result<()> {
    setup::ensure_emulator_home(layout)
}

pub fn run(args: Vec<String>) -> io::Result<()> {
    let action = args.first().map(String::as_str).unwrap_or("help");
    let layout = Layout::resolve()?;
    match action {
        "root" if args.len() == 1 => {
            println!("root {}", layout.root.display());
            println!("managed {}", layout.managed.display());
            println!("sdk {}", layout.sdk.display());
            println!("avd {}", layout.avd.display());
            println!("tmp {}", layout.tmp.display());
            println!("manifest {}", layout.manifest.display());
            Ok(())
        }
        "status" if args.len() == 1 => status(&layout),
        "clean" => {
            if args.iter().skip(1).any(|arg| arg != "--yes") {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "usage: emutrim managed clean [--yes]",
                ));
            }
            clean(&layout, args.iter().skip(1).any(|arg| arg == "--yes"))
        }
        "setup" => setup(&layout, parse_setup(&args[1..])?),
        "limit" => fleet::run_limit(&layout, &args[1..]),
        "help" if args.len() == 1 => {
            println!("managed root|status|limit [1-10|default]|setup [AVD] [--image=PACKAGE]|clean [--yes]\nsetup without AVD prepares or repairs the managed AVDs; with AVD it adds a new managed AVD sharing the installed SDK. --image selects its google_apis system image.\nManaged setup supports Windows x86_64 and Apple Silicon macOS arm64.\nDefault EmuTrim managed root: ~/.emutrim\nOverride: EMUTRIM_HOME\nlimit stores the managed instance limit (default 10, the hard ceiling); EMUTRIM_MAX_INSTANCES can only lower it for one command.");
            Ok(())
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: emutrim managed root|status|limit [1-10|default]|setup [AVD] [--image=PACKAGE]|clean [--yes]",
        )),
    }
}

fn parse_setup(args: &[String]) -> io::Result<setup::Request> {
    let mut request = setup::Request::default();
    for arg in args {
        let slot = match arg.strip_prefix("--image=") {
            Some(image) => (&mut request.image, image),
            None if !arg.starts_with('-') => (&mut request.name, arg.as_str()),
            None => (&mut request.image, ""),
        };
        if slot.1.is_empty() || slot.0.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: emutrim managed setup [AVD] [--image=PACKAGE]",
            ));
        }
        *slot.0 = Some(slot.1.to_owned());
    }
    Ok(request)
}

/// Exclusive lock serializing setup, clear and clean. It lives in the root, outside the
/// managed tree that clean deletes, so it stays valid while clean holds it.
pub(crate) fn lock_manifest(layout: &Layout) -> io::Result<fs::File> {
    lock_file(
        &layout.root.join("managed.lock"),
        "another EmuTrim command is updating the managed manifest; retry when it finishes",
    )
}

/// Locks every AVD the manifest lists. An unreadable manifest locks nothing: managed start
/// cannot resolve its target then either.
fn lock_manifest_avds(layout: &Layout) -> io::Result<Vec<fs::File>> {
    let Ok(manifest) = read_manifest(layout) else {
        return Ok(Vec::new());
    };
    manifest["avds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(|name| lock_avd(layout, name))
        .collect()
}

/// Exclusive per-AVD lock serializing start, reset and clear of one managed AVD.
pub(crate) fn lock_avd(layout: &Layout, name: &str) -> io::Result<fs::File> {
    let dir = lock_dir(layout, "avd-locks")?;
    lock_file(
        &dir.join(format!("{}.lock", avd_lock_id(name))),
        &format!("another EmuTrim command is starting, resetting or clearing managed AVD {name:?}; retry when it finishes"),
    )
}

fn lock_dir(layout: &Layout, name: &str) -> io::Result<PathBuf> {
    let dir = layout.root.join(name);
    match fs::symlink_metadata(&dir) {
        Ok(metadata) if is_link_or_reparse(&metadata) || !metadata.is_dir() => {
            return Err(invalid_manifest("lock directory is not a directory"))
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir_all(&dir)?,
        Err(error) => return Err(error),
    }
    Ok(dir)
}

// AVD names resolve case-insensitively on the default macOS and Windows file systems.
fn avd_lock_id(name: &str) -> String {
    name.to_ascii_lowercase()
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether another handle holds the lock at `path`. A lock that cannot be opened or probed
/// counts as held (fail closed). Probing may briefly take a free lock.
pub(crate) fn lock_held(path: &Path) -> bool {
    let Ok(file) = open_lock_no_follow(path) else {
        return true;
    };
    // Same grace as `lock_file`: a spawning child may briefly share the descriptor.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    loop {
        match file.try_lock() {
            Ok(()) => return false,
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(_) => return true,
        }
    }
}

fn lock_file(path: &Path, busy: &str) -> io::Result<fs::File> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if is_link_or_reparse(&metadata) || !metadata.is_file() => {
            return Err(invalid_manifest("lock is not a regular file"))
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let file = open_lock_no_follow(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid_manifest("lock is not a regular file"));
    }
    // A child spawned by any thread briefly shares this descriptor before exec, delaying
    // release by a few milliseconds; only a lock still held after the grace period is busy.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    loop {
        match file.try_lock() {
            Ok(()) => {
                verify_lock_identity(path, &file)?;
                return Ok(file);
            }
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, busy.to_owned()))
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

#[cfg(unix)]
fn open_lock_no_follow(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    const O_NOFOLLOW: i32 = 0x100;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "aarch64", target_arch = "arm")
    ))]
    const O_NOFOLLOW: i32 = 0o100000;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        not(any(target_arch = "aarch64", target_arch = "arm"))
    ))]
    const O_NOFOLLOW: i32 = 0o400000;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .custom_flags(O_NOFOLLOW)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
fn open_lock_no_follow(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    // No FILE_SHARE_DELETE: the lock file cannot be renamed or replaced while held.
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .share_mode(0x1 | 0x2)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if has_reparse_attribute(file.metadata()?.file_attributes()) {
        return Err(invalid_manifest("lock is a reparse point"));
    }
    Ok(file)
}

/// The locked handle must still be the file at `path`; a rename or swap after open would
/// leave this process locking an inode other EmuTrim commands no longer reach.
#[cfg(unix)]
fn verify_lock_identity(path: &Path, file: &fs::File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let opened = file.metadata()?;
    let current = fs::symlink_metadata(path)?;
    if current.file_type().is_symlink()
        || !current.is_file()
        || (current.dev(), current.ino()) != (opened.dev(), opened.ino())
    {
        return Err(invalid_manifest("lock file changed while it was opened"));
    }
    Ok(())
}

#[cfg(windows)]
fn verify_lock_identity(_: &Path, _: &fs::File) -> io::Result<()> {
    Ok(())
}

fn status(layout: &Layout) -> io::Result<()> {
    println!("managed root: {}", layout.root.display());
    println!("managed SDK: {}", layout.sdk.display());
    println!("managed AVD home: {}", layout.avd.display());
    println!(
        "Emulator: {}",
        crate::avd::emulator_path(&layout.sdk).is_file()
    );
    let adb = layout
        .sdk
        .join("platform-tools")
        .join(if cfg!(windows) { "adb.exe" } else { "adb" });
    println!("Platform-Tools: {}", adb.is_file());
    for entry in read_dirs(&layout.sdk.join("system-images"))? {
        println!("system image: {}", entry.display());
    }
    for entry in read_dirs(&layout.avd)? {
        if entry.extension().is_some_and(|ext| ext == "avd") {
            println!(
                "AVD: {}",
                entry.file_stem().unwrap_or_default().to_string_lossy()
            );
        }
    }
    println!("logical disk usage: {} bytes", disk_usage(&layout.managed)?);
    let (limits, active) = fleet::usage(layout, fleet::ADMISSION_WAIT)?;
    println!("{}", fleet::describe(&limits));
    println!(
        "managed instances: {} of {} in use",
        active.len(),
        limits.effective()
    );
    for instance in active {
        println!("managed instance: {instance}");
    }
    match fs::read_to_string(&layout.manifest) {
        Ok(data) => println!(
            "manifest: {}",
            data.lines()
                .find(|line| line.contains("\"schema\""))
                .unwrap_or("schema unavailable")
                .trim()
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => println!("manifest: absent"),
        Err(e) => return Err(e),
    }
    Ok(())
}

fn read_dirs(path: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::read_dir(path) {
        Ok(entries) => entries.map(|e| e.map(|entry| entry.path())).collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn disk_usage(path: &Path) -> io::Result<u64> {
    if !path.exists() {
        return Ok(0);
    }
    let meta = fs::symlink_metadata(path)?;
    if is_link_or_reparse(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "managed tree contains symlink; refusing unsafe traversal",
        ));
    }
    if meta.is_file() {
        return Ok(meta.len());
    }
    read_dirs(path)?.iter().try_fold(0u64, |n, child| {
        n.checked_add(disk_usage(child)?)
            .ok_or_else(|| io::Error::other("disk usage overflow"))
    })
}

fn clean(layout: &Layout, yes: bool) -> io::Result<()> {
    clean_with(layout, yes, running_managed_emulators)
}

fn clean_with(
    layout: &Layout,
    yes: bool,
    running: impl Fn(&Layout) -> io::Result<Vec<String>>,
) -> io::Result<()> {
    // Held from the final check through deletion so setup or clear cannot start in between.
    let lock = match fs::symlink_metadata(&layout.root) {
        Ok(_) => Some(lock_manifest(layout)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    // Managed start holds only its AVD lock; holding every AVD lock keeps a launch from
    // starting between the final process check and deletion.
    let avd_locks = match &lock {
        Some(Ok(_)) => Some(lock_manifest_avds(layout)),
        _ => None,
    };
    let busy = match (&lock, &avd_locks) {
        (Some(Err(error)), _) => Some(format!("managed manifest busy: {error}")),
        (_, Some(Err(error))) => Some(format!("managed AVD busy: {error}")),
        _ => None,
    };
    let mut plan = plan_managed_clean_with(layout, &running);
    if plan.blocker.is_none() && plan.exists {
        plan.blocker = busy.clone();
    }
    println!("{}", clean_summary(&plan));
    if !plan.exists && plan.blocker.is_none() {
        return Ok(());
    }
    if let Some(reason) = &plan.blocker {
        println!("cleanup blocked: {reason}");
    } else {
        println!("cleanup: eligible via managed clean");
    }
    if !yes {
        return Ok(());
    }
    if let Some(reason) = plan.blocker {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
    }
    // Replan immediately before the mutation to catch changed paths or process state.
    let current = plan_managed_clean_with(layout, &running);
    if let Some(reason) = current.blocker {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
    }
    if current.exists {
        fs::remove_dir_all(&current.path)?;
    }
    println!("managed payloads removed");
    Ok(())
}

fn clean_summary(plan: &ManagedCleanPlan) -> String {
    if !plan.exists && plan.blocker.is_none() {
        return format!(
            "managed environment already absent: {}",
            plan.path.display()
        );
    }
    format!(
        "would remove {} ({})",
        plan.path.display(),
        plan.size
            .map_or_else(|| "size unknown".into(), |size| format!("{size} bytes"))
    )
}

#[derive(Clone, Debug)]
pub(crate) struct ManagedCleanPlan {
    pub(crate) path: PathBuf,
    pub(crate) exists: bool,
    pub(crate) size: Option<u64>,
    pub(crate) blocker: Option<String>,
}

pub(crate) fn plan_managed_clean(layout: &Layout) -> ManagedCleanPlan {
    plan_managed_clean_with(layout, running_managed_emulators)
}

fn plan_managed_clean_with(
    layout: &Layout,
    running: impl FnOnce(&Layout) -> io::Result<Vec<String>>,
) -> ManagedCleanPlan {
    let make = |exists, size, blocker| ManagedCleanPlan {
        path: layout.managed.clone(),
        exists,
        size,
        blocker,
    };
    let metadata = match fs::symlink_metadata(&layout.managed) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return make(false, Some(0), None),
        Err(error) => {
            return make(
                false,
                None,
                Some(format!("managed path inaccessible: {error}")),
            )
        }
    };
    if is_link_or_reparse(&metadata) {
        return make(
            true,
            None,
            Some("managed path is a symlink or reparse point".into()),
        );
    }
    if !metadata.is_dir() {
        return make(true, None, Some("managed path is not a directory".into()));
    }
    let root = match fs::symlink_metadata(&layout.root) {
        Ok(meta) if meta.is_dir() && !is_link_or_reparse(&meta) => layout.root.canonicalize(),
        Ok(_) => {
            return make(
                true,
                None,
                Some("EmuTrim root is not a real directory".into()),
            )
        }
        Err(error) => {
            return make(
                true,
                None,
                Some(format!("EmuTrim root unavailable: {error}")),
            )
        }
    };
    let managed = match layout.managed.canonicalize() {
        Ok(path) => path,
        Err(error) => {
            return make(
                true,
                None,
                Some(format!("managed path unavailable: {error}")),
            )
        }
    };
    let root = match root {
        Ok(path) => path,
        Err(error) => {
            return make(
                true,
                None,
                Some(format!("EmuTrim root unavailable: {error}")),
            )
        }
    };
    if managed != root.join("managed") || !managed.starts_with(&root) {
        return make(true, None, Some("managed path escapes EmuTrim root".into()));
    }
    let size = match disk_usage(&layout.managed) {
        Ok(size) => size,
        Err(error) => {
            return make(
                true,
                None,
                Some(format!("unsafe or inaccessible managed tree: {error}")),
            )
        }
    };
    let active = match running(layout) {
        Ok(active) => active,
        Err(error) => {
            return make(
                true,
                Some(size),
                Some(format!("running Emulator state unknown: {error}")),
            )
        }
    };
    if !active.is_empty() {
        return make(
            true,
            Some(size),
            Some(format!(
                "managed Emulator running; PID(s): {}",
                active.join(", ")
            )),
        );
    }
    make(true, Some(size), None)
}

#[derive(Clone, Debug)]
pub(crate) struct ClearTarget {
    name: String,
    avd_dir: PathBuf,
    ini: PathBuf,
}

impl ClearTarget {
    pub(crate) fn name(&self) -> String {
        self.name.clone()
    }
    pub(crate) fn avd_dir(&self) -> &Path {
        &self.avd_dir
    }
    pub(crate) fn ini(&self) -> &Path {
        &self.ini
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ClearPlan {
    layout: Layout,
    manifest: serde_json::Value,
    targets: Vec<ClearTarget>,
    environment: bool,
}

const FIRST_CONSOLE_PORT: u16 = 5554;
const LAST_CONSOLE_PORT: u16 = 5682;

pub(crate) trait ClearOps {
    fn console_owner(&self, port: u16) -> io::Result<Option<u32>>;
    /// Listening console ports in one query, or `None` to scan port by port.
    fn console_ports(&self) -> io::Result<Option<Vec<u16>>> {
        Ok(None)
    }
    fn console_avd_name(&self, port: u16) -> io::Result<String>;
    /// `(pid, command)` for processes whose executable is under `emulator_dir`; `command`
    /// starts at the executable path relative to `emulator_dir`.
    fn managed_emulator_processes(
        &self,
        _emulator_dir: &Path,
    ) -> io::Result<Vec<(String, String)>> {
        Ok(Vec::new())
    }
    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir_all(path)
    }
    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }
    fn replace_manifest(&self, from: &Path, to: &Path) -> io::Result<()> {
        replace_file(from, to)
    }
}

pub(crate) struct SystemClearOps;

impl ClearOps for SystemClearOps {
    fn console_owner(&self, port: u16) -> io::Result<Option<u32>> {
        crate::platform::console_owner_pid(port)
    }
    #[cfg(target_os = "macos")]
    fn console_ports(&self) -> io::Result<Option<Vec<u16>>> {
        Ok(Some(
            crate::platform::console_owners()?
                .into_iter()
                .map(|(port, _)| port)
                .collect(),
        ))
    }
    fn console_avd_name(&self, port: u16) -> io::Result<String> {
        crate::avd::console::avd_name(port)
    }
    fn managed_emulator_processes(&self, emulator_dir: &Path) -> io::Result<Vec<(String, String)>> {
        managed_emulator_processes_in(emulator_dir)
    }
}

pub(crate) fn plan_clear(layout: &Layout, requested: Option<&str>) -> io::Result<ClearPlan> {
    let manifest = read_manifest(layout)?;
    let mut targets = resolve_managed_avds(layout, &manifest)?;
    if let Some(name) = requested {
        let Some(target) = targets.iter().find(|target| target.name == name).cloned() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("managed AVD {name:?} not found"),
            ));
        };
        targets = vec![target];
    }
    if requested.is_none() {
        reset::refuse_if_any_pending(layout)?;
    } else {
        for target in &targets {
            reset::refuse_if_pending(layout, target)?;
        }
    }
    Ok(ClearPlan {
        layout: layout.clone(),
        manifest,
        targets,
        environment: requested.is_none(),
    })
}

pub(crate) fn resolve_managed_avd(layout: &Layout, name: &str) -> io::Result<ClearTarget> {
    let manifest = read_manifest(layout)?;
    resolve_managed_avds(layout, &manifest)?
        .into_iter()
        .find(|target| target.name == name)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("managed AVD {name:?} not found"),
            )
        })
}

/// AVD names the managed manifest lists; none when no managed environment exists.
pub(crate) fn managed_avd_names(layout: &Layout) -> io::Result<Vec<String>> {
    let manifest = match read_manifest(layout) {
        Ok(manifest) => manifest,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    Ok(manifest["avds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect())
}

/// `(pid, AVD names)` of managed Emulator processes; shared helpers are left out and an
/// empty name list means the AVD could not be identified.
pub(crate) fn managed_processes(layout: &Layout) -> io::Result<Vec<(u32, Vec<String>)>> {
    let emulator_dir = layout.sdk.join("emulator");
    Ok(
        emulator_processes(&process_table(&emulator_dir)?, &emulator_dir)
            .into_iter()
            .filter_map(|(pid, command)| {
                let avds = process_avds(&command)?;
                Some((
                    pid.parse().ok()?,
                    avds.into_iter()
                        .filter(|avd| !avd.is_empty())
                        .map(str::to_owned)
                        .collect(),
                ))
            })
            .collect(),
    )
}

fn read_manifest(layout: &Layout) -> io::Result<serde_json::Value> {
    validate_manifest_file(layout)?;
    let data = fs::read(&layout.manifest)?;
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&data).map_err(invalid_manifest)?;
    let object = manifest
        .as_object_mut()
        .ok_or_else(|| invalid_manifest("manifest must be an object"))?;
    if object.get("schema").and_then(serde_json::Value::as_u64) != Some(1) {
        return Err(invalid_manifest("unsupported managed manifest schema"));
    }
    if object
        .get("avds")
        .and_then(serde_json::Value::as_array)
        .is_none()
    {
        return Err(invalid_manifest("manifest avds must be an array"));
    }
    Ok(manifest)
}

fn resolve_managed_avds(
    layout: &Layout,
    manifest: &serde_json::Value,
) -> io::Result<Vec<ClearTarget>> {
    let names = manifest["avds"]
        .as_array()
        .ok_or_else(|| invalid_manifest("manifest avds must be an array"))?;
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen = std::collections::HashSet::new();
    let avd_root = canonical_avd_root(layout)?;
    let mut targets = Vec::with_capacity(names.len());
    for value in names {
        let name = value
            .as_str()
            .filter(|name| safe_avd_name(name))
            .ok_or_else(|| invalid_manifest("manifest contains invalid AVD identity"))?;
        let identity_key = if cfg!(any(windows, target_os = "macos")) {
            name.to_ascii_lowercase()
        } else {
            name.to_owned()
        };
        if !seen.insert(identity_key) {
            return Err(invalid_manifest("duplicate AVD identity in manifest"));
        }
        let avd_dir = avd_root.join(format!("{name}.avd"));
        let ini = avd_root.join(format!("{name}.ini"));
        validate_owned_path(&avd_dir, &avd_root, true)?;
        validate_owned_path(&ini, &avd_root, false)?;
        if avd_dir.exists() || ini.exists() {
            let ini_text = fs::read_to_string(&ini).map_err(|e| {
                invalid_manifest(format!(
                    "managed AVD {name:?} has no readable identity file: {e}"
                ))
            })?;
            let recorded = ini_text
                .lines()
                .find_map(|line| line.strip_prefix("path="))
                .ok_or_else(|| {
                    invalid_manifest(format!("managed AVD {name:?} .ini has no path"))
                })?;
            let recorded_path = Path::new(recorded);
            if !recorded_path.is_absolute()
                || recorded_path
                    .components()
                    .any(|c| c == Component::ParentDir)
                || if avd_dir.exists() {
                    recorded_path.canonicalize()? != avd_dir.canonicalize()?
                } else {
                    recorded_path
                        .parent()
                        .and_then(|parent| parent.canonicalize().ok())
                        .as_deref()
                        != Some(avd_root.as_path())
                        || recorded_path.file_name() != avd_dir.file_name()
                }
            {
                return Err(invalid_manifest(format!(
                    "managed AVD {name:?} .ini path is not its owned directory"
                )));
            }
        }
        targets.push(ClearTarget {
            name: name.into(),
            avd_dir,
            ini,
        });
    }
    Ok(targets)
}

fn validate_manifest_file(layout: &Layout) -> io::Result<()> {
    let managed = layout.managed.canonicalize()?;
    let metadata = fs::symlink_metadata(&layout.manifest)?;
    let expected = managed.join(layout.manifest.file_name().unwrap_or_default());
    if is_link_or_reparse(&metadata)
        || !metadata.is_file()
        || layout
            .manifest
            .parent()
            .and_then(|path| path.canonicalize().ok())
            .as_deref()
            != Some(managed.as_path())
        || layout.manifest.canonicalize()? != expected
    {
        return Err(invalid_manifest(
            "manifest file is outside managed metadata area or is a link",
        ));
    }
    Ok(())
}

fn invalid_manifest(message: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("unsafe managed manifest: {message}"),
    )
}

pub(crate) fn safe_avd_name(name: &str) -> bool {
    let valid = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c));
    valid && !(cfg!(windows) && is_windows_reserved_device_name(name))
}

fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|digit| digit.len() == 1 && matches!(digit.as_bytes()[0], b'1'..=b'9'))
        })
}

fn canonical_avd_root(layout: &Layout) -> io::Result<PathBuf> {
    let root = layout.root.canonicalize()?;
    let managed = layout.managed.canonicalize()?;
    let sdk = layout.sdk.canonicalize()?;
    let avd = layout.avd.canonicalize()?;
    if managed == root
        || !managed.starts_with(&root)
        || sdk == managed
        || !sdk.starts_with(&managed)
        || avd == managed
        || avd == sdk
        || !avd.starts_with(&managed)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "managed AVD root relationship is unsafe",
        ));
    }
    for path in [&layout.root, &layout.managed, &layout.avd] {
        if is_link_or_reparse(&fs::symlink_metadata(path)?) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "managed AVD root contains link",
            ));
        }
    }
    Ok(avd)
}

fn validate_owned_path(path: &Path, avd_root: &Path, directory: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid_manifest("owned path has no parent"))?;
    if parent != avd_root || path == avd_root {
        return Err(invalid_manifest("owned path escapes AVD home"));
    }
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(meta) if is_link_or_reparse(&meta) => {
            return Err(invalid_manifest(
                "owned AVD path is a symlink or reparse point",
            ))
        }
        Ok(meta) if directory && !meta.is_dir() => {
            return Err(invalid_manifest("owned AVD payload is not a directory"))
        }
        Ok(meta) if !directory && !meta.is_file() => {
            return Err(invalid_manifest("owned AVD definition is not a file"))
        }
        _ => {}
    }
    if directory {
        validate_tree_no_links(path)?;
    }
    if path.canonicalize()? != path {
        return Err(invalid_manifest("owned path has ambiguous canonical form"));
    }
    Ok(())
}

fn validate_tree_no_links(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let device = {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(path)?.dev()
    };
    validate_tree_no_links_on_device(path, {
        #[cfg(unix)]
        {
            Some(device)
        }
        #[cfg(not(unix))]
        {
            None
        }
    })
}

fn validate_tree_no_links_on_device(path: &Path, _device: Option<u64>) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        let metadata = fs::symlink_metadata(&child)?;
        if is_link_or_reparse(&metadata) {
            return Err(invalid_manifest(format!(
                "owned AVD tree contains link: {}",
                child.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if Some(metadata.dev()) != _device {
                return Err(invalid_manifest(format!(
                    "owned AVD tree crosses filesystem boundary: {}",
                    child.display()
                )));
            }
        }
        if metadata.is_dir() {
            validate_tree_no_links_on_device(&child, _device)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_type().is_symlink() || has_reparse_attribute(metadata.file_attributes())
}

#[cfg(windows)]
fn has_reparse_attribute(attributes: u32) -> bool {
    attributes & 0x400 != 0
}

#[cfg(not(windows))]
pub(crate) fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

impl ClearPlan {
    pub(crate) fn targets(&self) -> &[ClearTarget] {
        &self.targets
    }
    pub(crate) fn only(mut self, name: &str) -> Self {
        self.targets.retain(|target| target.name == name);
        self.environment = false;
        self
    }

    /// Per-AVD locks held across the running check and deletion so start and reset cannot race.
    /// One recorded clear operation per target; each holds that AVD's lock.
    pub(crate) fn begin_targets(&self) -> io::Result<Vec<operation::Guard>> {
        let names: Vec<&str> = self
            .targets
            .iter()
            .map(|target| target.name.as_str())
            .collect();
        operation::begin_all(&self.layout, &names, operation::Operation::Clear)
    }

    pub(crate) fn check_running(&self, ops: &impl ClearOps) -> io::Result<()> {
        check_targets_not_running(&self.targets, &self.layout, ops, self.environment)
    }

    pub(crate) fn execute_with(mut self, ops: &impl ClearOps) -> io::Result<()> {
        validate_manifest_file(&self.layout)?;
        if self.targets.is_empty() {
            return Ok(());
        }
        let _lock = lock_manifest(&self.layout)?;
        if read_manifest(&self.layout)? != self.manifest {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "managed manifest changed after the clear plan; rerun clear",
            ));
        }
        for target in &self.targets {
            reset::refuse_if_pending(&self.layout, target)?;
        }
        for target in &self.targets {
            validate_owned_path(&target.avd_dir, &canonical_avd_root(&self.layout)?, true)?;
            validate_owned_path(&target.ini, &canonical_avd_root(&self.layout)?, false)?;
        }
        let removed: std::collections::HashSet<_> = self
            .targets
            .iter()
            .map(|target| target.name.as_str())
            .collect();
        let avds = self
            .manifest
            .get_mut("avds")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or_else(|| invalid_manifest("manifest avds changed after validation"))?;
        avds.retain(|entry| !entry.as_str().is_some_and(|name| removed.contains(name)));
        if let Some(images) = self
            .manifest
            .get_mut("avd_images")
            .and_then(serde_json::Value::as_object_mut)
        {
            images.retain(|name, _| !removed.contains(name.as_str()));
        }
        let prepared_manifest = prepare_manifest(&self.layout.manifest, &self.manifest)?;
        for target in &self.targets {
            if target.avd_dir.exists() {
                if let Err(error) = ops.remove_dir_all(&target.avd_dir) {
                    let _ = fs::remove_file(&prepared_manifest);
                    return Err(error);
                }
            }
            if target.ini.exists() {
                if let Err(error) = ops.remove_file(&target.ini) {
                    let _ = fs::remove_file(&prepared_manifest);
                    return Err(error);
                }
            }
        }
        let result = ops.replace_manifest(&prepared_manifest, &self.layout.manifest);
        if result.is_err() {
            let _ = fs::remove_file(&prepared_manifest);
        }
        result
    }
}

pub(crate) fn check_target_not_running(
    target: &ClearTarget,
    layout: &Layout,
    ops: &impl ClearOps,
) -> io::Result<()> {
    check_targets_not_running(std::slice::from_ref(target), layout, ops, false)
}

pub(crate) fn assess_testlab_avd_cleanup(
    layout: &Layout,
    name: &str,
) -> (bool, Result<(), String>) {
    assess_testlab_avd_cleanup_with(layout, name, &SystemClearOps)
}

fn assess_testlab_avd_cleanup_with(
    layout: &Layout,
    name: &str,
    ops: &impl ClearOps,
) -> (bool, Result<(), String>) {
    let plan = match plan_clear(layout, Some(name)) {
        Ok(plan) => plan,
        Err(error) => return (false, Err(error.to_string())),
    };
    (
        true,
        plan.check_running(ops).map_err(|error| error.to_string()),
    )
}

fn check_targets_not_running(
    targets: &[ClearTarget],
    layout: &Layout,
    ops: &impl ClearOps,
    environment: bool,
) -> io::Result<()> {
    if !targets.is_empty() {
        let processes = ops.managed_emulator_processes(&layout.sdk.join("emulator"))?;
        let pids = if environment {
            processes.into_iter().map(|(pid, _)| pid).collect()
        } else {
            blocking_pids(&processes, targets)
        };
        if !pids.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "managed Emulator process running for a target or with unknown AVD; PID(s): {}",
                    pids.join(", ")
                ),
            ));
        }
    }
    let names: std::collections::HashSet<_> =
        targets.iter().map(|target| target.name.as_str()).collect();
    let batched = ops.console_ports()?;
    for port in (FIRST_CONSOLE_PORT..=LAST_CONSOLE_PORT).step_by(2) {
        let listening = match &batched {
            Some(ports) => ports.contains(&port),
            None => ops.console_owner(port)?.is_some(),
        };
        if !listening {
            continue;
        }
        let name = ops.console_avd_name(port).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot authenticate host-owned emulator console on {port}; refusing operation: {error}"),
            )
        })?;
        if names.contains(name.as_str()) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("Managed AVD {name:?} is running as emulator-{port}. Stop it first with: emutrim stop {name}"),
            ));
        }
    }
    Ok(())
}

fn prepare_manifest(path: &Path, value: &serde_json::Value) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid_manifest("manifest has no parent"))?;
    let bytes = serde_json::to_vec_pretty(value).map_err(invalid_manifest)?;
    let mut temp = None;
    for suffix in 0..100 {
        let candidate = parent.join(format!(".manifest-{}-{suffix}.tmp", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
                    drop(file);
                    let _ = fs::remove_file(&candidate);
                    return Err(error);
                }
                temp = Some(candidate);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let temp = temp.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot allocate manifest temp file",
        )
    })?;
    Ok(temp)
}

#[cfg(not(windows))]
pub(crate) fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

#[cfg(windows)]
pub(crate) fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "Kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    let ok = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0x1 | 0x8) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn emulator_pids(processes: &str, emulator_dir: &Path) -> Vec<String> {
    emulator_processes(processes, emulator_dir)
        .into_iter()
        .map(|(pid, _)| pid)
        .collect()
}

fn emulator_processes(processes: &str, emulator_dir: &Path) -> Vec<(String, String)> {
    let root = emulator_dir.to_string_lossy();
    processes
        .lines()
        .filter_map(|line| {
            let pid = line.split_whitespace().next()?;
            let (_, command) = line.split_once(root.as_ref())?;
            pid.bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| (pid.to_owned(), command.to_owned()))
        })
        .collect()
}

/// Shared SDK helpers that never name an AVD and must stay up for other running AVDs.
const SHARED_HELPERS: [&str; 2] = ["netsimd", "crashpad_handler"];

/// AVD names a managed process runs; `None` for shared helpers. An empty list or an empty
/// name means the AVD cannot be identified.
fn process_avds(command: &str) -> Option<Vec<&str>> {
    let mut tokens = command
        .split_whitespace()
        .map(|token| token.trim_matches('"'));
    let program = tokens.next().unwrap_or_default();
    let program = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let program = program.strip_suffix(".exe").unwrap_or(&program);
    if SHARED_HELPERS.contains(&program) {
        return None;
    }
    let args: Vec<_> = tokens.collect();
    Some(
        args.iter()
            .enumerate()
            .filter_map(|(index, arg)| {
                if *arg == "-avd" {
                    Some(args.get(index + 1).copied().unwrap_or_default())
                } else {
                    arg.strip_prefix('@').map(|avd| avd.trim_matches('"'))
                }
            })
            .collect(),
    )
}

/// PIDs that run one of `targets` or whose AVD cannot be identified (fail closed).
fn blocking_pids(processes: &[(String, String)], targets: &[ClearTarget]) -> Vec<String> {
    processes
        .iter()
        .filter(|(_, command)| {
            process_avds(command).is_some_and(|avds| {
                avds.is_empty()
                    || avds.iter().any(|avd| {
                        avd.is_empty()
                            || targets
                                .iter()
                                .any(|target| target.name.eq_ignore_ascii_case(avd))
                    })
            })
        })
        .map(|(pid, _)| pid.clone())
        .collect()
}

fn running_managed_emulators(layout: &Layout) -> io::Result<Vec<String>> {
    let emulator_dir = layout.sdk.join("emulator");
    Ok(emulator_pids(&process_table(&emulator_dir)?, &emulator_dir))
}

fn managed_emulator_processes_in(emulator_dir: &Path) -> io::Result<Vec<(String, String)>> {
    Ok(emulator_processes(
        &process_table(emulator_dir)?,
        emulator_dir,
    ))
}

/// One `<pid> <executable path> <arguments>` line per process under `emulator_dir`.
#[cfg(windows)]
fn process_table(emulator_dir: &Path) -> io::Result<String> {
    let output = Command::new("powershell")
        .args(["-NoProfile", "-Command", "Get-CimInstance Win32_Process | ForEach-Object { if ($_.ExecutablePath) { \"$($_.ProcessId)|$($_.ExecutablePath)|$($_.CommandLine)\" } }"])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            "failed to inspect running Windows processes",
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| windows_process_line(line, emulator_dir))
        .collect())
}

#[cfg(windows)]
fn windows_process_line(line: &str, emulator_dir: &Path) -> Option<String> {
    let (pid, rest) = line.split_once('|')?;
    let (path, command) = rest.split_once('|').unwrap_or((rest, ""));
    // Windows paths compare case-insensitively; WMI casing may differ from the layout's.
    let root = emulator_dir.to_string_lossy();
    let relative = path.get(root.len()..)?;
    if !path[..root.len()].eq_ignore_ascii_case(&root)
        || !(relative.is_empty() || relative.starts_with(['\\', '/']))
    {
        return None;
    }
    let command = command.trim_start();
    let arguments = match command.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"').map_or("", |(_, rest)| rest),
        None => command
            .split_once(char::is_whitespace)
            .map_or("", |(_, rest)| rest),
    };
    Some(format!("{pid} {root}{relative} {}\n", arguments.trim()))
}

#[cfg(unix)]
fn process_table(_: &Path) -> io::Result<String> {
    let output = Command::new("ps")
        .args(["-axww", "-o", "pid=,command="])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            "failed to inspect running managed Emulator processes",
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn setup(layout: &Layout, request: setup::Request) -> io::Result<()> {
    setup::run(layout, &request, true)
}

/// Adds or repairs one managed AVD through the same locked setup path as the CLI.
pub(crate) fn setup_named(layout: &Layout, name: &str, image: Option<&str>) -> io::Result<()> {
    setup::run(
        layout,
        &setup::Request {
            name: Some(name.to_owned()),
            image: image.map(str::to_owned),
        },
        false,
    )
}

pub(crate) fn configured_images(layout: &Layout) -> io::Result<Vec<(String, bool)>> {
    let bytes = fs::read(&layout.manifest)?;
    let manifest: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut images = std::collections::BTreeSet::new();
    if let Some(image) = manifest
        .get("system_image")
        .and_then(serde_json::Value::as_str)
    {
        images.insert(image.to_owned());
    }
    if let Some(values) = manifest
        .get("avd_images")
        .and_then(serde_json::Value::as_object)
    {
        values
            .values()
            .filter_map(serde_json::Value::as_str)
            .for_each(|image| {
                images.insert(image.to_owned());
            });
    }
    images
        .into_iter()
        .map(|image| {
            if !setup::valid_host_image(&image)? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "managed manifest contains an ineligible system image",
                ));
            }
            let installed = setup::package_installed(layout, &image)?;
            Ok((image, installed))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clear_fixture(names: &[&str]) -> Layout {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = env::temp_dir().join(format!(
            "emutrim-clear-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let managed = root.join("managed");
        let layout = Layout {
            root,
            managed: managed.clone(),
            sdk: managed.join("sdk"),
            avd: managed.join("avd"),
            tmp: managed.join("tmp"),
            manifest: managed.join("manifest.json"),
        };
        let _ = fs::remove_dir_all(&layout.root);
        fs::create_dir_all(layout.sdk.join("system-images/image")).unwrap();
        fs::create_dir_all(layout.sdk.join("platform-tools")).unwrap();
        fs::create_dir_all(layout.sdk.join("cmdline-tools")).unwrap();
        fs::create_dir_all(layout.avd.join("..")).unwrap();
        for name in names {
            let avd = layout.avd.join(format!("{name}.avd"));
            fs::create_dir_all(&avd).unwrap();
            fs::write(avd.join("userdata.img"), b"mutable data").unwrap();
            fs::write(
                layout.avd.join(format!("{name}.ini")),
                format!("path={}\n", avd.display()),
            )
            .unwrap();
        }
        let manifest = serde_json::json!({
            "schema": 1,
            "sdk_packages": ["cmdline-tools;latest", "platform-tools", "emulator", "system-images;android-35;google_apis;arm64-v8a"],
            "system_image": "system-images;android-35;google_apis;arm64-v8a",
            "arch": "arm64-v8a",
            "host": "macos-aarch64",
            "avds": names,
            "other_metadata": {"keep": true}
        });
        fs::write(&layout.manifest, serde_json::to_vec(&manifest).unwrap()).unwrap();
        layout
    }

    #[derive(Default)]
    struct NoConsoles;
    impl ClearOps for NoConsoles {
        fn console_owner(&self, _: u16) -> io::Result<Option<u32>> {
            Ok(None)
        }
        fn console_avd_name(&self, _: u16) -> io::Result<String> {
            unreachable!()
        }
    }

    struct RunningManagedProcess;
    impl ClearOps for RunningManagedProcess {
        fn console_owner(&self, _: u16) -> io::Result<Option<u32>> {
            Ok(None)
        }
        fn console_avd_name(&self, _: u16) -> io::Result<String> {
            unreachable!()
        }
        fn managed_emulator_processes(&self, _: &Path) -> io::Result<Vec<(String, String)>> {
            Ok(vec![("1234".into(), "/qemu-system-aarch64".into())])
        }
    }

    struct Processes(Vec<(&'static str, &'static str)>);
    impl ClearOps for Processes {
        fn console_owner(&self, _: u16) -> io::Result<Option<u32>> {
            Ok(None)
        }
        fn console_avd_name(&self, _: u16) -> io::Result<String> {
            unreachable!()
        }
        fn managed_emulator_processes(&self, _: &Path) -> io::Result<Vec<(String, String)>> {
            Ok(self
                .0
                .iter()
                .map(|(pid, command)| ((*pid).into(), (*command).into()))
                .collect())
        }
    }

    #[test]
    fn per_avd_check_ignores_other_avds_and_shared_helpers_but_fails_closed() {
        let layout = clear_fixture(&["Alpha", "Beta"]);
        let alpha = plan_clear(&layout, Some("Alpha")).unwrap();
        let other = Processes(vec![
            (
                "10",
                "/qemu/darwin-aarch64/qemu-system-aarch64 -netdelay none -avd Beta -port 5556",
            ),
            ("11", "/emulator @Beta -no-window"),
            ("12", "/netsimd/netsimd --no-cli-ui"),
            ("13", "\\crashpad_handler.exe --database=x"),
        ]);
        assert!(alpha.check_running(&other).is_ok());
        for (command, pid) in [
            ("/qemu/darwin-aarch64/qemu-system-aarch64 -avd alpha", "20"),
            ("/emulator @Alpha", "20"),
            ("\\emulator.exe @\"Alpha\"", "20"),
            ("\\emulator.exe -avd \"ALPHA\"", "20"),
            ("/qemu-img convert x y", "20"),
            ("/emulator -avd", "20"),
        ] {
            let error = alpha
                .check_running(&Processes(vec![("20", command)]))
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{command}");
            assert!(error.to_string().contains(pid));
        }
        let all = plan_clear(&layout, None).unwrap();
        assert!(all.check_running(&other).is_err());
        assert!(all.only("Alpha").check_running(&other).is_ok());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_process_line_keeps_arguments_only_for_managed_executables() {
        let dir = Path::new(r"C:\sdk\emulator");
        assert_eq!(
            windows_process_line(
                r#"7|C:\sdk\emulator\qemu\windows-x86_64\qemu-system-x86_64.exe|"C:\sdk\emulator\qemu\windows-x86_64\qemu-system-x86_64.exe" -avd Beta"#,
                dir
            )
            .unwrap(),
            "7 C:\\sdk\\emulator\\qemu\\windows-x86_64\\qemu-system-x86_64.exe -avd Beta\n"
        );
        assert_eq!(
            windows_process_line(r"8|C:\sdk\emulator\emulator.exe|", dir).unwrap(),
            "8 C:\\sdk\\emulator\\emulator.exe \n"
        );
        assert!(windows_process_line(r"9|C:\other\emulator.exe|x -avd Beta", dir).is_none());
        assert!(windows_process_line(r"9|C:\sdk\emulator2\x.exe|x -avd Beta", dir).is_none());
        assert_eq!(
            windows_process_line(r"10|c:\SDK\Emulator\emulator.exe|emulator.exe @Beta", dir)
                .unwrap(),
            "10 C:\\sdk\\emulator\\emulator.exe @Beta\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn lock_open_never_follows_symlinks_and_detects_swapped_lock_files() {
        let layout = clear_fixture(&["Alpha"]);
        fs::create_dir_all(&layout.root).unwrap();
        let outside = layout.root.join("outside");
        let link = layout.root.join("link.lock");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(open_lock_no_follow(&link).is_err());
        assert!(!outside.exists());
        assert!(lock_file(&link, "busy").is_err());

        let path = layout.root.join("swap.lock");
        let file = open_lock_no_follow(&path).unwrap();
        verify_lock_identity(&path, &file).unwrap();
        fs::rename(&path, layout.root.join("moved.lock")).unwrap();
        fs::write(&path, b"").unwrap();
        assert_eq!(
            verify_lock_identity(&path, &file).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(layout.root.join("moved.lock"), &path).unwrap();
        assert!(verify_lock_identity(&path, &file).is_err());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn avd_lock_is_exclusive_per_name_and_case_insensitive() {
        let layout = clear_fixture(&["Alpha", "Beta"]);
        let held = lock_avd(&layout, "Alpha").unwrap();
        assert_eq!(
            lock_avd(&layout, "ALPHA").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let plan = plan_clear(&layout, Some("Alpha")).unwrap();
        assert_eq!(
            plan.begin_targets().err().unwrap().kind(),
            io::ErrorKind::WouldBlock
        );
        let beta = lock_avd(&layout, "Beta").unwrap();
        drop(held);
        assert_eq!(plan.begin_targets().unwrap().len(), 1);
        drop(beta);
        fs::remove_dir_all(layout.root).unwrap();
    }

    struct OneConsole {
        name: Option<&'static str>,
        auth_fails: bool,
    }
    impl ClearOps for OneConsole {
        fn console_owner(&self, port: u16) -> io::Result<Option<u32>> {
            Ok((port == 5554).then_some(1234))
        }
        fn console_avd_name(&self, _: u16) -> io::Result<String> {
            if self.auth_fails {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "auth failed",
                ))
            } else {
                Ok(self.name.unwrap_or("Other").into())
            }
        }
    }

    struct FailingMutation {
        fail_dir: Option<String>,
        fail_manifest: bool,
    }
    impl ClearOps for FailingMutation {
        fn console_owner(&self, _: u16) -> io::Result<Option<u32>> {
            Ok(None)
        }
        fn console_avd_name(&self, _: u16) -> io::Result<String> {
            unreachable!()
        }
        fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
            if self.fail_dir.as_deref() == path.file_name().and_then(|name| name.to_str()) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected delete failure",
                ));
            }
            fs::remove_dir_all(path)
        }
        fn replace_manifest(&self, from: &Path, to: &Path) -> io::Result<()> {
            if self.fail_manifest {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected manifest replace failure",
                ))
            } else {
                replace_file(from, to)
            }
        }
    }

    #[test]
    fn layout_uses_override_and_platform_defaults() {
        let override_layout = Layout::resolve_from(
            |key| (key == "EMUTRIM_HOME").then(|| "/tmp/custom".into()),
            PathBuf::from("/cwd"),
            false,
        )
        .unwrap();
        assert_eq!(override_layout.root, PathBuf::from("/tmp/custom"));
        assert_eq!(
            override_layout.sdk,
            PathBuf::from("/tmp/custom/managed/sdk")
        );
        assert_eq!(
            Layout::resolve_from(
                |key| (key == "HOME").then(|| "/Users/test".into()),
                PathBuf::from("/cwd"),
                false,
            )
            .unwrap()
            .root,
            PathBuf::from("/Users/test/.emutrim")
        );
        assert_eq!(
            Layout::resolve_from(
                |key| (key == "USERPROFILE").then(|| "/Users/test".into()),
                PathBuf::from("/cwd"),
                true,
            )
            .unwrap()
            .root,
            PathBuf::from("/Users/test/.emutrim")
        );
        assert!(Layout::resolve_from(|_| None, PathBuf::from("/cwd"), false).is_err());
    }

    #[test]
    fn clean_reports_absent_environment_instead_of_removal() {
        let plan = |exists, blocker: Option<&str>| ManagedCleanPlan {
            path: PathBuf::from("/x/managed"),
            exists,
            size: Some(0),
            blocker: blocker.map(Into::into),
        };
        assert_eq!(
            clean_summary(&plan(false, None)),
            "managed environment already absent: /x/managed"
        );
        assert!(clean_summary(&plan(true, None)).starts_with("would remove"));
        assert!(clean_summary(&plan(false, Some("inaccessible"))).starts_with("would remove"));
    }

    #[test]
    fn clean_dry_run_preserves_tree_and_symlink_is_rejected() {
        let root = env::temp_dir().join(format!("emutrim-managed-{}", std::process::id()));
        let managed = root.join("managed");
        fs::create_dir_all(&managed).unwrap();
        fs::write(managed.join("payload"), "test").unwrap();
        let layout = Layout {
            root: root.clone(),
            managed: managed.clone(),
            sdk: managed.join("sdk"),
            avd: managed.join("avd"),
            tmp: managed.join("tmp"),
            manifest: managed.join("manifest.json"),
        };
        clean(&layout, false).unwrap();
        assert!(managed.join("payload").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = root.with_extension("outside");
            fs::create_dir_all(&outside).unwrap();
            symlink(&outside, managed.join("escape")).unwrap();
            assert!(clean(&layout, true).is_err());
            assert!(outside.exists());
            fs::remove_dir_all(outside).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn managed_clean_plan_reports_eligible_running_and_ambiguous_states() {
        let layout = clear_fixture(&[]);
        let eligible = plan_managed_clean_with(&layout, |_| Ok(Vec::new()));
        assert!(eligible.blocker.is_none());
        assert!(eligible.exists);
        assert!(eligible.size.unwrap() > 0);
        assert_eq!(eligible.path, layout.managed);

        let running = plan_managed_clean_with(&layout, |_| Ok(vec!["1234".into()]));
        assert!(running.blocker.unwrap().contains("PID(s): 1234"));
        let unknown =
            plan_managed_clean_with(&layout, |_| Err(io::Error::other("process query failed")));
        assert!(unknown.blocker.unwrap().contains("state unknown"));
        fs::remove_dir_all(layout.root).unwrap();

        let layout = clear_fixture(&[]);
        fs::write(layout.managed.join("bad-link-target"), b"outside").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(
                layout.managed.join("bad-link-target"),
                layout.managed.join("link"),
            )
            .unwrap();
            assert!(plan_managed_clean_with(&layout, |_| Ok(Vec::new()))
                .blocker
                .unwrap()
                .contains("symlink"));
        }
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn managed_clean_plan_accepts_manifest_only_and_sdk_cache_partial_setup() {
        let layout = clear_fixture(&[]);
        fs::remove_dir_all(&layout.sdk).unwrap();
        fs::write(&layout.manifest, br#"{"schema":1,"avds":[]}"#).unwrap();
        let plan = plan_managed_clean_with(&layout, |_| Ok(Vec::new()));
        assert!(plan.blocker.is_none());
        assert!(plan.size.unwrap() > 0);

        fs::create_dir_all(layout.sdk.join(".cache")).unwrap();
        fs::write(layout.sdk.join(".cache/metadata"), b"partial SDK metadata").unwrap();
        let plan = plan_managed_clean_with(&layout, |_| Ok(Vec::new()));
        assert!(plan.blocker.is_none());
        assert!(plan.size.unwrap() > 20);
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn managed_avd_cleanup_plan_covers_eligible_and_running_blocker() {
        let layout = clear_fixture(&["Alpha"]);
        assert_eq!(
            assess_testlab_avd_cleanup_with(&layout, "Alpha", &NoConsoles),
            (true, Ok(()))
        );
        let (owned, running) =
            assess_testlab_avd_cleanup_with(&layout, "Alpha", &RunningManagedProcess);
        assert!(owned);
        assert!(running.unwrap_err().contains("process running"));
        let (owned, external) = assess_testlab_avd_cleanup_with(&layout, "External", &NoConsoles);
        assert!(!owned && external.is_err());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn process_scan_finds_qemu_under_managed_emulator_package() {
        let processes = "14454 1 /Users/test/.emutrim/managed/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64 -avd Test\n14500 1 /Applications/Android Studio.app/emulator/qemu-system-aarch64\n";
        assert_eq!(
            emulator_pids(
                processes,
                Path::new("/Users/test/.emutrim/managed/sdk/emulator")
            ),
            ["14454"]
        );
    }

    #[test]
    fn clear_fails_closed_when_manifest_changes_or_is_locked() {
        let layout = clear_fixture(&["Alpha", "Beta"]);
        let plan = plan_clear(&layout, Some("Alpha")).unwrap();
        let mut changed: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        changed["avds"] = serde_json::json!(["Alpha", "Beta", "Gamma"]);
        fs::write(&layout.manifest, serde_json::to_vec(&changed).unwrap()).unwrap();
        let error = plan.execute_with(&NoConsoles).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());

        let plan = plan_clear(&layout, Some("Alpha")).unwrap();
        let held = lock_manifest(&layout).unwrap();
        assert_eq!(
            lock_manifest(&layout).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let error = plan.clone().execute_with(&NoConsoles).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        drop(held);
        plan.execute_with(&NoConsoles).unwrap();
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        assert_eq!(manifest["avds"], serde_json::json!(["Beta", "Gamma"]));
        assert!(layout.avd.join("Beta.avd/userdata.img").exists());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn clean_holds_the_root_lock_through_deletion() {
        let layout = clear_fixture(&["Alpha"]);
        let held = lock_manifest(&layout).unwrap();
        // Read-only planning (dashboard) never takes the lock, so it cannot make setup busy.
        assert!(plan_managed_clean_with(&layout, |_| Ok(Vec::new()))
            .blocker
            .is_none());
        assert!(!layout
            .root
            .join("managed.lock")
            .starts_with(&layout.managed));
        let error = clean_with(&layout, true, |_| Ok(Vec::new())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("busy"), "{error}");
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        drop(held);

        // A managed start holding its AVD lock blocks clean.
        let starting = lock_avd(&layout, "alpha").unwrap();
        let error = clean_with(&layout, true, |_| Ok(Vec::new())).unwrap_err();
        assert!(error.to_string().contains("managed AVD busy"), "{error}");
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        drop(starting);

        // Setup, clear or a managed start beginning while clean runs sees the locks.
        clean_with(&layout, true, |layout| {
            assert_eq!(
                lock_manifest(layout).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            assert_eq!(
                lock_avd(layout, "Alpha").unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            Ok(Vec::new())
        })
        .unwrap();
        assert!(!layout.managed.exists());
        lock_manifest(&layout).unwrap();
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn clearing_one_avd_drops_only_its_image_entry() {
        let layout = clear_fixture(&["Alpha", "Beta"]);
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        manifest["avd_images"] = serde_json::json!({"Alpha": "a", "Beta": "b"});
        fs::write(&layout.manifest, serde_json::to_vec(&manifest).unwrap()).unwrap();
        plan_clear(&layout, Some("Alpha"))
            .unwrap()
            .execute_with(&NoConsoles)
            .unwrap();
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        assert_eq!(manifest["avds"], serde_json::json!(["Beta"]));
        assert_eq!(manifest["avd_images"], serde_json::json!({"Beta": "b"}));
        assert!(layout.avd.join("Beta.avd/userdata.img").exists());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn setup_arguments_accept_an_optional_name_and_image() {
        let parse = |args: &[&str]| {
            parse_setup(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
        };
        let request = parse(&[]).unwrap();
        assert!(request.name.is_none() && request.image.is_none());
        let request = parse(&[
            "Second",
            "--image=system-images;android-37.0;google_apis;arm64-v8a",
        ])
        .unwrap();
        assert_eq!(request.name.as_deref(), Some("Second"));
        assert!(request.image.is_some());
        for bad in [
            &["A", "B"][..],
            &["--image="],
            &["--yes"],
            &["--image=a", "--image=b"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn clear_plan_is_dry_until_execute_and_preserves_sdk_metadata() {
        let layout = clear_fixture(&["Alpha", "Beta"]);
        fs::write(layout.sdk.join("system-images/image/sentinel"), b"image").unwrap();
        fs::write(layout.sdk.join("platform-tools/sentinel"), b"tools").unwrap();
        let plan = plan_clear(&layout, Some("Alpha")).unwrap();
        assert_eq!(plan.targets().len(), 1);
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        assert!(plan.check_running(&NoConsoles).is_ok());
        plan.execute_with(&NoConsoles).unwrap();
        assert!(!layout.avd.join("Alpha.avd").exists());
        assert!(!layout.avd.join("Alpha.ini").exists());
        assert!(layout.avd.join("Beta.avd").exists());
        assert_eq!(
            fs::read(layout.sdk.join("system-images/image/sentinel")).unwrap(),
            b"image"
        );
        assert_eq!(
            fs::read(layout.sdk.join("platform-tools/sentinel")).unwrap(),
            b"tools"
        );
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        assert_eq!(manifest["avds"], serde_json::json!(["Beta"]));
        assert_eq!(manifest["other_metadata"]["keep"], true);
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn testlab_cleanup_assessment_reuses_manifest_pending_and_running_guards() {
        let layout = clear_fixture(&["Alpha"]);
        assert_eq!(
            assess_testlab_avd_cleanup_with(&layout, "Alpha", &NoConsoles),
            (true, Ok(()))
        );
        assert!(!assess_testlab_avd_cleanup_with(&layout, "Outside", &NoConsoles).0);
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        manifest["avds"] = serde_json::json!(["../outside"]);
        fs::write(&layout.manifest, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(assess_testlab_avd_cleanup(&layout, "Alpha")
            .1
            .unwrap_err()
            .contains("invalid"));
        fs::remove_dir_all(layout.root).unwrap();

        let layout = clear_fixture(&["Alpha"]);
        let plan = plan_clear(&layout, Some("Alpha")).unwrap();
        assert!(plan
            .check_running(&RunningManagedProcess)
            .unwrap_err()
            .to_string()
            .contains("process running"));
        assert!(plan
            .check_running(&OneConsole {
                name: Some("Alpha"),
                auth_fails: false
            })
            .unwrap_err()
            .to_string()
            .contains("running as emulator"));
        assert!(plan
            .check_running(&OneConsole {
                name: None,
                auth_fails: true
            })
            .unwrap_err()
            .to_string()
            .contains("cannot authenticate"));
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn clear_all_rejects_late_unsafe_entry_before_any_deletion() {
        let layout = clear_fixture(&["Alpha"]);
        let outside = layout.root.with_file_name("outside-clear-sentinel.txt");
        fs::write(&outside, b"untouched").unwrap();
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        manifest["avds"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!("../outside"));
        fs::write(&layout.manifest, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(plan_clear(&layout, None).is_err());
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        assert_eq!(fs::read(&outside).unwrap(), b"untouched");
        fs::remove_file(outside).unwrap();
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn clear_rejects_manifest_symlink_and_avd_tree_symlink() {
        let layout = clear_fixture(&["Alpha"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = layout.root.with_file_name("outside-clear-tree");
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("sentinel"), b"untouched").unwrap();
            symlink(&outside, layout.avd.join("Alpha.avd/external")).unwrap();
            assert!(plan_clear(&layout, Some("Alpha")).is_err());
            assert_eq!(fs::read(outside.join("sentinel")).unwrap(), b"untouched");
            fs::remove_file(layout.avd.join("Alpha.avd/external")).unwrap();
            fs::remove_dir_all(outside).unwrap();

            let original = layout.manifest.with_extension("original");
            fs::rename(&layout.manifest, &original).unwrap();
            let outside_manifest = layout.root.with_file_name("outside-clear-manifest.json");
            fs::write(&outside_manifest, b"external manifest").unwrap();
            symlink(&outside_manifest, &layout.manifest).unwrap();
            assert!(plan_clear(&layout, Some("Alpha")).is_err());
            assert_eq!(fs::read(&outside_manifest).unwrap(), b"external manifest");
            fs::remove_file(&layout.manifest).unwrap();
            fs::rename(original, &layout.manifest).unwrap();
            fs::remove_file(outside_manifest).unwrap();
        }
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn missing_owned_files_are_idempotent_and_unknown_target_refuses() {
        let layout = clear_fixture(&["Alpha"]);
        fs::remove_dir_all(layout.avd.join("Alpha.avd")).unwrap();
        fs::remove_file(layout.avd.join("Alpha.ini")).unwrap();
        assert!(plan_clear(&layout, Some("Alpha"))
            .unwrap()
            .execute_with(&NoConsoles)
            .is_ok());
        assert_eq!(
            plan_clear(&layout, Some("Missing")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn running_exact_target_and_auth_uncertainty_refuse_before_mutation() {
        let layout = clear_fixture(&["Alpha"]);
        let plan = plan_clear(&layout, Some("Alpha")).unwrap();
        assert!(plan
            .check_running(&OneConsole {
                name: Some("Alpha"),
                auth_fails: false
            })
            .is_err());
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        let plan = plan_clear(&layout, Some("Alpha")).unwrap();
        assert!(plan
            .check_running(&OneConsole {
                name: None,
                auth_fails: true
            })
            .is_err());
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn managed_process_without_console_refuses_clear() {
        let layout = clear_fixture(&["Alpha"]);
        let plan = plan_clear(&layout, Some("Alpha")).unwrap();
        let error = plan.check_running(&RunningManagedProcess).unwrap_err();
        assert!(error.to_string().contains("1234"));
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn unsupported_schema_and_malformed_json_refuse() {
        let layout = clear_fixture(&["Alpha"]);
        fs::write(&layout.manifest, b"{").unwrap();
        assert!(plan_clear(&layout, None).is_err());
        fs::write(&layout.manifest, br#"{"schema":99,"avds":["Alpha"]}"#).unwrap();
        assert!(plan_clear(&layout, None).is_err());
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn clear_all_success_preserves_managed_sdk_and_external_same_name() {
        let layout = clear_fixture(&["Alpha", "Beta"]);
        let external = layout.root.with_file_name("external-avd");
        fs::create_dir_all(&external).unwrap();
        fs::write(external.join("Alpha.ini"), b"external definition").unwrap();
        fs::write(external.join("userdata.img"), b"external data").unwrap();
        fs::write(layout.sdk.join("system-images/image/sentinel"), b"image").unwrap();
        plan_clear(&layout, None)
            .unwrap()
            .execute_with(&NoConsoles)
            .unwrap();
        assert!(!layout.avd.join("Alpha.avd").exists());
        assert!(!layout.avd.join("Beta.avd").exists());
        assert_eq!(
            fs::read(external.join("Alpha.ini")).unwrap(),
            b"external definition"
        );
        assert_eq!(
            fs::read(external.join("userdata.img")).unwrap(),
            b"external data"
        );
        assert_eq!(
            fs::read(layout.sdk.join("system-images/image/sentinel")).unwrap(),
            b"image"
        );
        assert!(plan_clear(&layout, None).unwrap().targets().is_empty());
        fs::remove_dir_all(external).unwrap();
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn empty_managed_avd_state_is_successful_noop() {
        let layout = clear_fixture(&[]);
        fs::remove_dir_all(&layout.sdk).unwrap();
        let before = fs::read(&layout.manifest).unwrap();
        let plan = plan_clear(&layout, None).unwrap();
        assert!(plan.targets().is_empty());
        plan.execute_with(&NoConsoles).unwrap();
        assert_eq!(fs::read(&layout.manifest).unwrap(), before);
        assert_eq!(
            plan_clear(&layout, Some("Missing")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn windows_reserved_device_names_are_refused_only_on_windows() {
        for reserved in [
            "CON", "prn", "Aux.avd", "nul", "COM1", "com9.x", "LPT1", "lpt9",
        ] {
            assert!(is_windows_reserved_device_name(reserved), "{reserved}");
            assert_eq!(safe_avd_name(reserved), !cfg!(windows), "{reserved}");
        }
        for allowed in [
            "CONSOLE",
            "COM",
            "COM0",
            "COM10",
            "LPT0",
            "Pixel_CON",
            "AUXX",
        ] {
            assert!(!is_windows_reserved_device_name(allowed), "{allowed}");
            assert!(safe_avd_name(allowed), "{allowed}");
        }
    }

    #[test]
    fn outside_ini_path_duplicate_identity_and_path_injection_refuse() {
        for bad in [
            "../outside",
            "foo/../../bar",
            ".",
            "",
            "/",
            "C:\\outside",
            "trailing.",
        ] {
            assert!(!safe_avd_name(bad));
        }
        let layout = clear_fixture(&["Alpha"]);
        fs::write(layout.avd.join("Alpha.ini"), "path=/tmp/external-avd\n").unwrap();
        assert!(plan_clear(&layout, Some("Alpha")).is_err());
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        manifest["avds"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!("Alpha"));
        fs::write(&layout.manifest, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(plan_clear(&layout, None).is_err());
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn case_ambiguous_manifest_names_refuse() {
        let layout = clear_fixture(&["Alpha"]);
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        manifest["avds"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!("alpha"));
        fs::write(&layout.manifest, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(plan_clear(&layout, None).is_err());
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn execute_rechecks_paths_before_first_deletion() {
        let layout = clear_fixture(&["Alpha"]);
        let plan = plan_clear(&layout, None).unwrap();
        let original = layout.manifest.with_extension("original");
        fs::rename(&layout.manifest, &original).unwrap();
        fs::create_dir(&layout.manifest).unwrap();
        assert!(plan.execute_with(&NoConsoles).is_err());
        assert!(layout.avd.join("Alpha.avd/userdata.img").exists());
        fs::remove_dir(&layout.manifest).unwrap();
        fs::rename(original, &layout.manifest).unwrap();
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn owned_path_guard_rejects_avd_and_managed_parents() {
        let layout = clear_fixture(&["Alpha"]);
        for forbidden in [&layout.root, &layout.managed, &layout.sdk, &layout.avd] {
            assert!(validate_owned_path(forbidden, &layout.avd, true).is_err());
        }
        let avd_root = layout.avd.canonicalize().unwrap();
        assert!(validate_owned_path(&avd_root.join("Alpha.avd"), &avd_root, true).is_ok());
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn deletion_failure_keeps_manifest_authoritative_and_retryable() {
        let layout = clear_fixture(&["Alpha", "Beta"]);
        let before = fs::read(&layout.manifest).unwrap();
        let plan = plan_clear(&layout, None).unwrap();
        let ops = FailingMutation {
            fail_dir: Some("Beta.avd".into()),
            fail_manifest: false,
        };
        assert!(plan.execute_with(&ops).is_err());
        assert!(!layout.avd.join("Alpha.avd").exists());
        assert!(layout.avd.join("Beta.avd/userdata.img").exists());
        assert_eq!(fs::read(&layout.manifest).unwrap(), before);
        plan_clear(&layout, None)
            .unwrap()
            .execute_with(&NoConsoles)
            .unwrap();
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        assert_eq!(manifest["avds"], serde_json::json!([]));
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[test]
    fn manifest_replace_failure_leaves_old_record_for_safe_retry() {
        let layout = clear_fixture(&["Alpha"]);
        let before = fs::read(&layout.manifest).unwrap();
        let plan = plan_clear(&layout, None).unwrap();
        let ops = FailingMutation {
            fail_dir: None,
            fail_manifest: true,
        };
        assert!(plan.execute_with(&ops).is_err());
        assert!(!layout.avd.join("Alpha.avd").exists());
        assert!(!layout.avd.join("Alpha.ini").exists());
        assert_eq!(fs::read(&layout.manifest).unwrap(), before);
        plan_clear(&layout, None)
            .unwrap()
            .execute_with(&NoConsoles)
            .unwrap();
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        assert_eq!(manifest["avds"], serde_json::json!([]));
        fs::remove_dir_all(layout.root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_reparse_classification_checks_attribute_flag() {
        assert!(has_reparse_attribute(0x400));
        assert!(has_reparse_attribute(0x400 | 0x10));
        assert!(!has_reparse_attribute(0x10));
    }
}
