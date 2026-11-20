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

use super::*;
use crate::walk::Refusal;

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
    }
}

/// No deferral to hurry the stop.
const NEVER: Option<&DeferralWatch> = None;

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn alive(pid: u32) -> bool {
    walk::read_stat(pid as i32).is_some_and(|stat| !stat.zombie)
}

/// The state letter `/proc/<pid>/stat` shows (the main thread's).
fn state(pid: i32) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().next()?.chars().next()
}

fn read_pid(path: &Path) -> u32 {
    wait_until("the pid file is written", || {
        std::fs::read_to_string(path).is_ok_and(|text| text.ends_with('\n'))
    });
    std::fs::read_to_string(path).expect("pid file").trim().parse().expect("a pid")
}

/// A leftover that ignores `SIGTERM` outlives the `SIGTERM` grace and is
/// stopped by `SIGKILL`.
#[test]
#[serial_test::parallel(process_state)]
fn a_leftover_that_ignores_sigterm_is_killed_after_the_grace() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut child = trapping_shell(dir.path(), "trap '' TERM");
    let group = child.id();
    let started = Instant::now();
    let report = ProcessTree::of_this_process().stop(&in_group(group), &quick(), NEVER);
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
#[serial_test::parallel(process_state)]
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
    wait_until("the shell is stopped", || state(group as i32) == Some('T'));
    let escalation = Escalation {
        term_grace: Duration::from_secs(15),
        ..quick()
    };
    // Captured BEFORE the stop, because this is the exact input
    // `wait_for_exit` uses to decide whether to watch this member's pidfd.
    // When this assertion fired on a self-hosted runner the message read only
    // "25.001299642s", which is the symptom and nothing else; the elapsed time
    // alone cannot distinguish "the exit was noticed late" from "the shell was
    // slow to die", and the two want opposite fixes.
    let probed = walk::probe(group as i32);
    let restricted = walk::proc_restricted();
    let started = Instant::now();
    let report = ProcessTree::of_this_process().stop(&in_group(group), &escalation, NEVER);
    assert!(report.killed.is_empty(), "it needed SIGKILL: {report:?}");
    assert!(report.remaining.is_empty(), "{report:?}");
    assert!(marker.exists(), "its SIGTERM trap ran");
    // What the stop DID is asserted above and holds on every host: the shell
    // got its CONT with its TERM, ran its handler, and nothing had to KILL it.
    //
    // How long it took to notice is a different claim, and on a `hidepid`
    // `/proc` it is unreachable by construction rather than slow. `walk::list`
    // answers `Listing::Partial` whenever `proc_restricted()`, `remember_where`
    // latches `members_lost` on the first `Partial`, nothing clears it, and
    // `RetirementState::Complete` requires `!members_lost` -- so the loop runs
    // to both deadlines and the elapsed time is `term_grace + kill_grace` to
    // the millisecond. `retirement.rs`'s
    // `retirement_cont_delivers_pending_term...` reached the same wall and
    // settled it the same way: assert the REASON the conclusion is out of
    // reach, not the conclusion.
    //
    // And the latch is deliberate, not a defect to route around.
    // `ah-plugin-host`'s `process::tests::namespace` builds a `hidepid`
    // `/proc` and asserts exactly it (review item RR4-1): "the walk never
    // calls such a listing complete -- so a kill is answered 'unconfirmed'
    // and a retirement is never reported clean under it, EVEN FOR A TREE THAT
    // DID DIE". A tree cannot be called dead through a listing this process
    // is not allowed to trust, and the 25 seconds is that rule's price.
    //
    // To exercise this by hand, use that pattern and the job built for it --
    // those tests remount their own namespace's `/proc` and CI runs them in
    // `sandbox-isolation`, whose prerequisite check verifies
    // `unshare -Urmn --pid --fork --mount-proc` first. A quick one-off is
    //
    //   unshare --user --map-root-user --mount --pid --fork --mount-proc \
    //     bash -c 'mount -o remount,hidepid=2 /proc; <this test binary>'
    //
    // which is how this was pinned on 2026-11-02: plain `/proc` ok three for
    // three, `hidepid=invisible` 25.0009s / 25.0011s / 25.0023s before this
    // change and ok at 25.02s after. Whether paying both graces is the right
    // price on such a host is a question for the containment spec, not a bug;
    // see `issues/2026-10-13-a-restricted-proc-makes-every-leftover-stop-take-both-grace-periods.org`.
    if restricted {
        assert!(
            started.elapsed() >= escalation.term_grace,
            "a restricted /proc cannot complete retirement, so the stop should \
             have run to its deadlines; it took {:?}, probe before the stop: \
             {probed:?}",
            started.elapsed()
        );
    } else {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?} (term_grace {:?} + kill_grace {:?} = {:?}); \
             probe before the stop: {probed:?}, /proc restricted: {restricted}",
            started.elapsed(),
            escalation.term_grace,
            escalation.kill_grace,
            escalation.term_grace + escalation.kill_grace
        );
    }
    assert_eq!(child.wait().expect("reap").code(), Some(0));
}

