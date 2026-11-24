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
    parse_kinfo(&info.0, len, pid)
}

/// kinfo_proc offsets (macOS SDK, arm64): p_starttime 0 (i64 sec, i32 usec at 8), p_stat 36, p_pid 40.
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
    if pid == 0 || pid > i32::MAX as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid process PID",
        ));
    }
    let pid_arg = pid.to_string();
    let output = Command::new(PS)
        .args(["-o", "ppid=", "-p", &pid_arg])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("process {pid} unavailable"),
        ));
    }
    parse_parent_pid(&output.stdout, pid)
}

pub fn process_parent_pid(pid: u32) -> io::Result<Option<u32>> {
    let parent = parent_pid(pid)?;
    Ok((parent != 0 && parent != pid).then_some(parent))
}

pub fn shutdown_helper_pids(pid: u32, _deadline: Instant) -> io::Result<Vec<u32>> {
    let output = Command::new(PS).args(["-axo", "pid=,command="]).output()?;
    if !output.status.success() {
        return Err(io::Error::other("failed to inspect Emulator processes"));
    }
    parse_shutdown_helper_pids(&output.stdout, pid)
}

fn parse_shutdown_helper_pids(output: &[u8], target_pid: u32) -> io::Result<Vec<u32>> {
    let text = std::str::from_utf8(output)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ps output is not UTF-8"))?;
    let target = target_pid.to_string();
    let mut pids = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Some((pid, command)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        if !pid.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let pid = pid
            .parse::<u32>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid process PID"))?;
        if pid != 0
            && PathBuf::from(command.split_whitespace().next().unwrap_or_default())
                .file_name()
                .is_some_and(|name| name == "emulator")
            && command
                .split_whitespace()
                .collect::<Vec<_>>()
                .windows(2)
                .any(|args| args == ["-kill", target.as_str()])
        {
            pids.push(pid);
        }
    }
    pids.sort_unstable();
    pids.dedup();
    Ok(pids)
}

fn parse_parent_pid(output: &[u8], pid: u32) -> io::Result<u32> {
    let text = std::str::from_utf8(output)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ps parent PID is not UTF-8"))?;
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let value = lines.next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("process {pid} unavailable"),
        )
    })?;
    if lines.next().is_some() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed ps parent PID output",
        ));
    }
    value
        .parse::<u32>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid ps parent PID"))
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
    fn lsof_pid_parser_is_strict_and_deduplicates_same_owner() {
        assert_eq!(parse_lsof_pids(b"123\n123\n").unwrap(), Some(123));
        assert_eq!(parse_lsof_pids(b"").unwrap(), None);
        assert!(parse_lsof_pids(b"123\n456\n").is_err());
        assert!(parse_lsof_pids(b"PID\n123\n").is_err());
        assert!(parse_lsof_pids(b"123x\n").is_err());
        assert!(parse_lsof_pids(b"0\n").is_err());
    }

    #[test]
    fn parent_pid_parser_requires_one_numeric_row() {
        assert_eq!(parse_parent_pid(b" 42\n", 99).unwrap(), 42);
        assert_eq!(parse_parent_pid(b"0\n", 99).unwrap(), 0);
        assert!(parse_parent_pid(b"", 99).is_err());
        assert!(parse_parent_pid(b"42\n43\n", 99).is_err());
        assert!(parse_parent_pid(b"PPID\n", 99).is_err());
        assert!(parse_parent_pid(b"99999999999999999999\n", 99).is_err());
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
    fn shutdown_helper_parser_matches_exact_emulator_kill_target() {
        let ps = b" 101 /sdk/emulator -kill 77 -sleep 20\n102 /sdk/emulator -kill 770 -sleep 20\n103 /other/tool -kill 77\n";
        assert_eq!(parse_shutdown_helper_pids(ps, 77).unwrap(), [101]);
        assert!(parse_shutdown_helper_pids(b"\xff", 77).is_err());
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
