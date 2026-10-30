// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A `/proc` of another PID namespace never lets the guard signal a process
//! it did not prove — re-review 2's E3, landed.
//!
//! `pidfd_open` and `kill` name processes in the caller's PID namespace, while
//! every proof of descent reads `/proc/<pid>`, which names processes in the
//! namespace of whoever mounted `/proc`. The test builds that situation for
//! real, entirely inside namespaces it creates (so a regression can only hit
//! processes it started):
//!
//! * an outer user + PID + mount namespace **O** with its own `/proc`
//!   (`unshare --user --map-root-user --pid --fork --mount-proc`), where a
//!   process at O-PID 6000 has a child at O-PID 5000 (`ns_last_pid` picks the
//!   numbers);
//! * an inner PID namespace **I** that keeps O's `/proc` (`unshare --pid
//!   --fork`, no `--mount-proc`), where an unrelated *anchor* gets I-PID 6000
//!   and an unrelated *victim* I-PID 5000.
//!
//! In I this very test (re-run with a role variable) arms a guard for the
//! anchor and walks its "tree": read through `/proc`, I-6000 looks like the
//! parent of 5000, so a guard that trusts `/proc` kills the victim (as E3a
//! showed). The guard must refuse to arm, the victim must live, and a launch
//! must fail with the typed containment error before anything runs.
//!
//! A second test (`a_hidepid_proc_makes_a_dead_tree_unprovable_…`, re-review
//! 4's RR4-1) builds a `/proc` mounted `hidepid` and proves the walk never
//! calls such a listing complete — so a kill is answered "unconfirmed" and a
//! retirement is never reported clean under it, even for a tree that did die.
//!
//! A third (`a_hidden_escapee_is_killed_…`, re-review 5's GAP RR5-2) makes a
//! tree member genuinely HIDDEN from the real reaper — a same-uid escapee that
//! made itself non-dumpable, under `hidepid`, with every capability dropped
//! (so neither the test nor the reaper holds `CAP_SYS_PTRACE`) — and proves
//! the reaper still kills it, through its own children once the kill orphans
//! it, while answering the kill "unconfirmed". A single-uid user namespace
//! is enough: `hidepid` hides whatever the viewer may not `ptrace`, and the
//! kernel denies that for a non-dumpable process to a viewer of its own uid
//! that lacks `CAP_SYS_PTRACE`.
//!
//! Each needs `unshare` (util-linux) and permission to create a user namespace
//! with its own PID namespace and `/proc` (root, or unprivileged user
//! namespaces); without them it fails — none skips. CI therefore
//! runs them where that is verified: the `sandbox-isolation` job, whose
//! prerequisite check runs `unshare -Urmn --pid --fork --mount-proc`
//! (`just test-plugin-host-namespaces`); the generic `--lib` shard and the
//! `test` job's package run filter it out, because their runners are not
//! known to allow user namespaces.

use std::ffi::CString;
use std::path::Path;
use std::time::{Duration, Instant};

use super::{child, planned};
use crate::process::walk::{self, Guard, Listing, Walker};
use crate::process::{ContainmentError, LaunchError, imp};
use crate::test_log::{UnitLog, ensure, logged};

const ROLE: &str = "AHPH_FOREIGN_PROC_ROLE";
const ANCHOR: &str = "AHPH_FOREIGN_PROC_ANCHOR";
const VICTIM: &str = "AHPH_FOREIGN_PROC_VICTIM";
const RESULT: &str = "AHPH_FOREIGN_PROC_RESULT";

/// Builds O and I (see the module docs) and runs `$1 --exact $2` in I.
const SCRIPT: &str = r#"
set -u
exe="$1"; name="$2"
# O: a process at O-PID 6000 whose child is O-PID 5000.
echo 5999 > /proc/sys/kernel/ns_last_pid || { echo "O: cannot set ns_last_pid"; exit 90; }
sh -c 'echo 4999 > /proc/sys/kernel/ns_last_pid; sleep 600 & wait' &
# Wait with shell builtins only: any fork here could take PID 5000 first.
tries=0
until [ -e /proc/5000/status ]; do
  tries=$((tries + 1)); [ "$tries" -gt 20000000 ] && { echo "O: no PID 5000"; exit 91; }
