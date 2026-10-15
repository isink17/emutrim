use crate::reservation_schema::{
    valid_port, AvdIdentity, Record, State, WindowsJobIdentity, CONSOLE_PORT_COUNT,
    FIRST_CONSOLE_PORT, LAST_CONSOLE_PORT,
};
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::ptr;

type Handle = *mut c_void;
type Sid = *mut c_void;

const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_IMPERSONATE: u32 = 0x0004;
const TOKEN_USER: u32 = 1;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;
const FILE_SHARE_DELETE: u32 = 4;
const OPEN_EXISTING: u32 = 3;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const SE_DACL_PROTECTED: u16 = 0x1000;
const OWNER_SECURITY_INFORMATION: u32 = 0x0000_0001;
const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
const SE_FILE_OBJECT: u32 = 1;
const ACL_SIZE_INFORMATION: u32 = 2;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const OBJECT_INHERIT_ACE: u8 = 0x01;
const CONTAINER_INHERIT_ACE: u8 = 0x02;
const GENERIC_ACCESS_MASK: u32 = 0xF000_0000;
const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
const LOCKFILE_FAIL_IMMEDIATELY: u32 = 1;
const LOCKFILE_EXCLUSIVE_LOCK: u32 = 2;
const RESERVATION_LOCK_OFFSET: u32 = 16 * 1024;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
const FOLDERID_LOCAL_APP_DATA: Guid = Guid {
    data1: 0xF1B32785,
    data2: 0x6FBA,
    data3: 0x4FCF,
    data4: [0x9D, 0x55, 0x7B, 0x8E, 0x7F, 0x15, 0x70, 0x91],
};

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptOpenAlgorithmProvider(
        algorithm: *mut Handle,
        algorithm_id: *const u16,
        implementation: *const u16,
        flags: u32,
    ) -> i32;
    fn BCryptGetProperty(
        object: Handle,
        property: *const u16,
        output: *mut u8,
        output_len: u32,
        result_len: *mut u32,
        flags: u32,
    ) -> i32;
    fn BCryptCreateHash(
        algorithm: Handle,
        hash: *mut Handle,
        object: *mut u8,
        object_len: u32,
        secret: *mut u8,
        secret_len: u32,
        flags: u32,
    ) -> i32;
    fn BCryptHashData(hash: Handle, input: *mut u8, input_len: u32, flags: u32) -> i32;
    fn BCryptFinishHash(hash: Handle, output: *mut u8, output_len: u32, flags: u32) -> i32;
    fn BCryptDestroyHash(hash: Handle) -> i32;
    fn BCryptCloseAlgorithmProvider(algorithm: Handle, flags: u32) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct SidAndAttributes {
    sid: Sid,
    attributes: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct FileId {
    volume: u64,
    id: [u8; 16],
}

#[repr(C)]
struct FileIdInfo {
    volume: u64,
    id: [u8; 16],
}

#[repr(C)]
union OverlappedOffset {
    parts: OffsetParts,
    position: u64,
    pointer: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OffsetParts {
    low: u32,
    high: u32,
}

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: OverlappedOffset,
    event: Handle,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn GetTokenInformation(
        token: Handle,
        class: u32,
        info: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
    fn IsValidSid(sid: Sid) -> i32;
    fn GetLengthSid(sid: Sid) -> u32;
    fn LockFileEx(
        file: Handle,
        flags: u32,
        reserved: u32,
        low: u32,
        high: u32,
        overlapped: *mut Overlapped,
    ) -> i32;
    fn UnlockFileEx(
        file: Handle,
        reserved: u32,
        low: u32,
        high: u32,
        overlapped: *mut Overlapped,
    ) -> i32;
    fn GetSecurityInfo(
        object: Handle,
        object_type: u32,
        security_info: u32,
        owner: *mut Sid,
        group: *mut Sid,
        dacl: *mut *mut c_void,
        sacl: *mut *mut c_void,
        descriptor: *mut *mut c_void,
    ) -> u32;
    fn EqualSid(first: Sid, second: Sid) -> i32;
    fn GetAclInformation(acl: *mut c_void, info: *mut c_void, size: u32, class: u32) -> i32;
    fn GetSecurityDescriptorControl(
        descriptor: *mut c_void,
        control: *mut u16,
        revision: *mut u32,
    ) -> i32;
    fn InitializeSecurityDescriptor(descriptor: *mut c_void, revision: u32) -> i32;
    fn SetSecurityDescriptorDacl(
        descriptor: *mut c_void,
        present: i32,
        dacl: *mut c_void,
        defaulted: i32,
    ) -> i32;
    fn SetSecurityDescriptorControl(descriptor: *mut c_void, control: u16, set: u16) -> i32;
    fn GetAce(acl: *mut c_void, index: u32, ace: *mut *mut c_void) -> i32;
    fn LocalFree(memory: Handle) -> Handle;
}

#[repr(C)]
struct AclSizeInformation {
    ace_count: u32,
    bytes_in_use: u32,
    bytes_free: u32,
}

#[repr(C)]
struct FileAttributeTagInfo {
    attributes: u32,
    tag: u32,
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHGetKnownFolderPath(
        folder: *const Guid,
        flags: u32,
        token: Handle,
        path: *mut *mut u16,
    ) -> i32;
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(memory: *mut c_void);
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> Handle;
    fn CloseHandle(handle: Handle) -> i32;
    fn GetLastError() -> u32;
    fn GetFileInformationByHandleEx(file: Handle, class: u32, info: *mut c_void, size: u32) -> i32;
    fn GetFileType(file: Handle) -> u32;
    fn GetFileAttributesW(path: *const u16) -> u32;
    fn CreateFileW(
        path: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        creation: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    fn CreateDirectoryW(path: *const u16, security: *mut SecurityAttributes) -> i32;
}

#[repr(C)]
struct SecurityAttributes {
    length: u32,
    descriptor: *mut c_void,
    inherit_handle: i32,
}

#[repr(C)]
struct AbsoluteSecurityDescriptor {
    revision: u8,
    sbz1: u8,
    control: u16,
    owner: Sid,
    group: Sid,
    sacl: *mut c_void,
    dacl: *mut c_void,
}

struct PrivateSecurity {
    acl: Vec<u64>,
    descriptor: AbsoluteSecurityDescriptor,
    attributes: SecurityAttributes,
}

impl PrivateSecurity {
    fn new(user: &NativeUser, directory: bool) -> io::Result<Self> {
        const ACL_REVISION: u8 = 2;
        #[repr(C)]
        struct AceHeader {
            kind: u8,
            flags: u8,
            size: u16,
        }
        #[repr(C)]
        struct AllowedAce {
            header: AceHeader,
            mask: u32,
            sid_start: u32,
        }
        #[repr(C)]
        struct AclHeader {
            revision: u8,
            sbz1: u8,
            size: u16,
            ace_count: u16,
            sbz2: u16,
        }
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn InitializeAcl(acl: *mut c_void, length: u32, revision: u32) -> i32;
            fn AddAccessAllowedAceEx(
                acl: *mut c_void,
                revision: u32,
                flags: u32,
                access: u32,
                sid: Sid,
            ) -> i32;
        }
        let ace_size = size_of::<AllowedAce>() - size_of::<u32>() + user.sid.len();
        let acl_size = size_of::<AclHeader>() + ace_size;
        if acl_size > u16::MAX as usize {
            return Err(invalid("user SID ACL is too large"));
        }
        let mut acl = vec![0u64; acl_size.div_ceil(size_of::<u64>())];
        let acl_ptr = acl.as_mut_ptr().cast::<c_void>();
        if unsafe { InitializeAcl(acl_ptr, acl_size as u32, ACL_REVISION as u32) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let flags = if directory {
            (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) as u32
        } else {
            0
        };
        if unsafe {
            AddAccessAllowedAceEx(
                acl_ptr,
                ACL_REVISION as u32,
                flags,
                FILE_ALL_ACCESS,
                user.sid.as_ptr().cast_mut().cast(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut descriptor = AbsoluteSecurityDescriptor {
            revision: 0,
            sbz1: 0,
            control: 0,
            owner: ptr::null_mut(),
            group: ptr::null_mut(),
            sacl: ptr::null_mut(),
            dacl: ptr::null_mut(),
        };
        if unsafe {
            InitializeSecurityDescriptor(
                (&mut descriptor as *mut AbsoluteSecurityDescriptor).cast(),
                1,
            )
        } == 0
            || unsafe {
                SetSecurityDescriptorDacl(
                    (&mut descriptor as *mut AbsoluteSecurityDescriptor).cast(),
                    1,
                    acl_ptr,
                    0,
                )
            } == 0
            || unsafe {
                SetSecurityDescriptorControl(
                    (&mut descriptor as *mut AbsoluteSecurityDescriptor).cast(),
                    SE_DACL_PROTECTED,
                    SE_DACL_PROTECTED,
                )
            } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SecurityAttributes {
            length: size_of::<SecurityAttributes>() as u32,
            descriptor: (&mut descriptor as *mut AbsoluteSecurityDescriptor).cast(),
            inherit_handle: 0,
        };
        // Keep the descriptor's DACL allocation alive with this value. Moving the struct
        // does not move either heap allocation, and callers create synchronously.
        Ok(Self {
            acl,
            descriptor,
            attributes,
        })
    }

    fn attributes(&mut self) -> *mut SecurityAttributes {
        self.attributes.descriptor =
            (&mut self.descriptor as *mut AbsoluteSecurityDescriptor).cast();
        self.descriptor.dacl = self.acl.as_mut_ptr().cast();
        &mut self.attributes
    }
}

fn create_private_directory(path: &Path, user: &NativeUser) -> io::Result<bool> {
    let mut security = PrivateSecurity::new(user, true)?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { CreateDirectoryW(wide.as_ptr(), security.attributes()) } != 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(183) {
        Ok(false)
    } else {
        Err(error)
    }
}

fn create_private_file(path: &Path, access: u32, user: &NativeUser) -> io::Result<File> {
    let mut security = PrivateSecurity::new(user, false)?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            security.attributes().cast(),
            1,    // CREATE_NEW
            0x80, // FILE_ATTRIBUTE_NORMAL
            ptr::null_mut(),
        )
    };
    if handle == -1isize as Handle {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle.cast()) })
}

fn os_error(code: u32) -> io::Error {
    io::Error::from_raw_os_error(code as i32)
}

struct OwnedHandle(Handle);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Current token's binary user SID; it is never derived from process environment.
pub(crate) struct NativeUser {
    sid: Vec<u8>,
}

impl NativeUser {
    pub(crate) fn current() -> io::Result<Self> {
        let mut token = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle(token);
        let mut needed = 0;
        let status =
            unsafe { GetTokenInformation(token.0, TOKEN_USER, ptr::null_mut(), 0, &mut needed) };
        if status != 0
            || unsafe { GetLastError() } != 122
            || needed < size_of::<SidAndAttributes>() as u32
        {
            return Err(io::Error::last_os_error());
        }
        let capacity = needed as usize;
        let mut buffer = vec![0u64; capacity.div_ceil(size_of::<u64>())];
        if unsafe {
            GetTokenInformation(
                token.0,
                TOKEN_USER,
                buffer.as_mut_ptr().cast(),
                capacity as u32,
                &mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if needed as usize > capacity {
            return Err(invalid(
                "TOKEN_USER returned length exceeds supplied buffer",
            ));
        }
        let bytes =
            unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), needed as usize) };
        let token_user = unsafe { &*(bytes.as_ptr().cast::<SidAndAttributes>()) };
        let sid = token_user.sid as usize;
        let start = bytes.as_ptr() as usize;
        let end = start
            .checked_add(bytes.len())
            .ok_or_else(|| invalid("token buffer overflow"))?;
        if token_user.sid.is_null()
            || sid < start
            || sid >= end
            || unsafe { IsValidSid(token_user.sid) } == 0
        {
            return Err(invalid("process token has invalid user SID"));
        }
        let length = unsafe { GetLengthSid(token_user.sid) } as usize;
        if length == 0 || sid.checked_add(length).is_none_or(|sid_end| sid_end > end) {
            return Err(invalid(
                "process token user SID is outside TOKEN_USER buffer",
            ));
        }
        let offset = sid - start;
        Ok(Self {
            sid: bytes[offset..offset + length].to_vec(),
        })
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn context(error: io::Error, stage: &str) -> io::Error {
    io::Error::new(error.kind(), format!("{stage}: {error}"))
}

fn sha256_hex(bytes: &[u8]) -> io::Result<String> {
    let mut algorithm = ptr::null_mut();
    let algorithm_name: Vec<u16> = "SHA256\0".encode_utf16().collect();
    let status = unsafe {
        BCryptOpenAlgorithmProvider(&mut algorithm, algorithm_name.as_ptr(), ptr::null(), 0)
    };
    if status < 0 {
        return Err(io::Error::other(format!(
            "BCryptOpenAlgorithmProvider(SHA256) failed ({status:#010x})"
        )));
    }
    let result = (|| {
        let object_length_name: Vec<u16> = "ObjectLength\0".encode_utf16().collect();
        let mut object_length = 0u32;
        let mut result_length = 0u32;
        let status = unsafe {
            BCryptGetProperty(
                algorithm,
                object_length_name.as_ptr(),
                (&mut object_length as *mut u32).cast(),
                std::mem::size_of::<u32>() as u32,
                &mut result_length,
                0,
            )
        };
        if status < 0 || result_length != std::mem::size_of::<u32>() as u32 || object_length == 0 {
            return Err(io::Error::other(format!(
                "BCryptGetProperty(ObjectLength) failed ({status:#010x})"
            )));
        }
        let mut object = vec![0u8; object_length as usize];
        let mut hash = ptr::null_mut();
        let status = unsafe {
            BCryptCreateHash(
                algorithm,
                &mut hash,
                object.as_mut_ptr(),
                object_length,
                ptr::null_mut(),
                0,
                0,
            )
        };
        if status < 0 {
            return Err(io::Error::other(format!(
                "BCryptCreateHash(SHA256) failed ({status:#010x})"
            )));
        }
        let digest_result = (|| {
            if bytes.len() > u32::MAX as usize {
                return Err(invalid("reservation record exceeds SHA256 input limit"));
            }
            if !bytes.is_empty() {
                let status = unsafe {
                    BCryptHashData(hash, bytes.as_ptr().cast_mut(), bytes.len() as u32, 0)
                };
                if status < 0 {
                    return Err(io::Error::other(format!(
                        "BCryptHashData(SHA256) failed ({status:#010x})"
                    )));
                }
            }
            let mut digest = [0u8; 32];
            let status = unsafe { BCryptFinishHash(hash, digest.as_mut_ptr(), 32, 0) };
            if status < 0 {
                return Err(io::Error::other(format!(
                    "BCryptFinishHash(SHA256) failed ({status:#010x})"
                )));
            }
            Ok(digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>())
        })();
        unsafe { BCryptDestroyHash(hash) };
        digest_result
    })();
    unsafe { BCryptCloseAlgorithmProvider(algorithm, 0) };
    result
}

pub(crate) fn native_namespace_path() -> io::Result<PathBuf> {
    let _user = NativeUser::current()?;
    let mut token = ptr::null_mut();
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_IMPERSONATE,
            &mut token,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedHandle(token);
    let mut path = ptr::null_mut();
    let status = unsafe { SHGetKnownFolderPath(&FOLDERID_LOCAL_APP_DATA, 0, token.0, &mut path) };
    if status < 0 || path.is_null() {
        return Err(os_error(status as u32));
    }
    let local = unsafe {
        let mut length = 0;
        while *path.add(length) != 0 {
            length += 1;
        }
        let value = PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(
            path, length,
        )));
        CoTaskMemFree(path.cast());
        value
    };
    if !local.is_absolute() {
        return Err(invalid("Local AppData known folder is not absolute"));
    }
    Ok(local.join("EmuTrim").join("reservations-v1"))
}

fn file_id(file: &File) -> io::Result<FileId> {
    let mut info = FileIdInfo {
        volume: 0,
        id: [0; 16],
    };
    // FILE_ID_INFO = 18; Windows 8+ supports this handle-based identity.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            18,
            (&mut info as *mut FileIdInfo).cast(),
            size_of::<FileIdInfo>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(FileId {
        volume: info.volume,
        id: info.id,
    })
}

fn no_reparse(path: &Path) -> io::Result<()> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return Err(io::Error::last_os_error());
    }
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid("reservation authority cannot be a reparse point"));
    }
    Ok(())
}

