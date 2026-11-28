use super::Unavailable;
use crate::reservation_schema::{
    valid_port, AvdIdentity, MacosProcessIdentity, Record, State, CONSOLE_PORT_COUNT,
    FIRST_CONSOLE_PORT, LAST_CONSOLE_PORT,
};

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
use serde::{Deserialize, Serialize};
use std::ffi::{c_char, c_int, c_void, CStr, OsStr};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const O_NOFOLLOW: c_int = 0x100;

#[repr(C)]
struct Passwd {
    name: *mut c_char,
    password: *mut c_char,
    uid: u32,
    gid: u32,
    change: i64,
    class: *mut c_char,
    gecos: *mut c_char,
    dir: *mut c_char,
    shell: *mut c_char,
    expire: i64,
}

// Darwin's public 64-bit statfs layout, from sys/mount.h.
#[repr(C)]
struct Statfs {
    block_size: u32,
    io_size: i32,
    blocks: u64,
    free_blocks: u64,
    available_blocks: u64,
    files: u64,
    free_files: u64,
    fsid: [i32; 2],
    owner: u32,
    kind: u32,
    flags: u32,
    subtype: u32,
    type_name: [u8; 16],
    mount_name: [u8; 1024],
    source_name: [u8; 1024],
    extended_flags: u32,
    reserved: [u32; 7],
}

unsafe extern "C" {
    fn geteuid() -> u32;
    fn getuid() -> u32;
    fn getpwuid_r(
        uid: u32,
        pwd: *mut Passwd,
        buf: *mut c_char,
        len: usize,
        result: *mut *mut Passwd,
    ) -> c_int;
    fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
    fn acl_get_entry(acl: *mut c_void, entry: c_int, out: *mut *mut c_void) -> c_int;
    fn acl_get_tag_type(entry: *mut c_void, tag: *mut c_int) -> c_int;
    fn acl_free(acl: *mut c_void) -> c_int;
    fn fstatfs(fd: c_int, out: *mut Statfs) -> c_int;
}

fn uid() -> io::Result<u32> {
    // No setuid identity switch or environment-derived user identity is accepted.
    let effective = unsafe { geteuid() };
    if effective != unsafe { getuid() } {
        return Err(invalid("reservation identity changes are unsupported"));
    }
    Ok(effective)
}

pub(crate) fn native_namespace_path() -> io::Result<PathBuf> {
    let uid = uid()?;
    for size in [16384, 65536, 262144, 1048576] {
        let mut buffer = vec![0u8; size];
        // All pointer fields are initialized by getpwuid_r on success.
        let mut account: Passwd = unsafe { std::mem::zeroed() };
        let mut result = std::ptr::null_mut();
        let status = unsafe {
            getpwuid_r(
                uid,
                &mut account,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status == 34 {
            // Darwin ERANGE; retry with a bounded larger buffer.
            continue;
        }
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status));
        }
        if result.is_null() || account.uid != uid || account.dir.is_null() {
            return Err(invalid("native account home unavailable"));
        }
        let home = PathBuf::from(OsStr::from_bytes(
            unsafe { CStr::from_ptr(account.dir) }.to_bytes(),
        ));
        if !home.is_absolute() {
            return Err(invalid("native account home is not absolute"));
        }
        validate_ancestors(&home)?;
        return Ok(home.join(".emutrim-reservations-v1"));
    }
    Err(invalid("native account record exceeds size limit"))
}

