// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reaper acts only when asked or when its control socket closes, kills
//! everything below it (on Linux including adopted escapees), reports what it
//! did, never executes a file that changed after verification, keeps none of
//! the owner's memory, and takes the root with it when it dies.
//!
//! A `/bin/sh` script stands in for the plugin root; this unit-test binary
//! serves as the reaper executable (see `crate::test_reaper`). A live owner's
//! reaper must leave the tree alone, and closing the socket (owner
//! retirement, owner death, or dropping the handle) must kill it.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::time::{Duration, Instant};

use super::super::walk::{self, Guard, Walker};
use super::super::{LaunchError, imp};
// `SETTLE` is unconditional in `serve`, and the acknowledgement bound below
// uses it on every platform; only `cgroup_target_permitted` is Linux-only, so
// import them separately rather than gating both.
use super::serve::SETTLE;
#[cfg(target_os = "linux")]
use super::serve::cgroup_target_permitted;
use super::*;
use crate::test_log::{UnitLog, ensure, logged};

/// Pipes for the child's stdio: (child ends, owner ends).
fn stdio() -> Result<([OwnedFd; 3], [OwnedFd; 3]), String> {
    let (stdin_read, stdin_write) = pipe().map_err(|e| e.to_string())?;
    let (stdout_read, stdout_write) = pipe().map_err(|e| e.to_string())?;
    let (stderr_read, stderr_write) = pipe().map_err(|e| e.to_string())?;
    Ok((
        [stdin_read, stdout_write, stderr_write],
        [stdin_write, stdout_read, stderr_read],
    ))
}

/// An `Exec` of `program` (opened and identified now) with `args`.
fn exec_of(program: &Path, args: &[&str]) -> Result<(File, Exec), String> {
    let image = File::open(program).map_err(|e| e.to_string())?;
    let identity = FileIdentity::of_fd(image.as_raw_fd()).ok_or("fstat failed")?;
    let head = std::fs::read(program).map_err(|e| e.to_string())?;
    // Resolve fixture tools from the development environment. Nix hosts need
    // not provide sleep (or other coreutils) under /usr/bin or /bin.
    let env = BTreeMap::from([(
        "PATH".to_owned(),
        std::env::var("PATH").map_err(|error| error.to_string())?,
    )]);
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let exec = Exec::new(
        image.as_raw_fd(),
        identity,
        head.starts_with(b"#!"),
        program,
        &args,
        &env,
        Path::new("/"),
        None,
    )
    .map_err(|e| e.to_string())?;
    Ok((image, exec))
}

/// This unit-test binary as the reaper program.
fn reaper_program() -> Result<ReaperProgram, String> {
    let path = crate::test_reaper::reaper_executable()?;
    ReaperProgram::resolve(&ReaperExecutable::Path(path)).map_err(|e| e.to_string())
}

/// Spawn a reaper for `exec` with `program`; the stdio ends stay open until
/// the result drops.
fn spawn_with(
    exec: &Exec,
    program: &ReaperProgram,
) -> Result<(Reaper, Started, [OwnedFd; 3]), String> {
    let (child, owner) = stdio()?;
    let raw = |ends: &[OwnedFd; 3]| ends.each_ref().map(AsRawFd::as_raw_fd);
    let (reaper, started) = Reaper::spawn(&Spawn {
        exec,
        child_stdio: raw(&child),
        owner_stdio: raw(&owner),
        #[cfg(target_os = "linux")]
        cgroup: None,
        program,
    })
    .map_err(|e| format!("{e:?}"))?;
    drop(child);
    Ok((reaper, started, owner))
}

/// Spawn a reaper (this unit-test binary) for `exec`.
fn spawn(exec: &Exec) -> Result<(Reaper, Started, [OwnedFd; 3]), String> {
    spawn_with(exec, &reaper_program()?)
}