fn open_directory(path: &Path, write: bool) -> io::Result<File> {
    no_reparse(path)?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | if write { GENERIC_WRITE | WRITE_DAC } else { 0 },
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == -1isize as Handle {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_handle(handle.cast()) };
    if unsafe { GetFileType(file.as_raw_handle().cast()) } != 1 {
        return Err(invalid("reservation directory is not a disk file"));
    }
    let mut attributes = FileAttributeTagInfo {
        attributes: 0,
        tag: 0,
    };
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            9,
            (&mut attributes as *mut FileAttributeTagInfo).cast(),
            size_of::<FileAttributeTagInfo>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if attributes.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || attributes.attributes & 0x10 == 0
    {
        return Err(invalid(
            "reservation directory is reparse-backed or is not a directory",
        ));
    }
    Ok(file)
}

fn private_file(path: &Path, write: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(write)
        .access_mode(GENERIC_READ | if write { GENERIC_WRITE | WRITE_DAC } else { 0 })
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("reservation object is not a file"));
    }
    let mut attributes = FileAttributeTagInfo {
        attributes: 0,
        tag: 0,
    };
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            9,
            (&mut attributes as *mut FileAttributeTagInfo).cast(),
            size_of::<FileAttributeTagInfo>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if attributes.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || attributes.attributes & 0x10 != 0
    {
        return Err(invalid(
            "reservation file is reparse-backed or is a directory",
        ));
    }
    Ok(file)
}

