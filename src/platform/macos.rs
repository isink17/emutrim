use super::ProcessSample;
use std::collections::HashSet;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

const LSOF: &str = "/usr/sbin/lsof";
const PS: &str = "/bin/ps";
const MAX_ANCESTRY_DEPTH: usize = 256;

pub fn console_owner_pid(port: u16) -> io::Result<Option<u32>> {
    let port_arg = format!("-iTCP:{port}");
    let output = Command::new(LSOF)
        .args(["-nP", "-a", &port_arg, "-sTCP:LISTEN", "-t"])
        .output()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("required system utility {LSOF} is unavailable"),
                )
            } else {
                error
            }
        })?;
    if output.stderr.is_empty()
        && (output.status.success()
            || (output.status.code() == Some(1) && output.stdout.is_empty()))
    {
        return parse_lsof_pids(&output.stdout);
    }
    Err(io::Error::other(format!(
        "{LSOF} failed with status {}",
        output.status
    )))
}

/// Listening owners of every even console port in one `lsof` scan instead of one per port.
pub fn console_owners() -> io::Result<Vec<(u16, u32)>> {
    use crate::reservation_schema::{FIRST_CONSOLE_PORT, LAST_CONSOLE_PORT};
    let range = format!("-iTCP:{FIRST_CONSOLE_PORT}-{LAST_CONSOLE_PORT}");
    let output = Command::new(LSOF)
        .args(["-nP", "-a", &range, "-sTCP:LISTEN", "-F", "pn"])
        .output()?;
    if output.stderr.is_empty()
        && (output.status.success()
            || (output.status.code() == Some(1) && output.stdout.is_empty()))
    {
        return parse_lsof_listeners(&output.stdout);
    }
    Err(io::Error::other(format!(
        "{LSOF} failed with status {}",
        output.status
    )))
}

/// `-F pn` records: `p<pid>` then one `n<address>:<port>` per listening socket. A console
/// port with several owners is malformed, as in `console_owner_pid`.
fn parse_lsof_listeners(output: &[u8]) -> io::Result<Vec<(u16, u32)>> {
    let malformed = || io::Error::new(io::ErrorKind::InvalidData, "malformed lsof listener output");
    let text = std::str::from_utf8(output).map_err(|_| malformed())?;
    let mut owners = std::collections::BTreeMap::<u16, u32>::new();
    let mut pid = None;
    for line in text.lines().filter(|line| !line.is_empty()) {
        if let Some(value) = line.strip_prefix('p') {
            pid = Some(
                value
                    .parse::<u32>()
                    .ok()
                    .filter(|pid| *pid != 0)
                    .ok_or_else(malformed)?,
            );
        } else if let Some(name) = line.strip_prefix('n') {
            let pid = pid.ok_or_else(malformed)?;
            let port = name
                .rsplit_once(':')
                .and_then(|(_, port)| port.parse::<u16>().ok())
                .ok_or_else(malformed)?;
            if !crate::reservation_schema::valid_port(port) {
                continue;
            }
            if owners
                .insert(port, pid)
                .is_some_and(|previous| previous != pid)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "TCP listener has multiple process owners",
                ));
            }
        } else if !line.starts_with('f') {
            return Err(malformed());
        }
    }
    Ok(owners.into_iter().collect())
}

#[derive(Debug)]
pub struct ProcessWatch {
    pid: u32,
    start_time: String,
}

/// Prefix of a native start time; unprefixed values are legacy `ps -o lstart=` strings.
const NATIVE_START: &str = "native-v1:";

