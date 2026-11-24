// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The guard refuses every forbidden target even when a caller names it
//! explicitly or a mutated walk marks it, and the walk and the group signal
//! reach exactly the tree.
//!
//! Real processes (`/bin/sh` and `sleep`) stand in for a plugin tree. Targets
//! outside the tree that must not be harmed by a regression are probed with
//! signal 0 (an existence and permission check that delivers nothing); only
//! processes this test spawned itself are ever sent a real signal.

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::time::{Duration, Instant};

use super::*;
use crate::test_log::{UnitLog, ensure, logged};

/// A spawned group leader (`/bin/sh -c script`) and its own process group.
struct Tree {
    child: std::process::Child,
    pid: i32,
}

impl Tree {
    fn spawn(script: &str) -> Result<Self, String> {
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .process_group(0)
            .spawn()
            .map_err(|e| e.to_string())?;
        let pid = i32::try_from(child.id()).map_err(|e| e.to_string())?;
        Ok(Self { child, pid })
    }

    fn start(&self) -> Result<u64, String> {
        start_time(self.pid).ok_or_else(|| format!("no start time for {}", self.pid))
    }

    /// Wait until `count` live descendants exist; returns them.
    fn descendants(&self, count: usize) -> Result<Vec<Entry>, String> {
        let mut walker = Walker::with_capacity(64 * 1024);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let found = walker.descendants(self.pid);
            if found.len() == count {
                return Ok(found);
            }
            if Instant::now() >= deadline {
                return Err(format!("{} has {found:?}, expected {count}", self.pid));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        // Test cleanup of this test's own child and its group.
        // SAFETY: plain syscall on our own unreaped child's group.
        unsafe { libc::kill(-self.pid, libc::SIGKILL) };
        let _ = self.child.wait();
    }
}

/// Wait (bounded) for this test's own child to exit; a child that does not
/// is reported, not waited for forever (its `Tree` cleans it up).
fn wait_exit(child: &mut std::process::Child) -> Result<std::process::ExitStatus, String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(format!("child {} did not exit", child.id()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether `entry` is still the live process it was.
fn alive(entry: &Entry) -> bool {
    read_stat(entry.pid).is_some_and(|stat| stat.start == entry.start && !stat.zombie)
}

/// Whether `pid` is stopped (`SIGSTOP`): Linux reads `/proc/<pid>/stat`;
/// elsewhere this probe is not available and reports `false`.
fn stopped(pid: i32) -> bool {
    if cfg!(target_os = "linux") {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(')').map(|(_, rest)| rest.trim_start().starts_with('T'))
            })
            .unwrap_or(false)
    } else {
        false
    }
}

/// Wait (bounded) until `entry` is gone or a zombie.
fn wait_dead(entry: &Entry) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if !alive(entry) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Read a PID a script wrote to `path` (waits for it).
fn read_pid(path: &Path) -> Result<Entry, String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(pid) = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok())
        {
            let start = start_time(pid).ok_or_else(|| format!("{pid} vanished"))?;
            return Ok(Entry::identified(pid, start));
        }
        if Instant::now() >= deadline {
            return Err(format!("{} never written", path.display()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// End a process this test spawned indirectly (identity-checked).
fn clean_up(entry: &Entry) {
    if alive(entry) {
        // SAFETY: plain syscall; identity re-checked just above.
        unsafe { libc::kill(entry.pid, libc::SIGKILL) };
    }
}

fn own_pid() -> i32 {
    // SAFETY: plain syscall.
    unsafe { libc::getpid() }
}

fn tree_member(tree: &Tree) -> Result<Entry, String> {
    tree.descendants(1)?.first().copied().ok_or_else(|| "no member".to_owned())
}

fn armed(tree: &Tree) -> Result<Box<Guard>, String> {
    Guard::new(tree.pid, tree.start()?).ok_or_else(|| "guard did not arm".to_owned())
}

fn log_refusal(log: &UnitLog, what: &str, result: Result<(), Refusal>) {
    log.line(format!("{what}: {result:?}"));
}

// `/proc` directory names exist only on Linux.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn pid_names_parse_only_decimal_process_entries() {
    logged("pid_names_parse_only_decimal_process_entries", |log| {
        for (name, expected) in [
            (&b"1234\0junk"[..], Some(1234)),
            (b"42", Some(42)),
            (b"self\0", None),
            (b"12a\0", None),
            (b"\0", None),
            (b"0\0", None),
            (b"99999999999\0", None),
        ] {
            let parsed = parse_pid(name);
            ensure!(
                log,
                parsed == expected,
                "{name:?} -> {parsed:?}, expected {expected:?}"
            );
        }
        Ok(())
    });
}

// `/proc/<pid>/stat` lines exist only on Linux.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn stat_lines_parse_after_the_last_parenthesis() {
    logged("stat_lines_parse_after_the_last_parenthesis", |log| {
        let fields = |comm: &str, state: char| {
            format!(
                "77 ({comm}) {state} 12 77 77 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 987654 1 2 3"
            )
        };
        let plain = parse_stat(fields("fixture", 'S').as_bytes());
        ensure!(
            log,
            plain
                == Some(Stat {
                    ppid: 12,
                    start: 987_654,
                    zombie: false
                }),
            "{plain:?}"
        );
        // `comm` with spaces and parentheses.
        let tricky = parse_stat(fields("a) (b c", 'Z').as_bytes());
        ensure!(
            log,
            tricky
                == Some(Stat {
                    ppid: 12,
                    start: 987_654,
                    zombie: true
                }),
            "{tricky:?}"
        );
        ensure!(
            log,
            parse_stat(b"77 (short) S 12").is_none(),
            "truncated line"
        );
        ensure!(log, parse_stat(b"no parenthesis").is_none(), "no comm");
        let own = read_stat(own_pid()).ok_or("own stat unreadable")?;
        // SAFETY: plain syscall.
        let parent = unsafe { libc::getppid() };
        ensure!(
            log,
            own.start > 0 && !own.zombie && own.ppid == parent,
            "{own:?} (parent {parent})"
        );
        for (token, expected) in [
            (&b"-5"[..], Some(-5)),
            (b"17", Some(17)),
            (b"-", None),
            (b"", None),
            (b"x1", None),
        ] {
            let parsed = parse_signed(token);
            ensure!(
                log,
                parsed == expected,
                "parse_signed({token:?}) -> {parsed:?}, expected {expected:?}"
            );
        }
        Ok(())
    });
}

/// `start_time` agrees with an independent `std` parse of `/proc/self/stat`
/// field 22, and a PID that cannot exist has none.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn start_time_matches_an_independent_parse_of_proc_stat() {
    logged(
        "start_time_matches_an_independent_parse_of_proc_stat",
        |log| {
            let text = std::fs::read_to_string("/proc/self/stat").map_err(|e| e.to_string())?;
            let after_comm = text.rsplit_once(')').ok_or("no comm")?.1;
            // Field 3 is the first token after `)`; field 22 is token 19.
            let expected: u64 = after_comm
                .split_whitespace()
                .nth(19)
                .ok_or("short stat")?
                .parse()
                .map_err(|e: std::num::ParseIntError| e.to_string())?;
            let start = start_time(own_pid());
            log.line(format!(
                "start_time = {start:?}, /proc/self/stat = {expected}"
            ));
            ensure!(log, start == Some(expected), "{start:?} != {expected}");
            // Above the kernel's PID_MAX_LIMIT (2^22).
            let absent = start_time(i32::MAX);
            ensure!(log, absent.is_none(), "start_time(i32::MAX) = {absent:?}");
            Ok(())
        },
    );
}

#[test]
#[serial_test::parallel(process_state)]
fn descendants_are_marked_through_parent_chains_only() {
    logged("descendants_are_marked_through_parent_chains_only", |log| {
        let entry = |pid, ppid| Entry {
            pid,
            ppid,
            start: 1,
            ..Entry::default()
        };
        let mut walker = Walker::with_capacity(16);
        // 10 -> 20 -> 30 -> 5 (a lower pid deeper in the chain) and
        // 10 -> 25; 40 is unrelated, 50 is a child of the unrelated 40.
        walker.entries.extend([
            entry(10, 1),
            entry(20, 10),
            entry(25, 10),
            entry(30, 20),
            entry(40, 1),
            entry(50, 40),
            entry(5, 30),
        ]);
        walker.entries.sort_unstable_by_key(|entry| entry.pid);
        walker.mark_descendants(10);
        let marked: Vec<i32> = walker.entries.iter().filter(|e| e.marked).map(|e| e.pid).collect();
        ensure!(log, marked == vec![5, 20, 25, 30], "{marked:?}");
        Ok(())
    });
}

/// `kill_tree` stops and kills each live descendant exactly once (its count
/// is the number of distinct descendants, not of signal attempts across
/// passes), and never signals the anchor itself: the shell exits on its own
/// once its sleepers are gone, not by a signal.
#[test]
#[serial_test::parallel(process_state)]
fn kill_tree_kills_each_descendant_once_and_spares_the_anchor() {
    logged(
        "kill_tree_kills_each_descendant_once_and_spares_the_anchor",
        |log| {
            let mut tree = Tree::spawn("sleep 600 & sleep 600 & wait")?;
            let sleepers = tree.descendants(2)?;
            // A process outside the tree that the walk must never reach.
            let outsider_tree = Tree::spawn("exec sleep 600")?;
            let outsider = Entry::identified(outsider_tree.pid, outsider_tree.start()?);
            let mut guard = armed(&tree)?;
            let mut walker = Walker::with_capacity(64 * 1024);
            let killed = walker.kill_tree(&mut guard);
            std::thread::sleep(Duration::from_millis(200));
            let outsider_alive = alive(&outsider) && !stopped(outsider.pid());
            log.line(format!("outsider alive after the walk: {outsider_alive}"));
            let dead = sleepers.iter().all(wait_dead);
            let status = wait_exit(&mut tree.child)?;
            log.line(format!(
                "kill_tree returned {killed}; sleepers dead {dead}; anchor exited with {status:?}"
            ));
            ensure!(log, killed == 2, "kill_tree reported {killed}, expected 2");
            ensure!(
                log,
                outsider_alive,
                "the walk reached a process outside the tree"
            );
            ensure!(log, dead, "a sleeper survived");
            ensure!(
                log,
                status.signal().is_none(),
                "the anchor was signalled: {status:?}"
            );
            Ok(())
        },
    );
}