/// Whether this host's `/proc` lets the walk prove a tree dead.
///
/// specs/Plugin-Framework.md makes a `hidepid` `/proc` decisive: the listing
/// is always partial, "and a partial walk proves nothing, so ... behind a
/// restricted `/proc`, a kill is never confirmed and a retirement is reported
/// clean only by the subreaper's 'no child left' proof". The Linux CI runners
/// mount `/proc` with `hidepid=invisible`, so the confirmed answers below are
/// unreachable there and the degraded ones are the contract. Assert whichever
/// the host can give, the way the containment tests branch on
/// `TreeContainment` rather than assuming one platform.
fn provable() -> bool {
    #[cfg(target_os = "linux")]
    {
        !walk::proc_restricted()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

fn same_alive(pid: i32, start: u64) -> bool {
    walk::read_stat(pid).is_some_and(|stat| stat.start == start && !stat.zombie)
}

fn wait_until(
    what: &str,
    log: &UnitLog,
    mut condition: impl FnMut() -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if condition() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    log.line(format!("timed out: {what}"));
    Err(format!("timed out: {what}"))
}

/// The reaper's live descendants, waiting until there are `count`.
fn descendants(
    reaper: libc::pid_t,
    count: usize,
    log: &UnitLog,
) -> Result<Vec<(i32, u64)>, String> {
    let mut walker = Walker::with_capacity(64 * 1024);
    let mut found = Vec::new();
    wait_until(&format!("{count} descendants of {reaper}"), log, || {
        found = walker
            .descendants(reaper)
            .iter()
            .filter_map(|entry| walk::start_time(entry.pid()).map(|start| (entry.pid(), start)))
            .collect();
        found.len() == count
    })?;
    log.line(format!("descendants of {reaper}: {found:?}"));
    Ok(found)
}

/// Collect events until `stop` matches one (or the deadline passes).
fn events_until(reaper: &Reaper, log: &UnitLog, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        while let Some(event) = reaper.next_event() {
            log.line(format!("event: {event:?}"));
            let done = stop(&event) || event == Event::Closed;
            seen.push(event);
            if done {
                return seen;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    seen
}

/// Whether `pid` is no longer a child of this process (it was reaped).
fn reaped(pid: libc::pid_t) -> bool {
    let mut status = 0;
    // SAFETY: plain syscall; WNOHANG never blocks.
    let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
    result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
}

/// Reap the reaper through its handle, and prove the process is gone.
fn reap(reaper: &Reaper, log: &UnitLog) -> Result<(), String> {
    wait_until("the reaper was reaped", log, || reaper.try_reap())?;
    let gone = reaped(reaper.pid());
    ensure!(
        log,
        gone,
        "try_reap reported a reaper that is still a child"
    );
    // Asking again (the observer may) still reports it reaped.
    ensure!(log, reaper.try_reap(), "a reaped reaper reads as running");
    Ok(())
}

/// The `disarm` analog: while the owner lives and asks for nothing, the
/// reaper never signals its tree; retiring it then kills the tree and is
/// confirmed.
#[test]
fn a_live_owner_s_reaper_leaves_its_tree_alone_until_retired() {
    logged(
        "a_live_owner_s_reaper_leaves_its_tree_alone_until_retired",
        |log| {
            let (_image, exec) = exec_of(Path::new("/bin/sh"), &["-c", "sleep 600 & wait"])?;
            let (reaper, started, _owner) = spawn(&exec)?;
            log.line(format!("started: {started:?}"));
            ensure!(
                log,
                matches!(started, Started::Running { .. }),
                "{started:?}"
            );
            let tree = descendants(reaper.pid(), 2, log)?;
            std::thread::sleep(Duration::from_secs(2));
            let untouched = tree.iter().all(|(pid, start)| same_alive(*pid, *start));
            let quiet = reaper.next_event();
            log.line(format!(
                "after 2 s: tree alive {untouched}, event {quiet:?}"
            ));
            ensure!(log, untouched, "the reaper signalled a live owner's tree");
            ensure!(log, quiet.is_none(), "unexpected event {quiet:?}");
            reaper.retire();
            let events = events_until(&reaper, log, |event| matches!(event, Event::Retired(..)));
            ensure!(
                log,
                events
                    .iter()
                    .any(|event| matches!(event, Event::Retired(true, reaped) if *reaped >= 1)),
                "retirement not confirmed: {events:?}"
            );
            if cfg!(target_os = "linux") {
                // Confirmed retirement means reaped: as a child subreaper the
                // reaper inherited every descendant and reaped it before it
                // reported, so not even a zombie is left.
                let leftover: Vec<i32> = tree
                    .iter()
                    .filter(|(pid, start)| {
                        walk::read_stat(*pid).is_some_and(|stat| stat.start == *start)
                    })
                    .map(|(pid, _)| *pid)
                    .collect();
                ensure!(
                    log,
                    leftover.is_empty(),
                    "retirement reported before {leftover:?} were reaped"
                );
            }
            let dead = wait_until("the tree died", log, || {
                tree.iter().all(|(pid, start)| !same_alive(*pid, *start))
            })
            .is_ok();
            ensure!(log, dead, "the tree survived retirement");
            reap(&reaper, log)
        },
    );
}

/// `kill` kills the whole tree and confirms it only once it is proven dead
/// (the tree is checked right after the answer, without waiting), the root's
/// exit is reported with its signal, and the reaper itself keeps running
/// until retired.
#[test]
fn kill_is_acknowledged_kills_the_tree_and_reports_the_root_exit() {
    logged(
        "kill_is_acknowledged_kills_the_tree_and_reports_the_root_exit",
        |log| {
            let (_image, exec) = exec_of(Path::new("/bin/sh"), &["-c", "sleep 600 & wait"])?;
            let (reaper, started, _owner) = spawn(&exec)?;
            ensure!(
                log,
                matches!(started, Started::Running { .. }),
                "{started:?}"
            );
            let tree = descendants(reaper.pid(), 2, log)?;
            // A running reaper is never reported reaped, whatever errno a
            // previous call left behind (here ECHILD).
            let _ = reaped(i32::MAX);
            let running = reaper.try_reap();
            ensure!(log, !running, "a running reaper read as reaped");
            let remembered = reaper.remember();
            let killing = Instant::now();
            let ack = reaper.kill();
            let took = killing.elapsed();
            let killed = ack == KillAck::Confirmed;
            // The acknowledgement means the tree is dead already: no wait.
            let dead = tree.iter().all(|(pid, start)| !same_alive(*pid, *start));
            let events = events_until(&reaper, log, |event| matches!(event, Event::RootExited(_)));
            let reaper_start = walk::start_time(reaper.pid()).ok_or("reaper gone")?;
            let reaper_alive = same_alive(reaper.pid(), reaper_start);
            log.line(format!(
                "remember {remembered}, kill {ack:?}; tree dead {dead}; reaper alive {reaper_alive}"
            ));
            ensure!(
                log,
                remembered && killed == provable(),
                "commands not confirmed (a provable /proc: {})",
                provable()
            );
            // A killed process that is still an unreaped zombie of the reaper
            // (the root) has exited: the acknowledgement does not wait out
            // the reaper's 2 s settle bound for it. (Generous for a loaded
            // machine: `sh` and `sleep` exit within milliseconds.)
            //
            // That shortcut is the provable host's. Behind a restricted
            // `/proc` there is none: `kill_and_confirm` loops until its
            // deadline because `verify_dead` can never succeed there --
            // "the walk's listing is never complete, so the answer is always
            // 'unconfirmed', even when every member is in fact killed" -- so
            // the acknowledgement necessarily costs the whole settle bound.
            // Measured on the Linux runners at 2.004 s against a 1.5 s bound.
            // Budget that case from SETTLE itself rather than dropping the
            // assertion, so a reaper that hangs, or that settles more than
            // once, still fails here.
            let bound = if provable() {
                Duration::from_millis(1500)
            } else {
                SETTLE + Duration::from_millis(1500)
            };
            log.line(format!("kill acknowledged after {took:?}"));
            ensure!(
                log,
                took < bound,
                "the acknowledgement waited {took:?} (bound {bound:?}) for already exited processes"
            );
            ensure!(
                log,
                events.contains(&Event::RootExited(ExitStatusInfo {
                    code: None,
                    signal: Some(libc::SIGKILL),
                })),
                "root exit not reported as SIGKILL: {events:?}"
            );
            ensure!(log, dead, "a process of the tree survived the kill");
            ensure!(log, reaper_alive, "the reaper exited before it was retired");
            reaper.retire();
            let after = events_until(&reaper, log, |event| matches!(event, Event::Retired(..)));
            ensure!(
                log,
                after
                    .iter()
                    .any(|event| matches!(event, Event::Retired(true, reaped) if *reaped >= 1)),
                "retirement not confirmed: {after:?}"
            );
            let after_retirement = reaper.kill();
            ensure!(
                log,
                after_retirement == KillAck::NoAnswer,
                "a retired reaper answered a command: {after_retirement:?}"
            );
            reap(&reaper, log)
        },
    );
}

/// The owner-death / `Drop` analog: dropping the owner's handle closes the
/// control socket, and the reaper kills the tree — on Linux including a
/// double-forked `setsid()` escapee, which the child subreaper adopted.
#[test]
fn dropping_the_handle_kills_the_tree_including_an_adopted_escapee() {
    logged(
        "dropping_the_handle_kills_the_tree_including_an_adopted_escapee",
        |log| {
            let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
            let marker = scratch.path().join("escapee");
            // A new session is what makes this escapee an escapee: it leaves
            // the root's process group as well as losing its parent, which is
            // the case no macOS containment reaches (the spec's documented
            // gap) and that a Linux subreaper does. `setsid(1)` would say
            // this, but it is a util-linux tool with no macOS equivalent, so
            // it cannot be pinned for both platforms; Python is already a
            // pinned dev-shell dependency and `os.setsid` is the same call.
            // It writes its PID after the call and then `exec`s, so the
            // marker names the process that survives.
            let python = crate::test_tools::tool("python3")?;
            let script = format!(
                "({} -c 'import os; os.setsid(); \
                 open(\"{}\", \"w\").write(str(os.getpid())); \
                 os.execvp(\"sleep\", [\"sleep\", \"600\"])' &) ; sleep 600 & wait",
                python.display(),
                marker.display()
            );
            let (_image, exec) = exec_of(Path::new("/bin/sh"), &["-c", &script])?;
            let (reaper, started, _owner) = spawn(&exec)?;
            log.line(format!("started: {started:?}"));
            let subreaper = matches!(
                started,
                Started::Running {
                    subreaper: true,
                    ..
                }
            );
            ensure!(
                log,
                matches!(started, Started::Running { .. }),
                "{started:?}"
            );
            let reaper_pid = reaper.pid();
            let mut escapee = None;
            // Until the intermediate subshell has exited and the escapee was
            // reparented (to the reaper on Linux, to launchd on macOS).
            wait_until("escapee reparented", log, || {
                escapee = std::fs::read_to_string(&marker)
                    .ok()
                    .and_then(|text| text.trim().parse::<i32>().ok())
                    .and_then(|pid| walk::read_stat(pid).map(|stat| (pid, stat)));
                escapee.is_some_and(|(_, stat)| stat.ppid == reaper_pid || stat.ppid == 1)
            })?;
            let (escapee_pid, escapee_stat) = escapee.ok_or("no escapee")?;
            log.line(format!(
                "escapee {escapee_pid} parent {} (reaper {reaper_pid}, subreaper {subreaper})",
                escapee_stat.ppid
            ));
            if cfg!(target_os = "linux") {
                ensure!(log, subreaper, "PR_SET_CHILD_SUBREAPER was not set");
                ensure!(
                    log,
                    escapee_stat.ppid == reaper_pid,
                    "the escapee was not adopted by the reaper"
                );
            }
            drop(reaper);
            let gone = wait_until("escapee dead", log, || {
                !same_alive(escapee_pid, escapee_stat.start)
            });
            if cfg!(target_os = "linux") {
                gone?;
            } else {
                // macOS: no subreaper; the escapee is reparented to launchd
                // and survives (documented). End it.
                if same_alive(escapee_pid, escapee_stat.start) {
                    // SAFETY: plain syscall; identity re-checked just above.
                    unsafe { libc::kill(escapee_pid, libc::SIGKILL) };
                }
            }
            wait_until("reaper exited", log, || {
                let mut status = 0;
                // SAFETY: our own child.
                let reaped = unsafe { libc::waitpid(reaper_pid, &mut status, libc::WNOHANG) };
                reaped == reaper_pid
            })
        },
    );
}

/// A start-up failure (here: a script whose interpreter does not exist) is
/// reported with its errno and the reaper exits by itself.
#[test]
fn a_failed_exec_is_reported_and_the_reaper_exits() {
    logged("a_failed_exec_is_reported_and_the_reaper_exits", |log| {
        let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
        let script = scratch.path().join("bogus");
        std::fs::write(&script, b"#!/nonexistent/ah-plugin-host-test-interpreter\n")
            .map_err(|e| e.to_string())?;
        set_mode(&script, 0o755)?;
        let (_image, exec) = exec_of(&script, &[])?;
        let (reaper, started, _owner) = spawn(&exec)?;
        log.line(format!("started: {started:?}"));
        let enoent = matches!(&started, Started::Failed(error) if error.raw_os_error() == Some(libc::ENOENT));
        let pid = reaper.pid();
        let abandoning = Instant::now();
        reaper.abandon();
        let took = abandoning.elapsed();
        log.line(format!("abandon took {took:?}"));
        ensure!(log, enoent, "expected ENOENT, got {started:?}");
        ensure!(
            log,
            took < COMMAND_TIMEOUT / 2,
            "abandon waited {took:?} for a reaper that had already exited"
        );
        ensure!(log, reaped(pid), "abandon left the reaper unreaped");
        Ok(())
    });
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|e| e.to_string())
}

/// An executable modified in place, or replaced at its path, after it was
/// verified is never executed: the root reports `Changed` instead (the
/// script would otherwise create a marker file).
#[test]
fn an_executable_changed_after_verification_is_never_executed() {
    logged(
        "an_executable_changed_after_verification_is_never_executed",
        |log| {
            let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
            let marker = scratch.path().join("ran");
            let body = format!("#!/bin/sh\necho ran > '{}'\n", marker.display());
            for how in ["in place", "replaced"] {
                let script = scratch.path().join(format!("plugin-{}", how.replace(' ', "-")));
                std::fs::write(&script, &body).map_err(|e| e.to_string())?;
                set_mode(&script, 0o755)?;
                let (_image, exec) = exec_of(&script, &[])?;
                // Past any timestamp granularity, so the change is visible.
                std::thread::sleep(Duration::from_millis(50));
                if how == "in place" {
                    use std::io::Write;
                    let mut file = std::fs::OpenOptions::new()
                        .append(true)
                        .open(&script)
                        .map_err(|e| e.to_string())?;
                    file.write_all(b"echo injected\n").map_err(|e| e.to_string())?;
                } else {
                    let swapped = script.with_extension("swap");
                    std::fs::write(&swapped, &body).map_err(|e| e.to_string())?;
                    set_mode(&swapped, 0o755)?;
                    std::fs::rename(&swapped, &script).map_err(|e| e.to_string())?;
                }
                let (reaper, started, _owner) = spawn(&exec)?;
                log.line(format!("{how}: {started:?}"));
                let changed = matches!(started, Started::Changed);
                let pid = reaper.pid();
                reaper.abandon();
                ensure!(log, reaped(pid), "{how}: abandon left the reaper unreaped");
                ensure!(log, changed, "{how}: expected Changed, got {started:?}");
                ensure!(log, !marker.exists(), "{how}: the changed script ran");
            }
            Ok(())
        },
    );
}

/// The cgroup guard: only an `ah-plugin-host.*` cgroup directly below the
/// reaper's own may be killed — never its own cgroup or an ancestor.
#[cfg(target_os = "linux")]
#[test]
fn only_a_plugin_cgroup_directly_below_the_owner_s_may_be_killed() {
    logged(
        "only_a_plugin_cgroup_directly_below_the_owner_s_may_be_killed",
        |log| {
            let member = b"0::/user.slice/session-3.scope\n";
            for (target, expected) in [
                (
                    &b"/sys/fs/cgroup/user.slice/session-3.scope/ah-plugin-host.7.0"[..],
                    true,
                ),
                (b"/sys/fs/cgroup/user.slice/session-3.scope", false),
                (b"/sys/fs/cgroup/user.slice", false),
                (b"/sys/fs/cgroup", false),
                (b"/sys/fs/cgroup/", false),
                (b"/sys/fs/cgroup/user.slice/session-3.scope/other", false),
                (
                    b"/sys/fs/cgroup/user.slice/session-3.scope/ah-plugin-host.",
                    false,
                ),
                (
                    b"/sys/fs/cgroup/user.slice/session-3.scope/x/ah-plugin-host.7.0",
                    false,
                ),
                (b"/tmp/user.slice/session-3.scope/ah-plugin-host.7.0", false),
            ] {
                let permitted = cgroup_target_permitted(member, target);
                ensure!(
                    log,
                    permitted == expected,
                    "{}: {permitted}, expected {expected}",
                    String::from_utf8_lossy(target)
                );
            }
            // The root cgroup as the owner's own.
            ensure!(
                log,
                cgroup_target_permitted(b"0::/\n", b"/sys/fs/cgroup/ah-plugin-host.1.2"),
                "a plugin cgroup below the root cgroup"
            );
            ensure!(
                log,
                !cgroup_target_permitted(b"0::/\n", b"/sys/fs/cgroup"),
                "the root cgroup itself"
            );
            ensure!(
                log,
                !cgroup_target_permitted(b"1:name=x:/\n", b"/sys/fs/cgroup/ah-plugin-host.1.2"),
                "no cgroup v2 membership"
            );
            Ok(())
        },
    );
}

/// A handle reading events from a pipe this test writes (no reaper process).
fn fake() -> Result<(Reaper, OwnedFd), String> {
    let (read, write) = pipe().map_err(|e| e.to_string())?;
    set_nonblocking(read.as_raw_fd()).map_err(|e| e.to_string())?;
    Ok((
        Reaper {
            pid: 0,
            control: Mutex::new(None),
            events: Mutex::new(EventReader {
                fd: read,
                buffer: [0; EVENT_LEN],
                filled: 0,
                closed: false,
            }),
        },
        write,
    ))
}

fn send(write: &OwnedFd, tag: u8, a: i32, b: i32) {
    // SAFETY: a valid, owned pipe end.
    unsafe { report(write.as_raw_fd(), tag, a, b) };
}

/// The reaper's records decode to the outcomes the launcher acts on: a
/// refused cgroup join (retried without the cgroup), a changed executable
/// (an integrity failure), other start failures with their errno, the root's
/// exit code or signal, and the retirement verdict; a record split across
/// reads is reassembled and an unknown one skipped.
#[test]
fn reaper_records_decode_to_launch_outcomes_and_events() {
    logged(
        "reaper_records_decode_to_launch_outcomes_and_events",
        |log| {
            let started = |tag: u8, a: i32, b: i32| -> Result<Started, String> {
                let (reaper, write) = fake()?;
                send(&write, b'?', 1, 1);
                send(&write, tag, a, b);
                Ok(reaper.wait_started())
            };
            let outcomes = [
                started(STARTED, 42, 1)?,
                started(STARTED, 43, 0)?,
                started(FAILED, STAGE_JOIN, libc::EACCES)?,
                started(FAILED, STAGE_CHANGED, 0)?,
                started(FAILED, STAGE_EXEC, libc::ENOENT)?,
                started(FAILED, STAGE_SETUP, libc::EPERM)?,
                started(FAILED, STAGE_PROC, 0)?,
                started(FAILED, STAGE_PLAN, libc::EINVAL)?,
                started(FAILED, STAGE_PROC_UNREADABLE, libc::EMFILE)?,
            ];
            log.line(format!("start outcomes: {outcomes:?}"));
            let errno = |outcome: &Started| match outcome {
                Started::Failed(error) => error.raw_os_error(),
                _ => None,
            };
            ensure!(
                log,
                matches!(
                    outcomes[0],
                    Started::Running {
                        root: 42,
                        subreaper: true
                    }
                ) && matches!(
                    outcomes[1],
                    Started::Running {
                        root: 43,
                        subreaper: false
                    }
                ) && matches!(outcomes[2], Started::JoinRefused(libc::EACCES))
                    && matches!(outcomes[3], Started::Changed)
                    && errno(&outcomes[4]) == Some(libc::ENOENT)
                    && errno(&outcomes[5]) == Some(libc::EPERM)
                    && matches!(outcomes[6], Started::ForeignProc)
                    && errno(&outcomes[7]) == Some(libc::EINVAL)
                    && matches!(outcomes[8], Started::ProcUnreadable(libc::EMFILE)),
                "{outcomes:?}"
            );
            let (reaper, write) = fake()?;
            let closed = {
                let (gone, write) = fake()?;
                drop(write);
                gone.wait_started()
            };
            ensure!(
                log,
                matches!(closed, Started::Failed(_)),
                "a reaper that vanished: {closed:?}"
            );
            ensure!(log, reaper.next_event().is_none(), "an event from nowhere");
            // A late hello is not an event.
            send(&write, HELLO, PROTOCOL, MAGIC);
            send(&write, EXITED, libc::CLD_EXITED, 7);
            send(&write, EXITED, libc::CLD_KILLED, libc::SIGKILL);
            // One record split across two reads.
            let mut record = [0u8; EVENT_LEN];
            record[0] = RETIRED;
            record[4..8].copy_from_slice(&1i32.to_ne_bytes());
            record[8..12].copy_from_slice(&3i32.to_ne_bytes());
            let split = |bytes: &[u8]| {
                // SAFETY: valid buffer, owned pipe end.
                unsafe { libc::write(write.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) }
            };
            let mut events = Vec::new();
            events.extend(reaper.next_event());
            events.extend(reaper.next_event());
            split(&record[..5]);
            events.extend(reaper.next_event());
            split(&record[5..]);
            events.extend(reaper.next_event());
            send(&write, RETIRED, 0, 0);
            events.extend(reaper.next_event());
            drop(write);
            events.extend(reaper.next_event());
            log.line(format!("events: {events:?}"));
            ensure!(
                log,
                events
                    == [
                        Event::RootExited(ExitStatusInfo {
                            code: Some(7),
                            signal: None
                        }),
                        Event::RootExited(ExitStatusInfo {
                            code: None,
                            signal: Some(libc::SIGKILL)
                        }),
                        Event::Retired(true, 3),
                        Event::Retired(false, 0),
                        Event::Closed,
                    ],
                "{events:?}"
            );
            Ok(())
        },
    );
}

/// Whether `pid` is a child of this process that nothing has reaped yet
/// (running or a zombie). `WNOWAIT`: never reaps it itself.
fn unreaped_child(pid: libc::pid_t) -> bool {
    // SAFETY: plain data; WNOWAIT and WNOHANG change nothing.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) == 0
    }
}

/// An abandoned reaper that outlives the bounded wait (stuck, or slow to
/// retire) is still reaped once it exits — never left a zombie for the
/// owner's lifetime. The "reaper" here is a child of this test that exits a
/// second after the 100 ms bounded wait gave up.
#[test]
fn an_abandoned_reaper_that_exits_late_is_still_reaped() {
    logged(
        "an_abandoned_reaper_that_exits_late_is_still_reaped",
        |log| {
            let slow = std::process::Command::new("/bin/sh")
                .args(["-c", "sleep 1"])
                .spawn()
                .map_err(|e| e.to_string())?;
            let pid = libc::pid_t::try_from(slow.id()).map_err(|e| e.to_string())?;
            // The handle owns waiting for it from here on.
            drop(slow);
            let (mut reaper, _write) = fake()?;
            reaper.pid = pid;
            let started = Instant::now();
            reaper.abandon_within(Duration::from_millis(100));
            let gave_up_after = started.elapsed();
            let pending = unreaped_child(pid);
            log.line(format!(
                "abandon returned after {gave_up_after:?}; child {pid} unreaped then: {pending}"
            ));
            ensure!(
                log,
                pending && gave_up_after < Duration::from_millis(900),
                "the bounded wait did not give up on a reaper still running"
            );
            let deadline = Instant::now() + Duration::from_secs(30);
            while unreaped_child(pid) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let left = unreaped_child(pid);
            log.line(format!(
                "after {:?}: child {pid} still unreaped: {left}",
                started.elapsed()
            ));
            ensure!(
                log,
                !left,
                "the abandoned reaper was left a zombie after it exited"
            );
            Ok(())
        },
    );
}

/// The background reaper's body returns once its child is reaped, and at
/// once for a PID that is not this process's child (`ECHILD`) — it never
/// spins: a thread per abandoned reaper must end.
#[test]
fn the_background_reaper_returns_once_reaped_and_at_once_for_a_non_child() {
    logged(
        "the_background_reaper_returns_once_reaped_and_at_once_for_a_non_child",
        |log| {
            let returns_within = |pid: libc::pid_t, within: Duration| -> bool {
                let (done, finished) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    reap_blocking(pid);
                    let _ = done.send(());
                });
                finished.recv_timeout(within).is_ok()
            };
            let child = std::process::Command::new("/bin/sh")
                .args(["-c", "sleep 0.3"])
                .spawn()
                .map_err(|e| e.to_string())?;
            let pid = libc::pid_t::try_from(child.id()).map_err(|e| e.to_string())?;
            drop(child);
            let reaped = returns_within(pid, Duration::from_secs(30));
            let left = unreaped_child(pid);
            log.line(format!(
                "child {pid}: returned {reaped}, unreaped after {left}"
            ));
            ensure!(
                log,
                reaped && !left,
                "the child was not reaped, or the wait never returned"
            );
            // SAFETY: plain syscall.
            let parent = unsafe { libc::getppid() };
            let not_ours = returns_within(parent, Duration::from_secs(10));
            let already = returns_within(pid, Duration::from_secs(10));
            log.line(format!(
                "non-child {parent}: returned {not_ours}; reaped {pid} again: {already}"
            ));
            ensure!(
                log,
                not_ours && already,
                "the wait for a non-child did not return at once (it would spin forever)"
            );
            Ok(())
        },
    );
}