fn reservation_file(path: &Path) -> io::Result<File> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == -1isize as Handle {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_handle(handle.cast()) };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("reservation object is not a file"));
    }
    let mut attributes = FileAttributeTagInfo {
        attributes: 0,
        tag: 0,
    };
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            9,
            (&mut attributes as *mut FileAttributeTagInfo).cast(),
            size_of::<FileAttributeTagInfo>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if attributes.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid("reservation file is reparse-backed"));
    }
    Ok(file)
}

fn security_invariant(file: &File, current: &NativeUser) -> io::Result<()> {
    // Protected DACL allows only the current token SID. Owner may also be the
    // Administrators group when the process token creates objects elevated.
    let mut object_attributes = FileAttributeTagInfo {
        attributes: 0,
        tag: 0,
    };
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            9,
            (&mut object_attributes as *mut FileAttributeTagInfo).cast(),
            size_of::<FileAttributeTagInfo>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let is_directory = object_attributes.attributes & 0x10 != 0;
    let mut owner = ptr::null_mut();
    let mut dacl = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    let error = unsafe {
        GetSecurityInfo(
            file.as_raw_handle().cast(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if error != 0 {
        return Err(os_error(error));
    }
    let result = (|| {
        if owner.is_null() || unsafe { IsValidSid(owner) } == 0 {
            return Err(invalid("reservation object has invalid owner SID"));
        }
        let owner_len = unsafe { GetLengthSid(owner) } as usize;
        const BUILTIN_ADMINS_SID: [u8; 16] = [1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 0x20, 2, 0, 0];
        let owner_is_user = owner_len == current.sid.len()
            && unsafe { EqualSid(owner, current.sid.as_ptr().cast_mut().cast()) } != 0;
        let owner_is_builtin_admin = owner_len == BUILTIN_ADMINS_SID.len()
            && unsafe { std::slice::from_raw_parts(owner.cast::<u8>(), owner_len) }
                == BUILTIN_ADMINS_SID;
        // Elevated Windows processes can create files with BUILTIN\\Administrators
        // as owner. That privileged machine principal is trusted; the protected DACL
        // still grants mutation only to the token user below.
        if !owner_is_user && !owner_is_builtin_admin {
            return Err(invalid(
                "reservation object owner is neither current user nor BUILTIN\\Administrators",
            ));
        }
        if dacl.is_null() {
            return Err(invalid("null reservation DACL"));
        }
        let mut control = 0u16;
        let mut revision = 0u32;
        if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if control & SE_DACL_PROTECTED == 0 {
            return Err(invalid(&format!(
                "reservation DACL is not protected from inheritance (control={control:#06x})"
            )));
        }
        let mut info = AclSizeInformation {
            ace_count: 0,
            bytes_in_use: 0,
            bytes_free: 0,
        };
        if unsafe {
            GetAclInformation(
                dacl,
                (&mut info as *mut AclSizeInformation).cast(),
                size_of::<AclSizeInformation>() as u32,
                ACL_SIZE_INFORMATION,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if info.ace_count != 1 {
            return Err(invalid("reservation DACL must contain exactly one ACE"));
        }
        for index in 0..info.ace_count {
            let mut ace = ptr::null_mut();
            if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // ACE_HEADER is { BYTE AceType, BYTE AceFlags, WORD AceSize }.
            let kind = unsafe { *ace.cast::<u8>() };
            if kind != ACCESS_ALLOWED_ACE_TYPE {
                return Err(invalid("reservation DACL contains unsupported ACE type"));
            }
            // Both supported ACE forms carry a mask then SID after the four-byte header.
            let bytes = ace.cast::<u8>();
            let flags = unsafe { *bytes.add(1) };
            let ace_size = unsafe { *bytes.add(2).cast::<u16>() } as usize;
            if ace_size < 8 + 8 || ace_size > info.bytes_in_use as usize {
                return Err(invalid("malformed reservation ACE size"));
            }
            // Generic or inherited grants are not accepted; only an explicit owner grant is supported.
            let mask = unsafe { *bytes.add(4).cast::<u32>() };
            let expected_flags = if is_directory {
                OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
            } else {
                0
            };
            if flags != expected_flags || mask & GENERIC_ACCESS_MASK != 0 {
                return Err(invalid(&format!(
                        "unsupported reservation allow ACE flags={flags:#04x} mask={mask:#010x} directory={is_directory}"
                    )));
            }
            let sid_ptr = unsafe { bytes.add(8).cast::<c_void>() };
            let sid_len = if unsafe { IsValidSid(sid_ptr) } != 0 {
                (unsafe { GetLengthSid(sid_ptr) }) as usize
            } else {
                0
            };
            if sid_len == 0
                || sid_len != ace_size - 8
                || unsafe { EqualSid(current.sid.as_ptr().cast_mut().cast(), sid_ptr) } == 0
            {
                return Err(invalid("reservation DACL grants another local principal"));
            }
            if mask & FILE_ALL_ACCESS != FILE_ALL_ACCESS {
                return Err(invalid("reservation owner ACE lacks required access"));
            }
        }
        Ok(())
    })();
    unsafe {
        if !descriptor.is_null() {
            LocalFree(descriptor);
        }
    }
    result
}

fn local_app_data_parent_invariant(file: &File, current: &NativeUser) -> io::Result<()> {
    let mut owner = ptr::null_mut();
    let mut dacl = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    let error = unsafe {
        GetSecurityInfo(
            file.as_raw_handle().cast(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if error != 0 {
        return Err(os_error(error));
    }
    let result = (|| {
        if owner.is_null() || unsafe { IsValidSid(owner) } == 0 {
            return Err(invalid("LocalAppData has an invalid owner SID"));
        }
        const BUILTIN_ADMINS_SID: [u8; 16] = [1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 0x20, 2, 0, 0];
        let owner_is_user = unsafe { EqualSid(owner, current.sid.as_ptr().cast_mut().cast()) } != 0;
        let owner_is_admins = unsafe { GetLengthSid(owner) } as usize == BUILTIN_ADMINS_SID.len()
            && unsafe { std::slice::from_raw_parts(owner.cast::<u8>(), BUILTIN_ADMINS_SID.len()) }
                == BUILTIN_ADMINS_SID;
        if !owner_is_user && !owner_is_admins {
            return Err(invalid("LocalAppData owner is not a trusted principal"));
        }
        if dacl.is_null() {
            return Err(invalid("LocalAppData has a null DACL"));
        }
        let mut info = AclSizeInformation {
            ace_count: 0,
            bytes_in_use: 0,
            bytes_free: 0,
        };
        if unsafe {
            GetAclInformation(
                dacl,
                (&mut info as *mut AclSizeInformation).cast(),
                size_of::<AclSizeInformation>() as u32,
                ACL_SIZE_INFORMATION,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const GENERIC_ALL: u32 = 0x1000_0000;
        const WRITE_AUTHORITY: u32 = GENERIC_WRITE
            | GENERIC_ALL
            | 0x0000_0002 // FILE_WRITE_DATA / FILE_ADD_FILE
            | 0x0000_0004 // FILE_APPEND_DATA / FILE_ADD_SUBDIRECTORY
            | 0x0000_0010 // FILE_WRITE_EA
            | 0x0000_0040 // FILE_DELETE_CHILD
            | 0x0000_0100 // FILE_WRITE_ATTRIBUTES
            | 0x0001_0000 // DELETE
            | 0x0004_0000 // WRITE_DAC
            | 0x0008_0000; // WRITE_OWNER
        const LOCAL_SYSTEM_SID: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
        for index in 0..info.ace_count {
            let mut ace = ptr::null_mut();
            if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let bytes = ace.cast::<u8>();
            let kind = unsafe { *bytes };
            if kind == ACCESS_DENIED_ACE_TYPE {
                continue;
            }
            if kind != ACCESS_ALLOWED_ACE_TYPE {
                return Err(invalid("unsupported LocalAppData ACE type"));
            }
            let ace_size = unsafe { *bytes.add(2).cast::<u16>() } as usize;
            if ace_size < 16 || ace_size > info.bytes_in_use as usize {
                return Err(invalid("malformed LocalAppData ACE"));
            }
            let mask = unsafe { *bytes.add(4).cast::<u32>() };
            if mask & WRITE_AUTHORITY == 0 {
                continue;
            }
            let sid = unsafe { bytes.add(8).cast::<c_void>() };
            if unsafe { IsValidSid(sid) } == 0 {
                return Err(invalid("invalid LocalAppData write ACE SID"));
            }
            let sid_len = unsafe { GetLengthSid(sid) } as usize;
            if sid_len > ace_size - 8 {
                return Err(invalid("truncated LocalAppData write ACE SID"));
            }
            let sid_bytes = unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), sid_len) };
            let trusted = unsafe { EqualSid(sid, current.sid.as_ptr().cast_mut().cast()) != 0 }
                || sid_bytes == BUILTIN_ADMINS_SID
                || sid_bytes == LOCAL_SYSTEM_SID;
            if !trusted {
                return Err(invalid(
                    "LocalAppData grants write authority to another principal",
                ));
            }
        }
        Ok(())
    })();
    unsafe {
        if !descriptor.is_null() {
            LocalFree(descriptor);
        }
    }
    result
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    root: FileId,
    pairs: Vec<FileId>,
}

pub(crate) fn inspect() -> io::Result<Vec<crate::reservation::ReservationInfo>> {
    let user = NativeUser::current()?;
    let root = native_namespace_path()?;
    let parent = root
        .parent()
        .ok_or_else(|| invalid("reservation namespace has no parent"))?;
    let local_app_data = parent
        .parent()
        .ok_or_else(|| invalid("EmuTrim parent is outside LocalAppData"))?;
    no_reparse(local_app_data)?;
    let app_data = open_directory(local_app_data, false)?;
    local_app_data_parent_invariant(&app_data, &user)?;
    let app_data_id = file_id(&app_data)?;
    let parent_handle = match open_directory(parent, false) {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    security_invariant(&parent_handle, &user)
        .map_err(|error| context(error, "validate EmuTrim parent security"))?;
    let parent_id = file_id(&parent_handle)?;
    let result = inspect_at_with_user(&root, &user)?;
    no_reparse(local_app_data)?;
    let final_app_data = open_directory(local_app_data, false)?;
    if file_id(&final_app_data)? != app_data_id {
        return Err(invalid(
            "LocalAppData changed during reservation inspection",
        ));
    }
    local_app_data_parent_invariant(&final_app_data, &user)?;
    no_reparse(parent)?;
    let final_parent = open_directory(parent, false)?;
    if file_id(&final_parent)? != parent_id {
        return Err(invalid(
            "EmuTrim parent changed during reservation inspection",
        ));
    }
    security_invariant(&final_parent, &user)?;
    Ok(result)
}

#[cfg(test)]
pub(crate) fn inspect_at(root: &Path) -> io::Result<Vec<crate::reservation::ReservationInfo>> {
    let user = NativeUser::current()?;
    inspect_at_with_user(root, &user)
}

fn inspect_at_with_user(
    root: &Path,
    user: &NativeUser,
) -> io::Result<Vec<crate::reservation::ReservationInfo>> {
    if !root.is_absolute()
        || root
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(invalid(
            "reservation namespace path must be absolute and normalized",
        ));
    }
    let metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if !metadata.is_dir() {
        return Err(invalid("reservation namespace is not a directory"));
    }
    no_reparse(root)?;
    let root_handle = open_directory(root, false)?;
    security_invariant(&root_handle, user)?;
    let root_id = file_id(&root_handle)?;
    let mut manifest_file = private_file(&root.join("manifest.json"), false)?;
    security_invariant(&manifest_file, user)?;
    let manifest_id = file_id(&manifest_file)?;
    let manifest: Manifest = serde_json::from_slice(&bounded_read(&mut manifest_file, 64 * 1024)?)
        .map_err(|_| invalid("malformed reservation manifest"))?;
    if manifest.schema_version != 1
        || manifest.root != root_id
        || manifest.pairs.len() != CONSOLE_PORT_COUNT
    {
        return Err(invalid("reservation manifest identity mismatch"));
    }
    let mut expected = Vec::with_capacity(CONSOLE_PORT_COUNT + 1);
    expected.push("manifest.json".to_owned());
    let mut inventory = Vec::with_capacity(CONSOLE_PORT_COUNT);
    for (index, port) in (FIRST_CONSOLE_PORT..=LAST_CONSOLE_PORT)
        .step_by(2)
        .enumerate()
    {
        let name = format!("{port}.lock");
        expected.push(name.clone());
        let mut file = match private_file(&root.join(&name), false) {
            Ok(file) => file,
            Err(error) => {
                inventory.push(observer_error(port, error, false));
                continue;
            }
        };
        if let Err(error) = security_invariant(&file, user) {
            inventory.push(observer_error(port, error, false));
            continue;
        }
        if file_id(&file)? != manifest.pairs[index] {
            return Err(invalid("registered reservation file was replaced"));
        }
        let bytes = match bounded_read(&mut file, 16 * 1024) {
            Ok(bytes) => bytes,
            Err(error) => {
                inventory.push(observer_error(port, error, false));
                continue;
            }
        };
        match Record::parse(&bytes, port) {
            Ok(record) => inventory.push(crate::reservation::ReservationInfo {
                port,
                adb_port: port + 1,
                record: Some(record),
                // LockFileEx has no read-only lock-query API. The observer reads records
                // without acquiring a lock, so lock ownership remains unknown.
                locked: None,
                reason: None,
            }),
            Err(error) => inventory.push(observer_error(port, error, true)),
        }
    }
    expected.sort_unstable();
    let mut actual = fs::read_dir(root)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    actual.sort_unstable();
    if actual != expected {
        return Err(invalid(
            "reservation namespace has an incomplete or unexpected file set",
        ));
    }
    no_reparse(root)?;
    let final_root = open_directory(root, false)?;
    if file_id(&final_root)? != root_id {
        return Err(invalid("reservation root was replaced during inspection"));
    }
    let mut final_manifest = private_file(&root.join("manifest.json"), false)?;
    security_invariant(&final_manifest, user)?;
    if file_id(&final_manifest)? != manifest_id
        || serde_json::from_slice::<Manifest>(&bounded_read(&mut final_manifest, 64 * 1024)?)
            .ok()
            .as_ref()
            != Some(&manifest)
    {
        return Err(invalid("reservation manifest changed during inspection"));
    }
    Ok(inventory)
}

fn observer_error(
    port: u16,
    error: io::Error,
    invalid_record: bool,
) -> crate::reservation::ReservationInfo {
    let prefix = if invalid_record {
        "invalid"
    } else {
        "inaccessible"
    };
    crate::reservation::ReservationInfo {
        port,
        adb_port: port + 1,
        record: None,
        locked: None,
        reason: Some(format!("{prefix}: {error}")),
    }
}

pub(crate) struct Namespace {
    root: PathBuf,
    manifest: Manifest,
    manifest_id: FileId,
    user: NativeUser,
}

impl Namespace {
    pub(crate) fn open(root: &Path) -> io::Result<Self> {
        Self::open_mode(root, true)
    }

    pub(crate) fn open_existing(root: &Path) -> io::Result<Self> {
        Self::open_mode(root, false)
    }

    fn open_mode(root: &Path, initialize: bool) -> io::Result<Self> {
        let user = NativeUser::current().map_err(|error| context(error, "resolve token SID"))?;
        if !root.is_absolute()
            || root
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            return Err(invalid(
                "reservation namespace root must be absolute and normalized",
            ));
        }
        let parent = root
            .parent()
            .ok_or_else(|| invalid("reservation namespace has no parent"))?;
        let production_root = native_namespace_path()
            .map_err(|error| context(error, "resolve LocalAppData"))?
            == root;
        if production_root {
            let local_app_data = parent
                .parent()
                .ok_or_else(|| invalid("EmuTrim parent is outside LocalAppData"))?;
            no_reparse(local_app_data)?;
            let app_data_handle = open_directory(local_app_data, false)
                .map_err(|error| context(error, "open LocalAppData parent"))?;
            local_app_data_parent_invariant(&app_data_handle, &user)
                .map_err(|error| context(error, "validate LocalAppData parent security"))?;
            let app_data_id = file_id(&app_data_handle)?;
            if initialize {
                create_private_directory(parent, &user)
                    .map_err(|error| context(error, "create protected EmuTrim parent"))?;
            }
            no_reparse(local_app_data)?;
            let app_data_after = open_directory(local_app_data, false)?;
            if file_id(&app_data_after)? != app_data_id {
                return Err(invalid("LocalAppData changed during EmuTrim creation"));
            }
            local_app_data_parent_invariant(&app_data_after, &user)
                .map_err(|error| context(error, "revalidate LocalAppData parent security"))?;
            let parent_handle = open_directory(parent, true)
                .map_err(|error| context(error, "open EmuTrim parent"))?;
            security_invariant(&parent_handle, &user)
                .map_err(|error| context(error, "validate EmuTrim parent security"))?;
        }
        no_reparse(parent)?;
        let parent_handle = open_directory(parent, false)?;
        let parent_id = file_id(&parent_handle)?;
        let created = if initialize {
            create_private_directory(root, &user)
                .map_err(|error| context(error, "create protected namespace root"))?
        } else {
            false
        };
        no_reparse(root)?;
        if file_id(&open_directory(parent, false)?)? != parent_id {
            return Err(invalid(
                "reservation namespace parent changed during initialization",
            ));
        }
        let root_handle =
            open_directory(root, true).map_err(|error| context(error, "open namespace root"))?;
        security_invariant(&root_handle, &user)
            .map_err(|error| context(error, "validate namespace root security"))?;
        let root_id = file_id(&root_handle)?;
        let manifest_path = root.join("manifest.json");
        if created {
            let mut pairs = Vec::with_capacity(CONSOLE_PORT_COUNT);
            for port in (FIRST_CONSOLE_PORT..=LAST_CONSOLE_PORT).step_by(2) {
                let path = root.join(format!("{port}.lock"));
                let mut file =
                    create_private_file(&path, GENERIC_READ | GENERIC_WRITE | WRITE_DAC, &user)
                        .map_err(|error| context(error, "create protected reservation file"))?;
                let record = Record {
                    schema_version: 1,
                    port,
                    serial: format!("emulator-{port}"),
                    avd: None,
                    state: State::SafeAbort,
                    windows_job: None,
                };
                let bytes = serde_json::to_vec(&record)?;
                Record::parse(&bytes, port)?;
                file.write_all(&bytes)?;
                file.sync_all()?;
                security_invariant(&file, &user)?;
                pairs.push(file_id(&file)?);
            }
            let manifest = Manifest {
                schema_version: 1,
                root: root_id,
                pairs,
            };
            let bytes = serde_json::to_vec(&manifest)?;
            let mut file = create_private_file(&manifest_path, GENERIC_WRITE | WRITE_DAC, &user)
                .map_err(|error| context(error, "create protected reservation manifest"))?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            security_invariant(&file, &user)?;
        }
        let mut file = private_file(&manifest_path, false)?;
        security_invariant(&file, &user)?;
        let manifest_id = file_id(&file)?;
        let manifest: Manifest = serde_json::from_slice(&bounded_read(&mut file, 64 * 1024)?)
            .map_err(|_| invalid("malformed or incomplete reservation manifest"))?;
        if manifest.schema_version != 1
            || manifest.root != root_id
            || manifest.pairs.len() != CONSOLE_PORT_COUNT
        {
            return Err(invalid("reservation manifest identity mismatch"));
        }
        let namespace = Self {
            root: root.into(),
            manifest,
            manifest_id,
            user,
        };
        namespace.check_namespace()?;
        Ok(namespace)
    }

    fn check_namespace(&self) -> io::Result<()> {
        no_reparse(&self.root)?;
        let root = open_directory(&self.root, false)?;
        security_invariant(&root, &self.user)?;
        if file_id(&root)? != self.manifest.root {
            return Err(invalid("reservation root was replaced"));
        }
        let mut manifest = private_file(&self.root.join("manifest.json"), false)?;
        security_invariant(&manifest, &self.user)?;
        if file_id(&manifest)? != self.manifest_id {
            return Err(invalid("reservation manifest was replaced"));
        }
        let parsed: Manifest = serde_json::from_slice(&bounded_read(&mut manifest, 64 * 1024)?)
            .map_err(|_| invalid("malformed reservation manifest"))?;
        if parsed != self.manifest {
            return Err(invalid("reservation manifest changed"));
        }
        let mut expected = Vec::with_capacity(CONSOLE_PORT_COUNT + 1);
        expected.push("manifest.json".to_owned());
        for (index, port) in (FIRST_CONSOLE_PORT..=LAST_CONSOLE_PORT)
            .step_by(2)
            .enumerate()
        {
            let name = format!("{port}.lock");
            expected.push(name.clone());
            let mut pair = private_file(&self.root.join(name), false)?;
            security_invariant(&pair, &self.user)?;
            if file_id(&pair)? != self.manifest.pairs[index] {
                return Err(invalid("registered reservation file was replaced"));
            }
            Record::parse(&bounded_read(&mut pair, 16 * 1024)?, port)?;
        }
        let mut actual = fs::read_dir(&self.root)?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<io::Result<Vec<_>>>()?;
        expected.sort_unstable();
        actual.sort_unstable();
        if actual != expected {
            return Err(invalid(
                "reservation namespace has an incomplete or unexpected file set",
            ));
        }
        Ok(())
    }

    pub(crate) fn acquire(&self, port: u16, avd: AvdIdentity) -> io::Result<Reservation<'_>> {
        self.acquire_inner(port, avd, None)
    }

    pub(crate) fn acquire_authorized(
        &self,
        port: u16,
        avd: AvdIdentity,
        expected_record_sha256: &str,
    ) -> io::Result<Reservation<'_>> {
        if expected_record_sha256.len() != 64
            || !expected_record_sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid("invalid expected reservation SHA256"));
        }
        self.acquire_inner(port, avd, Some(expected_record_sha256))
    }

    fn acquire_inner(
        &self,
        port: u16,
        avd: AvdIdentity,
        expected_record_sha256: Option<&str>,
    ) -> io::Result<Reservation<'_>> {
        if !valid_port(port) {
            return Err(invalid("invalid reservation port pair"));
        }
        self.check_namespace()?;
        let path = self.root.join(format!("{port}.lock"));
        let mut file =
            reservation_file(&path).map_err(|error| context(error, "open pair lock file"))?;
        security_invariant(&file, &self.user)
            .map_err(|error| context(error, "validate pair lock security"))?;
        let identity = self.manifest.pairs[usize::from((port - FIRST_CONSOLE_PORT) / 2)];
        if file_id(&file)? != identity {
            return Err(invalid("registered reservation file was replaced"));
        }
        let mut overlapped = reservation_overlapped();
        if unsafe {
            LockFileEx(
                file.as_raw_handle().cast(),
                LOCKFILE_FAIL_IMMEDIATELY | LOCKFILE_EXCLUSIVE_LOCK,
                0,
                1,
                0,
                &mut overlapped,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(33) {
                Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "port pair reserved by cooperating process",
                ))
            } else {
                Err(context(error, "LockFileEx pair lock"))
            };
        }
        let previous_bytes = bounded_read(&mut file, 16 * 1024)
            .map_err(|error| context(error, "read pair record after lock"))?;
        if let Some(expected) = expected_record_sha256 {
            if !sha256_hex(&previous_bytes)?.eq_ignore_ascii_case(expected) {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "authorized reservation record SHA256 changed before acquisition",
                ));
            }
        }
        let previous = Record::parse(&previous_bytes, port)?;
        if expected_record_sha256.is_some() {
            match previous.state {
                State::SafeAbort => {
                    if previous.avd.is_some() || previous.windows_job.is_some() {
                        return Err(invalid(
                            "authorized SAFE_ABORT record has inconsistent initial metadata",
                        ));
                    }
                }
                State::Retired => {
                    if previous.avd.as_ref() != Some(&avd) {
                        return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "authorized acquisition requires the same RETIRED AVD identity",
                        ));
                    }
                    let prior_job = previous
                        .windows_job
                        .as_ref()
                        .filter(|job| {
                            job.process_id.is_some() && job.process_creation_ticks.is_some()
                        })
                        .ok_or_else(|| {
                            invalid("authorized RETIRED record has no complete prior Job identity")
                        })?;
                    match crate::platform::observe_prior_process(
                        prior_job.process_id.unwrap(),
                        prior_job.process_creation_ticks.unwrap(),
                    )? {
                        crate::platform::PriorProcessState::Running => {
                            return Err(io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "authorized prior Job owner process is still running",
                            ));
                        }
                        crate::platform::PriorProcessState::Absent
                        | crate::platform::PriorProcessState::Reused
                        | crate::platform::PriorProcessState::Exited => {}
                    }
                    match crate::platform::PersistentJob::open_existing(&prior_job.generation) {
                        Ok(job) if job.active_process_count()? == 0 => {}
                        Ok(_) => {
                            return Err(io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "authorized prior Job is still active",
                            ));
                        }
                        Err(error) if error.raw_os_error() == Some(2) => {}
                        Err(error) => return Err(context(error, "verify authorized prior Job")),
                    }
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "authorized acquisition requires SAFE_ABORT or RETIRED",
                    ));
                }
            }
        }
        let mut reservation = Reservation {
            namespace: self,
            file,
            path,
            identity,
            overlapped,
            record: previous,
        };
        match reservation.record.state {
            State::SafeAbort | State::Reserved | State::SocketsConfirmed | State::Retired => {}
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "post-intent port pair remains unavailable",
                ))
            }
        }
        reservation.record.avd = Some(avd);
        reservation.record.windows_job = None;
        reservation.persist(State::Reserved)?;
        Ok(reservation)
    }

    pub(crate) fn open_verified_active_for_retirement(
        self,
        port: u16,
    ) -> io::Result<RetirementReservation> {
        if !valid_port(port) {
            return Err(invalid("invalid reservation port pair"));
        }
        self.check_namespace()?;
        let path = self.root.join(format!("{port}.lock"));
        let mut file = reservation_file(&path)?;
        security_invariant(&file, &self.user)?;
        let identity = self.manifest.pairs[usize::from((port - FIRST_CONSOLE_PORT) / 2)];
        if file_id(&file)? != identity {
            return Err(invalid("registered reservation file was replaced"));
        }
        let mut overlapped = reservation_overlapped();
        if unsafe {
            LockFileEx(
                file.as_raw_handle().cast(),
                LOCKFILE_FAIL_IMMEDIATELY | LOCKFILE_EXCLUSIVE_LOCK,
                0,
                1,
                0,
                &mut overlapped,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            return Err(if error.raw_os_error() == Some(33) {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "port pair reserved by cooperating process",
                )
            } else {
                context(error, "LockFileEx retirement pair lock")
            });
        }
        let record = Record::parse(&bounded_read(&mut file, 16 * 1024)?, port)?;
        if record.state != State::VerifiedActive
            || record.avd.is_none()
            || record.windows_job.is_none()
        {
            unsafe { UnlockFileEx(file.as_raw_handle().cast(), 0, 1, 0, &mut overlapped) };
            return Err(invalid(
                "retirement requires a complete VERIFIED_ACTIVE record",
            ));
        }
        Ok(RetirementReservation {
            namespace: self,
            file,
            path,
            identity,
            overlapped,
            record,
        })
    }
}