/// R1: PID 1, the reserved "all" and "own group" targets, the caller itself
/// and each of its ancestors are refused by `send` and `signal_group` when
/// named explicitly. Probed with signal 0, so a regression delivers nothing.
#[test]
#[serial_test::parallel(process_state)]
fn the_guard_refuses_reserved_targets_the_caller_and_its_ancestors() {
    logged(
        "the_guard_refuses_reserved_targets_the_caller_and_its_ancestors",
        |log| {
            let tree = Tree::spawn("sleep 600 & wait")?;
            let mut guard = armed(&tree)?;
            for pid in [i32::MIN, -1, 0, 1] {
                let result = guard.send(&Entry::identified(pid, 0), 0);
                log_refusal(log, &format!("send({pid})"), result);
                ensure!(
                    log,
                    result == Err(Refusal::Reserved),
                    "send({pid}): {result:?}"
                );
                let group = guard.signal_group(pid, 0);
                log_refusal(log, &format!("signal_group({pid})"), group);
                ensure!(
                    log,
                    group == Err(Refusal::Reserved),
                    "signal_group({pid}): {group:?}"
                );
            }
            let me = own_pid();
            let mine = Entry::identified(me, start_time(me).ok_or("own start")?);
            let result = guard.send(&mine, 0);
            log_refusal(log, "send(self)", result);
            ensure!(
                log,
                result == Err(Refusal::Caller),
                "send(self): {result:?}"
            );
            // SAFETY: plain syscall.
            let own_group = unsafe { libc::getpgrp() };
            let group = guard.signal_group(own_group, 0);
            log_refusal(log, "signal_group(own group)", group);
            ensure!(
                log,
                matches!(group, Err(Refusal::Caller | Refusal::Ancestor)),
                "signal_group(own group {own_group}): {group:?}"
            );
            // Every ancestor up to (and excluding) PID 1.
            let mut ancestor = read_stat(me).ok_or("own stat")?.ppid;
            let mut checked = 0;
            while ancestor > 1 {
                let Some(stat) = read_stat(ancestor) else {
                    break;
                };
                let result = guard.send(&Entry::identified(ancestor, stat.start), 0);
                log_refusal(log, &format!("send(ancestor {ancestor})"), result);
                ensure!(
                    log,
                    result == Err(Refusal::Ancestor),
                    "send(ancestor {ancestor}): {result:?}"
                );
                // SAFETY: plain syscall.
                let group_of = unsafe { libc::getpgid(ancestor) };
                if group_of > 1 {
                    let group = guard.signal_group(group_of, 0);
                    log_refusal(log, &format!("signal_group({group_of})"), group);
                    // Refused as the caller's or an ancestor's group itself,
                    // not merely because it is not this process's child.
                    ensure!(
                        log,
                        matches!(group, Err(Refusal::Caller | Refusal::Ancestor)),
                        "signal_group(ancestor group {group_of}): {group:?}"
                    );
                }
                checked += 1;
                ancestor = stat.ppid;
            }
            ensure!(log, checked > 0, "no ancestor was checked");
            // The anchor itself is never a target of `send`.
            let anchor = Entry::identified(tree.pid, tree.start()?);
            let result = guard.send(&anchor, 0);
            ensure!(
                log,
                result == Err(Refusal::Anchor),
                "send(anchor): {result:?}"
            );
            Ok(())
        },
    );
}

/// R1: a process outside the tree is refused even when passed explicitly —
/// with a real `SIGKILL`, at a sleeper this test owns — while a tree member
/// named the same way is killed. An unrelated group this test leads is refused
/// as a group target too.
#[test]
#[serial_test::parallel(process_state)]
fn the_guard_refuses_an_unrelated_process_named_explicitly() {
    logged(
        "the_guard_refuses_an_unrelated_process_named_explicitly",
        |log| {
            let tree = Tree::spawn("sleep 600 & wait")?;
            let member = *tree.descendants(1)?.first().ok_or("no member")?;
            let outsider_tree = Tree::spawn("exec sleep 600")?;
            let outsider = Entry::identified(outsider_tree.pid, outsider_tree.start()?);
            let mut guard = armed(&tree)?;
            let refused = guard.send(&outsider, libc::SIGKILL);
            let group = guard.signal_group(outsider_tree.pid, libc::SIGKILL);
            std::thread::sleep(Duration::from_millis(300));
            let outsider_alive = alive(&outsider) && !stopped(outsider.pid());
            let killed = guard.send(&member, libc::SIGKILL);
            let member_dead = wait_dead(&member);
            log.line(format!(
                "outsider: send {refused:?}, group {group:?}, alive {outsider_alive}; \
                 member: send {killed:?}, dead {member_dead}"
            ));
            ensure!(
                log,
                refused == Err(Refusal::NotDescendant),
                "outsider: {refused:?}"
            );
            ensure!(
                log,
                group == Err(Refusal::NotDescendant),
                "outsider group: {group:?}"
            );
            ensure!(log, outsider_alive, "the outsider was killed");
            ensure!(
                log,
                killed.is_ok() && member_dead,
                "member: {killed:?}, dead {member_dead}"
            );
            Ok(())
        },
    );
}

/// R1: a walk whose listing marks *every* process (the shape of the
/// `mark_descendants` mutant that once signalled a whole distro) reaches
/// exactly the tree's members through the guard — not the caller, its
/// ancestors, PID 1 or an unrelated process. Probed with signal 0.
#[test]
#[serial_test::parallel(process_state)]
fn a_listing_that_marks_everything_reaches_only_the_tree() {
    logged(
        "a_listing_that_marks_everything_reaches_only_the_tree",
        |log| {
            // Every assertion below rests on a COMPLETE listing, and a
            // `hidepid` `/proc` can never give one: `proc_restricted()`
            // holds, `list()` answers `Partial`, and "a partial walk proves
            // nothing" by design. The CI runners mount `/proc`
            // `hidepid=invisible`, where this reads as "process table
            // unreadable" / "the dead tree was not proven dead" / "a walk did
            // not grow past its initial capacity" -- the host's posture, not
            // a defect. Unlike the kill-acknowledgement tests, which have a
            // documented degraded answer to assert, there is nothing to check
            // here without the premise, so record a tracked skip the way this
            // crate already does for absent user namespaces.
            // Linux-only: `proc_restricted` and the skip tracker are both
            // gated to it (the tracker is a `cfg(target_os = "linux")`
            // dev-dependency), and no other platform has a `hidepid` to be
            // restricted by.
            #[cfg(target_os = "linux")]
            if proc_restricted() {
                ci_skip_tracker::skip!(
                    "this host mounts /proc with hidepid, so a walk is always Listing::Partial \
                     and the complete listing this test needs is unreachable"
                );
            }
            let tree = Tree::spawn("sleep 600 & sleep 600 & wait")?;
            let members = tree.descendants(2)?;
            let outsider_tree = Tree::spawn("exec sleep 600")?;
            let mut guard = armed(&tree)?;
            let mut walker = Walker::with_capacity(64 * 1024);
            ensure!(
                log,
                walker.list() == Listing::Complete,
                "process table unreadable"
            );
            let listed = walker.entries.len();
            for entry in &mut walker.entries {
                entry.marked = true;
            }
            let reached = walker.signal_marked(&mut guard, 0);
            let mut reached_pids: Vec<i32> = walker.signalled.iter().map(Entry::pid).collect();
            reached_pids.sort_unstable();
            let mut expected: Vec<i32> = members.iter().map(Entry::pid).collect();
            expected.sort_unstable();
            log.line(format!(
                "{listed} listed, all marked; reached {reached}: {reached_pids:?}; \
                 members {expected:?}; outsider {}",
                outsider_tree.pid
            ));
            ensure!(
                log,
                reached_pids == expected,
                "reached {reached_pids:?}, the tree is {expected:?}"
            );
            Ok(())
        },
    );
}

/// R1: a forked caller that names itself — directly and through a listing —
/// is refused, with a real `SIGKILL` (the child survives to report it).
#[test]
#[serial_test::parallel(process_state)]
fn a_caller_can_never_signal_itself_through_the_guard() {
    logged(
        "a_caller_can_never_signal_itself_through_the_guard",
        |log| {
            // Prepared before the fork: the child only makes raw syscalls.
            let mut guard = Guard::unarmed();
            let mut walker = Walker::with_capacity(64 * 1024);
            // SAFETY: the child runs only async-signal-safe code on the
            // buffers above, then `_exit`s.
            let child = unsafe { libc::fork() };
            if child == 0 {
                // SAFETY: async-signal-safe only.
                unsafe {
                    let me = libc::getpid();
                    let parent = libc::getppid();
                    let code = if !guard.arm(parent, start_time(parent).unwrap_or(0)) {
                        3
                    } else {
                        let mine = Entry::identified(me, start_time(me).unwrap_or(0));
                        let direct = guard.send(&mine, libc::SIGKILL);
                        walker.entries.clear();
                        walker.entries.push(Entry {
                            marked: true,
                            ..mine
                        });
                        let listed = walker.signal_marked(&mut guard, libc::SIGKILL);
                        if direct == Err(Refusal::Caller) && listed == 0 {
                            0
                        } else {
                            4
                        }
                    };
                    libc::_exit(code);
                }
            }
            ensure!(log, child > 0, "fork failed");
            let mut status = 0;
            // SAFETY: reaping our own child.
            unsafe { libc::waitpid(child, &mut status, 0) };
            log.line(format!("child status {status:#x}"));
            ensure!(
                log,
                libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
                "the caller was signalled or the guard misbehaved: status {status:#x}"
            );
            Ok(())
        },
    );
}