fn no_acl(file: &File) -> io::Result<()> {
    let mut filesystem: Statfs = unsafe { std::mem::zeroed() };
    if unsafe { fstatfs(file.as_raw_fd(), &mut filesystem) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if filesystem.flags & 0x1000 == 0 || filesystem.type_name[..5] != *b"apfs\0" {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "reservation foundation requires tested local APFS storage",
        ));
    }
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), 0x100) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        // ENOENT on an already-open fd means it has no extended ACL.
        return if error.raw_os_error() == Some(2) {
            Ok(())
        } else {
            Err(error)
        };
    }
    let result = (|| {
        let mut selector = 0; // ACL_FIRST_ENTRY, then ACL_NEXT_ENTRY.
        loop {
            let mut entry = std::ptr::null_mut();
            if unsafe { acl_get_entry(acl, selector, &mut entry) } != 0 {
                let error = io::Error::last_os_error();
                // Darwin returns EINVAL when there are no further entries.
                return if error.raw_os_error() == Some(22) {
                    Ok(())
                } else {
                    Err(error)
                };
            }
            let mut tag = 0;
            if unsafe { acl_get_tag_type(entry, &mut tag) } != 0 {
                return Err(io::Error::last_os_error());
            }
            if tag != 2 {
                return Err(invalid("reservation ACL grants are unsupported"));
            }
            // Deny-only ACLs cannot grant another account access.
            selector = -1;
        }
    })();
    unsafe { acl_free(acl) };
    result
}

fn open_no_follow(path: &Path, write: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(O_NOFOLLOW)
        .open(path)
}

fn validate_ancestors(path: &Path) -> io::Result<()> {
    let current_uid = uid()?;
    if !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(invalid("reservation path must be absolute and normalized"));
    }
    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor)?;
        if !metadata.is_dir()
            || (metadata.uid() != 0 && metadata.uid() != current_uid)
            || metadata.mode() & 0o022 != 0
        {
            return Err(invalid("unsafe reservation ancestor"));
        }
        let file = open_no_follow(ancestor, false)?;
        if identity(&file.metadata()?) != identity(&metadata) {
            return Err(invalid("reservation ancestor changed during open"));
        }
        no_acl(&file)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Inode {
    device: u64,
    inode: u64,
}

fn identity(metadata: &Metadata) -> Inode {
    Inode {
        device: metadata.dev(),
        inode: metadata.ino(),
    }
}

/// Darwin assigns st_dev at mount time, so a persisted device number goes stale across
/// reboots. Persisted identity is the inode, bound to the live volume of the namespace root.
fn namespace_volume(root: &Path, metadata: &Metadata) -> io::Result<u64> {
    let parent = root
        .parent()
        .ok_or_else(|| invalid("namespace has no parent"))?;
    if fs::symlink_metadata(parent)?.dev() != metadata.dev() {
        return Err(invalid("reservation namespace is on a different volume"));
    }
    Ok(metadata.dev())
}

fn registered(persisted: Inode, device: u64) -> Inode {
    Inode {
        device,
        inode: persisted.inode,
    }
}

fn private_file(path: &Path, write: bool) -> io::Result<File> {
    let before = fs::symlink_metadata(path)?;
    if !before.is_file()
        || before.uid() != uid()?
        || before.mode() & 0o7777 != 0o600
        || before.nlink() != 1
    {
        return Err(invalid(
            "unsafe reservation file ownership, type or permissions",
        ));
    }
    let file = open_no_follow(path, write)?;
    if identity(&file.metadata()?) != identity(&before) {
        return Err(invalid("reservation file replaced during open"));
    }
    no_acl(&file)?;
    Ok(file)
}

fn create_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(path)?;
    no_acl(&file)?;
    Ok(file)
}

fn bounded_read(file: &mut File, limit: u64) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("reservation metadata exceeds size limit"));
    }
    Ok(bytes)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    root: Inode,
    pairs: Vec<Inode>,
}

pub(crate) struct Namespace {
    root: PathBuf,
    manifest: Manifest,
    manifest_inode: Inode,
    device: u64,
}

