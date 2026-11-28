use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
#[cfg(any(windows, test))]
use std::io::Read;
use std::io::{self, Write};
#[cfg(windows)]
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const RETAIN_ATTEMPTS: usize = 8;
const RETAIN_BYTES: u64 = 128 * 1024 * 1024;
static NEXT_ATTEMPT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub(crate) enum ChildExitStatus {
    Code(u32),
    Signal(i32),
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Metadata {
    schema: u32,
    avd: String,
    pid: Option<u32>,
    process_start_identity: Option<String>,
    #[serde(default)]
    process_group_id: Option<u32>,
    #[serde(default)]
    job_generation: Option<String>,
    started_at_unix_ms: u128,
    updated_at_unix_ms: u128,
    console_port: Option<u16>,
    adb_port: Option<u16>,
    arguments: Vec<String>,
    lifecycle_result: String,
    child_exit_status: Option<ChildExitStatus>,
    failure_kind: Option<String>,
    failure: Option<String>,
}

pub(crate) struct Attempt {
    dir: PathBuf,
    metadata: Mutex<Metadata>,
}

impl Attempt {
    pub(crate) fn begin(layout: &crate::managed::Layout, avd: &str) -> io::Result<Self> {
        if !crate::managed::safe_avd_name(avd) {
            return Err(invalid("unsafe AVD name for launch diagnostics"));
        }
        let logs = layout.root.join("logs");
        validate_ancestors(&layout.root)?;
        ensure_root_dir(&layout.root)?;
        ensure_private_dir(&logs, &layout.root)?;
        let avd_dir = logs.join(avd_component(avd));
        ensure_private_dir(&avd_dir, &layout.root)?;
        retain(&avd_dir, avd)?;

        let started = now_ms();
        let dir = unique_attempt_dir(&avd_dir, started, &layout.root)?;
        let metadata = Metadata {
            schema: 1,
            avd: avd.to_owned(),
            pid: None,
            process_start_identity: None,
            process_group_id: None,
            job_generation: None,
            started_at_unix_ms: started,
            updated_at_unix_ms: started,
            console_port: None,
            adb_port: None,
            arguments: Vec::new(),
            lifecycle_result: "starting".into(),
            child_exit_status: None,
            failure_kind: None,
            failure: None,
        };
        let attempt = Self {
            dir,
            metadata: Mutex::new(metadata),
        };
        if let Err(error) = attempt.write_metadata() {
            let _ = fs::remove_dir(&attempt.dir);
            return Err(error);
        }
        for name in ["stdout.log", "stderr.log"] {
            if let Err(error) = create_private_file(&attempt.dir.join(name)) {
                let _ = remove_recognized_attempt(&attempt.dir, avd);
                return Err(error);
            }
        }
        Ok(attempt)
    }

    #[cfg(any(not(windows), test))]
    pub(crate) fn stdout(&self) -> io::Result<File> {
        open_output(&self.dir.join("stdout.log"))
    }

    #[cfg(any(not(windows), test))]
    pub(crate) fn stderr(&self) -> io::Result<File> {
        open_output(&self.dir.join("stderr.log"))
    }

    #[cfg(windows)]
    pub(crate) fn output_paths(&self) -> (PathBuf, PathBuf) {
        (self.dir.join("stdout.log"), self.dir.join("stderr.log"))
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.dir
    }

    #[cfg(windows)]
    pub(crate) fn output_tail(&self) -> io::Result<String> {
        let stdout = read_tail(&self.dir.join("stdout.log"), 12 * 1024)?;
        let stderr = read_tail(&self.dir.join("stderr.log"), 12 * 1024)?;
        Ok(format!(
            "stdout:\n{}\nstderr:\n{}",
            clean_tail(stdout),
            clean_tail(stderr)
        ))
    }

    pub(crate) fn launch_args(&self, port: u16, args: &[String]) {
        let mut metadata = self
            .metadata
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        metadata.console_port = Some(port);
        metadata.adb_port = port.checked_add(1);
        metadata.arguments = sanitize_args(args);
        drop(metadata);
        self.write_best_effort();
    }

    pub(crate) fn process(&self, pid: u32, start_identity: Option<String>) {
        let mut metadata = self
            .metadata
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        metadata.pid = Some(pid);
        metadata.process_start_identity = start_identity;
        drop(metadata);
        self.write_best_effort();
    }

    #[cfg(unix)]
    pub(crate) fn process_group(&self, pgid: u32) {
        self.metadata
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .process_group_id = Some(pgid);
        self.write_best_effort();
    }

    #[cfg(windows)]
    pub(crate) fn job_generation(&self, generation: &str) {
        self.metadata
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .job_generation = Some(generation.to_owned());
        self.write_best_effort();
    }

    pub(crate) fn child_exit(&self, status: ChildExitStatus) {
        self.metadata
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .child_exit_status = Some(status);
        self.write_best_effort();
    }

    pub(crate) fn finish<T>(&self, result: io::Result<T>) -> io::Result<T> {
        let mut metadata = self
            .metadata
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &result {
            Ok(_) => metadata.lifecycle_result = "ready".into(),
            Err(error) => {
                metadata.lifecycle_result = "failed".into();
                metadata.failure_kind = Some(format!("{:?}", error.kind()));
                metadata.failure = Some(sanitize_text(&error.to_string()));
            }
        }
        drop(metadata);
        self.write_best_effort();
        if let Some(root) = self.dir.parent() {
            let avd = self
                .metadata
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .avd
                .clone();
            if let Err(error) = retain(root, &avd) {
                eprintln!("launch diagnostics retention failed: {error}");
            }
        }
        result
    }

    fn write_best_effort(&self) {
        if let Err(error) = self.write_metadata() {
            eprintln!("launch diagnostics metadata write failed: {error}");
        }
    }

    fn write_metadata(&self) -> io::Result<()> {
        let mut metadata = self
            .metadata
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        metadata.updated_at_unix_ms = now_ms();
        write_metadata(&self.dir, &metadata)
    }
}

fn write_metadata(dir: &Path, metadata: &Metadata) -> io::Result<()> {
    validate_directory(dir)?;
    let path = dir.join("metadata.json");
    let sequence = NEXT_ATTEMPT.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!("metadata.{}-{sequence}.tmp", std::process::id()));
    let mut file = create_private_file_new(&temp)?;
    let bytes = serde_json::to_vec_pretty(metadata).map_err(io::Error::other)?;
    let result = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        if path.exists() {
            validate_regular_file(&path)?;
        }
        crate::managed::replace_file(&temp, &path)?;
        sync_dir(dir)?;
        let actual: Metadata = serde_json::from_slice(&fs::read(&path)?)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if actual.avd != metadata.avd || actual.started_at_unix_ms != metadata.started_at_unix_ms {
            return Err(invalid("launch diagnostics metadata read-back mismatch"));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub(crate) fn run(args: Vec<String>) -> io::Result<()> {
    if args.len() != 1 || !crate::managed::safe_avd_name(&args[0]) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: emutrim logs <AVD>",
        ));
    }
    let layout = crate::managed::Layout::resolve()?;
    let root = layout.root.join("logs");
    validate_ancestors(&root)?;
    match fs::symlink_metadata(&root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            println!("no launch diagnostics for {}", args[0]);
            return Ok(());
        }
        Err(error) => return Err(error),
        Ok(_) => validate_private_dir(&root, &layout.root)?,
    }
    let avd = root.join(avd_component(&args[0]));
    match fs::symlink_metadata(&avd) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            println!("no launch diagnostics for {}", args[0]);
            return Ok(());
        }
        Err(error) => return Err(error),
        Ok(_) => validate_private_dir(&avd, &layout.root)?,
    }
    match latest_attempt_path(&avd, &args[0])? {
        Some(path) => println!("{}", path.display()),
        None => println!("no launch diagnostics for {}", args[0]),
    }
    Ok(())
}