/// R2: a guard for an anchor whose identity does not match refuses to arm,
/// so nothing can be signalled; an armed guard whose anchor died signals none
/// of the anchor's former descendants (it can no longer prove them).
#[test]
#[serial_test::parallel(process_state)]
fn a_guard_for_a_recycled_or_dead_anchor_signals_nothing() {
    logged(
        "a_guard_for_a_recycled_or_dead_anchor_signals_nothing",
        |log| {
            let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
            let marker = scratch.path().join("sleeper");
            let script = format!("sleep 600 & echo $! > '{}'; wait", marker.display());
            let mut tree = Tree::spawn(&script)?;
            let sleeper = read_pid(&marker)?;
            let start = tree.start()?;
            ensure!(
                log,
                Guard::new(tree.pid, start.wrapping_add(1)).is_none(),
                "a guard armed for a mismatched identity"
            );
            // Re-arming with a mismatched identity leaves the guard refusing
            // everything, even what the earlier arming admitted.
            let mut rearmed = armed(&tree)?;
            let member = tree_member(&tree)?;
            let before = rearmed.send(&member, 0);
            let rearm = rearmed.arm(tree.pid, start.wrapping_add(1));
            let after = rearmed.send(&member, 0);
            let group = rearmed.signal_group(tree.pid, 0);
            log.line(format!(
                "re-armed: {rearm}; member before {before:?}, after {after:?}; group {group:?}"
            ));
            ensure!(
                log,
                before.is_ok()
                    && !rearm
                    && !rearmed.armed()
                    && after == Err(Refusal::Unarmed)
                    && group == Err(Refusal::Unarmed),
                "a failed re-arm kept the earlier anchor"
            );
            // The anchor's PID naming another process (a recycled PID) is
            // simulated by changing the identity the guard recorded: no member
            // can be proven through it any more.
            let mut recycled = armed(&tree)?;
            recycled.anchor_start = start.wrapping_add(1);
            let through_recycled = recycled.send(&member, 0);
            log.line(format!("through a recycled anchor: {through_recycled:?}"));
            ensure!(
                log,
                through_recycled == Err(Refusal::NotDescendant),
                "a member was proven through an anchor whose identity changed"
            );
            let mut guard = armed(&tree)?;
            // The anchor dies (and is reaped), orphaning its sleeper.
            // SAFETY: plain syscall on our own child (not its group).
            unsafe { libc::kill(tree.pid, libc::SIGKILL) };
            let _ = tree.child.wait();
            let mut walker = Walker::with_capacity(64 * 1024);
            let killed = walker.kill_tree(&mut guard);
            let direct = guard.send(&sleeper, libc::SIGKILL);
            std::thread::sleep(Duration::from_millis(300));
            let survived = alive(&sleeper);
            log.line(format!(
                "after the anchor died: kill_tree {killed}, send {direct:?}, sleeper alive {survived}"
            ));
            clean_up(&sleeper);
            ensure!(log, killed == 0, "kill_tree killed {killed}");
            ensure!(
                log,
                direct == Err(Refusal::NotDescendant),
                "send: {direct:?}"
            );
            ensure!(log, survived, "the orphaned sleeper was killed");
            Ok(())
        },
    );
}

/// The group signal reaches every member of the anchor's own group —
/// including one that left the tree's parent chain (a double fork) and so only
/// the group kill can reach — and is refused for a group this process does
/// not lead as an unreaped parent.
#[test]
#[serial_test::parallel(process_state)]
fn the_group_signal_reaches_every_member_of_an_owned_group_only() {
    logged(
        "the_group_signal_reaches_every_member_of_an_owned_group_only",
        |log| {
            let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
            let orphan_file = scratch.path().join("orphan");
            let plain_file = scratch.path().join("plain");
            let script = format!(
                "(sleep 600 & echo $! > '{}') ; sleep 600 & echo $! > '{}'; wait",
                orphan_file.display(),
                plain_file.display()
            );
            let mut tree = Tree::spawn(&script)?;
            let orphan = read_pid(&orphan_file)?;
            let plain = read_pid(&plain_file)?;
            let guard = armed(&tree)?;
            // Not this process's child: refused before any signal.
            let foreign = guard.signal_group(orphan.pid, 0);
            log_refusal(log, "signal_group(orphan)", foreign);
            ensure!(
                log,
                foreign == Err(Refusal::ForeignGroup),
                "signal_group(non-child): {foreign:?}"
            );
            let sent = guard.signal_group(tree.pid, libc::SIGKILL);
            let orphan_dead = wait_dead(&orphan);
            let plain_dead = wait_dead(&plain);
            let status = wait_exit(&mut tree.child)?;
            log.line(format!(
                "group kill {sent:?}: orphan dead {orphan_dead}, plain dead {plain_dead}, \
                 leader {status:?}"
            ));
            clean_up(&orphan);
            ensure!(log, sent.is_ok(), "group kill: {sent:?}");
            ensure!(
                log,
                orphan_dead,
                "the orphaned group member survived the group kill"
            );
            ensure!(log, plain_dead, "the plain member survived");
            ensure!(
                log,
                status.signal() == Some(libc::SIGKILL),
                "leader: {status:?}"
            );
            // Reaped now: the group is no longer this process's to signal.
            let reaped = guard.signal_group(tree.pid, 0);
            ensure!(
                log,
                reaped == Err(Refusal::ForeignGroup),
                "signal_group(reaped leader): {reaped:?}"
            );
            Ok(())
        },
    );
}

/// Descendants remembered while their parent lived stay killable after it
/// exits (what a graceful shutdown leaves behind), and the remembered set is
/// signalled as a whole.
#[test]
#[serial_test::parallel(process_state)]
fn remembered_members_stay_killable_after_their_parent_exits() {
    logged(
        "remembered_members_stay_killable_after_their_parent_exits",
        |log| {
            let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
            let marker = scratch.path().join("grandchild");
            // The grandchild starts measurably (many clock ticks) after its
            // parent, so the "no parent younger than its child" rule is
            // exercised with distinct start times.
            let script = format!(
                "sh -c 'sleep 0.3; sleep 600 & echo $! > \"{}\"; wait' & wait",
                marker.display()
            );
            let tree = Tree::spawn(&script)?;
            let grandchild = read_pid(&marker)?;
            let members = tree.descendants(2)?;
            let middle = *members
                .iter()
                .find(|entry| entry.pid != grandchild.pid)
                .ok_or("no intermediate shell")?;
            let mut guard = armed(&tree)?;
            let mut walker = Walker::with_capacity(64 * 1024);
            let remembered = walker.remember(&mut guard);
            // The intermediate shell exits; the grandchild loses its parent
            // chain to the anchor.
            let killed_middle = guard.send(&middle, libc::SIGKILL);
            let middle_dead = wait_dead(&middle);
            let signalled = guard.signal_members(libc::SIGKILL);
            let grandchild_dead = wait_dead(&grandchild);
            log.line(format!(
                "remembered {remembered}; middle {killed_middle:?} dead {middle_dead}; \
                 members signalled {signalled}; grandchild dead {grandchild_dead}"
            ));
            clean_up(&grandchild);
            ensure!(log, remembered == 2, "remembered {remembered}, expected 2");
            ensure!(
                log,
                killed_middle.is_ok() && middle_dead,
                "middle: {killed_middle:?}"
            );
            ensure!(
                log,
                grandchild_dead,
                "a remembered member survived after losing its parent"
            );
            Ok(())
        },
    );
}

/// R1: every ancestor recorded when the guard was armed — not only the
/// caller's current parent — is refused, by PID and by process group. Run
/// from a forked child, whose grandparent (this test's parent) is an ancestor
/// that `getppid()` alone would not name.
#[test]
#[serial_test::parallel(process_state)]
fn every_recorded_ancestor_and_its_group_is_refused() {
    logged("every_recorded_ancestor_and_its_group_is_refused", |log| {
        // SAFETY: plain syscall.
        let grandparent = unsafe { libc::getppid() };
        ensure!(
            log,
            grandparent > 1,
            "this test needs a parent other than init (it has {grandparent})"
        );
        let mut guard = Guard::unarmed();
        // SAFETY: the child runs only async-signal-safe code on the guard
        // allocated above, then `_exit`s.
        let child = unsafe { libc::fork() };
        if child == 0 {
            // SAFETY: async-signal-safe only.
            unsafe {
                let parent = libc::getppid();
                let mut code = 0;
                if !guard.arm(parent, start_time(parent).unwrap_or(0)) {
                    code |= 1;
                }
                let above = read_stat(parent).map_or(0, |stat| stat.ppid);
                let above_start = start_time(above).unwrap_or(0);
                if guard.send(&Entry::identified(above, above_start), 0) != Err(Refusal::Ancestor) {
                    code |= 2;
                }
                let group = libc::getpgid(above);
                if group > 1
                    && group != libc::getpgrp()
                    && guard.signal_group(group, 0) != Err(Refusal::Ancestor)
                {
                    code |= 4;
                }
                libc::_exit(code);
            }
        }
        ensure!(log, child > 0, "fork failed");
        let mut status = 0;
        // SAFETY: reaping our own child.
        unsafe { libc::waitpid(child, &mut status, 0) };
        log.line(format!(
            "grandparent {grandparent}: child status {status:#x}"
        ));
        ensure!(
            log,
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "a recorded ancestor (or its group) was not refused: exit {:#x}",
            libc::WEXITSTATUS(status)
        );
        Ok(())
    });
}

