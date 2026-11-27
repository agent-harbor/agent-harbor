// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Finding and ending **orphaned sandboxes**: sandboxes whose launcher is gone.
//!
//! Every sandbox is a setup helper (`argv[0]` `agent-harbor-sandbox-setup`)
//! that stays outside the new namespaces and waits for its child, the
//! PID-namespace init that runs the workload. The helper's parent is always
//! the launcher (`ah`, `sbx-helper`, a test binary), which waits for it. A
//! helper whose parent is the host's init, or the user's `systemd` manager,
//! was reparented: its launcher died without taking the sandbox with it.
//! Before the launchers armed `PR_SET_PDEATHSIG` on the helper and the init,
//! that is how fleet hosts collected setup helpers whose workload spun a core
//! for 8–15 hours while their mount namespaces kept ZFS clones busy
//! (`issues/2026-10-24-leaked-safety-harness-sandboxes-spin-for-hours-and-pin-zfs-branch-snapshots.org`).
//!
//! Ending one: `SIGKILL` the helper's children first. Each is the init of its
//! own PID namespace, and when an init dies the kernel kills every process in
//! that namespace (pid_namespaces(7)), including the ones that left the
//! workload's session or process group; killing only the helper would leave
//! the namespace running, which was the bug. Then `SIGKILL` the helper. Every
//! signal is preceded by a fresh check that the pid still names the same
//! process (pid and start time), so a reused pid is never signalled.
//!
//! Only processes of the calling user are considered.
//!
//! Spec: `specs/Task-Resource-Management.md` § "Owner death and the leak GC".

use std::collections::HashMap;
use std::time::Duration;

/// `argv[0]` of every sandbox setup helper
/// (`process::setup_helper::HELPER_ARGV0`).
pub const SETUP_HELPER_ARGV0: &str = "agent-harbor-sandbox-setup";

/// The [`ProcessEntry::uid`] of a process whose uid [`read_process_table`]
/// did not read: one that is neither a setup helper nor a helper's child.
/// `(uid_t)-1` is never a real uid (POSIX reserves it: `setreuid(-1, ...)`
/// means "unchanged"), so it matches no user.
pub const UID_NOT_READ: u32 = u32::MAX;

/// The buffer a `/proc` file is read into. `stat` and `status` fit, and so
/// does nearly every `cmdline`: one read fills it and a second sees the end.
/// `read_to_string`'s 32-byte first read, doubled until the end, took five
/// to eight reads a file (RA-M9).
const PROC_FILE_BUFFER: usize = 4096;

/// One process as `/proc` described it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessEntry {
    /// Its pid.
    pub pid: i32,
    /// Its parent's pid.
    pub ppid: i32,
    /// Start time in clock ticks since boot (`stat` field 22).
    pub start_ticks: u64,
    /// Real uid; [`UID_NOT_READ`] for a process that is neither a setup
    /// helper nor a helper's child (no caller checks theirs).
    pub uid: u32,
    /// `comm`.
    pub comm: String,
    /// `argv[0]`.
    pub argv0: String,
    /// User + system CPU time in clock ticks, for reporting.
    pub cpu_ticks: u64,
}

/// An orphaned sandbox: its setup helper and the workload inits under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrphanedSandbox {
    /// The setup helper.
    pub helper: ProcessEntry,
    /// The helper's children (the PID-namespace inits).
    pub inits: Vec<ProcessEntry>,
    /// What adopted the helper (`comm` of its current parent).
    pub adopter: String,
    /// How long ago the helper started.
    pub age: Duration,
    /// CPU time the inits have used, summed.
    pub workload_cpu: Duration,
}

/// Whether `parent` is something a reparented process lands on: the host's
/// init or a user service manager (`comm` `systemd` or `init`) — never a
/// launcher.
///
/// Being pid 1 is deliberately not enough: in a container, or inside an
/// enclosing sandbox's PID namespace, pid 1 can be the launcher itself (`ah
/// sandbox` run as the container's command), and its helper would then look
/// orphaned while its launcher is alive and waiting for it. An adopter this
/// predicate does not recognize (`tini`, a shell) only means an orphan is not
/// ended automatically, never that a live sandbox is.
pub fn is_adopter(parent: &ProcessEntry) -> bool {
    matches!(parent.comm.as_str(), "systemd" | "init")
}

