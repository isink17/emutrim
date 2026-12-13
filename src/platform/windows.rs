use super::{ProcessSample, ProcessStats};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::mem::{size_of, zeroed};
use std::net::Ipv4Addr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::PathBuf;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

type Handle = *mut c_void;
const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
const PROCESS_VM_READ: u32 = 0x0010;
const TH32CS_SNAPPROCESS: u32 = 0x00000002;
const AF_INET: u32 = 2;
const TCP_TABLE_OWNER_PID_LISTENER: u32 = 3;
const MIB_TCP_STATE_LISTEN: u32 = 2;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const STILL_ACTIVE: u32 = 259;
const SYNCHRONIZE: u32 = 0x0010_0000;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;
const WAIT_FAILED: u32 = u32::MAX;
const PROCESS_TERMINATE: u32 = 0x0001;
const ERROR_INVALID_PARAMETER: i32 = 87;
const JOB_OBJECT_QUERY: u32 = 0x0004;
const JOB_OBJECT_ASSIGN_PROCESS: u32 = 0x0001;
const JOB_OBJECT_SET_ATTRIBUTES: u32 = 0x0002;
const JOB_OBJECT_TERMINATE: u32 = 0x0008;
const JOB_ACCESS: u32 =
    JOB_OBJECT_QUERY | JOB_OBJECT_ASSIGN_PROCESS | JOB_OBJECT_SET_ATTRIBUTES | JOB_OBJECT_TERMINATE;
const JOB_OBSERVE_AND_TERMINATE: u32 = JOB_OBJECT_QUERY | JOB_OBJECT_TERMINATE;
const ERROR_ALREADY_EXISTS: u32 = 183;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_BROKEN_PIPE: u32 = 109;
const HANDLE_FLAG_INHERIT: u32 = 1;
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
const DIAGNOSTIC_TAIL_CAPACITY: usize = 64 * 1024;
const DIAGNOSTIC_RENDER_LIMIT: usize = 12 * 1024;
#[cfg(test)]
const ERROR_FILE_NOT_FOUND: u32 = 2;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_USER: u32 = 1;
const SE_DACL_PROTECTED: u16 = 0x1000;

#[repr(C)]
struct JobBasicLimits {
    process_time: i64,
    job_time: i64,
    flags: u32,
    min_working_set: usize,
    max_working_set: usize,
    active_processes: u32,
    affinity: usize,
    priority: u32,
    scheduling: u32,
}

#[repr(C)]
struct JobExtendedLimits {
    basic: JobBasicLimits,
    io_counters: [u64; 6],
    memory_limits: [usize; 4],
}

#[repr(C)]
struct JobBasicAccountingInformation {
    total_user_time: i64,
    total_kernel_time: i64,
    period_user_time: i64,
    period_kernel_time: i64,
    total_page_faults: u32,
    total_processes: u32,
    active_processes: u32,
    terminated_processes: u32,
}

#[repr(C)]
struct StartupInfo {
    size: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: u32,
    y: u32,
    x_size: u32,
    y_size: u32,
    x_chars: u32,
    y_chars: u32,
    fill: u32,
    flags: u32,
    show: u16,
    reserved_size: u16,
    reserved_bytes: *mut u8,
    stdin: Handle,
    stdout: Handle,
    stderr: Handle,
}

#[repr(C)]
struct SecurityAttributes {
    length: u32,
    descriptor: *mut c_void,
    inherit: i32,
}

#[repr(C)]
struct StartupInfoEx {
    basic: StartupInfo,
    attributes: *mut c_void,
}

#[repr(C)]
struct ProcessInformation {
    process: Handle,
    thread: Handle,
    pid: u32,
    tid: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateJobObjectW(security: *const c_void, name: *const u16) -> Handle;
    fn OpenJobObjectW(access: u32, inherit: i32, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, size: u32) -> i32;
    fn QueryInformationJobObject(
        job: Handle,
        class: i32,
        info: *mut c_void,
        size: u32,
        returned: *mut u32,
    ) -> i32;
    fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
    fn GetLastError() -> u32;
    fn SetLastError(error: u32);
    fn InitializeProcThreadAttributeList(
        list: *mut c_void,
        count: u32,
        flags: u32,
        size: *mut usize,
    ) -> i32;
    fn UpdateProcThreadAttribute(
        list: *mut c_void,
        flags: u32,
        attribute: usize,
        value: *mut c_void,
        size: usize,
        previous: *mut c_void,
        returned: *mut usize,
    ) -> i32;
    fn DeleteProcThreadAttributeList(list: *mut c_void);
    fn CreateProcessW(
        application: *const u16,
        command: *mut u16,
        process_security: *const c_void,
        thread_security: *const c_void,
        inherit: i32,
        flags: u32,
        environment: *const c_void,
        directory: *const u16,
        startup: *const StartupInfo,
        info: *mut ProcessInformation,
    ) -> i32;
    fn GetCurrentProcess() -> Handle;
    fn GetStdHandle(which: i32) -> Handle;
    fn GetEnvironmentStringsW() -> *mut u16;
    fn FreeEnvironmentStringsW(environment: *mut u16) -> i32;
    fn DuplicateHandle(
        source_process: Handle,
        source: Handle,
        target_process: Handle,
        target: *mut Handle,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32;
    fn GetProcessHandleCount(process: Handle, count: *mut u32) -> i32;
    fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
    fn ResumeThread(thread: Handle) -> u32;
    fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    fn IsProcessInJob(process: Handle, job: Handle, result: *mut i32) -> i32;
    fn CreatePipe(
        read_pipe: *mut Handle,
        write_pipe: *mut Handle,
        attributes: *mut SecurityAttributes,
        size: u32,
    ) -> i32;
    fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
    fn ReadFile(
        file: Handle,
        buffer: *mut c_void,
        bytes_to_read: u32,
        bytes_read: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
}

#[link(name = "bcrypt")]
extern "system" {
    fn BCryptGenRandom(algorithm: Handle, buffer: *mut u8, length: u32, flags: u32) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn GetTokenInformation(
        token: Handle,
        class: u32,
        buffer: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
    fn IsValidSid(sid: Handle) -> i32;
    fn GetLengthSid(sid: Handle) -> u32;
    fn InitializeAcl(acl: *mut c_void, length: u32, revision: u32) -> i32;
    fn AddAccessAllowedAceEx(
        acl: *mut c_void,
        revision: u32,
        flags: u32,
        access: u32,
        sid: Handle,
    ) -> i32;
    fn InitializeSecurityDescriptor(descriptor: *mut c_void, revision: u32) -> i32;
    fn SetSecurityDescriptorDacl(
        descriptor: *mut c_void,
        present: i32,
        dacl: *mut c_void,
        defaulted: i32,
    ) -> i32;
    fn SetSecurityDescriptorControl(descriptor: *mut c_void, control: u16, set: u16) -> i32;
}

#[repr(C)]
struct SidAndAttributes {
    sid: Handle,
    attributes: u32,
}

#[repr(C)]
struct AbsoluteSecurityDescriptor {
    revision: u8,
    sbz1: u8,
    control: u16,
    owner: Handle,
    group: Handle,
    sacl: *mut c_void,
    dacl: *mut c_void,
}

#[repr(C)]
struct JobSecurityAttributes {
    length: u32,
    descriptor: *mut c_void,
    inherit_handle: i32,
}

struct JobSecurity {
    acl: Vec<u64>,
    descriptor: AbsoluteSecurityDescriptor,
    attributes: JobSecurityAttributes,
}

impl JobSecurity {
    fn current_user() -> io::Result<Self> {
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

        let sid = current_user_sid()?;
        let acl_size =
            size_of::<AclHeader>() + size_of::<AllowedAce>() - size_of::<u32>() + sid.len();
        if acl_size > u16::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "current-user Job ACL is too large",
            ));
        }
        let mut acl = vec![0u64; acl_size.div_ceil(size_of::<u64>())];
        let acl_ptr = acl.as_mut_ptr().cast();
        if unsafe { InitializeAcl(acl_ptr, acl_size as u32, 2) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe {
            AddAccessAllowedAceEx(acl_ptr, 2, 0, JOB_ACCESS, sid.as_ptr().cast_mut().cast())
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
        let attributes = JobSecurityAttributes {
            length: size_of::<JobSecurityAttributes>() as u32,
            descriptor: (&mut descriptor as *mut AbsoluteSecurityDescriptor).cast(),
            inherit_handle: 0,
        };
        Ok(Self {
            acl,
            descriptor,
            attributes,
        })
    }

    fn attributes(&mut self) -> *mut c_void {
        self.attributes.descriptor =
            (&mut self.descriptor as *mut AbsoluteSecurityDescriptor).cast();
        self.descriptor.dacl = self.acl.as_mut_ptr().cast();
        (&mut self.attributes as *mut JobSecurityAttributes).cast()
    }
}

fn current_user_sid() -> io::Result<Vec<u8>> {
    let mut token = ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedHandle(token);
    let mut needed = 0;
    let result =
        unsafe { GetTokenInformation(token.0, TOKEN_USER, ptr::null_mut(), 0, &mut needed) };
    if result != 0 || unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let capacity = needed as usize;
    let mut buffer = vec![0u64; capacity.div_ceil(size_of::<u64>())];
    if unsafe {
        GetTokenInformation(
            token.0,
            TOKEN_USER,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if needed as usize > capacity {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "TOKEN_USER returned length exceeds supplied buffer",
        ));
    }
    let bytes =
        unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), needed as usize) };
    let user = unsafe { &*(bytes.as_ptr().cast::<SidAndAttributes>()) };
    let start = bytes.as_ptr() as usize;
    let end = start
        .checked_add(bytes.len())
        .ok_or_else(|| io::Error::other("TOKEN_USER buffer overflow"))?;
    let sid_start = user.sid as usize;
    if user.sid.is_null()
        || sid_start < start
        || sid_start >= end
        || unsafe { IsValidSid(user.sid) } == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "process token has invalid user SID",
        ));
    }
    let sid_len = unsafe { GetLengthSid(user.sid) } as usize;
    if sid_len == 0
        || sid_start
            .checked_add(sid_len)
            .is_none_or(|sid_end| sid_end > end)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "process token user SID is outside TOKEN_USER buffer",
        ));
    }
    let offset = sid_start - start;
    Ok(bytes[offset..offset + sid_len].to_vec())
}

pub(crate) struct PersistentJob {
    handle: OwnedHandle,
    name: String,
    generation: String,
}