/// The walk grows its buffers past their initial capacity instead of
/// skipping processes. A walk that cannot hold the process table — a limit,
/// standing for a host with more processes than the reaper's memory allows —
/// reports its listing partial, so it can never prove a tree dead, not even
/// once the tree is dead; with room, the killed tree is proven dead. A guard
/// that cannot remember every member it proved cannot prove it either.
#[test]
#[serial_test::parallel(process_state)]
fn a_walk_grows_and_a_walk_that_cannot_never_proves_a_tree_dead() {
    logged(
        "a_walk_grows_and_a_walk_that_cannot_never_proves_a_tree_dead",
        |log| {
            // Every assertion below rests on a COMPLETE listing, and a
            // `hidepid` `/proc` can never give one: `proc_restricted()`
            // holds, `list()` answers `Partial`, and "a partial walk proves
            // nothing" by design. The CI runners mount `/proc`
            // `hidepid=invisible`, where this reads as "process table
            // unreadable" / "the dead tree was not proven dead" / "a walk did
            // not grow past its initial capacity" -- the host's posture, not
            // a defect. Unlike the kill-acknowledgement tests, which have a
            // documented degraded answer to assert, there is nothing to check
            // here without the premise, so record a tracked skip the way this
            // crate already does for absent user namespaces.
            // Linux-only: `proc_restricted` and the skip tracker are both
            // gated to it (the tracker is a `cfg(target_os = "linux")`
            // dev-dependency), and no other platform has a `hidepid` to be
            // restricted by.
            #[cfg(target_os = "linux")]
            if proc_restricted() {
                ci_skip_tracker::skip!(
                    "this host mounts /proc with hidepid, so a walk is always Listing::Partial \
                     and the complete listing this test needs is unreachable"
                );
            }
            let tree = Tree::spawn("sleep 600 & sleep 600 & sleep 600 & wait")?;
            let members = tree.descendants(3)?;
            // Room for two at first: it grows.
            let mut small = Walker::with_capacity(2);
            let listed = small.list();
            let held = (small.entries.len(), small.entries.capacity());
            let found = small.descendants(tree.pid).len();
            log.line(format!(
                "capacity 2: {listed:?}, {held:?} (length, capacity), {found} members"
            ));
            ensure!(
                log,
                listed == Listing::Complete && held.0 > 2 && found == 3,
                "a walk did not grow past its initial capacity"
            );
            // Never more than two: partial.
            let mut cut = Walker::with_limit(2, 2);
            let cut_listing = cut.list();
            log.line(format!(
                "limit 2: {cut_listing:?}, {} listed",
                cut.entries.len()
            ));
            ensure!(
                log,
                cut_listing == Listing::Partial && cut.entries.len() == 2,
                "a walk that could not hold the table was taken for complete"
            );
            // Kill with room, then judge the dead tree both ways.
            let mut guard = armed(&tree)?;
            let mut full = Walker::with_capacity(64 * 1024);
            let killed = full.kill_tree(&mut guard);
            let dead = members.iter().all(wait_dead);
            let proven = full.verify_dead(&guard);
            let cut_proven = cut.verify_dead(&guard);
            log.line(format!(
                "killed {killed}; dead {dead}; proven with room {proven}, with the limit \
                 {cut_proven}"
            ));
            ensure!(log, killed == 3 && dead, "the tree was not killed");
            ensure!(
                log,
                proven,
                "a dead tree was not proven dead by a complete walk"
            );
            ensure!(log, !cut_proven, "a partial walk proved a tree dead");
            // A guard whose member set cannot grow.
            let other = Tree::spawn("sleep 600 & sleep 600 & wait")?;
            let others = other.descendants(2)?;
            let mut forgetful = Guard::unarmed_with_member_limit(1);
            ensure!(
                log,
                forgetful.arm(other.pid, other.start()?),
                "the guard did not arm"
            );
            let remembered = full.remember(&mut forgetful);
            let killed = full.kill_tree(&mut forgetful);
            let dead = others.iter().all(wait_dead);
            let proven = full.verify_dead(&forgetful);
            log.line(format!(
                "member limit 1: remembered {remembered}, complete {}; killed {killed}; dead \
                 {dead}; proven {proven}",
                forgetful.members_complete()
            ));
            ensure!(
                log,
                !forgetful.members_complete() && dead && !proven,
                "a guard that lost members proved a tree dead"
            );
            Ok(())
        },
    );
}