/// Find the orphaned sandboxes of `uid` in `table`. `adopter` decides
/// whether a helper's parent is an adopter rather than its launcher
/// ([`is_adopter`] in production). `uptime_ticks` and `ticks_per_sec` turn
/// start times into ages. Pure.
pub fn find_orphans(
    table: &[ProcessEntry],
    uid: u32,
    adopter: &dyn Fn(&ProcessEntry) -> bool,
    uptime_ticks: u64,
    ticks_per_sec: u64,
) -> Vec<OrphanedSandbox> {
    let by_pid: HashMap<i32, &ProcessEntry> =
        table.iter().map(|entry| (entry.pid, entry)).collect();
    let mut children: HashMap<i32, Vec<&ProcessEntry>> = HashMap::new();
    for entry in table {
        children.entry(entry.ppid).or_default().push(entry);
    }
    let ticks_per_sec = ticks_per_sec.max(1);
    let mut orphans = Vec::new();
    for helper in table {
        if helper.uid != uid || helper.argv0 != SETUP_HELPER_ARGV0 {
            continue;
        }
        // A helper whose parent is not in the table is not provably orphaned
        // (it may be hidden from us): leave it.
        let Some(parent) = by_pid.get(&helper.ppid) else {
            continue;
        };
        if !adopter(parent) {
            continue;
        }
        let inits: Vec<ProcessEntry> = children
            .get(&helper.pid)
            .map(|kids| kids.iter().map(|kid| (*kid).clone()).collect())
            .unwrap_or_default();
        let workload_cpu = Duration::from_millis(
            inits.iter().map(|init| init.cpu_ticks).sum::<u64>() * 1000 / ticks_per_sec,
        );
        orphans.push(OrphanedSandbox {
            helper: helper.clone(),
            inits,
            adopter: parent.comm.clone(),
            age: Duration::from_secs(
                uptime_ticks.saturating_sub(helper.start_ticks) / ticks_per_sec,
            ),
            workload_cpu,
        });
    }
    orphans.sort_by_key(|orphan| orphan.helper.pid);
    orphans
}

/// Parse `/proc/<pid>/stat`: `(ppid, start_ticks, utime + stime, comm)`.
fn parse_stat(stat: &str) -> Option<(i32, u64, u64, String)> {
    // `comm` is parenthesised and may contain spaces or parentheses itself:
    // the fields resume after the *last* `)`.
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?.to_string();
    let rest: Vec<&str> = stat.get(close + 1..)?.split_whitespace().collect();
    // rest[0] is field 3 (state); field N is rest[N - 3].
    let ppid = rest.get(1)?.parse().ok()?;
    let utime: u64 = rest.get(11)?.parse().ok()?;
    let stime: u64 = rest.get(12)?.parse().ok()?;
    let start = rest.get(19)?.parse().ok()?;
    Some((ppid, start, utime + stime, comm))
}

/// The bytes of a `/proc` file, read into one [`PROC_FILE_BUFFER`]: two
/// reads for a file that fits.
fn read_proc_file(path: &str) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut bytes = Vec::with_capacity(PROC_FILE_BUFFER);
    std::fs::File::open(path)?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// A `/proc` file as text; `None` when it cannot be read or is not UTF-8
/// (as `read_to_string` refused it).
fn read_proc_text(path: &str) -> Option<String> {
    String::from_utf8(read_proc_file(path).ok()?).ok()
}

/// The real uid in `/proc/<pid>/status`; `None` once the process is gone.
fn read_uid(pid: i32) -> Option<u32> {
    read_proc_text(&format!("/proc/{pid}/status"))?
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|uid| uid.parse().ok())
}