fn reservation_overlapped() -> Overlapped {
    Overlapped {
        internal: 0,
        internal_high: 0,
        offset: OverlappedOffset {
            parts: OffsetParts {
                low: RESERVATION_LOCK_OFFSET,
                high: 0,
            },
        },
        event: ptr::null_mut(),
    }
}

pub(crate) struct Reservation<'a> {
    namespace: &'a Namespace,
    file: File,
    path: PathBuf,
    identity: FileId,
    overlapped: Overlapped,
    record: Record,
}

impl Reservation<'_> {
    fn check_binding(&self) -> io::Result<()> {
        self.namespace.check_namespace()?;
        let path = private_file(&self.path, false)?;
        if file_id(&path)? != self.identity || file_id(&self.file)? != self.identity {
            return Err(invalid("reservation file binding changed"));
        }
        Ok(())
    }
    fn persist(&mut self, state: State) -> io::Result<()> {
        self.check_binding()?;
        let mut next = self.record.clone();
        next.state = state;
        let bytes = serde_json::to_vec(&next)?;
        Record::parse(&bytes, next.port)?;
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&bytes)?;
        self.file.sync_all()?;
        if Record::parse(&bounded_read(&mut self.file, 16 * 1024)?, next.port)? != next {
            return Err(invalid("reservation record read-back mismatch"));
        }
        self.check_binding()?;
        self.record = next;
        Ok(())
    }
    pub(crate) fn confirm_sockets(&mut self) -> io::Result<()> {
        if self.record.state != State::Reserved {
            return Err(invalid("socket probe requires RESERVED"));
        }
        self.check_binding()?;
        let port = self.record.port;
        let _console = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))?;
        let _adb = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port + 1))?;
        self.persist(State::SocketsConfirmed)
    }
    #[cfg(test)]
    pub(crate) fn launch_intent(&mut self) -> io::Result<()> {
        if self.record.state != State::SocketsConfirmed {
            return Err(invalid("launch intent requires SOCKETS_CONFIRMED"));
        }
        self.persist(State::LaunchIntent)
    }
    pub(crate) fn launch_intent_for_job(&mut self, generation: &str) -> io::Result<()> {
        if self.record.state != State::SocketsConfirmed {
            return Err(invalid("launch intent requires SOCKETS_CONFIRMED"));
        }
        if generation.len() != 32
            || !generation
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(invalid("invalid persistent Job generation"));
        }
        let previous = self.record.windows_job.replace(WindowsJobIdentity {
            generation: generation.to_owned(),
            process_id: None,
            process_creation_ticks: None,
        });
        if let Err(error) = self.persist(State::LaunchIntent) {
            self.record.windows_job = previous;
            return Err(error);
        }
        Ok(())
    }
    #[cfg(all(test, not(windows)))]
    pub(crate) fn spawned_unverified(&mut self) -> io::Result<()> {
        if self.record.state != State::LaunchIntent {
            return Err(invalid("spawn record requires LAUNCH_INTENT"));
        }
        self.persist(State::SpawnedUnverified)
    }
    pub(crate) fn spawned_unverified_with_identity(
        &mut self,
        pid: u32,
        creation_ticks: u64,
    ) -> io::Result<()> {
        if self.record.state != State::LaunchIntent || pid == 0 || creation_ticks == 0 {
            return Err(invalid(
                "spawn record requires launch identity and LAUNCH_INTENT",
            ));
        }
        let Some(identity) = self.record.windows_job.as_mut() else {
            return Err(invalid("launch intent has no persistent Job generation"));
        };
        let previous = (identity.process_id, identity.process_creation_ticks);
        identity.process_id = Some(pid);
        identity.process_creation_ticks = Some(creation_ticks);
        if let Err(error) = self.persist(State::SpawnedUnverified) {
            if let Some(identity) = self.record.windows_job.as_mut() {
                (identity.process_id, identity.process_creation_ticks) = previous;
            }
            return Err(error);
        }
        Ok(())
    }
    pub(crate) fn verified_active(&mut self) -> io::Result<()> {
        if self.record.state != State::SpawnedUnverified {
            return Err(invalid("verified-active requires SPAWNED_UNVERIFIED"));
        }
        self.persist(State::VerifiedActive)
    }
    pub(crate) fn abort_before_intent(&mut self) -> io::Result<()> {
        if !matches!(self.record.state, State::Reserved | State::SocketsConfirmed) {
            return Err(invalid("post-intent retirement lacks ownership proof"));
        }
        self.persist(State::SafeAbort)
    }
    pub(crate) fn quarantine(&mut self) -> io::Result<()> {
        self.persist(State::Quarantined)
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        unsafe {
            UnlockFileEx(
                self.file.as_raw_handle().cast(),
                0,
                1,
                0,
                &mut self.overlapped,
            )
        };
    }
}