/// Processes forked while the walk runs are caught by its later passes: a
/// descendant that forks as fast as it can is stopped, and every child it
/// managed to fork before it stopped is found and killed too — nothing of the
/// tree's process group is left running.
#[test]
#[serial_test::parallel(process_state)]
fn kill_tree_catches_processes_forked_while_it_walks() {
    logged("kill_tree_catches_processes_forked_while_it_walks", |log| {
        // `survivors` below answers `vec![-1]` when `walker.list()` is not
        // `Listing::Complete`, so on a `hidepid` host this reports "1
        // processes forked during the walk survived it: [-1]" -- the sentinel
        // for an incomplete listing, not a real survivor. Naming who is left
        // needs a complete table, which a restricted `/proc` cannot give.
        //
        // Linux-only: `proc_restricted` and the skip tracker are both gated
        // to it.
        #[cfg(target_os = "linux")]
        if proc_restricted() {
            ci_skip_tracker::skip!(
                "this host mounts /proc with hidepid, so the walk is always Listing::Partial \
                 and `survivors` can only answer its [-1] sentinel"
            );
        }
        // The anchor (never signalled by the walk) waits; its child forks
        // sleepers in a tight loop — bounded, so a broken walk cannot turn it
        // into a fork storm. All share the anchor's process group.
        let tree = Tree::spawn(
            "sh -c 'i=0; while [ $i -lt 600 ]; do sleep 600 & i=$((i+1)); done; wait' & wait",
        )?;
        let mut walker = Walker::with_capacity(64 * 1024);
        let deadline = Instant::now() + Duration::from_secs(60);
        while walker.descendants(tree.pid).len() < 30 {
            if Instant::now() >= deadline {
                return Err("the forker never got going".to_owned());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut guard = armed(&tree)?;
        let killed = walker.kill_tree(&mut guard);
        // Every member of the group but the anchor must die (SIGKILL is
        // asynchronous, so allow a bounded settle).
        let survivors = |walker: &mut Walker| -> Vec<i32> {
            if walker.list() != Listing::Complete {
                return vec![-1];
            }
            walker
                .entries
                .iter()
                .filter(|entry| entry.pid != tree.pid && !entry.zombie)
                // SAFETY: plain syscall.
                .filter(|entry| unsafe { libc::getpgid(entry.pid) } == tree.pid)
                .map(Entry::pid)
                .collect()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut left = survivors(&mut walker);
        while !left.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            left = survivors(&mut walker);
        }
        log.line(format!("killed {killed}; left in the group: {left:?}"));
        ensure!(
            log,
            left.is_empty(),
            "{} processes forked during the walk survived it: {left:?}",
            left.len()
        );
        Ok(())
    });
}

/// `/proc` counts as this process's own only when `/proc/self` names
/// `getpid()` and `/proc/self/status` lists exactly one namespace PID, equal
/// to it: a `/proc` of an ancestor namespace lists more (re-review 2's E3
/// showed `NSpid: 5006 1` with `getpid()` 1), a coincidentally equal number
/// in two namespaces still lists two, and a `/proc` of an unrelated namespace
/// has no `/proc/self`. Kernels without `NSpid` fall back to the link. The
/// live check holds in this test's own namespace. Linux only: macOS has no
/// PID namespaces (`proc_is_own` is always true there).
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn proc_is_this_namespace_s_only_with_one_matching_namespace_pid() {
    logged(
        "proc_is_this_namespace_s_only_with_one_matching_namespace_pid",
        |log| {
            let status = |nspid: Option<&str>| {
                let mut text = String::from("Name:\tsleep\nTgid:\t42\n");
                if let Some(nspid) = nspid {
                    text.push_str(&format!("NSpid:{nspid}\n"));
                }
                text.push_str("PPid:\t1\n");
                text.into_bytes()
            };
            // (`NSpid` value, `/proc/self` target, `getpid()`, expected)
            type Case<'a> = (Option<&'a str>, Option<&'a [u8]>, i32, bool);
            let cases: [Case<'_>; 9] = [
                (Some("\t42"), Some(b"42"), 42, true),
                (Some("\t42 \t"), Some(b"42"), 42, true),
                (Some("\t5006\t1"), Some(b"5006"), 1, false),
                (Some("\t42\t42"), Some(b"42"), 42, false),
                (Some("\t42"), Some(b"43"), 42, false),
                (Some("\t43"), Some(b"42"), 42, false),
                (Some(""), Some(b"42"), 42, false),
                (Some("\t42"), None, 42, false),
                (None, Some(b"42"), 42, true),
            ];
            for (nspid, link, me, expected) in cases {
                let decided = own_namespace(&status(nspid), link, me);
                ensure!(
                    log,
                    decided == expected,
                    "NSpid {nspid:?}, /proc/self {:?}, getpid {me}: {decided}, expected {expected}",
                    link.map(String::from_utf8_lossy)
                );
            }
            ensure!(
                log,
                proc_is_own(),
                "this test's own /proc was not recognised"
            );
            Ok(())
        },
    );
}

/// A remembered member that is no longer a descendant still counts: here a
/// sleeper, remembered while its parent lived, is orphaned when this test
/// kills the parent (reparented away from the anchor, as without a
/// subreaper). No walk can see it below the anchor, yet the tree is not
/// proven dead while it lives; once it is gone, it is.
#[test]
#[serial_test::parallel(process_state)]
fn a_tree_is_not_proven_dead_while_a_remembered_orphan_lives() {
    logged(
        "a_tree_is_not_proven_dead_while_a_remembered_orphan_lives",
        |log| {
            // Every assertion below rests on a COMPLETE listing, and a
            // `hidepid` `/proc` can never give one: `proc_restricted()`
            // holds, `list()` answers `Partial`, and "a partial walk proves
            // nothing" by design. The CI runners mount `/proc`
            // `hidepid=invisible`, where this reads as "process table
            // unreadable" / "the dead tree was not proven dead" / "a walk did
            // not grow past its initial capacity" -- the host's posture, not
            // a defect. Unlike the kill-acknowledgement tests, which have a
            // documented degraded answer to assert, there is nothing to check
            // here without the premise, so record a tracked skip the way this
            // crate already does for absent user namespaces.
            // Linux-only: `proc_restricted` and the skip tracker are both
            // gated to it (the tracker is a `cfg(target_os = "linux")`
            // dev-dependency), and no other platform has a `hidepid` to be
            // restricted by.
            #[cfg(target_os = "linux")]
            if proc_restricted() {
                ci_skip_tracker::skip!(
                    "this host mounts /proc with hidepid, so a walk is always Listing::Partial \
                     and the complete listing this test needs is unreachable"
                );
            }
            let tree = Tree::spawn("sh -c 'sleep 600 & wait' & wait")?;
            let members = tree.descendants(2)?;
            let mut guard = armed(&tree)?;
            let mut walker = Walker::with_capacity(64 * 1024);
            let remembered = walker.remember(&mut guard);
            // The inner shell is the sleeper's parent: the member whose
            // parent is the anchor.
            let parent = members
                .iter()
                .copied()
                .find(|member| read_stat(member.pid).is_some_and(|stat| stat.ppid == tree.pid))
                .ok_or("no member below the anchor")?;
            let orphan = members
                .iter()
                .copied()
                .find(|member| member.pid != parent.pid)
                .ok_or("no orphan-to-be")?;
            clean_up(&parent);
            ensure!(log, wait_dead(&parent), "the parent did not die");
            let orphaned = walker.descendants(tree.pid).is_empty() && alive(&orphan);
            let while_alive = walker.verify_dead(&guard);
            clean_up(&orphan);
            let gone = wait_dead(&orphan);
            let after = walker.verify_dead(&guard);
            log.line(format!(
                "remembered {remembered}; orphaned and alive {orphaned}; proven while it lived \
                 {while_alive}; gone {gone}; proven after {after}"
            ));
            ensure!(
                log,
                orphaned,
                "the sleeper was not orphaned away from the anchor"
            );
            ensure!(
                log,
                !while_alive,
                "a tree was proven dead while a remembered member lived"
            );
            ensure!(log, gone && after, "the dead tree was not proven dead");
            Ok(())
        },
    );
}

/// `/proc/self/mountinfo` lines decide whether the walk's `/proc` may hide
/// processes (RR4-1): only a mount AT `/proc` counts; a `hidepid` option
/// other than `0`/`off` (in either option field), a line too long to read
/// whole, or a non-`proc` file system there means "restricted".
// Linux only: `hidepid` and `/proc/self/mountinfo` exist only there
// (`proc_restricted` / `mount_restricts` are Linux code).
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn only_a_hidepid_or_unreadable_proc_mount_is_restricted() {
    logged(
        "only_a_hidepid_or_unreadable_proc_mount_is_restricted",
        |log| {
            let cases: [(&str, bool, bool); 12] = [
                (
                    "25 30 0:23 / /proc rw,nosuid,nodev,noexec,relatime shared:12 - proc proc rw",
                    false,
                    false,
                ),
                (
                    "25 30 0:23 / /proc rw,relatime - proc proc rw,hidepid=invisible",
                    false,
                    true,
                ),
                (
                    "25 30 0:23 / /proc rw,relatime - proc proc rw,hidepid=2",
                    false,
                    true,
                ),
                (
                    "25 30 0:23 / /proc rw,relatime - proc proc rw,hidepid=1",
                    false,
                    true,
                ),
                (
                    "25 30 0:23 / /proc rw,relatime - proc proc rw,hidepid=ptraceable",
                    false,
                    true,
                ),
                (
                    "25 30 0:23 / /proc rw,hidepid=noaccess,relatime - proc proc rw",
                    false,
                    true,
                ),
                (
                    "25 30 0:23 / /proc rw,relatime - proc proc rw,hidepid=0",
                    false,
                    false,
                ),
                (
                    "25 30 0:23 / /proc rw,relatime - proc proc rw,hidepid=off,subset=pid",
                    false,
                    false,
                ),
                (
                    "25 30 0:23 / /proc rw,relatime - tmpfs tmpfs rw",
                    false,
                    true,
                ),
                ("25 30 0:23 / /proc rw,relatime", true, true),
                (
                    "26 25 0:24 / /proc/sys rw,relatime - proc proc rw,hidepid=2",
                    false,
                    false,
                ),
                (
                    "40 1 8:1 / /mnt/hidepid=2 rw - ext4 /dev/sda1 rw",
                    true,
                    false,
                ),
            ];
            for (line, truncated, expected) in cases {
                let got = mount_restricts(line.as_bytes(), truncated);
                log.line(format!("{line:?} truncated={truncated}: {got}"));
                ensure!(
                    log,
                    got == expected,
                    "{line:?} (truncated {truncated}): got {got}, want {expected}"
                );
            }
            // This test's own /proc is whatever the host mounted, and that is
            // not ours to assume: the CI runners mount it
            // `hidepid=invisible` (measured on gpu-server-001 and -002), so
            // asserting `!own` asserted the environment rather than the code
            // and failed there with "this test namespace's /proc reads as
            // restricted".
            //
            // Assert instead that the reader AGREES with this host's own
            // mount line. That still exercises what matters -- `proc_
            // restricted` has to find the line in real `mountinfo` and
            // classify it the same way `mount_restricts` does above, so a
            // reader that cannot parse the real format answers `false` while
            // the extracted line says otherwise -- and it holds on a
            // hardened host and a plain one alike.
            let own = proc_restricted();
            let line = std::fs::read_to_string("/proc/self/mountinfo").ok().and_then(|text| {
                text.lines().find(|line| line.contains(" /proc ")).map(str::to_owned)
            });
            log.line(format!("own /proc restricted: {own}; mount line: {line:?}"));
            match line {
                Some(line) => {
                    let expected = mount_restricts(line.as_bytes(), false);
                    ensure!(
                        log,
                        own == expected,
                        "proc_restricted() says {own} but this host's /proc line says \
                         {expected}: {line:?}"
                    );
                }
                // No `/proc` line to compare against: nothing to check here
                // rather than a guess about what the reader should answer.
                None => log.line("no /proc line in mountinfo; skipped the cross-check"),
            }
            Ok(())
        },
    );
}

/// `Guard::signal_child` reaches only a live child of the caller, and only
/// when the caller is the guard's anchor: an unrelated process, a
/// grandchild, an exited (unreaped) child, a reserved PID and the caller
/// itself are all refused, and a guard anchored elsewhere refuses the
/// caller's own child too.
// Linux only: `Guard::signal_child` is the child subreaper's path (macOS has
// no subreaper and no `pidfd`).
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn signal_child_reaches_only_the_anchors_own_live_children() {
    logged(
        "signal_child_reaches_only_the_anchors_own_live_children",
        |log| {
            let me = own_pid();
            let me_start = start_time(me).ok_or("no start time for this process")?;
            let guard = Guard::new(me, me_start).ok_or("the guard did not arm")?;
            // Another anchor (a guard armed for it must refuse our own child).
            let mut tree = Tree::spawn("exec sleep 600")?;
            // A grandchild: `sleep` under a `sh` that is our child.
            let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
            let pidfile = scratch.path().join("grandchild");
            let mut parent = std::process::Command::new("/bin/sh")
                .args(["-c", "sleep 600 & echo $! > \"$0\"; wait"])
                .arg(&pidfile)
                .spawn()
                .map_err(|e| e.to_string())?;
            let grandchild = read_pid(&pidfile)?;
            let mut child = std::process::Command::new("sleep")
                .arg("600")
                .spawn()
                .map_err(|e| e.to_string())?;
            let child_pid = i32::try_from(child.id()).map_err(|e| e.to_string())?;
            let mut exited =
                std::process::Command::new("true").spawn().map_err(|e| e.to_string())?;
            let exited_pid = i32::try_from(exited.id()).map_err(|e| e.to_string())?;
            // Let `true` exit; it stays an unreaped zombie child until waited.
            let deadline = Instant::now() + Duration::from_secs(20);
            while read_stat(exited_pid).is_some_and(|stat| !stat.zombie)
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            let elsewhere =
                Guard::new(tree.pid, tree.start()?).ok_or("the second guard did not arm")?;
            let refused = [
                ("pid 1", guard.signal_child(1, 0)),
                ("pid 0", guard.signal_child(0, 0)),
                ("the caller", guard.signal_child(me, 0)),
                (
                    "a grandchild",
                    guard.signal_child(grandchild.pid(), libc::SIGKILL),
                ),
                (
                    "an exited child",
                    guard.signal_child(exited_pid, libc::SIGKILL),
                ),
                (
                    "own child, anchor elsewhere",
                    elsewhere.signal_child(child_pid, libc::SIGKILL),
                ),
            ];
            for (what, result) in &refused {
                log.line(format!("{what}: {result:?}"));
            }
            let grandchild_alive = alive(&grandchild);
            let child_alive_before = read_stat(child_pid).is_some_and(|stat| !stat.zombie);
            let sent = guard.signal_child(child_pid, libc::SIGKILL);
            let status = wait_exit(&mut child)?;
            log.line(format!("own live child: {sent:?}, then {status:?}"));
            clean_up(&grandchild);
            let _ = parent.kill();
            let _ = parent.wait();
            let _ = exited.wait();
            let _ = tree.child.kill();
            let _ = tree.child.wait();
            ensure!(
                log,
                refused.iter().all(|(_, result)| result.is_err()),
                "a refused target was accepted: {refused:?}"
            );
            ensure!(
                log,
                grandchild_alive && child_alive_before,
                "a refused target was harmed"
            );
            ensure!(
                log,
                sent.is_ok() && status.signal() == Some(libc::SIGKILL),
                "the anchor's own live child was not killed: {sent:?}, {status:?}"
            );
            Ok(())
        },
    );
}

/// Set (to `sweeper`) in the child process of
/// [`the_children_sweep_kills_own_children_only_and_wraps`].
#[cfg(target_os = "linux")]
const SWEEP_ROLE: &str = "AHPH_SWEEP_ROLE";

/// The PID-space sweep — `kill_children`'s fallback on kernels without
/// `/proc/<pid>/task/<tid>/children` — finds and kills a live child of the
/// caller wherever its PID lies, never a process that is not the caller's
/// child (a grandchild), and wraps at `pid_max` to 2. It signals every child
/// of the calling process, so it runs in a child process of this test binary
/// (`test_reaper::rerun`): no other test's children share it.
// Linux only: the sweep is the Linux child subreaper's fallback.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn the_children_sweep_kills_own_children_only_and_wraps() {
    let name = "the_children_sweep_kills_own_children_only_and_wraps";
    logged(name, |log| {
        if std::env::var(SWEEP_ROLE).as_deref() == Ok("sweeper") {
            return sweeper(log);
        }
        let (status, output) = crate::test_log::rerun(
            module_path!(),
            name,
            &[(SWEEP_ROLE, std::ffi::OsStr::new("sweeper"))],
            Duration::from_secs(300),
        )?;
        log.line(format!("sweeper: {status:?}\n{output}"));
        ensure!(
            log,
            status.is_some_and(|status| status.success()),
            "the sweeper failed: {status:?}"
        );
        let judged = crate::test_log::ran_exactly_once(&output, module_path!(), name);
        ensure!(
            log,
            judged.is_ok(),
            "the re-run did not run exactly `{name}` once: {judged:?}"
        );
        Ok(())
    });
}

/// In the child: sweep for this process's own children.
#[cfg(target_os = "linux")]
fn sweeper(log: &UnitLog) -> Result<(), String> {
    let me = own_pid();
    let me_start = start_time(me).ok_or("no start time for this process")?;
    let guard = Guard::new(me, me_start).ok_or("the guard did not arm")?;
    let max = pid_max();
    // A child (`sh`) whose child (`sleep`) is our grandchild.
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let pidfile = scratch.path().join("grandchild");
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "sleep 600 & echo $! > \"$0\"; wait"])
        .arg(&pidfile)
        .spawn()
        .map_err(|e| e.to_string())?;
    let child_pid = i32::try_from(child.id()).map_err(|e| e.to_string())?;
    let grandchild = read_pid(&pidfile)?;
    // The children files list exactly this process's children (when the
    // kernel has them, `CONFIG_PROC_CHILDREN`; otherwise the listing reports
    // itself unavailable and the sweep below is the only way).
    let has_files = std::fs::read_dir("/proc/self/task")
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .all(|task| task.path().join("children").exists());
    let mut listed_children = Vec::new();
    let listed = for_each_listed_child(&mut |pid| listed_children.push(pid));
    log.line(format!(
        "children files present {has_files}: listed {listed}, {listed_children:?}"
    ));
    ensure!(
        log,
        listed == has_files,
        "the children listing reported {listed} with children files present: {has_files}"
    );
    if has_files {
        ensure!(
            log,
            listed_children.contains(&child_pid) && !listed_children.contains(&grandchild.pid()),
            "the children files did not list exactly the child: {listed_children:?}"
        );
    }
    let mut walker = Walker::with_capacity(1024);
    // The first step starts just above this process's PID.
    let first = walker.sweep_children(&guard, libc::SIGKILL);
    let after_first = walker.sweep_next;
    log.line(format!(
        "me {me}, child {child_pid}, grandchild {}, pid_max {max}: first step signalled {first}, next {after_first}",
        grandchild.pid()
    ));
    // Cover the whole space (bounded), stopping once the child is gone.
    let steps = usize::try_from(max / SWEEP_CHUNK + 2).unwrap_or(usize::MAX);
    let mut swept = first;
    for _ in 0..steps {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            break;
        }
        swept = swept.saturating_add(walker.sweep_children(&guard, libc::SIGKILL));
    }
    let status = wait_exit(&mut child)?;
    // The grandchild was orphaned to init (no subreaper here), never ours.
    let grandchild_alive = alive(&grandchild);
    clean_up(&grandchild);
    log.line(format!(
        "child exit {status:?}; swept {swept}; grandchild alive {grandchild_alive}"
    ));
    // Wrap: a step that ends at pid_max restarts at 2.
    walker.sweep_next = max.saturating_sub(1);
    let _ = walker.sweep_children(&guard, libc::SIGKILL);
    let wrapped = walker.sweep_next;
    // An out-of-range start is clamped back to 2.
    walker.sweep_next = max.saturating_add(5);
    let _ = walker.sweep_children(&guard, libc::SIGKILL);
    let clamped = walker.sweep_next;
    log.line(format!(
        "after the last step: {wrapped}; after an out-of-range start: {clamped}"
    ));
    ensure!(
        log,
        status.signal() == Some(libc::SIGKILL) && swept >= 1,
        "the sweep did not kill this process's own child: {status:?}, {swept}"
    );
    ensure!(
        log,
        grandchild_alive,
        "the sweep signalled a process that is not its child"
    );
    // Where a step that starts at `start` leaves the sweep.
    let next_after = |start: i32| {
        let end = start.saturating_add(SWEEP_CHUNK).min(max);
        if end >= max { 2 } else { end }
    };
    ensure!(
        log,
        after_first == next_after(me.saturating_add(1)),
        "the first step did not start just above this process's PID: next {after_first}, want {}",
        next_after(me.saturating_add(1))
    );
    ensure!(
        log,
        wrapped == 2,
        "the sweep did not wrap at pid_max: {wrapped}"
    );
    ensure!(
        log,
        clamped == next_after(2),
        "an out-of-range start was not clamped to 2: {clamped}, want {}",
        next_after(2)
    );
    Ok(())
}