impl Namespace {
    /// Explicit roots are for isolated infrastructure fixtures. Production always uses
    /// native_namespace_path; no CLI/environment override is supported.
    pub(crate) fn open(root: &Path) -> io::Result<Self> {
        validate_ancestors(
            root.parent()
                .ok_or_else(|| invalid("namespace has no parent"))?,
        )?;
        let created = match DirBuilder::new().mode(0o700).create(root) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(e),
        };
        let metadata = fs::symlink_metadata(root)?;
        if !metadata.is_dir() || metadata.uid() != uid()? || metadata.mode() & 0o7777 != 0o700 {
            return Err(invalid("unsafe reservation namespace"));
        }
        no_acl(&open_no_follow(root, false)?)?;
        let manifest_path = root.join("manifest.json");
        if created {
            let mut pairs = Vec::new();
            for port in (FIRST_CONSOLE_PORT..=LAST_CONSOLE_PORT).step_by(2) {
                let mut file = create_file(&root.join(format!("{port}.lock")))?;
                let record = Record {
                    schema_version: 1,
                    port,
                    serial: format!("emulator-{port}"),
                    avd: None,
                    state: State::SafeAbort,
                    windows_job: None,
                    macos_process: None,
                };
                file.write_all(&serde_json::to_vec(&record)?)?;
                file.sync_all()?;
                pairs.push(identity(&file.metadata()?));
            }
            let manifest = Manifest {
                schema_version: 1,
                root: identity(&metadata),
                pairs,
            };
            let mut file = create_file(&manifest_path)?;
            file.write_all(&serde_json::to_vec(&manifest)?)?;
            file.sync_all()?;
            open_no_follow(root, false)?.sync_all()?;
            open_no_follow(root.parent().unwrap(), false)?.sync_all()?;
        }
        // Missing/partial initialization is never reconstructed automatically.
        let mut file = private_file(&manifest_path, false)?;
        let manifest: Manifest = serde_json::from_slice(&bounded_read(&mut file, 16 * 1024)?)
            .map_err(|_| invalid("incomplete or malformed namespace manifest"))?;
        let device = namespace_volume(root, &metadata)?;
        if manifest.schema_version != 1
            || registered(manifest.root, device) != identity(&metadata)
            || manifest.pairs.len() != CONSOLE_PORT_COUNT
        {
            return Err(invalid("namespace manifest identity mismatch"));
        }
        let namespace = Self {
            root: root.into(),
            manifest,
            manifest_inode: identity(&file.metadata()?),
            device,
        };
        namespace.check_namespace()?;
        Ok(namespace)
    }

    fn check_namespace(&self) -> io::Result<()> {
        validate_ancestors(self.root.parent().unwrap())?;
        let metadata = fs::symlink_metadata(&self.root)?;
        if !metadata.is_dir()
            || metadata.uid() != uid()?
            || metadata.mode() & 0o7777 != 0o700
            || identity(&metadata) != registered(self.manifest.root, self.device)
        {
            return Err(invalid("reservation namespace changed"));
        }
        no_acl(&open_no_follow(&self.root, false)?)?;
        let mut file = private_file(&self.root.join("manifest.json"), false)?;
        if identity(&file.metadata()?) != self.manifest_inode
            || serde_json::from_slice::<Manifest>(&bounded_read(&mut file, 16 * 1024)?)
                .ok()
                .as_ref()
                != Some(&self.manifest)
        {
            return Err(invalid("reservation manifest changed"));
        }
        Ok(())
    }

    /// Opens and locks the registered pair file, then parses its record under the lock.
    fn lock_pair(&self, port: u16) -> io::Result<PairFile> {
        if !valid_port(port) {
            return Err(invalid("invalid reservation port pair"));
        }
        self.check_namespace()?;
        let path = self.root.join(format!("{port}.lock"));
        let mut file = private_file(&path, true)?;
        let inode = registered(
            self.manifest.pairs[usize::from((port - FIRST_CONSOLE_PORT) / 2)],
            self.device,
        );
        if identity(&file.metadata()?) != inode {
            return Err(invalid("registered lock inode changed"));
        }
        file.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => Unavailable::LockHeld.error(),
            TryLockError::Error(error) => error,
        })?;
        let record = Record::parse(&bounded_read(&mut file, 16 * 1024)?, port)?;
        Ok(PairFile {
            file,
            path,
            inode,
            record,
        })
    }

    pub(crate) fn acquire(&self, port: u16, avd: AvdIdentity) -> io::Result<Reservation<'_>> {
        let mut reservation = Reservation {
            namespace: self,
            pair: self.lock_pair(port)?,
        };
        match reservation.pair.record.state {
            State::SafeAbort | State::Reserved | State::SocketsConfirmed => {}
            // Only a macOS stop that proved the exact launch exited writes this shape.
            State::Retired
                if reservation.pair.record.windows_job.is_none()
                    && reservation.pair.record.macos_process.is_some() => {}
            // A running emulator's pair; stop may still retire it.
            State::VerifiedActive if reservation.pair.record.macos_process.is_some() => {
                return Err(Unavailable::PostIntent.error());
            }
            State::Quarantined => return Err(Unavailable::Quarantined.error()),
            _ => {
                reservation.persist(State::Quarantined)?;
                return Err(Unavailable::Quarantined.error());
            }
        }
        reservation.pair.record.avd = Some(avd);
        reservation.pair.record.macos_process = None;
        reservation.persist(State::Reserved)?;
        Ok(reservation)
    }

    /// Locks a VERIFIED_ACTIVE pair whose recorded launch owner is the live `owner_pid`.
    /// The lock is held until the returned authority is dropped.
    fn open_for_retirement(
        self,
        port: u16,
        serial: &str,
        avd_name: &str,
        owner_pid: u32,
    ) -> io::Result<Option<Retirement>> {
        let pair = self.lock_pair(port)?;
        let record = &pair.record;
        let (Some(avd), Some(owner)) = (&record.avd, &record.macos_process) else {
            return Ok(None);
        };
        if record.state != State::VerifiedActive
            || record.serial != serial
            || avd.name != avd_name
            || owner.pid != owner_pid
            || !crate::platform::ProcessWatch::recorded(owner_pid, &owner.start_time)
                .same_process()?
        {
            return Ok(None);
        }
        Ok(Some(Retirement {
            namespace: self,
            pair,
        }))
    }

    /// Locks a complete VERIFIED_ACTIVE record for an explicitly authorized orphan recovery.
    /// The caller must supply the exact record read before authorization; the locked read must
    /// still compare equal before any recovery proof is evaluated.
    #[allow(dead_code)]
    pub(crate) fn open_orphan_recovery(
        self,
        port: u16,
        expected: &Record,
    ) -> io::Result<Retirement> {
        let pair = self.lock_pair(port)?;
        if &pair.record != expected {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "orphan recovery record changed before lock acquisition",
            ));
        }
        if pair.record.state != State::VerifiedActive
            || pair.record.avd.is_none()
            || pair.record.macos_process.is_none()
        {
            return Err(invalid(
                "orphan recovery requires complete VERIFIED_ACTIVE identity",
            ));
        }
        Ok(Retirement {
            namespace: self,
            pair,
        })
    }
}