/// A handle whose control socket's other end this test plays.
fn fake_peer() -> Result<(Reaper, OwnedFd), String> {
    let (owner, peer) = socket_pair().map_err(|e| e.to_string())?;
    let (reaper, _events) = fake()?;
    *reaper.control.lock().map_err(|_| "poisoned")? = Some(owner);
    Ok((reaper, peer))
}

/// The peer: read one command, then answer each of `replies` (if any).
fn answer(peer: &OwnedFd, replies: &[u8]) -> Option<u8> {
    let mut command = 0u8;
    // SAFETY: one-byte buffer; owned socket (blocking read of the command).
    let read = unsafe { libc::recv(peer.as_raw_fd(), (&mut command as *mut u8).cast(), 1, 0) };
    for reply in replies {
        std::thread::sleep(Duration::from_millis(50));
        // SAFETY: one byte from a local; owned socket.
        unsafe { libc::send(peer.as_raw_fd(), (reply as *const u8).cast(), 1, SEND_FLAGS) };
    }
    (read == 1).then_some(command)
}

/// The owner's side of a command exchange: only the matching answers count —
/// a kill is confirmed only by `KILLED` and reported unconfirmed by
/// `KILL_UNCONFIRMED`; a stale or wrong byte is skipped, silence times out, a
/// closed reaper fails at once, and a retired handle sends nothing.
#[test]
fn a_command_counts_only_its_own_acknowledgement() {
    logged("a_command_counts_only_its_own_acknowledgement", |log| {
        // A wrong byte, then the right one: confirmed.
        let (reaper, peer) = fake_peer()?;
        let peer = std::thread::spawn(move || answer(&peer, &[b'x', KILLED]));
        let wrong_then_right = reaper.kill();
        let command = peer.join().map_err(|_| "peer panicked")?;
        // The reaper could not prove the tree dead: unconfirmed, not
        // confirmed and not "no answer".
        let (reaper, peer) = fake_peer()?;
        let peer = std::thread::spawn(move || answer(&peer, &[KILL_UNCONFIRMED]));
        let unconfirmed = reaper.kill();
        let _ = peer.join().map_err(|_| "peer panicked")?;
        // Only a wrong byte: not acknowledged (after the command timeout).
        let (reaper, peer) = fake_peer()?;
        let started = Instant::now();
        let peer = std::thread::spawn(move || {
            let command = answer(&peer, b"x");
            std::thread::sleep(COMMAND_TIMEOUT + Duration::from_secs(1));
            command
        });
        let wrong_only = reaper.remember();
        let waited = started.elapsed();
        let remember_command = peer.join().map_err(|_| "peer panicked")?;
        // A stale acknowledgement from an earlier, timed-out exchange is
        // discarded before the next command.
        let (reaper, peer) = fake_peer()?;
        // SAFETY: one byte; owned socket.
        unsafe {
            libc::send(
                peer.as_raw_fd(),
                (&KILLED as *const u8).cast(),
                1,
                SEND_FLAGS,
            )
        };
        std::thread::sleep(Duration::from_millis(50));
        let peer_thread = std::thread::spawn(move || {
            let command = answer(&peer, &[]);
            std::thread::sleep(COMMAND_TIMEOUT + Duration::from_secs(1));
            command
        });
        let stale = reaper.kill();
        let _ = peer_thread.join();
        // The reaper is gone: fails at once.
        let (reaper, peer) = fake_peer()?;
        drop(peer);
        let closed_at = Instant::now();
        let closed = reaper.kill();
        let closed_after = closed_at.elapsed();
        // Retired: nothing is sent.
        let (reaper, _peer) = fake_peer()?;
        reaper.retire();
        let retired = reaper.kill();
        log.line(format!(
            "wrong then right {wrong_then_right:?} ({command:?}); unconfirmed {unconfirmed:?}; \
             wrong only {wrong_only} after {waited:?} ({remember_command:?}); stale {stale:?}; \
             closed {closed:?} after {closed_after:?}; retired {retired:?}"
        ));
        ensure!(
            log,
            wrong_then_right == KillAck::Confirmed && command == Some(KILL),
            "the kill was not confirmed past a wrong byte"
        );
        ensure!(
            log,
            unconfirmed == KillAck::Unconfirmed,
            "an unconfirmed kill read as {unconfirmed:?}"
        );
        ensure!(
            log,
            // It waited for the right byte (not merely returned on the wrong
            // one); poll granularity makes the exact timeout approximate.
            !wrong_only && remember_command == Some(REMEMBER) && waited >= COMMAND_TIMEOUT / 2,
            "a wrong byte counted as the acknowledgement"
        );
        ensure!(
            log,
            stale == KillAck::NoAnswer,
            "a stale acknowledgement counted"
        );
        ensure!(
            log,
            closed == KillAck::NoAnswer && closed_after < COMMAND_TIMEOUT,
            "a closed reaper was not detected at once"
        );
        ensure!(
            log,
            retired == KillAck::NoAnswer,
            "a retired handle still sent a command"
        );
        Ok(())
    });
}

/// An owner whose own standard streams are closed gets low descriptor
/// numbers back from the kernel; every descriptor the reaper or the root
/// relies on is moved above them, so the root's `dup2` onto 0-2 never
/// clobbers a source. Checked in forked children that close their own
/// stdin, or stderr, first.
#[test]
fn launch_descriptors_never_land_on_the_standard_streams() {
    logged(
        "launch_descriptors_never_land_on_the_standard_streams",
        |log| {
            for closed in [0, 2] {
                // SAFETY: the child only closes a descriptor, creates pipes /
                // sockets (raw syscalls) and `_exit`s.
                let child = unsafe { libc::fork() };
                if child == 0 {
                    // SAFETY: async-signal-safe only.
                    unsafe {
                        libc::close(closed);
                        let fine = match (pipe(), socket_pair()) {
                            (Ok((read, write)), Ok((owner, reaper))) => {
                                [read, write, owner, reaper].iter().all(|fd| fd.as_raw_fd() > 2)
                            }
                            _ => false,
                        };
                        libc::_exit(if fine { 0 } else { 1 });
                    }
                }
                ensure!(log, child > 0, "fork failed");
                let mut status = 0;
                // SAFETY: reaping our own child.
                unsafe { libc::waitpid(child, &mut status, 0) };
                log.line(format!("closed fd {closed}: child status {status:#x}"));
                ensure!(
                    log,
                    libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
                    "with fd {closed} closed a launch descriptor landed on 0-2"
                );
            }
            Ok(())
        },
    );
}

/// Orphans the child subreaper adopts and that then exit are reaped while
/// the tree lives, so a plugin that keeps double-forking short-lived helpers
/// does not fill the process table with zombies. Linux only: elsewhere the
/// reaper adopts nothing (no subreaper), so there is nothing to reap.
#[cfg(target_os = "linux")]
#[test]
fn exited_adopted_orphans_are_reaped_while_the_tree_lives() {
    logged(
        "exited_adopted_orphans_are_reaped_while_the_tree_lives",
        |log| {
            // Five double-forked, short-lived orphans, then a long-lived root.
            let script = "for i in 1 2 3 4 5; do (sleep 0.3 &); done; exec sleep 600";
            let (_image, exec) = exec_of(Path::new("/bin/sh"), &["-c", script])?;
            let (reaper, started, _owner) = spawn(&exec)?;
            ensure!(
                log,
                matches!(
                    started,
                    Started::Running {
                        subreaper: true,
                        ..
                    }
                ),
                "{started:?}"
            );
            let parent = reaper.pid();
            let mut walker = Walker::with_capacity(64 * 1024);
            // First the orphans exist (adopted by the reaper)...
            wait_until("the orphans were adopted", log, || {
                walker.descendants(parent).len() > 1
            })?;
            // ...then they have come and gone: only the root is left.
            let mut children = Vec::new();
            wait_until("only the root is left below the reaper", log, || {
                children = walker
                    .descendants(parent)
                    .iter()
                    .filter_map(|entry| {
                        walk::read_stat(entry.pid()).map(|stat| (entry.pid(), stat.zombie))
                    })
                    .collect();
                children.len() == 1
            })?;
            log.line(format!("children of the reaper: {children:?}"));
            // An exited orphan is a zombie until reaped; the reaper reaps every
            // 20 ms, so allow a few seconds and require none to be left.
            let zombie_children = || -> usize {
                std::fs::read_dir("/proc")
                    .map(|entries| {
                        entries
                            .filter_map(Result::ok)
                            .filter_map(|entry| {
                                entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok())
                            })
                            .filter_map(walk::read_stat)
                            .filter(|stat| stat.ppid == parent && stat.zombie)
                            .count()
                    })
                    .unwrap_or(usize::MAX)
            };
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut zombies = zombie_children();
            while zombies != 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
                zombies = zombie_children();
            }
            log.line(format!("zombie children of the reaper: {zombies}"));
            reaper.retire();
            let events = events_until(&reaper, log, |event| matches!(event, Event::Retired(..)));
            reap(&reaper, log)?;
            ensure!(
                log,
                zombies == 0,
                "{zombies} adopted orphans were left as zombies"
            );
            ensure!(
                log,
                events
                    .iter()
                    .any(|event| matches!(event, Event::Retired(true, reaped) if *reaped >= 1)),
                "retirement not confirmed: {events:?}"
            );
            Ok(())
        },
    );
}

/// A fake reaper whose event pipe and control socket this test plays.
fn fake_full() -> Result<(Reaper, OwnedFd, OwnedFd), String> {
    let (owner, peer) = socket_pair().map_err(|e| e.to_string())?;
    let (reaper, events) = fake()?;
    *reaper.control.lock().map_err(|_| "poisoned")? = Some(owner);
    Ok((reaper, events, peer))
}