/// GAP RR5-3 and DEFECT RR5-1: a listed process whose state cannot be read
/// makes the listing partial on every platform — macOS included, where a
/// hidden member orphaned by the kill is reparented to `launchd` and nothing
/// else could vouch for it. Only a process that is gone is left out of a
/// complete listing. (Platform-neutral: `push_listed` is the same code on
/// Linux and macOS.)
#[test]
#[serial_test::parallel(process_state)]
fn a_hidden_or_unreadable_process_makes_a_listing_partial_everywhere() {
    logged(
        "a_hidden_or_unreadable_process_makes_a_listing_partial_everywhere",
        |log| {
            let stat = Stat {
                ppid: 7,
                start: 11,
                zombie: false,
            };
            let mut walker = Walker::with_capacity(1);
            let hidden = walker.push_listed(42, Probe::Hidden);
            let unknown = walker.push_listed(43, Probe::Unknown);
            let gone = walker.push_listed(44, Probe::Gone);
            let live = walker.push_listed(45, Probe::Live(stat));
            let pids: Vec<i32> = walker.entries.iter().map(|entry| entry.pid).collect();
            log.line(format!(
                "hidden {hidden}, unknown {unknown}, gone {gone}, live {live}, entries {pids:?}"
            ));
            ensure!(log, !hidden, "a Hidden process left the listing complete");
            ensure!(
                log,
                !unknown,
                "an Unknown process left the listing complete"
            );
            ensure!(log, gone, "a process that is gone made the listing partial");
            ensure!(log, live, "a readable process was not added");
            ensure!(
                log,
                pids == [45],
                "only the readable process is an entry: {pids:?}"
            );
            // No room for a readable process: partial, too.
            let mut full = Walker::with_limit(0, 0);
            ensure!(
                log,
                !full.push_listed(46, Probe::Live(stat)),
                "a process the walk had no room for left the listing complete"
            );
            Ok(())
        },
    );
}

/// DEFECT RR5-1: macOS's `probe` decision. `PROC_PIDTBSDINFO` describes only
/// processes of the caller's effective uid; a process it refuses (a
/// set-user-ID helper, a `sudo` command) is read through
/// `sysctl(KERN_PROC_PID)` — and is then visible and killable like any other.
/// `PROC_PIDTBSDINFO` also refuses a ZOMBIE, of any user, with `ESRCH`, so
/// `ESRCH` means "not readable this way" and the `sysctl` read decides: it
/// keeps serving a zombie (`p_stat == SZOMB`, the `Z` of `ps`), and only its
/// agreeing that the PID is unknown makes the process `Gone`. A zombie read
/// as gone loses its parent, and with it the proof that an exited tree root
/// descends from the reaper, which `Guard::signal_group` needs to authorise
/// the macOS process-group kill.
/// Only a process refused by both reads is `Hidden` (a listing holding it is
/// partial, so its tree is never proven dead). The decision is
/// platform-neutral code, compiled into every unix test build; the `sysctl`
/// read is made only when needed.
#[test]
#[serial_test::parallel(process_state)]
fn the_macos_probe_reads_another_users_process_and_hides_only_what_both_reads_refuse() {
    logged(
        "the_macos_probe_reads_another_users_process_and_hides_only_what_both_reads_refuse",
        |log| {
            let own = Stat {
                ppid: 100,
                start: 1_700_000_000_123_456,
                zombie: false,
            };
            let other = Stat {
                ppid: 200,
                start: 1_700_000_001_000_000,
                zombie: false,
            };
            // A zombie: `proc_pidinfo` refuses it with ESRCH, `sysctl` serves
            // it. Its parent is what authorises the macOS process-group kill
            // of a tree whose root has already exited.
            let dead = Stat {
                ppid: 300,
                start: 1_700_000_002_000_000,
                zombie: true,
            };
            let cases = [
                // Same uid: read directly; `sysctl` never consulted.
                (StateRead::Read(own), None, Probe::Live(own)),
                // ESRCH is "not readable this way", not "gone": a zombie of
                // this very user reads as ESRCH, so sysctl decides.
                (
                    StateRead::Failed(libc::ESRCH),
                    Some(StateRead::Read(dead)),
                    Probe::Live(dead),
                ),
                (
                    StateRead::Failed(libc::ESRCH),
                    Some(StateRead::Failed(libc::ESRCH)),
                    Probe::Gone,
                ),
                (
                    StateRead::Failed(libc::ESRCH),
                    Some(StateRead::Empty),
                    Probe::Gone,
                ),
                (StateRead::Malformed, None, Probe::Unknown),
                (StateRead::Empty, None, Probe::Unknown),
                (StateRead::Failed(libc::ENOMEM), None, Probe::Unknown),
                // Another user's process (`EPERM` / `EACCES`): read via `sysctl`.
                (
                    StateRead::Failed(libc::EPERM),
                    Some(StateRead::Read(other)),
                    Probe::Live(other),
                ),
                (
                    StateRead::Failed(libc::EACCES),
                    Some(StateRead::Read(other)),
                    Probe::Live(other),
                ),
                (
                    StateRead::Failed(libc::EPERM),
                    Some(StateRead::Empty),
                    Probe::Gone,
                ),
                (
                    StateRead::Failed(libc::EPERM),
                    Some(StateRead::Failed(libc::ESRCH)),
                    Probe::Gone,
                ),
                // Refused by both (a sandbox / MAC policy): hidden.
                (
                    StateRead::Failed(libc::EPERM),
                    Some(StateRead::Failed(libc::EPERM)),
                    Probe::Hidden,
                ),
                (
                    StateRead::Failed(libc::EACCES),
                    Some(StateRead::Failed(libc::EACCES)),
                    Probe::Hidden,
                ),
                (
                    StateRead::Failed(libc::EPERM),
                    Some(StateRead::Malformed),
                    Probe::Unknown,
                ),
                (
                    StateRead::Failed(libc::EPERM),
                    Some(StateRead::Failed(libc::ENOMEM)),
                    Probe::Unknown,
                ),
            ];
            for (bsd_info, kinfo, expected) in cases {
                let mut consulted = false;
                let decided = decide_probe(bsd_info, || {
                    consulted = true;
                    // A fallback the case does not expect fails the case.
                    kinfo.unwrap_or(StateRead::Read(Stat {
                        ppid: -1,
                        start: 0,
                        zombie: false,
                    }))
                });
                log.line(format!(
                    "{bsd_info:?} then {kinfo:?}: {decided:?} (sysctl read: {consulted})"
                ));
                ensure!(
                    log,
                    decided == expected,
                    "{bsd_info:?} then {kinfo:?} decided {decided:?}, expected {expected:?}"
                );
                ensure!(
                    log,
                    consulted == kinfo.is_some(),
                    "{bsd_info:?}: the sysctl fallback was consulted {consulted}, expected {}",
                    kinfo.is_some()
                );
            }
            // What a refused-by-both process does to a listing: partial.
            let mut walker = Walker::with_capacity(4);
            let hidden = decide_probe(StateRead::Failed(libc::EPERM), || {
                StateRead::Failed(libc::EPERM)
            });
            ensure!(
                log,
                !walker.push_listed(42, hidden),
                "a process both macOS reads refuse left the listing complete"
            );
            Ok(())
        },
    );
}