/// `pid` from its `stat` and `cmdline`, its uid not read yet
/// ([`UID_NOT_READ`]); `None` when it is gone.
fn read_without_uid(pid: i32) -> Option<ProcessEntry> {
    let stat = read_proc_text(&format!("/proc/{pid}/stat"))?;
    let (ppid, start_ticks, cpu_ticks, comm) = parse_stat(&stat)?;
    let cmdline = read_proc_file(&format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let argv0 = cmdline
        .split(|byte| *byte == 0)
        .next()
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .unwrap_or_default();
    Some(ProcessEntry {
        pid,
        ppid,
        start_ticks,
        uid: UID_NOT_READ,
        comm,
        argv0,
        cpu_ticks,
    })
}

/// `pid` as `/proc` describes it, its uid included; `None` when it is gone.
fn read_entry(pid: i32) -> Option<ProcessEntry> {
    let mut entry = read_without_uid(pid)?;
    entry.uid = read_uid(pid)?;
    Some(entry)
}

/// Read the uid of every entry whose uid is checked: the setup helpers
/// ([`find_orphans`] keeps only the caller's) and the helpers' children
/// ([`kill_if_same`] compares theirs before a signal). Every other entry
/// keeps [`UID_NOT_READ`]: it only names a parent or a child. An entry that
/// needs its uid and has exited since its `stat` was read is dropped, as an
/// entry that could not be read always was.
fn with_checked_uids(mut table: Vec<ProcessEntry>) -> Vec<ProcessEntry> {
    let helpers: std::collections::HashSet<i32> = table
        .iter()
        .filter(|entry| entry.argv0 == SETUP_HELPER_ARGV0)
        .map(|entry| entry.pid)
        .collect();
    table.retain_mut(|entry| {
        if entry.argv0 != SETUP_HELPER_ARGV0 && !helpers.contains(&entry.ppid) {
            return true;
        }
        match read_uid(entry.pid) {
            Some(uid) => {
                entry.uid = uid;
                true
            }
            None => false,
        }
    });
    table
}

/// Every process `/proc` will describe. Processes that exit mid-scan are
/// simply absent. Only setup helpers and their children carry their uid
/// ([`UID_NOT_READ`] otherwise): reading `status` for the whole table was
/// half of a scan's reads, and no other entry's uid is ever checked.
pub fn read_process_table() -> Vec<ProcessEntry> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    with_checked_uids(
        entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
            .filter_map(read_without_uid)
            .collect(),
    )
}

/// System uptime in clock ticks and the tick rate.
pub fn uptime_ticks() -> (u64, u64) {
    // SAFETY: `sysconf` is a thread-safe libc query.
    let ticks_per_sec = u64::try_from(unsafe { nix::libc::sysconf(nix::libc::_SC_CLK_TCK) })
        .ok()
        .filter(|ticks| *ticks > 0)
        .unwrap_or(100);
    let uptime_secs = read_proc_text("/proc/uptime")
        .and_then(|uptime| uptime.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0);
    ((uptime_secs * ticks_per_sec as f64) as u64, ticks_per_sec)
}

/// The orphaned sandboxes of the calling user, now.
pub fn scan() -> Vec<OrphanedSandbox> {
    let (uptime, ticks_per_sec) = uptime_ticks();
    // SAFETY: `getuid` is a thread-safe libc query.
    let uid = unsafe { nix::libc::getuid() };
    find_orphans(
        &read_process_table(),
        uid,
        &is_adopter,
        uptime,
        ticks_per_sec,
    )
}

/// Whether `pid` still names the process that started at `start_ticks` and
/// has not exited (a zombie has: it only waits for its parent to reap it).
fn is_running(pid: i32, start_ticks: u64) -> bool {
    read_proc_text(&format!("/proc/{pid}/stat")).is_some_and(|stat| {
        let state = stat
            .rfind(')')
            .and_then(|close| stat.get(close + 1..))
            .and_then(|rest| rest.split_whitespace().next());
        state != Some("Z") && parse_stat(&stat).is_some_and(|(_, start, _, _)| start == start_ticks)
    })
}