impl PersistentJob {
    pub(crate) fn diagnostic_has_processes(generation: &str) -> io::Result<Option<bool>> {
        if !valid_generation(generation) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Job generation",
            ));
        }
        let name = format!("Local\\EmuTrim-v1-{generation}");
        let wide_name = wide(std::ffi::OsStr::new(&name))?;
        let raw = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide_name.as_ptr()) };
        if raw.is_null() {
            let error = io::Error::last_os_error();
            return if matches!(error.raw_os_error(), Some(2 | 3)) {
                Ok(Some(false))
            } else {
                Err(error)
            };
        }
        let job = Self {
            handle: OwnedHandle(raw),
            name,
            generation: generation.to_owned(),
        };
        Ok(Some(job.active_process_count()? > 0))
    }

    pub(crate) fn create_unique() -> io::Result<Self> {
        let mut bytes = [0u8; 16];
        let status =
            unsafe { BCryptGenRandom(ptr::null_mut(), bytes.as_mut_ptr(), bytes.len() as u32, 2) };
        if status != 0 {
            return Err(io::Error::other(format!(
                "BCryptGenRandom failed (NTSTATUS {status:#010x})"
            )));
        }
        let generation = bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        Self::create_for_generation(&generation)
    }

    fn create_for_generation(generation: &str) -> io::Result<Self> {
        if !valid_generation(generation) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Job generation",
            ));
        }
        let name = format!("Local\\EmuTrim-v1-{generation}");
        let wide_name = wide(std::ffi::OsStr::new(&name))?;
        let existing = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide_name.as_ptr()) };
        if !existing.is_null() {
            unsafe { CloseHandle(existing) };
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "persistent Job generation already exists",
            ));
        }
        let open_error = io::Error::last_os_error();
        if open_error.raw_os_error() == Some(ERROR_ACCESS_DENIED) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "persistent Job name exists but cannot be safely opened",
            ));
        }
        if !matches!(open_error.raw_os_error(), Some(2 | 3)) {
            return Err(open_error);
        }
        let mut security = JobSecurity::current_user()?;
        unsafe { SetLastError(0) };
        let raw = unsafe { CreateJobObjectW(security.attributes(), wide_name.as_ptr()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let error = unsafe { GetLastError() };
        if error == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(raw) };
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "persistent Job generation already exists",
            ));
        }
        Ok(Self {
            handle: OwnedHandle(raw),
            name,
            generation: generation.to_owned(),
        })
    }

    pub(crate) fn open_existing(generation: &str) -> io::Result<Self> {
        if !valid_generation(generation) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Job generation",
            ));
        }
        let name = format!("Local\\EmuTrim-v1-{generation}");
        let wide_name = wide(std::ffi::OsStr::new(&name))?;
        let raw = unsafe { OpenJobObjectW(JOB_OBSERVE_AND_TERMINATE, 0, wide_name.as_ptr()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            handle: OwnedHandle(raw),
            name,
            generation: generation.to_owned(),
        })
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }
    pub(crate) fn generation(&self) -> &str {
        &self.generation
    }

    pub(crate) fn process_identity(&self, pid: u32) -> io::Result<Option<JobProcessIdentity>> {
        let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)? else {
            return Ok(None);
        };
        let creation_ticks = process_creation_ticks(&process)?;
        Ok(Some(JobProcessIdentity {
            process,
            pid,
            creation_ticks,
        }))
    }

    #[cfg(test)]
    pub(crate) fn contains_process(&self, pid: u32) -> io::Result<bool> {
        let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)? else {
            return Ok(false);
        };
        self.contains_open_process(&process)
    }

    fn contains_open_process(&self, process: &OwnedHandle) -> io::Result<bool> {
        let mut member = 0;
        if unsafe { IsProcessInJob(process.0, self.handle.0, &mut member) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(member != 0)
    }

    pub(crate) fn active_process_count(&self) -> io::Result<u32> {
        let mut info: JobBasicAccountingInformation = unsafe { zeroed() };
        if unsafe {
            QueryInformationJobObject(
                self.handle.0,
                1,
                (&mut info as *mut JobBasicAccountingInformation).cast(),
                size_of::<JobBasicAccountingInformation>() as u32,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.active_processes)
    }

    pub(crate) fn listener_identity(&self, port: u16) -> io::Result<Option<JobProcessIdentity>> {
        let Some(pid) = listener_owner_pid(port)? else {
            return Ok(None);
        };
        let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)? else {
            return Ok(None);
        };
        let creation_ticks = process_creation_ticks(&process)?;
        Ok(Some(JobProcessIdentity {
            process,
            pid,
            creation_ticks,
        }))
    }

    pub(crate) fn listener_still_owned(
        &self,
        port: u16,
        identity: &JobProcessIdentity,
    ) -> io::Result<bool> {
        let Some(pid) = listener_owner_pid(port)? else {
            return Ok(false);
        };
        if pid != identity.pid {
            return Ok(false);
        }
        let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)? else {
            return Ok(false);
        };
        Ok(process_identity_matches(
            identity.pid,
            identity.creation_ticks,
            pid,
            process_creation_ticks(&process)?,
        ))
    }

    pub(crate) fn terminate(&self, exit_code: u32) -> io::Result<()> {
        if unsafe { TerminateJobObject(self.handle.0, exit_code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn inheritable_handle(&self) -> io::Result<OwnedHandle> {
        let mut duplicate = ptr::null_mut();
        let current = unsafe { GetCurrentProcess() };
        if unsafe {
            DuplicateHandle(
                current,
                self.handle.0,
                current,
                &mut duplicate,
                JOB_OBJECT_QUERY,
                1,
                0,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle(duplicate))
    }
}

pub(crate) struct OwnedProcess {
    process: OwnedHandle,
    job: PersistentJob,
    pid: u32,
    creation_ticks: u64,
    diagnostics: Option<Arc<Mutex<DiagnosticTail>>>,
}

struct DiagnosticTail {
    bytes: Vec<u8>,
    read_error: Option<u32>,
    reader_finished: bool,
}

impl DiagnosticTail {
    fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(DIAGNOSTIC_TAIL_CAPACITY),
            read_error: None,
            reader_finished: false,
        }
    }

    fn set_read_error(&mut self, error: u32) {
        self.read_error = Some(error);
    }

    fn push(&mut self, mut bytes: &[u8]) {
        if bytes.len() >= DIAGNOSTIC_TAIL_CAPACITY {
            self.bytes.clear();
            bytes = &bytes[bytes.len() - DIAGNOSTIC_TAIL_CAPACITY..];
        } else {
            let excess = self
                .bytes
                .len()
                .saturating_add(bytes.len())
                .saturating_sub(DIAGNOSTIC_TAIL_CAPACITY);
            self.bytes.drain(..excess);
        }
        self.bytes.extend_from_slice(bytes);
    }

    fn render(&self) -> Option<String> {
        if self.bytes.is_empty() {
            return None;
        }
        let start = self.bytes.len().saturating_sub(DIAGNOSTIC_RENDER_LIMIT);
        let decoded = String::from_utf8_lossy(&self.bytes[start..]);
        let mut rendered = String::with_capacity(decoded.len());
        for character in decoded.chars() {
            let character = if character == '\n' || character == '\r' || character == '\t' {
                character
            } else if character.is_control() {
                '\u{fffd}'
            } else {
                character
            };
            rendered.push(character);
        }
        if rendered.len() > DIAGNOSTIC_RENDER_LIMIT {
            let excess = rendered.len() - DIAGNOSTIC_RENDER_LIMIT;
            let start = rendered
                .char_indices()
                .find_map(|(index, _)| (index >= excess).then_some(index))
                .unwrap_or(rendered.len());
            rendered.drain(..start);
        }
        Some(rendered)
    }
}

pub(crate) struct JobProcessIdentity {
    process: OwnedHandle,
    pid: u32,
    creation_ticks: u64,
}

impl JobProcessIdentity {
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }
    pub(crate) fn creation_ticks(&self) -> u64 {
        self.creation_ticks
    }

    pub(crate) fn belongs_to(&self, job: &PersistentJob) -> io::Result<bool> {
        job.contains_open_process(&self.process)
    }
}

impl OwnedProcess {
    pub(crate) fn id(&self) -> u32 {
        self.pid
    }
    pub(crate) fn creation_ticks(&self) -> u64 {
        self.creation_ticks
    }

    pub(crate) fn diagnostic_tail(&self) -> Option<String> {
        let diagnostics = self.diagnostics.as_ref()?;
        diagnostics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .render()
    }

    pub(crate) fn diagnostic_read_error(&self) -> Option<u32> {
        let diagnostics = self.diagnostics.as_ref()?;
        diagnostics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .read_error
    }

    pub(crate) fn listener_identity(&self, port: u16) -> io::Result<Option<JobProcessIdentity>> {
        let Some(pid) = listener_owner_pid(port)? else {
            return Ok(None);
        };
        let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)? else {
            return Ok(None);
        };
        let creation_ticks = process_creation_ticks(&process)?;
        Ok(Some(JobProcessIdentity {
            process,
            pid,
            creation_ticks,
        }))
    }

    pub(crate) fn listener_still_owned(
        &self,
        port: u16,
        identity: &JobProcessIdentity,
    ) -> io::Result<bool> {
        let Some(pid) = listener_owner_pid(port)? else {
            return Ok(false);
        };
        if pid != identity.pid {
            return Ok(false);
        }
        let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)? else {
            return Ok(false);
        };
        Ok(process_identity_matches(
            identity.pid,
            identity.creation_ticks,
            pid,
            process_creation_ticks(&process)?,
        ))
    }

    pub(crate) fn try_wait(&self) -> io::Result<Option<u32>> {
        if process_wait_result(unsafe { WaitForSingleObject(self.process.0, 0) })? {
            return Ok(None);
        }
        let mut code = 0;
        if unsafe { GetExitCodeProcess(self.process.0, &mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(code))
    }

    pub(crate) fn terminate_job(&self) -> io::Result<()> {
        self.job.terminate(1)
    }

    pub(crate) fn active_job_processes(&self) -> io::Result<u32> {
        self.job.active_process_count()
    }
}

pub(crate) fn spawn_in_job(
    command: Command,
    job: &PersistentJob,
    capture_output: bool,
    output_paths: Option<&(std::path::PathBuf, std::path::PathBuf)>,
) -> io::Result<OwnedProcess> {
    let executable = wide(command.get_program())?;
    let mut command_line = Vec::new();
    quote_helper_arg(command.get_program(), &mut command_line)?;
    for arg in command.get_args() {
        command_line.push(b' ' as u16);
        quote_helper_arg(arg, &mut command_line)?;
    }
    command_line.push(0);
    if command_line.len() > 32767 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Emulator command line too long",
        ));
    }
    let directory = command
        .get_current_dir()
        .map(|path| wide(path.as_os_str()))
        .transpose()?;

    let standard_input = unsafe { GetStdHandle(-10) };
    let null_input;
    let standard_input = if standard_input.is_null() || standard_input == INVALID_HANDLE_VALUE {
        null_input = OpenOptions::new().read(true).open("NUL")?;
        null_input.as_raw_handle().cast()
    } else {
        standard_input
    };
    let mut inherited = vec![inherit_helper_handle(standard_input)?];
    let (diagnostics, stdout, stderr) = if let Some((stdout_path, stderr_path)) = output_paths {
        match (
            open_diagnostic_output(stdout_path),
            open_diagnostic_output(stderr_path),
        ) {
            (Ok(stdout_file), Ok(stderr_file)) => {
                let stdout = inherit_helper_handle(stdout_file.as_raw_handle().cast())?;
                let stderr = inherit_helper_handle(stderr_file.as_raw_handle().cast())?;
                let (stdout_handle, stderr_handle) = (stdout.0, stderr.0);
                inherited.extend([stdout, stderr]);
                (None, stdout_handle, stderr_handle)
            }
            (Err(error), _) | (_, Err(error)) => {
                eprintln!("launch diagnostics output unavailable: {error}");
                let stdout_file = OpenOptions::new().write(true).open("NUL")?;
                let stderr_file = OpenOptions::new().write(true).open("NUL")?;
                let stdout = inherit_helper_handle(stdout_file.as_raw_handle().cast())?;
                let stderr = inherit_helper_handle(stderr_file.as_raw_handle().cast())?;
                let (stdout_handle, stderr_handle) = (stdout.0, stderr.0);
                inherited.extend([stdout, stderr]);
                (None, stdout_handle, stderr_handle)
            }
        }
    } else if capture_output {
        let (reader, writer) = create_diagnostic_pipe()?;
        let tail = Arc::new(Mutex::new(DiagnosticTail::new()));
        let thread_tail = Arc::clone(&tail);
        thread::Builder::new()
            .name("emutrim-launch-output".into())
            .spawn(move || drain_diagnostic_pipe(reader, thread_tail))?;
        let output = writer.0;
        inherited.push(writer);
        (Some(tail), output, output)
    } else {
        let stdout = OpenOptions::new().write(true).open("NUL")?;
        let stderr = OpenOptions::new().write(true).open("NUL")?;
        let stdout = inherit_helper_handle(stdout.as_raw_handle().cast())?;
        let stderr = inherit_helper_handle(stderr.as_raw_handle().cast())?;
        let stdout_handle = stdout.0;
        let stderr_handle = stderr.0;
        inherited.extend([stdout, stderr]);
        (None, stdout_handle, stderr_handle)
    };
    inherited.push(job.inheritable_handle()?);
    let environment = environment_block(&command)?;
    let mut handles: Vec<_> = inherited.iter().map(|handle| handle.0).collect();
    let mut jobs = [job.handle.0];
    let mut attributes = HelperAttributes::new()?;
    attributes.set(0x0002_000d, &mut jobs)?;
    attributes.set(0x0002_0002, &mut handles)?;
    let mut startup: StartupInfoEx = unsafe { zeroed() };
    startup.basic.size = size_of::<StartupInfoEx>() as u32;
    startup.basic.flags = 0x100;
    startup.basic.stdin = handles[0];
    startup.basic.stdout = stdout;
    startup.basic.stderr = stderr;
    startup.attributes = attributes.0.as_mut_ptr().cast();
    let mut info: ProcessInformation = unsafe { zeroed() };
    if unsafe {
        CreateProcessW(
            executable.as_ptr(),
            command_line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
            environment.as_ptr().cast(),
            directory.as_ref().map_or(ptr::null(), |path| path.as_ptr()),
            &startup.basic,
            &mut info,
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(
            error.kind(),
            format!("CreateProcessW in persistent Job {}: {error}", job.name()),
        ));
    }
    drop(inherited);
    let process = OwnedHandle(info.process);
    let thread = OwnedHandle(info.thread);
    let creation_ticks = match process_creation_ticks(&process) {
        Ok(ticks) => ticks,
        Err(error) => {
            return Err(failed_launch_cleanup(error, job, "process identity"));
        }
    };
    let owned_job = match PersistentJob::open_existing(job.generation()) {
        Ok(job) => job,
        Err(error) => {
            return Err(failed_launch_cleanup(error, job, "Job reopen"));
        }
    };
    if let Err(error) = resume_suspended_thread(thread.0) {
        return Err(failed_launch_cleanup(
            io::Error::new(
                error.kind(),
                format!("ResumeThread in persistent Job {}: {error}", job.name()),
            ),
            job,
            "ResumeThread",
        ));
    }
    Ok(OwnedProcess {
        process,
        job: owned_job,
        pid: info.pid,
        creation_ticks,
        diagnostics,
    })
}