/// Read exactly `count` bytes from a blocking socket.
fn read_exact(peer: &OwnedFd, count: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; count];
    let mut got = 0usize;
    while got < count {
        let Some(rest) = bytes.get_mut(got..) else {
            break;
        };
        // SAFETY: the slice is valid for its length; owned socket.
        let read = unsafe { libc::recv(peer.as_raw_fd(), rest.as_mut_ptr().cast(), rest.len(), 0) };
        if read <= 0 {
            break;
        }
        got += usize::try_from(read).unwrap_or(0);
    }
    bytes.truncate(got);
    bytes
}

/// The owner sends its plan only to a process that greeted it with this
/// protocol's hello; anything else — another magic, another protocol
/// version, another record first, or an exit — is "not a reaper".
#[test]
fn the_handshake_accepts_only_this_protocol_s_hello() {
    logged("the_handshake_accepts_only_this_protocol_s_hello", |log| {
        let plan = b"the launch plan".to_vec();
        let deadline = || Instant::now() + HELLO_TIMEOUT;
        let (reaper, events, peer) = fake_full()?;
        send(&events, HELLO, PROTOCOL, MAGIC);
        let accepted = reaper.handshake_until(&plan, deadline());
        let sent = read_exact(&peer, 4 + plan.len());
        let mut expected =
            u32::try_from(plan.len()).map_err(|e| e.to_string())?.to_le_bytes().to_vec();
        expected.extend_from_slice(&plan);
        log.line(format!(
            "accepted {:?}; sent {sent:?}",
            accepted.as_ref().err()
        ));
        ensure!(log, accepted.is_ok(), "the right hello was refused");
        ensure!(
            log,
            sent == expected,
            "the plan was not sent length-prefixed"
        );
        for (tag, protocol, magic, what) in [
            (HELLO, PROTOCOL, MAGIC ^ 1, "another magic"),
            (HELLO, PROTOCOL + 1, MAGIC, "another protocol"),
            (STARTED, 42, 1, "another record first"),
        ] {
            let (reaper, events, peer) = fake_full()?;
            send(&events, tag, protocol, magic);
            let refused = reaper.handshake_until(&plan, deadline());
            let mut byte = 0u8;
            // SAFETY: one-byte buffer; owned socket; a non-blocking probe.
            let leaked = unsafe {
                libc::recv(
                    peer.as_raw_fd(),
                    (&mut byte as *mut u8).cast(),
                    1,
                    libc::MSG_DONTWAIT,
                )
            };
            log.line(format!(
                "{what}: {:?}, sent {leaked}",
                refused.as_ref().err()
            ));
            ensure!(
                log,
                matches!(refused, Err(Started::NotAReaper(_))) && leaked <= 0,
                "{what} was accepted or got the plan"
            );
        }
        let (reaper, events, _peer) = fake_full()?;
        drop(events);
        let exited = reaper.handshake_until(&plan, deadline());
        log.line(format!("exited: {:?}", exited.as_ref().err()));
        ensure!(
            log,
            matches!(exited, Err(Started::NotAReaper(_))),
            "a process that exited before its hello"
        );
        Ok(())
    });
}

/// A reaper executable that is no reaper fails the launch loudly instead of
/// hanging or running anything: a program that ignores the reaper argument
/// and exits, one that rejects it, and a path that cannot be executed (a
/// persistent failure, not a passing shortage). And an owner that never
/// installed the hook cannot use its own executable at all.
#[test]
fn a_reaper_executable_without_the_hook_fails_the_launch_loudly() {
    logged(
        "a_reaper_executable_without_the_hook_fails_the_launch_loudly",
        |log| {
            let (_image, exec) = exec_of(Path::new("/bin/sh"), &["-c", "exit 0"])?;
            for name in ["true", "sleep"] {
                let program = crate::test_tools::tool(name)?;
                let shown = program.display().to_string();
                let resolved = ReaperProgram::resolve(&ReaperExecutable::Path(program))
                    .map_err(|e| e.to_string())?;
                let (reaper, started, _owner) = spawn_with(&exec, &resolved)?;
                let pid = reaper.pid();
                log.line(format!("{shown}: {started:?}"));
                ensure!(
                    log,
                    matches!(started, Started::NotAReaper(_)),
                    "{shown} was taken for a reaper: {started:?}"
                );
                ensure!(log, reaped(pid), "{shown} was left unreaped");
            }
            let missing = ReaperProgram::resolve(&ReaperExecutable::Path(
                "/nonexistent/ah-plugin-host-reaper".into(),
            ))
            .map_err(|e| e.to_string())?;
            let (child, owner) = stdio()?;
            let raw = |ends: &[OwnedFd; 3]| ends.each_ref().map(AsRawFd::as_raw_fd);
            let failure = Reaper::spawn(&Spawn {
                exec: &exec,
                child_stdio: raw(&child),
                owner_stdio: raw(&owner),
                #[cfg(target_os = "linux")]
                cgroup: None,
                program: &missing,
            })
            .err();
            log.line(format!("missing: {failure:?}"));
            ensure!(
                log,
                matches!(&failure, Some(SpawnFailure::Exec(error)) if exec_failure_is_persistent(error)),
                "a missing reaper executable is not a persistent execution failure: {failure:?}"
            );
            // A property of the program is persistent; a passing shortage of
            // descriptors, memory or processes, an interruption and a file
            // being written are not.
            for persistent in [libc::ENOENT, libc::EACCES, libc::ENOEXEC, libc::ENOTDIR] {
                ensure!(
                    log,
                    exec_failure_is_persistent(&io::Error::from_raw_os_error(persistent)),
                    "errno {persistent} is a property of the program"
                );
            }
            for transient in [
                libc::EAGAIN,
                libc::ENOMEM,
                libc::EMFILE,
                libc::ENFILE,
                libc::EINTR,
                libc::ETXTBSY,
            ] {
                ensure!(
                    log,
                    !exec_failure_is_persistent(&io::Error::from_raw_os_error(transient)),
                    "errno {transient} is a passing shortage"
                );
            }
            // This unit-test binary never called `main_if_requested`.
            let own = ReaperProgram::resolve(&ReaperExecutable::CurrentExe);
            log.line(format!("current executable: {own:?}"));
            ensure!(
                log,
                matches!(own, Err(ContainmentError::ReaperHookMissing)),
                "an executable without the hook was accepted as its own reaper"
            );
            // Its diagnostic reads as one sentence (no stray run of spaces).
            let message = ContainmentError::ReaperHookMissing.to_string();
            log.line(format!("hook missing: {message}"));
            ensure!(
                log,
                !message.contains("  ") && message.contains("main_if_requested(), so it cannot"),
                "malformed diagnostic: {message:?}"
            );
            Ok(())
        },
    );
}

/// The launch plan decodes to exactly what was encoded, and anything else —
/// truncated, with trailing bytes, of another version, with a bad flag, or
/// claiming more items than it holds — is refused.
#[test]
fn the_launch_plan_round_trips_and_malformed_plans_are_refused() {
    logged(
        "the_launch_plan_round_trips_and_malformed_plans_are_refused",
        |log| {
            let image = File::open("/bin/sh").map_err(|e| e.to_string())?;
            let identity = FileIdentity::of_fd(image.as_raw_fd()).ok_or("fstat")?;
            for (script, limit, cgroup) in [
                (
                    true,
                    Some(1u64 << 30),
                    Some(b"/sys/fs/cgroup/x/ah-plugin-host.1.2".to_vec()),
                ),
                (false, None, None),
            ] {
                let launch = wire::Launch {
                    identity,
                    script,
                    path: b"/opt/plugin/bin/tool".to_vec(),
                    argv: vec![
                        b"/opt/plugin/bin/tool".to_vec(),
                        b"--flag".to_vec(),
                        Vec::new(),
                    ],
                    envp: vec![b"A=1".to_vec(), b"B=".to_vec()],
                    cwd: b"/opt/plugin".to_vec(),
                    data_limit: limit,
                    cgroup,
                };
                let bytes = launch.encode();
                let decoded = wire::Launch::decode(&bytes);
                ensure!(
                    log,
                    decoded.as_ref() == Some(&launch),
                    "round trip changed the plan: {decoded:?}"
                );
                for cut in [0, 1, 4, bytes.len() / 2, bytes.len() - 1] {
                    let truncated = bytes.get(..cut).ok_or("cut")?;
                    ensure!(
                        log,
                        wire::Launch::decode(truncated).is_none(),
                        "a plan truncated to {cut} bytes was accepted"
                    );
                }
                let mut trailing = bytes.clone();
                trailing.push(0);
                ensure!(
                    log,
                    wire::Launch::decode(&trailing).is_none(),
                    "trailing bytes were accepted"
                );
                let mut other = bytes.clone();
                if let Some(version) = other.first_mut() {
                    *version ^= 0xff;
                }
                ensure!(
                    log,
                    wire::Launch::decode(&other).is_none(),
                    "another version was accepted"
                );
                let mut flag = bytes.clone();
                // The script flag: right after the version and the identity.
                if let Some(byte) = flag.get_mut(4 + 7 * 8) {
                    *byte = 2;
                }
                ensure!(
                    log,
                    wire::Launch::decode(&flag).is_none(),
                    "a flag byte other than 0 or 1 was accepted"
                );
            }
            // A list count larger than the bytes that could hold it.
            let mut huge = wire::VERSION.to_le_bytes().to_vec();
            huge.extend_from_slice(&[0u8; 7 * 8]);
            huge.push(0);
            huge.extend_from_slice(&0u32.to_le_bytes());
            huge.extend_from_slice(&u32::MAX.to_le_bytes());
            ensure!(
                log,
                wire::Launch::decode(&huge).is_none(),
                "an impossible list count was accepted"
            );
            Ok(())
        },
    );
}

/// The plan's encoding has no version of its own: it is the owner/reaper
/// protocol version that the hello carries (and the reaper argument names),
/// so an encoding change cannot slip past the hello check and surface as a
/// malformed (passing) plan. And a plan's `Debug` output names environment
/// keys but never their values.
#[test]
fn the_plan_speaks_the_hello_s_version_and_never_shows_environment_values() {
    logged(
        "the_plan_speaks_the_hello_s_version_and_never_shows_environment_values",
        |log| {
            let image = File::open("/bin/sh").map_err(|e| e.to_string())?;
            let launch = wire::Launch {
                identity: FileIdentity::of_fd(image.as_raw_fd()).ok_or("fstat")?,
                script: false,
                path: b"/opt/plugin/bin/tool".to_vec(),
                argv: vec![b"/opt/plugin/bin/tool".to_vec()],
                envp: vec![
                    b"PLUGIN_TOKEN=s3cr3t-value-0042".to_vec(),
                    b"PLAIN_KEY=other=value".to_vec(),
                ],
                cwd: b"/opt/plugin".to_vec(),
                data_limit: None,
                cgroup: None,
            };
            let bytes = launch.encode();
            let version = bytes
                .first_chunk::<4>()
                .map(|head| u32::from_le_bytes(*head))
                .ok_or("empty plan")?;
            log.line(format!(
                "plan version {version}, hello protocol {PROTOCOL}, argument {}",
                crate::reaper::REAPER_ARGUMENT
            ));
            ensure!(
                log,
                i64::from(version) == i64::from(PROTOCOL) && wire::VERSION == version,
                "the plan's version {version} is not the hello's protocol {PROTOCOL}"
            );
            ensure!(
                log,
                crate::reaper::REAPER_ARGUMENT.ends_with(&format!("-v{PROTOCOL}")),
                "the reaper argument does not name protocol {PROTOCOL}"
            );
            let shown = format!("{launch:?}");
            log.line(format!("debug: {shown}"));
            ensure!(
                log,
                !shown.contains("s3cr3t-value-0042") && !shown.contains("other=value"),
                "an environment value appears in the plan's Debug output"
            );
            ensure!(
                log,
                shown.contains("PLUGIN_TOKEN") && shown.contains("PLAIN_KEY"),
                "the plan's Debug output does not name the environment keys"
            );
            Ok(())
        },
    );
}

/// `smaps_rollup` field `key` of `pid`, in KiB (Linux).
#[cfg(target_os = "linux")]
fn smaps_kib(pid: i32, key: &str) -> Option<u64> {
    std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
        .ok()?
        .lines()
        .find(|line| line.starts_with(key))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
}

