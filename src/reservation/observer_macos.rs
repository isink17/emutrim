use super::ReservationInfo;
use crate::reservation_schema::{
    Record, CONSOLE_PORT_COUNT, FIRST_CONSOLE_PORT, LAST_CONSOLE_PORT,
};
use serde::Deserialize;
use std::ffi::{c_char, c_int, c_void, CStr, OsStr};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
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

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn uid() -> io::Result<u32> {
    let effective = unsafe { geteuid() };
    if effective != unsafe { getuid() } {
        return Err(invalid("reservation identity changes are unsupported"));
    }
    Ok(effective)
}

fn native_namespace_path() -> io::Result<PathBuf> {
    let uid = uid()?;
    for size in [16384, 65536, 262144, 1048576] {
        let mut buffer = vec![0u8; size];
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
        return if error.raw_os_error() == Some(2) {
            Ok(())
        } else {
            Err(error)
        };
    }
    let result = (|| {
        let mut selector = 0;
        loop {
            let mut entry = std::ptr::null_mut();
            if unsafe { acl_get_entry(acl, selector, &mut entry) } != 0 {
                let error = io::Error::last_os_error();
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
            selector = -1;
        }
    })();
    unsafe { acl_free(acl) };
    result
}

fn open_no_follow(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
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
        let file = open_no_follow(ancestor)?;
        if identity(&file.metadata()?) != identity(&metadata) {
            return Err(invalid("reservation ancestor changed during open"));
        }
        no_acl(&file)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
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

// Darwin assigns st_dev at mount time, so a persisted device number goes stale across reboots.
fn registered(persisted: Inode, device: u64) -> Inode {
    Inode {
        device,
        inode: persisted.inode,
    }
}

fn private_file(path: &Path) -> io::Result<File> {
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
    let file = open_no_follow(path)?;
    if identity(&file.metadata()?) != identity(&before) {
        return Err(invalid("reservation file replaced during open"));
    }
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    root: Inode,
    pairs: Vec<Inode>,
}

pub(crate) fn inspect() -> io::Result<Vec<ReservationInfo>> {
    inspect_at(&native_namespace_path()?)
}

pub(crate) fn inspect_at(root: &Path) -> io::Result<Vec<ReservationInfo>> {
    if !root.is_absolute()
        || root
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(invalid("reservation path must be absolute and normalized"));
    }
    validate_ancestors(
        root.parent()
            .ok_or_else(|| invalid("namespace has no parent"))?,
    )?;
    let metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if !metadata.is_dir() || metadata.uid() != uid()? || metadata.mode() & 0o7777 != 0o700 {
        return Err(invalid("unsafe reservation namespace"));
    }
    no_acl(&open_no_follow(root)?)?;
    let mut manifest_file = private_file(&root.join("manifest.json")).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            invalid("incomplete or malformed namespace manifest")
        } else {
            error
        }
    })?;
    let manifest: Manifest = serde_json::from_slice(&bounded_read(&mut manifest_file, 16 * 1024)?)
        .map_err(|_| invalid("incomplete or malformed namespace manifest"))?;
    let parent = fs::symlink_metadata(root.parent().unwrap())?;
    if parent.dev() != metadata.dev() {
        return Err(invalid("reservation namespace is on a different volume"));
    }
    let device = metadata.dev();
    if manifest.schema_version != 1
        || registered(manifest.root, device) != identity(&metadata)
        || manifest.pairs.len() != CONSOLE_PORT_COUNT
    {
        return Err(invalid("namespace manifest identity mismatch"));
    }
    let manifest_inode = identity(&manifest_file.metadata()?);
    let mut inventory = Vec::with_capacity(CONSOLE_PORT_COUNT);
    for port in (FIRST_CONSOLE_PORT..=LAST_CONSOLE_PORT).step_by(2) {
        let path = root.join(format!("{port}.lock"));
        let result = (|| {
            let mut file = private_file(&path)?;
            let expected = registered(
                manifest.pairs[usize::from((port - FIRST_CONSOLE_PORT) / 2)],
                device,
            );
            if identity(&file.metadata()?) != expected {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "registered lock inode changed",
                ));
            }
            let record = Record::parse(&bounded_read(&mut file, 16 * 1024)?, port)?;
            Ok((Some(record), None, None))
        })();
        let (record, locked, reason) = match result {
            Ok(value) => value,
            Err(error) => {
                if error.to_string() == "registered lock inode changed" {
                    return Err(error);
                }
                let state = if error.kind() == io::ErrorKind::InvalidData {
                    "invalid"
                } else {
                    "inaccessible"
                };
                (None, None, Some(format!("{state}: {error}")))
            }
        };
        inventory.push(ReservationInfo {
            port,
            adb_port: port + 1,
            record,
            locked,
            reason,
        });
    }
    validate_ancestors(root.parent().unwrap())?;
    let final_root = fs::symlink_metadata(root)?;
    if identity(&final_root) != registered(manifest.root, device) || !final_root.is_dir() {
        return Err(invalid("reservation namespace changed"));
    }
    let mut final_manifest = private_file(&root.join("manifest.json"))?;
    if identity(&final_manifest.metadata()?) != manifest_inode
        || serde_json::from_slice::<Manifest>(&bounded_read(&mut final_manifest, 16 * 1024)?)
            .ok()
            .as_ref()
            != Some(&manifest)
    {
        return Err(invalid("reservation manifest changed"));
    }
    Ok(inventory)
}