fn failed_launch_cleanup(primary: io::Error, job: &PersistentJob, phase: &str) -> io::Error {
    failed_launch_cleanup_with(primary, phase, || job.terminate(1))
}

fn failed_launch_cleanup_with(
    primary: io::Error,
    phase: &str,
    terminate: impl FnOnce() -> io::Result<()>,
) -> io::Error {
    match terminate() {
        Ok(()) => primary,
        Err(cleanup) => io::Error::new(
            primary.kind(),
            format!("{primary}; Job cleanup uncertain after {phase}: {cleanup}"),
        ),
    }
}

fn resume_suspended_thread(thread: Handle) -> io::Result<()> {
    resume_suspended_thread_with(|| {
        let previous = unsafe { ResumeThread(thread) };
        if previous == u32::MAX {
            Err(io::Error::last_os_error())
        } else {
            Ok(previous)
        }
    })
}

fn resume_suspended_thread_with(resume: impl FnOnce() -> io::Result<u32>) -> io::Result<()> {
    let previous_suspend_count = resume()?;
    if previous_suspend_count != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "ResumeThread returned unexpected prior suspend count {previous_suspend_count}"
            ),
        ));
    }
    Ok(())
}

fn create_diagnostic_pipe() -> io::Result<(File, OwnedHandle)> {
    let mut read = ptr::null_mut();
    let mut write = ptr::null_mut();
    let mut security = SecurityAttributes {
        length: size_of::<SecurityAttributes>() as u32,
        descriptor: ptr::null_mut(),
        inherit: 1,
    };
    if unsafe { CreatePipe(&mut read, &mut write, &mut security, 0) } == 0 {
        let error = io::Error::last_os_error();
        if !read.is_null() {
            unsafe { CloseHandle(read) };
        }
        if !write.is_null() {
            unsafe { CloseHandle(write) };
        }
        return Err(error);
    }
    let reader = unsafe { File::from_raw_handle(read) };
    let writer = OwnedHandle(write);
    if unsafe { SetHandleInformation(reader.as_raw_handle().cast(), HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((reader, writer))
}

fn drain_diagnostic_pipe(reader: File, tail: Arc<Mutex<DiagnosticTail>>) {
    struct Finished(Arc<Mutex<DiagnosticTail>>);
    impl Drop for Finished {
        fn drop(&mut self) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reader_finished = true;
        }
    }
    let _finished = Finished(Arc::clone(&tail));
    let mut buffer = [0u8; 8192];
    loop {
        let mut bytes_read = 0;
        if unsafe {
            ReadFile(
                reader.as_raw_handle().cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut bytes_read,
                ptr::null_mut(),
            )
        } == 0
        {
            let error = unsafe { GetLastError() };
            if error != ERROR_BROKEN_PIPE {
                let mut retained = tail
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                retained.set_read_error(error);
            }
            break;
        }
        if bytes_read == 0 {
            break;
        }
        let mut retained = tail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        retained.push(&buffer[..bytes_read as usize]);
    }
}

fn environment_block(command: &Command) -> io::Result<Vec<u16>> {
    struct EnvironmentGuard(*mut u16);
    impl Drop for EnvironmentGuard {
        fn drop(&mut self) {
            unsafe { FreeEnvironmentStringsW(self.0) };
        }
    }
    let raw = unsafe { GetEnvironmentStringsW() };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _guard = EnvironmentGuard(raw);
    let mut entries = Vec::<(std::ffi::OsString, std::ffi::OsString)>::new();
    let mut cursor = raw;
    loop {
        let mut length = 0;
        while unsafe { *cursor.add(length) } != 0 {
            length += 1;
        }
        if length == 0 {
            break;
        }
        let entry = unsafe { std::slice::from_raw_parts(cursor, length) };
        let split = entry
            .iter()
            .enumerate()
            .skip(usize::from(entry.first() == Some(&(b'=' as u16))))
            .find_map(|(i, unit)| (*unit == b'=' as u16).then_some(i))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "malformed inherited environment",
                )
            })?;
        entries.push((
            std::ffi::OsString::from_wide(&entry[..split]),
            std::ffi::OsString::from_wide(&entry[split + 1..]),
        ));
        cursor = unsafe { cursor.add(length + 1) };
    }
    for (key, value) in command.get_envs() {
        if key.is_empty()
            || key.encode_wide().any(|unit| unit == b'=' as u16)
            || key
                .encode_wide()
                .chain(value.into_iter().flat_map(|value| value.encode_wide()))
                .any(|unit| unit == 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid child environment entry",
            ));
        }
        let Some(index) = entries.iter().position(|(existing, _)| {
            existing
                .to_string_lossy()
                .eq_ignore_ascii_case(&key.to_string_lossy())
        }) else {
            if let Some(value) = value {
                entries.push((key.to_os_string(), value.to_os_string()));
            }
            continue;
        };
        if let Some(value) = value {
            entries[index].1 = value.to_os_string();
        } else {
            entries.remove(index);
        }
    }
    entries.sort_by_key(|(key, _)| key.to_string_lossy().to_uppercase());
    let mut block = Vec::new();
    for (key, value) in entries {
        block.extend(key.encode_wide());
        block.push(b'=' as u16);
        block.extend(value.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

fn valid_generation(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

// Opaque attribute storage is pointer-aligned and never resized after initialization.
struct HelperAttributes(Vec<usize>);

impl HelperAttributes {
    fn new() -> io::Result<Self> {
        let mut size = 0;
        let result = unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &mut size) };
        let error = io::Error::last_os_error();
        if result != 0
            || error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
            || size == 0
        {
            return Err(error);
        }
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        if unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 2, 0, &mut size)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(storage))
    }

    fn set<T>(&mut self, key: usize, value: &mut [T]) -> io::Result<()> {
        if unsafe {
            UpdateProcThreadAttribute(
                self.0.as_mut_ptr().cast(),
                0,
                key,
                value.as_mut_ptr().cast(),
                std::mem::size_of_val(value),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for HelperAttributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
    }
}

// Only this owner holds the unnamed, non-inheritable job handle. Dropping it requests
// termination even when exit observation fails; it never waits or claims confirmed exit.
struct OwnedHelper {
    job: Option<OwnedHandle>,
    process: OwnedHandle,
}

impl OwnedHelper {
    fn try_wait(&self) -> io::Result<Option<u32>> {
        if process_wait_result(unsafe { WaitForSingleObject(self.process.0, 0) })? {
            return Ok(None);
        }
        let mut code = 0;
        if unsafe { GetExitCodeProcess(self.process.0, &mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(code))
    }

    fn close_job(&mut self) -> io::Result<()> {
        if let Some(job) = self.job.as_ref() {
            if unsafe { CloseHandle(job.0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // Close succeeded: suppress the RAII second close.
            std::mem::forget(self.job.take());
        }
        Ok(())
    }
}

fn wide(value: &std::ffi::OsStr) -> io::Result<Vec<u16>> {
    let mut value: Vec<u16> = value.encode_wide().collect();
    if value.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "embedded NUL in helper command",
        ));
    }
    value.push(0);
    Ok(value)
}

// Windows CRT argv quoting; PowerShell script remains one literal argument.
fn quote_helper_arg(value: &std::ffi::OsStr, command: &mut Vec<u16>) -> io::Result<()> {
    let value = wide(value)?;
    command.push(b'"' as u16);
    let mut slashes = 0;
    for &ch in &value[..value.len() - 1] {
        if ch == b'\\' as u16 {
            slashes += 1;
            continue;
        }
        command.extend(std::iter::repeat_n(
            b'\\' as u16,
            if ch == b'"' as u16 {
                slashes * 2 + 1
            } else {
                slashes
            },
        ));
        slashes = 0;
        command.push(ch);
    }
    command.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
    command.push(b'"' as u16);
    Ok(())
}

fn helper_executable(program: &std::ffi::OsStr) -> io::Result<PathBuf> {
    let path = PathBuf::from(program);
    if path.is_absolute() {
        return Ok(path);
    }
    // No PATH/current-directory executable ambiguity. Production uses inbox PowerShell.
    let suffix = match program.to_str() {
        Some("powershell") => "WindowsPowerShell\\v1.0\\powershell.exe",
        Some("cmd") => "cmd.exe",
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "helper executable must be absolute",
            ))
        }
    };
    let mut buffer = vec![0u16; 32768];
    let size = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    if size == 0 || size as usize >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..size as usize])).join(suffix))
}

fn inherit_helper_handle(handle: Handle) -> io::Result<OwnedHandle> {
    let mut duplicate = ptr::null_mut();
    let current = unsafe { GetCurrentProcess() };
    if unsafe { DuplicateHandle(current, handle, current, &mut duplicate, 0, 1, 2) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(OwnedHandle(duplicate))
}

fn spawn_owned_helper(
    command: &Command,
    stdout: &std::fs::File,
    stderr: &std::fs::File,
    deadline: Instant,
) -> io::Result<OwnedHelper> {
    // Reject unsupported Command features rather than silently changing their meaning.
    if command.get_envs().next().is_some() || command.get_current_dir().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "helper environment/directory overrides unsupported",
        ));
    }
    let executable = helper_executable(command.get_program())?;
    let application = wide(executable.as_os_str())?;
    let mut argv = Vec::new();
    quote_helper_arg(executable.as_os_str(), &mut argv)?;
    for arg in command.get_args() {
        argv.push(b' ' as u16);
        quote_helper_arg(arg, &mut argv)?;
    }
    argv.push(0);
    if argv.len() > 32767 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "helper command line too long",
        ));
    }
    let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = OwnedHandle(job);
    let mut limits: JobExtendedLimits = unsafe { zeroed() };
    limits.basic.flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE; no breakaway.
    if unsafe {
        SetInformationJobObject(
            job.0,
            9,
            ptr::addr_of!(limits).cast(),
            size_of::<JobExtendedLimits>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let stdin = OpenOptions::new().read(true).open("NUL")?;
    let inherited = [
        inherit_helper_handle(stdin.as_raw_handle())?,
        inherit_helper_handle(stdout.as_raw_handle())?,
        inherit_helper_handle(stderr.as_raw_handle())?,
    ];
    let mut handles = inherited.each_ref().map(|handle| handle.0);
    let mut jobs = [job.0];
    // Values outlive attributes (including their destructor).
    let mut attributes = HelperAttributes::new()?;
    attributes.set(0x0002_000d, &mut jobs)?; // PROC_THREAD_ATTRIBUTE_JOB_LIST (Windows 10+).
    attributes.set(0x0002_0002, &mut handles)?; // PROC_THREAD_ATTRIBUTE_HANDLE_LIST.
    let mut startup: StartupInfoEx = unsafe { zeroed() };
    startup.basic.size = size_of::<StartupInfoEx>() as u32;
    startup.basic.flags = 0x100; // STARTF_USESTDHANDLES.
    startup.basic.stdin = handles[0];
    startup.basic.stdout = handles[1];
    startup.basic.stderr = handles[2];
    startup.attributes = attributes.0.as_mut_ptr().cast();
    let mut info: ProcessInformation = unsafe { zeroed() };
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Emulator shutdown helper deadline expired before spawn",
        ));
    }
    // Assignment occurs before the initial thread runs. Incompatible inherited jobs
    // or unavailable attributes fail creation; never retry with an unprotected spawn.
    if unsafe {
        CreateProcessW(
            application.as_ptr(),
            argv.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            0x0008_0000 | 0x0800_0000,
            ptr::null(),
            ptr::null(),
            &startup.basic,
            &mut info,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let _thread = OwnedHandle(info.thread);
    Ok(OwnedHelper {
        job: Some(job),
        process: OwnedHandle(info.process),
    })
}

#[link(name = "shell32")]
extern "system" {
    fn SHGetFolderPathW(
        window: Handle,
        folder: i32,
        token: Handle,
        flags: u32,
        path: *mut u16,
    ) -> i32;
}

pub fn emulator_console_token_path() -> io::Result<PathBuf> {
    // The Windows Emulator uses the native profile, even with USERPROFILE overridden.
    const CSIDL_PROFILE: i32 = 0x0028;
    let mut path = [0u16; 260];
    let result = unsafe {
        SHGetFolderPathW(
            ptr::null_mut(),
            CSIDL_PROFILE,
            ptr::null_mut(),
            0,
            path.as_mut_ptr(),
        )
    };
    if result != 0 {
        return Err(io::Error::other(format!(
            "cannot resolve Emulator console token profile (HRESULT {result:#x})"
        )));
    }
    let len = path.iter().position(|value| *value == 0).unwrap_or(0);
    let profile = PathBuf::from(std::ffi::OsString::from_wide(&path[..len]));
    if !profile.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows Emulator console profile is not an absolute path",
        ));
    }
    Ok(profile.join(".emulator_console_auth_token"))
}

