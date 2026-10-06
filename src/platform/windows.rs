use super::ProcessStats;
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io;
use std::mem::{size_of, zeroed};
use std::net::Ipv4Addr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
#[cfg(test)]
use std::time::SystemTime;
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
const SYNCHRONIZE: u32 = 0x0010_0000;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;
const WAIT_FAILED: u32 = u32::MAX;
const PROCESS_TERMINATE: u32 = 0x0001;
const ERROR_INVALID_PARAMETER: i32 = 87;
#[cfg(test)]
const JOB_OBJECT_QUERY: u32 = 0x0004;
#[cfg(test)]
const JOB_OBJECT_TERMINATE: u32 = 0x0008;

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
#[cfg(test)]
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
    #[cfg(test)]
    fn OpenJobObjectW(access: u32, inherit: i32, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, size: u32) -> i32;
    #[cfg(test)]
    fn QueryInformationJobObject(
        job: Handle,
        class: i32,
        info: *mut c_void,
        size: u32,
        returned: *mut u32,
    ) -> i32;
    #[cfg(test)]
    fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
    #[cfg(test)]
    fn GetLastError() -> u32;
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
    fn DuplicateHandle(
        source_process: Handle,
        source: Handle,
        target_process: Handle,
        target: *mut Handle,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32;
    #[cfg(test)]
    fn GetCurrentProcessId() -> u32;
    fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
    fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    #[cfg(test)]
    fn IsProcessInJob(process: Handle, job: Handle, result: *mut i32) -> i32;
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
    fn GetProcessHandleCount(process: Handle, count: *mut u32) -> i32;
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

    struct TerminateTestJob(OwnedHandle);

    impl Drop for TerminateTestJob {
        fn drop(&mut self) {
            unsafe { TerminateJobObject(self.0 .0, 99) };
        }
    }

    #[test]
    fn persistent_named_job_survives_creator_exit_with_member_descendant() {
        let name = format!(
            "Local\\EmuTrim-ET22-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let owner = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_owner_helper",
                "--nocapture",
            ])
            .env("ET22_JOB_OWNER", "1")
            .env("ET22_JOB_MEMBER", "1")
            .env("ET22_JOB_DESCENDANT", "1")
            .env("ET22_JOB_NAME", &name)
            .env("ET22_JOB_SLEEP_MS", "30000")
            .output()
            .unwrap();
        assert!(
            owner.status.success(),
            "owner helper failed: stdout={} stderr={}",
            String::from_utf8_lossy(&owner.stdout),
            String::from_utf8_lossy(&owner.stderr)
        );
        let member_pid = String::from_utf8_lossy(&owner.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("MEMBER_PID="))
            .expect("owner helper did not report member PID")
            .parse::<u32>()
            .unwrap();

        let wide_name = wide(std::ffi::OsStr::new(&name)).unwrap();
        let job = unsafe {
            OpenJobObjectW(
                JOB_OBJECT_QUERY | JOB_OBJECT_TERMINATE,
                0,
                wide_name.as_ptr(),
            )
        };
        assert!(
            !job.is_null(),
            "named Job could not be reopened after creator exit: {}",
            io::Error::last_os_error()
        );
        let job = TerminateTestJob(OwnedHandle(job));
        let member = open_process(member_pid, PROCESS_QUERY_LIMITED_INFORMATION)
            .unwrap()
            .expect("Job member exited before inspection");
        let mut in_job = 0;
        assert_ne!(
            unsafe { IsProcessInJob(member.0, job.0 .0, &mut in_job) },
            0
        );
        assert_ne!(in_job, 0, "reopened Job does not own the exact member PID");

        let descendant_pid = wait_for_descendant_pid(&name);
        let descendant = open_process(descendant_pid, PROCESS_QUERY_LIMITED_INFORMATION)
            .unwrap()
            .expect("Job descendant exited before inspection");
        let mut descendant_in_job = 0;
        assert_ne!(
            unsafe { IsProcessInJob(descendant.0, job.0 .0, &mut descendant_in_job) },
            0
        );
        assert_ne!(
            descendant_in_job, 0,
            "exact descendant PID is not in reopened Job"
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
        let unrelated_process = open_process(unrelated.id(), PROCESS_QUERY_LIMITED_INFORMATION)
            .unwrap()
            .unwrap();
        let mut unrelated_in_job = 1;
        assert_ne!(
            unsafe { IsProcessInJob(unrelated_process.0, job.0 .0, &mut unrelated_in_job) },
            0
        );
        assert_eq!(
            unrelated_in_job, 0,
            "unrelated process was reported in exact Job"
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut accounting: JobBasicAccountingInformation = unsafe { zeroed() };
            if unsafe {
                QueryInformationJobObject(
                    job.0 .0,
                    1,
                    (&mut accounting as *mut JobBasicAccountingInformation).cast(),
                    size_of::<JobBasicAccountingInformation>() as u32,
                    ptr::null_mut(),
                )
            } == 0
            {
                panic!("querying reopened Job: {}", io::Error::last_os_error());
            }
            assert!(
                accounting.active_processes >= 1,
                "reopened Job lost its active member"
            );
            if accounting.active_processes >= 2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Job member descendant did not join"
            );
            thread::sleep(Duration::from_millis(20));
        }

        assert_ne!(unsafe { TerminateJobObject(job.0 .0, 99) }, 0);
        drop(unrelated_process);
        let mut unrelated = unrelated;
        let _ = unrelated.kill();
        let _ = unrelated.wait();
        let cleanup_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut accounting: JobBasicAccountingInformation = unsafe { zeroed() };
            assert_ne!(
                unsafe {
                    QueryInformationJobObject(
                        job.0 .0,
                        1,
                        (&mut accounting as *mut JobBasicAccountingInformation).cast(),
                        size_of::<JobBasicAccountingInformation>() as u32,
                        ptr::null_mut(),
                    )
                },
                0
            );
            if accounting.active_processes == 0 {
                break;
            }
            assert!(Instant::now() < cleanup_deadline);
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn persistent_named_job_naturally_quiesces_and_disappears() {
        let name = test_job_name();
        let owner = spawn_test_job_owner(&name, 1200);
        assert!(
            owner.status.success(),
            "{}",
            String::from_utf8_lossy(&owner.stderr)
        );
        let wide_name = wide(std::ffi::OsStr::new(&name)).unwrap();
        let raw = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide_name.as_ptr()) };
        assert!(
            !raw.is_null(),
            "reopening naturally exiting Job: {}",
            io::Error::last_os_error()
        );
        let job = OwnedHandle(raw);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut observed_active = false;
        loop {
            let accounting = query_job_accounting(job.0).unwrap();
            observed_active |= accounting.active_processes > 0;
            if accounting.active_processes == 0 {
                assert!(observed_active, "Job never reported an active process");
                break;
            }
            assert!(Instant::now() < deadline, "Job did not naturally quiesce");
            thread::sleep(Duration::from_millis(10));
        }
        drop(job);
        let missing = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide_name.as_ptr()) };
        assert!(missing.is_null(), "quiescent Job name remained openable");
        assert_eq!(
            unsafe { GetLastError() },
            2,
            "expected ERROR_FILE_NOT_FOUND after quiescence"
        );
    }

    #[test]
    fn persistent_named_job_collision_is_refused() {
        let name = test_job_name();
        let wide_name = wide(std::ffi::OsStr::new(&name)).unwrap();
        let first = unsafe { CreateJobObjectW(ptr::null(), wide_name.as_ptr()) };
        assert!(
            !first.is_null(),
            "creating collision fixture: {}",
            io::Error::last_os_error()
        );
        let _first = OwnedHandle(first);
        let second = unsafe { CreateJobObjectW(ptr::null(), wide_name.as_ptr()) };
        assert!(
            !second.is_null(),
            "opening existing collision fixture: {}",
            io::Error::last_os_error()
        );
        let already_exists = unsafe { GetLastError() } == 183;
        let _second = OwnedHandle(second);
        assert!(
            already_exists,
            "preexisting named Job was not identified as ERROR_ALREADY_EXISTS"
        );
    }

    fn test_job_name() -> String {
        format!(
            "Local\\EmuTrim-ET22-{}-{}",
            unsafe { GetCurrentProcessId() },
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    }

    fn spawn_test_job_owner(name: &str, sleep_ms: u64) -> std::process::Output {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_owner_helper",
                "--nocapture",
            ])
            .env("ET22_JOB_OWNER", "1")
            .env("ET22_JOB_MEMBER", "1")
            .env("ET22_JOB_DESCENDANT", "1")
            .env("ET22_JOB_NAME", name)
            .env("ET22_JOB_SLEEP_MS", sleep_ms.to_string())
            .output()
            .unwrap()
    }

    fn wait_for_descendant_pid(name: &str) -> u32 {
        let path = descendant_pid_path(name);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(pid) = fs::read_to_string(&path) {
                let _ = fs::remove_file(path);
                return pid.trim().parse().unwrap();
            }
            assert!(Instant::now() < deadline, "descendant PID was not reported");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn descendant_pid_path(name: &str) -> PathBuf {
        let unique = name.rsplit('\\').next().unwrap();
        std::env::temp_dir().join(format!("{unique}.pid"))
    }

    fn query_job_accounting(job: Handle) -> io::Result<JobBasicAccountingInformation> {
        let mut accounting: JobBasicAccountingInformation = unsafe { zeroed() };
        if unsafe {
            QueryInformationJobObject(
                job,
                1,
                (&mut accounting as *mut JobBasicAccountingInformation).cast(),
                size_of::<JobBasicAccountingInformation>() as u32,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(accounting)
    }

    #[test]
    fn persistent_job_owner_helper() {
        if std::env::var_os("ET22_JOB_OWNER").is_none() {
            return;
        }
        let name = std::env::var_os("ET22_JOB_NAME").unwrap();
        let wide_name = wide(name.as_os_str()).unwrap();
        let job = unsafe { CreateJobObjectW(ptr::null(), wide_name.as_ptr()) };
        assert!(
            !job.is_null(),
            "creating named Job: {}",
            io::Error::last_os_error()
        );
        assert_ne!(
            unsafe { GetLastError() },
            183,
            "test Job name unexpectedly existed"
        );

        let executable = std::env::current_exe().unwrap();
        let application = wide(executable.as_os_str()).unwrap();
        let mut command = Vec::new();
        quote_helper_arg(executable.as_os_str(), &mut command).unwrap();
        for arg in [
            "--exact",
            "platform::windows::tests::persistent_job_member_helper",
            "--nocapture",
        ] {
            command.push(b' ' as u16);
            quote_helper_arg(std::ffi::OsStr::new(arg), &mut command).unwrap();
        }
        command.push(0);
        let inherited_job = inherit_helper_handle(job).unwrap();
        let mut jobs = [job];
        let mut handles = [inherited_job.0];
        let mut attributes = HelperAttributes::new().unwrap();
        attributes.set(0x0002_000d, &mut jobs).unwrap();
        attributes.set(0x0002_0002, &mut handles).unwrap();
        let mut startup: StartupInfoEx = unsafe { zeroed() };
        startup.basic.size = size_of::<StartupInfoEx>() as u32;
        startup.attributes = attributes.0.as_mut_ptr().cast();
        let mut info: ProcessInformation = unsafe { zeroed() };
        std::env::set_var(
            "ET22_JOB_INHERITED_HANDLE",
            (inherited_job.0 as usize).to_string(),
        );
        assert_ne!(
            unsafe {
                CreateProcessW(
                    application.as_ptr(),
                    command.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    1,
                    0x0008_0000 | 0x0800_0000,
                    ptr::null(),
                    ptr::null(),
                    &startup.basic,
                    &mut info,
                )
            },
            0,
            "creating Job member: {}",
            io::Error::last_os_error()
        );
        let _thread = OwnedHandle(info.thread);
        let _process = OwnedHandle(info.process);
        // Only the explicit handle-list entry is inherited by the member.
        println!("MEMBER_PID={}", info.pid);
        std::io::stdout().flush().unwrap();
        // Closing the creating handle and this helper process must not lose Job identity.
    }

    #[test]
    fn persistent_job_member_helper() {
        if std::env::var_os("ET22_JOB_MEMBER").is_none() {
            return;
        }
        let _job_keepalive = OwnedHandle(
            std::env::var("ET22_JOB_INHERITED_HANDLE")
                .unwrap()
                .parse::<usize>()
                .unwrap() as Handle,
        );
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::windows::tests::persistent_job_descendant_helper",
                "--nocapture",
            ])
            .spawn()
            .unwrap();
        let path = descendant_pid_path(&std::env::var("ET22_JOB_NAME").unwrap());
        fs::write(path, child.id().to_string()).unwrap();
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
