// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Validating a process id read back from disk before it is signalled.
//!
//! A pid that a registry entry, a sidecar or a pid file names is data, not a
//! capability. Cast unchecked to `pid_t`, a stored `4294967295` becomes `-1`,
//! and `kill(-1, sig)` signals every process the caller may signal
//! (<https://man7.org/linux/man-pages/man2/kill.2.html>); `0` signals the
//! caller's own process group, and any other negative value a whole group.
//! A pid can also be stale: the process that wrote it has exited and the
//! number now names an unrelated process.
//!
//! [`validate_owned_pid`] admits a pid only when:
//!
//! 1. it is a plain process id: greater than 1 and no larger than `i32::MAX`,
//!    so it is never `0`, `1` (init) or negative once it is a `pid_t`;
//! 2. the process exists and its real user is this process's effective user
//!    (Linux: the `Uid:` line of `/proc/<pid>/status`; elsewhere `kill(pid, 0)`
//!    answering `EPERM` is refused);
//! 3. when the caller recorded the process's start time with the pid, the
//!    process still has that start time (Linux: field 22, `starttime`, of
//!    `/proc/<pid>/stat`, <https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html>),
//!    so a recycled pid is refused. A platform where the start time cannot be
//!    read skips this check.
//!
//! [`signal_owned_pid`] and [`signal_owned_process_group`] validate and then
//! signal; the group variant also requires the pid to lead its own group.

use std::fmt;

/// Why a recorded pid is not signalled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PidRefusal {
    /// `0`, `1`, or larger than `i32::MAX` (negative as a `pid_t`).
    OutOfRange,
    /// No such process.
    Gone,
    /// The process belongs to another user.
    NotOwned,
    /// The process has a different start time than recorded: the pid was
    /// reused by another process.
    Restarted,
    /// For a group signal: the process does not lead its own process group.
    NotGroupLeader,
    /// The platform has no way to signal a process.
    Unsupported,
}

impl fmt::Display for PidRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OutOfRange => "is not a plain process id (0, 1, or beyond i32::MAX)",
            Self::Gone => "names no running process",
            Self::NotOwned => "names a process of another user",
            Self::Restarted => "names a different process than the one recorded (pid reused)",
            Self::NotGroupLeader => "does not lead its own process group",
            Self::Unsupported => "cannot be signalled on this platform",
        })
    }
}

impl std::error::Error for PidRefusal {}

/// Whether `pid` is in the range of a plain process id (check 1 of the module
/// docs), answered as the `i32` a `pid_t` holds.
pub fn plain_pid(pid: u32) -> Option<i32> {
    i32::try_from(pid).ok().filter(|&pid| pid > 1)
}