/// A process that appears while the leftovers are being stopped — here one
/// the leftover starts from its `SIGTERM` trap, orphaned at once — is
/// stopped too. It stays a descendant because this process is a subreaper.
///
/// The trap resets its own `TERM` disposition before it forks: the stop may
/// see (and ask) the late process between its fork and its exec, and a child
/// that still carried the shell's catching handler then would lose that
/// `SIGTERM` (the shell clears inherited traps only after the fork) and be
/// killed at the end of the grace instead.
#[test]
#[serial_test::serial(process_state)]
fn a_process_started_during_the_grace_is_stopped_too() {
    let _adoption = Subreaper::acquire().expect("become a subreaper");
    let dir = tempfile::tempdir().expect("temp dir");
    let late = dir.path().join("late-pid");
    let mut child = trapping_shell(
        dir.path(),
        &format!(
            "trap 'trap - TERM; sleep 60 & echo $! > {late}.tmp && mv {late}.tmp {late}; exit 0' TERM",
            late = late.display()
        ),
    );
    let group = child.id();
    let escalation = Escalation {
        term_grace: Duration::from_secs(15),
        ..quick()
    };
    let report = ProcessTree::of_this_process().stop(&in_group(group), &escalation, NEVER);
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
#[serial_test::parallel(process_state)]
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
    wait_until("the main thread has exited", || state(pid) == Some('Z'));
    let found = ProcessTree::of_this_process()
        .living_descendants()
        .into_iter()
        .find(|d| d.pid == pid);
    let found = found.expect("listed as a living descendant");
    let task = walk::living_task(pid).expect("a running thread");
    assert_ne!(task, pid, "found through its running thread");
    assert!(
        found.mount_namespace().is_some(),
        "its namespace is read through that thread"
    );
    let report = ProcessTree::of_this_process().stop(&|d| d.pid == pid, &quick(), NEVER);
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
#[serial_test::parallel(process_state)]
fn a_signal_never_reaches_a_process_that_is_not_the_listed_one() {
    let mut child = shell("while :; do sleep 0.05; done");
    let pid = child.id() as i32;
    wait_until("the shell runs", || alive(pid as u32));
    let listed = ProcessTree::of_this_process()
        .living_descendants()
        .into_iter()
        .find(|d| d.pid == pid)
        .expect("listed");
    let me = std::process::id() as i32;
    let mut guard = Guard::new(me, walk::start_time(me).expect("own start time")).expect("guard");
    let successor = Entry::identified(pid, listed.start_time + 1);
    assert_eq!(
        guard.send(&successor, libc::SIGKILL),
        Err(Refusal::Gone),
        "not the listed process"
    );
    std::thread::sleep(Duration::from_millis(100));
    assert!(alive(pid as u32), "the process was not signalled");
    assert_eq!(
        guard.send(&Entry::identified(pid, listed.start_time), libc::SIGKILL),
        Ok(())
    );
    let _ = child.wait();
}

/// While a termination signal is deferred it does not kill this process; it
/// is recorded, and makes a stop skip what is left of the `SIGTERM` grace.
/// Only one deferral can be installed, and dropping it restores the default.
#[test]
#[serial_test::serial(process_state)]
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
    let report = ProcessTree::of_this_process().stop(&in_group(group), &escalation, Some(&watch));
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
#[serial_test::parallel(process_state)]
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
#[serial_test::parallel(process_state)]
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
    // Both assertions below require this process to be able to READ a
    // non-dumpable process's `/proc/<pid>/stat`: the host must be listed and
    // uninspectable, the session listed and inspectable. A `/proc` carrying
    // `hidepid`, an LSM, or a MAC policy may refuse that read, which is
    // `walk::Probe::Hidden` -- and `Walker` records such a process by leaving
    // it OUT of the listing and marking the listing `Partial`, exactly as its
    // module docs say ("a listing that holds one is partial on every
    // platform"). `find`'s `expect("listed")` would then fire on a premise
    // that is ABSENT, which reads as a defect in the selection and is not one.
    //
    // `living_descendants` drops the `Listing` verdict, so the premise is
    // checked here per process instead. Measured: both reads succeed on a
    // NixOS workstation, and on the self-hosted `gpu-server-001` runner this
    // test fails at `expect("listed")` while the same binary passes locally.
    if let Some(hidden) = [(host, "host"), (session, "session")]
        .into_iter()
        .find(|(pid, _)| !matches!(walk::probe(*pid), walk::Probe::Live(_)))
        .map(|(_, which)| which)
    {
        // SAFETY: kill and reap our own children.
        unsafe {
            libc::kill(host, libc::SIGKILL);
            libc::waitpid(host, std::ptr::null_mut(), 0);
            libc::kill(session, libc::SIGKILL);
            libc::waitpid(session, std::ptr::null_mut(), 0);
        }
        let reason = format!(
            "this process may not read a non-dumpable process's /proc entry -- the {hidden} \
             process probes as hidden rather than live, so it is absent from the listing and \
             the listing is partial; this test asserts which of two non-dumpable processes is \
             inspectable, which presupposes both can be listed"
        );
        ci_skip_tracker::skip_void!(reason.as_str());
    }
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
        NEVER,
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
#[serial_test::serial(process_state)]
fn adopted_orphans_are_reaped_and_own_children_are_not() {
    let _adoption = Subreaper::acquire().expect("become a subreaper");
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

/// An orphan that exits before a pass has seen it alive is reaped too: the
/// selection is made on the zombie. The reaper used to select orphans only
/// while they were alive, so this one stayed a zombie until the launcher
/// exited.
#[test]
#[serial_test::serial(process_state)]
fn an_orphan_that_exits_before_a_pass_sees_it_is_reaped() {
    let _adoption = Subreaper::acquire().expect("become a subreaper");
    let dir = tempfile::tempdir().expect("temp dir");
    let orphan_file = dir.path().join("orphan-pid");
    let gone = dir.path().join("parent-gone");
    // Both halves of the premise hold by construction here, not by a race.
    // The middle `sh` forks the orphan, records its PID and exits, so the
    // orphan is adopted while it is still alive and cannot be reaped by the
    // shell that started it; only then does the outer shell -- which waited
    // for that middle one -- create `parent-gone`, which is what the orphan
    // is waiting for, so it exits only once it is already this process's
    // child. And the reaper is started afterwards, so no pass can have seen
    // it alive.
    //
    // What this replaces was a 50 ms sleep that had to outlast an `echo` and
    // a `mv`, and a reaper started before it: on the x86_64-linux shard of
    // 0e65b8fd1b nothing was reaped in 20 s (40 passes). That interleaving
    // was not reproduced -- 100 runs of this fixture, and 100 of a faithful
    // replay of a pass against the same kernel surface, all reaped on a host
    // at load 78 of 32 threads -- so this is the removal of a timing
    // assumption, not a diagnosed fix.
    let mut own = shell(&format!(
        "sh -c 'while [ ! -e {gone} ]; do sleep 0.01; done & \
         echo $! > {orphan}.tmp && mv {orphan}.tmp {orphan}'; \
         touch {gone}; sleep 30",
        gone = gone.display(),
        orphan = orphan_file.display()
    ));
    let group = own.id();
    let orphan = read_pid(&orphan_file);
    wait_until("the orphan has exited", || !alive(orphan));
    let reaper = OrphanReaper::start(in_group(group), Duration::from_millis(500)).expect("start");
    reaper.own_child(group);
    wait_until("the orphan is reaped", || reaper.reaped() == 1);
    assert!(
        !Path::new(&format!("/proc/{orphan}")).exists(),
        "the orphan is gone, not a zombie"
    );
    let _ = own.kill();
    let _ = own.wait();
    assert_eq!(reaper.stop(), 1);
}

/// With a launcher's selection (a user namespace other than its own), a child
/// the launcher started itself is never reaped — not even one forked by a
/// thread that has since exited, which the kernel re-parents to the main
/// thread like an orphan — so its owner's `wait` still finds it.
#[test]
#[serial_test::serial(process_state)]
fn a_child_started_by_this_process_is_never_reaped_even_unnamed() {
    let _adoption = Subreaper::acquire().expect("become a subreaper");
    let own = UserNamespace::of_this_process().expect("own user namespace");
    let reaper =
        OrphanReaper::start(outside_user_namespace(own), Duration::from_millis(20)).expect("start");
    let mut named = shell("sleep 30");
    reaper.own_child(named.id());
    let mut unnamed = std::thread::spawn(|| Command::new("true").spawn().expect("spawn true"))
        .join()
        .expect("spawning thread");
    let pid = unnamed.id() as i32;
    wait_until("the unnamed child has exited", || state(pid) == Some('Z'));
    // Many passes.
    std::thread::sleep(Duration::from_millis(300));
    let status = unnamed.wait().expect("the owner still reaps its own child");
    assert!(status.success(), "{status:?}");
    assert_eq!(reaper.stop(), 0);
    let _ = named.kill();
    let _ = named.wait();
}