impl ProcessWatch {
    pub fn open(pid: u32) -> io::Result<Self> {
        let start_time = match native_status(pid)? {
            NativeStatus::Running(start) | NativeStatus::Zombie(start) => start,
            NativeStatus::Absent => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("process {pid} absent"),
                ))
            }
        };
        Ok(Self { pid, start_time })
    }

    /// A watch on an identity recorded earlier; a different start time means PID reuse.
    pub fn recorded(pid: u32, start_time: &str) -> Self {
        Self {
            pid,
            start_time: start_time.to_owned(),
        }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn start_time(&self) -> &str {
        &self.start_time
    }

    /// Running with the recorded start time. A zombie has exited: integrated reset stops
    /// the emulator it spawned itself, so its unreaped child stays a zombie until EmuTrim exits.
    pub fn is_alive(&self) -> io::Result<bool> {
        self.check(false)
    }

    /// The recorded process still exists, running or zombie.
    pub fn same_process(&self) -> io::Result<bool> {
        self.check(true)
    }

    fn check(&self, zombie_counts: bool) -> io::Result<bool> {
        if let Some(recorded) = self.start_time.strip_prefix(NATIVE_START) {
            parse_native_start(recorded)?;
            return Ok(match native_status(self.pid)? {
                NativeStatus::Running(start) => start == self.start_time,
                NativeStatus::Zombie(start) => zombie_counts && start == self.start_time,
                NativeStatus::Absent => false,
            });
        }
        // Legacy lstart text depends on TZ and locale, so a mismatch on a live PID may still
        // be the recorded process: unknown, never exited.
        match process_status(self.pid) {
            Ok((start_time, zombie)) if start_time == self.start_time => {
                Ok(zombie_counts || !zombie)
            }
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "process {} status unknown: legacy start time differs from ps",
                    self.pid
                ),
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum NativeStatus {
    Running(String),
    Zombie(String),
    Absent,
}

const KINFO_PROC_SIZE: usize = 648;
const SZOMB: i8 = 5;

#[repr(C, align(8))]
struct KinfoProc([u8; KINFO_PROC_SIZE]);

extern "C" {
    fn getuid() -> u32;
    fn proc_pidpath(pid: i32, buffer: *mut std::ffi::c_void, buffersize: u32) -> i32;
    fn sysctl(
        name: *mut i32,
        namelen: u32,
        oldp: *mut std::ffi::c_void,
        oldlenp: *mut usize,
        newp: *mut std::ffi::c_void,
        newlen: usize,
    ) -> i32;
}

/// Process state from `sysctl(CTL_KERN, KERN_PROC, KERN_PROC_PID)`. Any error is unknown status.
fn native_status(pid: u32) -> io::Result<NativeStatus> {
    Ok(native_proc(pid)?.0)
}

/// Status and parent PID from one `kinfo_proc`.
fn native_proc(pid: u32) -> io::Result<(NativeStatus, Option<u32>)> {
    let pid = i32::try_from(pid)
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid process PID"))?;
    let mut mib = [1, 14, 1, pid]; // CTL_KERN, KERN_PROC, KERN_PROC_PID
    let mut info = KinfoProc([0; KINFO_PROC_SIZE]);
    let mut len = KINFO_PROC_SIZE;
    // SAFETY: mib has 4 entries, info is a writable buffer of `len` bytes with
    // kinfo_proc alignment, and no new value is written.
    let result = unsafe {
        sysctl(
            mib.as_mut_ptr(),
            4,
            info.0.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        return Err(io::Error::other(format!(
            "process {pid} status unknown: sysctl failed: {error}"
        )));
    }
    let status = parse_kinfo(&info.0, len, pid)?;
    let parent = (status != NativeStatus::Absent).then(|| kinfo_ppid(&info.0));
    Ok((status, parent))
}

/// `kp_eproc.e_ppid` (offset 560 in the 648-byte arm64 `kinfo_proc`).
fn kinfo_ppid(info: &[u8]) -> u32 {
    u32::from_ne_bytes(info[560..564].try_into().unwrap())
}

/// `kp_proc.p_comm` (offset 243, 17 bytes, NUL-terminated).
fn kinfo_comm(info: &[u8]) -> &[u8] {
    let comm = &info[243..260];
    &comm[..comm
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(comm.len())]
}

/// kinfo_proc offsets (macOS SDK, arm64): p_starttime 0 (i64 sec, i32 usec at 8), p_stat 36,
/// p_pid 40, p_comm 243, e_pcred.p_ruid 392, e_ppid 560.
fn parse_kinfo(info: &[u8], len: usize, pid: i32) -> io::Result<NativeStatus> {
    if len == 0 {
        return Ok(NativeStatus::Absent);
    }
    let unknown = |reason: &str| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("process {pid} status unknown: {reason}"),
        )
    };
    if len != KINFO_PROC_SIZE || info.len() != KINFO_PROC_SIZE {
        return Err(unknown("unexpected kinfo_proc size"));
    }
    let field = |at: usize, size: usize| &info[at..at + size];
    if i32::from_ne_bytes(field(40, 4).try_into().unwrap()) != pid {
        return Err(unknown("kinfo_proc describes another PID"));
    }
    let seconds = i64::from_ne_bytes(field(0, 8).try_into().unwrap());
    let micros = i32::from_ne_bytes(field(8, 4).try_into().unwrap());
    if seconds <= 0 || !(0..1_000_000).contains(&micros) {
        return Err(unknown("invalid process start time"));
    }
    let start = format!("{NATIVE_START}{seconds}.{micros:06}");
    Ok(if info[36] as i8 == SZOMB {
        NativeStatus::Zombie(start)
    } else {
        NativeStatus::Running(start)
    })
}

fn parse_native_start(value: &str) -> io::Result<()> {
    let malformed = || io::Error::new(io::ErrorKind::InvalidData, "malformed native start time");
    let (seconds, micros) = value.split_once('.').ok_or_else(malformed)?;
    if seconds.is_empty()
        || seconds.len() > 19
        || micros.len() != 6
        || !seconds
            .bytes()
            .chain(micros.bytes())
            .all(|b| b.is_ascii_digit())
        || seconds.parse::<i64>().map_or(true, |s| s <= 0)
    {
        return Err(malformed());
    }
    Ok(())
}

/// The live console owner of `port`, proven to descend from `launch_pid`.
pub fn launch_console_owner(port: u16, launch_pid: u32) -> io::Result<ProcessWatch> {
    let changed = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "console owner is not the verified launch",
        )
    };
    let owner = console_owner_pid(port)?.ok_or_else(changed)?;
    if !belongs_to_launch(owner, launch_pid)? {
        return Err(changed());
    }
    let watch = ProcessWatch::open(owner)?;
    if console_owner_pid(port)? != Some(owner) || !watch.is_alive()? {
        return Err(changed());
    }
    Ok(watch)
}