/// The start time of process `pid`, an opaque value that differs between two
/// processes that held the same pid: on Linux, clock ticks since boot (field
/// 22 of `/proc/<pid>/stat`); on macOS, microseconds since the epoch
/// (`proc_pidinfo(PROC_PIDTBSDINFO)`'s `pbi_start_tvsec`/`pbi_start_tvusec`,
/// <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/proc_info.h>).
/// `None` elsewhere or when it cannot be read.
pub fn process_start_time(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        parse_stat_start_time(&stat)
    }
    #[cfg(target_os = "macos")]
    {
        bsd_info(pid).map(|info| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// The BSD information of process `pid` (macOS).
#[cfg(target_os = "macos")]
fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    let pid = plain_pid(pid)?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` is a writable buffer of exactly `size` bytes; the call
    // fills at most `size` bytes and answers how many it wrote.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    // SAFETY: a full-size answer initialised the whole struct (it was
    // zeroed before, so a partial one is still a valid value, but refused).
    (written == size).then(|| unsafe { info.assume_init() })
}

/// Field 22 of a `/proc/<pid>/stat` line. The command name (field 2) is in
/// parentheses and may itself contain spaces and parentheses, so the fields
/// are counted after the **last** `)`: the first one after it is field 3.
pub fn parse_stat_start_time(stat: &str) -> Option<u64> {
    let (_, after_name) = stat.rsplit_once(')')?;
    after_name.split_whitespace().nth(22 - 3)?.parse().ok()
}

/// The real user id of process `pid` (the first number of the `Uid:` line of
/// `/proc/<pid>/status`), on Linux.
#[cfg(target_os = "linux")]
fn process_real_uid(pid: i32) -> Option<u32> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Validate `pid` for signalling (module docs), with the start time recorded
/// alongside it, if any. Answers the `pid_t` to signal.
pub fn validate_owned_pid(pid: u32, recorded_start_time: Option<u64>) -> Result<i32, PidRefusal> {
    let pid_t = plain_pid(pid).ok_or(PidRefusal::OutOfRange)?;
    #[cfg(target_os = "linux")]
    {
        let uid = process_real_uid(pid_t).ok_or(PidRefusal::Gone)?;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if uid != unsafe { libc::geteuid() } {
            return Err(PidRefusal::NotOwned);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let info = bsd_info(pid).ok_or(PidRefusal::Gone)?;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if info.pbi_ruid != unsafe { libc::geteuid() } {
            return Err(PidRefusal::NotOwned);
        }
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        // SAFETY: signal 0 only checks existence and permission.
        if unsafe { libc::kill(pid_t, 0) } != 0 {
            return Err(match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EPERM) => PidRefusal::NotOwned,
                _ => PidRefusal::Gone,
            });
        }
    }
    if let Some(recorded) = recorded_start_time {
        match process_start_time(pid) {
            Some(now) if now != recorded => return Err(PidRefusal::Restarted),
            None if cfg!(any(target_os = "linux", target_os = "macos")) => {
                return Err(PidRefusal::Gone);
            }
            _ => {}
        }
    }
    Ok(pid_t)
}

/// Send `signal` to process `pid` once [`validate_owned_pid`] admits it.
#[cfg(unix)]
pub fn signal_owned_pid(
    pid: u32,
    recorded_start_time: Option<u64>,
    signal: i32,
) -> Result<(), PidRefusal> {
    let pid_t = validate_owned_pid(pid, recorded_start_time)?;
    // SAFETY: `pid_t` is a positive pid other than init's.
    if unsafe { libc::kill(pid_t, signal) } != 0 {
        return Err(PidRefusal::Gone);
    }
    Ok(())
}

/// Send `signal` to the process group led by `pid` (`kill(-pid, …)`) once
/// [`validate_owned_pid`] admits `pid` and it leads its own group
/// (`getpgid(pid) == pid`, as a session leader made by `setsid` does).
#[cfg(unix)]
pub fn signal_owned_process_group(
    pid: u32,
    recorded_start_time: Option<u64>,
    signal: i32,
) -> Result<(), PidRefusal> {
    let pid_t = validate_owned_pid(pid, recorded_start_time)?;
    // SAFETY: `getpgid` only reads the process's group id.
    if unsafe { libc::getpgid(pid_t) } != pid_t {
        return Err(PidRefusal::NotGroupLeader);
    }
    // SAFETY: `-pid_t` names the group `pid_t` leads; `pid_t > 1`.
    if unsafe { libc::kill(-pid_t, signal) } != 0 {
        return Err(PidRefusal::Gone);
    }
    Ok(())
}

/// A validated process of this user, held for signalling it more than once
/// (`SIGTERM`, then `SIGKILL` after a grace period) without the pid being
/// reused in between.
///
/// On Linux it holds a pidfd (`pidfd_open(2)`, Linux 5.3), opened after the
/// pid was validated and then checked again against the start time, so every
/// later signal (`pidfd_send_signal(2)`) reaches that process or nothing
/// (<https://man7.org/linux/man-pages/man2/pidfd_open.2.html>). Elsewhere, or
/// on a kernel without pidfds, it keeps the pid and the start time read when
/// it was opened, and re-validates both before each signal.
#[cfg(unix)]
#[derive(Debug)]
pub struct OwnedProcess {
    pid: u32,
    start_time: Option<u64>,
    #[cfg(target_os = "linux")]
    pidfd: Option<std::os::fd::OwnedFd>,
}

#[cfg(unix)]
impl OwnedProcess {
    /// Validate `pid` ([`validate_owned_pid`], with `recorded_start_time` if
    /// the caller recorded one) and hold it. The start time is read now when
    /// none was recorded, so the process signalled later is this one.
    pub fn open(pid: u32, recorded_start_time: Option<u64>) -> Result<Self, PidRefusal> {
        let start_time = recorded_start_time.or_else(|| process_start_time(pid));
        let pid_t = validate_owned_pid(pid, start_time)?;
        #[cfg(target_os = "linux")]
        {
            // SAFETY: `pidfd_open(pid, 0)` takes no pointers; a non-negative
            // answer is a new descriptor this handle then owns.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid_t, 0) };
            let pidfd = if fd >= 0 {
                use std::os::fd::FromRawFd;
                // SAFETY: `fd` is a fresh descriptor owned by nobody else.
                Some(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) })
            } else {
                None
            };
            // The pidfd names whatever had the pid when it was opened: check
            // that it is still the validated process.
            if pidfd.is_some() {
                validate_owned_pid(pid, start_time)?;
            }
            Ok(Self {
                pid,
                start_time,
                pidfd,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = pid_t;
            Ok(Self { pid, start_time })
        }
    }

    /// The pid.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Send `signal` to the held process. [`PidRefusal::Gone`] once it has
    /// exited (or, without a pidfd, when its pid now names another process).
    pub fn signal(&self, signal: i32) -> Result<(), PidRefusal> {
        #[cfg(target_os = "linux")]
        if let Some(pidfd) = &self.pidfd {
            use std::os::fd::AsRawFd;
            // SAFETY: a pidfd this handle owns, a null `siginfo` and no flags
            // (<https://man7.org/linux/man-pages/man2/pidfd_send_signal.2.html>).
            let sent = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    pidfd.as_raw_fd(),
                    signal,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                )
            };
            return if sent == 0 {
                Ok(())
            } else {
                Err(PidRefusal::Gone)
            };
        }
        signal_owned_pid(self.pid, self.start_time, signal)
    }
}

/// Non-Unix platforms have no signals.
#[cfg(not(unix))]
pub fn signal_owned_pid(
    _pid: u32,
    _recorded_start_time: Option<u64>,
    _signal: i32,
) -> Result<(), PidRefusal> {
    Err(PidRefusal::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values a planted pid uses to reach more than one process are never
    /// plain pids: `u32::MAX` is `-1` as a `pid_t` (every process), `0` the
    /// caller's group, `1` init, and anything past `i32::MAX` negative.
    #[test]
    fn group_and_broadcast_values_are_out_of_range() {
        for pid in [0, 1, u32::MAX, i32::MAX as u32 + 1, 3_000_000_000] {
            assert_eq!(plain_pid(pid), None, "{pid}");
            assert_eq!(
                validate_owned_pid(pid, None),
                Err(PidRefusal::OutOfRange),
                "{pid}"
            );
        }
        assert_eq!(plain_pid(2), Some(2));
        assert_eq!(plain_pid(i32::MAX as u32), Some(i32::MAX));
    }

    /// The start time is field 22, counted after the last `)` of the name.
    #[test]
    fn start_time_is_parsed_after_the_command_name() {
        let fields_3_to_21 = (3..=21).map(|n| n.to_string()).collect::<Vec<_>>().join(" ");
        let stat = format!("4242 (a (weird) name) {fields_3_to_21} 987654 23 24");
        assert_eq!(parse_stat_start_time(&stat), Some(987_654));
        assert_eq!(parse_stat_start_time("4242 (short) S 1"), None);
        assert_eq!(parse_stat_start_time("no parens"), None);
    }

    /// The positive control: this process is a plain pid of this user, with
    /// its own start time.
    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_validates_with_its_start_time_and_not_with_another() {
        let me = std::process::id();
        let start = process_start_time(me).expect("own start time");
        assert_eq!(validate_owned_pid(me, None), Ok(me as i32));
        assert_eq!(validate_owned_pid(me, Some(start)), Ok(me as i32));
        assert_eq!(
            validate_owned_pid(me, Some(start.wrapping_add(1))),
            Err(PidRefusal::Restarted),
            "a recorded start time that differs is a reused pid"
        );
    }

    /// A process of another user is refused: pid 1 is out of range, so use
    /// the first root-owned process with a higher pid, if the test is not
    /// itself root.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_of_another_user_is_refused() {
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let Some(foreign) = (2..4096u32).find(|&pid| process_real_uid(pid as i32) == Some(0))
        else {
            return; // a pid namespace with no root process visible
        };
        assert_eq!(validate_owned_pid(foreign, None), Err(PidRefusal::NotOwned));
    }

    /// A process that has exited is gone.
    #[cfg(unix)]
    #[test]
    fn an_exited_process_is_gone() {
        let mut child = std::process::Command::new("true").spawn().expect("spawn");
        let pid = child.id();
        child.wait().expect("wait");
        assert_eq!(validate_owned_pid(pid, None), Err(PidRefusal::Gone));
    }
    /// A held process is signalled through its handle, twice; once it has
    /// exited the handle answers `Gone` rather than signalling whatever took
    /// its pid. The control is the first signal, delivered.
    #[cfg(unix)]
    #[test]
    fn an_owned_process_is_signalled_until_it_is_gone() {
        let mut child = std::process::Command::new("sleep").arg("60").spawn().expect("spawn");
        let held = OwnedProcess::open(child.id(), None).expect("this user's child");
        assert_eq!(held.pid(), child.id());
        held.signal(0).expect("alive");
        held.signal(libc::SIGTERM).expect("terminated");
        child.wait().expect("reaped");
        assert_eq!(held.signal(libc::SIGKILL), Err(PidRefusal::Gone));
        assert_eq!(
            OwnedProcess::open(u32::MAX, None).err(),
            Some(PidRefusal::OutOfRange)
        );
    }

    /// macOS: this process's own start time is readable and stable. NOT RUN
    /// in this change (needs a Mac):
    /// `cargo test -p ah-domain-types --lib owned_process::tests::macos_start_time_is_read`.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_start_time_is_read() {
        let me = std::process::id();
        let start = process_start_time(me).expect("own start time");
        assert_eq!(process_start_time(me), Some(start));
        assert_eq!(validate_owned_pid(me, Some(start)), Ok(me as i32));
        assert_eq!(
            validate_owned_pid(me, Some(start + 1)),
            Err(PidRefusal::Restarted)
        );
    }
}