#[repr(C)]
struct TcpRowOwnerPid {
    state: u32,
    local_addr: u32,
    local_port: u32,
    remote_addr: u32,
    remote_port: u32,
    owning_pid: u32,
}

#[repr(C)]
struct TcpTableOwnerPid {
    count: u32,
    rows: [TcpRowOwnerPid; 1],
}

#[repr(C)]
struct ProcessEntry32W {
    size: u32,
    usage: u32,
    process_id: u32,
    default_heap_id: usize,
    module_id: u32,
    thread_count: u32,
    parent_process_id: u32,
    base_priority: i32,
    flags: u32,
    exe_file: [u16; 260],
}

#[repr(C)]
struct FileTime {
    low: u32,
    high: u32,
}

#[repr(C)]
struct ProcessMemoryCountersEx {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetExtendedTcpTable(
        table: *mut c_void,
        size: *mut u32,
        order: i32,
        family: u32,
        table_class: u32,
        reserved: u32,
    ) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> Handle;
    fn Process32FirstW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
    fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> Handle;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    fn QueryFullProcessImageNameW(
        process: Handle,
        flags: u32,
        exe_name: *mut u16,
        size: *mut u32,
    ) -> i32;
    fn GetProcessTimes(
        process: Handle,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> i32;
    fn TerminateProcess(process: Handle, exit_code: u32) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
}

#[link(name = "psapi")]
extern "system" {
    fn GetProcessMemoryInfo(
        process: Handle,
        counters: *mut ProcessMemoryCountersEx,
        size: u32,
    ) -> i32;
}

struct OwnedHandle(Handle);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

pub struct ProcessWatch {
    process: OwnedHandle,
}

pub(crate) fn diagnostic_process_alive(pid: u32, identity: &str) -> io::Result<Option<bool>> {
    let Ok(expected) = identity.parse::<u64>() else {
        return Ok(None);
    };
    let Some(process) = open_process(pid, SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION)? else {
        return Ok(Some(false));
    };
    if process_creation_ticks(&process)? != expected {
        return Ok(Some(false));
    }
    process_wait_result(unsafe { WaitForSingleObject(process.0, 0) }).map(Some)
}

pub(crate) fn diagnostic_process_id_alive(pid: u32) -> io::Result<Option<bool>> {
    let Some(process) = open_process(pid, SYNCHRONIZE)? else {
        return Ok(Some(false));
    };
    process_wait_result(unsafe { WaitForSingleObject(process.0, 0) }).map(Some)
}

fn open_diagnostic_output(path: &std::path::Path) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let metadata = fs::symlink_metadata(path)?;
    if crate::managed::is_link_or_reparse(&metadata) || !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "diagnostic output is a reparse point or not a file",
        ));
    }
    let file = OpenOptions::new()
        .append(true)
        .share_mode(0x1 | 0x2)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if file.metadata()?.file_attributes() & 0x400 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "diagnostic output handle is a reparse point",
        ));
    }
    Ok(file)
}

impl ProcessWatch {
    pub fn open(pid: u32) -> io::Result<Self> {
        if pid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid process PID 0",
            ));
        }
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            process: OwnedHandle(handle),
        })
    }

    pub fn is_alive(&self) -> io::Result<bool> {
        process_wait_result(unsafe { WaitForSingleObject(self.process.0, 0) })
    }
}

fn process_wait_result(result: u32) -> io::Result<bool> {
    match result {
        WAIT_OBJECT_0 => Ok(false),
        WAIT_TIMEOUT => Ok(true),
        WAIT_FAILED => Err(io::Error::last_os_error()),
        result => Err(io::Error::other(format!(
            "WaitForSingleObject returned unexpected result {result}"
        ))),
    }
}

pub fn console_owner_pid(port: u16) -> io::Result<Option<u32>> {
    listener_owner_pid(port)
}

pub fn tcp_listener_image(port: u16) -> io::Result<Option<(u32, PathBuf)>> {
    let Some(pid) = listener_owner_pid(port)? else {
        return Ok(None);
    };
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _process = OwnedHandle(process);
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    path.truncate(len as usize);
    Ok(Some((
        pid,
        PathBuf::from(std::ffi::OsString::from_wide(&path)),
    )))
}

fn listener_owner_pid(port: u16) -> io::Result<Option<u32>> {
    let mut size = 0;
    let result = unsafe {
        GetExtendedTcpTable(
            ptr::null_mut(),
            &mut size,
            0,
            AF_INET,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if result != ERROR_INSUFFICIENT_BUFFER || size == 0 {
        return Err(io::Error::other(format!(
            "GetExtendedTcpTable size query failed ({result})"
        )));
    }
    let words = size.div_ceil(size_of::<usize>() as u32) as usize;
    let mut storage = vec![0usize; words];
    let result = unsafe {
        GetExtendedTcpTable(
            storage.as_mut_ptr().cast(),
            &mut size,
            0,
            AF_INET,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if result != 0 {
        return Err(io::Error::other(format!(
            "GetExtendedTcpTable failed ({result})"
        )));
    }
    let table = storage.as_ptr().cast::<TcpTableOwnerPid>();
    let count = unsafe { (*table).count as usize };
    let rows = unsafe { ptr::addr_of!((*table).rows).cast::<TcpRowOwnerPid>() };
    let mut owners = Vec::new();
    for index in 0..count {
        let row = unsafe { &*rows.add(index) };
        let local = Ipv4Addr::from(row.local_addr.to_ne_bytes());
        if row.state == MIB_TCP_STATE_LISTEN
            && u16::from_be(row.local_port as u16) == port
            && (local.is_loopback() || local.is_unspecified())
        {
            owners.push(row.owning_pid);
        }
    }
    owners.sort_unstable();
    owners.dedup();
    match owners.as_slice() {
        [] => Ok(None),
        [pid] => Ok(Some(*pid)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("TCP listener port {port} has multiple process owners"),
        )),
    }
}

fn process_tree() -> io::Result<HashMap<u32, (u32, u32)>> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let _snapshot = OwnedHandle(snapshot);
    let mut entry: ProcessEntry32W = unsafe { zeroed() };
    entry.size = size_of::<ProcessEntry32W>() as u32;
    if unsafe { Process32FirstW(snapshot, &mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut processes = HashMap::new();
    loop {
        processes.insert(
            entry.process_id,
            (entry.parent_process_id, entry.thread_count),
        );
        if unsafe { Process32NextW(snapshot, &mut entry) } == 0 {
            break;
        }
    }
    Ok(processes)
}

pub fn process_parent_pid(pid: u32) -> io::Result<Option<u32>> {
    let processes = process_tree()?;
    let parent = processes
        .get(&pid)
        .map(|(parent, _)| *parent)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("process {pid} unavailable"),
            )
        })?;
    Ok((parent != 0 && parent != pid).then_some(parent))
}

pub fn shutdown_helper_pids(pid: u32, deadline: Instant) -> io::Result<Vec<u32>> {
    let target = pid.to_string();
    let script = format!(
        "$ErrorActionPreference='Stop'; $target='{target}'; Get-CimInstance Win32_Process | Where-Object {{ $_.Name -ieq 'emulator.exe' -and $_.CommandLine -match ('(?:^|\\s)-kill\\s+' + [regex]::Escape($target) + '(?:\\s|$)') }} | ForEach-Object {{ $_.ProcessId }}"
    );
    let mut command = Command::new("powershell");
    command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    parse_shutdown_helper_pids(&run_shutdown_helper(command, deadline)?)
}

static HELPER_OUTPUT_ID: AtomicU64 = AtomicU64::new(0);

struct HelperOutputDir(PathBuf);

impl HelperOutputDir {
    fn new(deadline: Instant) -> io::Result<Self> {
        loop {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Emulator shutdown helper deadline expired during output setup",
                ));
            }
            let id = HELPER_OUTPUT_ID.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("emutrim-helper-{}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn cleanup(&self) -> io::Result<()> {
        let mut first_error = None;
        for path in [self.0.join("stdout"), self.0.join("stderr"), self.0.clone()] {
            let result = if path == self.0 {
                fs::remove_dir(&path)
            } else {
                fs::remove_file(&path)
            };
            if let Err(error) = result {
                if error.kind() != io::ErrorKind::NotFound && first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Drop for HelperOutputDir {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

fn run_shutdown_helper(command: Command, deadline: Instant) -> io::Result<Vec<u8>> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Emulator shutdown helper deadline expired",
        ));
    }
    let output_dir = HelperOutputDir::new(deadline)?;
    run_shutdown_helper_in(command, deadline, output_dir)
}

fn run_shutdown_helper_in(
    command: Command,
    deadline: Instant,
    output_dir: HelperOutputDir,
) -> io::Result<Vec<u8>> {
    let stdout_path = output_dir.0.join("stdout");
    let stderr_path = output_dir.0.join("stderr");
    let stdout = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stdout_path)?;
    let stderr = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stderr_path)?;
    let spawned = spawn_owned_helper(&command, &stdout, &stderr, deadline);
    drop(command);
    drop(stdout);
    drop(stderr);
    let result = (|| {
        let mut child = spawned?;
        let status = wait_for_shutdown_helper(&mut child, deadline)?;
        if status != 0 {
            let stderr = fs::read(&stderr_path)?;
            return Err(io::Error::other(format!(
                "failed to inspect Emulator shutdown helper processes ({status}): {}",
                String::from_utf8_lossy(&stderr).trim()
            )));
        }
        fs::read(stdout_path)
    })();
    match (result, output_dir.cleanup()) {
        (Ok(output), Ok(())) => Ok(output),
        (Err(primary), Ok(())) => Err(primary),
        (Ok(_), Err(cleanup)) => Err(io::Error::new(
            cleanup.kind(),
            format!("helper output cleanup failed: {cleanup}"),
        )),
        (Err(primary), Err(cleanup)) => Err(io::Error::new(
            primary.kind(),
            format!("{primary}; helper output cleanup failed: {cleanup}"),
        )),
    }
}

fn wait_for_shutdown_helper(child: &mut OwnedHelper, deadline: Instant) -> io::Result<u32> {
    loop {
        if Instant::now() >= deadline {
            let error = io::Error::new(
                io::ErrorKind::TimedOut,
                "Emulator shutdown helper inspection timed out",
            );
            return Err(cleanup_shutdown_helper(child, error));
        }
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(error) => return Err(cleanup_shutdown_helper(child, error)),
        }
        thread::sleep(
            Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn cleanup_shutdown_helper(child: &mut OwnedHelper, primary: io::Error) -> io::Error {
    cleanup_shutdown_helper_until(child, primary, Instant::now() + Duration::from_secs(1))
}

fn cleanup_shutdown_helper_until(
    child: &mut OwnedHelper,
    primary: io::Error,
    cleanup_deadline: Instant,
) -> io::Error {
    let cleanup = match child.try_wait() {
        Ok(Some(_)) => Ok(()),
        _ => {
            if let Err(error) = child.close_job() {
                return io::Error::new(primary.kind(), format!("{primary}; helper cleanup failed: job close failed: {error}; exit unconfirmed"));
            }
            loop {
                if Instant::now() >= cleanup_deadline {
                    break Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "owned helper exit unconfirmed after job-close termination request",
                    ));
                }
                match child.try_wait() {
                    Ok(Some(_)) => break Ok(()),
                    Ok(None) if Instant::now() < cleanup_deadline => {
                        thread::sleep(
                            Duration::from_millis(20)
                                .min(cleanup_deadline.saturating_duration_since(Instant::now())),
                        );
                    }
                    Ok(None) => {
                        break Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "owned helper exit unconfirmed after job-close termination request",
                        ));
                    }
                    Err(error) => break Err(error),
                }
            }
        }
    };
    match cleanup {
        Ok(()) => primary,
        Err(error) => io::Error::new(
            primary.kind(),
            format!("{primary}; helper cleanup failed: {error}; exit unconfirmed"),
        ),
    }
}