pub(crate) struct RetirementReservation {
    namespace: Namespace,
    file: File,
    path: PathBuf,
    identity: FileId,
    overlapped: Overlapped,
    record: Record,
}

impl RetirementReservation {
    pub(crate) fn record(&self) -> &Record {
        &self.record
    }

    fn check_binding(&self) -> io::Result<()> {
        self.namespace.check_namespace()?;
        let path = private_file(&self.path, false)?;
        if file_id(&path)? != self.identity || file_id(&self.file)? != self.identity {
            return Err(invalid("reservation file binding changed"));
        }
        Ok(())
    }

    fn persist_retired(&mut self) -> io::Result<()> {
        if self.record.state != State::VerifiedActive {
            return Err(invalid("only VERIFIED_ACTIVE may be retired"));
        }
        self.check_binding()?;
        let mut next = self.record.clone();
        next.state = State::Retired;
        let bytes = serde_json::to_vec(&next)?;
        Record::parse(&bytes, next.port)?;
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&bytes)?;
        self.file.sync_all()?;
        if Record::parse(&bounded_read(&mut self.file, 16 * 1024)?, next.port)? != next {
            return Err(invalid("retired reservation read-back mismatch"));
        }
        self.check_binding()?;
        self.record = next;
        Ok(())
    }

    pub(crate) fn retire_with_socket_proof(
        &mut self,
        job: &crate::platform::PersistentJob,
    ) -> io::Result<()> {
        let durable_job = self
            .record
            .windows_job
            .as_ref()
            .ok_or_else(|| invalid("retirement record has no Job identity"))?;
        if job.generation() != durable_job.generation {
            return Err(invalid("retirement Job generation mismatch"));
        }
        if job.active_process_count()? != 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "emulator stopped but Job quiescence was not proven",
            ));
        }
        self.check_binding()?;
        let _console = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.record.port))?;
        let _adb = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.record.port + 1))?;
        self.persist_retired()
    }
}

