// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether one process is running, and which process it is, at the cost of
//! that one process (`specs/Auto-Daemonization.md` § "Work that runs once per
//! host", R10; RA-M6 of the Single-Instance Work plan).
//!
//! `sysinfo`'s `refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]))`
//! reads all of `/proc` and every task directory before it keeps the one pid
//! it was asked for (about 15,000 system calls on a host with 1,560 processes
//! and 9,300 threads). Its callers used it as a liveness or identity check, on
//! timers and per session, so the cost grew with the host. This module is the
//! one shared helper for those checks; `clippy.toml` bans the `sysinfo` call
//! elsewhere and points here. It lives in `ah-proc-contain`, whose lock entry
//! already carries `sysinfo`, so the fallback adds no dependency edge to any
//! workspace that builds it.
//!
//! **On Linux** a check opens a pidfd for the pid (`pidfd_open(2)`: `ESRCH`
//! means no such process) and reads `/proc/<pid>/stat` once, for the start
//! time and the parent. The pidfd is checked after the read: a process that
//! was reaped between the two could have had its pid reused, so the read is
//! then not taken as its own. Exiting alone frees nothing, since a zombie
//! keeps its pid until it is reaped. A pidfd polls readable as soon as its
//! process exits, and newer kernels add a hangup once it is reaped
//! (`pidfd_open(2)`, NOTES). A process the poll finds exited without a hangup
//! is asked whether it was reaped: `pidfd_send_signal(2)` with signal 0 sends
//! nothing, and fails with `ESRCH` only once the process "has terminated and
//! been waited on". An answer that tells nothing drops the read, as the poll
//! alone did. Where the kernel has no `pidfd_open` (before 5.3), or that call
//! is refused, the read alone decides. The boot time the start time is
//! counted from is read from `/proc/stat` once per process.
//!
//! **Elsewhere** (macOS, Windows) the check is `sysinfo`'s, as before.
//!
//! **Units.** [`ProcessProbe::start_time`] is the value `sysinfo`'s
//! `Process::start_time` reports, Unix seconds (on Linux the boot time plus the
//! stat start time in whole seconds, exactly as `sysinfo` 0.32 computes it).
//! Start times recorded with `sysinfo` (owner markers, the workspace owner
//! heartbeat's arguments) therefore compare equal to what this reads.
//!
//! A zombie (exited, not yet reaped) still has its pid and its `/proc` entry
//! and is reported as running, as `sysinfo` reported it, until it is reaped.
//! A caller that must tell a zombie from a running process reads its state
//! itself.

/// What one process is: its pid, its parent and its start time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessProbe {
    /// The process id.
    pub pid: u32,
    /// Its parent's pid, `None` for a process without one (pid 1, or a parent
    /// the platform does not report).
    pub parent_pid: Option<u32>,
    /// When it started, in `sysinfo`'s units (see the module documentation).
    pub start_time: u64,
}

/// The process `pid` names now, or `None` when none does (or it cannot be
/// read).
#[must_use]
pub fn probe(pid: u32) -> Option<ProcessProbe> {
    platform::probe(pid)
}

/// Whether a process `pid` exists (a zombie counts).
#[must_use]
pub fn is_running(pid: u32) -> bool {
    probe(pid).is_some()
}

/// The start time of `pid`, in `sysinfo`'s units, or `None` if it is gone.
#[must_use]
pub fn start_time(pid: u32) -> Option<u64> {
    probe(pid).map(|process| process.start_time)
}

/// The parent of `pid`, or `None` if it is gone or has none.
#[must_use]
pub fn parent_pid(pid: u32) -> Option<u32> {
    probe(pid).and_then(|process| process.parent_pid)
}

/// Whether `pid` is still the process that started at `start_time` (not gone,
/// and not a reuse of its pid).
#[must_use]
pub fn is_same_process(pid: u32, start_time: u64) -> bool {
    probe(pid).is_some_and(|process| process.start_time == start_time)
}

#[cfg(target_os = "linux")]
pub use platform::{FsProcReader, ProcReader, probe_with};

#[cfg(target_os = "linux")]
mod platform {
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    use super::ProcessProbe;

    /// Reads files of a procfs tree by their path under its root (`stat`,
    /// `1234/stat`). The seam exists so a test can count what a check reads
    /// over a synthetic tree; production reads `/proc` ([`FsProcReader`]).
    pub trait ProcReader {
        /// The text of `relative` under the root.
        fn read(&self, relative: &Path) -> std::io::Result<String>;
    }