/// DEFECT RR5-1: the `kinfo_proc` that macOS's `sysctl(KERN_PROC_PID)`
/// returns is decoded at the kernel's offsets (`p_starttime` at 0 and 8,
/// `p_stat` at 36, `e_ppid` at 560 of 648 bytes; see `KinfoProc`), into the
/// same microsecond start time `PROC_PIDTBSDINFO` gives, so a process's
/// identity does not depend on which read described it.
#[test]
#[serial_test::parallel(process_state)]
fn a_kinfo_proc_decodes_at_the_kernel_s_offsets() {
    logged("a_kinfo_proc_decodes_at_the_kernel_s_offsets", |log| {
        let record = |seconds: i64, micros: i32, state: i8, ppid: i32| {
            let mut bytes = [0xA5u8; 648];
            bytes[0..8].copy_from_slice(&seconds.to_ne_bytes());
            bytes[8..12].copy_from_slice(&micros.to_ne_bytes());
            bytes[36..37].copy_from_slice(&state.to_ne_bytes());
            bytes[560..564].copy_from_slice(&ppid.to_ne_bytes());
            // SAFETY: `KinfoProc` is 648 bytes (asserted at compile time) of
            // integers and byte arrays, so any 648 bytes are a valid value;
            // the read does not assume alignment.
            unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<KinfoProc>()) }
        };
        let running = kinfo_stat(&record(1_700_000_000, 123_456, 2, 4321));
        let zombie = kinfo_stat(&record(1_700_000_000, 999_999, 5, 1));
        let negative = kinfo_stat(&record(-1, 0, 2, 4321));
        log.line(format!(
            "running {running:?}, zombie {zombie:?}, negative {negative:?}"
        ));
        ensure!(
            log,
            running
                == Some(Stat {
                    ppid: 4321,
                    start: 1_700_000_000_123_456,
                    zombie: false,
                }),
            "a running kinfo_proc decoded as {running:?}"
        );
        ensure!(
            log,
            zombie
                == Some(Stat {
                    ppid: 1,
                    start: 1_700_000_000_999_999,
                    zombie: true,
                }),
            "a zombie kinfo_proc decoded as {zombie:?}"
        );
        ensure!(
            log,
            negative.is_none(),
            "a negative start time decoded as {negative:?}"
        );
        Ok(())
    });
}

/// The rule a forwarding launcher follows, case by case: a terminal's
/// signal reached a command in the launcher's group and not one outside it,
/// except a hangup, which reaches a session-leading launcher alone; a
/// tree-wide stop (`SI_QUEUE` marked [`TREE_SIGNAL`]) reached the command;
/// an unmarked queued signal and a `kill(2)` did not.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn a_forwarding_launcher_skips_only_what_its_command_received() {
    logged(
        "a_forwarding_launcher_skips_only_what_its_command_received",
        |log| {
            let (group, other) = (4000, 4100);
            for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
                for leads in [false, true] {
                    ensure!(
                        log,
                        !command_received_forwarded_signal(
                            signal,
                            libc::SI_USER,
                            0,
                            group,
                            group,
                            leads
                        ),
                        "kill(2) is forwarded ({signal}, leads {leads})"
                    );
                    ensure!(
                        log,
                        command_received_forwarded_signal(
                            signal,
                            libc::SI_QUEUE,
                            TREE_SIGNAL,
                            other,
                            group,
                            leads
                        ),
                        "a tree-wide stop is not forwarded ({signal})"
                    );
                    ensure!(
                        log,
                        !command_received_forwarded_signal(
                            signal,
                            libc::SI_QUEUE,
                            7,
                            group,
                            group,
                            leads
                        ),
                        "an unmarked queued signal is forwarded ({signal})"
                    );
                    ensure!(
                        log,
                        !command_received_forwarded_signal(
                            signal,
                            libc::SI_KERNEL,
                            0,
                            other,
                            group,
                            leads
                        ),
                        "the terminal's, to a command outside the group, is forwarded ({signal})"
                    );
                }
                ensure!(
                    log,
                    command_received_forwarded_signal(
                        signal,
                        libc::SI_KERNEL,
                        0,
                        group,
                        group,
                        false
                    ),
                    "the terminal's reached a command in the group ({signal})"
                );
            }
            ensure!(
                log,
                !command_received_forwarded_signal(
                    libc::SIGHUP,
                    libc::SI_KERNEL,
                    0,
                    group,
                    group,
                    true
                ),
                "a hangup reaches the session leader alone: forwarded"
            );
            ensure!(
                log,
                command_received_forwarded_signal(
                    libc::SIGINT,
                    libc::SI_KERNEL,
                    0,
                    group,
                    group,
                    true
                ),
                "a Ctrl-C reaches the whole foreground group"
            );
            Ok(())
        },
    );
}

/// The supervisor pid a launcher reads from [`TREE_SIGNAL_SENDER_ENV`] (how
/// macOS tells a tree-wide stop, having no queued signals to mark it with):
/// a decimal pid above 1, surrounding blanks allowed; anything else —
/// empty, signed, init, not a number, out of range — names no supervisor, so
/// no `kill(2)` is mistaken for a tree-wide stop.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[test]
#[serial_test::parallel(process_state)]
fn a_tree_signal_sender_is_a_pid_above_init() {
    logged("a_tree_signal_sender_is_a_pid_above_init", |log| {
        for (value, expected) in [
            ("4242", Some(4242)),
            (" 4242\n", Some(4242)),
            ("2", Some(2)),
            ("1", None),
            ("0", None),
            ("-4242", None),
            ("", None),
            ("pid", None),
            ("99999999999", None),
        ] {
            ensure!(
                log,
                parse_tree_signal_sender(value) == expected,
                "{value:?} names {expected:?}"
            );
        }
        Ok(())
    });
}

/// A state this user may not read is not an exit, and a PID the kernel does
/// not have is one.
///
/// `Probe::exited` answers from `/proc` where `/proc` answers, and from
/// `kill(pid, 0)` where it does not -- the one existence check a `hidepid`
/// `/proc` leaves. Reading `Hidden` as "possibly alive" outright is what let a
/// teardown on such a host never conclude: `Guard::members_have_exited` could
/// not hold, `Retirement` ran to `abandon_at`, and processes that had exited
/// at once were reported as survivors one `term_grace + kill_grace` later
/// (25.001242198s against a 15 s + 10 s budget on a runner whose `/proc` is
/// restricted, with every other assertion passing).
///
/// Neither branch can be exercised by restricting this host's `/proc`, so the
/// two verdicts are put to `Probe` directly.
#[test]
#[serial_test::parallel(process_state)]
fn an_unreadable_state_is_an_exit_only_when_the_pid_is_gone() {
    // SAFETY: plain syscall.
    let own = unsafe { libc::getpid() };
    for probe in [Probe::Hidden, Probe::Unknown] {
        assert!(
            !probe.exited(own, 0),
            "{probe:?} for a PID the kernel still has must not read as an exit"
        );
    }

    // Downwards from the highest PID a default `pid_max` allows, so the search
    // starts where PIDs are least likely to be in use and never signals
    // anything: `pid_is_absent` only ever asks `kill(pid, 0)`.
    let absent = (2..=0x7fff)
        .rev()
        .find(|pid| pid_is_absent(*pid))
        .expect("some PID below pid_max is unused");
    for probe in [Probe::Hidden, Probe::Unknown] {
        assert!(
            probe.exited(absent, 0),
            "{probe:?} for PID {absent}, which `kill(pid, 0)` reports gone, is an exit"
        );
    }

    // The readable verdicts keep their meanings: gone is an exit, a live
    // process with the identity asked for is not, and a zombie or a reused PID
    // is.
    assert!(Probe::Gone.exited(own, 0));
    let live = |start, zombie| {
        Probe::Live(Stat {
            ppid: 1,
            start,
            zombie,
        })
    };
    assert!(!live(7, false).exited(own, 7));
    assert!(live(8, false).exited(own, 7), "a reused PID is an exit");
    assert!(live(7, true).exited(own, 7), "a zombie is an exit");
}

/// The members `remember` / `remember_tree` proved, as a sorted PID list
/// (only those still the live process they were proven as).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn survivors_sorted(guard: &Guard) -> Vec<i32> {
    let mut survivors = guard.survivors();
    survivors.sort_unstable();
    survivors
}

/// `remember_tree` proves exactly what a complete table listing proves —
/// nested children, a `setsid()` leader and its child — and makes no listing
/// of the process table (`specs/Agent-Anti-Halting.md` § "Membership refresh
/// cost"). Exclusive: the listing counter is process-wide. On macOS, which has
/// no `setsid` command, `python3` makes the session leader.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[serial_test::serial(process_state)]
fn remember_tree_proves_what_the_table_walk_proves_without_listing_it() {
    logged(
        "remember_tree_proves_what_the_table_walk_proves_without_listing_it",
        |log| {
            let tree = Tree::spawn(if cfg!(target_os = "linux") {
                "sleep 600 & sh -c 'sleep 600 & wait' & setsid sh -c 'sleep 600 & wait' & wait"
            } else {
                "sleep 600 & sh -c 'sleep 600 & wait' & python3 -c 'import os; os.setsid(); \
                 os.execvp(\"sh\", [\"sh\", \"-c\", \"sleep 600 & wait\"])' & wait"
            })?;
            // sleep, sh, its sleep, the setsid sh, its sleep.
            let listed = tree.descendants(5)?;
            let mut by_table = armed(&tree)?;
            let remembered_by_table = Walker::with_capacity(64).remember(&mut by_table);
            let mut by_tree = armed(&tree)?;
            let mut walker = Walker::with_capacity(64);
            let listings_before = process_table_listings();
            let remembered_by_tree = walker.remember_tree(&mut by_tree);
            let listings = process_table_listings() - listings_before;
            let table = survivors_sorted(&by_table);
            let targeted = survivors_sorted(&by_tree);
            log.line(format!(
                "listed {listed:?}; table {remembered_by_table} {table:?}; tree \
                 {remembered_by_tree:?} {targeted:?}; {listings} listings"
            ));
            // The `setsid` leader left the tree's process group, which is
            // all `Tree`'s drop signals: end every member by identity.
            for entry in &listed {
                clean_up(entry);
            }
            ensure!(
                log,
                remembered_by_table == 5,
                "the table walk proved {table:?}"
            );
            ensure!(
                log,
                remembered_by_tree == Some(5),
                "remember_tree proved {remembered_by_tree:?}: {targeted:?}"
            );
            ensure!(
                log,
                table == targeted,
                "table {table:?} != tree {targeted:?}"
            );
            ensure!(
                log,
                by_tree.members_complete(),
                "a readable tree is remembered completely"
            );
            ensure!(
                log,
                listings == 0,
                "remember_tree listed the table {listings} times"
            );
            Ok(())
        },
    );
}

