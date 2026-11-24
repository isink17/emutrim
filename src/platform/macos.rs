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

pub struct ProcessWatch {
    pid: u32,
    start_time: String,
}

impl ProcessWatch {
    pub fn open(pid: u32) -> io::Result<Self> {
        Ok(Self {
            pid,
            start_time: process_status(pid)?.0,
        })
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

    pub fn is_alive(&self) -> io::Result<bool> {
        match process_status(self.pid) {
            // A zombie has exited. Integrated reset stops the emulator it spawned
            // itself, so its unreaped child stays a zombie until EmuTrim exits.
            Ok((start_time, zombie)) => Ok(start_time == self.start_time && !zombie),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }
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