fn avd_component(avd: &str) -> String {
    avd.as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn unique_attempt_dir(parent: &Path, timestamp: u128, owner_root: &Path) -> io::Result<PathBuf> {
    for _ in 0..32 {
        let sequence = NEXT_ATTEMPT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("{timestamp}-{}-{sequence}", std::process::id()));
        match create_private_dir(&path) {
            Ok(()) => {
                validate_private_dir(&path, owner_root)?;
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "cannot allocate launch diagnostics attempt",
    ))
}

fn ensure_private_dir(path: &Path, owner_root: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => return validate_private_dir(path, owner_root),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            create_private_dir(path)?;
        }
        Err(error) => return Err(error),
    }
    validate_private_dir(path, owner_root)
}

fn ensure_root_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => validate_directory(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => create_private_dir(path),
        Err(error) => Err(error),
    }
}

fn validate_private_dir(path: &Path, _owner_root: &Path) -> io::Result<()> {
    validate_directory(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(path)?;
        let owner = fs::metadata(_owner_root)?;
        if metadata.uid() != owner.uid() {
            return Err(invalid(
                "launch diagnostics directory ownership or permissions are unsafe",
            ));
        }
        if metadata.mode() & 0o7777 != 0o700 {
            return Err(invalid(
                "launch diagnostics directory permissions are unsafe",
            ));
        }
    }
    Ok(())
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    #[allow(unused_mut)]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    validate_directory(path)
}