fn parse_shutdown_helper_pids(output: &[u8]) -> io::Result<Vec<u32>> {
    let text = std::str::from_utf8(output)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "helper PIDs are not UTF-8"))?;
    let mut pids = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let pid = line
            .parse::<u32>()
            .ok()
            .filter(|pid| *pid != 0)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "malformed helper PID output")
            })?;
        pids.push(pid);
    }
    pids.sort_unstable();
    pids.dedup();
    Ok(pids)
}

pub fn belongs_to_launch(owner_pid: u32, launch_pid: u32) -> io::Result<bool> {
    let processes = process_tree()?;
    Ok(is_descendant_or_same(owner_pid, launch_pid, &processes))
}

fn is_descendant_or_same(
    owner_pid: u32,
    launch_pid: u32,
    processes: &HashMap<u32, (u32, u32)>,
) -> bool {
    let mut current = owner_pid;
    for _ in 0..processes.len() {
        if current == launch_pid {
            return true;
        }
        let Some((parent, _)) = processes.get(&current) else {
            return false;
        };
        if *parent == current || *parent == 0 {
            return false;
        }
        current = *parent;
    }
    false
}

/// Terminates live descendants of `launch_pid`, which the caller must keep pinned with an open
/// process handle. Every ancestry link is checked after the processes are pinned, and parents
/// must be created no later than their children, so stale or reused parent PIDs never match.
pub fn terminate_launch_descendants(launch_pid: u32, timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    let launch = open_process(launch_pid, PROCESS_QUERY_LIMITED_INFORMATION)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("launch process {launch_pid} unavailable"),
        )
    })?;
    let launch_created = process_creation_ticks(&launch)?;
    let mut errors = Vec::new();
    let mut pinned = HashMap::new();
    let candidates = process_tree()?;
    for &pid in candidates.keys() {
        if pid == launch_pid || !is_descendant_or_same(pid, launch_pid, &candidates) {
            continue;
        }
        match open_process(
            pid,
            PROCESS_TERMINATE | SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
        ) {
            Ok(Some(process)) => match process_creation_ticks(&process) {
                Ok(created) => {
                    pinned.insert(pid, (process, created));
                }
                Err(error) => errors.push(format!("cannot inspect process {pid}: {error}")),
            },
            Ok(None) => {}
            Err(error) => errors.push(format!("cannot open process {pid}: {error}")),
        }
    }
    let parents = process_tree()?
        .into_iter()
        .map(|(pid, (parent, _))| (pid, parent))
        .collect();
    let created = pinned
        .iter()
        .map(|(pid, (_, created))| (*pid, *created))
        .collect();
    let owned = owned_descendants(launch_pid, launch_created, &parents, &created);
    for pid in &owned {
        let process = &pinned[pid].0;
        if unsafe { TerminateProcess(process.0, 1) } == 0 {
            let error = io::Error::last_os_error();
            if process_wait_result(unsafe { WaitForSingleObject(process.0, 0) })? {
                errors.push(format!("cannot terminate process {pid}: {error}"));
            }
        }
    }
    let mut alive = Vec::new();
    for pid in &owned {
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(u128::from(u32::MAX - 1)) as u32;
        if process_wait_result(unsafe { WaitForSingleObject(pinned[pid].0 .0, wait) })? {
            alive.push(pid.to_string());
        }
    }
    if !alive.is_empty() {
        errors.push(format!(
            "launch descendant process(es) {} still running",
            alive.join(", ")
        ));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(errors.join("; ")))
    }
}

#[cfg(test)]
pub(crate) fn child_pids(pid: u32) -> io::Result<Vec<u32>> {
    Ok(process_tree()?
        .into_iter()
        .filter(|(child, (parent, _))| *parent == pid && *child != pid)
        .map(|(child, _)| child)
        .collect())
}

fn open_process(pid: u32, access: u32) -> io::Result<Option<OwnedHandle>> {
    let handle = unsafe { OpenProcess(access, 0, pid) };
    if !handle.is_null() {
        return Ok(Some(OwnedHandle(handle)));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
        Ok(None)
    } else {
        Err(error)
    }
}

fn process_creation_ticks(process: &OwnedHandle) -> io::Result<u64> {
    let mut creation: FileTime = unsafe { zeroed() };
    let mut exit: FileTime = unsafe { zeroed() };
    let mut kernel: FileTime = unsafe { zeroed() };
    let mut user: FileTime = unsafe { zeroed() };
    if unsafe { GetProcessTimes(process.0, &mut creation, &mut exit, &mut kernel, &mut user) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(filetime_ticks(&creation))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PriorProcessState {
    Absent,
    Reused,
    Exited,
    Running,
}

pub(crate) fn observe_prior_process(
    pid: u32,
    creation_ticks: u64,
) -> io::Result<PriorProcessState> {
    if pid == 0 || creation_ticks == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "prior process identity is incomplete",
        ));
    }
    let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE)? else {
        return Ok(PriorProcessState::Absent);
    };
    if process_creation_ticks(&process)? != creation_ticks {
        return Ok(PriorProcessState::Reused);
    }
    match unsafe { WaitForSingleObject(process.0, 0) } {
        0 => Ok(PriorProcessState::Exited),
        0x102 => Ok(PriorProcessState::Running),
        _ => Err(io::Error::last_os_error()),
    }
}

fn process_identity_matches(
    expected_pid: u32,
    expected_creation: u64,
    actual_pid: u32,
    actual_creation: u64,
) -> bool {
    expected_pid == actual_pid && expected_creation == actual_creation
}

fn owned_descendants(
    launch_pid: u32,
    launch_created: u64,
    parents: &HashMap<u32, u32>,
    created: &HashMap<u32, u64>,
) -> Vec<u32> {
    let mut owned: Vec<u32> = created
        .keys()
        .copied()
        .filter(|&pid| {
            let mut current = pid;
            for _ in 0..=created.len() {
                let (Some(&parent), Some(&current_created)) =
                    (parents.get(&current), created.get(&current))
                else {
                    return false;
                };
                let parent_created = if parent == launch_pid {
                    launch_created
                } else if let Some(&parent_created) = created.get(&parent) {
                    parent_created
                } else {
                    return false;
                };
                if parent_created > current_created {
                    return false;
                }
                if parent == launch_pid {
                    return true;
                }
                current = parent;
            }
            false
        })
        .collect();
    owned.sort_unstable();
    owned
}

fn filetime_ticks(value: &FileTime) -> u64 {
    (u64::from(value.high) << 32) | u64::from(value.low)
}

fn cpu_seconds(kernel_ticks: u64, user_ticks: u64) -> f64 {
    (kernel_ticks + user_ticks) as f64 / 10_000_000.0
}

pub fn process_sample(pid: u32) -> io::Result<ProcessSample> {
    let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)? else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("process {pid} absent"),
        ));
    };
    let mut code = 0;
    if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if code != STILL_ACTIVE {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("process {pid} exited"),
        ));
    }
    let mut creation: FileTime = unsafe { zeroed() };
    let mut exit: FileTime = unsafe { zeroed() };
    let mut kernel: FileTime = unsafe { zeroed() };
    let mut user: FileTime = unsafe { zeroed() };
    if unsafe { GetProcessTimes(process.0, &mut creation, &mut exit, &mut kernel, &mut user) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut memory: ProcessMemoryCountersEx = unsafe { zeroed() };
    memory.cb = size_of::<ProcessMemoryCountersEx>() as u32;
    if unsafe { GetProcessMemoryInfo(process.0, &mut memory, memory.cb) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ProcessSample {
        start: format!("win-creation:{}", filetime_ticks(&creation)),
        cpu_seconds: cpu_seconds(filetime_ticks(&kernel), filetime_ticks(&user)),
        resident_bytes: memory.working_set_size as u64,
    })
}

