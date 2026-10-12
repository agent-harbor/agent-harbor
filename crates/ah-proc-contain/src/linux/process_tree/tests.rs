// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Each test selects only processes it started itself (by PID or by a process
//! group of its own), so it never signals anything else the test runner has
//! running.

use std::ffi::CString;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use super::proc_table::{Entry, descendants, parse_stat};
use super::*;

fn entry(pid: i32, parent: i32, state: char) -> Entry {
    Entry {
        pid,
        parent,
        process_group: pid,
        state,
        start_time: 100 + pid as u64,
    }
}

/// A shell in a process group of its own, running `script`.
fn shell(script: &str) -> Child {
    Command::new("sh")
        .args(["-c", script])
        .process_group(0)
        .spawn()
        .expect("spawn sh")
}

/// A shell in a process group of its own that installs `trap`, then loops
/// until it is stopped; returned once the trap is in place.
fn trapping_shell(dir: &Path, trap: &str) -> Child {
    let ready = dir.join("trap-installed");
    let child = shell(&format!(
        "{trap}; touch {ready}; while :; do sleep 0.05; done",
        ready = ready.display()
    ));
    wait_until("the shell has installed its trap", || ready.exists());
    child
}

fn in_group(group: u32) -> impl Fn(&Descendant) -> bool {
    move |descendant| descendant.process_group() == group
}

fn quick() -> Escalation {
    Escalation {
        term_grace: Duration::from_millis(500),
        kill_grace: Duration::from_secs(10),
        poll_interval: Duration::from_millis(20),
    }
}

fn never() -> bool {
    false
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn alive(pid: u32) -> bool {
    proc_table::read_entry(pid as i32).is_some_and(|entry| !entry.exited())
}

fn read_pid(path: &Path) -> u32 {
    wait_until("the pid file is written", || {
        std::fs::read_to_string(path).is_ok_and(|text| text.ends_with('\n'))
    });
    std::fs::read_to_string(path).expect("pid file").trim().parse().expect("a pid")
}

#[test]
fn stat_fields_are_counted_from_the_last_parenthesis() {
    let stat =
        b"4242 (we ird) (name)) S 17 4240 4240 0 -1 4194304 1 2 3 4 5 6 7 8 20 0 3 0 987654 1 2";
    assert_eq!(
        parse_stat(4242, stat),
        Some(Entry {
            pid: 4242,
            parent: 17,
            process_group: 4240,
            state: 'S',
            start_time: 987_654,
        })
    );
    assert_eq!(parse_stat(1, b"garbage"), None);
    assert_eq!(parse_stat(1, b"1 (short) S 0 1"), None, "too few fields");
}

/// Grandchildren count, and so do the children of an exited process (they
/// are not re-parented until it is reaped); nothing outside the subtree does,
/// and parents come before their children.
#[test]
fn descendants_cover_the_whole_subtree_parents_first() {
    let table = [
        entry(14, 13, 'S'),
        entry(12, 11, 'R'),
        entry(10, 1, 'S'),
        entry(11, 10, 'S'),
        entry(13, 10, 'Z'),
        entry(20, 1, 'S'),
        entry(21, 20, 'S'),
    ];
    let found: Vec<i32> = descendants(10, &table).iter().map(|e| e.pid).collect();
    let mut sorted = found.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, vec![11, 12, 13, 14]);
    let position = |pid| found.iter().position(|p| *p == pid).expect("listed");
    assert!(
        position(11) < position(12) && position(13) < position(14),
        "{found:?}"
    );
}

/// A leftover that ignores `SIGTERM` outlives the `SIGTERM` grace and is
/// stopped by `SIGKILL`.
#[test]
fn a_leftover_that_ignores_sigterm_is_killed_after_the_grace() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut child = trapping_shell(dir.path(), "trap '' TERM");
    let group = child.id();
    let started = Instant::now();
    let report = ProcessTree::of_this_process().stop(&in_group(group), &quick(), &never);
    assert!(report.terminated.contains(&group), "{report:?}");
    assert!(
        report.killed.contains(&group),
        "SIGTERM was not enough: {report:?}"
    );
    assert!(report.remaining.is_empty(), "{report:?}");
    assert!(!report.hurried);
    assert!(
        started.elapsed() >= quick().term_grace,
        "the SIGTERM grace was given"
    );
    let status = child.wait().expect("reap");
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(libc::SIGKILL)
    );
}