#[cfg(target_os = "linux")]
fn oom_score(pid: i32) -> Option<u64> {
    std::fs::read_to_string(format!("/proc/{pid}/oom_score"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// The reaper is a separate program, not a fork of the owner: after the
/// owner dirties a large heap — before and after the reaper starts — the
/// reaper's private memory stays small, independent of the owner's size, and
/// its out-of-memory score is no higher than the owner's. (A reaper forked
/// from the owner without executing ends up with a private copy of the whole
/// heap.) Linux only: `smaps_rollup` and `oom_score` are Linux interfaces;
/// macOS runs the same design without such a probe.
#[cfg(target_os = "linux")]
#[test]
fn the_reaper_keeps_none_of_the_owner_s_memory() {
    logged("the_reaper_keeps_none_of_the_owner_s_memory", |log| {
        const HEAP: usize = 256 << 20;
        // Generous fixed ceilings, unrelated to the owner's size: a reaper
        // needs a few hundred KiB.
        const PRIVATE_CEILING_KIB: u64 = 32 << 10;
        const RESIDENT_CEILING_KIB: u64 = 64 << 10;
        let mut heap = vec![1u8; HEAP];
        std::hint::black_box(&mut heap);
        let me = i32::try_from(std::process::id()).map_err(|e| e.to_string())?;
        let (_image, exec) = exec_of(Path::new("/bin/sh"), &["-c", "exec sleep 600"])?;
        let (reaper, started, _owner) = spawn(&exec)?;
        ensure!(
            log,
            matches!(started, Started::Running { .. }),
            "{started:?}"
        );
        let pid = reaper.pid();
        log.line(format!(
            "reaper {pid} at start: Rss {:?} KiB, Private_Dirty {:?} KiB",
            smaps_kib(pid, "Rss:"),
            smaps_kib(pid, "Private_Dirty:")
        ));
        // The owner keeps working: it rewrites every page of its heap.
        for page in heap.chunks_mut(4096) {
            if let Some(byte) = page.first_mut() {
                *byte = 2;
            }
        }
        std::hint::black_box(&mut heap);
        std::thread::sleep(Duration::from_millis(200));
        let private = smaps_kib(pid, "Private_Dirty:").ok_or("no smaps_rollup for the reaper")?;
        let resident = smaps_kib(pid, "Rss:").ok_or("no Rss for the reaper")?;
        let owner_resident = smaps_kib(me, "Rss:").unwrap_or(0);
        let (reaper_oom, owner_oom) = (oom_score(pid), oom_score(me));
        log.line(format!(
            "after the owner rewrote {} MiB: reaper Rss {resident} KiB, Private_Dirty \
             {private} KiB, oom_score {reaper_oom:?}; owner Rss {owner_resident} KiB, \
             oom_score {owner_oom:?}",
            HEAP >> 20
        ));
        reaper.retire();
        let events = events_until(&reaper, log, |event| matches!(event, Event::Retired(..)));
        log.line(format!("events: {events:?}"));
        reap(&reaper, log)?;
        ensure!(
            log,
            private < PRIVATE_CEILING_KIB,
            "the reaper holds {private} KiB of private memory"
        );
        ensure!(
            log,
            resident < RESIDENT_CEILING_KIB,
            "the reaper is {resident} KiB resident"
        );
        ensure!(
            log,
            matches!((reaper_oom, owner_oom), (Some(reaper), Some(owner)) if reaper <= owner),
            "the reaper is a likelier OOM victim than its owner: {reaper_oom:?} > {owner_oom:?}"
        );
        Ok(())
    });
}

/// A reaper killed outright (by `SIGKILL`, as the OOM killer or a same-user
/// process would) takes the root with it: the root was started with
/// `PR_SET_PDEATHSIG(SIGKILL)`. The owner sees the reaper gone (its event
/// pipe closes). Linux only: macOS has no parent-death signal (its gap is
/// documented in the spec).
#[cfg(target_os = "linux")]
#[test]
fn a_killed_reaper_takes_the_root_with_it() {
    logged("a_killed_reaper_takes_the_root_with_it", |log| {
        let (_image, exec) = exec_of(Path::new("/bin/sh"), &["-c", "exec sleep 600"])?;
        let (reaper, started, _owner) = spawn(&exec)?;
        let Started::Running { root, .. } = started else {
            return Err(format!("{started:?}"));
        };
        let root_start = walk::start_time(root).ok_or("no root")?;
        // SAFETY: plain syscall on this test's own, unreaped child.
        unsafe { libc::kill(reaper.pid(), libc::SIGKILL) };
        let events = events_until(&reaper, log, |event| *event == Event::Closed);
        let died = wait_until("the root died with its reaper", log, || {
            !same_alive(root, root_start)
        })
        .is_ok();
        log.line(format!("events {events:?}; root {root} died {died}"));
        if !died && same_alive(root, root_start) {
            // Clean up the survivor (identity checked just above).
            // SAFETY: plain syscall.
            unsafe { libc::kill(root, libc::SIGKILL) };
        }
        reap(&reaper, log)?;
        ensure!(
            log,
            events.contains(&Event::Closed),
            "the owner did not see its reaper go"
        );
        ensure!(log, died, "the root outlived its reaper");
        Ok(())
    });
}

/// A kill is confirmed only once every process the walk signalled has
/// exited — not merely the root: here a grandchild holding 1.5 GiB takes a
/// while to exit after `SIGKILL` (the kernel frees every page), while the
/// root (`sleep`) is gone at once. Right at the confirmation neither may
/// still run.
#[test]
fn a_kill_is_acknowledged_only_once_a_slowly_exiting_process_is_gone() {
    logged(
        "a_kill_is_acknowledged_only_once_a_slowly_exiting_process_is_gone",
        |log| {
            let holder = crate::test_reaper::reaper_executable()?;
            let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
            let beat = scratch.path().join("heavy");
            let script = format!(
                "'{}' {} '{}' 1536 & exec sleep 600",
                holder.display(),
                crate::test_reaper::HOLD_ARGUMENT,
                beat.display()
            );
            let (_image, exec) = exec_of(Path::new("/bin/sh"), &["-c", &script])?;
            let (reaper, started, _owner) = spawn(&exec)?;
            ensure!(
                log,
                matches!(started, Started::Running { .. }),
                "{started:?}"
            );
            // The heartbeat starts only after the memory is held.
            wait_until("the heavy grandchild holds its memory", log, || {
                beat.exists()
            })?;
            let tree = descendants(reaper.pid(), 2, log)?;
            let killed = reaper.kill();
            let running: Vec<i32> = tree
                .iter()
                .filter(|(pid, start)| same_alive(*pid, *start))
                .map(|(pid, _)| *pid)
                .collect();
            log.line(format!(
                "kill answered {killed:?}; still running right after: {running:?}"
            ));
            reaper.retire();
            let _ = events_until(&reaper, log, |event| matches!(event, Event::Retired(..)));
            reap(&reaper, log)?;
            ensure!(
                log,
                (killed == KillAck::Confirmed) == provable(),
                "the kill answered {killed:?} on a host whose /proc is provable: {}",
                provable()
            );
            ensure!(
                log,
                running.is_empty(),
                "{running:?} still ran when the kill was acknowledged"
            );
            Ok(())
        },
    );
}

/// A launch plan larger than the control socket's buffer (here ten 100 KiB
/// environment values: 1 MiB, against a default `AF_UNIX` buffer of about
/// 200 KiB, and within `execve`'s limits) is streamed while the reaper reads
/// it, not refused.
#[test]
fn a_plan_larger_than_the_socket_buffer_is_streamed() {
    logged("a_plan_larger_than_the_socket_buffer_is_streamed", |log| {
        let image = File::open("/bin/sh").map_err(|e| e.to_string())?;
        let identity = FileIdentity::of_fd(image.as_raw_fd()).ok_or("fstat failed")?;
        // Inherit the development environment's `PATH`, as `exec_of` does:
        // this script ends in `exec sleep 600`, and a Nix host provides no
        // `sleep` under `/usr/bin` or `/bin`. With the hardcoded pair the
        // root exited 127 ("command not found") on the Linux runners, which
        // the test read as a short environment -- though 127 rather than its
        // own `exit 3` is precisely the proof that both 100 KiB values DID
        // arrive, and only `sleep` was missing.
        let mut env = BTreeMap::from([(
            "PATH".to_owned(),
            std::env::var("PATH").map_err(|error| error.to_string())?,
        )]);
        for index in 0..10 {
            env.insert(format!("AHPH_BIG_{index}"), "x".repeat(100 << 10));
        }
        let args = vec![
            "-c".to_owned(),
            "[ ${#AHPH_BIG_0} -eq 102400 ] && [ ${#AHPH_BIG_9} -eq 102400 ] && exec sleep 600; \
             exit 3"
                .to_owned(),
        ];
        let exec = Exec::new(
            image.as_raw_fd(),
            identity,
            false,
            Path::new("/bin/sh"),
            &args,
            &env,
            Path::new("/"),
            None,
        )
        .map_err(|e| e.to_string())?;
        let (reaper, started, _owner) = spawn(&exec)?;
        log.line(format!("started: {started:?}"));
        let running = matches!(started, Started::Running { .. });
        // The root exits with 3 if it did not get the whole value.
        std::thread::sleep(Duration::from_millis(300));
        let early = reaper.next_event();
        log.line(format!("event after 300 ms: {early:?}"));
        reaper.retire();
        let _ = events_until(&reaper, log, |event| matches!(event, Event::Retired(..)));
        reap(&reaper, log)?;
        ensure!(log, running, "a large plan was not delivered: {started:?}");
        ensure!(
            log,
            early.is_none(),
            "the root did not receive the whole environment: {early:?}"
        );
        Ok(())
    });
}

/// A reaper executable that answers with anything but the hello and then
/// hangs is no reaper: the owner fails the launch at once and kills and
/// reaps it — it is the owner's own unreaped child — instead of leaving it
/// running.
#[test]
fn a_hanging_impostor_is_killed_and_reaped() {
    logged("a_hanging_impostor_is_killed_and_reaped", |log| {
        let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
        let impostor = scratch.path().join("impostor");
        std::fs::write(
            &impostor,
            "#!/bin/sh\nprintf 'Zzzzzzzzzzzz' >&4\nexec sleep 600\n",
        )
        .map_err(|e| e.to_string())?;
        set_mode(&impostor, 0o755)?;
        let program =
            ReaperProgram::resolve(&ReaperExecutable::Path(impostor)).map_err(|e| e.to_string())?;
        let (_image, exec) = exec_of(Path::new("/bin/sh"), &["-c", "exit 0"])?;
        let launching = Instant::now();
        let (reaper, started, _owner) = spawn_with(&exec, &program)?;
        let took = launching.elapsed();
        let pid = reaper.pid();
        let gone = reaped(pid);
        log.line(format!("impostor {pid}: {started:?}; reaped {gone}"));
        if !gone {
            // Test cleanup of our own unreaped child.
            // SAFETY: plain syscall on our own unreaped child.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            let mut status = 0;
            // SAFETY: reaping our own child.
            unsafe { libc::waitpid(pid, &mut status, 0) };
        }
        ensure!(
            log,
            matches!(started, Started::NotAReaper(_)),
            "the impostor was taken for a reaper: {started:?}"
        );
        ensure!(log, gone, "the impostor was left running");
        // Killed and reaped at once, not after the 5 s command timeout.
        log.line(format!("refused after {took:?}"));
        ensure!(
            log,
            took < COMMAND_TIMEOUT - Duration::from_secs(1),
            "refusing the impostor took {took:?}"
        );
        Ok(())
    });
}

/// `fd`, moved to a close-on-exec descriptor at or above 10 (clear of the
/// numbers a child is given below).
fn high(fd: OwnedFd) -> Result<OwnedFd, String> {
    // SAFETY: plain syscall; the duplicate is owned below.
    let moved = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
    if moved < 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    // SAFETY: just created and owned here.
    Ok(unsafe { OwnedFd::from_raw_fd(moved) })
}

/// The fixture started with the reaper argument and `fds` as its
/// descriptors 3 and 4 (`None`: neither).
fn reaper_by_hand(fds: Option<(RawFd, RawFd)>) -> Result<std::process::Child, String> {
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new(crate::test_reaper::reaper_executable()?);
    command
        .arg(crate::reaper::REAPER_ARGUMENT)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some((control, events)) = fds {
        // SAFETY: only `dup2` (async-signal-safe) runs in the child.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(control, 3) < 0 || libc::dup2(events, 4) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    command.spawn().map_err(|e| e.to_string())
}

/// Wait (bounded) for a child of this test to exit.
fn exit_status(child: &mut std::process::Child, log: &UnitLog) -> Option<i32> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return status.code();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    log.line(format!("{} did not exit; killing it", child.id()));
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// An executable started with the reaper argument by anything but an owner —
/// its descriptors 3 and 4 are not a control socket and an event pipe — does
/// nothing at all: it exits with 125 at once. And a reaper whose owner goes
/// away after the hello, before sending the plan, reports the failure and
/// exits instead of waiting (or spinning) forever.
#[test]
fn a_reaper_without_a_live_owner_does_nothing_and_exits() {
    logged(
        "a_reaper_without_a_live_owner_does_nothing_and_exits",
        |log| {
            let mut stray = reaper_by_hand(None)?;
            let stray_status = exit_status(&mut stray, log);
            log.line(format!(
                "started by hand without descriptors: {stray_status:?}"
            ));
            let (owner, theirs) = socket_pair().map_err(|e| e.to_string())?;
            let (events_read, events_write) = pipe().map_err(|e| e.to_string())?;
            let (theirs, events_write) = (high(theirs)?, high(events_write)?);
            let mut orphan = reaper_by_hand(Some((theirs.as_raw_fd(), events_write.as_raw_fd())))?;
            drop((theirs, events_write));
            let mut hello = [0u8; EVENT_LEN];
            // SAFETY: valid buffer; blocking read of the hello.
            let read = unsafe {
                libc::read(
                    events_read.as_raw_fd(),
                    hello.as_mut_ptr().cast(),
                    hello.len(),
                )
            };
            drop(owner);
            let orphan_status = exit_status(&mut orphan, log);
            let mut failure = [0u8; EVENT_LEN];
            // SAFETY: valid buffer; the reaper has exited (or was killed).
            let failed = unsafe {
                libc::read(
                    events_read.as_raw_fd(),
                    failure.as_mut_ptr().cast(),
                    failure.len(),
                )
            };
            log.line(format!(
                "hello {read} bytes tag {:#04x}; owner gone: exit {orphan_status:?}, then {failed} \
                 bytes tag {:#04x} stage {}",
                hello[0],
                failure[0],
                i32::from_ne_bytes([failure[4], failure[5], failure[6], failure[7]])
            ));
            ensure!(
                log,
                stray_status == Some(125),
                "a reaper started by hand did something: {stray_status:?}"
            );
            ensure!(
                log,
                read == 12 && hello[0] == HELLO,
                "no hello from a reaper started with its descriptors"
            );
            ensure!(
                log,
                orphan_status == Some(1)
                    && failure[0] == FAILED
                    && i32::from_ne_bytes([failure[4], failure[5], failure[6], failure[7]])
                        == STAGE_PLAN,
                "a reaper whose owner went away before the plan did not report and exit"
            );
            Ok(())
        },
    );
}

/// The plan send never blocks on a reaper that stops reading: a program that
/// greets the owner and then reads nothing (stalled, stopped, wedged) is
/// handed a plan larger than any socket buffer (1 MiB); the send gives up at
/// the handshake deadline as timed out. It sends with `MSG_DONTWAIT` and
/// waits in a bounded `poll`; a blocking send would hang here (the
/// `| MSG_DONTWAIT` → `& MSG_DONTWAIT` mutant hung past 150 s).
#[test]
fn a_plan_send_to_a_stalled_reaper_times_out() {
    logged("a_plan_send_to_a_stalled_reaper_times_out", |log| {
        const DEADLINE: Duration = Duration::from_secs(2);
        let (reaper, events, peer) = fake_full()?;
        send(&events, HELLO, PROTOCOL, MAGIC);
        let plan = vec![b'p'; 1 << 20];
        let (done, finished) = std::sync::mpsc::channel();
        let begun = Instant::now();
        let sender = std::thread::spawn(move || {
            let outcome = reaper.handshake_until(&plan, Instant::now() + DEADLINE);
            let _ = done.send(());
            outcome.err().map(|started| format!("{started:?}"))
        });
        let returned = finished.recv_timeout(DEADLINE + Duration::from_secs(30)).is_ok();
        let took = begun.elapsed();
        // A sender stuck in a blocking send (the regression) is released by
        // the peer hanging up (`EPIPE`; a Rust test process ignores
        // `SIGPIPE`).
        drop(peer);
        let outcome = sender.join().map_err(|_| "sender panicked")?;
        drop(events);
        log.line(format!("returned {returned} after {took:?}: {outcome:?}"));
        ensure!(
            log,
            returned,
            "the plan send to a stalled reaper did not return within {:?}",
            DEADLINE + Duration::from_secs(30)
        );
        ensure!(
            log,
            outcome.as_deref().is_some_and(|outcome| outcome.contains("TimedOut")),
            "the stalled plan send did not time out: {outcome:?}"
        );
        ensure!(
            log,
            took >= DEADLINE && took < DEADLINE + Duration::from_secs(10),
            "the send gave up after {took:?}, not at its {DEADLINE:?} deadline"
        );
        Ok(())
    });
}

/// Set (to `owner`) in the child process of
/// [`a_reaper_hanging_up_mid_plan_never_kills_the_owner_with_sigpipe`].
const SIGPIPE_ROLE: &str = "AHPH_SIGPIPE_ROLE";

/// An owner never dies of `SIGPIPE` when its reaper hangs up. `ah` restores
/// the default `SIGPIPE` disposition (terminate) first thing in `main`, so
/// every write to a reaper that died must not raise it: a reaper that greets
/// the owner, takes part of a 1 MiB plan and closes its socket makes the plan
/// send fail with `EPIPE`, and a later command fails as "no answer" — in an
/// owner process whose `SIGPIPE` disposition is the default. Run in a child
/// process of this binary, because the disposition is process-wide.
#[test]
fn a_reaper_hanging_up_mid_plan_never_kills_the_owner_with_sigpipe() {
    let name = "a_reaper_hanging_up_mid_plan_never_kills_the_owner_with_sigpipe";
    logged(name, |log| {
        if std::env::var(SIGPIPE_ROLE).as_deref() == Ok("owner") {
            return owner_with_default_sigpipe(log);
        }
        let (status, output) = crate::test_reaper::rerun(
            module_path!(),
            name,
            &[(SIGPIPE_ROLE, OsStr::new("owner"))],
            Duration::from_secs(120),
        )?;
        log.line(format!("owner process: {status:?}\n{output}"));
        let signal = status.and_then(|status| status.signal());
        ensure!(
            log,
            signal != Some(libc::SIGPIPE),
            "the owner was killed by SIGPIPE"
        );
        ensure!(
            log,
            status.is_some_and(|status| status.success()),
            "the owner process failed: {status:?}"
        );
        let judged = crate::test_reaper::ran_exactly_once(&output, module_path!(), name);
        ensure!(
            log,
            judged.is_ok(),
            "the re-run did not run exactly `{name}` once: {judged:?}"
        );
        Ok(())
    });
}

/// In the child: `SIGPIPE` at its default, then a reaper that hangs up.
fn owner_with_default_sigpipe(log: &UnitLog) -> Result<(), String> {
    // SAFETY: process-wide, in this child process only.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let (reaper, events, peer) = fake_full()?;
    send(&events, HELLO, PROTOCOL, MAGIC);
    let plan = vec![b'p'; 1 << 20];
    let hang_up = std::thread::spawn(move || {
        let taken = read_exact(&peer, 64 << 10).len();
        drop(peer);
        taken
    });
    let outcome = reaper.handshake_until(&plan, Instant::now() + Duration::from_secs(60));
    let taken = hang_up.join().map_err(|_| "peer panicked")?;
    // A peer that hung up mid-send is `EPIPE` or `ECONNRESET` everywhere,
    // and on Darwin also `ENOTCONN`: it tears the `AF_UNIX` connection down
    // as the peer closes, so a sender still in the socket reports "not
    // connected" rather than a broken pipe. The same condition under another
    // name; what this test is about -- that the owner was not killed by
    // `SIGPIPE` -- is asserted separately below.
    fn hung_up(kind: io::ErrorKind) -> bool {
        matches!(
            kind,
            io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
        ) || (cfg!(not(target_os = "linux")) && kind == io::ErrorKind::NotConnected)
    }
    let broken = matches!(&outcome, Err(Started::Failed(error)) if hung_up(error.kind()));
    let command = reaper.kill();
    drop(events);
    log.line(format!(
        "peer took {taken} bytes, then hung up: {:?}; a command afterwards: {command:?}",
        outcome.as_ref().err()
    ));
    ensure!(log, broken, "the plan send did not fail with the peer gone");
    ensure!(
        log,
        command == KillAck::NoAnswer,
        "a command to a gone reaper: {command:?}"
    );
    Ok(())
}

/// A reaper program that ends before its hello is classified by how it ended:
/// killed by a signal (the out-of-memory killer) or exit status 127 (the
/// dynamic loader could not load it — out of memory, or a missing library;
/// the status cannot tell which) is a passing failure that is retried; any
/// other exit — or a
/// program that closed its event pipe and runs on — means it is no reaper
/// (persistent). Each is reaped.
#[test]
fn a_reaper_program_ending_before_its_hello_is_retried_only_if_it_was_killed() {
    logged(
        "a_reaper_program_ending_before_its_hello_is_retried_only_if_it_was_killed",
        |log| {
            let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
            let (_image, exec) = exec_of(Path::new("/bin/sh"), &["-c", "exit 0"])?;
            for (name, body, passing) in [
                ("killed", "kill -KILL $$", true),
                ("unloadable", "exit 127", true),
                ("exits", "exit 3", false),
                // Closes its event pipe, then is killed a moment later: the
                // owner waits for how it ends instead of guessing.
                (
                    "hangs-up-then-killed",
                    "exec 4>&-; sleep 0.3; kill -KILL $$",
                    true,
                ),
                // Closes its event pipe and runs on: not a reaper (bounded
                // wait, then killed and reaped).
                ("hangs-up-and-runs", "exec 4>&-; exec sleep 600", false),
            ] {
                let program = scratch.path().join(name);
                std::fs::write(&program, format!("#!/bin/sh\n{body}\n"))
                    .map_err(|e| e.to_string())?;
                set_mode(&program, 0o755)?;
                let resolved = ReaperProgram::resolve(&ReaperExecutable::Path(program))
                    .map_err(|e| e.to_string())?;
                let (reaper, started, _owner) = spawn_with(&exec, &resolved)?;
                let pid = reaper.pid();
                log.line(format!("{name}: {started:?}"));
                let retried = matches!(started, Started::Failed(_));
                let refused = matches!(started, Started::NotAReaper(_));
                ensure!(log, reaped(pid), "{name}: left unreaped");
                ensure!(
                    log,
                    if passing { retried } else { refused },
                    "{name}: {started:?}"
                );
            }
            Ok(())
        },
    );
}

/// Set (to `reaper`) in the child process of
/// [`a_kill_is_confirmed_only_when_the_tree_is_proven_dead`].
const CONFIRM_ROLE: &str = "AHPH_CONFIRM_ROLE";

/// A kill is answered `KILLED` only when the tree is proven dead and
/// `KILL_UNCONFIRMED` when it cannot be: the reaper's own command handler
/// (`serve::answer`) runs in a child process of this binary, which stands in
/// for the reaper — the anchor of the guard and the parent of a real root
/// (`sh` with two `sleep`s). A walk whose buffers cannot hold the process
/// table (an injected limit, standing for a host with more processes than
/// memory allows) and a guard that cannot remember every member it proved
/// both leave the kill unconfirmed (the second one even though the tree did
/// die); with room, the tree is killed and the kill confirmed, and right then
/// nothing of it runs.
#[test]
fn a_kill_is_confirmed_only_when_the_tree_is_proven_dead() {
    let name = "a_kill_is_confirmed_only_when_the_tree_is_proven_dead";
    logged(name, |log| {
        if std::env::var(CONFIRM_ROLE).as_deref() == Ok("reaper") {
            return confirming_reaper(log);
        }
        let (status, output) = crate::test_reaper::rerun(
            module_path!(),
            name,
            &[(CONFIRM_ROLE, OsStr::new("reaper"))],
            Duration::from_secs(120),
        )?;
        log.line(format!("reaper stand-in: {status:?}\n{output}"));
        ensure!(
            log,
            status.is_some_and(|status| status.success()),
            "the reaper stand-in failed: {status:?}"
        );
        let judged = crate::test_reaper::ran_exactly_once(&output, module_path!(), name);
        ensure!(
            log,
            judged.is_ok(),
            "the re-run did not run exactly `{name}` once: {judged:?}"
        );
        Ok(())
    });
}

/// A root of this process with two children; returns it and its tree.
fn rooted_tree(log: &UnitLog) -> Result<(std::process::Child, Vec<(i32, u64)>), String> {
    let root = std::process::Command::new("/bin/sh")
        .args(["-c", "sleep 600 & sleep 600 & wait"])
        .spawn()
        .map_err(|e| e.to_string())?;
    let pid = i32::try_from(root.id()).map_err(|e| e.to_string())?;
    let mut tree = descendants(pid, 2, log)?;
    tree.push((pid, walk::start_time(pid).ok_or("root gone")?));
    Ok((root, tree))
}

/// In the child: kill real trees through the reaper's command handler.
fn confirming_reaper(log: &UnitLog) -> Result<(), String> {
    // Linux: a child subreaper, as the real reaper is, so a member orphaned
    // when its parent dies stays a descendant (and killable). macOS has no
    // subreaper (its documented gap): a member the guard could not remember
    // can escape there once its parent dies, so only the answers are asserted.
    // SAFETY: plain syscall, process-wide in this child process only.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0)
    };
    // SAFETY: plain syscall.
    let me = unsafe { libc::getpid() };
    let me_start = walk::start_time(me).ok_or("no start time for this process")?;
    let image = File::open("/bin/sh").map_err(|e| e.to_string())?;
    let program = serve::Program::new(wire::Launch {
        identity: FileIdentity::of_fd(image.as_raw_fd()).ok_or("fstat failed")?,
        script: false,
        path: b"/bin/sh".to_vec(),
        argv: vec![b"/bin/sh".to_vec()],
        envp: Vec::new(),
        cwd: b"/".to_vec(),
        data_limit: None,
        cgroup: None,
    })
    .ok_or("plan")?;
    let alive = |tree: &[(i32, u64)]| -> Vec<i32> {
        tree.iter()
            .filter(|(pid, start)| same_alive(*pid, *start))
            .map(|(pid, _)| *pid)
            .collect()
    };
    let settle = Duration::from_millis(500);
    // Clean up one of this test's own trees, then reap its root. The answers
    // asserted below are what this test is about; killing the trees is its
    // own housekeeping. It cannot be left to the containment under test: the
    // cut-off and forgetful cases are *meant* not to prove the tree dead,
    // and on macOS nothing else reaches it -- no subreaper (the documented
    // gap), and these roots lead no process group of their own, because
    // `rooted_tree` spawns them with `Command`, which does not `setpgid` as
    // the real reaper's root does. Waiting for a root that nothing killed
    // never returns. Where the containment did kill the tree (Linux, and the
    // proven cases) nothing is alive and this is a no-op.
    let reap = |child: &mut std::process::Child, tree: &[(i32, u64)]| {
        for pid in alive(tree) {
            // SAFETY: plain syscall on a PID this test spawned and still
            // holds unreaped, so it cannot have been recycled.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        let _ = child.wait();
    };
    // A walk that cannot hold the process table: unconfirmed.
    let (mut first, tree) = rooted_tree(log)?;
    let root = i32::try_from(first.id()).map_err(|e| e.to_string())?;
    let mut guard = Guard::unarmed();
    ensure!(log, guard.arm(me, me_start), "the guard did not arm");
    let mut cut_off = Walker::with_limit(1, 1);
    let reply = serve::answer(
        KILL,
        &program,
        &mut guard,
        &mut cut_off,
        root,
        cfg!(target_os = "linux"),
        settle,
    );
    log.line(format!(
        "cut-off walk: {:?}; alive after it {:?}",
        reply.map(char::from),
        alive(&tree)
    ));
    ensure!(
        log,
        reply == Some(KILL_UNCONFIRMED),
        "a kill whose walk could not see every process was confirmed"
    );
    reap(&mut first, &tree);
    // A guard that cannot remember every member it proves: unconfirmed,
    // although the tree is killed. A fresh, live tree, so the guard admits
    // (and then loses) members as it kills it — independent of the case
    // above, whose tree the full walk here has already finished off.
    let (mut mid, tree) = rooted_tree(log)?;
    let root = i32::try_from(mid.id()).map_err(|e| e.to_string())?;
    let mut forgetful = Guard::unarmed_with_member_limit(1);
    ensure!(log, forgetful.arm(me, me_start), "the guard did not arm");
    let mut walker = Walker::with_capacity(64 * 1024);
    let reply = serve::answer(
        KILL,
        &program,
        &mut forgetful,
        &mut walker,
        root,
        cfg!(target_os = "linux"),
        settle,
    );
    let after = alive(&tree);
    log.line(format!(
        "member set cut off: {:?}; alive after it {after:?}",
        reply.map(char::from)
    ));
    for (pid, start) in &tree {
        if same_alive(*pid, *start) {
            // Clean-up of this test's own tree (identity checked just above).
            // SAFETY: plain syscall.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
    }
    reap(&mut mid, &tree);
    ensure!(
        log,
        reply == Some(KILL_UNCONFIRMED),
        "a kill whose guard lost members was confirmed"
    );
    if cfg!(target_os = "linux") {
        ensure!(
            log,
            after.is_empty(),
            "the tree survived a full walk: {after:?}"
        );
    }
    // Room for everything: killed, confirmed, dead at the answer.
    let (mut second, tree) = rooted_tree(log)?;
    let root = i32::try_from(second.id()).map_err(|e| e.to_string())?;
    let mut guard = Guard::unarmed();
    ensure!(log, guard.arm(me, me_start), "the guard did not arm");
    let reply = serve::answer(
        KILL,
        &program,
        &mut guard,
        &mut walker,
        root,
        cfg!(target_os = "linux"),
        serve::SETTLE,
    );
    let after = alive(&tree);
    log.line(format!(
        "full walk: {:?}; alive right at the answer {after:?}",
        reply.map(char::from)
    ));
    reap(&mut second, &tree);
    ensure!(
        log,
        (reply == Some(KILLED)) == provable(),
        "the kill of a dead tree answered {:?} on a host whose /proc is provable: {}",
        reply.map(char::from),
        provable()
    );
    ensure!(
        log,
        after.is_empty(),
        "{after:?} ran when the kill was confirmed"
    );
    Ok(())
}

/// macOS runs `CurrentExe` reapers by path, and an upgrade may replace or
/// remove the owner's executable under a long-running owner. That is
/// recognised (the path no longer names the file recorded when the owner
/// started) and classified: replaced by a program that still answers as a
/// reaper — it is used; replaced by one that does not — the persistent
/// `OwnerExecutableReplaced`, whose message says to restart the owner;
/// removed (or not executable yet) — a passing spawn failure naming the
/// upgrade, retried. Without a recorded identity a missing program stays a
/// persistent `ReaperUnavailable`. The logic is the same on every unix (Linux
/// resolves `CurrentExe` to `/proc/self/exe` and never needs it), so it is
/// exercised here through a path program carrying a recorded identity.
#[test]
fn a_replaced_owner_executable_is_recognised_and_classified() {
    logged(
        "a_replaced_owner_executable_is_recognised_and_classified",
        |log| {
            let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
            let owner = scratch.path().join("owner");
            let replacement = scratch.path().join("owner.new");
            let reaper = crate::test_reaper::reaper_executable()?;
            let install = |from: &Path| -> Result<(), String> {
                std::fs::copy(from, &replacement).map_err(|e| e.to_string())?;
                set_mode(&replacement, 0o755)?;
                std::fs::rename(&replacement, &owner).map_err(|e| e.to_string())
            };
            install(&reaper)?;
            let path =
                std::ffi::CString::new(owner.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
            let recorded = FileIdentity::of_path(&path).ok_or("stat failed")?;
            let program = ReaperProgram::expecting(&owner, recorded);
            let unchanged = program.replaced();
            log.line(format!("unchanged: {unchanged:?}"));
            ensure!(
                log,
                unchanged.is_none(),
                "an unchanged executable read as replaced"
            );
            let (_image, exec) = exec_of(Path::new("/bin/sh"), &["-c", "exec sleep 600"])?;
            // Replaced by a program that still answers: used.
            install(&reaper)?;
            let replaced = program.replaced();
            let (live, started, _owner) = spawn_with(&exec, &program)?;
            log.line(format!("replaced by a reaper: {replaced:?}; {started:?}"));
            let running = matches!(started, Started::Running { .. });
            live.retire();
            let _ = events_until(&live, log, |event| matches!(event, Event::Retired(..)));
            reap(&live, log)?;
            ensure!(
                log,
                replaced.as_deref().is_some_and(|why| why.contains("replaced")),
                "a replaced executable was not recognised: {replaced:?}"
            );
            ensure!(
                log,
                running,
                "a replacement that answers was not used: {started:?}"
            );
            // Replaced by a program that does not answer: persistent, with a
            // restart diagnostic.
            let silent = crate::test_tools::tool("true")?;
            let shown = silent.display().to_string();
            install(&silent)?;
            let (gone, started, _owner) = spawn_with(&exec, &program)?;
            let Started::NotAReaper(why) = started else {
                return Err(format!("{shown} as the reaper: {started:?}"));
            };
            ensure!(log, reaped(gone.pid()), "the non-reaper was left unreaped");
            let error = imp::not_a_reaper(&program, &why);
            log.line(format!("replaced by {shown}: {error:?}"));
            let persistent = match &error {
                LaunchError::Containment(
                    error @ super::super::ContainmentError::OwnerExecutableReplaced(_),
                ) => error.to_string(),
                _ => String::new(),
            };
            ensure!(
                log,
                persistent.contains("restart the owner"),
                "an incompatible replacement: {error:?}"
            );
            // Removed: a passing failure that names the upgrade.
            std::fs::remove_file(&owner).map_err(|e| e.to_string())?;
            let (child, owner_ends) = stdio()?;
            let raw = |ends: &[OwnedFd; 3]| ends.each_ref().map(AsRawFd::as_raw_fd);
            let spawn = |program: &ReaperProgram| {
                Reaper::spawn(&Spawn {
                    exec: &exec,
                    child_stdio: raw(&child),
                    owner_stdio: raw(&owner_ends),
                    #[cfg(target_os = "linux")]
                    cgroup: None,
                    program,
                })
                .err()
            };
            let removed = spawn(&program).map(|failure| imp::spawn_failed(&program, failure));
            log.line(format!("removed: {removed:?}"));
            ensure!(
                log,
                matches!(&removed, Some(LaunchError::Spawn(error)) if error.to_string().contains("removed")),
                "a removed executable: {removed:?}"
            );
            // Control: no recorded identity — a missing program is persistent.
            let plain = ReaperProgram::resolve(&ReaperExecutable::Path(owner.clone()))
                .map_err(|e| e.to_string())?;
            let missing = spawn(&plain).map(|failure| imp::spawn_failed(&plain, failure));
            log.line(format!("missing, nothing recorded: {missing:?}"));
            ensure!(
                log,
                matches!(
                    &missing,
                    Some(LaunchError::Containment(
                        super::super::ContainmentError::ReaperUnavailable(_)
                    ))
                ),
                "a missing reaper program without a recorded identity: {missing:?}"
            );
            Ok(())
        },
    );
}

/// Set (to `reaper`) in the child process of
/// [`a_retirement_is_reported_clean_only_when_the_tree_is_proven_dead`].
const RETIRE_ROLE: &str = "AHPH_RETIRE_ROLE";

/// Without a child subreaper (macOS), having no child left proves nothing
/// about orphaned descendants, so the reaper's retirement is reported clean
/// only when a complete walk also proves the tree dead. The reaper's own
/// retirement step (`serve::retire`) runs in a child process of this binary
/// standing in for a reaper that is not a subreaper: with a walk that cannot
/// hold the process table it reports the retirement unclean (here nothing is
/// even killed); with room it kills, reaps and reports it clean.
#[test]
fn a_retirement_is_reported_clean_only_when_the_tree_is_proven_dead() {
    let name = "a_retirement_is_reported_clean_only_when_the_tree_is_proven_dead";
    logged(name, |log| {
        if std::env::var(RETIRE_ROLE).as_deref() == Ok("reaper") {
            return retiring_reaper(log);
        }
        let (status, output) = crate::test_reaper::rerun(
            module_path!(),
            name,
            &[(RETIRE_ROLE, OsStr::new("reaper"))],
            Duration::from_secs(120),
        )?;
        log.line(format!("reaper stand-in: {status:?}\n{output}"));
        ensure!(
            log,
            status.is_some_and(|status| status.success()),
            "the reaper stand-in failed: {status:?}"
        );
        let judged = crate::test_reaper::ran_exactly_once(&output, module_path!(), name);
        ensure!(
            log,
            judged.is_ok(),
            "the re-run did not run exactly `{name}` once: {judged:?}"
        );
        Ok(())
    });
}

/// In the child: retire a real tree through the reaper's retirement step.
fn retiring_reaper(log: &UnitLog) -> Result<(), String> {
    // SAFETY: plain syscall.
    let me = unsafe { libc::getpid() };
    let me_start = walk::start_time(me).ok_or("no start time for this process")?;
    let image = File::open("/bin/sh").map_err(|e| e.to_string())?;
    let program = serve::Program::new(wire::Launch {
        identity: FileIdentity::of_fd(image.as_raw_fd()).ok_or("fstat failed")?,
        script: false,
        path: b"/bin/sh".to_vec(),
        argv: vec![b"/bin/sh".to_vec()],
        envp: Vec::new(),
        cwd: b"/".to_vec(),
        data_limit: None,
        cgroup: None,
    })
    .ok_or("plan")?;
    let (root, tree) = rooted_tree(log)?;
    let root_pid = i32::try_from(root.id()).map_err(|e| e.to_string())?;
    // The stand-in reaps the root itself (`waitpid(-1)`); dropping the
    // `Child` handle neither waits for nor kills it.
    drop(root);
    let mut guard = Guard::unarmed();
    ensure!(log, guard.arm(me, me_start), "the guard did not arm");
    let mut cut_off = Walker::with_limit(1, 1);
    let unproven = serve::retire(&program, &mut guard, &mut cut_off, root_pid, false, 30);
    let alive_after: Vec<i32> = tree
        .iter()
        .filter(|(pid, start)| same_alive(*pid, *start))
        .map(|(pid, _)| *pid)
        .collect();
    log.line(format!(
        "cut-off walk: retired {unproven:?}; alive after it {alive_after:?}"
    ));
    ensure!(
        log,
        !unproven.0,
        "a retirement whose walk could not see the tree was reported clean"
    );
    let mut walker = Walker::with_capacity(64 * 1024);
    let proven = serve::retire(
        &program,
        &mut guard,
        &mut walker,
        root_pid,
        false,
        serve::RETIRE_ROUNDS,
    );
    let alive: Vec<i32> = tree
        .iter()
        .filter(|(pid, start)| same_alive(*pid, *start))
        .map(|(pid, _)| *pid)
        .collect();
    log.line(format!("full walk: retired {proven:?}; alive {alive:?}"));
    ensure!(
        log,
        proven.0 == provable() && proven.1 >= 1,
        "a retirement of a dead, reaped tree reported {proven:?} on a host whose /proc is \
         provable: {}",
        provable()
    );
    ensure!(
        log,
        alive.is_empty(),
        "{alive:?} survived a clean retirement"
    );
    Ok(())
}

/// Set (to `reaper`) in the child process of
/// [`a_kill_and_a_retirement_are_confirmed_only_with_the_cgroup_drained_and_removed`].
#[cfg(target_os = "linux")]
const CGROUP_ROLE: &str = "AHPH_CGROUP_ROLE";

/// With a generation cgroup (Linux), the reaper's answers cover the cgroup as
/// well as the tree (specs/Plugin-Framework.md): a kill is confirmed only when
/// `cgroup.events` also says that the cgroup holds no live process — one that
/// says it is populated, or whose state cannot be read, leaves the kill
/// unconfirmed — and a retirement is reported clean only once the cgroup is
/// removed: one already gone counts as removed, one that cannot be removed
/// does not. The reaper's command handler and retirement step run in a child
/// process of this binary standing in for the reaper (as in
/// [`a_kill_is_confirmed_only_when_the_tree_is_proven_dead`]), on ordinary
/// directories shaped like the cgroup, which it reads alike. None of them is
/// directly below the stand-in's own cgroup, so the reaper must never write
/// their `cgroup.kill`.
#[cfg(target_os = "linux")]
#[test]
fn a_kill_and_a_retirement_are_confirmed_only_with_the_cgroup_drained_and_removed() {
    let name = "a_kill_and_a_retirement_are_confirmed_only_with_the_cgroup_drained_and_removed";
    logged(name, |log| {
        if std::env::var(CGROUP_ROLE).as_deref() == Ok("reaper") {
            return cgroup_reaper(log);
        }
        let (status, output) = crate::test_reaper::rerun(
            module_path!(),
            name,
            &[(CGROUP_ROLE, OsStr::new("reaper"))],
            Duration::from_secs(120),
        )?;
        log.line(format!("reaper stand-in: {status:?}\n{output}"));
        ensure!(
            log,
            status.is_some_and(|status| status.success()),
            "the reaper stand-in failed: {status:?}"
        );
        let judged = crate::test_reaper::ran_exactly_once(&output, module_path!(), name);
        ensure!(
            log,
            judged.is_ok(),
            "the re-run did not run exactly `{name}` once: {judged:?}"
        );
        Ok(())
    });
}

/// In the child: kill and retire real trees through the reaper's own steps,
/// each with a directory shaped like the generation's cgroup.
#[cfg(target_os = "linux")]
fn cgroup_reaper(log: &UnitLog) -> Result<(), String> {
    // A child subreaper, as the real reaper is.
    // SAFETY: plain syscall, process-wide in this child process only.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
    // SAFETY: plain syscall.
    let me = unsafe { libc::getpid() };
    let me_start = walk::start_time(me).ok_or("no start time for this process")?;
    let image = File::open("/bin/sh").map_err(|e| e.to_string())?;
    let identity = FileIdentity::of_fd(image.as_raw_fd()).ok_or("fstat failed")?;
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    // A directory shaped like a cgroup: an empty `cgroup.kill`, and a
    // `cgroup.events` holding `events` (`None`: none, so the cgroup's state
    // cannot be read).
    let shaped = |name: &str, events: Option<&str>| -> Result<std::path::PathBuf, String> {
        let dir = scratch.path().join(name);
        std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("cgroup.kill"), b"").map_err(|e| e.to_string())?;
        if let Some(events) = events {
            std::fs::write(dir.join("cgroup.events"), events).map_err(|e| e.to_string())?;
        }
        Ok(dir)
    };
    let program = |cgroup: &Path| {
        serve::Program::new(wire::Launch {
            identity,
            script: false,
            path: b"/bin/sh".to_vec(),
            argv: vec![b"/bin/sh".to_vec()],
            envp: Vec::new(),
            cwd: b"/".to_vec(),
            data_limit: None,
            cgroup: Some(cgroup.as_os_str().as_bytes().to_vec()),
        })
        .ok_or_else(|| "plan".to_owned())
    };
    let alive = |tree: &[(i32, u64)]| -> Vec<i32> {
        tree.iter()
            .filter(|(pid, start)| same_alive(*pid, *start))
            .map(|(pid, _)| *pid)
            .collect()
    };
    // The answer to a kill of a fresh tree with `cgroup`. The tree is dead
    // after it whatever the answer (the walk reached it), and its root is
    // reaped here.
    let kill_with = |cgroup: &Path| -> Result<Option<u8>, String> {
        let program = program(cgroup)?;
        let (mut root, tree) = rooted_tree(log)?;
        let root_pid = i32::try_from(root.id()).map_err(|e| e.to_string())?;
        let mut guard = Guard::unarmed();
        ensure!(log, guard.arm(me, me_start), "the guard did not arm");
        let mut walker = Walker::with_capacity(64 * 1024);
        let reply = serve::answer(
            KILL,
            &program,
            &mut guard,
            &mut walker,
            root_pid,
            true,
            Duration::from_millis(500),
        );
        let after = alive(&tree);
        for pid in &after {
            // Clean-up of this test's own tree (identity checked just above).
            // SAFETY: plain syscall.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        let _ = root.wait();
        log.line(format!(
            "kill with {}: {:?}; alive after it {after:?}",
            cgroup.display(),
            reply.map(char::from)
        ));
        ensure!(log, after.is_empty(), "the kill left {after:?} running");
        Ok(reply)
    };
    // The retirement of a fresh tree with `cgroup`: (clean, reaped).
    let retire_with = |cgroup: &Path| -> Result<(bool, i32), String> {
        let program = program(cgroup)?;
        let (root, tree) = rooted_tree(log)?;
        let root_pid = i32::try_from(root.id()).map_err(|e| e.to_string())?;
        // The stand-in reaps the root itself (`waitpid(-1)`); dropping the
        // `Child` handle neither waits for nor kills it.
        drop(root);
        let mut guard = Guard::unarmed();
        ensure!(log, guard.arm(me, me_start), "the guard did not arm");
        let mut walker = Walker::with_capacity(64 * 1024);
        let retired = serve::retire(
            &program,
            &mut guard,
            &mut walker,
            root_pid,
            true,
            serve::RETIRE_ROUNDS,
        );
        let after = alive(&tree);
        log.line(format!(
            "retirement with {}: {retired:?}; alive after it {after:?}",
            cgroup.display()
        ));
        ensure!(
            log,
            after.is_empty(),
            "the retirement left {after:?} running"
        );
        Ok(retired)
    };
    // A kill: confirmed only when the cgroup holds no live process.
    let drained = shaped("drained", Some("populated 0\nfrozen 0\n"))?;
    let populated = shaped("populated", Some("populated 1\nfrozen 0\n"))?;
    let unreadable = shaped("unreadable", None)?;
    let drained_kill = kill_with(&drained)?;
    let populated_kill = kill_with(&populated)?;
    let unreadable_kill = kill_with(&unreadable)?;
    ensure!(
        log,
        (drained_kill == Some(KILLED)) == provable(),
        "the kill of a dead tree whose cgroup holds no live process answered {:?} on a host \
         whose /proc is provable: {}",
        drained_kill.map(char::from),
        provable()
    );
    ensure!(
        log,
        populated_kill == Some(KILL_UNCONFIRMED),
        "a kill whose cgroup is still populated answered {:?}",
        populated_kill.map(char::from)
    );
    ensure!(
        log,
        unreadable_kill == Some(KILL_UNCONFIRMED),
        "a kill whose cgroup's state cannot be read answered {:?}",
        unreadable_kill.map(char::from)
    );
    for dir in [&drained, &populated, &unreadable] {
        let switch = std::fs::read(dir.join("cgroup.kill")).map_err(|e| e.to_string())?;
        ensure!(
            log,
            switch.is_empty(),
            "the reaper wrote {:?} to the cgroup.kill of {}, which is not directly below its own \
             cgroup",
            String::from_utf8_lossy(&switch),
            dir.display()
        );
    }
    // A retirement: clean only once the cgroup is removed. An emptied cgroup
    // (here an empty directory) is removed; one already gone is as good as
    // removed; one that cannot be removed (here a directory that is not
    // empty) is not, and stays.
    let emptied = scratch.path().join("emptied");
    std::fs::create_dir(&emptied).map_err(|e| e.to_string())?;
    let gone = scratch.path().join("gone");
    let stuck = shaped("stuck", Some("populated 0\nfrozen 0\n"))?;
    let emptied_retired = retire_with(&emptied)?;
    let gone_retired = retire_with(&gone)?;
    let stuck_retired = retire_with(&stuck)?;
    ensure!(
        log,
        emptied_retired.0 && emptied_retired.1 >= 1 && !emptied.exists(),
        "the retirement with an emptied cgroup was {emptied_retired:?}, the cgroup {}",
        if emptied.exists() { "left" } else { "removed" }
    );
    ensure!(
        log,
        gone_retired.0 && gone_retired.1 >= 1,
        "the retirement with a cgroup that is already gone was {gone_retired:?}"
    );
    ensure!(
        log,
        !stuck_retired.0 && stuck.is_dir(),
        "the retirement with a cgroup that cannot be removed was {stuck_retired:?}"
    );
    Ok(())
}

/// One event record from the event pipe `events` (blocking).
fn read_event(events: &OwnedFd) -> Result<[u8; EVENT_LEN], String> {
    let mut record = [0u8; EVENT_LEN];
    // SAFETY: valid buffer; a blocking read of one atomic record.
    let read = unsafe { libc::read(events.as_raw_fd(), record.as_mut_ptr().cast(), record.len()) };
    if usize::try_from(read).ok() != Some(EVENT_LEN) {
        return Err(format!("no event record: read {read}"));
    }
    Ok(record)
}

/// The largest plan a reaper accepts is `MAX_PLAN` bytes
/// (specs/Plugin-Framework.md): a well-formed plan of exactly that size gets
/// past the plan stage (and fails later, at setup: a reaper started by hand
/// has none of the root's descriptors), while one a byte larger is refused at
/// the plan stage on its length alone.
#[test]
fn a_plan_of_max_plan_bytes_is_accepted_and_a_larger_one_refused() {
    logged(
        "a_plan_of_max_plan_bytes_is_accepted_and_a_larger_one_refused",
        |log| {
            let image = File::open("/bin/sh").map_err(|e| e.to_string())?;
            let mut launch = wire::Launch {
                identity: FileIdentity::of_fd(image.as_raw_fd()).ok_or("fstat failed")?,
                script: false,
                path: b"/bin/sh".to_vec(),
                argv: vec![b"/bin/sh".to_vec()],
                envp: vec![b"PAD=".to_vec()],
                cwd: b"/".to_vec(),
                data_limit: None,
                cgroup: None,
            };
            // The environment entry grows the encoding byte for byte.
            let base = launch.encode().len();
            // Hand a reaper a plan of `size` bytes: its exit status and the
            // first event after its hello (tag, stage).
            let mut hand = |size: usize| -> Result<(Option<i32>, u8, i32), String> {
                let padding = size.checked_sub(base).ok_or("a plan below the minimum")?;
                let entry = launch.envp.first_mut().ok_or("no environment entry")?;
                entry.resize(b"PAD=".len() + padding, b'x');
                let plan = launch.encode();
                ensure!(
                    log,
                    plan.len() == size,
                    "a plan of {} bytes, not {size}",
                    plan.len()
                );
                let (owner, theirs) = socket_pair().map_err(|e| e.to_string())?;
                let (events_read, events_write) = pipe().map_err(|e| e.to_string())?;
                let (theirs, events_write) = (high(theirs)?, high(events_write)?);
                let mut reaper =
                    reaper_by_hand(Some((theirs.as_raw_fd(), events_write.as_raw_fd())))?;
                drop((theirs, events_write));
                let hello = read_event(&events_read)?;
                ensure!(log, hello[0] == HELLO, "no hello: tag {:#04x}", hello[0]);
                let mut owner = std::os::unix::net::UnixStream::from(owner);
                owner.set_nonblocking(false).map_err(|e| e.to_string())?;
                let length = u32::try_from(plan.len()).map_err(|e| e.to_string())?;
                // A reaper that refuses the plan stops reading and exits: the
                // rest of the send then fails (`EPIPE`; a Rust test process
                // ignores `SIGPIPE`), which is expected.
                let sent = std::io::Write::write_all(&mut owner, &length.to_le_bytes())
                    .and_then(|()| std::io::Write::write_all(&mut owner, &plan));
                let event = read_event(&events_read)?;
                drop(owner);
                let status = exit_status(&mut reaper, log);
                let stage = i32::from_ne_bytes([event[4], event[5], event[6], event[7]]);
                log.line(format!(
                    "plan of {size} bytes: sent {sent:?}; event {:#04x} stage {stage}; exit \
                     {status:?}",
                    event[0]
                ));
                Ok((status, event[0], stage))
            };
            let largest = hand(wire::MAX_PLAN)?;
            let larger = hand(wire::MAX_PLAN + 1)?;
            ensure!(
                log,
                largest.1 == FAILED && largest.2 != STAGE_PLAN,
                "a plan of MAX_PLAN bytes was refused at the plan stage: {largest:?}"
            );
            ensure!(
                log,
                larger == (Some(1), FAILED, STAGE_PLAN),
                "a plan larger than MAX_PLAN was not refused at the plan stage: {larger:?}"
            );
            Ok(())
        },
    );
}