/// A child forked by a thread other than the main one is listed in *that*
/// thread's `children` file; `remember_tree` reads every thread's.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn remember_tree_finds_a_child_forked_by_a_non_main_thread() {
    logged(
        "remember_tree_finds_a_child_forked_by_a_non_main_thread",
        |log| {
            // A thread that spawns `sleep` and stays alive (a thread's exit
            // hands its children to another thread of the group).
            let (spawned_tx, spawned_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let spawner = std::thread::spawn(move || {
                let child = std::process::Command::new("sleep").arg("600").spawn();
                let _ = spawned_tx.send(child);
                let _ = release_rx.recv();
            });
            let mut child =
                spawned_rx.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
            let pid = i32::try_from(child.id()).map_err(|e| e.to_string())?;
            let listed_by_main =
                std::fs::read_to_string(format!("/proc/self/task/{}/children", own_pid()))
                    .unwrap_or_default();
            let me = own_pid();
            let result = (|| {
                let mut guard =
                    Guard::new(me, start_time(me).ok_or("no own start time")?).ok_or("no guard")?;
                let proven = Walker::with_capacity(64).remember_tree(&mut guard);
                let found = guard.survivors().contains(&pid);
                log.line(format!(
                    "child {pid}; the main thread's children file {listed_by_main:?}; proven \
                     {proven:?}; found {found}"
                ));
                ensure!(log, proven.is_some(), "this kernel lists children");
                ensure!(
                    log,
                    found,
                    "the child {pid} of a non-main thread was not proven"
                );
                Ok(())
            })();
            let _ = child.kill();
            let _ = child.wait();
            let _ = release_tx.send(());
            let _ = spawner.join();
            result
        },
    );
}

/// A member proven while attached stays one after its parent exits and it is
/// reparented away from the anchor (the remembered set, not the children
/// files, is what still reaches it), and a member that exits is no survivor.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn remember_tree_keeps_a_reparented_member_and_drops_an_exited_one() {
    logged(
        "remember_tree_keeps_a_reparented_member_and_drops_an_exited_one",
        |log| {
            let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
            let marker = scratch.path().join("grandchild");
            let script = format!(
                "sh -c 'sleep 600 & echo $! > \"{}\"; wait' & wait",
                marker.display()
            );
            let tree = Tree::spawn(&script)?;
            let grandchild = read_pid(&marker)?;
            let members = tree.descendants(2)?;
            let middle = *members
                .iter()
                .find(|entry| entry.pid != grandchild.pid)
                .ok_or("no intermediate shell")?;
            let mut guard = armed(&tree)?;
            let mut walker = Walker::with_capacity(64);
            let first = walker.remember_tree(&mut guard);
            // The intermediate shell exits: the grandchild is orphaned and
            // reparented, out of reach of the anchor's children files.
            let killed = guard.send(&middle, libc::SIGKILL);
            let middle_dead = wait_dead(&middle);
            let reparented = read_stat(grandchild.pid).is_some_and(|stat| stat.ppid != middle.pid);
            let second = walker.remember_tree(&mut guard);
            let survivors = survivors_sorted(&guard);
            log.line(format!(
                "first {first:?}; middle {killed:?} dead {middle_dead}; grandchild reparented \
                 {reparented}; second {second:?}; survivors {survivors:?}"
            ));
            clean_up(&grandchild);
            ensure!(log, first == Some(2), "first observation proved {first:?}");
            ensure!(log, killed.is_ok() && middle_dead, "middle: {killed:?}");
            ensure!(log, reparented, "the grandchild was not reparented");
            ensure!(
                log,
                survivors == vec![grandchild.pid],
                "survivors {survivors:?}: the reparented grandchild {} must stay, the exited \
                 middle {} must not",
                grandchild.pid,
                middle.pid
            );
            Ok(())
        },
    );
}

/// PID reuse, at both places `remember_tree` meets a PID it did not just
/// read: the anchor's PID naming a different process than the one the guard
/// was armed for (simulated by the guard expecting another start time), and
/// a remembered member's PID naming another process. Nothing below a
/// recycled anchor is admitted although its PID has children, and a recycled
/// member is no survivor.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn remember_tree_never_takes_a_recycled_pid_for_a_member() {
    logged(
        "remember_tree_never_takes_a_recycled_pid_for_a_member",
        |log| {
            let tree = Tree::spawn("sleep 600 & sleep 600 & wait")?;
            let children = tree.descendants(2)?;
            let mut guard = armed(&tree)?;
            // The anchor exited and its PID was recycled onto `tree`'s shell:
            // what the guard was armed for started at another time.
            guard.anchor_start = guard.anchor_start.saturating_sub(1);
            let proven_below_recycled_anchor = Walker::with_capacity(64).remember_tree(&mut guard);
            let survivors_below_recycled_anchor = guard.survivors();

            let other = Tree::spawn("sleep 600 & wait")?;
            let _ = other.descendants(1)?;
            let stranger = Tree::spawn("sleep 600")?;
            let stranger_start = stranger.start()?;
            let mut guard = armed(&other)?;
            // A member proven at this PID exited and the PID was recycled onto
            // `stranger`.
            guard.record(stranger.pid, stranger_start.saturating_sub(1));
            let proven = Walker::with_capacity(64).remember_tree(&mut guard);
            let survivors = survivors_sorted(&guard);
            log.line(format!(
                "children of the recycled anchor {children:?}: proven \
             {proven_below_recycled_anchor:?}, survivors {survivors_below_recycled_anchor:?}; \
             stranger {} (start {stranger_start}): proven {proven:?}, survivors {survivors:?}",
                stranger.pid
            ));
            ensure!(
                log,
                proven_below_recycled_anchor == Some(0)
                    && survivors_below_recycled_anchor.is_empty(),
                "the children of a recycled anchor were admitted"
            );
            ensure!(log, proven == Some(1), "proved {proven:?}");
            ensure!(
                log,
                !survivors.contains(&stranger.pid),
                "a recycled PID was reported as a member"
            );
            Ok(())
        },
    );
}

/// A process whose threads come and go (a JVM, node, a Tokio runtime) stays
/// observable without a table listing: a thread that exits between the task
/// listing and its `children` file is skipped, not taken for a kernel without
/// children files. Exclusive: it churns this process's threads and reads the
/// process-wide listing counter.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial(process_state)]
fn remember_tree_observes_a_process_whose_threads_churn() {
    logged(
        "remember_tree_observes_a_process_whose_threads_churn",
        |log| {
            let mut child = std::process::Command::new("sleep")
                .arg("600")
                .spawn()
                .map_err(|e| e.to_string())?;
            let pid = i32::try_from(child.id()).map_err(|e| e.to_string())?;
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let churners: Vec<_> = (0..4)
                .map(|_| {
                    let stop = std::sync::Arc::clone(&stop);
                    std::thread::spawn(move || {
                        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                            // Threads that live long enough that dozens exist at
                            // any moment, and exit constantly.
                            let short: Vec<_> = (0..8)
                                .map(|_| {
                                    std::thread::spawn(|| {
                                        std::thread::sleep(Duration::from_micros(500));
                                    })
                                })
                                .collect();
                            for thread in short {
                                let _ = thread.join();
                            }
                        }
                    })
                })
                .collect();
            let me = own_pid();
            let result = (|| {
                let mut walker = Walker::with_capacity(64);
                let listings_before = process_table_listings();
                let (mut fell_back, mut missed, mut incomplete) = (0usize, 0usize, 0usize);
                for _ in 0..400 {
                    let mut guard = Guard::new(me, start_time(me).ok_or("no own start time")?)
                        .ok_or("no guard")?;
                    match walker.remember_tree(&mut guard) {
                        None => fell_back += 1,
                        Some(_) if !guard.survivors().contains(&pid) => missed += 1,
                        // A vanished thread is not a member whose children could
                        // not be read: the set stays complete.
                        Some(_) if !guard.members_complete() => incomplete += 1,
                        Some(_) => {}
                    }
                }
                let listings = process_table_listings() - listings_before;
                log.line(format!(
                    "400 observations: {fell_back} fell back to the table, {missed} missed the \
                 child {pid}, {incomplete} were incomplete, {listings} listings"
                ));
                ensure!(
                    log,
                    fell_back == 0,
                    "{fell_back} observations fell back to the table"
                );
                ensure!(log, missed == 0, "{missed} observations missed the child");
                ensure!(
                    log,
                    incomplete == 0,
                    "{incomplete} observations were incomplete"
                );
                ensure!(log, listings == 0, "{listings} table listings");
                Ok(())
            })();
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            for churner in churners {
                let _ = churner.join();
            }
            let _ = child.kill();
            let _ = child.wait();
            result
        },
    );
}

/// A process forked after the first observation is proven by the next one:
/// an observer that runs every tick keeps up with a growing tree.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(process_state)]
fn remember_tree_proves_a_child_forked_after_the_first_observation() {
    logged(
        "remember_tree_proves_a_child_forked_after_the_first_observation",
        |log| {
            let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
            let go = scratch.path().join("go");
            let marker = scratch.path().join("late");
            let script = format!(
                "while [ ! -e \"{}\" ]; do sleep 0.05; done; sleep 600 & echo $! > \"{}\"; wait",
                go.display(),
                marker.display()
            );
            let tree = Tree::spawn(&script)?;
            let mut guard = armed(&tree)?;
            let mut walker = Walker::with_capacity(64);
            let _ = walker.remember_tree(&mut guard);
            let before = guard.survivors();
            std::fs::write(&go, b"").map_err(|e| e.to_string())?;
            let late = read_pid(&marker)?;
            let _ = walker.remember_tree(&mut guard);
            let after = guard.survivors();
            log.line(format!(
                "before {before:?}; late {}; after {after:?}",
                late.pid
            ));
            clean_up(&late);
            ensure!(log, !before.contains(&late.pid), "proven before it existed");
            ensure!(
                log,
                after.contains(&late.pid),
                "the late child was not proven"
            );
            Ok(())
        },
    );
}