/// A locked pair file and the record read under that lock.
struct PairFile {
    file: File,
    path: PathBuf,
    inode: Inode,
    record: Record,
}

impl PairFile {
    fn check_binding(&self, namespace: &Namespace) -> io::Result<()> {
        namespace.check_namespace()?;
        let path_file = private_file(&self.path, false)?;
        if identity(&path_file.metadata()?) != self.inode
            || identity(&self.file.metadata()?) != self.inode
        {
            return Err(invalid("reservation lock inode was replaced"));
        }
        Ok(())
    }

    fn persist(&mut self, namespace: &Namespace, next: Record) -> io::Result<()> {
        self.check_binding(namespace)?;
        let bytes = serde_json::to_vec(&next)?;
        Record::parse(&bytes, next.port)?;
        // Never rename/unlink this locked inode. Interrupted writes fail closed.
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&bytes)?;
        self.file.sync_all()?;
        if Record::parse(&bounded_read(&mut self.file, 16 * 1024)?, next.port)? != next {
            return Err(invalid("reservation record read-back mismatch"));
        }
        self.check_binding(namespace)?;
        self.record = next;
        Ok(())
    }
}

pub(crate) struct Reservation<'a> {
    namespace: &'a Namespace,
    pair: PairFile,
}

impl Reservation<'_> {
    fn persist(&mut self, state: State) -> io::Result<()> {
        let mut next = self.pair.record.clone();
        next.state = state;
        self.pair.persist(self.namespace, next)
    }

    pub(crate) fn confirm_sockets(&mut self) -> io::Result<()> {
        if self.pair.record.state != State::Reserved {
            return Err(invalid("socket probe requires RESERVED"));
        }
        self.pair.check_binding(self.namespace)?;
        let port = self.pair.record.port;
        let _console = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))?;
        let _adb = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port + 1))?;
        self.persist(State::SocketsConfirmed)
    }

    pub(crate) fn launch_intent(&mut self) -> io::Result<()> {
        if self.pair.record.state != State::SocketsConfirmed {
            return Err(invalid("launch intent requires SOCKETS_CONFIRMED"));
        }
        self.persist(State::LaunchIntent)
    }

    pub(crate) fn spawned_unverified(&mut self) -> io::Result<()> {
        if self.pair.record.state != State::LaunchIntent {
            return Err(invalid("spawn record requires LAUNCH_INTENT"));
        }
        self.persist(State::SpawnedUnverified)
    }

    pub(crate) fn abort_before_intent(&mut self) -> io::Result<()> {
        if !matches!(
            self.pair.record.state,
            State::Reserved | State::SocketsConfirmed
        ) {
            return Err(invalid(
                "post-intent retirement requires unavailable quiescence proof",
            ));
        }
        self.persist(State::SafeAbort)
    }

    pub(crate) fn quarantine(&mut self) -> io::Result<()> {
        self.persist(State::Quarantined)
    }

    /// Records the verified console owner; stop needs it to prove this exact launch exited.
    pub(crate) fn verified_active(&mut self, owner: MacosProcessIdentity) -> io::Result<()> {
        if self.pair.record.state != State::SpawnedUnverified {
            return Err(invalid("verified-active requires SPAWNED_UNVERIFIED"));
        }
        let mut next = self.pair.record.clone();
        next.state = State::VerifiedActive;
        next.macos_process = Some(owner);
        self.pair.persist(self.namespace, next)
    }
    // Drop closes the non-inherited std File; it never deletes files or clears state.
}