impl Drop for RetirementReservation {
    fn drop(&mut self) {
        unsafe {
            UnlockFileEx(
                self.file.as_raw_handle().cast(),
                0,
                1,
                0,
                &mut self.overlapped,
            )
        };
    }
}

pub(crate) struct WindowsRetirementAuthority {
    reservation: RetirementReservation,
    job: crate::platform::PersistentJob,
    console_owner: crate::platform::JobProcessIdentity,
    _launcher: Option<crate::platform::JobProcessIdentity>,
}

impl WindowsRetirementAuthority {
    pub(crate) fn recheck_console(&self, port: u16, owner_pid: u32) -> io::Result<()> {
        if self.console_owner.pid() != owner_pid
            || !self.job.listener_still_owned(port, &self.console_owner)?
            || !self.console_owner.belongs_to(&self.job)?
            || self.job.active_process_count()? == 0
        {
            return Err(invalid(
                "console owner or exact Job identity changed before shutdown",
            ));
        }
        Ok(())
    }

    pub(crate) fn retire(&mut self) -> io::Result<()> {
        self.reservation.retire_with_socket_proof(&self.job)
    }
}

pub(crate) fn open_retirement_authority(
    port: u16,
    serial: &str,
    avd_name: &str,
    owner_pid: u32,
) -> io::Result<Option<WindowsRetirementAuthority>> {
    let result: io::Result<Option<WindowsRetirementAuthority>> = (|| {
        let namespace = Namespace::open_existing(&native_namespace_path()?)?;
        let reservation = namespace.open_verified_active_for_retirement(port)?;
        let record = reservation.record();
        let Some(avd) = record.avd.as_ref() else {
            return Ok(None);
        };
        let Some(durable_job) = record.windows_job.as_ref() else {
            return Ok(None);
        };
        if record.serial != serial || avd.name != avd_name {
            return Ok(None);
        }
        let durable_path = avd.path.canonicalize()?;
        let installed_path_matches = [false, true].into_iter().any(|managed| {
            crate::avd::config_path_mode(avd_name, managed)
                .ok()
                .and_then(|path| path.canonicalize().ok())
                .and_then(|config| config.parent().map(Path::to_path_buf))
                .is_some_and(|path| {
                    path.to_string_lossy()
                        .eq_ignore_ascii_case(&durable_path.to_string_lossy())
                })
        });
        if !installed_path_matches {
            return Ok(None);
        }
        let job = crate::platform::PersistentJob::open_existing(&durable_job.generation)?;
        if job.active_process_count()? == 0 {
            return Ok(None);
        }
        let Some(console_owner) = job.listener_identity(port)? else {
            return Ok(None);
        };
        if console_owner.pid() != owner_pid
            || console_owner.creation_ticks() == 0
            || !console_owner.belongs_to(&job)?
        {
            return Ok(None);
        }
        let launcher_pid = durable_job
            .process_id
            .ok_or_else(|| invalid("durable launcher PID missing"))?;
        let launcher_ticks = durable_job
            .process_creation_ticks
            .ok_or_else(|| invalid("durable launcher identity missing"))?;
        let launcher = job.process_identity(launcher_pid)?;
        if let Some(launcher) = &launcher {
            if launcher.creation_ticks() != launcher_ticks || !launcher.belongs_to(&job)? {
                return Ok(None);
            }
        }
        Ok(Some(WindowsRetirementAuthority {
            reservation,
            job,
            console_owner,
            _launcher: launcher,
        }))
    })();
    match result {
        Ok(authority) => Ok(authority),
        Err(_) => Ok(None),
    }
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

#[cfg(test)]
#[path = "acquisition_windows_tests.rs"]
mod tests;
