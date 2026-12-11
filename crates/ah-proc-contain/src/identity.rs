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
//! time and the parent. The pidfd is polled after the read: a process that
//! exited between the two could have had its pid reused, so the read is then
//! not taken as its own. Where the kernel has no `pidfd_open` (before 5.3) the
//! read alone decides. The boot time the start time is counted from is read
//! from `/proc/stat` once per process.
//!
//! **Elsewhere** (macOS, Windows) the check is `sysinfo`'s, as before.
//!
//! **Units.** [`ProcessProbe::start_time`] is the value `sysinfo`'s
//! `Process::start_time` reports, Unix seconds (on Linux the boot time plus the
//! stat start time in whole seconds, exactly as `sysinfo` 0.32 computes it).
//! Start times recorded with `sysinfo` (owner markers, the workspace owner
//! heartbeat's arguments) therefore compare equal to what this reads.
//!
//! A zombie (exited, not yet reaped) still has its `/proc` entry and is
//! reported as running, as `sysinfo` reported it.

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
        let probe = probe_stat(&FsProcReader::new("/proc"), pid, host_boot_time()?)?;
        match pidfd {
            // It exited after the pidfd was opened: the read may describe a
            // process that reused its pid.
            Pidfd::Open(fd) if fd.exited() => None,
            _ => Some(probe),
        }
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
    enum Pidfd {
        Open(OwnedPidfd),
        /// `ESRCH`: no such process.
        Gone,
        /// No answer (a kernel without the call, a denied call): the stat
        /// read alone decides.
        Unknown,
    }

    impl Pidfd {
        fn open(pid: u32) -> Self {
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
    }

    /// A pidfd, closed when dropped.
    struct OwnedPidfd(libc::c_int);

    impl OwnedPidfd {
        /// Whether the process has exited: a pidfd polls readable then
        /// (pidfd_open(2)).
        fn exited(&self) -> bool {
            let mut poll = libc::pollfd {
                fd: self.0,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd, a zero timeout.
            let ready = unsafe { libc::poll(&mut poll, 1, 0) };
            ready > 0 && poll.revents & libc::POLLIN != 0
        }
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
    #[test]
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

    /// The one-field helpers answer what [`probe`] answers for a running
    /// process (its start time, its parent: this process's own, as the kernel
    /// reports it) and nothing for a process that has exited and been reaped.
    #[test]
    // It waits for a child of its own: not beside a test that reaps any child.
    #[serial_test::parallel(process_state)]
    fn the_field_helpers_answer_the_probe_and_nothing_once_it_is_gone() {
        let own = std::process::id();
        let found = probe(own).expect("this process is running");
        assert_eq!(start_time(own), Some(found.start_time));
        // SAFETY: getppid has no preconditions.
        let parent = u32::try_from(unsafe { libc::getppid() }).expect("a parent pid");
        assert_eq!(parent_pid(own), Some(parent));
        assert_eq!(found.parent_pid, Some(parent));

        let mut child = std::process::Command::new("true").spawn().expect("spawn true");
        let pid = child.id();
        child.wait().expect("reap");
        assert_eq!(
            start_time(pid),
            None,
            "an exited, reaped child has no start time"
        );
        assert_eq!(parent_pid(pid), None, "nor a parent");
    }

    /// A check opens a pidfd and closes it again: a long-lived process that
    /// checks liveness on a timer must not leak a descriptor per check. Counted
    /// over many checks, so the descriptors other tests open meanwhile cannot
    /// pass for a leak.
    #[test]
    fn a_check_does_not_leak_its_pidfd() {
        fn open_pidfds() -> usize {
            std::fs::read_dir("/proc/self/fd")
                .expect("list this process's descriptors")
                .flatten()
                .filter(|entry| {
                    // `anon_inode:[pidfd]` (and `pidfd:` on pidfs kernels).
                    std::fs::read_link(entry.path())
                        .is_ok_and(|target| target.to_string_lossy().contains("pidfd"))
                })
                .count()
        }
        // Few enough that a leaking check stays far below the descriptor
        // limit, so a leak fails this test and not the tests beside it.
        const CHECKS: usize = 200;
        let own = std::process::id();
        // Vacuity guard: the count sees a pidfd this test holds itself.
        // SAFETY: pidfd_open takes a pid and flags; the descriptor it returns
        // is this test's and is closed below.
        let held = unsafe { libc::syscall(libc::SYS_pidfd_open, own as libc::pid_t, 0) };
        assert!(held >= 0, "pidfd_open: {}", std::io::Error::last_os_error());
        assert!(open_pidfds() >= 1, "the count does not see an open pidfd");
        // SAFETY: closing the descriptor opened above, once.
        unsafe { libc::close(held as libc::c_int) };
        let before = open_pidfds();
        for _ in 0..CHECKS {
            assert!(is_running(own));
        }
        let after = open_pidfds();
        assert!(
            after < before + CHECKS / 4,
            "{CHECKS} checks left {} more pidfds open ({before} before, {after} after)",
            after.saturating_sub(before)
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