/// Start time and whether the process is a zombie.
fn process_status(pid: u32) -> io::Result<(String, bool)> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid process PID",
        ));
    }
    let pid_arg = pid.to_string();
    let output = Command::new(PS)
        .args(["-o", "lstart=,stat=", "-p", &pid_arg])
        .output()
        .map_err(|error| io::Error::other(format!("cannot inspect process {pid}: {error}")))?;
    classify_process_status(output.status.code(), &output.stdout, &output.stderr, pid)
}

/// NotFound only for ps's silent exit 1 with no rows; every other failure is unknown status.
fn classify_process_status(
    code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    pid: u32,
) -> io::Result<(String, bool)> {
    match code {
        Some(0) => parse_process_status(stdout, pid),
        Some(1) if stdout.is_empty() && stderr.is_empty() => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("process {pid} absent"),
        )),
        _ => Err(io::Error::other(format!(
            "process {pid} status unknown: ps exit {code:?}"
        ))),
    }
}

fn parse_process_status(output: &[u8], pid: u32) -> io::Result<(String, bool)> {
    let text = std::str::from_utf8(output)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ps start time is not UTF-8"))?;
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let start_time = lines.next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("ps reported success without a row for process {pid}"),
        )
    })?;
    if lines.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed ps start time output",
        ));
    }
    match start_time.rsplit_once(char::is_whitespace) {
        Some((start_time, stat)) if !stat.is_empty() && !start_time.trim().is_empty() => {
            Ok((start_time.trim().to_owned(), stat.starts_with('Z')))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed ps process status output",
        )),
    }
}

fn parse_lsof_pids(output: &[u8]) -> io::Result<Option<u32>> {
    let text = std::str::from_utf8(output)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "lsof output is not UTF-8"))?;
    let mut pids = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !line.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed lsof PID output",
            ));
        }
        let pid = line
            .parse::<u32>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid lsof PID"))?;
        if pid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "lsof returned invalid PID 0",
            ));
        }
        pids.push(pid);
    }
    pids.sort_unstable();
    pids.dedup();
    match pids.as_slice() {
        [] => Ok(None),
        [pid] => Ok(Some(*pid)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "TCP listener has multiple process owners",
        )),
    }
}

fn parent_pid(pid: u32) -> io::Result<u32> {
    match native_proc(pid)? {
        (NativeStatus::Absent, _) => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("process {pid} unavailable"),
        )),
        (_, parent) => Ok(parent.unwrap_or_default()),
    }
}

pub fn process_parent_pid(pid: u32) -> io::Result<Option<u32>> {
    let parent = parent_pid(pid)?;
    Ok((parent != 0 && parent != pid).then_some(parent))
}

/// True only for a live EmuTrim process running the persistent dashboard command.
pub fn process_is_persistent_controller(pid: u32, captured_start: &str) -> io::Result<bool> {
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| {
            io::Error::new(error.kind(), format!("controller executable path: {error}"))
        })?;
    process_is_persistent_controller_with_expected(pid, captured_start, &executable)
}

fn process_is_persistent_controller_with_expected(
    pid: u32,
    captured_start: &str,
    executable: &std::path::Path,
) -> io::Result<bool> {
    let captured = ProcessWatch::recorded(pid, captured_start);
    if !captured.same_process().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("controller PID {pid} captured identity check: {error}"),
        )
    })? {
        return Ok(false);
    }
    let actual = process_executable(pid)
        .and_then(|path| path.canonicalize())
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("controller PID {pid} executable identity: {error}"),
            )
        })?;
    if actual != executable {
        return Ok(false);
    }
    let args = process_args(pid).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("controller PID {pid} argument inspection (KERN_PROCARGS2): {error}"),
        )
    })?;
    let controller = is_persistent_controller(&actual, executable, &args);
    if !captured.same_process().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("controller PID {pid} post-argument identity check: {error}"),
        )
    })? {
        return Ok(false);
    }
    Ok(controller)
}

fn is_persistent_controller(
    actual: &std::path::Path,
    expected: &std::path::Path,
    args: &[String],
) -> bool {
    actual == expected && args.len() == 2 && args[1] == "dashboard"
}

/// Resolve executable identity from the kernel, independently of argv[0].
fn process_executable(pid: u32) -> io::Result<PathBuf> {
    let pid = i32::try_from(pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid process PID"))?;
    let mut buffer = vec![0u8; 4096];
    let length = unsafe { proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if length <= 0 {
        return Err(io::Error::other(format!(
            "proc_pidpath failed for PID {pid}: {}",
            io::Error::last_os_error()
        )));
    }
    if length as usize >= buffer.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("proc_pidpath returned truncated length {length} for PID {pid}"),
        ));
    }
    buffer.truncate(length as usize);
    Ok(PathBuf::from(String::from_utf8(buffer).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("proc_pidpath returned non-UTF-8 path for PID {pid}"),
        )
    })?))
}