    /// A procfs tree on disk: `/proc`, or a directory laid out like it.
    #[derive(Debug, Clone)]
    pub struct FsProcReader {
        root: PathBuf,
    }

    impl FsProcReader {
        /// The tree rooted at `root`.
        #[must_use]
        pub fn new(root: impl Into<PathBuf>) -> Self {
            Self { root: root.into() }
        }
    }

    impl ProcReader for FsProcReader {
        fn read(&self, relative: &Path) -> std::io::Result<String> {
            std::fs::read_to_string(self.root.join(relative))
        }
    }

    pub(super) fn probe(pid: u32) -> Option<ProcessProbe> {
        let pidfd = Pidfd::open(pid);
        if matches!(pidfd, Pidfd::Gone) {
            return None;
        }
        let read = probe_stat(&FsProcReader::new("/proc"), pid, host_boot_time()?)?;
        pidfd.confirm(read)
    }

    /// [`super::probe`] over the procfs tree `reader` reads, without a pidfd
    /// (the tree need not be the running system's): `stat` for the boot time,
    /// then `<pid>/stat`, and nothing else.
    pub fn probe_with(reader: &impl ProcReader, pid: u32) -> Option<ProcessProbe> {
        let boot_time = boot_time(&reader.read(Path::new("stat")).ok()?)?;
        probe_stat(reader, pid, boot_time)
    }

    fn probe_stat(reader: &impl ProcReader, pid: u32, boot_time: u64) -> Option<ProcessProbe> {
        if pid == 0 {
            return None;
        }
        let text = reader.read(&Path::new(&pid.to_string()).join("stat")).ok()?;
        let (ppid, starttime) = parent_and_start_ticks(&text)?;
        Some(ProcessProbe {
            pid,
            parent_pid: Some(ppid).filter(|ppid| *ppid != 0),
            start_time: boot_time.saturating_add(starttime / clock_ticks_per_sec()),
        })
    }

    /// The parent (field 4) and the start time in clock ticks after boot
    /// (field 22) of a `/proc/<pid>/stat` line (proc(5)). The fields are
    /// counted after the last `)`, which closes the command name: a name may
    /// itself contain spaces and parentheses.
    pub(super) fn parent_and_start_ticks(stat: &str) -> Option<(u32, u64)> {
        let fields: Vec<&str> = stat.get(stat.rfind(')')? + 1..)?.split_whitespace().collect();
        // After the name: field 3 (the state) is index 0.
        Some((fields.get(1)?.parse().ok()?, fields.get(19)?.parse().ok()?))
    }

    #[cfg(test)]
    pub(super) fn clock_ticks_per_sec_for_tests() -> u64 {
        clock_ticks_per_sec()
    }

    /// The clock ticks per second `/proc/<pid>/stat` counts in
    /// (`sysconf(_SC_CLK_TCK)`); 100, the usual value, if it fails.
    fn clock_ticks_per_sec() -> u64 {
        // SAFETY: sysconf takes no pointers.
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        u64::try_from(ticks).ok().filter(|ticks| *ticks > 0).unwrap_or(100)
    }

    /// The host's boot time (`btime` in `/proc/stat`), read once per process.
    fn host_boot_time() -> Option<u64> {
        static BOOT_TIME: OnceLock<Option<u64>> = OnceLock::new();
        *BOOT_TIME.get_or_init(|| boot_time(&std::fs::read_to_string("/proc/stat").ok()?))
    }

    /// The `btime` of a `/proc/stat` text (proc(5)).
    fn boot_time(stat: &str) -> Option<u64> {
        stat.lines().find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
    }

    /// What `pidfd_open(2)` said about a pid.
    pub(super) enum Pidfd {
        Open(OwnedPidfd),
        /// `ESRCH`: no such process.
        Gone,
        /// No answer (a kernel without the call, a denied call): the stat
        /// read alone decides.
        Unknown,
    }