/// A stopped leftover gets `SIGCONT` with its `SIGTERM`, so it runs its own
/// clean-up and exits within the grace instead of sitting it out stopped and
/// being killed.
#[test]
fn a_stopped_leftover_is_continued_so_it_can_act_on_sigterm() {
    let dir = tempfile::tempdir().expect("temp dir");
    let marker = dir.path().join("cleaned-up");
    let mut child = trapping_shell(
        dir.path(),
        &format!("trap 'touch {}; exit 0' TERM", marker.display()),
    );
    let group = child.id();
    // SAFETY: kill(2) on our own unreaped child.
    assert_eq!(unsafe { libc::kill(group as i32, libc::SIGSTOP) }, 0);
    wait_until("the shell is stopped", || {
        proc_table::read_entry(group as i32).is_some_and(|e| e.state == 'T')
    });
    let escalation = Escalation {
        term_grace: Duration::from_secs(15),
        ..quick()
    };
    let started = Instant::now();
    let report = ProcessTree::of_this_process().stop(&in_group(group), &escalation, &never);
    assert!(report.killed.is_empty(), "it needed SIGKILL: {report:?}");
    assert!(report.remaining.is_empty(), "{report:?}");
    assert!(marker.exists(), "its SIGTERM trap ran");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(child.wait().expect("reap").code(), Some(0));
}

/// A process that appears while the leftovers are being stopped — here one
/// the leftover starts from its `SIGTERM` trap, orphaned at once — is
/// stopped too. It stays a descendant because this process is a subreaper.
#[test]
fn a_process_started_during_the_grace_is_stopped_too() {
    become_subreaper().expect("become a subreaper");
    let dir = tempfile::tempdir().expect("temp dir");
    let late = dir.path().join("late-pid");
    let mut child = trapping_shell(
        dir.path(),
        &format!(
            "trap 'sleep 60 & echo $! > {late}.tmp && mv {late}.tmp {late}; exit 0' TERM",
            late = late.display()
        ),
    );
    let group = child.id();
    let escalation = Escalation {
        term_grace: Duration::from_secs(15),
        ..quick()
    };
    let report = ProcessTree::of_this_process().stop(&in_group(group), &escalation, &never);
    let late_pid = read_pid(&late);
    assert!(report.terminated.contains(&late_pid), "{report:?}");
    assert!(report.remaining.is_empty(), "{report:?}");
    assert!(!alive(late_pid), "the late process is gone");
    let _ = child.wait();
    // SAFETY: reap the orphan this process adopted.
    unsafe { libc::waitpid(late_pid as i32, std::ptr::null_mut(), 0) };
}

extern "C" fn pause_forever(_: *mut libc::c_void) -> *mut libc::c_void {
    loop {
        // SAFETY: pause(2) has no preconditions.
        unsafe { libc::pause() };
    }
}

/// A process whose main thread exited while another runs is listed with a
/// zombie leader (`Z`), but it is running — and it holds its mount namespace
/// — so it is a living descendant, and it is stopped.
#[test]
fn a_process_whose_main_thread_exited_is_still_a_living_leftover() {
    // SAFETY: the child only creates a thread and exits its own; it never
    // returns into the test harness.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        // SAFETY: in the child; see above.
        unsafe {
            let mut thread: libc::pthread_t = std::mem::zeroed();
            if libc::pthread_create(
                &mut thread,
                std::ptr::null(),
                pause_forever,
                std::ptr::null_mut(),
            ) != 0
            {
                libc::_exit(3);
            }
            // exit(2) itself — not `pthread_exit`, which unwinds through the
            // Rust frames above and aborts — ends only this thread.
            libc::syscall(libc::SYS_exit, 0);
            libc::_exit(4);
        }
    }
    wait_until("the main thread has exited", || {
        proc_table::read_entry(pid).is_some_and(|e| e.state == 'Z')
    });
    let found = ProcessTree::of_this_process()
        .living_descendants()
        .into_iter()
        .find(|d| d.pid == pid);
    let found = found.expect("listed as a living descendant");
    assert_ne!(found.task, pid, "found through its running thread");
    assert!(
        found.mount_namespace().is_some(),
        "its namespace is read through that thread"
    );
    let report = ProcessTree::of_this_process().stop(&|d| d.pid == pid, &quick(), &never);
    assert_eq!(report.terminated, vec![pid as u32], "{report:?}");
    assert!(report.remaining.is_empty(), "{report:?}");
    let mut status = 0;
    // SAFETY: reap our own child.
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGTERM);
}