pub fn process_stats(pid: u32) -> io::Result<ProcessStats> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _handle = OwnedHandle(handle);

    let mut memory = ProcessMemoryCountersEx {
        cb: size_of::<ProcessMemoryCountersEx>() as u32,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
        private_usage: 0,
    };
    if unsafe {
        GetProcessMemoryInfo(
            handle,
            &mut memory,
            size_of::<ProcessMemoryCountersEx>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    let mut creation: FileTime = unsafe { zeroed() };
    let mut exit: FileTime = unsafe { zeroed() };
    let mut kernel: FileTime = unsafe { zeroed() };
    let mut user: FileTime = unsafe { zeroed() };
    if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let processes = process_tree()?;
    let thread_count = processes
        .get(&pid)
        .map(|(_, threads)| *threads)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "process exited during sampling"))?;
    let mut handles = 0;
    let handle_count =
        (unsafe { GetProcessHandleCount(handle, &mut handles) } != 0).then_some(handles);

    Ok(ProcessStats {
        pid,
        working_set_bytes: memory.working_set_size as u64,
        private_bytes: memory.private_usage as u64,
        cpu_seconds: cpu_seconds(filetime_ticks(&kernel), filetime_ticks(&user)),
        thread_count,
        handle_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::ops::Deref;
    use std::path::Path;

    struct TerminateTestJob(PersistentJob);

    impl Deref for TerminateTestJob {
        type Target = PersistentJob;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl Drop for TerminateTestJob {
        fn drop(&mut self) {
            let _ = self.0.terminate(99);
        }
    }

    #[test]
    fn persistent_named_job_survives_creator_exit_with_member_descendant() {
        let owner = spawn_test_job_owner(30_000);
        assert!(
            owner.status.success(),
            "owner helper failed: stdout={} stderr={}",
            String::from_utf8_lossy(&owner.stdout),
            String::from_utf8_lossy(&owner.stderr)
        );
        let output = String::from_utf8_lossy(&owner.stdout);
        let generation = output
            .lines()
            .find_map(|line| line.strip_prefix("JOB_GENERATION="))
            .expect("owner helper did not report Job generation");
        let name = format!("Local\\EmuTrim-v1-{generation}");
        let member_pid = output
            .lines()
            .find_map(|line| line.strip_prefix("MEMBER_PID="))
            .expect("owner helper did not report member PID")
            .parse::<u32>()
            .unwrap();

        let job = TerminateTestJob(PersistentJob::open_existing(generation).unwrap());
        assert_eq!(job.name(), name);
        assert!(
            job.contains_process(member_pid).unwrap(),
            "reopened Job does not own exact member PID"
        );
        let member = open_process(member_pid, PROCESS_QUERY_LIMITED_INFORMATION)
            .unwrap()
            .unwrap();
        let member_creation = process_creation_ticks(&member).unwrap();

        let descendant_pid = wait_for_descendant_pid(&name);
        assert!(
            job.contains_process(descendant_pid).unwrap(),
            "exact descendant PID is not in reopened Job"
        );
        assert_ne!(descendant_pid, member_pid);
        let descendant = open_process(descendant_pid, PROCESS_QUERY_LIMITED_INFORMATION)
            .unwrap()
            .unwrap();
        let descendant_creation = process_creation_ticks(&descendant).unwrap();
        assert_ne!(descendant_creation, member_creation);
        let listener = JobProcessIdentity {
            process: descendant,
            pid: descendant_pid,
            creation_ticks: descendant_creation,
        };
        assert!(
            listener.belongs_to(&job).unwrap(),
            "member descendant should be owned by the exact reopened Job"
        );

        let unrelated = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_unrelated_helper",
                "--nocapture",
            ])
            .env("ET22_JOB_UNRELATED", "1")
            .env("ET22_JOB_SLEEP_MS", "30000")
            .spawn()
            .unwrap();
        assert!(
            !job.contains_process(unrelated.id()).unwrap(),
            "unrelated process was reported in exact Job"
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let active_processes = job.active_process_count().unwrap();
            assert!(active_processes >= 1, "reopened Job lost its active member");
            if active_processes >= 2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Job member descendant did not join"
            );
            thread::sleep(Duration::from_millis(20));
        }

        let mut unrelated = unrelated;
        let _ = unrelated.kill();
        let _ = unrelated.wait();
        let _ = job.terminate(99);
        let cleanup_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if job.active_process_count().unwrap() == 0 {
                break;
            }
            assert!(Instant::now() < cleanup_deadline);
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn persistent_named_job_naturally_quiesces_and_disappears() {
        let owner = spawn_test_job_owner(1200);
        assert!(
            owner.status.success(),
            "{}",
            String::from_utf8_lossy(&owner.stderr)
        );
        let output = String::from_utf8_lossy(&owner.stdout);
        let generation = output
            .lines()
            .find_map(|line| line.strip_prefix("JOB_GENERATION="))
            .unwrap();
        let job = PersistentJob::open_existing(generation).unwrap();
        let name = job.name().to_owned();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut observed_active = false;
        loop {
            let active = job.active_process_count().unwrap();
            observed_active |= active > 0;
            if active == 0 {
                assert!(observed_active, "Job never reported an active process");
                break;
            }
            assert!(Instant::now() < deadline, "Job did not naturally quiesce");
            thread::sleep(Duration::from_millis(10));
        }
        drop(job);
        let wide_name = wide(std::ffi::OsStr::new(&name)).unwrap();
        let missing = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide_name.as_ptr()) };
        assert!(missing.is_null(), "quiescent Job name remained openable");
        let error = unsafe { GetLastError() };
        assert_eq!(
            error, ERROR_FILE_NOT_FOUND,
            "expected ERROR_FILE_NOT_FOUND after quiescence"
        );
    }

    #[test]
    fn persistent_named_job_collision_is_refused() {
        let generation = "0123456789abcdef0123456789abcdef";
        let first = PersistentJob::create_for_generation(generation).unwrap();
        let duplicate = PersistentJob::create_for_generation(generation);
        let error = match duplicate {
            Ok(_) => panic!("preexisting Job generation was adopted"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        if error.raw_os_error().is_some() {
            assert_eq!(error.raw_os_error(), Some(ERROR_ACCESS_DENIED));
        }
        drop(first);
    }

    #[test]
    fn persistent_job_creation_and_reopen_close_all_handles() {
        const NAME: &str =
            "platform::windows::tests::persistent_job_creation_and_reopen_close_all_handles";
        const CHILD_ENV: &str = "EMUTRIM_TEST_ISOLATED_JOB_HANDLE_COUNT";
        if std::env::var_os(CHILD_ENV).is_none() {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--test-threads=1", "--nocapture"])
                .env(CHILD_ENV, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "isolated handle-count test failed:\n{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            print!("{}", String::from_utf8_lossy(&output.stdout));
            return;
        }
        let process = unsafe { GetCurrentProcess() };
        let mut baseline = 0;
        assert_ne!(unsafe { GetProcessHandleCount(process, &mut baseline) }, 0);
        for _ in 0..32 {
            let job = PersistentJob::create_unique().unwrap();
            let reopened = PersistentJob::open_existing(job.generation()).unwrap();
            assert_eq!(job.name(), reopened.name());
            drop(reopened);
            drop(job);
        }
        let own_handles = || {
            let mut handles = 0;
            (unsafe { GetProcessHandleCount(process, &mut handles) } != 0).then_some(handles)
        };
        let mut leaked = false;
        for _ in 0..10 {
            let current = own_handles().unwrap();
            if current <= baseline + 1 {
                leaked = false;
                break;
            }
            leaked = true;
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!leaked, "persistent Job handles leaked");
    }

    #[test]
    fn persistent_job_generation_and_environment_are_strict() {
        let job = PersistentJob::create_unique().unwrap();
        assert_eq!(job.generation().len(), 32);
        assert!(valid_generation(job.generation()));
        assert_eq!(
            job.name(),
            format!("Local\\EmuTrim-v1-{}", job.generation())
        );
        for generation in ["", "0123456789ABCDEF0123456789ABCDEF", "../name"] {
            assert!(PersistentJob::open_existing(generation).is_err());
        }

        let mut command = Command::new("emulator.exe");
        command.env("pAtH", "ET22_PATH").env_remove("COMSPEC");
        let block = environment_block(&command).unwrap();
        let entries = environment_entries(&block);
        let paths: Vec<_> = entries
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("PATH"))
            .collect();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].1, "ET22_PATH");
        assert!(!entries
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case("COMSPEC")));
    }

    fn environment_entries(block: &[u16]) -> Vec<(String, String)> {
        block
            .split(|unit| *unit == 0)
            .filter(|entry| !entry.is_empty())
            .filter_map(|entry| {
                let skip = usize::from(entry.first() == Some(&(b'=' as u16)));
                let split = entry
                    .iter()
                    .enumerate()
                    .skip(skip)
                    .find_map(|(index, unit)| (*unit == b'=' as u16).then_some(index))?;
                Some((
                    String::from_utf16(&entry[..split]).unwrap(),
                    String::from_utf16(&entry[split + 1..]).unwrap(),
                ))
            })
            .collect()
    }

    fn spawn_test_job_owner(sleep_ms: u64) -> std::process::Output {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_owner_helper",
                "--nocapture",
            ])
            .env("ET22_JOB_OWNER", "1")
            .env("ET22_JOB_MEMBER", "1")
            .env("ET22_JOB_DESCENDANT", "1")
            .env("ET22_JOB_SLEEP_MS", sleep_ms.to_string())
            .output()
            .unwrap()
    }

    fn descendant_pid_path(name: &str) -> PathBuf {
        let unique = name.rsplit('\\').next().unwrap();
        std::env::temp_dir().join(format!("{unique}.pid"))
    }

    fn publish_descendant_pid(path: &Path, pid: u32) -> io::Result<()> {
        if pid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "PID must be nonzero",
            ));
        }
        let id = HELPER_OUTPUT_ID.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_extension(format!("pid.{}.{}.tmp", std::process::id(), id));
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            write!(file, "{pid}")?;
            file.sync_all()?;
            drop(file);
            fs::hard_link(&temp, path)
        })();
        let cleanup = fs::remove_file(temp);
        result.and(cleanup)
    }

    fn try_read_descendant_pid(path: &Path) -> io::Result<Option<u32>> {
        let content = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if content.is_empty() || !content.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "published PID marker is malformed",
            ));
        }
        let pid = content
            .parse::<u32>()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if pid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "published PID marker is zero",
            ));
        }
        fs::remove_file(path)?;
        Ok(Some(pid))
    }

    fn read_descendant_pid(path: &Path, deadline: Instant) -> u32 {
        loop {
            match try_read_descendant_pid(path) {
                Ok(Some(pid)) => return pid,
                Ok(None) => {}
                Err(error) => panic!("{error}"),
            }
            assert!(
                Instant::now() < deadline,
                "descendant PID marker was not published before deadline"
            );
            thread::yield_now();
        }
    }

    fn unique_marker_dir() -> PathBuf {
        std::env::temp_dir().join(format!(
            "emutrim-pid-{}-{}",
            std::process::id(),
            HELPER_OUTPUT_ID.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn descendant_pid_marker_validates_deadline_content_and_cleanup() {
        let dir = unique_marker_dir();
        fs::create_dir(&dir).unwrap();
        let path = dir.join("marker.pid");
        assert_eq!(try_read_descendant_pid(&path).unwrap(), None);
        for content in ["", "12x", " 12", "12\n", "not-a-pid", "0"] {
            fs::write(&path, content).unwrap();
            assert_eq!(
                try_read_descendant_pid(&path).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
            fs::remove_file(&path).unwrap();
        }
        let expired = Instant::now();
        assert!(std::panic::catch_unwind(|| read_descendant_pid(&path, expired)).is_err());
        publish_descendant_pid(&path, 42).unwrap();
        assert_eq!(
            read_descendant_pid(&path, Instant::now() + Duration::from_secs(1)),
            42
        );
        assert!(!path.exists());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn descendant_pid_marker_refuses_duplicate_publication() {
        let dir = unique_marker_dir();
        fs::create_dir(&dir).unwrap();
        let path = dir.join("marker.pid");
        publish_descendant_pid(&path, 42).unwrap();
        assert_eq!(
            publish_descendant_pid(&path, 43).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "42");
        fs::remove_file(&path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn descendant_pid_marker_concurrent_reader_observes_complete_publication() {
        let dir = unique_marker_dir();
        fs::create_dir(&dir).unwrap();
        let path = dir.join("marker.pid");
        let reader_path = path.clone();
        let reader = thread::spawn(move || {
            read_descendant_pid(&reader_path, Instant::now() + Duration::from_secs(5))
        });
        publish_descendant_pid(&path, 4242).unwrap();
        assert_eq!(reader.join().unwrap(), 4242);
        assert!(!path.exists());
        fs::remove_dir(dir).unwrap();
    }

    fn wait_for_descendant_pid(name: &str) -> u32 {
        read_descendant_pid(
            &descendant_pid_path(name),
            Instant::now() + Duration::from_secs(5),
        )
    }

    fn wait_for_owned_process(child: &OwnedProcess) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(exit_code) = child.try_wait().unwrap() {
                return exit_code;
            }
            assert!(Instant::now() < deadline, "test process did not exit");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn diagnostic_tail_retains_small_content_exactly() {
        let mut tail = DiagnosticTail::new();
        tail.push(b"small output\n");
        assert_eq!(tail.render().as_deref(), Some("small output\n"));
    }

    #[test]
    fn diagnostic_tail_discards_oldest_bytes_at_capacity() {
        let mut tail = DiagnosticTail::new();
        tail.push(&vec![b'a'; DIAGNOSTIC_TAIL_CAPACITY]);
        tail.push(b"newest");
        assert_eq!(tail.bytes.len(), DIAGNOSTIC_TAIL_CAPACITY);
        assert_eq!(&tail.bytes[tail.bytes.len() - 6..], b"newest");
        assert_eq!(tail.bytes[0], b'a');
    }

    #[test]
    fn diagnostic_tail_render_is_smaller_than_retained_ring() {
        let mut tail = DiagnosticTail::new();
        tail.push(&vec![b'x'; DIAGNOSTIC_TAIL_CAPACITY]);
        let rendered = tail.render().unwrap();
        assert_eq!(rendered.len(), DIAGNOSTIC_RENDER_LIMIT);
        assert!(rendered.bytes().all(|byte| byte == b'x'));
    }

    #[test]
    fn diagnostic_tail_sanitizes_controls_and_invalid_utf8() {
        let mut tail = DiagnosticTail::new();
        tail.push(b"bad\xff\x1b\nline\tend");
        assert_eq!(
            tail.render().as_deref(),
            Some("bad\u{fffd}\u{fffd}\nline\tend")
        );
    }

    #[test]
    fn resume_suspended_thread_accepts_exact_initial_suspend_count() {
        let calls = std::cell::Cell::new(0);
        resume_suspended_thread_with(|| {
            calls.set(calls.get() + 1);
            Ok(1)
        })
        .unwrap();
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn resume_suspended_thread_rejects_api_failure() {
        let calls = std::cell::Cell::new(0);
        let error = resume_suspended_thread_with(|| {
            calls.set(calls.get() + 1);
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected ResumeThread failure",
            ))
        })
        .unwrap_err();
        assert_eq!(calls.get(), 1);
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "injected ResumeThread failure");
    }

    #[test]
    fn resume_suspended_thread_rejects_unexpected_prior_count() {
        let error = resume_suspended_thread_with(|| Ok(0)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error
            .to_string()
            .contains("unexpected prior suspend count 0"));
        let error = resume_suspended_thread_with(|| Ok(2)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error
            .to_string()
            .contains("unexpected prior suspend count 2"));
    }

    #[test]
    fn failed_launch_cleanup_preserves_primary_error_after_successful_cleanup() {
        let calls = std::cell::Cell::new(0);
        let primary = io::Error::new(io::ErrorKind::TimedOut, "primary failure");
        let error = failed_launch_cleanup_with(primary, "ResumeThread", || {
            calls.set(calls.get() + 1);
            Ok(())
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "primary failure");
    }

    #[test]
    fn failed_launch_cleanup_reports_uncertainty_once_without_replacing_primary_error() {
        let calls = std::cell::Cell::new(0);
        let primary = io::Error::new(io::ErrorKind::NotFound, "primary failure");
        let error = failed_launch_cleanup_with(primary, "process identity", || {
            calls.set(calls.get() + 1);
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "access denied",
            ))
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            error.to_string(),
            "primary failure; Job cleanup uncertain after process identity: access denied"
        );
    }

    #[test]
    fn spawn_in_job_resumes_and_completes_owned_synthetic_process() {
        let job = PersistentJob::create_unique().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_diagnostic_child",
                "--nocapture",
            ])
            .env("ET22_DIAGNOSTIC_CHILD", "1");
        let child = spawn_in_job(command, &job, false, None).unwrap();
        assert!(job.contains_process(child.pid).unwrap());
        assert_eq!(wait_for_owned_process(&child), 7);
        assert_eq!(child.active_job_processes().unwrap(), 0);
    }

    #[test]
    fn persistent_job_diagnostics_capture_both_streams_and_exact_exit() {
        let job = PersistentJob::create_unique().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_diagnostic_child",
                "--nocapture",
            ])
            .env("ET22_DIAGNOSTIC_CHILD", "1");
        let child = spawn_in_job(command, &job, true, None).unwrap();
        assert!(job.contains_open_process(&child.process).unwrap());
        let exit_code = wait_for_owned_process(&child);
        let deadline = Instant::now() + Duration::from_secs(5);
        let tail = loop {
            if let Some(tail) = child.diagnostic_tail() {
                if tail.contains("ET22_STDOUT_SENTINEL") && tail.contains("ET22_STDERR_SENTINEL") {
                    break tail;
                }
            }
            assert!(
                Instant::now() < deadline,
                "diagnostic output was not drained"
            );
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(exit_code, 7, "captured output: {tail}");
        assert!(tail.contains("ET22_STDOUT_SENTINEL"));
        assert!(tail.contains("ET22_STDERR_SENTINEL"));
        assert!(tail.len() <= DIAGNOSTIC_RENDER_LIMIT);
    }

    #[test]
    fn persistent_job_diagnostic_child() {
        if std::env::var_os("ET22_DIAGNOSTIC_CHILD").is_none() {
            return;
        }
        use std::io::Write;
        let mut stdout = std::io::stdout().lock();
        for _ in 0..20_000 {
            stdout.write_all(b"ET22_DIAGNOSTIC_FILL\n").unwrap();
        }
        stdout.write_all(b"ET22_STDOUT_SENTINEL\n").unwrap();
        drop(stdout);
        let mut stderr = std::io::stderr().lock();
        stderr.write_all(b"ET22_STDERR_SENTINEL\n").unwrap();
        stderr.flush().unwrap();
        std::process::exit(7);
    }

    #[test]
    fn persistent_job_unicode_argument_child() {
        if std::env::var_os("ET22_UNICODE_CHILD").is_none() {
            return;
        }
        let expected = "argument with spaces and quotes: \"雪\"";
        assert_eq!(std::env::var("ET22_UNICODE_VALUE").unwrap(), "Żółć 東京");
        assert_eq!(std::env::args().nth(4).as_deref(), Some(expected));
        std::process::exit(0);
    }

    #[test]
    fn spawn_in_job_preserves_unicode_environment_and_quoted_argument() {
        let job = PersistentJob::create_unique().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_unicode_argument_child",
                "--nocapture",
                "argument with spaces and quotes: \"雪\"",
            ])
            .env("ET22_UNICODE_CHILD", "1")
            .env("ET22_UNICODE_VALUE", "Żółć 東京");
        let child = spawn_in_job(command, &job, false, None).unwrap();
        assert!(job.contains_process(child.pid).unwrap());
        assert_eq!(wait_for_owned_process(&child), 0);
        assert_eq!(child.active_job_processes().unwrap(), 0);
    }

    #[test]
    fn repeated_spawn_in_job_releases_process_and_job_handles() {
        const NAME: &str =
            "platform::windows::tests::repeated_spawn_in_job_releases_process_and_job_handles";
        const CHILD_ENV: &str = "EMUTRIM_TEST_ISOLATED_SPAWN_HANDLE_COUNT";
        if std::env::var_os(CHILD_ENV).is_none() {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--test-threads=1", "--nocapture"])
                .env(CHILD_ENV, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "isolated spawn handle-count test failed:\n{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            print!("{}", String::from_utf8_lossy(&output.stdout));
            return;
        }

        fn handle_count() -> u32 {
            let mut count = 0;
            assert_ne!(
                unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) },
                0
            );
            count
        }

        let cold = handle_count();
        let status = Command::new(helper_executable(std::ffi::OsStr::new("cmd")).unwrap())
            .args(["/d", "/c", "exit 0"])
            .status()
            .unwrap();
        assert!(status.success());
        let baseline = handle_count();
        for _ in 0..8 {
            let job = PersistentJob::create_unique().unwrap();
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "platform::windows::tests::persistent_job_diagnostic_child",
                    "--nocapture",
                ])
                .env("ET22_DIAGNOSTIC_CHILD", "1");
            let child = spawn_in_job(command, &job, false, None).unwrap();
            assert!(job.contains_process(child.pid).unwrap());
            assert_eq!(wait_for_owned_process(&child), 7);
            assert_eq!(child.active_job_processes().unwrap(), 0);
        }
        let after = handle_count();
        assert!(
            after <= baseline + 4,
            "synthetic spawn handle count grew from {baseline} to {after} after cold count {cold}"
        );
    }

    #[test]
    fn spawn_in_job_rejects_invalid_executable_without_creating_a_child() {
        let job = PersistentJob::create_unique().unwrap();
        let command = Command::new(
            std::env::temp_dir().join("emutrim-et22-missing-synthetic-executable.exe"),
        );
        let error = match spawn_in_job(command, &job, false, None) {
            Ok(_) => panic!("invalid executable unexpectedly launched"),
            Err(error) => error,
        };
        assert!(error
            .to_string()
            .contains("CreateProcessW in persistent Job"));
        assert_eq!(job.active_process_count().unwrap(), 0);
    }

    #[test]
    fn persistent_job_without_diagnostics_keeps_null_stdio() {
        let job = PersistentJob::create_unique().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_diagnostic_child",
                "--nocapture",
            ])
            .env("ET22_DIAGNOSTIC_CHILD", "1");
        let child = spawn_in_job(command, &job, false, None).unwrap();
        assert!(job.contains_open_process(&child.process).unwrap());
        assert_eq!(wait_for_owned_process(&child), 7);
        assert_eq!(child.diagnostic_tail(), None);
    }

    #[test]
    fn persistent_job_diagnostic_drain_finishes_after_job_cleanup() {
        let job = PersistentJob::create_unique().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_diagnostic_sleep_child",
                "--nocapture",
            ])
            .env("ET22_DIAGNOSTIC_SLEEP_CHILD", "1");
        let child = spawn_in_job(command, &job, true, None).unwrap();
        assert!(job.contains_open_process(&child.process).unwrap());
        child.terminate_job().unwrap();
        let _ = wait_for_owned_process(&child);

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let diagnostics = child.diagnostics.as_ref().unwrap();
            if diagnostics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reader_finished
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "diagnostic reader did not reach EOF"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(child.active_job_processes().unwrap(), 0);
    }

    #[test]
    fn persistent_job_diagnostic_sleep_child() {
        if std::env::var_os("ET22_DIAGNOSTIC_SLEEP_CHILD").is_some() {
            thread::sleep(Duration::from_secs(30));
        }
    }

    #[test]
    fn persistent_job_owner_helper() {
        if std::env::var_os("ET22_JOB_OWNER").is_none() {
            return;
        }
        let job = PersistentJob::create_unique().unwrap();
        let executable = std::env::current_exe().unwrap();
        let mut command = Command::new(executable);
        command
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_member_helper",
                "--nocapture",
            ])
            .env("ET22_JOB_MEMBER", "1")
            .env("ET22_JOB_DESCENDANT", "1")
            .env("ET22_JOB_NAME", job.name())
            .env(
                "ET22_JOB_SLEEP_MS",
                std::env::var("ET22_JOB_SLEEP_MS").unwrap(),
            );
        let member = spawn_in_job(command, &job, false, None).unwrap();
        println!("JOB_GENERATION={}", job.generation());
        println!("MEMBER_PID={}", member.id());
        // Closing the creating handle and this helper process must not lose Job identity.
    }

    #[test]
    fn persistent_job_member_helper() {
        if std::env::var_os("ET22_JOB_MEMBER").is_none() {
            return;
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_descendant_helper",
                "--nocapture",
            ])
            .spawn()
            .unwrap();
        let path = descendant_pid_path(&std::env::var("ET22_JOB_NAME").unwrap());
        publish_descendant_pid(&path, child.id()).unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn persistent_job_descendant_helper() {
        if std::env::var_os("ET22_JOB_DESCENDANT").is_none() {
            return;
        }
        thread::sleep(Duration::from_millis(
            std::env::var("ET22_JOB_SLEEP_MS").unwrap().parse().unwrap(),
        ));
    }

    #[test]
    fn persistent_job_unrelated_helper() {
        if std::env::var_os("ET22_JOB_UNRELATED").is_some() {
            thread::sleep(Duration::from_millis(
                std::env::var("ET22_JOB_SLEEP_MS").unwrap().parse().unwrap(),
            ));
        }
    }

    #[test]
    fn launched_process_must_own_console_or_be_ancestor() {
        let parents = HashMap::from([(50, (40, 2)), (40, (30, 1)), (70, (60, 1))]);
        assert!(is_descendant_or_same(50, 40, &parents));
        assert!(is_descendant_or_same(50, 30, &parents));
        assert!(!is_descendant_or_same(70, 30, &parents));
        assert!(!is_descendant_or_same(999, 30, &parents));
    }

    #[test]
    fn process_identity_match_rejects_pid_reuse() {
        assert!(process_identity_matches(42, 100, 42, 100));
        assert!(!process_identity_matches(42, 100, 43, 100));
        assert!(!process_identity_matches(42, 100, 42, 101));
    }

    #[test]
    fn launch_cleanup_targets_only_pinned_descendants_created_after_their_parents() {
        // 40 launch (t=100): 50 qemu -> 60 helper; 70 stale PPID; 80 unrelated; 91 via unpinned 90.
        let parents = HashMap::from([
            (50, 40),
            (60, 50),
            (70, 40),
            (80, 30),
            (90, 40),
            (91, 90),
            (95, 96),
            (96, 95),
        ]);
        let created = HashMap::from([
            (50, 110),
            (60, 120),
            (70, 90),
            (80, 130),
            (91, 140),
            (95, 150),
            (96, 150),
        ]);
        assert_eq!(owned_descendants(40, 100, &parents, &created), [50, 60]);
        assert!(owned_descendants(40, 100, &HashMap::new(), &created).is_empty());
    }

    #[test]
    fn filetime_ticks_convert_to_cpu_seconds() {
        assert_eq!(cpu_seconds(5_000_000, 15_000_000), 2.0);
    }

    #[test]
    fn process_wait_result_distinguishes_live_exited_and_failed() {
        assert!(process_wait_result(WAIT_TIMEOUT).unwrap());
        assert!(!process_wait_result(WAIT_OBJECT_0).unwrap());
        assert!(process_wait_result(WAIT_FAILED).is_err());
    }

    #[test]
    fn process_watch_keeps_handle_to_live_process() {
        assert_eq!(
            ProcessWatch::open(0).err().unwrap().kind(),
            io::ErrorKind::InvalidInput
        );
        let watch = ProcessWatch::open(std::process::id()).unwrap();
        assert!(watch.is_alive().unwrap());
    }

    #[test]
    fn shutdown_helper_pid_parser_is_strict_and_deduplicates() {
        assert_eq!(
            parse_shutdown_helper_pids(b"123\n123\n456\n").unwrap(),
            [123, 456]
        );
        assert!(parse_shutdown_helper_pids(b"PID\n").is_err());
        assert!(parse_shutdown_helper_pids(b"0\n").is_err());
        assert!(parse_shutdown_helper_pids(b"\xff").is_err());
    }

    #[test]
    fn shutdown_helper_command_completes_and_reports_execution_errors() {
        let success = script_command("[Console]::Out.WriteLine('123')");
        let output = run_shutdown_helper(success, Instant::now() + Duration::from_secs(3)).unwrap();
        assert_eq!(parse_shutdown_helper_pids(&output).unwrap(), [123]);

        let failure = script_command("[Console]::Error.WriteLine('synthetic-error'); exit 7");
        let error =
            run_shutdown_helper(failure, Instant::now() + Duration::from_secs(3)).unwrap_err();
        assert!(error.to_string().contains("synthetic-error"));
        assert!(error.to_string().contains("7"));

        let failure = script_command(
            "$ErrorActionPreference='Stop'; [Console]::Out.WriteLine('123'); Write-Error 'enumeration-error'",
        );
        let error =
            run_shutdown_helper(failure, Instant::now() + Duration::from_secs(3)).unwrap_err();
        assert!(error.to_string().contains("enumeration-error"));
    }

    fn script_command(script: &str) -> Command {
        const BASE64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut encoded = String::new();
        for chunk in bytes.chunks(3) {
            let a = chunk[0];
            let b = chunk.get(1).copied().unwrap_or(0);
            let c = chunk.get(2).copied().unwrap_or(0);
            encoded.push(BASE64[(a >> 2) as usize] as char);
            encoded.push(BASE64[(((a & 3) << 4) | (b >> 4)) as usize] as char);
            encoded.push(if chunk.len() > 1 {
                BASE64[(((b & 15) << 2) | (c >> 6)) as usize] as char
            } else {
                '='
            });
            encoded.push(if chunk.len() > 2 {
                BASE64[(c & 63) as usize] as char
            } else {
                '='
            });
        }
        let mut command = Command::new("powershell");
        command.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
        command
    }

    fn sleeper_command() -> Command {
        script_command("Start-Sleep -Seconds 30")
    }

    #[test]
    fn helper_timeout_reaps_only_its_owned_process() {
        let output = HelperOutputDir::new(Instant::now() + Duration::from_secs(5)).unwrap();
        let stdout = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output.0.join("stdout"))
            .unwrap();
        let stderr = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output.0.join("stderr"))
            .unwrap();
        let mut target = spawn_owned_helper(
            &sleeper_command(),
            &stdout,
            &stderr,
            Instant::now() + Duration::from_secs(3),
        )
        .unwrap();
        let mut in_job = 0;
        assert_ne!(
            unsafe {
                IsProcessInJob(
                    target.process.0,
                    target.job.as_ref().unwrap().0,
                    &mut in_job,
                )
            },
            0
        );
        assert_ne!(in_job, 0);
        let mut unrelated = sleeper_command().spawn().unwrap();
        let error =
            wait_for_shutdown_helper(&mut target, Instant::now() + Duration::from_millis(100))
                .unwrap_err();
        let target_reaped = target.try_wait().unwrap().is_some();
        let unrelated_alive = unrelated.try_wait().unwrap().is_none();
        if !target_reaped {
            target.close_job().unwrap();
        }
        unrelated.kill().unwrap();
        unrelated.wait().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(target_reaped);
        assert!(unrelated_alive);
    }

    #[test]
    fn helper_job_drop_terminates_owned_descendant() {
        let output = HelperOutputDir::new(Instant::now() + Duration::from_secs(5)).unwrap();
        let stdout_path = output.0.join("stdout");
        let stdout = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stdout_path)
            .unwrap();
        let stderr = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output.0.join("stderr"))
            .unwrap();
        let command = script_command("$child = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList '-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 30' -PassThru; [Console]::Out.WriteLine($child.Id); Start-Sleep -Seconds 30");
        let helper = spawn_owned_helper(
            &command,
            &stdout,
            &stderr,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let descendant = loop {
            let bytes = fs::read(&stdout_path).unwrap();
            if bytes.ends_with(b"\n") {
                let pids = parse_shutdown_helper_pids(&bytes).unwrap();
                assert_eq!(pids.len(), 1);
                break open_process(pids[0], SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION)
                    .unwrap()
                    .unwrap();
            }
            assert!(
                Instant::now() < deadline,
                "helper did not report descendant PID"
            );
            thread::sleep(Duration::from_millis(20));
        };
        let mut in_job = 0;
        assert_ne!(
            unsafe { IsProcessInJob(descendant.0, helper.job.as_ref().unwrap().0, &mut in_job) },
            0
        );
        assert_ne!(in_job, 0);
        // Keep a second, non-inheritable process handle to observe exit after Drop.
        let mut process = ptr::null_mut();
        let current = unsafe { GetCurrentProcess() };
        assert_ne!(
            unsafe { DuplicateHandle(current, helper.process.0, current, &mut process, 0, 0, 2) },
            0
        );
        let process = OwnedHandle(process);
        drop(helper);
        assert_eq!(
            unsafe { WaitForSingleObject(process.0, 1000) },
            WAIT_OBJECT_0
        );
        assert_eq!(
            unsafe { WaitForSingleObject(descendant.0, 1000) },
            WAIT_OBJECT_0
        );
    }

    #[test]
    fn helper_output_is_removed_after_success_failure_and_timeout() {
        let success = script_command("[Console]::Out.WriteLine('123')");
        let output_dir = HelperOutputDir::new(Instant::now() + Duration::from_secs(5)).unwrap();
        let path = output_dir.0.clone();
        run_shutdown_helper_in(success, Instant::now() + Duration::from_secs(3), output_dir)
            .unwrap();
        assert!(!path.exists());

        let failure = script_command("exit 7");
        let output_dir = HelperOutputDir::new(Instant::now() + Duration::from_secs(5)).unwrap();
        let path = output_dir.0.clone();
        assert!(run_shutdown_helper_in(
            failure,
            Instant::now() + Duration::from_secs(3),
            output_dir
        )
        .is_err());
        assert!(!path.exists());

        let output_dir = HelperOutputDir::new(Instant::now() + Duration::from_secs(5)).unwrap();
        let path = output_dir.0.clone();
        let started = Instant::now();
        let error = run_shutdown_helper_in(
            sleeper_command(),
            started + Duration::from_millis(100),
            output_dir,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!path.exists());
    }

    #[test]
    fn helper_unicode_spaces_quotes_and_malformed_output() {
        let mut command = Command::new("powershell");
        command.args(["-NoProfile", "-NonInteractive", "-Command",
            "[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding; [Console]::Out.Write('space Ω \\\"quoted\\\" C:\\path with spaces\\')"]);
        let output = run_shutdown_helper(command, Instant::now() + Duration::from_secs(5)).unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "space Ω \\\"quoted\\\" C:\\path with spaces\\"
        );
        let output = run_shutdown_helper(
            script_command("[Console]::Out.Write('not a PID')"),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(
            parse_shutdown_helper_pids(&output).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn helper_output_setup_and_prelaunch_honor_expired_deadline() {
        let deadline = Instant::now();
        assert_eq!(
            HelperOutputDir::new(deadline).err().unwrap().kind(),
            io::ErrorKind::TimedOut
        );
        let dir = HelperOutputDir::new(Instant::now() + Duration::from_secs(5)).unwrap();
        let path = dir.0.clone();
        let error = run_shutdown_helper_in(sleeper_command(), deadline, dir).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(error.to_string().contains("before spawn"));
        assert!(!path.exists());
    }

    #[test]
    fn helper_prelaunch_failures_remove_partial_output() {
        let mut commands = vec![Command::new(
            std::env::temp_dir().join("et20-missing-executable.exe"),
        )];
        let mut nul = Command::new("powershell");
        nul.arg("bad\0argument");
        commands.push(nul);
        let mut overrides = sleeper_command();
        overrides.current_dir(std::env::temp_dir());
        commands.push(overrides);
        for command in commands {
            let dir = HelperOutputDir::new(Instant::now() + Duration::from_secs(5)).unwrap();
            let path = dir.0.clone();
            assert!(
                run_shutdown_helper_in(command, Instant::now() + Duration::from_secs(5), dir)
                    .is_err()
            );
            assert!(!path.exists());
        }
        let dir = HelperOutputDir::new(Instant::now() + Duration::from_secs(5)).unwrap();
        let path = dir.0.clone();
        fs::write(path.join("stderr"), b"existing").unwrap();
        assert!(run_shutdown_helper_in(
            sleeper_command(),
            Instant::now() + Duration::from_secs(5),
            dir
        )
        .is_err());
        assert!(!path.exists());
    }

    #[test]
    fn helper_repeated_creation_does_not_leak_handles() {
        // Exclude concurrent test activity and parent handles: stdlib spawning can
        // inherit another native helper's temporary stream duplicates. Our existing
        // bounded launcher explicitly allows only its three standard streams.
        const NAME: &str =
            "platform::windows::tests::helper_repeated_creation_does_not_leak_handles";
        let args: Vec<_> = std::env::args_os().collect();
        let isolated = args
            .windows(2)
            .any(|args| args[0] == "--exact" && args[1] == NAME);
        if !isolated {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", NAME, "--test-threads=1", "--nocapture"]);
            let output =
                run_shutdown_helper(command, Instant::now() + Duration::from_secs(15)).unwrap();
            print!("{}", String::from_utf8_lossy(&output));
            return;
        }
        fn count() -> u32 {
            let mut value = 0;
            assert_ne!(
                unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut value) },
                0
            );
            value
        }
        // Windows CreateProcessW initializes four ETW registrations and one registry
        // key on first use (see docs/ET-20-AUDIT.md). Initialize through an independent
        // stdlib launch so even the first EmuTrim helper must return to the baseline.
        let cold = count();
        let status = Command::new(helper_executable(std::ffi::OsStr::new("cmd")).unwrap())
            .args(["/d", "/c", "exit 0"])
            .status()
            .unwrap();
        assert!(status.success());
        let before = count();
        let mut counts = Vec::new();
        for _ in 0..12 {
            assert_eq!(
                run_shutdown_helper(
                    script_command("[Console]::Out.Write('123')"),
                    Instant::now() + Duration::from_secs(5)
                )
                .unwrap(),
                b"123"
            );
            counts.push(count());
            assert_eq!(
                count(),
                before,
                "cold={cold}, baseline={before}, helpers={counts:?}"
            );
        }
        // Errors after stream duplication/attribute setup must release all owners too.
        let missing = std::env::temp_dir().join(format!("et20-missing-{}.exe", std::process::id()));
        assert!(!missing.exists());
        // A first failed Windows CreateProcessW independently initializes further
        // OS resources. Attribute them via stdlib failure before testing our owner.
        assert!(Command::new(&missing).status().is_err());
        let failure_baseline = count();
        for _ in 0..12 {
            assert!(run_shutdown_helper(
                Command::new(&missing),
                Instant::now() + Duration::from_secs(5)
            )
            .is_err());
            assert_eq!(count(), failure_baseline, "failed creation leaked handles");
            let error = (|| {
                let mut attributes = HelperAttributes::new()?;
                attributes.set(usize::MAX, &mut [ptr::null_mut::<c_void>()])
            })()
            .unwrap_err();
            assert!(error.raw_os_error().is_some());
            assert!(inherit_helper_handle(ptr::null_mut()).is_err());
            assert_eq!(
                count(),
                failure_baseline,
                "partial initialization leaked handles"
            );
        }
        let dir = HelperOutputDir::new(Instant::now() + Duration::from_secs(5)).unwrap();
        let error = run_shutdown_helper_in(sleeper_command(), Instant::now(), dir).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            count(),
            failure_baseline,
            "expired prelaunch leaked handles"
        );
        let error = run_shutdown_helper(
            sleeper_command(),
            Instant::now() + Duration::from_millis(100),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(count(), failure_baseline, "timeout cleanup leaked handles");
        println!("ET20 cold={cold}, independent-runtime={before}, first-helper={}, repeated={counts:?}, independent-failure={failure_baseline}, failures-and-timeout={}", counts[0], count());
    }

    #[test]
    fn helper_ffi_layout_matches_windows_sdk() {
        use std::mem::{align_of, offset_of};
        if size_of::<usize>() == 8 {
            assert_eq!(size_of::<JobBasicLimits>(), 64);
            assert_eq!(size_of::<JobExtendedLimits>(), 144);
            assert_eq!(size_of::<StartupInfo>(), 104);
            assert_eq!(size_of::<StartupInfoEx>(), 112);
            assert_eq!(size_of::<ProcessInformation>(), 24);
            assert_eq!(offset_of!(StartupInfo, stdin), 80);
            assert_eq!(offset_of!(StartupInfoEx, attributes), 104);
            assert_eq!(align_of::<JobExtendedLimits>(), 8);
        }
        let attributes = HelperAttributes::new().unwrap();
        assert_eq!(attributes.0.as_ptr() as usize % align_of::<usize>(), 0);
    }

    #[test]
    fn helper_cleanup_preserves_timeout_when_exit_cannot_be_confirmed() {
        let mut child = OwnedHelper {
            job: None,
            process: OwnedHandle(ptr::null_mut()),
        };
        for grace in [Duration::ZERO, Duration::from_secs(1)] {
            let error = cleanup_shutdown_helper_until(
                &mut child,
                io::Error::new(io::ErrorKind::TimedOut, "original timeout"),
                Instant::now() + grace,
            );
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            let message = error.to_string();
            assert!(message.contains("original timeout"));
            assert!(message.contains("helper cleanup failed"));
            if grace.is_zero() {
                assert!(message.contains("exit unconfirmed"));
            }
        }
    }
}