done
grep -qE '^PPid:[[:space:]]+6000$' /proc/5000/status || { echo "O: 5000 is not 6000's child"; exit 91; }
echo "O: $(ls /proc | grep -c '^[0-9]') processes; 5000's parent is 6000"
# I: a nested PID namespace that keeps O's /proc.
exec unshare --pid --fork -- sh -c '
  echo 5999 > /proc/sys/kernel/ns_last_pid || { echo "I: cannot set ns_last_pid"; exit 92; }
  sleep 600 & a=$!
  echo 4999 > /proc/sys/kernel/ns_last_pid
  sleep 600 & v=$!
  [ "$a" = 6000 ] && [ "$v" = 5000 ] || { echo "I: anchor $a, victim $v"; exit 93; }
  echo "I: getpid $$, /proc/self -> $(readlink /proc/self); anchor $a, victim $v"
  AHPH_FOREIGN_PROC_ROLE=inner AHPH_FOREIGN_PROC_ANCHOR=$a AHPH_FOREIGN_PROC_VICTIM=$v \
    "$1" --exact "$2" --nocapture --test-threads=1
  code=$?
  if kill -0 "$v" 2>/dev/null; then echo "I: victim-alive"; else echo "I: victim-dead"; fi
  kill -9 "$a" "$v" 2>/dev/null
  exit $code
' sh "$exe" "$name"
"#;

#[test]
fn a_guard_never_arms_against_another_namespace_s_proc() {
    let name = "a_guard_never_arms_against_another_namespace_s_proc";
    logged(name, |log| {
        if std::env::var(ROLE).as_deref() == Ok("inner") {
            inner(log)
        } else {
            outer(log, name)
        }
    });
}