/// `emulator -kill <pid>` helpers, found natively: the process table is filtered by command
/// name, then only those candidates' arguments are read. A live candidate whose arguments
/// cannot be read counts as a helper, so an unreadable process never ends the wait.
pub fn shutdown_helper_pids(pid: u32, _deadline: Instant) -> io::Result<Vec<u32>> {
    let target = pid.to_string();
    let mut pids = Vec::new();
    for candidate in processes_named(b"emulator")? {
        match process_args(candidate) {
            Ok(args) => {
                if is_shutdown_helper(&args, &target) {
                    pids.push(candidate);
                }
            }
            Err(_) => match native_status(candidate)? {
                NativeStatus::Running(_) => pids.push(candidate),
                NativeStatus::Zombie(_) | NativeStatus::Absent => {}
            },
        }
    }
    pids.sort_unstable();
    pids.dedup();
    Ok(pids)
}

fn is_shutdown_helper(args: &[String], target: &str) -> bool {
    args.first()
        .and_then(|program| {
            PathBuf::from(program)
                .file_name()
                .map(|name| name == "emulator")
        })
        .unwrap_or(false)
        && args
            .windows(2)
            .any(|pair| pair[0] == "-kill" && pair[1] == target)
}

/// Non-zombie PIDs whose `p_comm` equals `name`, from `KERN_PROC_ALL`.
fn processes_named(name: &[u8]) -> io::Result<Vec<u32>> {
    let mut mib = [1, 14, 0]; // CTL_KERN, KERN_PROC, KERN_PROC_ALL
    for _ in 0..8 {
        let mut len = 0usize;
        // SAFETY: size query; no buffer is written.
        if unsafe {
            sysctl(
                mib.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let count = len / KINFO_PROC_SIZE + 32;
        let mut table: Vec<KinfoProc> = (0..count)
            .map(|_| KinfoProc([0; KINFO_PROC_SIZE]))
            .collect();
        let mut len = count * KINFO_PROC_SIZE;
        // SAFETY: table is `len` writable bytes with kinfo_proc alignment.
        if unsafe {
            sysctl(
                mib.as_mut_ptr(),
                3,
                table.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        } != 0
        {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(12) {
                continue; // ENOMEM: the table grew between the two calls.
            }
            return Err(error);
        }
        if !len.is_multiple_of(KINFO_PROC_SIZE) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected process table size",
            ));
        }
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { getuid() };
        return Ok(select_named(&table[..len / KINFO_PROC_SIZE], name, uid));
    }
    Err(io::Error::other("process table kept growing"))
}

/// Live processes of `uid` named `name`. Shutdown helpers run as the stopping user; another
/// user's process, whose arguments cannot be read, is never counted as one.
fn select_named(table: &[KinfoProc], name: &[u8], uid: u32) -> Vec<u32> {
    table
        .iter()
        .filter(|info| {
            kinfo_comm(&info.0) == name
                && info.0[36] as i8 != SZOMB
                && u32::from_ne_bytes(info.0[392..396].try_into().unwrap()) == uid
        })
        .map(|info| i32::from_ne_bytes(info.0[40..44].try_into().unwrap()))
        .filter(|pid| *pid > 0)
        .map(|pid| pid as u32)
        .collect()
}

/// Arguments from `KERN_PROCARGS2`.
fn process_args(pid: u32) -> io::Result<Vec<String>> {
    let pid = i32::try_from(pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid process PID"))?;
    let mut mib = [1, 49, pid]; // CTL_KERN, KERN_PROCARGS2
    let mut buffer = vec![0u8; 256 * 1024];
    let mut len = buffer.len();
    // SAFETY: buffer is `len` writable bytes; no new value is written.
    if unsafe {
        sysctl(
            mib.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    parse_procargs(&buffer[..len])
}

/// `argc`, the executable path, NUL padding, then `argc` NUL-terminated arguments.
fn parse_procargs(data: &[u8]) -> io::Result<Vec<String>> {
    let malformed = || io::Error::new(io::ErrorKind::InvalidData, "malformed process arguments");
    let argc = i32::from_ne_bytes(data.get(..4).ok_or_else(malformed)?.try_into().unwrap());
    let argc = usize::try_from(argc).map_err(|_| malformed())?;
    let rest = &data[4..];
    let path_end = rest
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(malformed)?;
    let mut rest = &rest[path_end..];
    while rest.first() == Some(&0) {
        rest = &rest[1..];
    }
    let mut args = Vec::with_capacity(argc);
    for _ in 0..argc {
        let end = rest
            .iter()
            .position(|byte| *byte == 0)
            .ok_or_else(malformed)?;
        args.push(String::from_utf8_lossy(&rest[..end]).into_owned());
        rest = &rest[end + 1..];
    }
    Ok(args)
}

pub fn terminate_launch_descendants(_launch_pid: u32, _timeout: Duration) -> io::Result<()> {
    // Unix reaping can release the launch PID, so descendants cannot be pinned safely here.
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "launch descendant cleanup is unsupported on macOS",
    ))
}

pub fn belongs_to_launch(owner_pid: u32, launch_pid: u32) -> io::Result<bool> {
    belongs_to_launch_with(owner_pid, launch_pid, parent_pid)
}

fn belongs_to_launch_with(
    owner_pid: u32,
    launch_pid: u32,
    mut parent: impl FnMut(u32) -> io::Result<u32>,
) -> io::Result<bool> {
    if owner_pid == 0 || launch_pid == 0 {
        return Ok(false);
    }
    let mut current = owner_pid;
    let mut visited = HashSet::new();
    for _ in 0..MAX_ANCESTRY_DEPTH {
        if current == launch_pid {
            return Ok(true);
        }
        if !visited.insert(current) {
            return Ok(false);
        }
        let next = match parent(current) {
            Ok(parent) if parent != 0 && parent != current => parent,
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        current = next;
    }
    Ok(false)
}

pub fn tcp_listener_image(_port: u16) -> io::Result<Option<(u32, PathBuf)>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "listener executable path lookup is unavailable on macOS",
    ))
}