fn validate_ancestors(path: &Path) -> io::Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if crate::managed::is_link_or_reparse(&metadata) => {
                return Err(invalid(
                    "launch diagnostics path contains symlink or reparse point",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn validate_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if crate::managed::is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(invalid("launch diagnostics path is not a plain directory"));
    }
    Ok(())
}

fn create_private_file(path: &Path) -> io::Result<()> {
    let _ = create_private_file_new(path)?;
    Ok(())
}

fn create_private_file_new(path: &Path) -> io::Result<File> {
    validate_ancestors(
        path.parent()
            .ok_or_else(|| invalid("diagnostics file has no parent"))?,
    )?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(no_follow_flag());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    validate_regular_file(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o7777 != 0o600 {
            return Err(invalid("launch diagnostics file permissions are unsafe"));
        }
    }
    Ok(file)
}

#[cfg(any(not(windows), test))]
fn open_output(path: &Path) -> io::Result<File> {
    validate_regular_file(path)?;
    let mut options = OpenOptions::new();
    options.write(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(no_follow_flag());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("launch diagnostics output is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o7777 != 0o600 {
            return Err(invalid("launch diagnostics output permissions are unsafe"));
        }
    }
    Ok(file)
}

#[cfg(windows)]
fn read_tail(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    validate_regular_file(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let mut file = options.open(path)?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(limit)))?;
    read_bounded(file, limit)
}

#[cfg(any(windows, test))]
fn read_bounded(reader: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(limit.min(64 * 1024) as usize);
    reader.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod bounded_read_tests {
    #[test]
    fn bounded_tail_stops_when_source_keeps_growing() {
        let bytes = super::read_bounded(std::io::repeat(b'x'), 17).unwrap();
        assert_eq!(bytes.len(), 17);
        assert!(bytes.iter().all(|byte| *byte == b'x'));
    }
}

#[cfg(windows)]
fn clean_tail(bytes: Vec<u8>) -> String {
    sanitize_text(&String::from_utf8_lossy(&bytes))
        .chars()
        .map(|ch| {
            if ch == '\n' || ch == '\r' || ch == '\t' {
                ch
            } else if ch.is_control() {
                '�'
            } else {
                ch
            }
        })
        .collect()
}

#[cfg(unix)]
fn no_follow_flag() -> i32 {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        0x100
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "aarch64", target_arch = "arm")
    ))]
    {
        0o100000
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        not(any(target_arch = "aarch64", target_arch = "arm"))
    ))]
    {
        0o400000
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android"
    )))]
    {
        0
    }
}

fn validate_regular_file(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if crate::managed::is_link_or_reparse(&metadata) || !metadata.is_file() {
        return Err(invalid("launch diagnostics file is not a plain file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o7777 != 0o600 {
            return Err(invalid("launch diagnostics file permissions are unsafe"));
        }
    }
    Ok(())
}

fn recognized_attempt(path: &Path, avd: &str) -> io::Result<(Metadata, u64)> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let mut numbers = name.split('-');
    if !numbers
        .next()
        .is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        || !numbers
            .next()
            .is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        || !numbers
            .next()
            .is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        || numbers.next().is_some()
    {
        return Err(invalid("unrecognized launch diagnostics directory"));
    }
    validate_private_dir(
        path,
        path.parent()
            .ok_or_else(|| invalid("attempt directory has no parent"))?,
    )?;
    let metadata_path = path.join("metadata.json");
    validate_regular_file(&metadata_path)?;
    let metadata: Metadata = serde_json::from_slice(&fs::read(metadata_path)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if metadata.schema != 1 || metadata.avd != avd {
        return Err(invalid("launch diagnostics identity mismatch"));
    }
    let mut size = 0u64;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        validate_regular_file(&child)?;
        let file_name = entry.file_name();
        if !["metadata.json", "stdout.log", "stderr.log"]
            .iter()
            .any(|allowed| file_name == *allowed)
        {
            return Err(invalid("unrecognized launch diagnostics file"));
        }
        size = size.saturating_add(entry.metadata()?.len());
    }
    Ok((metadata, size))
}