    impl Pidfd {
        pub(super) fn open(pid: u32) -> Self {
            let Ok(pid) = libc::pid_t::try_from(pid) else {
                return Self::Gone;
            };
            if pid <= 0 {
                return Self::Gone;
            }
            // SAFETY: pidfd_open takes a pid and flags and returns a new
            // descriptor or -1; no memory is passed.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
            if fd >= 0 {
                return Self::Open(OwnedPidfd(fd as libc::c_int));
            }
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::ESRCH) => Self::Gone,
                _ => Self::Unknown,
            }
        }

        /// `read`, a `stat` read of the pid made after this pidfd was opened,
        /// if it is the read of this pidfd's process. It is not once that
        /// process has been reaped: its pid was then free to be reused, and
        /// the read may describe another process. A zombie still holds its
        /// pid, so its read stands and it counts as running.
        pub(super) fn confirm(&self, read: ProcessProbe) -> Option<ProcessProbe> {
            match self {
                // No process had the pid when the pidfd was opened.
                Self::Gone => None,
                Self::Open(fd) if fd.reaped() => None,
                Self::Open(_) | Self::Unknown => Some(read),
            }
        }
    }

    /// A pidfd, closed when dropped.
    pub(super) struct OwnedPidfd(libc::c_int);

    impl OwnedPidfd {
        /// What a poll of the pidfd reports now (its `revents`), or nothing
        /// when the poll fails: readable once the process has exited, a
        /// zombie included, and on newer kernels a hangup as well once it has
        /// been reaped (pidfd_open(2), NOTES:
        /// <https://man7.org/linux/man-pages/man2/pidfd_open.2.html>).
        fn poll(&self) -> libc::c_short {
            let mut poll = libc::pollfd {
                fd: self.0,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd, a zero timeout.
            let ready = unsafe { libc::poll(&mut poll, 1, 0) };
            if ready > 0 { poll.revents } else { 0 }
        }

        /// Whether the process has been reaped ([`reaped_from`]), asking it
        /// with `pidfd_send_signal(2)` and signal 0 only if the poll cannot
        /// tell.
        fn reaped(&self) -> bool {
            reaped_from(self.poll(), || {
                crate::linux::pidfd::pidfd_send_signal_raw(self.0, 0)
            })
        }
    }

    /// Whether a process has been reaped (waited for), which is what frees
    /// its pid for reuse; exiting does not. `revents` is what a poll of its
    /// pidfd reported. `ask` sends it signal 0 with `pidfd_send_signal(2)`,
    /// which checks the process and sends nothing, and is called only when
    /// the poll cannot tell, so a running process costs no more than a poll.
    ///
    /// - Not readable: it has not exited.
    /// - A hangup: it has been reaped. pidfd_open(2): "When the task is
    ///   reaped, these interfaces produce a hangup event (EPOLLHUP)."
    /// - Readable without a hangup: it has exited. It is a zombie, unless the
    ///   kernel is older and reports a reaped process only as readable. The
    ///   call fails with `ESRCH` only once the process "has terminated and
    ///   been waited on"
    ///   (<https://man7.org/linux/man-pages/man2/pidfd_send_signal.2.html>).
    ///   Success, or `EPERM`/`EACCES` from the permission check (another
    ///   user's process), means it is still there: a zombie. Any other
    ///   answer tells nothing, so it counts as a reap and the read is
    ///   dropped, as the poll alone dropped it.
    ///
    /// `EPERM` is also what a seccomp filter that refuses the call returns.
    /// Where the kernel reports the hangup that question is never asked; on
    /// an older kernel, behind such a filter, a read of a pid that was reaped
    /// and reused after the pidfd was opened is kept.
    pub(super) fn reaped_from(
        revents: libc::c_short,
        ask: impl FnOnce() -> Result<(), crate::linux::PidFdError>,
    ) -> bool {
        if revents & libc::POLLHUP != 0 {
            return true;
        }
        if revents & libc::POLLIN == 0 {
            return false;
        }
        !matches!(
            ask(),
            Ok(()) | Err(crate::linux::PidFdError::PermissionDenied)
        )
    }

    impl Drop for OwnedPidfd {
        fn drop(&mut self) {
            // SAFETY: this descriptor is owned here and closed once.
            unsafe {
                libc::close(self.0);
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use super::ProcessProbe;

    // Off Linux `sysinfo` reads only the process asked for, so its call is
    // kept as it was.
    #[allow(clippy::disallowed_methods)]
    pub(super) fn probe(pid: u32) -> Option<ProcessProbe> {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
        let target = Pid::from_u32(pid);
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[target]),
            true,
            ProcessRefreshKind::new(),
        );
        let process = system.process(target)?;
        Some(ProcessProbe {
            pid,
            parent_pid: process.parent().map(Pid::as_u32),
            start_time: process.start_time(),
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    //! The counting tree below is the one stand-in, and it is justified:
    //! what is asserted is *which files of procfs a check reads*, which the
    //! real `/proc` cannot report (a system call count would include every
    //! other thread of the test runner). The tree it wraps is real files laid
    //! out as procfs, read by the production reader; the counter only records
    //! the paths. The check on the running system is tested against `sysinfo`
    //! itself, without a stand-in.

    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use super::*;

    /// A procfs tree on disk whose reads are recorded.
    struct CountingProcRoot {
        inner: FsProcReader,
        reads: RefCell<Vec<PathBuf>>,
    }

    impl ProcReader for CountingProcRoot {
        fn read(&self, relative: &Path) -> std::io::Result<String> {
            self.reads.borrow_mut().push(relative.to_path_buf());
            self.inner.read(relative)
        }
    }

    /// A `/proc/<pid>/stat` line for `pid` with parent `ppid` and start time
    /// `starttime` (clock ticks after boot); the other fields are plausible.
    fn stat_line(pid: u32, ppid: u32, starttime: u64) -> String {
        format!(
            "{pid} (proc {pid}) S {ppid} {pid} {pid} 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 \
             {starttime} 1000000 100 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0\n"
        )
    }

    /// RA-M6: a liveness check on a host of 2,000 processes reads only the
    /// boot time and the target's own `stat`, and answers its parent and its
    /// start time in `sysinfo`'s units.
    ///
    /// @spec specs/Auto-Daemonization.md#work-that-runs-once-per-host
    #[test]
    fn a_pid_liveness_check_reads_one_process() {
        let root = tempfile::tempdir().expect("scratch procfs");
        std::fs::write(root.path().join("stat"), "cpu 1 2 3\nbtime 1700000000\n").expect("stat");
        for pid in 1..=2000u32 {
            let dir = root.path().join(pid.to_string());
            std::fs::create_dir(&dir).expect("pid dir");
            std::fs::write(dir.join("stat"), stat_line(pid, 1, u64::from(pid) * 100))
                .expect("pid stat");
            std::fs::create_dir(dir.join("task")).expect("task dir");
        }
        let counting = CountingProcRoot {
            inner: FsProcReader::new(root.path()),
            reads: RefCell::new(Vec::new()),
        };

        let ticks = platform::clock_ticks_per_sec_for_tests();
        let found = probe_with(&counting, 1234).expect("pid 1234 exists");
        assert_eq!(found.pid, 1234);
        assert_eq!(found.parent_pid, Some(1));
        assert_eq!(found.start_time, 1_700_000_000 + 123_400 / ticks);
        let read: BTreeSet<PathBuf> = counting.reads.borrow().iter().cloned().collect();
        assert_eq!(
            read,
            BTreeSet::from([PathBuf::from("stat"), PathBuf::from("1234/stat")]),
            "only the boot time and the target's entry are read"
        );

        counting.reads.borrow_mut().clear();
        assert_eq!(probe_with(&counting, 4242), None, "a pid no process has");
        assert_eq!(counting.reads.borrow().len(), 2, "still one entry read");
        assert_eq!(probe_with(&counting, 0), None);
    }

    /// A command name with spaces and parentheses does not shift the fields.
    #[test]
    fn the_stat_fields_are_counted_after_the_name() {
        assert_eq!(
            platform::parent_and_start_ticks(&stat_line(7, 3, 999)),
            Some((3, 999))
        );
        let odd = stat_line(7, 3, 999).replace("(proc 7)", "(a (weird) ) name)");
        assert_eq!(platform::parent_and_start_ticks(&odd), Some((3, 999)));
        assert_eq!(platform::parent_and_start_ticks("7 (x) S"), None);
    }

    /// On the running system the check agrees with `sysinfo` on this
    /// process's parent and start time (the values markers already store),
    /// and a process that has exited and been reaped is gone.
    ///
    /// Serial under `process_state`: a test of that key may reap every child
    /// of this process (`waitpid(-1, …)`), which would take the child this
    /// test reaps itself.
    #[test]
    #[serial_test::serial(process_state)]
    #[allow(clippy::disallowed_methods)] // the reference the helper must match
    fn the_check_agrees_with_sysinfo_and_sees_an_exit() {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
        let own = std::process::id();
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[Pid::from_u32(own)]),
            true,
            ProcessRefreshKind::new(),
        );
        let reference = system.process(Pid::from_u32(own)).expect("this process");
        let found = probe(own).expect("this process is running");
        assert_eq!(found.start_time, reference.start_time());
        assert_eq!(found.parent_pid, reference.parent().map(Pid::as_u32));
        assert!(is_same_process(own, reference.start_time()));
        assert!(!is_same_process(own, reference.start_time() + 1));

        let mut child = std::process::Command::new("true").spawn().expect("spawn true");
        let pid = child.id();
        child.wait().expect("reap");
        assert!(!is_running(pid), "an exited, reaped child is gone");
    }

    /// A `sleep` child of this test, killed and reaped when dropped, so a
    /// failed assertion leaves nothing running or unreaped behind it.
    struct Sleeper(std::process::Child);

    impl Sleeper {
        fn spawn() -> std::io::Result<Self> {
            std::process::Command::new("sleep").arg("60").spawn().map(Self)
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            // Both are no-ops for a child the test has already reaped.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Block until this process's child `pid` has exited, and leave it
    /// unreaped: a zombie. `waitid(2)` with `WNOWAIT` reports the exit and
    /// leaves the child waitable
    /// (<https://man7.org/linux/man-pages/man2/waitid.2.html>).
    fn wait_until_exited_unreaped(pid: u32) {
        loop {
            // SAFETY: an all-zero siginfo_t is a valid value; waitid fills it.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: a wait for this test's own child, into a siginfo_t this
            // frame owns; WNOWAIT reaps nothing.
            let waited =
                unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) };
            if waited == 0 {
                // SAFETY: waitid filled in a SIGCHLD siginfo_t, which sets si_pid.
                let exited = unsafe { info.si_pid() };
                assert_eq!(
                    i64::from(exited),
                    i64::from(pid),
                    "waitid reported another child"
                );
                return;
            }
            let error = std::io::Error::last_os_error();
            assert_eq!(
                error.raw_os_error(),
                Some(libc::EINTR),
                "waitid({pid}): {error}"
            );
        }
    }

    /// A child that has exited is a zombie until its parent waits for it: it
    /// keeps its pid, its `/proc` entry, its parent and its start time, and
    /// the check reports it as running, as the module documentation says and
    /// as `sysinfo`, which the check replaced, did. Once reaped it is gone.
    ///
    /// Serial under `process_state`: a test of that key may reap every child
    /// of this process (`waitpid(-1, …)`), which would take the zombie.
    ///
    /// @spec specs/Auto-Daemonization.md#work-that-runs-once-per-host
    #[test]
    #[serial_test::serial(process_state)]
    fn a_zombie_counts_as_running_until_it_is_reaped() {
        let own = std::process::id();
        let mut child = Sleeper::spawn().expect("spawn sleep");
        let pid = child.0.id();
        let running = probe(pid).expect("a running child");
        assert_eq!(running.parent_pid, Some(own), "the child of this process");

        child.0.kill().expect("kill the child");
        wait_until_exited_unreaped(pid);
        assert_eq!(
            probe(pid),
            Some(running),
            "a zombie is still the process that started, with its parent and start time"
        );
        assert!(
            is_running(pid),
            "a zombie (exited, not yet reaped) counts as running"
        );
        assert_eq!(start_time(pid), Some(running.start_time));
        assert_eq!(parent_pid(pid), Some(own));
        assert!(is_same_process(pid, running.start_time));

        child.0.wait().expect("reap the child");
        assert_eq!(probe(pid), None, "a reaped child is gone");
        assert!(!is_running(pid), "a reaped child is not running");
        assert!(!is_same_process(pid, running.start_time));
    }

    /// The pid-reuse guard, with the reap placed between the pidfd's opening
    /// and the check after the read, where a live run cannot place it: a read
    /// stands while the process holds its pid, running or a zombie, and not
    /// once it has been reaped, when the pid may already name another process.
    ///
    /// Serial under `process_state`, as the test above.
    #[test]
    #[serial_test::serial(process_state)]
    fn a_read_stands_until_its_process_is_reaped() {
        let mut child = Sleeper::spawn().expect("spawn sleep");
        let pid = child.0.id();
        let pidfd = platform::Pidfd::open(pid);
        assert!(
            matches!(pidfd, platform::Pidfd::Open(_)),
            "no pidfd for a running child, so this test would prove nothing"
        );
        let read = probe(pid).expect("a running child");
        assert_eq!(
            pidfd.confirm(read),
            Some(read),
            "a running process holds its pid"
        );

        child.0.kill().expect("kill the child");
        wait_until_exited_unreaped(pid);
        assert_eq!(
            pidfd.confirm(read),
            Some(read),
            "a zombie still holds its pid"
        );

        child.0.wait().expect("reap the child");
        assert_eq!(
            pidfd.confirm(read),
            None,
            "a reaped process's pid is free for reuse, so a read made after its pidfd was \
             opened may be another process's"
        );
    }

    /// The reap decision cell by cell, whatever the running kernel reports
    /// (the test above sees only its own kernel's poll): what the poll tells
    /// is not asked; a process that exited without a hangup is asked, and
    /// only `ESRCH` or an answer that tells nothing drops the read.
    #[test]
    fn the_reap_check_asks_only_what_the_poll_cannot_tell() {
        use crate::linux::PidFdError;
        let not_asked = || -> Result<(), PidFdError> { panic!("asked although the poll told") };
        assert!(!platform::reaped_from(0, not_asked), "not exited");
        assert!(
            platform::reaped_from(libc::POLLIN | libc::POLLHUP, not_asked),
            "a hangup is a reap"
        );
        assert!(
            platform::reaped_from(libc::POLLHUP, not_asked),
            "a hangup is a reap, readable or not"
        );

        // Readable without a hangup: a zombie, or a process reaped on a
        // kernel that reports no hangup.
        let asked = |answer: Result<(), PidFdError>| platform::reaped_from(libc::POLLIN, || answer);
        assert!(!asked(Ok(())), "it is still there: a zombie");
        assert!(
            !asked(Err(PidFdError::PermissionDenied)),
            "EPERM/EACCES: another user's process, still there"
        );
        assert!(asked(Err(PidFdError::ProcessNotFound)), "ESRCH: reaped");
        assert!(
            asked(Err(PidFdError::NotSupported)),
            "a call refused with ENOSYS tells nothing, so the read is dropped"
        );
        assert!(
            asked(Err(PidFdError::InvalidPid)),
            "EINVAL tells nothing, so the read is dropped"
        );
        assert!(
            asked(Err(PidFdError::IoError("EBADF".to_owned()))),
            "any other error tells nothing, so the read is dropped"
        );
    }

    /// The reading RA-M6 records: CPU time per liveness check of this
    /// process on the running host, `sysinfo`'s per-pid refresh against
    /// [`probe`]. Ignored, because it measures the host; run it with
    /// `--run-ignored only` and read the numbers on stderr.
    #[test]
    #[ignore = "a measurement of the host, not a check"]
    #[allow(clippy::disallowed_methods)] // the call being measured
    fn measure_cpu_per_liveness_check() {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
        fn cpu() -> std::time::Duration {
            // SAFETY: getrusage fills the struct it is given.
            let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
            unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut usage) };
            let to = |t: libc::timeval| {
                std::time::Duration::from_secs(t.tv_sec as u64)
                    + std::time::Duration::from_micros(t.tv_usec as u64)
            };
            to(usage.ru_utime) + to(usage.ru_stime)
        }
        let own = std::process::id();
        let runs = 50u32;
        let before = cpu();
        for _ in 0..runs {
            let mut system = System::new();
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[Pid::from_u32(own)]),
                true,
                ProcessRefreshKind::new(),
            );
            assert!(system.process(Pid::from_u32(own)).is_some());
        }
        let sysinfo_cpu = (cpu() - before) / runs;
        let before = cpu();
        for _ in 0..runs * 100 {
            assert!(is_running(own));
        }
        let probe_cpu = (cpu() - before) / (runs * 100);
        let processes = std::fs::read_dir("/proc")
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.file_name().to_string_lossy().parse::<u32>().is_ok())
                    .count()
            })
            .unwrap_or(0);
        eprintln!(
            "RA-M6 reading: {processes} processes; CPU per liveness check: sysinfo {sysinfo_cpu:?}, \
             ah_proc_contain::identity {probe_cpu:?}"
        );
    }
}