#[repr(C)]
#[derive(Default)]
struct ProcTaskInfo {
    virtual_size: u64,
    resident_size: u64,
    total_user: u64,
    total_system: u64,
    threads_user: u64,
    threads_system: u64,
    counters: [i32; 12],
}

#[repr(C)]
#[derive(Default)]
struct MachTimebase {
    numer: u32,
    denom: u32,
}

extern "C" {
    fn proc_pidinfo(
        pid: i32,
        flavor: i32,
        arg: u64,
        buffer: *mut std::ffi::c_void,
        size: i32,
    ) -> i32;
    fn mach_timebase_info(info: *mut MachTimebase) -> i32;
}

const PROC_PIDTASKINFO: i32 = 4;

fn running_start(pid: u32) -> io::Result<String> {
    match native_status(pid)? {
        NativeStatus::Running(start) => Ok(start),
        NativeStatus::Zombie(_) | NativeStatus::Absent => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("process {pid} absent"),
        )),
    }
}

/// CPU times from `proc_pidinfo` are Mach absolute time units, not nanoseconds, on Apple
/// Silicon; they are converted with the host timebase.
pub fn process_sample(pid: u32) -> io::Result<ProcessSample> {
    let start = running_start(pid)?;
    let mut info = ProcTaskInfo::default();
    let size = size_of::<ProcTaskInfo>() as i32;
    let read = unsafe {
        proc_pidinfo(
            pid as i32,
            PROC_PIDTASKINFO,
            0,
            (&mut info as *mut ProcTaskInfo).cast(),
            size,
        )
    };
    if read != size {
        let error = io::Error::last_os_error();
        return Err(if running_start(pid).is_err() {
            io::Error::new(io::ErrorKind::NotFound, format!("process {pid} exited"))
        } else {
            io::Error::new(
                error.kind(),
                format!("process {pid} task info unreadable: {error}"),
            )
        });
    }
    if running_start(pid)? != start {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("process {pid} was replaced during sampling"),
        ));
    }
    let mut timebase = MachTimebase::default();
    if unsafe { mach_timebase_info(&mut timebase) } != 0 || timebase.denom == 0 {
        return Err(io::Error::other("mach timebase unavailable"));
    }
    let ticks = info.total_user as f64 + info.total_system as f64;
    Ok(ProcessSample {
        start,
        cpu_seconds: ticks * f64::from(timebase.numer) / f64::from(timebase.denom) / 1e9,
        resident_bytes: info.resident_size,
    })
}