/// Stop-time authority over one VERIFIED_ACTIVE pair. Holds the pair lock from before
/// shutdown until retirement, so no acquirer can take the pair in between.
pub(crate) struct Retirement {
    namespace: Namespace,
    pair: PairFile,
}

impl Retirement {
    fn owner(&self) -> io::Result<crate::platform::ProcessWatch> {
        let owner = self
            .pair
            .record
            .macos_process
            .as_ref()
            .ok_or_else(|| invalid("retirement record has no launch owner"))?;
        Ok(crate::platform::ProcessWatch::recorded(
            owner.pid,
            &owner.start_time,
        ))
    }

    pub(crate) fn recheck(&self, port: u16, owner_pid: u32) -> io::Result<()> {
        self.pair.check_binding(&self.namespace)?;
        let owner = self.owner()?;
        if port != self.pair.record.port
            || owner.pid() != owner_pid
            || !owner.is_alive()?
            || crate::platform::console_owner_pid(port)? != Some(owner_pid)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "console owner no longer matches the recorded launch",
            ));
        }
        Ok(())
    }

    /// Writes RETIRED only after the recorded owner exited and both ports are free.
    pub(crate) fn retire(&mut self) -> io::Result<()> {
        if self.pair.record.state != State::VerifiedActive {
            return Err(invalid("only VERIFIED_ACTIVE may be retired"));
        }
        if self.owner()?.is_alive()? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "recorded launch owner is still running",
            ));
        }
        let port = self.pair.record.port;
        for listener in [port, port + 1] {
            if let Some(pid) = crate::platform::console_owner_pid(listener)? {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("port {listener} is still listened on by PID {pid}"),
                ));
            }
        }
        let _console = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))?;
        let _adb = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port + 1))?;
        let mut next = self.pair.record.clone();
        next.state = State::Retired;
        self.pair.persist(&self.namespace, next)
    }

    /// Recovers one orphan only after all live ownership and quiescence probes pass.
    #[allow(dead_code)]
    pub(crate) fn recover_orphaned(&mut self) -> io::Result<()> {
        self.recover_orphaned_at(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5037))
    }

    fn recover_orphaned_at(&mut self, adb_addr: SocketAddr) -> io::Result<()> {
        use crate::reservation::{validate_recovery, OriginalIdentity, RecoveryEvidence};
        let owner = self.owner()?;
        let original = match owner.is_alive() {
            Ok(true) => OriginalIdentity::Running,
            Ok(false) => OriginalIdentity::Gone,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => OriginalIdentity::Legacy,
            Err(_) => OriginalIdentity::Unverifiable,
        };
        let console_owner = crate::platform::console_owner_pid(self.pair.record.port)?;
        let adb_owner = crate::platform::console_owner_pid(self.pair.record.port + 1)?;
        let adb_transport_absent = crate::adb::track::devices(adb_addr)
            .map(|devices| {
                !devices
                    .iter()
                    .any(|device| device.serial == self.pair.record.serial)
            })
            .map_err(|error| invalid(&format!("ADB transport evidence unavailable: {error}")))?;
        let helper_pids =
            crate::platform::shutdown_helper_pids(owner.pid(), std::time::Instant::now())?;
        let console_guard = TcpListener::bind(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            self.pair.record.port,
        ))
        .map_err(|error| invalid(&format!("console port is not free: {error}")))?;
        let adb_guard = TcpListener::bind(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            self.pair.record.port + 1,
        ))
        .map_err(|error| invalid(&format!("ADB port is not free: {error}")))?;
        let evidence = RecoveryEvidence {
            original,
            console_owner,
            adb_owner,
            adb_transport_absent,
            helper_pids,
            ports_free: true,
            ambiguous: false,
        };
        validate_recovery(&evidence).map_err(invalid)?;
        self.pair.check_binding(&self.namespace)?;
        let mut next = self.pair.record.clone();
        next.state = State::Retired;
        let result = self.pair.persist(&self.namespace, next);
        drop(adb_guard);
        drop(console_guard);
        result
    }
}

/// None when the pair is not provably this launch's; stop then proceeds without retiring.
pub(crate) fn open_retirement_authority(
    port: u16,
    serial: &str,
    avd_name: &str,
    owner_pid: u32,
) -> io::Result<Option<Retirement>> {
    let root = native_namespace_path()?;
    if fs::symlink_metadata(&root).is_err() {
        return Ok(None);
    }
    let result = Namespace::open(&root)
        .and_then(|namespace| namespace.open_for_retirement(port, serial, avd_name, owner_pid));
    match result {
        Err(error) if Unavailable::of(&error) != Some(Unavailable::LockHeld) => {
            // Stopping must not depend on the namespace; the pair just stays unavailable.
            eprintln!("note: emulator-{port} reservation will not be retired: {error}");
            Ok(None)
        }
        Err(_) => Ok(None),
        authority => authority,
    }
}

#[allow(dead_code)]
pub(crate) fn open_orphan_recovery(port: u16, expected: &Record) -> io::Result<Retirement> {
    Namespace::open(&native_namespace_path()?)?.open_orphan_recovery(port, expected)
}

#[cfg(test)]
#[path = "acquisition_macos_tests.rs"]
mod tests;