/// A process the scan listed is signalled only while it is still that process
/// (same start time): one that took over its PID is left alone.
#[test]
fn a_signal_never_reaches_a_process_that_is_not_the_listed_one() {
    let mut child = shell("while :; do sleep 0.05; done");
    let pid = child.id() as i32;
    wait_until("the shell runs", || alive(pid as u32));
    let listed = ProcessTree::of_this_process()
        .living_descendants()
        .into_iter()
        .find(|d| d.pid == pid)
        .expect("listed");
    let successor = Descendant {
        start_time: listed.start_time + 1,
        ..listed.clone()
    };
    assert!(
        !signal_pinned(&successor, libc::SIGKILL),
        "not the listed process"
    );
    std::thread::sleep(Duration::from_millis(100));
    assert!(alive(pid as u32), "the process was not signalled");
    assert!(signal_pinned(&listed, libc::SIGKILL));
    let _ = child.wait();
}

/// While a termination signal is deferred it does not kill this process; it
/// is recorded, and makes a stop skip what is left of the `SIGTERM` grace.
/// Only one deferral can be installed, and dropping it restores the default.
#[test]
fn a_deferred_termination_signal_is_recorded_and_hurries_the_stop() {
    let deferral = TerminationDeferral::install().expect("install");
    assert_eq!(
        TerminationDeferral::install().expect_err("a second one").kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(deferral.requested(), None);
    // SAFETY: raise(3) with the handler installed above.
    assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
    assert_eq!(
        deferral.requested(),
        Some(libc::SIGTERM),
        "recorded, and this process lives"
    );
    // SAFETY: as above.
    assert_eq!(unsafe { libc::raise(libc::SIGHUP) }, 0);
    assert_eq!(
        deferral.watch().requested(),
        Some(libc::SIGTERM),
        "the first one is kept"
    );

    let dir = tempfile::tempdir().expect("temp dir");
    let mut child = trapping_shell(dir.path(), "trap '' TERM");
    let group = child.id();
    let watch = deferral.watch();
    let escalation = Escalation {
        term_grace: Duration::from_secs(60),
        ..quick()
    };
    let started = Instant::now();
    let report = ProcessTree::of_this_process().stop(&in_group(group), &escalation, &|| {
        watch.requested().is_some()
    });
    assert!(report.hurried, "{report:?}");
    assert!(report.killed.contains(&group), "{report:?}");
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    let _ = child.wait();

    drop(deferral);
    assert_eq!(watch.requested(), None);
    // SAFETY: querying the current disposition only.
    let restored = unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGTERM, std::ptr::null(), &mut current);
        current.sa_sigaction
    };
    assert_eq!(restored, libc::SIG_DFL, "SIGTERM's default action is back");
}

/// The environment variable that turns [`non_dumpable_helper`] into a helper
/// process: the descriptor to report readiness on.
const HELPER_READY_FD: &str = "AH_PROCESS_TREE_TEST_NON_DUMPABLE_READY_FD";

/// Not a test by itself: run with [`HELPER_READY_FD`] set (by
/// [`spawn_non_dumpable`]), it makes its process non-dumpable, says so, and
/// waits to be killed.
#[test]
fn non_dumpable_helper() {
    let Some(fd) = std::env::var(HELPER_READY_FD).ok().and_then(|fd| fd.parse::<i32>().ok()) else {
        return;
    };
    // SAFETY: prctl and write with integer/byte arguments.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        libc::write(fd, b"r".as_ptr().cast(), 1);
        loop {
            libc::pause();
        }
    }
}

/// Fork a non-dumpable process: in this process's own namespaces, or — with
/// `own_namespaces` false — in a user and mount namespace of its own, where it
/// executes this test binary's [`non_dumpable_helper`] (memory created inside
/// that user namespace, as a session's processes have). `None` when the
/// namespaces cannot be created here.
fn spawn_non_dumpable(own_namespaces: bool) -> Option<i32> {
    let exe = std::env::current_exe().expect("test binary");
    let mut fds = [0; 2];
    // SAFETY: pipe2 into a valid array.
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    let [read_end, write_end] = fds;
    // Everything the child needs is prepared before the fork.
    let path = CString::new(exe.as_os_str().as_encoded_bytes()).expect("path");
    let args: Vec<CString> = [
        exe.to_string_lossy().as_ref(),
        "--exact",
        "linux::process_tree::tests::non_dumpable_helper",
        "--nocapture",
    ]
    .iter()
    .map(|arg| CString::new(*arg).expect("arg"))
    .collect();
    let mut argv: Vec<*const libc::c_char> = args.iter().map(|arg| arg.as_ptr()).collect();
    argv.push(std::ptr::null());
    let mut env: Vec<CString> = std::env::vars_os()
        .filter(|(key, _)| key != HELPER_READY_FD)
        .map(|(key, value)| {
            let mut pair = key.into_encoded_bytes();
            pair.push(b'=');
            pair.extend(value.into_encoded_bytes());
            CString::new(pair).expect("env")
        })
        .collect();
    env.push(CString::new(format!("{HELPER_READY_FD}=3")).expect("env"));
    let mut envp: Vec<*const libc::c_char> = env.iter().map(|pair| pair.as_ptr()).collect();
    envp.push(std::ptr::null());

    // SAFETY: the child only makes async-signal-safe calls before it executes
    // or exits.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        // SAFETY: async-signal-safe calls only, on prepared data.
        unsafe {
            if own_namespaces {
                libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
                libc::write(write_end, b"r".as_ptr().cast(), 1);
                loop {
                    libc::pause();
                }
            }
            if libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) != 0 {
                libc::write(write_end, b"e".as_ptr().cast(), 1);
                libc::_exit(1);
            }
            libc::dup2(write_end, 3);
            libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr());
            libc::write(write_end, b"x".as_ptr().cast(), 1);
            libc::_exit(1);
        }
    }
    // SAFETY: closing our copy of the write end; reading one byte.
    let mut ready = [0u8; 1];
    unsafe {
        libc::close(write_end);
        assert_eq!(
            libc::read(read_end, ready.as_mut_ptr().cast(), 1),
            1,
            "child reported"
        );
        libc::close(read_end);
    }
    match ready[0] {
        b'r' => Some(pid),
        b'e' => {
            // SAFETY: reap the child that could not unshare.
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
            None
        }
        other => panic!("the helper failed to start ({})", other as char),
    }
}