fn latest_attempt_path(root: &Path, avd: &str) -> io::Result<Option<PathBuf>> {
    let mut latest: Option<(u128, PathBuf)> = None;
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        let Ok((metadata, _)) = recognized_attempt(&path, avd) else {
            continue;
        };
        let candidate = (metadata.started_at_unix_ms, path);
        if latest.as_ref().is_none_or(|current| {
            candidate.0 > current.0 || (candidate.0 == current.0 && candidate.1 > current.1)
        }) {
            latest = Some(candidate);
        }
    }
    Ok(latest.map(|(_, path)| path))
}

fn retain(root: &Path, avd: &str) -> io::Result<()> {
    retain_with_limits(root, avd, RETAIN_ATTEMPTS, RETAIN_BYTES)
}

fn retain_with_limits(
    root: &Path,
    avd: &str,
    max_attempts: usize,
    max_bytes: u64,
) -> io::Result<()> {
    let mut completed = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        let Ok((metadata, size)) = recognized_attempt(&path, avd) else {
            continue;
        };
        let group_active = metadata
            .process_group_id
            .map(|pgid| {
                crate::platform::diagnostic_process_group_alive(pgid)
                    .ok()
                    .flatten()
                    .unwrap_or(true)
            })
            .unwrap_or(false);
        #[cfg(windows)]
        let job_active = metadata
            .job_generation
            .as_deref()
            .map(|generation| {
                crate::platform::diagnostic_job_has_processes(generation)
                    .ok()
                    .flatten()
                    .unwrap_or(true)
            })
            .unwrap_or(false);
        #[cfg(not(windows))]
        let job_active = false;
        let active = group_active
            || job_active
            || match (metadata.pid, metadata.process_start_identity.as_deref()) {
                (Some(pid), Some(identity)) => {
                    crate::platform::diagnostic_process_alive(pid, identity)
                        .ok()
                        .flatten()
                        .or_else(|| {
                            crate::platform::diagnostic_process_id_alive(pid)
                                .ok()
                                .flatten()
                        })
                        .unwrap_or(true)
                }
                (Some(pid), None) => crate::platform::diagnostic_process_id_alive(pid)
                    .ok()
                    .flatten()
                    .unwrap_or(true),
                (None, _) if metadata.lifecycle_result == "failed" => false,
                _ => true,
            };
        if !active {
            completed.push((path, metadata.started_at_unix_ms, size));
        }
    }
    completed.sort_by_key(|(_, started, _)| *started);
    let mut total = completed.iter().map(|(_, _, size)| *size).sum::<u64>();
    while completed.len() > max_attempts || (total > max_bytes && completed.len() > 1) {
        let (path, _, size) = completed.remove(0);
        remove_recognized_attempt(&path, avd)?;
        total = total.saturating_sub(size);
    }
    Ok(())
}

fn remove_recognized_attempt(path: &Path, avd: &str) -> io::Result<()> {
    recognized_attempt(path, avd)?;
    for entry in fs::read_dir(path)? {
        let child = entry?.path();
        validate_regular_file(&child)?;
        fs::remove_file(child)?;
    }
    fs::remove_dir(path)
}

fn sanitize_args(args: &[String]) -> Vec<String> {
    let mut redact_next = false;
    args.iter()
        .map(|arg| {
            if redact_next {
                redact_next = false;
                return "<redacted>".into();
            }
            let lower = arg.to_ascii_lowercase();
            let sensitive = ["token", "password", "secret", "credential", "key"]
                .iter()
                .any(|needle| lower.contains(needle));
            if arg == "-datadir" {
                redact_next = true;
                "-datadir".into()
            } else if arg
                .split_once('=')
                .is_some_and(|(_, value)| looks_like_path(value))
            {
                format!("{}=<LOCAL_PATH>", arg.split('=').next().unwrap_or_default())
            } else if looks_like_path(arg) {
                "<LOCAL_PATH>".into()
            } else if sensitive && !arg.contains('=') {
                redact_next = true;
                "<redacted-argument>".into()
            } else if sensitive {
                format!(
                    "{}=<redacted>",
                    arg.split('=').next().unwrap_or("<redacted>")
                )
            } else {
                arg.clone()
            }
        })
        .collect()
}

fn looks_like_path(value: &str) -> bool {
    value.starts_with('/')
        || value.starts_with("~/")
        || value.starts_with("\\\\")
        || value.as_bytes().get(1) == Some(&b':')
            && value
                .as_bytes()
                .get(2)
                .is_some_and(|separator| matches!(separator, b'/' | b'\\'))
}