/// In the test's own namespace: build O and I and judge what happened in I.
fn outer(log: &UnitLog, name: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let module = module_path!();
    let path = module.split_once("::").map_or(module, |(_, rest)| rest);
    let test = format!("{path}::{name}");
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let result = scratch.path().join("result");
    let output = scratch.path().join("output");
    let file = std::fs::File::create(&output).map_err(|e| e.to_string())?;
    let mut unshare = std::process::Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--pid",
            "--fork",
            "--mount-proc",
            "--kill-child",
            "--",
            "sh",
            "-c",
            SCRIPT,
            "sh",
        ])
        .arg(&exe)
        .arg(&test)
        .env(RESULT, &result)
        .env_remove(ROLE)
        .stdin(std::process::Stdio::null())
        .stdout(file.try_clone().map_err(|e| e.to_string())?)
        .stderr(file)
        .spawn()
        .map_err(|e| format!("unshare: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        if let Some(status) = unshare.try_wait().map_err(|e| e.to_string())? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            // Our own child; `--kill-child` takes O (and so I) with it.
            let _ = unshare.kill();
            let _ = unshare.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let text = std::fs::read_to_string(&output).unwrap_or_default();
    log.line(format!("namespaces: {status:?}\n{text}"));
    let verdict = std::fs::read_to_string(&result).unwrap_or_default();
    log.line(format!("inner verdict: {verdict}"));
    ensure!(
        log,
        status.is_some_and(|status| status.success()),
        "the inner run failed (see its output above)"
    );
    ensure!(
        log,
        text.contains("I: victim-alive"),
        "the victim in the inner namespace did not survive"
    );
    ensure!(
        log,
        verdict.contains("own=false") && verdict.contains("armed=false"),
        "the inner run did not report a refused guard: {verdict}"
    );
    Ok(())
}

/// In I: arm a guard for the anchor, walk its tree, try a launch; report.
fn inner(log: &UnitLog) -> Result<(), String> {
    let pid = |name: &str| -> Result<i32, String> {
        std::env::var(name)
            .map_err(|e| format!("{name}: {e}"))?
            .parse()
            .map_err(|e: std::num::ParseIntError| e.to_string())
    };
    let (anchor, victim) = (pid(ANCHOR)?, pid(VICTIM)?);
    // SAFETY: plain syscalls; the victim is pinned in *this* namespace.
    let (me, victim_fd) = unsafe {
        (
            libc::getpid(),
            libc::syscall(libc::SYS_pidfd_open, victim, 0) as libc::c_int,
        )
    };
    let link = std::fs::read_link("/proc/self").map_err(|e| e.to_string())?;
    let own = walk::proc_is_own();
    log.line(format!(
        "getpid {me}, /proc/self -> {}, proc_is_own {own}",
        link.display()
    ));
    ensure!(log, victim_fd >= 0, "pidfd_open(victim {victim}) failed");
    // What `/proc` says about "6000" belongs to O's 6000 (the parent of O's
    // 5000), not to the anchor here.
    let anchor_start = walk::start_time(anchor).unwrap_or(0);
    let mut guard = Guard::new(anchor, anchor_start);
    let armed = guard.is_some();
    let killed = guard
        .as_mut()
        .map_or(0, |guard| Walker::with_capacity(64 * 1024).kill_tree(guard));
    let (_dir, plan) = planned()?;
    let child = child(&plan)?;
    let staged = imp::stage(child).map_err(|e| format!("{e:?}"))?;
    let launched = imp::launch(child, staged, crate::test_reaper::options()?);
    let refused = matches!(
        launched,
        Err(LaunchError::Containment(ContainmentError::ForeignProc))
    );
    let launch = match &launched {
        Ok(_) => "launched".to_owned(),
        Err(error) => format!("{error:?}"),
    };
    let mut poll = libc::pollfd {
        fd: victim_fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd; a pidfd is readable once its process exits.
    let victim_exited = unsafe { libc::poll(&mut poll, 1, 1000) } > 0;
    // SAFETY: owned descriptor.
    unsafe { libc::close(victim_fd) };
    let verdict = format!(
        "own={own} armed={armed} killed={killed} victim_exited={victim_exited} launch={launch}"
    );
    log.line(&verdict);
    if let Some(result) = std::env::var_os(RESULT) {
        let _ = std::fs::write(Path::new(&result), &verdict);
    }
    drop(launched);
    ensure!(log, !own, "a foreign /proc was taken for this namespace's");
    ensure!(log, !armed, "the guard armed against a foreign /proc");
    ensure!(
        log,
        !victim_exited,
        "the guard killed a process it never proved"
    );
    ensure!(
        log,
        refused,
        "the launch was not refused as ForeignProc: {launch}"
    );
    Ok(())
}

const HIDEPID_ROLE: &str = "AHPH_HIDEPID_ROLE";

/// RR4-1: a `hidepid` `/proc` must never be called a complete listing, so a
/// dead-and-reaped tree is *not* provable dead through it (the reaper then
/// answers a kill "unconfirmed" and never reports a clean retirement), while
/// a dead tree stays provable through a plain `/proc`. The old code called a
/// `hidepid` listing complete, so it proved a tree dead it could not see and
/// acked the kill as proven.
///
/// The test runs entirely inside a user + PID + mount namespace it creates,
/// as a child subreaper, so a regression can only touch processes it started.
/// It spawns a root (`sleep`) with an orphaned `setsid()` escapee that
/// reparents to this process, kills them, and compares two `/proc` mounts:
///
/// * a plain `/proc`: the listing is [`Listing::Complete`] and the dead tree
///   is provable ([`Walker::verify_dead`]);
/// * a `/proc` remounted `hidepid=invisible`: the listing is
///   [`Listing::Partial`] and the same dead tree is *not* provable.
///
/// What this test covers is the *mount restriction* driving the listing
/// partial. Its escapee is NOT hidden: it is dumpable and this process holds
/// `CAP_SYS_PTRACE` in its namespace, so the walk itself sees and kills it.
/// A genuinely hidden escapee, killed only through the reaper's children, is
/// [`a_hidden_escapee_is_killed_through_the_reaper_s_children_and_the_kill_stays_unconfirmed`].
#[test]
fn a_hidepid_proc_makes_a_dead_tree_unprovable_and_orphaned_children_are_killed() {
    let name = "a_hidepid_proc_makes_a_dead_tree_unprovable_and_orphaned_children_are_killed";
    logged(name, |log| {
        if std::env::var(HIDEPID_ROLE).as_deref() == Ok("inner") {
            hidepid_inner(log)
        } else {
            run_in_own_namespace(log, name, &[(HIDEPID_ROLE, "inner")])
        }
    });
}

/// In the test's own namespace: run test `name` again, with `env` added (its
/// inner role), inside a fresh user + PID + mount namespace with its own
/// plain `/proc`, and require it to pass — as exactly one passed test, so a
/// stale `name` that selects nothing fails instead of passing vacuously.
fn run_in_own_namespace(log: &UnitLog, name: &str, env: &[(&str, &str)]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let module = module_path!();
    let path = module.split_once("::").map_or(module, |(_, rest)| rest);
    let test = format!("{path}::{name}");
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let output = scratch.path().join("output");
    let file = std::fs::File::create(&output).map_err(|e| e.to_string())?;
    // A shell stays PID 1 in the new namespace (and reaps it on exit via
    // `--kill-child`); the test binary runs as its child, so it is never PID
    // 1 (which the guard refuses to anchor at).
    //
    // The trailing `exit $?` is what makes that true. A shell given one
    // simple command execs it instead of forking, so the binary REPLACED the
    // shell and became PID 1 itself -- measured:
    //
    //   sh -c "sleep 4"           -> no child; that pid is `sleep`
    //   sh -c "sleep 4; exit $?"  -> a child; that pid is `/bin/sh`
    //
    // which is why the inner run reported `pid 1` and died on "the guard did
    // not arm" before it reached the `hidepid` remount it exists to cover.
    // Two commands defeat the optimisation; `exit $?` keeps the status.
    let mut unshare = std::process::Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--pid",
            "--fork",
            "--mount-proc",
            "--kill-child",
            "--",
            "sh",
            "-c",
            r#""$1" "$2" --exact --nocapture --test-threads=1; exit $?"#,
            "sh",
        ])
        .arg(&exe)
        .arg(&test)
        .envs(env.iter().copied())
        .stdin(std::process::Stdio::null())
        .stdout(file.try_clone().map_err(|e| e.to_string())?)
        .stderr(file)
        .spawn()
        .map_err(|e| format!("unshare: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        if let Some(status) = unshare.try_wait().map_err(|e| e.to_string())? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            // Our own child; `--kill-child` takes the namespace with it.
            let _ = unshare.kill();
            let _ = unshare.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let text = std::fs::read_to_string(&output).unwrap_or_default();
    log.line(format!("inner run: {status:?}\n{text}"));
    ensure!(
        log,
        status.is_some_and(|status| status.success()),
        "the inner run failed (see its output above)"
    );
    // libtest also exits successfully when `--exact` selects nothing (a test
    // renamed without updating `name`), so require that exactly this test ran
    // and passed.
    let judged = crate::test_log::exactly_one_passed(&text, &test);
    ensure!(
        log,
        judged.is_ok(),
        "the inner run did not run exactly `{test}` once: {judged:?}"
    );
    Ok(())
}

/// A tree of this process: a `sleep` root whose child `setsid()`s and is
/// orphaned at once (`( … & )`), so it reparents to this subreaper. Returns
/// the root handle and the escapee's PID (from its pid file).
fn tree_with_escapee(log: &UnitLog) -> Result<(std::process::Child, i32), String> {
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let pidfile = scratch.path().join("escapee.pid");
    // `( setsid sh -c '…' & )`: the subshell backgrounds a new-session child
    // and exits, orphaning it to the nearest subreaper (this process).
    let script = format!(
        "( setsid sh -c 'echo $$ > \"{}\"; exec sleep 600' & ); exec sleep 600",
        pidfile.display()
    );
    let root = std::process::Command::new("/bin/sh")
        .args(["-c", &script])
        .stdin(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let escapee = loop {
        if let Some(pid) = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok())
        {
            break pid;
        }
        if Instant::now() >= deadline {
            return Err("the escapee never wrote its pid".to_owned());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // Wait until it has reparented to us (its creator chain has exited).
    let me = unsafe { libc::getpid() };
    let deadline = Instant::now() + Duration::from_secs(20);
    while walk::read_stat(escapee).map(|stat| stat.ppid) != Some(me) {
        if Instant::now() >= deadline {
            log.line(format!(
                "escapee {escapee} ppid {:?}, expected {me}",
                walk::read_stat(escapee).map(|s| s.ppid)
            ));
            return Err("the escapee did not reparent to this subreaper".to_owned());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok((root, escapee))
}

/// Open a pidfd for `pid` in this namespace, pinning it against PID reuse.
fn pidfd_of(pid: i32) -> i32 {
    // SAFETY: plain syscall.
    unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) as libc::c_int }
}

/// Whether the process a pidfd pins is still running (a pidfd becomes
/// readable once its process exits).
fn pidfd_alive(fd: i32) -> bool {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    let ready = unsafe { libc::poll(&mut poll, 1, 0) };
    ready <= 0
}

/// Remount `/proc` with `hidepid=<mode>` (`invisible`, `ptraceable`; needs
/// `CAP_SYS_ADMIN` in this mount namespace, which the mapped root here holds).
fn remount_hidepid(mode: &str) -> Result<(), String> {
    let data = CString::new(format!("hidepid={mode}")).map_err(|e| e.to_string())?;
    // SAFETY: NUL-terminated literal strings and data buffer.
    let code = unsafe {
        libc::mount(
            c"none".as_ptr(),
            c"/proc".as_ptr(),
            std::ptr::null(),
            libc::MS_REMOUNT,
            data.as_ptr().cast(),
        )
    };
    if code == 0 {
        Ok(())
    } else {
        Err(format!(
            "remount hidepid: {}",
            std::io::Error::last_os_error()
        ))
    }
}

/// Kill the whole tree the way the reaper does — the walk, then the
/// subreaper's own children — and wait until both the root and the escapee
/// have exited.
fn kill_and_wait(
    guard: &mut Guard,
    walker: &mut Walker,
    root: &mut std::process::Child,
    escapee_fd: i32,
) {
    walker.kill_tree(guard);
    walker.kill_children(guard, libc::SIGKILL);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        walker.kill_children(guard, libc::SIGKILL);
        let _ = root.try_wait();
        // Reap any of our children that exited (the escapee becomes our
        // zombie once killed; reaping it lets `verify_dead` see it gone).
        loop {
            // SAFETY: plain syscall reaping this process's own children.
            let reaped = unsafe {
                let mut status = 0;
                libc::waitpid(-1, &mut status, libc::WNOHANG)
            };
            if reaped <= 0 {
                break;
            }
        }
        if !pidfd_alive(escapee_fd) && root.try_wait().ok().flatten().is_some() {
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Inside the namespace: compare a plain and a `hidepid` `/proc`.
fn hidepid_inner(log: &UnitLog) -> Result<(), String> {
    // SAFETY: plain syscall, process-wide in this namespace-isolated process.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
    let me = unsafe { libc::getpid() };
    let me_start = walk::start_time(me).ok_or("no start time for this process")?;
    log.line(format!(
        "inner: pid {me}, /proc options {:?}",
        std::fs::read_to_string("/proc/self/mountinfo")
            .ok()
            .and_then(|t| t.lines().find(|l| l.contains(" /proc ")).map(str::to_owned))
    ));

    // Plain /proc: a dead tree is provable, and the listing is complete.
    ensure!(
        log,
        !walk::proc_restricted(),
        "plain /proc already looks restricted"
    );
    let (mut root, escapee) = tree_with_escapee(log)?;
    let escapee_fd = pidfd_of(escapee);
    ensure!(log, escapee_fd >= 0, "pidfd_open(escapee {escapee}) failed");
    let mut guard = Guard::new(me, me_start).ok_or("the guard did not arm")?;
    let mut walker = Walker::with_capacity(64 * 1024);
    kill_and_wait(&mut guard, &mut walker, &mut root, escapee_fd);
    let plain_listing = walker.listing();
    let plain_proven = walker.verify_dead(&guard);
    let plain_escapee_alive = pidfd_alive(escapee_fd);
    // SAFETY: owned descriptor.
    unsafe { libc::close(escapee_fd) };
    log.line(format!(
        "plain: listing {plain_listing:?}, proven dead {plain_proven}, escapee alive {plain_escapee_alive}"
    ));
    ensure!(
        log,
        !plain_escapee_alive,
        "the escapee survived on plain /proc"
    );
    ensure!(
        log,
        plain_listing == Listing::Complete,
        "a plain /proc listing was not complete: {plain_listing:?}"
    );
    ensure!(
        log,
        plain_proven,
        "a dead, reaped tree was not provable dead on plain /proc"
    );

    // hidepid /proc: the same dead tree is not provable, the listing is
    // partial, yet the escapee is killed through the children path.
    remount_hidepid("invisible")?;
    ensure!(
        log,
        walk::proc_restricted(),
        "a hidepid /proc was not recognised as restricted"
    );
    let (mut root, escapee) = tree_with_escapee(log)?;
    let escapee_fd = pidfd_of(escapee);
    ensure!(log, escapee_fd >= 0, "pidfd_open(escapee {escapee}) failed");
    let mut guard = Guard::new(me, me_start).ok_or("the guard did not arm under hidepid")?;
    kill_and_wait(&mut guard, &mut walker, &mut root, escapee_fd);
    let hidepid_listing = walker.listing();
    let hidepid_proven = walker.verify_dead(&guard);
    let hidepid_escapee_alive = pidfd_alive(escapee_fd);
    // SAFETY: owned descriptor.
    unsafe { libc::close(escapee_fd) };
    log.line(format!(
        "hidepid: listing {hidepid_listing:?}, proven dead {hidepid_proven}, escapee alive {hidepid_escapee_alive}"
    ));
    ensure!(
        log,
        !hidepid_escapee_alive,
        "the orphaned escapee survived under hidepid"
    );
    ensure!(
        log,
        hidepid_listing == Listing::Partial,
        "a hidepid /proc listing was called {hidepid_listing:?}, not partial"
    );
    ensure!(
        log,
        !hidepid_proven,
        "a tree was proven dead through a hidepid /proc (the over-claim RR4-1)"
    );
    Ok(())
}

const HIDDEN_ROLE: &str = "AHPH_HIDDEN_ESCAPEE_ROLE";

/// GAP RR5-2: a tree member that `/proc` genuinely HIDES from the reaper is
/// still killed — through the reaper's own children, once the kill orphans it
/// to the subreaper — and the kill is answered "unconfirmed", never "proven
/// dead", while the retirement is reported clean only by the subreaper's
/// "no child left" proof.
///
/// Inside a fresh user + PID + mount namespace (so a regression can only touch
/// processes it started), this process remounts the namespace's `/proc`
/// `hidepid=ptraceable` — the mode that applies the `ptrace` check to every
/// viewer: `noaccess` and `invisible` exempt members of the mount's `gid=`
/// group (by default gid 0), which a namespace root mapped to the host's
/// gid 0 is, as when the suite runs as root — then drops every
/// capability — its bounding set too, so the reaper it starts (the namespace's
/// root uid, executing) holds none either; neither may `ptrace` anything. The
/// real reaper (this binary) starts a root, `sh`, whose child is the escapee:
/// this binary as [`crate::test_reaper::NODUMP_ARGUMENT`], which `setsid()`s
/// (out of the root's process group) and makes itself non-dumpable, so
/// `hidepid` hides it from every viewer without `CAP_SYS_PTRACE`, of its own
/// uid too. Neither the walk nor the group kill nor the remembered members can
/// reach it; only `Walker::kill_children` / `Guard::signal_child` can, after
/// the walk killed the root and the escapee became the reaper's child. Any
/// of them disabled leaves the escapee alive after the kill's answer, which
/// fails the test within seconds.
#[test]
fn a_hidden_escapee_is_killed_through_the_reaper_s_children_and_the_kill_stays_unconfirmed() {
    let name =
        "a_hidden_escapee_is_killed_through_the_reaper_s_children_and_the_kill_stays_unconfirmed";
    logged(name, |log| {
        if std::env::var(HIDDEN_ROLE).as_deref() == Ok("inner") {
            hidden_inner(log)
        } else {
            run_in_own_namespace(log, name, &[(HIDDEN_ROLE, "inner")])
        }
    });
}

/// The capability sets of this thread (`CapEff`, `CapPrm`, `CapBnd`) or of
/// process `pid`, from its `/proc` status.
fn capabilities(path: &str) -> Result<(u64, u64, u64), String> {
    let status = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let field = |name: &str| -> Result<u64, String> {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|value| u64::from_str_radix(value.trim(), 16).ok())
            .ok_or_else(|| format!("{path}: no {name}"))
    };
    Ok((field("CapEff:")?, field("CapPrm:")?, field("CapBnd:")?))
}

/// Drop every capability of this thread: the bounding set first (which needs
/// `CAP_SETPCAP`, still held then), so a program it starts executes with none
/// although its uid is the namespace's root, then the effective, permitted
/// and inheritable sets (the ambient set follows the last two).
fn drop_capabilities() -> Result<(), String> {
    for capability in 0..64 {
        // SAFETY: plain prctl on this thread.
        if unsafe { libc::prctl(libc::PR_CAPBSET_DROP, capability, 0, 0, 0) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINVAL) {
                // Past the kernel's last capability.
                break;
            }
            return Err(format!("PR_CAPBSET_DROP {capability}: {error}"));
        }
    }
    /// `struct __user_cap_header_struct` (`<linux/capability.h>`).
    #[repr(C)]
    struct Header {
        version: u32,
        pid: libc::c_int,
    }
    /// `struct __user_cap_data_struct`.
    #[repr(C)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    // `_LINUX_CAPABILITY_VERSION_3`: two data structs (64 capabilities).
    let mut header = Header {
        version: 0x2008_0522,
        pid: 0,
    };
    let empty = || Data {
        effective: 0,
        permitted: 0,
        inheritable: 0,
    };
    let data = [empty(), empty()];
    // SAFETY: a valid header and two data structs, as version 3 requires.
    let code =
        unsafe { libc::syscall(libc::SYS_capset, &mut header as *mut Header, data.as_ptr()) };
    if code != 0 {
        return Err(format!("capset: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

/// Whether the process a pidfd pins exits within `within`.
fn pidfd_exits_within(fd: i32, within: Duration) -> bool {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let millis = libc::c_int::try_from(within.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: one valid pollfd; a pidfd is readable once its process exits.
    unsafe { libc::poll(&mut poll, 1, millis) > 0 }
}

/// Inside the namespace: hide an escapee from the real reaper and kill the
/// tree through it (see the test's docs).
fn hidden_inner(log: &UnitLog) -> Result<(), String> {
    use std::collections::BTreeMap;
    use std::os::fd::AsRawFd;

    use crate::process::ReaperExecutable;
    use crate::process::reaper::{
        Event, Exec, FileIdentity, KillAck, Reaper, ReaperProgram, Spawn, Started, pipe,
    };

    let mode = "ptraceable";
    remount_hidepid(mode)?;
    ensure!(
        log,
        walk::proc_restricted(),
        "a hidepid={mode} /proc was not recognised as restricted"
    );
    drop_capabilities()?;
    let own = capabilities("/proc/thread-self/status")?;
    log.line(format!("this thread: CapEff/CapPrm/CapBnd {own:x?}"));
    ensure!(
        log,
        own == (0, 0, 0),
        "this thread kept capabilities: {own:x?}"
    );

    // The root: `sh`, whose background child is the escapee.
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let pidfile = scratch.path().join("escapee.pid");
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let script = format!(
        "\"$0\" {} \"$1\" & exec sleep 600",
        crate::test_reaper::NODUMP_ARGUMENT
    );
    let shell = Path::new("/bin/sh");
    let image = std::fs::File::open(shell).map_err(|e| e.to_string())?;
    let identity = FileIdentity::of_fd(image.as_raw_fd()).ok_or("fstat failed")?;
    let args = [
        "-c".to_owned(),
        script,
        exe.display().to_string(),
        pidfile.display().to_string(),
    ];
    let env = BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]);
    let exec = Exec::new(
        image.as_raw_fd(),
        identity,
        false,
        shell,
        &args,
        &env,
        Path::new("/"),
        None,
    )
    .map_err(|e| e.to_string())?;
    let (stdin_read, stdin_write) = pipe().map_err(|e| e.to_string())?;
    let (stdout_read, stdout_write) = pipe().map_err(|e| e.to_string())?;
    let (stderr_read, stderr_write) = pipe().map_err(|e| e.to_string())?;
    let program =
        ReaperProgram::resolve(&ReaperExecutable::Path(exe.clone())).map_err(|e| e.to_string())?;
    let (reaper, started) = Reaper::spawn(&Spawn {
        exec: &exec,
        child_stdio: [
            stdin_read.as_raw_fd(),
            stdout_write.as_raw_fd(),
            stderr_write.as_raw_fd(),
        ],
        owner_stdio: [
            stdin_write.as_raw_fd(),
            stdout_read.as_raw_fd(),
            stderr_read.as_raw_fd(),
        ],
        cgroup: None,
        program: &program,
    })
    .map_err(|e| format!("{e:?}"))?;
    drop((stdin_read, stdout_write, stderr_write));
    log.line(format!("reaper {}: {started:?}", reaper.pid()));
    let Started::Running { root, subreaper } = started else {
        return Err(format!("the root did not start: {started:?}"));
    };
    ensure!(log, subreaper, "the reaper is not a child subreaper");
    let reaper_caps = capabilities(&format!("/proc/{}/status", reaper.pid()))?;
    log.line(format!("reaper: CapEff/CapPrm/CapBnd {reaper_caps:x?}"));
    ensure!(
        log,
        reaper_caps == (0, 0, 0),
        "the reaper holds capabilities, so it may see the escapee: {reaper_caps:x?}"
    );

    // The escapee reports only once it is non-dumpable and in its own session.
    let deadline = Instant::now() + Duration::from_secs(30);
    let escapee = loop {
        if let Some(pid) = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok())
        {
            break pid;
        }
        if Instant::now() >= deadline {
            return Err("the escapee never wrote its pid".to_owned());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let escapee_fd = pidfd_of(escapee);
    ensure!(log, escapee_fd >= 0, "pidfd_open(escapee {escapee}) failed");
    // Unreadable: not listed (`Gone`), or — when a lookup of its `/proc`
    // directory is still cached from before it hid — refused (`Hidden`).
    let probed = walk::probe(escapee);
    let hidden = matches!(probed, walk::Probe::Gone | walk::Probe::Hidden);
    let running = !pidfd_exits_within(escapee_fd, Duration::ZERO);
    log.line(format!(
        "root {root}, escapee {escapee}: probe {probed:?}, running {running}"
    ));
    let mut outcome = Vec::new();
    if hidden && running {
        let ack = reaper.kill();
        let dead_after_ack = pidfd_exits_within(escapee_fd, Duration::from_secs(5));
        log.line(format!(
            "kill answered {ack:?}; escapee dead after it: {dead_after_ack}"
        ));
        reaper.retire();
        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            match reaper.next_event() {
                Some(event) => {
                    let done = matches!(event, Event::Retired(..) | Event::Closed);
                    events.push(event);
                    if done {
                        break;
                    }
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let dead_after_retire = pidfd_exits_within(escapee_fd, Duration::ZERO);
        log.line(format!(
            "retirement events {events:?}; escapee dead after it: {dead_after_retire}"
        ));
        outcome.push((ack, dead_after_ack, events, dead_after_retire));
    } else {
        reaper.retire();
    }
    if !pidfd_exits_within(escapee_fd, Duration::ZERO) {
        // Clean-up of this test's own escapee, pinned by its pidfd.
        // SAFETY: a valid pidfd; plain syscall.
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                escapee_fd,
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
    }
    // SAFETY: owned descriptor.
    unsafe { libc::close(escapee_fd) };
    let deadline = Instant::now() + Duration::from_secs(30);
    while !reaper.try_reap() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    drop((stdin_write, stdout_read, stderr_read));

    ensure!(log, running, "the escapee was not running before the kill");
    ensure!(
        log,
        hidden,
        "the escapee was not hidden from a viewer without CAP_SYS_PTRACE: probe {probed:?}"
    );
    let Some((ack, dead_after_ack, events, dead_after_retire)) = outcome.pop() else {
        return Err("the tree was not killed".to_owned());
    };
    ensure!(
        log,
        dead_after_ack,
        "the hidden escapee survived the kill (the reaper's children path did not reach it)"
    );
    ensure!(
        log,
        ack == KillAck::Unconfirmed,
        "a kill was answered {ack:?} behind a hidepid={mode} /proc"
    );
    ensure!(
        log,
        events.iter().any(|event| matches!(event, Event::Retired(true, _))),
        "the retirement was not reported clean once no child was left: {events:?}"
    );
    ensure!(
        log,
        dead_after_retire,
        "the hidden escapee survived the retirement"
    );
    Ok(())
}