/// `SIGKILL` `entry` if its pid still names it (same start time).
fn kill_if_same(entry: &ProcessEntry) -> Result<(), String> {
    match read_entry(entry.pid) {
        Some(now) if now.start_ticks == entry.start_ticks && now.uid == entry.uid => {}
        // Gone or reused: nothing of ours to kill.
        _ => return Ok(()),
    }
    // SAFETY: a positive pid verified just above; SIGKILL has no handler.
    if unsafe { nix::libc::kill(entry.pid, nix::libc::SIGKILL) } == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(nix::libc::ESRCH) {
        Ok(())
    } else {
        Err(format!("cannot kill pid {}: {error}", entry.pid))
    }
}

/// End one orphaned sandbox: its namespace inits, then its helper. Waits (up
/// to `wait`) for the helper to be gone and reports whether it is.
pub fn reap(orphan: &OrphanedSandbox, wait: Duration) -> Result<(), String> {
    // The helper's children may have changed since the scan; kill the current
    // ones too (they are still the helper's, so still this sandbox's).
    let mut inits = orphan.inits.clone();
    if let Some(helper_now) =
        read_entry(orphan.helper.pid).filter(|now| now.start_ticks == orphan.helper.start_ticks)
    {
        for entry in read_process_table() {
            if entry.ppid == helper_now.pid && !inits.iter().any(|init| init.pid == entry.pid) {
                inits.push(entry);
            }
        }
    }
    let mut errors = Vec::new();
    for init in &inits {
        if let Err(error) = kill_if_same(init) {
            errors.push(error);
        }
    }
    if let Err(error) = kill_if_same(&orphan.helper) {
        errors.push(error);
    }
    let deadline = std::time::Instant::now() + wait;
    loop {
        if !is_running(orphan.helper.pid, orphan.helper.start_ticks) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            errors.push(format!(
                "setup helper pid {} survived SIGKILL for {wait:?}",
                orphan.helper.pid
            ));
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// What [`sweep`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Helpers ended (pid).
    pub reaped: Vec<i32>,
    /// Orphans found but younger than the grace (pid).
    pub young: Vec<i32>,
    /// Failures.
    pub errors: Vec<String>,
}

/// End every orphaned sandbox of the calling user older than `min_age`.
pub fn sweep(min_age: Duration) -> SweepReport {
    let mut report = SweepReport::default();
    for orphan in scan() {
        if orphan.age < min_age {
            report.young.push(orphan.helper.pid);
            continue;
        }
        match reap(&orphan, Duration::from_secs(2)) {
            Ok(()) => {
                tracing::warn!(
                    target: "ah::leak_gc",
                    helper_pid = orphan.helper.pid,
                    adopter = %orphan.adopter,
                    age_secs = orphan.age.as_secs(),
                    "ended an orphaned sandbox whose launcher was gone"
                );
                report.reaped.push(orphan.helper.pid);
            }
            Err(error) => report.errors.push(error),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(pid: i32, ppid: i32, comm: &str, argv0: &str) -> ProcessEntry {
        ProcessEntry {
            pid,
            ppid,
            start_ticks: 100,
            uid: 1000,
            comm: comm.to_string(),
            argv0: argv0.to_string(),
            cpu_ticks: 50,
        }
    }

    #[test]
    fn stat_lines_with_hostile_comms_parse() {
        let stat = "1234 (a) b (c)) R 77 1 1 0 -1 4194560 0 0 0 0 10 20 0 0 20 0 1 0 5555 0 0";
        assert_eq!(
            parse_stat(stat),
            Some((77, 5555, 30, "a) b (c)".to_string()))
        );
        assert_eq!(parse_stat("garbage"), None);
    }

    #[test]
    fn only_a_reparented_helper_of_this_user_is_an_orphan() {
        let table = vec![
            entry(1, 0, "init", "/sbin/init"),
            entry(50, 1, "systemd", "/lib/systemd/systemd"),
            entry(60, 1, "ah", "ah"),
            // Live: its launcher is its parent.
            entry(61, 60, "exe", SETUP_HELPER_ARGV0),
            entry(62, 61, "sh", "/bin/sh"),
            // Orphaned on init, with its namespace init.
            entry(70, 1, "exe", SETUP_HELPER_ARGV0),
            entry(71, 70, "sh", "/bin/sh"),
            // Orphaned on the user's systemd.
            entry(80, 50, "exe", SETUP_HELPER_ARGV0),
            // Another user's orphan.
            ProcessEntry {
                uid: 2000,
                ..entry(90, 1, "exe", SETUP_HELPER_ARGV0)
            },
            // A parent hidden from us: not provably orphaned.
            entry(95, 4000, "exe", SETUP_HELPER_ARGV0),
            // Not a helper.
            entry(96, 1, "sleep", "sleep"),
        ];
        let orphans = find_orphans(&table, 1000, &is_adopter, 10_100, 100);
        let pids: Vec<i32> = orphans.iter().map(|orphan| orphan.helper.pid).collect();
        assert_eq!(pids, vec![70, 80]);
        assert_eq!(
            orphans[0].inits.iter().map(|init| init.pid).collect::<Vec<_>>(),
            vec![71]
        );
        assert_eq!(orphans[0].adopter, "init");
        assert_eq!(orphans[0].age, Duration::from_secs(100));
        assert_eq!(orphans[0].workload_cpu, Duration::from_millis(500));
        assert_eq!(orphans[1].adopter, "systemd");
    }

    /// In a container (or an enclosing sandbox's PID namespace) the launcher
    /// can itself be pid 1. Its helper is then the child of pid 1 while its
    /// launcher is alive and waiting: it must not be taken for an orphan.
    #[test]
    fn a_helper_whose_live_launcher_is_pid_1_is_not_an_orphan() {
        let table = vec![
            entry(1, 0, "ah", "ah"),
            entry(7, 1, "exe", SETUP_HELPER_ARGV0),
            entry(8, 7, "sh", "/bin/sh"),
        ];
        assert!(find_orphans(&table, 1000, &is_adopter, 10_100, 100).is_empty());
        // The same tree under a real init is an orphan.
        let table = vec![
            entry(1, 0, "systemd", "/sbin/init"),
            entry(7, 1, "exe", SETUP_HELPER_ARGV0),
        ];
        assert_eq!(
            find_orphans(&table, 1000, &is_adopter, 10_100, 100).len(),
            1
        );
    }

    /// This thread's read and write syscalls so far
    /// (`/proc/thread-self/io`, `syscr` + `syscw`), so a measurement counts
    /// only what this test does.
    fn thread_rw_syscalls() -> u64 {
        std::fs::read_to_string("/proc/thread-self/io")
            .unwrap()
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once(':')?;
                matches!(key, "syscr" | "syscw").then(|| value.trim().parse::<u64>().ok())?
            })
            .sum()
    }

    /// The daemon's leak sweep reads the whole process table every ten
    /// minutes (RA-M9). Reading `stat`, `status` and `cmdline` of every
    /// process with `read_to_string`'s 32-byte first read cost 16.5 read
    /// syscalls per process on a 1,750-process host. One buffer per file and
    /// `status` only where a uid is checked bound it to a few.
    #[test]
    fn the_process_table_costs_a_few_reads_per_process() {
        let before = thread_rw_syscalls();
        let started = std::time::Instant::now();
        let table = read_process_table();
        let took = started.elapsed();
        let reads = thread_rw_syscalls() - before;
        let per_process = reads as f64 / table.len() as f64;
        tracing::info!(
            processes = table.len(),
            reads,
            per_process,
            ?took,
            "read the process table"
        );
        assert!(table.len() > 1, "the table lists this host's processes");
        assert!(
            per_process <= 5.0,
            "{per_process:.2} read syscalls per process ({reads} for {}, {took:?})",
            table.len()
        );
    }

    /// Start a stand-in named `argv0` (`exec -a` on bash, which waits on a
    /// `sleep` child: coreutils is a multicall binary on some hosts and
    /// would not run under another `argv[0]`) through a launcher that exits
    /// at once, so the stand-in is orphaned onto this test process, which
    /// must be a child subreaper. The launcher's `setsid` gives the stand-in
    /// and its child a process group of their own, which [`end`] kills.
    /// Returns the stand-in's pid.
    fn orphan_onto_this_process(argv0: &str, marker: &std::path::Path) -> i32 {
        use std::process::{Command, Stdio};
        let pid_file = marker.join(format!("{argv0}.pid"));
        let script = format!(
            "(exec -a {argv0} bash -c 'sleep 300 & wait') & echo $! > {pid}.tmp && mv {pid}.tmp {pid}",
            pid = pid_file.display()
        );
        let status = Command::new("setsid")
            .args(["bash", "-c", &script])
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let pid: i32 = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                break pid;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the stand-in did not start"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        // Wait until it runs under its name (the exec has happened).
        // Wait until it runs under its name (the exec has happened) and its
        // child has started.
        let ready = || {
            read_without_uid(pid).is_some_and(|entry| entry.argv0 == argv0)
                && std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
                    .is_ok_and(|children| !children.trim().is_empty())
        };
        while !ready() {
            assert!(
                std::time::Instant::now() < deadline,
                "the stand-in did not start"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        pid
    }

    fn become_subreaper() -> i32 {
        // SAFETY: plain prctl on this (single-test) process.
        let rc = unsafe { nix::libc::prctl(nix::libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
        assert_eq!(rc, 0, "PR_SET_CHILD_SUBREAPER");
        std::process::id() as i32
    }

    /// `SIGKILL` a stand-in's process group (it and its child) and reap
    /// what this subreaper inherited.
    fn end(pid: i32) {
        // SAFETY: the group of a stand-in this test started in its own
        // session; SIGKILL, then reap this process's exited children.
        unsafe {
            let group = nix::libc::getpgid(pid);
            assert!(
                group > 1 && group != nix::libc::getpgrp(),
                "the stand-in's own group"
            );
            nix::libc::kill(-group, nix::libc::SIGKILL);
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::path::Path::new(&format!("/proc/{pid}")).exists() {
            // SAFETY: reaps this subreaper's exited children only.
            while unsafe { nix::libc::waitpid(-1, std::ptr::null_mut(), nix::libc::WNOHANG) } > 0 {}
            assert!(
                std::time::Instant::now() < deadline,
                "stand-in {pid} survived"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: as above.
        while unsafe { nix::libc::waitpid(-1, std::ptr::null_mut(), nix::libc::WNOHANG) } > 0 {}
    }

    /// The cheaper table finds exactly the orphans the full one did, on real
    /// processes: a stand-in helper (its `argv[0]` the helper's) orphaned
    /// onto this process is found, with its uid; a process orphaned the
    /// same way with another `argv[0]` is not, and its uid is never read.
    #[test]
    fn only_the_helper_among_real_orphans_is_found() {
        let me = become_subreaper();
        let marker = tempfile::tempdir().unwrap();
        let helper = orphan_onto_this_process(SETUP_HELPER_ARGV0, marker.path());
        let other = orphan_onto_this_process("not-a-sandbox-setup", marker.path());
        // SAFETY: `getuid` is a thread-safe libc query.
        let uid = unsafe { nix::libc::getuid() };
        let (uptime, hz) = uptime_ticks();
        let table = read_process_table();
        let adopter = |parent: &ProcessEntry| parent.pid == me;
        let found: Vec<i32> = find_orphans(&table, uid, &adopter, uptime, hz)
            .iter()
            .map(|orphan| orphan.helper.pid)
            .collect();
        let row = |pid: i32| table.iter().find(|entry| entry.pid == pid).cloned();
        end(helper);
        end(other);
        assert_eq!(
            found,
            vec![helper],
            "only the helper is an orphaned sandbox"
        );
        let helper_row = row(helper).expect("the helper is in the table");
        assert_eq!(helper_row.uid, uid, "a helper's uid is read");
        let child_row = table
            .iter()
            .find(|entry| entry.ppid == helper)
            .cloned()
            .expect("the helper's child is in the table");
        assert_eq!(child_row.uid, uid, "a helper's child's uid is read");
        let other_row = row(other).expect("the other orphan is in the table");
        assert_eq!(other_row.ppid, me, "it was orphaned the same way");
        assert_eq!(other_row.uid, UID_NOT_READ, "its uid is not read");
        // The full read of one entry still carries its uid.
        assert_eq!(read_entry(me).map(|entry| entry.uid), Some(uid));
    }

    /// A helper that exits after its `stat` and `cmdline` were read, before
    /// its `status` is, is left out of the table without an error, and the
    /// rest of the table is kept.
    #[test]
    fn a_helper_gone_before_its_uid_is_read_is_skipped() {
        become_subreaper();
        let marker = tempfile::tempdir().unwrap();
        let helper = orphan_onto_this_process(SETUP_HELPER_ARGV0, marker.path());
        let first_pass = read_without_uid(helper).expect("read while it runs");
        assert_eq!(first_pass.argv0, SETUP_HELPER_ARGV0);
        end(helper);
        let me = read_without_uid(std::process::id() as i32).expect("this process");
        let table = with_checked_uids(vec![first_pass, me.clone()]);
        assert_eq!(table, vec![me], "the gone helper is dropped, the rest kept");
    }

    /// End to end on real processes: a stand-in helper (`argv[0]` set to the
    /// helper's) whose launcher exited is adopted by this test process (a
    /// child subreaper), found, and ended together with its child — which
    /// had left the helper's session, as the leaked workloads' children did.
    ///
    /// The adopter predicate is narrowed to this process so the test can only
    /// ever see, and kill, what it started itself.
    #[test]
    fn an_orphaned_stand_in_sandbox_is_found_and_ended_with_its_children() {
        use std::process::{Command, Stdio};
        // SAFETY: plain prctl on this (single-test) process.
        let rc = unsafe { nix::libc::prctl(nix::libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
        assert_eq!(rc, 0, "PR_SET_CHILD_SUBREAPER");
        let me = std::process::id() as i32;
        let marker = tempfile::tempdir().unwrap();
        let ready = marker.path().join("ready");
        // launcher (sh) -> helper (bash, argv0 = helper's) -> setsid child;
        // the launcher exits at once, orphaning the helper onto this process.
        let script = format!(
            "(exec -a {SETUP_HELPER_ARGV0} bash -c 'setsid sleep 300 & echo $! > {ready}.child; \
             touch {ready}; wait') &",
            ready = ready.display()
        );
        let status = Command::new("bash")
            .args(["-c", &script])
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !ready.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ready.exists(), "stand-in sandbox did not start");
        let child_pid: i32 = std::fs::read_to_string(format!("{}.child", ready.display()))
            .unwrap()
            .trim()
            .parse()
            .unwrap();

        let (uptime, hz) = uptime_ticks();
        let uid = unsafe { nix::libc::getuid() };
        let adopter = |parent: &ProcessEntry| parent.pid == me;
        let orphans = find_orphans(&read_process_table(), uid, &adopter, uptime, hz);
        assert_eq!(orphans.len(), 1, "{orphans:?}");
        let orphan = &orphans[0];
        assert!(
            orphan.inits.iter().any(|init| init.pid == child_pid),
            "{orphan:?}"
        );
        reap(orphan, Duration::from_secs(5)).expect("reap");

        // Reap the zombies this subreaper now owns, then confirm both gone.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            // SAFETY: reaps this subreaper's exited children only.
            while unsafe { nix::libc::waitpid(-1, std::ptr::null_mut(), nix::libc::WNOHANG) } > 0 {}
            let alive = |pid: i32| std::path::Path::new(&format!("/proc/{pid}")).exists();
            if !alive(orphan.helper.pid) && !alive(child_pid) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "orphaned stand-in survived: helper {} child {child_pid}",
                orphan.helper.pid
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