pub fn process_stats(_pid: u32) -> io::Result<super::ProcessStats> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process stats are not implemented on macOS",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_sample_reads_identity_cpu_and_resident_memory() {
        assert_eq!(std::mem::size_of::<ProcTaskInfo>(), 96);
        let pid = std::process::id();
        let first = process_sample(pid).unwrap();
        assert_eq!(first.start, ProcessWatch::open(pid).unwrap().start_time());
        assert!(
            first.resident_bytes > 1024 * 1024,
            "{}",
            first.resident_bytes
        );
        let busy = Instant::now();
        let mut spin = 0u64;
        while busy.elapsed() < Duration::from_millis(200) {
            spin = std::hint::black_box(spin.wrapping_add(1));
        }
        let second = process_sample(pid).unwrap();
        let used = second.cpu_seconds - first.cpu_seconds;
        assert!((0.1..2.0).contains(&used), "{used}");

        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let sample = process_sample(child.id()).unwrap();
        assert_ne!(sample.start, first.start);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(
            process_sample(child.id()).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn lsof_pid_parser_is_strict_and_deduplicates_same_owner() {
        assert_eq!(parse_lsof_pids(b"123\n123\n").unwrap(), Some(123));
        assert_eq!(parse_lsof_pids(b"").unwrap(), None);
        assert!(parse_lsof_pids(b"123\n456\n").is_err());
        assert!(parse_lsof_pids(b"PID\n123\n").is_err());
        assert!(parse_lsof_pids(b"123x\n").is_err());
        assert!(parse_lsof_pids(b"0\n").is_err());
    }

    #[test]
    fn native_parent_pid_matches_ps_and_absent_is_not_found() {
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        assert_eq!(parent_pid(child.id()).unwrap(), std::process::id());
        let ps = Command::new(PS)
            .args(["-o", "ppid=", "-p", &std::process::id().to_string()])
            .output()
            .unwrap();
        let expected: u32 = String::from_utf8(ps.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(parent_pid(std::process::id()).unwrap(), expected);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(
            parent_pid(child.id()).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn lsof_listener_parser_maps_console_ports_and_rejects_shared_owners() {
        let output = b"p101\nf5\nn127.0.0.1:5554\nn[::1]:5554\np202\nf7\nn*:5556\nn*:5557\n";
        assert_eq!(
            parse_lsof_listeners(output).unwrap(),
            [(5554, 101), (5556, 202)]
        );
        assert_eq!(parse_lsof_listeners(b"").unwrap(), []);
        assert!(parse_lsof_listeners(b"p1\nn*:5554\np2\nn*:5554\n").is_err());
        assert!(parse_lsof_listeners(b"n*:5554\n").is_err());
        assert!(parse_lsof_listeners(b"p0\nn*:5554\n").is_err());
        assert!(parse_lsof_listeners(b"p1\nn*:x\n").is_err());
        assert!(parse_lsof_listeners(b"COMMAND\n").is_err());
    }

    #[test]
    fn process_status_parser_requires_one_row_with_start_time_and_state() {
        assert_eq!(
            parse_process_status(b"Mon Sep 29 18:20:49 2026     Ss\n", 99).unwrap(),
            ("Mon Sep 29 18:20:49 2026".to_owned(), false)
        );
        assert_eq!(
            parse_process_status(b"Mon Sep 29 18:20:49 2026     Z\n", 99).unwrap(),
            ("Mon Sep 29 18:20:49 2026".to_owned(), true)
        );
        assert!(parse_process_status(b"", 99).is_err());
        assert!(parse_process_status(b"Ss\n", 99).is_err());
        assert!(parse_process_status(b"first\nsecond\n", 99).is_err());
        assert!(parse_process_status(b"\xff", 99).is_err());
    }

    #[test]
    fn only_silent_ps_exit_one_proves_process_absent() {
        let kind = |code, out: &[u8], err: &[u8]| {
            classify_process_status(code, out, err, 99)
                .unwrap_err()
                .kind()
        };
        assert_eq!(kind(Some(1), b"", b""), io::ErrorKind::NotFound);
        for (code, out, err) in [
            (
                Some(1),
                b"".as_slice(),
                b"ps: process id too large\n".as_slice(),
            ),
            (Some(1), b"partial", b""),
            (Some(2), b"", b""),
            (None, b"", b""),
            (Some(0), b"", b""),
        ] {
            assert_ne!(kind(code, out, err), io::ErrorKind::NotFound);
        }
        assert!(
            classify_process_status(Some(0), b"Mon Sep 29 18:20:49 2026 Z\n", b"", 99)
                .unwrap()
                .1
        );
    }

    fn kinfo(seconds: i64, micros: i32, stat: i8, pid: i32) -> Vec<u8> {
        let mut info = vec![0; KINFO_PROC_SIZE];
        info[0..8].copy_from_slice(&seconds.to_ne_bytes());
        info[8..12].copy_from_slice(&micros.to_ne_bytes());
        info[36] = stat as u8;
        info[40..44].copy_from_slice(&pid.to_ne_bytes());
        info
    }

    #[test]
    fn kinfo_parser_distinguishes_running_zombie_absent_and_unknown() {
        assert_eq!(
            parse_kinfo(&kinfo(1795527561, 250107, 2, 7), KINFO_PROC_SIZE, 7).unwrap(),
            NativeStatus::Running("native-v1:1795527561.250107".into())
        );
        assert_eq!(
            parse_kinfo(&kinfo(1795527561, 5, SZOMB, 7), KINFO_PROC_SIZE, 7).unwrap(),
            NativeStatus::Zombie("native-v1:1795527561.000005".into())
        );
        assert_eq!(
            parse_kinfo(&[0; KINFO_PROC_SIZE], 0, 7).unwrap(),
            NativeStatus::Absent
        );
        for (info, len) in [
            (kinfo(1795527561, 1, 2, 8), KINFO_PROC_SIZE),
            (kinfo(1795527561, 1, 2, 7), 600),
            (kinfo(0, 1, 2, 7), KINFO_PROC_SIZE),
            (kinfo(1795527561, 1_000_000, 2, 7), KINFO_PROC_SIZE),
            (kinfo(1795527561, -1, 2, 7), KINFO_PROC_SIZE),
        ] {
            assert_eq!(
                parse_kinfo(&info, len, 7).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn native_identity_is_microsecond_and_matches_live_process() {
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let watch = ProcessWatch::open(child.id()).unwrap();
        let start = watch.start_time().strip_prefix(NATIVE_START).unwrap();
        parse_native_start(start).unwrap();
        assert!(watch.is_alive().unwrap());
        assert!(watch.same_process().unwrap());
        // Same PID with any other start time is a reused PID, never the recorded launch.
        let (seconds, micros) = start.split_once('.').unwrap();
        let other = format!(
            "{NATIVE_START}{seconds}.{:06}",
            (micros.parse::<u32>().unwrap() + 1) % 1_000_000
        );
        let reused = ProcessWatch::recorded(child.id(), &other);
        assert!(!reused.is_alive().unwrap());
        assert!(!reused.same_process().unwrap());
        child.kill().unwrap();
        // Unreaped: a zombie is the same process but no longer alive.
        let deadline = Instant::now() + Duration::from_secs(10);
        while watch.is_alive().unwrap() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(watch.same_process().unwrap());
        child.wait().unwrap();
        assert!(!watch.same_process().unwrap());
        assert_eq!(
            ProcessWatch::open(child.id()).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn legacy_lstart_identity_is_compared_in_ps_representation() {
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let (lstart, _) = process_status(child.id()).unwrap();
        let legacy = ProcessWatch::recorded(child.id(), &lstart);
        assert!(legacy.is_alive().unwrap());
        assert!(legacy.same_process().unwrap());
        let mismatch = ProcessWatch::recorded(child.id(), "Thu Jan  1 00:00:00 1970");
        assert_eq!(
            mismatch.same_process().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!legacy.is_alive().unwrap());
        assert!(!mismatch.same_process().unwrap());
    }

    #[test]
    fn malformed_native_identity_is_unknown_not_exited() {
        let pid = std::process::id();
        for value in [
            "native-v1:",
            "native-v1:123",
            "native-v1:123.45",
            "native-v1:0.000001",
            "native-v1:-5.000001",
            "native-v1:12a.000001",
            "native-v1:1.0000001",
        ] {
            let watch = ProcessWatch::recorded(pid, value);
            assert_eq!(
                watch.is_alive().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(
                watch.same_process().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn unreaped_exited_child_is_not_alive() {
        let mut child = Command::new("/usr/bin/true").spawn().unwrap();
        let watch = ProcessWatch::open(child.id()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while watch.is_alive().unwrap() {
            assert!(
                Instant::now() < deadline,
                "exited child still reported alive"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        child.wait().unwrap();
    }

    #[test]
    fn shutdown_helper_match_requires_emulator_and_exact_kill_target() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert!(is_shutdown_helper(
            &args(&["/sdk/emulator", "-kill", "77", "-sleep", "20"]),
            "77"
        ));
        assert!(!is_shutdown_helper(
            &args(&["/sdk/emulator", "-kill", "770"]),
            "77"
        ));
        assert!(!is_shutdown_helper(
            &args(&["/other/tool", "-kill", "77"]),
            "77"
        ));
        assert!(!is_shutdown_helper(
            &args(&["/sdk/emulator", "-kill"]),
            "77"
        ));
        assert!(!is_shutdown_helper(&[], "77"));
    }

    #[test]
    fn persistent_controller_requires_native_path_and_exact_dashboard_args() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let executable = PathBuf::from("/Applications/Emu Trim/emutrim");
        assert!(is_persistent_controller(
            &executable,
            &executable,
            &args(&["spoofed", "dashboard"])
        ));
        assert!(!is_persistent_controller(
            PathBuf::from("/Applications/Other/tool").as_path(),
            &executable,
            &args(&["/Applications/Emu Trim/emutrim", "dashboard"])
        ));
        assert!(!is_persistent_controller(
            &executable,
            &executable,
            &args(&["/Applications/Emu Trim/emutrim", "dashboard", "--extra"])
        ));
        assert!(!is_persistent_controller(
            &executable,
            &executable,
            &args(&["/Applications/Emu Trim/emutrim", "status"])
        ));
    }

    #[test]
    fn native_controller_inspection_uses_real_process_identity_before_arguments() {
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let watch = ProcessWatch::open(child.id()).unwrap();
        assert!(!process_is_persistent_controller(child.id(), watch.start_time()).unwrap());
        assert!(!process_is_persistent_controller(child.id(), "native-v1:1.000001").unwrap());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!process_is_persistent_controller(child.id(), watch.start_time()).unwrap());
    }

    #[test]
    #[ignore = "requires a separately built EmuTrim binary and exclusive dashboard port"]
    fn native_controller_inspection_classifies_real_dashboard_process() {
        use std::io::{Read, Write};
        use std::net::TcpStream;
        use std::sync::{Mutex, OnceLock};

        static DASHBOARD_TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        let _lock = DASHBOARD_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();

        fn listener_pid() -> Option<u32> {
            let output = Command::new(LSOF)
                .args(["-nP", "-a", "-iTCP:8765", "-sTCP:LISTEN", "-t"])
                .output()
                .unwrap();
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .next()
                .and_then(|pid| pid.parse().ok())
        }

        let binary = PathBuf::from(
            std::env::var_os("EMUTRIM_TEST_BINARY")
                .expect("EMUTRIM_TEST_BINARY must name the clean-built candidate binary"),
        );
        assert!(
            binary.is_file(),
            "test binary does not exist: {}",
            binary.display()
        );
        let expected = binary.canonicalize().unwrap();
        assert!(
            listener_pid().is_none(),
            "dashboard port 8765 already occupied"
        );
        let child = Command::new(&binary).arg("dashboard").spawn().unwrap();
        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let child = ChildGuard(child);
        let watch = ProcessWatch::open(child.0.id()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while TcpStream::connect(("127.0.0.1", 8765)).is_err() {
            assert!(
                Instant::now() < deadline,
                "dashboard did not become responsive"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(listener_pid(), Some(child.0.id()));
        assert!(process_is_persistent_controller_with_expected(
            child.0.id(),
            watch.start_time(),
            &expected
        )
        .unwrap());
        assert!(!process_is_persistent_controller_with_expected(
            child.0.id(),
            "native-v1:1.000001",
            &expected
        )
        .unwrap());
        let mut request = TcpStream::connect(("127.0.0.1", 8765)).unwrap();
        request
            .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        request.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"));

        use std::os::unix::process::CommandExt;
        let mut spoofed = Command::new(&binary);
        spoofed.arg("dashboard").arg0("spoofed-emutrim");
        let spoofed = ChildGuard(spoofed.spawn().unwrap());
        let spoofed_watch = ProcessWatch::open(spoofed.0.id()).unwrap();
        assert!(process_is_persistent_controller_with_expected(
            spoofed.0.id(),
            spoofed_watch.start_time(),
            &expected
        )
        .unwrap());
        let mut other = Command::new(&binary);
        other.arg("dashboard").arg("--not-dashboard");
        let other = ChildGuard(other.spawn().unwrap());
        assert!(!process_is_persistent_controller_with_expected(
            other.0.id(),
            ProcessWatch::open(other.0.id()).unwrap().start_time(),
            &expected
        )
        .unwrap());
    }

    #[test]
    fn helper_candidates_are_live_processes_of_the_current_user() {
        let entry = |pid: i32, comm: &[u8], stat: i8, uid: u32| {
            let mut info = KinfoProc([0; KINFO_PROC_SIZE]);
            info.0[40..44].copy_from_slice(&pid.to_ne_bytes());
            info.0[243..243 + comm.len()].copy_from_slice(comm);
            info.0[36] = stat as u8;
            info.0[392..396].copy_from_slice(&uid.to_ne_bytes());
            info
        };
        let table = [
            entry(10, b"emulator", 2, 501),
            entry(11, b"emulator", 2, 502),
            entry(12, b"emulator", SZOMB, 501),
            entry(13, b"emulator-x", 2, 501),
            entry(14, b"qemu-system", 2, 501),
            entry(0, b"emulator", 2, 501),
        ];
        assert_eq!(select_named(&table, b"emulator", 501), [10]);
    }

    #[test]
    fn procargs_parser_skips_path_padding_and_rejects_truncation() {
        let mut data = 3i32.to_ne_bytes().to_vec();
        data.extend_from_slice(b"/sdk/emulator\0\0\0/sdk/emulator\0-kill\x0077\0ENV=1\0");
        assert_eq!(
            parse_procargs(&data).unwrap(),
            ["/sdk/emulator", "-kill", "77"]
        );
        assert!(parse_procargs(&data[..data.len() - 12]).is_err());
        assert!(parse_procargs(b"\x01").is_err());
        assert!(parse_procargs(&(-1i32).to_ne_bytes()).is_err());
    }

    #[test]
    fn native_helper_scan_finds_processes_by_name_and_reads_their_arguments() {
        let dir = std::env::temp_dir().join(format!("emutrim-helper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let emulator = dir.join("emulator");
        std::fs::copy("/bin/sleep", &emulator).unwrap();
        let mut child = Command::new(&emulator).arg("30").spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !processes_named(b"emulator").unwrap().contains(&child.id()) {
            assert!(Instant::now() < deadline, "named process not listed");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(process_args(child.id()).unwrap()[1], "30");
        assert!(!shutdown_helper_pids(77, Instant::now())
            .unwrap()
            .contains(&child.id()));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!processes_named(b"emulator").unwrap().contains(&child.id()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ancestry_is_bounded_and_fails_closed_on_missing_or_cycles() {
        assert!(!belongs_to_launch(0, 1).unwrap());
        let parents: std::collections::HashMap<u32, u32> =
            [(3, 2), (2, 1), (4, 9), (9, 4), (8, 0)].into();
        assert!(belongs_to_launch_with(1, 1, |_| unreachable!()).unwrap());
        assert!(belongs_to_launch_with(2, 1, |pid| Ok(parents[&pid])).unwrap());
        assert!(belongs_to_launch_with(3, 1, |pid| Ok(parents[&pid])).unwrap());
        assert!(!belongs_to_launch_with(4, 1, |pid| Ok(parents[&pid])).unwrap());
        assert!(!belongs_to_launch_with(8, 1, |pid| Ok(parents[&pid])).unwrap());
        assert!(!belongs_to_launch_with(7, 1, |_| Err(io::ErrorKind::NotFound.into())).unwrap());
        assert!(!belongs_to_launch_with(3, 1, |_| Ok(2)).unwrap());
        assert!(!belongs_to_launch_with(3, 1, |_| Ok(3)).unwrap());
        assert!(!belongs_to_launch_with(3, 99, |_| Ok(3)).unwrap());
        assert!(!belongs_to_launch_with(300, 1, |pid| Ok(pid - 1)).unwrap());
    }
}