/// The selection of a launcher whose session runs in its own mount namespace
/// takes exactly the processes in another one. A non-dumpable process in this
/// process's own namespaces cannot be inspected at all — it is a helper of
/// the launcher, never the session's — and is left alone; a non-dumpable
/// process of the session is still inspected and stopped.
#[test]
fn only_processes_in_other_mount_namespaces_are_selected_even_when_non_dumpable() {
    let host = spawn_non_dumpable(true).expect("a non-dumpable host process");
    let Some(session) = spawn_non_dumpable(false) else {
        // SAFETY: kill and reap our own child.
        unsafe {
            libc::kill(host, libc::SIGKILL);
            libc::waitpid(host, std::ptr::null_mut(), 0);
        }
        ci_skip_tracker::skip_void!(
            "unprivileged user and mount namespaces are unavailable; the test runs a process \
             in namespaces of its own"
        );
    };
    let own = MountNamespace::of_this_process().expect("own namespace");
    let tree = ProcessTree::of_this_process();
    let listed = tree.living_descendants();
    let find = |pid| listed.iter().find(|d| d.pid == pid).expect("listed");
    assert_eq!(
        find(host).mount_namespace(),
        None,
        "the host process cannot be inspected"
    );
    let session_namespace = find(session).mount_namespace().expect("the session process can");
    assert_ne!(session_namespace, own);

    let in_view = outside_mount_namespace(own);
    let report = tree.stop(
        &|d| (d.pid == host || d.pid == session) && in_view(d),
        &quick(),
        &never,
    );
    assert_eq!(report.terminated, vec![session as u32], "{report:?}");
    assert!(report.remaining.is_empty(), "{report:?}");
    assert!(alive(host as u32), "the host process was left alone");
    // SAFETY: kill and reap our own children.
    unsafe {
        libc::kill(host, libc::SIGKILL);
        libc::waitpid(host, std::ptr::null_mut(), 0);
        libc::waitpid(session, std::ptr::null_mut(), 0);
    }
}

/// Orphans adopted while the session runs are reaped once they exit, so they
/// do not pile up as zombies; the child the caller waits for itself is never
/// taken from it.
#[test]
fn adopted_orphans_are_reaped_and_own_children_are_not() {
    become_subreaper().expect("become a subreaper");
    let dir = tempfile::tempdir().expect("temp dir");
    let orphan_file = dir.path().join("orphan-pid");
    let mut own = shell(&format!(
        "sleep 1 & echo $! > {orphan}.tmp && mv {orphan}.tmp {orphan}; sleep 0.2",
        orphan = orphan_file.display()
    ));
    let group = own.id();
    let reaper = OrphanReaper::start(in_group(group), Duration::from_millis(20)).expect("start");
    reaper.own_child(group);
    // The orphan's parent is the shell until the shell exits.
    let orphan = read_pid(&orphan_file);
    // The shell exits long before the orphan does, and is left unreaped here
    // all the while: the reaper has every chance to take it, and must not.
    wait_until("the orphan is reaped", || reaper.reaped() == 1);
    let status = own.wait().expect("the caller still reaps its own child");
    assert!(status.success(), "{status:?}");
    assert!(
        !Path::new(&format!("/proc/{orphan}")).exists(),
        "the orphan is gone, not a zombie"
    );
    assert_eq!(reaper.stop(), 1);
}