fn sanitize_text(text: &str) -> String {
    let mut clean = text.to_owned();
    for key in ["EMUTRIM_HOME", "HOME", "USERPROFILE", "LOCALAPPDATA"] {
        if let Some(path) = std::env::var_os(key).filter(|path| !path.is_empty()) {
            clean = clean.replace(&path.to_string_lossy().to_string(), "<LOCAL_PATH>");
        }
    }
    let mut private_key = false;
    clean
        .lines()
        .map(|line| {
            let upper = line.to_ascii_uppercase();
            if private_key {
                if upper.contains("END") && upper.contains("PRIVATE KEY") {
                    private_key = false;
                }
                return "<REDACTED_PRIVATE_KEY_LINE>".to_owned();
            }
            if upper.contains("BEGIN") && upper.contains("PRIVATE KEY") {
                private_key = true;
                return "<REDACTED_PRIVATE_KEY_LINE>".to_owned();
            }
            if ["ssh-rsa", "ssh-ed25519", "AAAAB3NzaC1yc2E"]
                .iter()
                .any(|marker| line.contains(marker))
            {
                return "<REDACTED_KEY_LINE>".to_owned();
            }
            if ["token", "password", "secret", "credential", "authorization"]
                .iter()
                .any(|marker| upper.contains(&marker.to_ascii_uppercase()))
            {
                return "<REDACTED_CREDENTIAL_LINE>".to_owned();
            }
            line.replace('\0', "�")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn sync_dir(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_path)?.sync_all()?;
    Ok(())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    fn layout(temp: &Path) -> crate::managed::Layout {
        crate::managed::Layout {
            root: temp.to_path_buf(),
            managed: temp.join("managed"),
            sdk: temp.join("sdk"),
            avd: temp.join("avd"),
            tmp: temp.join("tmp"),
            manifest: temp.join("manifest.json"),
        }
    }

    #[test]
    fn synthetic_child_exits_nonzero() {
        if std::env::var_os("EMUTRIM_DIAGNOSTICS_CHILD").is_some() {
            println!("synthetic child stdout");
            eprintln!("synthetic child stderr");
            std::process::exit(23);
        }
    }

    #[test]
    fn child_streams_and_real_exit_status_are_retained() {
        let temp = crate::test_support::temp_root("diagnostics-child");
        let attempt = Attempt::begin(&layout(&temp), "B").unwrap();
        attempt.launch_args(5554, &["-avd".into(), "B".into()]);
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "launch_diagnostics::tests::synthetic_child_exits_nonzero",
                "--nocapture",
            ])
            .env("EMUTRIM_DIAGNOSTICS_CHILD", "1")
            .stdout(Stdio::from(attempt.stdout().unwrap()))
            .stderr(Stdio::from(attempt.stderr().unwrap()))
            .spawn()
            .unwrap();
        attempt.process(child.id(), None);
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(23));
        attempt.child_exit(ChildExitStatus::Code(23));
        let result = attempt.finish::<()>(Err(io::Error::other("synthetic child failed")));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Other);
        let json: Metadata =
            serde_json::from_slice(&fs::read(attempt.path().join("metadata.json")).unwrap())
                .unwrap();
        assert!(matches!(
            json.child_exit_status,
            Some(ChildExitStatus::Code(23))
        ));
        assert_eq!(json.pid, Some(child.id()));
        assert!(fs::read_to_string(attempt.path().join("stdout.log"))
            .unwrap()
            .contains("synthetic child stdout"));
        assert!(fs::read_to_string(attempt.path().join("stderr.log"))
            .unwrap()
            .contains("synthetic child stderr"));
    }

    #[test]
    fn metadata_write_failure_does_not_replace_launch_result() {
        let temp = crate::test_support::temp_root("diagnostics-write-failure");
        let attempt = Attempt::begin(&layout(&temp), "B").unwrap();
        fs::remove_file(attempt.path().join("metadata.json")).unwrap();
        fs::create_dir(attempt.path().join("metadata.json")).unwrap();
        let result: io::Result<&str> = Ok("verified");
        assert_eq!(attempt.finish(result).unwrap(), "verified");
        let failure = attempt
            .finish::<()>(Err(io::Error::other("original launch error")))
            .unwrap_err();
        assert_eq!(failure.to_string(), "original launch error");
    }

    #[test]
    fn unsafe_names_and_colliding_paths_are_rejected_or_distinct() {
        assert!(!crate::managed::safe_avd_name("../B"));
        assert!(!crate::managed::safe_avd_name("B/C"));
        assert_ne!(avd_component("A/B"), avd_component("A_B"));
        assert_eq!(avd_component("A_B"), "415f42");
    }

    #[test]
    fn launch_arguments_redact_absolute_local_paths() {
        assert_eq!(
            sanitize_args(&[
                "-avd".into(),
                "EmuTrim_Mac_B".into(),
                "-sysdir=/Users/person/Android/sdk".into(),
                "C:\\Users\\person\\secret.avd".into(),
            ]),
            [
                "-avd",
                "EmuTrim_Mac_B",
                "-sysdir=<LOCAL_PATH>",
                "<LOCAL_PATH>"
            ]
        );
    }

    #[test]
    fn diagnostic_text_redacts_keys_and_credentials() {
        let clean = sanitize_text("ssh-rsa AAAAB3NzaC1yc2EAAA secret@example\npassword=hunter2\n");
        assert!(!clean.contains("AAAAB3NzaC1yc2EAAA"));
        assert!(!clean.contains("hunter2"));
        assert!(clean.contains("<REDACTED_KEY_LINE>"));
    }

    #[test]
    fn diagnostic_text_redacts_whitespace_credentials_and_multiline_keys() {
        let sample = concat!(
            "password=TEST_PASSWORD_EQ\n",
            "password: TEST_PASSWORD_COLON\n",
            "token = TEST_TOKEN_SPACE\n",
            "Authorization: Bearer TEST_TOKEN_BEARER\n",
            "Authorization: Basic TEST_CREDENTIAL_BASIC\n",
            "pAsSwOrD = TEST_PASSWORD_CASE\n",
            "password=TEST_PASSWORD_MULTI token = TEST_TOKEN_MULTI\n",
            "-----BEGIN PRIVATE KEY-----\n",
            "TEST_PRIVATE_KEY_BODY\n",
            "-----END PRIVATE KEY-----\n",
        );
        let clean = sanitize_text(sample);
        for secret in [
            "TEST_PASSWORD_EQ",
            "TEST_PASSWORD_COLON",
            "TEST_TOKEN_SPACE",
            "TEST_TOKEN_BEARER",
            "TEST_CREDENTIAL_BASIC",
            "TEST_PASSWORD_CASE",
            "TEST_PASSWORD_MULTI",
            "TEST_TOKEN_MULTI",
            "TEST_PRIVATE_KEY_BODY",
        ] {
            assert!(!clean.contains(secret), "leaked {secret}: {clean}");
        }
    }

    #[test]
    fn sanitized_failure_metadata_keeps_error_kind_without_credentials() {
        let temp = crate::test_support::temp_root("diagnostics-failure-sanitization");
        let attempt = Attempt::begin(&layout(&temp), "B").unwrap();
        let error = io::Error::new(
            io::ErrorKind::PermissionDenied,
            "token = TEST_FAILURE_TOKEN",
        );
        assert_eq!(
            attempt.finish::<()>(Err(error)).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let metadata: Metadata =
            serde_json::from_slice(&fs::read(attempt.path().join("metadata.json")).unwrap())
                .unwrap();
        assert_eq!(metadata.failure_kind.as_deref(), Some("PermissionDenied"));
        assert!(!metadata.failure.unwrap().contains("TEST_FAILURE_TOKEN"));
    }

    #[test]
    fn symlink_attempt_is_never_followed_or_deleted() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let temp = crate::test_support::temp_root("diagnostics-symlink");
            let root = temp.join("logs").join(avd_component("B"));
            fs::create_dir_all(&root).unwrap();
            let outside = temp.join("outside");
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("keep"), "safe").unwrap();
            symlink(&outside, root.join("1-2-3")).unwrap();
            retain(&root, "B").unwrap();
            assert!(outside.join("keep").exists());
            assert!(fs::symlink_metadata(root.join("1-2-3"))
                .unwrap()
                .file_type()
                .is_symlink());
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_root_and_output_are_refused() {
        use std::os::unix::fs::symlink;
        let temp = crate::test_support::temp_root("diagnostics-root-symlink");
        let outside = temp.join("outside");
        fs::create_dir(&outside).unwrap();
        let alias = temp.join("alias");
        symlink(&outside, &alias).unwrap();
        let err = Attempt::begin(&layout(&alias), "B").err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        let attempt = Attempt::begin(&layout(&temp), "B").unwrap();
        let target = temp.join("outside.log");
        fs::write(&target, "do not overwrite").unwrap();
        fs::remove_file(attempt.path().join("stdout.log")).unwrap();
        symlink(&target, attempt.path().join("stdout.log")).unwrap();
        assert!(attempt.stdout().is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "do not overwrite");
    }

    #[test]
    fn byte_retention_removes_only_completed_recognized_attempts() {
        let temp = crate::test_support::temp_root("diagnostics-retention");
        let logs = layout(&temp).root.join("logs");
        ensure_private_dir(&logs, &temp).unwrap();
        let avd = logs.join(avd_component("B"));
        ensure_private_dir(&avd, &temp).unwrap();
        fs::create_dir(avd.join("keep-me")).unwrap();
        fs::write(avd.join("keep-me/unrelated"), "preserve").unwrap();
        let old = Attempt {
            dir: unique_attempt_dir(&avd, 1, &temp).unwrap(),
            metadata: Mutex::new(test_metadata("B", 1, "failed")),
        };
        old.write_best_effort();
        create_private_file(&old.dir.join("stdout.log")).unwrap();
        open_output(&old.dir.join("stdout.log"))
            .unwrap()
            .write_all(&[b'x'; 64])
            .unwrap();
        create_private_file(&old.dir.join("stderr.log")).unwrap();
        let newest = completed_attempt(&avd, &temp, 3, 1);
        let active_dir = unique_attempt_dir(&avd, 2, &temp).unwrap();
        let active = Attempt {
            dir: active_dir.clone(),
            metadata: Mutex::new(test_metadata("B", 2, "starting")),
        };
        active.write_best_effort();
        create_private_file(&active_dir.join("stdout.log")).unwrap();
        create_private_file(&active_dir.join("stderr.log")).unwrap();
        retain_with_limits(&avd, "B", 8, 32).unwrap();
        assert!(!old.dir.exists());
        assert!(newest.exists());
        assert!(active_dir.exists());
        assert_eq!(
            fs::read_to_string(avd.join("keep-me/unrelated")).unwrap(),
            "preserve"
        );
    }

    #[test]
    fn byte_retention_preserves_the_newest_completed_oversized_attempt() {
        let temp = crate::test_support::temp_root("diagnostics-retention-newest");
        let logs = layout(&temp).root.join("logs");
        ensure_private_dir(&logs, &temp).unwrap();
        let avd = logs.join(avd_component("B"));
        ensure_private_dir(&avd, &temp).unwrap();
        let old = completed_attempt(&avd, &temp, 1, 64);
        let newest = completed_attempt(&avd, &temp, 2, 64);

        retain_with_limits(&avd, "B", 8, 32).unwrap();

        assert!(!old.exists());
        assert!(newest.exists());
        assert!(recognized_attempt(&newest, "B").unwrap().1 > 32);
    }

    #[cfg(unix)]
    #[test]
    fn recognition_of_unknown_entries_does_not_change_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let temp = crate::test_support::temp_root("diagnostics-retention-unknown-mode");
        let logs = layout(&temp).root.join("logs");
        ensure_private_dir(&logs, &temp).unwrap();
        let avd = logs.join(avd_component("B"));
        ensure_private_dir(&avd, &temp).unwrap();
        let unknown = avd.join("notes");
        let numeric_unrelated = avd.join("1-2-3");
        fs::create_dir(&unknown).unwrap();
        fs::create_dir(&numeric_unrelated).unwrap();
        fs::write(numeric_unrelated.join("metadata.json"), b"{}").unwrap();
        fs::set_permissions(&unknown, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&numeric_unrelated, fs::Permissions::from_mode(0o755)).unwrap();

        retain(&avd, "B").unwrap();

        assert_eq!(
            fs::metadata(&unknown).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            fs::metadata(&numeric_unrelated)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
    }

    #[cfg(unix)]
    #[test]
    fn unsafe_recognized_attempt_is_not_modified_during_discovery() {
        use std::os::unix::fs::PermissionsExt;
        let temp = crate::test_support::temp_root("diagnostics-recognized-unsafe-mode");
        let logs = layout(&temp).root.join("logs");
        ensure_private_dir(&logs, &temp).unwrap();
        let avd = logs.join(avd_component("B"));
        ensure_private_dir(&avd, &temp).unwrap();
        let dir = completed_attempt(&avd, &temp, 1, 0);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(recognized_attempt(&dir, "B").is_err());
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[test]
    fn latest_attempt_uses_metadata_timestamp_not_name_order() {
        let temp = crate::test_support::temp_root("diagnostics-latest-metadata-time");
        let logs = layout(&temp).root.join("logs");
        ensure_private_dir(&logs, &temp).unwrap();
        let avd = logs.join(avd_component("B"));
        ensure_private_dir(&avd, &temp).unwrap();
        let timestamp_nine = completed_attempt(&avd, &temp, 9, 0);
        let timestamp_ten = completed_attempt(&avd, &temp, 10, 0);

        assert_eq!(latest_attempt_path(&avd, "B").unwrap(), Some(timestamp_ten));
        assert!(timestamp_nine.exists());
    }

    #[cfg(unix)]
    #[test]
    fn new_diagnostic_directories_and_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let temp = crate::test_support::temp_root("diagnostics-private-modes");
        let attempt = Attempt::begin(&layout(&temp), "B").unwrap();
        for path in [
            temp.join("logs"),
            temp.join("logs").join(avd_component("B")),
            attempt.path().to_path_buf(),
        ] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o7777,
                0o700
            );
        }
        for name in ["metadata.json", "stdout.log", "stderr.log"] {
            assert_eq!(
                fs::metadata(attempt.path().join(name))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o7777,
                0o600
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn retention_prunes_exited_attempts_without_start_identity() {
        let temp = crate::test_support::temp_root("diagnostics-pid-only-retention");
        let attempt = Attempt::begin(&layout(&temp), "B").unwrap();
        let mut child = Command::new("sh").args(["-c", "exit 23"]).spawn().unwrap();
        attempt.process(child.id(), None);
        assert_eq!(child.wait().unwrap().code(), Some(23));
        attempt.child_exit(ChildExitStatus::Code(23));
        assert_eq!(
            attempt
                .finish::<()>(Err(io::Error::other("synthetic failure")))
                .unwrap_err()
                .to_string(),
            "synthetic failure"
        );
        let dir = attempt.path().to_path_buf();
        retain_with_limits(dir.parent().unwrap(), "B", 0, 0).unwrap();
        assert!(!dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn retention_preserves_verified_process_group_descendants() {
        use std::os::unix::process::CommandExt;
        use std::time::{Duration, Instant};

        let temp = crate::test_support::temp_root("diagnostics-descendant-retention");
        let attempt = Attempt::begin(&layout(&temp), "B").unwrap();
        let mut command = Command::new("sh");
        command
            .args(["-c", "sleep 1 & exit 23"])
            .process_group(0)
            .stdout(Stdio::from(attempt.stdout().unwrap()))
            .stderr(Stdio::from(attempt.stderr().unwrap()));
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        attempt.process(pid, None);
        attempt.process_group(pid);
        assert_eq!(child.wait().unwrap().code(), Some(23));
        attempt.child_exit(ChildExitStatus::Code(23));
        assert_eq!(
            attempt
                .finish::<()>(Err(io::Error::other("synthetic failure")))
                .unwrap_err()
                .to_string(),
            "synthetic failure"
        );
        let dir = attempt.path().to_path_buf();

        retain_with_limits(dir.parent().unwrap(), "B", 0, 0).unwrap();
        assert!(dir.exists(), "descendant still holds diagnostic output");
        assert_eq!(
            crate::platform::diagnostic_process_group_alive(pid).unwrap(),
            Some(true)
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        while crate::platform::diagnostic_process_group_alive(pid).unwrap() != Some(false) {
            assert!(
                Instant::now() < deadline,
                "synthetic descendant did not exit"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        retain_with_limits(dir.parent().unwrap(), "B", 0, 0).unwrap();
        assert!(!dir.exists());
    }

    fn test_metadata(avd: &str, started: u128, result: &str) -> Metadata {
        Metadata {
            schema: 1,
            avd: avd.into(),
            pid: None,
            process_start_identity: None,
            process_group_id: None,
            job_generation: None,
            started_at_unix_ms: started,
            updated_at_unix_ms: started,
            console_port: None,
            adb_port: None,
            arguments: vec![],
            lifecycle_result: result.into(),
            child_exit_status: None,
            failure_kind: None,
            failure: None,
        }
    }

    fn completed_attempt(
        root: &Path,
        owner_root: &Path,
        started: u128,
        stdout_size: usize,
    ) -> PathBuf {
        let dir = unique_attempt_dir(root, started, owner_root).unwrap();
        let mut metadata = test_metadata("B", started, "failed");
        metadata.failure_kind = Some("InvalidInput".into());
        write_metadata(&dir, &metadata).unwrap();
        create_private_file(&dir.join("stdout.log")).unwrap();
        if stdout_size > 0 {
            open_output(&dir.join("stdout.log"))
                .unwrap()
                .write_all(&vec![b'x'; stdout_size])
                .unwrap();
        }
        create_private_file(&dir.join("stderr.log")).unwrap();
        dir
    }
}
