// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The lowest layer of the launch's wait: the forwarding rule as a table,
//! the exit-code and run-end mapping, [`StopSignalListener`] reading real
//! signals this test process sends itself, and [`wait_for_adopted_agent`]
//! against a real child process.
//!
//! No mocks. The child is a real `/bin/sh` that notes every signal it
//! receives; what the waiter receives is fed through its channel, in the
//! form [`StopSignalListener`] produces from a real signal (which
//! `test_the_listener_reads_each_signal_s_origin` checks, and the
//! launcher-commands e2e tests exercise against a real `ah agent start`).

use super::*;
use ah_process_output::ReliableWaitWithOutput;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const GROUP: libc::pid_t = 999_000;
const OTHER_GROUP: libc::pid_t = 999_100;

/// Where this test process sits: the position the waiter forwards from.
fn here() -> LaunchPosition {
    LaunchPosition::current()
}

fn sent(signal: libc::c_int) -> ReceivedSignal {
    from(signal, SignalOrigin::Sent)
}

fn from(signal: libc::c_int, origin: SignalOrigin) -> ReceivedSignal {
    ReceivedSignal {
        signal,
        origin,
        sender: 0,
    }
}

/// The forwarding rule, case by case: anything sent with `kill(2)` is
/// forwarded; a tree-wide stop (the supervisor's retirement) is not; a
/// terminal's signal is not when the agent shares the launch's
/// foreground group, and is when it left it — and a hangup always is from
/// a launch that leads its session (the kernel sends it the leader
/// alone); with no origin (macOS) only `SIGINT` follows the group rule.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[test]
#[serial_test::parallel(env)]
fn test_a_signal_the_agent_received_by_itself_is_not_forwarded() {
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        for leads in [false, true] {
            assert!(
                !agent_already_received(sent(signal), GROUP, GROUP, leads),
                "kill(2) of the launch: forwarded"
            );
        }
        // A tree-wide stop: queued with the mark on Linux, a kill(2) by the
        // supervisor on macOS; either way it reached the agent too.
        for group in [GROUP, OTHER_GROUP] {
            assert!(
                agent_already_received(from(signal, SignalOrigin::TreeWide), group, GROUP, false),
                "a tree-wide stop reaches the agent wherever its group is"
            );
        }
        #[cfg(target_os = "linux")]
        {
            assert!(
                agent_already_received(from(signal, SignalOrigin::Kernel), GROUP, GROUP, false),
                "the terminal's: the agent shares the foreground group"
            );
            assert!(
                !agent_already_received(
                    from(signal, SignalOrigin::Kernel),
                    OTHER_GROUP,
                    GROUP,
                    false
                ),
                "the terminal's, to an agent that left the group: forwarded"
            );
        }
    }
    #[cfg(target_os = "linux")]
    {
        assert!(
            !agent_already_received(from(libc::SIGHUP, SignalOrigin::Kernel), GROUP, GROUP, true),
            "a hangup reaches only the session leader: forwarded by a leading launch"
        );
        assert!(
            agent_already_received(from(libc::SIGINT, SignalOrigin::Kernel), GROUP, GROUP, true),
            "a Ctrl-C reaches the whole foreground group, leader or not"
        );
    }
    assert!(agent_already_received(
        from(libc::SIGINT, SignalOrigin::Unknown),
        GROUP,
        GROUP,
        false
    ));
    assert!(!agent_already_received(
        from(libc::SIGINT, SignalOrigin::Unknown),
        OTHER_GROUP,
        GROUP,
        false
    ));
    for signal in [libc::SIGTERM, libc::SIGHUP] {
        assert!(!agent_already_received(
            from(signal, SignalOrigin::Unknown),
            GROUP,
            GROUP,
            false
        ));
    }
}

/// A `siginfo_t` as `rt_sigqueueinfo` takes it: header, `si_pid`,
/// `si_uid`, `si_value` (64-bit layout).
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
#[repr(C)]
struct Queued {
    signo: libc::c_int,
    errno: libc::c_int,
    code: libc::c_int,
    pad: libc::c_int,
    pid: libc::pid_t,
    uid: libc::uid_t,
    value: usize,
    rest: [u8; 96],
}

/// Send this thread `signal` with the given `si_code` and `si_value`
/// (`rt_tgsigqueueinfo(2)` lets a thread give a signal it sends itself
/// any `si_code`, `SI_KERNEL` included).
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn queue_to_self(signal: libc::c_int, code: libc::c_int, value: usize) {
    let mut info = Queued {
        signo: signal,
        errno: 0,
        code,
        pad: 0,
        // SAFETY: plain syscalls.
        pid: unsafe { libc::getpid() },
        uid: unsafe { libc::getuid() },
        value,
        rest: [0; 96],
    };
    // SAFETY: a siginfo-sized buffer, sent to the calling thread.
    let sent = unsafe {
        libc::syscall(
            libc::SYS_rt_tgsigqueueinfo,
            libc::getpid(),
            libc::gettid(),
            signal,
            &mut info as *mut Queued,
        )
    };
    assert_eq!(sent, 0, "{}", std::io::Error::last_os_error());
}

/// Through the real handler: a `kill(2)` of this process reads as sent
/// (with its sender), a terminal's signal as the kernel's, a tree-wide
/// stop as marked and an unmarked queued signal as sent — one record per
/// delivery, and the process does not die by any of them.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
#[tokio::test]
// Signals this whole test process and changes its signal handling, which
// every test shares under a plain `cargo test`: runs alone (`serial(env)`,
// see `crate::test_env`), so no concurrent test spawns a child that inherits
// a disposition set here or has its own listener take these signals.
#[serial_test::serial(env)]
async fn test_the_listener_reads_each_signal_s_origin() {
    assert_eq!(
        std::mem::size_of::<Queued>(),
        std::mem::size_of::<libc::siginfo_t>()
    );
    let (listener, mut signals) = StopSignalListener::install().expect("install");
    // SAFETY: plain syscalls; the actions are installed.
    let me = unsafe { libc::getpid() };
    unsafe { libc::kill(me, libc::SIGTERM) };
    let received = tokio::time::timeout(Duration::from_secs(10), signals.recv())
        .await
        .expect("a record in time")
        .expect("the listener runs");
    assert_eq!(
        received,
        ReceivedSignal {
            signal: libc::SIGTERM,
            origin: SignalOrigin::Sent,
            sender: me
        }
    );
    for (signal, code, value, origin) in [
        (libc::SIGINT, libc::SI_KERNEL, 0, SignalOrigin::Kernel),
        (
            libc::SIGTERM,
            libc::SI_QUEUE,
            ah_proc_contain::walk::TREE_SIGNAL,
            SignalOrigin::TreeWide,
        ),
        (libc::SIGHUP, libc::SI_QUEUE, 7, SignalOrigin::Sent),
    ] {
        queue_to_self(signal, code, value);
        let received = tokio::time::timeout(Duration::from_secs(10), signals.recv())
            .await
            .expect("a record in time")
            .expect("the listener runs");
        assert_eq!(
            (received.signal, received.origin),
            (signal, origin),
            "si_code {code}, si_value {value:#x}"
        );
    }
    drop(listener);
}

/// The launch's exit code is the agent's own: its code, or `128 +
/// signal` when it died by one — never the signal the launch received.
/// A run a stop signal ended reads as that signal: `stopped` for a
/// `SIGINT`, `interrupted` for a `SIGTERM` or a `SIGHUP`; one nobody
/// stopped is `completed` when it succeeded and `interrupted` otherwise
/// (a signal death, NI-OD5, or a non-zero exit, NI-M7 (2)).
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[test]
#[serial_test::parallel(env)]
fn test_waited_agent_exit_code_is_the_agents_own() {
    use crate::session_priority::AdoptedRunEnd;
    let waited = |raw: i32, stop_signal: Option<libc::c_int>| WaitedAgent {
        status: ExitStatus::from_raw(raw),
        stop_signal,
        settled: false,
        exec_equivalent: true,
    };
    // `from_raw` takes a wait(2) status: `code << 8`, or the signal.
    let exited_3 = waited(3 << 8, Some(libc::SIGINT));
    assert_eq!(exited_3.exit_code(), 3, "the agent's code after SIGINT");
    assert_eq!(exited_3.end(), AdoptedRunEnd::Stopped);
    let killed_by_term = waited(libc::SIGTERM, Some(libc::SIGTERM));
    assert_eq!(killed_by_term.exit_code(), 128 + libc::SIGTERM);
    let killed_by_int = waited(libc::SIGINT, Some(libc::SIGINT));
    assert_eq!(killed_by_int.exit_code(), 128 + libc::SIGINT);
    let exited_0_after_term = waited(0, Some(libc::SIGTERM));
    assert_eq!(exited_0_after_term.exit_code(), 0);
    // NI-M7 (1): a `SIGTERM` (a reboot, a logout) is not a stop anybody
    // decided either.
    assert_eq!(exited_0_after_term.end(), AdoptedRunEnd::Interrupted);
    assert_eq!(killed_by_term.end(), AdoptedRunEnd::Interrupted);
    assert_eq!(waited(0, None).end(), AdoptedRunEnd::Succeeded);
    assert_eq!(waited(0, None).exit_code(), 0);
    // NI-OD5: a hangup (the launch lost its terminal) is not a stop anybody
    // decided, whatever the agent then did.
    assert_eq!(
        waited(0, Some(libc::SIGHUP)).end(),
        AdoptedRunEnd::Interrupted
    );
    assert_eq!(
        waited(libc::SIGHUP, Some(libc::SIGHUP)).end(),
        AdoptedRunEnd::Interrupted
    );
    // NI-M7 (2): a non-zero exit no stop explains is a crash, `interrupted`.
    assert_eq!(waited(7 << 8, None).end(), AdoptedRunEnd::Interrupted);
    assert_eq!(waited(7 << 8, None).exit_code(), 7);
    // NI-OD5 (S5): an agent that died by a signal this launch did not send
    // (the OOM killer's SIGKILL, a SIGSEGV) lost its execution, as the
    // recorder reads the same death: `interrupted`, not `failed`.
    assert_eq!(
        waited(libc::SIGKILL, None).end(),
        AdoptedRunEnd::Interrupted
    );
    assert_eq!(
        waited(libc::SIGSEGV | 0x80, None).end(),
        AdoptedRunEnd::Interrupted
    );
}

/// A real child that notes each signal it receives in `<dir>/signals`
/// and exits on the first `SIGTERM` / `SIGHUP` / `SIGINT` with
/// `exit_code` after `linger` seconds (so a second delivery would still be
/// noted), or after 30 s on its own with 0.
struct NotingChild {
    dir: tempfile::TempDir,
    child: tokio::process::Child,
}

impl NotingChild {
    async fn spawn(on_signal: &str, linger: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let signals = dir.path().join("signals");
        let ready = dir.path().join("ready");
        let note = |name: &str| {
            format!(
                "trap 'echo {name} >> \"{signals}\"; got=1' {name}",
                signals = signals.display()
            )
        };
        let script = [
            note("TERM"),
            note("HUP"),
            note("INT"),
            "got=0".to_string(),
            format!("touch \"{}\"", ready.display()),
            // Short sleeps in the foreground keep the shell responsive: a
            // trap runs once the current sleep ends.
            "i=0; while [ $got = 0 ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done".to_string(),
            format!("[ $got = 1 ] && {{ sleep {linger}; {on_signal}; }}"),
            "exit 0".to_string(),
        ]
        .join("\n");
        let child = tokio::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .kill_on_drop(true)
            .spawn()
            .expect("spawn the noting child");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the child did not start"
            );
            // Waiting on the child's traps to be installed.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Self { dir, child }
    }

    fn signals(&self) -> Vec<String> {
        read_lines(&self.dir.path().join("signals"))
    }

    /// Wait until the child has noted `count` signals: its traps have
    /// run, so a further delivery of the same signal is a separate one
    /// (a standard signal sent while another is still pending merges
    /// with it and could not be counted). Only the Linux tests use it.
    #[cfg(target_os = "linux")]
    async fn wait_noted(&self, count: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while self.signals().len() < count {
            assert!(
                std::time::Instant::now() < deadline,
                "the child noted no signal"
            );
            // Waiting on the child's trap to run.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn read_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// A settle callback that counts its calls.
fn counting_settle() -> (
    Arc<AtomicUsize>,
    impl FnOnce(crate::session_priority::AdoptedRunEnd) -> std::future::Ready<()>,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    (calls, move |_end| {
        counted.fetch_add(1, Ordering::SeqCst);
        std::future::ready(())
    })
}

const FAST: StopGrace = StopGrace {
    settle: Duration::from_millis(300),
    exit: Duration::from_secs(3),
};

fn log_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{name}-{}.log", uuid::Uuid::new_v4()))
}

/// A `SIGTERM` sent to the launch alone (`kill(2)`) is forwarded to the
/// agent exactly once; the agent's own status
/// (here `exit 143` from its trap) is the launch's; the row is settled
/// once.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_wait_forwards_a_sigterm_sent_to_the_launch_alone_once() {
    let log = log_path("test_wait_forwards_a_sigterm_sent_to_the_launch_alone_once");
    let mut agent = NotingChild::spawn("exit 143", "0.5").await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(sent(libc::SIGTERM)).expect("queue");
    let (calls, settle) = counting_settle();
    let waited = wait_for_adopted_agent(&mut agent.child, &mut rx, FAST, here(), settle)
        .await
        .expect("wait");
    std::fs::write(&log, format!("{waited:?} {:?}", agent.signals())).ok();
    assert_eq!(agent.signals(), vec!["TERM"], "see {}", log.display());
    assert_eq!(waited.exit_code(), 143);
    assert_eq!(waited.stop_signal, Some(libc::SIGTERM));
    assert!(waited.settled);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// A tree-wide `SIGTERM` — the recorder's supervisor retiring the whole
/// tree, which signals the agent itself — is not forwarded: the agent
/// receives it once, from the sender. Here the test signals the agent
/// directly, as the supervisor does, and hands the waiter the copy the
/// launch would have received.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(target_os = "linux")]
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_wait_does_not_forward_a_tree_wide_sigterm() {
    let log = log_path("test_wait_does_not_forward_a_tree_wide_sigterm");
    let mut agent = NotingChild::spawn("exit 143", "0.5").await;
    let agent_pid = agent.child.id().expect("pid") as libc::pid_t;
    // SAFETY: a plain signal to this test's own child.
    unsafe { libc::kill(agent_pid, libc::SIGTERM) };
    agent.wait_noted(1).await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(from(libc::SIGTERM, SignalOrigin::TreeWide)).expect("queue");
    let (calls, settle) = counting_settle();
    let waited = wait_for_adopted_agent(&mut agent.child, &mut rx, FAST, here(), settle)
        .await
        .expect("wait");
    std::fs::write(&log, format!("{waited:?} {:?}", agent.signals())).ok();
    assert_eq!(agent.signals(), vec!["TERM"], "see {}", log.display());
    assert_eq!(waited.exit_code(), 143);
    assert_eq!(
        waited.end(),
        crate::session_priority::AdoptedRunEnd::Interrupted
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// An agent that ignores a stop signal is settled after the settle grace
/// while it still runs, then killed after the exit grace; the launch exits
/// `128 + SIGKILL`, as the agent's own status says.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_wait_settles_then_kills_an_agent_that_outlives_the_grace() {
    let log = log_path("test_wait_settles_then_kills_an_agent_that_outlives_the_grace");
    // Notes the signal, then keeps running for 30 s.
    let mut agent = NotingChild::spawn("exec sleep 30", "0").await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(sent(libc::SIGHUP)).expect("queue");
    let settled_after = Arc::new(std::sync::Mutex::new(None));
    let observed = Arc::clone(&settled_after);
    let started = std::time::Instant::now();
    let waited = wait_for_adopted_agent(&mut agent.child, &mut rx, FAST, here(), move |end| {
        *observed.lock().expect("lock") = Some((started.elapsed(), end));
        std::future::ready(())
    })
    .await
    .expect("wait");
    let elapsed = started.elapsed();
    std::fs::write(
        &log,
        format!(
            "{waited:?} {:?} {elapsed:?} {:?}",
            agent.signals(),
            settled_after
        ),
    )
    .ok();
    assert_eq!(agent.signals(), vec!["HUP"], "see {}", log.display());
    let (settled_after, settled_as) = settled_after.lock().expect("lock").expect("settled");
    // NI-OD5: a hangup is a lost terminal, which nobody decided.
    assert_eq!(
        settled_as,
        crate::session_priority::AdoptedRunEnd::Interrupted,
        "see {}",
        log.display()
    );
    assert!(
        settled_after >= FAST.settle && settled_after < FAST.exit,
        "settled while the agent ran, after the settle grace: {settled_after:?}; see {}",
        log.display()
    );
    assert!(
        elapsed >= FAST.exit,
        "killed only after the exit grace: {elapsed:?}"
    );
    assert_eq!(waited.exit_code(), 128 + libc::SIGKILL);
    assert_eq!(waited.stop_signal, Some(libc::SIGHUP));
    assert!(waited.settled);
}

/// `SIGINT`: sent to the launch alone it is forwarded once, and an agent
/// that exits non-zero on it gives the launch its own code (3, not 130)
/// and a `stopped` run; a terminal Ctrl-C (kernel-generated, reaching the
/// agent's group) is not forwarded, and an agent that carries on and then
/// succeeds leaves the run `completed`, unsettled by the waiter.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(target_os = "linux")]
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_wait_forwards_sigint_only_when_the_agent_did_not_get_it() {
    let log = log_path("test_wait_forwards_sigint_only_when_the_agent_did_not_get_it");
    let mut agent = NotingChild::spawn("exit 3", "0.5").await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(sent(libc::SIGINT)).expect("queue");
    let (calls, settle) = counting_settle();
    let waited = wait_for_adopted_agent(&mut agent.child, &mut rx, FAST, here(), settle)
        .await
        .expect("wait");
    std::fs::write(&log, format!("{waited:?} {:?}\n", agent.signals())).ok();
    assert_eq!(agent.signals(), vec!["INT"], "see {}", log.display());
    assert_eq!(waited.exit_code(), 3);
    assert_eq!(waited.stop_signal, Some(libc::SIGINT));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // A terminal Ctrl-C: the agent shares the launch's (this test's)
    // group, so it got its own copy — delivered here by the test, as the
    // terminal would — and the waiter does not add one.
    let mut agent = NotingChild::spawn("exit 0", "0.5").await;
    // SAFETY: a plain signal to this test's own child.
    unsafe { libc::kill(agent.child.id().expect("pid") as libc::pid_t, libc::SIGINT) };
    agent.wait_noted(1).await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(from(libc::SIGINT, SignalOrigin::Kernel)).expect("queue");
    let (calls, settle) = counting_settle();
    let waited = wait_for_adopted_agent(&mut agent.child, &mut rx, FAST, here(), settle)
        .await
        .expect("wait");
    std::fs::write(&log, format!("{waited:?} {:?}\n", agent.signals())).ok();
    assert_eq!(agent.signals(), vec!["INT"], "see {}", log.display());
    assert_eq!(waited.exit_code(), 0);
    assert_eq!(
        waited.stop_signal, None,
        "a turn cancelled by Ctrl-C that then succeeds"
    );
    assert_eq!(
        waited.end(),
        crate::session_priority::AdoptedRunEnd::Succeeded
    );
    assert!(!waited.settled);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// With no signal the agent is waited for and its code returned; nothing
/// is settled by the waiter (the caller settles the outcome).
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_wait_without_a_signal_returns_the_agents_status() {
    let mut child = tokio::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("exit 5")
        .spawn()
        .expect("spawn");
    let (_tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (calls, settle) = counting_settle();
    let waited = wait_for_adopted_agent(&mut child, &mut rx, FAST, here(), settle)
        .await
        .expect("wait");
    assert_eq!(waited.exit_code(), 5);
    assert_eq!(
        waited.end(),
        crate::session_priority::AdoptedRunEnd::Interrupted
    );
    assert!(!waited.settled);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// What the macOS signal handler reads from a delivery. Darwin 25 delivers a
/// `kill(2)` with `si_code` 0 rather than `SI_USER`, and the terminal's
/// signals the same way, and reports `si_pid` 0 for a signal that was
/// pending (measured, `specs/CLI/server.md` § Signals and exit status), so
/// the command supervisor's record decides: a delivery it wrote down for
/// this launch is a tree-wide stop whatever `si_code` and `si_pid` say, and
/// the agent must not be sent a second copy; each entry accounts for one
/// delivery. Any other delivery with `si_code` 0 has no origin (the terminal
/// rule applies); a `SI_USER` one is a `kill(2)`, even one that names the
/// supervisor.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(target_os = "macos")]
#[test]
#[serial_test::parallel(env)]
fn test_a_darwin_delivery_the_supervisor_recorded_reads_as_tree_wide() {
    let delivery = |si_code: libc::c_int, si_pid: libc::pid_t| {
        // SAFETY: `siginfo_t` is plain data, for which all zeroes is valid.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        info.si_signo = libc::SIGTERM;
        info.si_code = si_code;
        info.si_pid = si_pid;
        info
    };
    let record = ah_proc_contain::tree_stops::TreeStopRecord::new().expect("record");
    let stops = ah_proc_contain::tree_stops::TreeStops::new();
    stops.open(Some(record.env().1)).expect("open the record");
    // SAFETY: a plain syscall.
    let me = unsafe { libc::getpid() };
    for (si_code, si_pid) in [(0, 4242), (DARWIN_SI_USER, 4242), (0, 0)] {
        record.note(me, libc::SIGTERM).expect("note");
        assert_eq!(
            siginfo_origin(&delivery(si_code, si_pid), libc::SIGTERM, &stops),
            (SignalOrigin::TreeWide, si_pid),
            "a recorded stop (si_code {si_code}, si_pid {si_pid})"
        );
    }
    assert_eq!(
        siginfo_origin(&delivery(0, 4242), libc::SIGTERM, &stops),
        (SignalOrigin::Unknown, 4242),
        "each entry accounts for one delivery"
    );
    assert_eq!(
        siginfo_origin(&delivery(DARWIN_SI_USER, 4242), libc::SIGTERM, &stops),
        (SignalOrigin::Sent, 4242),
        "a kill(2) not written down is sent to the launch alone, whoever sent it"
    );
    record.note(me, libc::SIGHUP).expect("note");
    assert_eq!(
        siginfo_origin(&delivery(0, 0), libc::SIGTERM, &stops),
        (SignalOrigin::Unknown, 0),
        "an entry for another signal is not this one's"
    );
    let none = ah_proc_contain::tree_stops::TreeStops::new();
    assert_eq!(
        siginfo_origin(&delivery(0, 0), libc::SIGHUP, &none),
        (SignalOrigin::Unknown, 0),
        "with no record, nothing is tree-wide"
    );
}

/// Set in a re-run of
/// [`test_the_darwin_listener_reads_the_supervisors_kill_as_tree_wide`]: the
/// directory the re-run notes its readiness and its records in.
#[cfg(target_os = "macos")]
const DARWIN_LISTENER_PROBE_ENV: &str = "AH_LAUNCH_WAIT_TEST_DARWIN_LISTENER";

/// The macOS listener against real deliveries: a re-run of this test binary
/// stands for a launch whose command supervisor is this test process, which
/// names its record of tree-wide stops in `AH_TREE_STOP_RECORD`. The
/// `SIGTERM` this process writes down and then sends it with `kill(2)` reads
/// as tree-wide, from this process, though Darwin reports its `si_code` as 0;
/// the `SIGHUP` the re-run sends itself is not tree-wide, and names the
/// re-run as its sender; a second `SIGTERM` from this process, not written
/// down, is a stop addressed to the launch alone. The read goes through
/// `start::launch_tree_stop_record`, as an adopted-row launch's does.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(target_os = "macos")]
#[test]
#[serial_test::parallel(env)]
fn test_the_darwin_listener_reads_the_supervisors_kill_as_tree_wide() {
    if let Ok(dir) = std::env::var(DARWIN_LISTENER_PROBE_ENV) {
        // The re-run stands for the launch: it installs the listener, says
        // so, and notes the two deliveries it reads.
        let dir = PathBuf::from(dir);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        runtime.block_on(async {
            let (listener, mut signals) = StopSignalListener::install().expect("install");
            std::fs::write(dir.join("ready"), "").expect("note readiness");
            async fn next(
                signals: &mut tokio::sync::mpsc::UnboundedReceiver<ReceivedSignal>,
            ) -> ReceivedSignal {
                tokio::time::timeout(Duration::from_secs(20), signals.recv())
                    .await
                    .expect("a record in time")
                    .expect("the listener runs")
            }
            let from_supervisor = next(&mut signals).await;
            // SAFETY: a plain signal to this process, whose action is installed.
            unsafe { libc::kill(libc::getpid(), libc::SIGHUP) };
            let from_itself = next(&mut signals).await;
            std::fs::write(dir.join("again"), "").expect("ask for the second stop");
            let addressed = next(&mut signals).await;
            drop(listener);
            let noted = [from_supervisor, from_itself, addressed]
                .iter()
                .map(|received| {
                    format!(
                        "{} {:?} {}\n",
                        received.signal, received.origin, received.sender
                    )
                })
                .collect::<String>();
            let staged = dir.join("records.tmp");
            std::fs::write(&staged, noted).expect("note");
            std::fs::rename(&staged, dir.join("records")).expect("note");
        });
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    // SAFETY: a plain syscall.
    let me = unsafe { libc::getpid() };
    let record = ah_proc_contain::tree_stops::TreeStopRecord::new().expect("record");
    let mut launch = rerun(
        "test_the_darwin_listener_reads_the_supervisors_kill_as_tree_wide",
        &[
            (
                DARWIN_LISTENER_PROBE_ENV,
                dir.path().to_string_lossy().into_owned(),
            ),
            (
                ah_proc_contain::tree_stops::TREE_STOP_RECORD_ENV,
                record.env().1.to_string_lossy().into_owned(),
            ),
        ],
    );
    let launch_pid = launch.id() as libc::pid_t;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !dir.path().join("ready").exists() {
        if std::time::Instant::now() >= deadline {
            let _ = launch.kill();
            let output = launch.reliable_wait_with_output().expect("reap the re-run");
            panic!(
                "the re-run did not install its listener: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        // Waiting on the re-run to install its listener.
        std::thread::sleep(Duration::from_millis(20));
    }
    // The supervisor's tree-wide stop: written down, then sent.
    record.note(launch_pid, libc::SIGTERM).expect("note the stop");
    // SAFETY: a plain signal to this test's own child, whose action is
    // installed.
    unsafe { libc::kill(launch_pid, libc::SIGTERM) };
    // Then a stop addressed to the launch alone, once it asks for it (it has
    // taken the first by then).
    while !dir.path().join("again").exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the re-run did not read the first stop"
        );
        // Waiting on the re-run to read the first two deliveries.
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: as above.
    unsafe { libc::kill(launch_pid, libc::SIGTERM) };
    let output = launch.reliable_wait_with_output().expect("reap the re-run");
    assert!(
        output.status.success(),
        "the re-run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records = std::fs::read_to_string(dir.path().join("records")).expect("the records");
    let lines: Vec<&str> = records.lines().collect();
    assert_eq!(
        lines.first().copied(),
        Some(format!("{} TreeWide {me}", libc::SIGTERM).as_str()),
        "{records}"
    );
    let from_itself = lines.get(1).copied().unwrap_or_default();
    assert!(
        from_itself.starts_with(&format!("{} ", libc::SIGHUP))
            && !from_itself.contains("TreeWide")
            && from_itself.ends_with(&format!(" {launch_pid}")),
        "{records}"
    );
    assert_eq!(
        lines.get(2).copied(),
        Some(format!("{} Unknown {me}", libc::SIGTERM).as_str()),
        "a stop not written down is the launch's alone: {records}"
    );
}

/// Re-run this test binary for the single test `test` (of this module), with
/// `env`: how a test observes what ends a process — a signal death, a
/// parent-death signal — without ending its own.
fn rerun(test: &str, env: &[(&str, String)]) -> std::process::Child {
    let module = module_path!().split_once("::").map_or(module_path!(), |(_, path)| path);
    std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            &format!("{module}::{test}"),
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .envs(env.iter().map(|(key, value)| (key, value)))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("re-run this test binary")
}

/// Set in a re-run of [`test_a_launch_ends_as_its_agent_did`]: the wait(2)
/// status of the agent the re-run ends like.
const EXIT_LIKE_ENV: &str = "AH_LAUNCH_WAIT_TEST_EXIT_LIKE";

/// Raise this process's soft `RLIMIT_CORE` to its hard limit, so that a
/// core-dumping signal it dies by *would* dump a core unless the launch rules
/// that out itself (a test run often starts with the soft limit at 0, which
/// would make "no core" vacuous).
fn allow_core_dumps() {
    // SAFETY: `getrlimit` / `setrlimit` on this process, with valid pointers.
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        assert_eq!(libc::getrlimit(libc::RLIMIT_CORE, &mut limit), 0);
        limit.rlim_cur = limit.rlim_max;
        assert_eq!(libc::setrlimit(libc::RLIMIT_CORE, &limit), 0);
    }
}

/// A launch ends the way its agent ended, as it did when it `exec`ed the
/// agent: an agent that exited with a code gives the launch that code, and
/// one that died by a signal makes the launch die by the same signal — its
/// parent sees a signal death, not `128 + signal` — a core-dumping one
/// (`SIGSEGV`, `SIGABRT`, `SIGQUIT`) included. The launch leaves no core of
/// its own: its parent sees no core flag, though the re-run standing for the
/// launch was started with core dumps allowed.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[test]
#[serial_test::parallel(env)]
fn test_a_launch_ends_as_its_agent_did() {
    if let Ok(raw) = std::env::var(EXIT_LIKE_ENV) {
        // The re-run: end as an agent whose wait(2) status is `raw` ended.
        allow_core_dumps();
        exit_like(ExitStatus::from_raw(raw.parse().expect("a wait status")));
    }
    let log = log_path("test_a_launch_ends_as_its_agent_did");
    // `from_raw` takes a wait(2) status: `code << 8`, or the signal (with
    // 0x80 when it dumped core).
    for (raw, signal, code) in [
        (libc::SIGTERM, Some(libc::SIGTERM), None),
        (libc::SIGHUP, Some(libc::SIGHUP), None),
        (libc::SIGINT, Some(libc::SIGINT), None),
        (libc::SIGKILL, Some(libc::SIGKILL), None),
        (libc::SIGSEGV | 0x80, Some(libc::SIGSEGV), None),
        (libc::SIGABRT, Some(libc::SIGABRT), None),
        (libc::SIGQUIT | 0x80, Some(libc::SIGQUIT), None),
        (7 << 8, None, Some(7)),
        (0, None, Some(0)),
    ] {
        let ended = rerun(
            "test_a_launch_ends_as_its_agent_did",
            &[(EXIT_LIKE_ENV, raw.to_string())],
        )
        .reliable_wait_with_output()
        .expect("wait for the re-run");
        std::fs::write(
            &log,
            format!(
                "{raw:#x}: {:?}\n{}",
                ended.status,
                String::from_utf8_lossy(&ended.stderr)
            ),
        )
        .ok();
        assert_eq!(
            (ended.status.signal(), ended.status.code()),
            (signal, code),
            "an agent ended with wait status {raw:#x}; see {}",
            log.display()
        );
        assert!(
            !ended.status.core_dumped(),
            "the launch leaves no core of its own ({raw:#x}); see {}",
            log.display()
        );
    }
}

/// Set in a re-run of
/// [`test_a_launch_whose_agent_crashed_dies_by_its_signal_without_a_core`]:
/// the signal its agent kills itself with, and where it notes what it saw.
const CRASHED_AGENT_ENV: &str = "AH_LAUNCH_WAIT_TEST_CRASHED_AGENT";

/// A launch whose agent **crashed** — a real process killed by `SIGSEGV` or
/// `SIGABRT` — dies by the same signal, with no core of its own, while the
/// agent's own core dump is what it would have been without the launch: the
/// re-run standing for the launch (core dumps allowed) spawns the agent as a
/// launch with an adopted row does ([`die_with_launch`]) and a control copy
/// directly, and both report the same core flag; then it ends as its agent
/// did ([`exit_like`]).
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[test]
#[serial_test::parallel(env)]
fn test_a_launch_whose_agent_crashed_dies_by_its_signal_without_a_core() {
    if let Ok(probe) = std::env::var(CRASHED_AGENT_ENV) {
        let (signal, noted) = probe.split_once(':').expect("signal:path");
        allow_core_dumps();
        let crash = format!("kill -{signal} $$");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let (agent, control) = runtime.block_on(async {
            let mut agent = tokio::process::Command::new("/bin/sh");
            agent.args(["-c", &crash]);
            die_with_launch(&mut agent);
            let agent = agent.status().await.expect("run the agent");
            let control = tokio::process::Command::new("/bin/sh")
                .args(["-c", &crash])
                .status()
                .await
                .expect("run the control agent");
            (agent, control)
        });
        std::fs::write(
            noted,
            format!("{} {}", agent.into_raw(), control.into_raw()),
        )
        .expect("note the agent's status");
        exit_like(agent);
    }
    for (name, signal) in [("SEGV", libc::SIGSEGV), ("ABRT", libc::SIGABRT)] {
        let dir = tempfile::tempdir().expect("tempdir");
        let noted = dir.path().join("agent-status");
        let ended = rerun(
            "test_a_launch_whose_agent_crashed_dies_by_its_signal_without_a_core",
            &[(CRASHED_AGENT_ENV, format!("{name}:{}", noted.display()))],
        )
        .reliable_wait_with_output()
        .expect("wait for the re-run");
        let log = log_path("test_a_launch_whose_agent_crashed_dies_by_its_signal_without_a_core");
        let seen = std::fs::read_to_string(&noted).unwrap_or_default();
        std::fs::write(
            &log,
            format!(
                "{name}: launch {:?}; agent and control {seen}\n{}",
                ended.status,
                String::from_utf8_lossy(&ended.stderr)
            ),
        )
        .ok();
        let (agent, control) = seen
            .split_once(' ')
            .map(|(agent, control)| {
                (
                    ExitStatus::from_raw(agent.parse().expect("a status")),
                    ExitStatus::from_raw(control.parse().expect("a status")),
                )
            })
            .unwrap_or_else(|| panic!("the re-run noted its agent; see {}", log.display()));
        assert_eq!(agent.signal(), Some(signal), "vacuity: the agent crashed");
        assert_eq!(
            agent.core_dumped(),
            control.core_dumped(),
            "the agent dumps core as it would without the launch; see {}",
            log.display()
        );
        assert_eq!(
            (ended.status.signal(), ended.status.core_dumped()),
            (Some(signal), false),
            "the launch dies by its agent's {name} without a core of its own; see {}",
            log.display()
        );
    }
}

/// Set in a re-run of
/// [`test_an_agent_whose_launch_died_before_its_prctl_kills_itself`]: where
/// the agent notes its pid, before it sets its parent-death signal.
#[cfg(target_os = "linux")]
const LATE_PRCTL_ENV: &str = "AH_LAUNCH_WAIT_TEST_LATE_PRCTL";

/// The race [`die_with_launch`] closes: the launch is killed outright
/// **before** its agent's `prctl(PR_SET_PDEATHSIG)` takes effect, so the
/// parent-death signal is never sent. The agent (a re-run's `sleep 60`, held
/// between `fork` and its `prctl` by an earlier `pre_exec` step that notes its
/// pid and waits until its launch is gone) finds that its parent is no longer
/// the launch and kills itself, as the setting would have killed it; it is not
/// left running, orphaned.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn test_an_agent_whose_launch_died_before_its_prctl_kills_itself() {
    if let Ok(noted) = std::env::var(LATE_PRCTL_ENV) {
        // The re-run stands for the launch. Its agent's first `pre_exec` step
        // notes the agent's pid and waits (up to 30 s) for the launch to be
        // gone; `die_with_launch`'s step runs after it. Only
        // async-signal-safe calls in the forked child.
        let noted = std::ffi::CString::new(noted).expect("a path");
        let launch = std::process::id() as libc::pid_t;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        runtime.block_on(async {
            let mut agent = tokio::process::Command::new("sleep");
            agent.arg("60");
            // SAFETY: the step makes only async-signal-safe calls (`open`,
            // `write`, `close`, `getpid`, `getppid`, `nanosleep`).
            unsafe {
                agent.pre_exec(move || {
                    let pid = libc::getpid();
                    let mut digits = [0u8; 12];
                    let mut at = digits.len();
                    let mut rest = pid;
                    loop {
                        at -= 1;
                        digits[at] = b'0' + (rest % 10) as u8;
                        rest /= 10;
                        if rest == 0 {
                            break;
                        }
                    }
                    let fd = libc::open(
                        noted.as_ptr(),
                        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
                        0o600,
                    );
                    if fd >= 0 {
                        libc::write(fd, digits[at..].as_ptr().cast(), digits.len() - at);
                        libc::close(fd);
                    }
                    let pause = libc::timespec {
                        tv_sec: 0,
                        tv_nsec: 20_000_000,
                    };
                    for _ in 0..1500 {
                        if libc::getppid() != launch {
                            break;
                        }
                        libc::nanosleep(&pause, std::ptr::null_mut());
                    }
                    Ok(())
                });
            }
            die_with_launch(&mut agent);
            // Blocks until the agent `exec`s, which it does only once the
            // launch is gone — so this process is killed in here.
            let _ = agent.spawn();
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let noted = dir.path().join("agent.pid");
    let mut launch = rerun(
        "test_an_agent_whose_launch_died_before_its_prctl_kills_itself",
        &[(LATE_PRCTL_ENV, noted.to_string_lossy().into_owned())],
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let agent: libc::pid_t = loop {
        if let Some(pid) =
            std::fs::read_to_string(&noted).ok().and_then(|raw| raw.trim().parse().ok())
        {
            break pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the re-run did not start its agent"
        );
        // Waiting on the re-run to fork its agent.
        std::thread::sleep(Duration::from_millis(20));
    };
    // The launch dies with its agent still before its `prctl`.
    launch.kill().expect("SIGKILL the launch");
    launch.wait().expect("reap the launch");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut state = proc_state(agent);
    while matches!(state, Some(running) if running != 'Z') && std::time::Instant::now() < deadline {
        // Waiting on the agent to notice and end itself.
        std::thread::sleep(Duration::from_millis(20));
        state = proc_state(agent);
    }
    let survived = matches!(state, Some(running) if running != 'Z');
    let command = std::fs::read_to_string(format!("/proc/{agent}/cmdline")).unwrap_or_default();
    if survived {
        // SAFETY: a plain signal to the orphan this test made.
        unsafe { libc::kill(agent, libc::SIGKILL) };
    }
    assert!(
        !survived,
        "an agent whose launch died before its prctl kills itself (state {state:?}, \
         command {command:?})"
    );
}

/// The rule every re-run site settles a session row by
/// ([`RerunOutcome::run_end`] / [`RerunOutcome::settle`]): the Linux
/// `--sandbox` relaunch into a delegated scope and both branch-view re-runs
/// (a fresh clone's, and `--branch` / an inherited branch) call this one
/// function, so each case here holds for all three. Real SQLite rows,
/// registered as a launch registers them and read back through a second
/// connection: a re-run that exits 0 is `completed`; one that exits
/// non-zero with no stop crashed and is `interrupted` (NI-M7 (2)); one that
/// **dies by a signal** this launch did not
/// send (the relaunched copy killed outright) or dumps core lost its
/// execution and is `interrupted`, as the recorder reads the same death
/// (NI-OD5); one this launch was told to stop (`SIGINT`, the sandbox's
/// `SIGQUIT`) is `stopped`, whatever code its agent then chose — except a
/// `SIGINT` after which the run succeeded anyway, which is `completed` — and
/// one that ended on a `SIGHUP` (the launch lost its terminal, NI-OD5) or a
/// `SIGTERM` (a reboot or a logout, NI-M7 (1)) is `interrupted`. Without a
/// row nothing is written.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_rerun_settles_the_row_from_how_it_ended() {
    let code = |code: i32| ExitStatus::from_raw(code << 8);
    let died = ExitStatus::from_raw;
    let cases = [
        (code(0), None, "completed"),
        (code(3), None, "interrupted"),
        (died(libc::SIGKILL), None, "interrupted"),
        (died(libc::SIGTERM), None, "interrupted"),
        (died(libc::SIGSEGV | 0x80), None, "interrupted"),
        (code(7), Some(libc::SIGTERM), "interrupted"),
        (died(libc::SIGTERM), Some(libc::SIGTERM), "interrupted"),
        (code(0), Some(libc::SIGHUP), "interrupted"),
        (died(libc::SIGHUP), Some(libc::SIGHUP), "interrupted"),
        (died(libc::SIGQUIT), Some(libc::SIGQUIT), "stopped"),
        (code(130), Some(libc::SIGINT), "stopped"),
        (code(0), Some(libc::SIGINT), "completed"),
    ];
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("daemon.sqlite");
    for (index, (status, stop_signal, expected)) in cases.into_iter().enumerate() {
        let session_id = format!("6f1e5b0e-0000-4000-8000-0000000001{index:02}");
        let row = register_launch_row(&path, directory.path(), &session_id).await;
        let outcome = RerunOutcome {
            status,
            stop_signal,
        };
        outcome.settle(None).await;
        assert_eq!(
            row_status(&path, &session_id).await,
            "running",
            "no row, no write"
        );
        outcome.settle(Some(&row)).await;
        assert_eq!(
            row_status(&path, &session_id).await,
            expected,
            "a re-run that ended {status:?} after stop signal {stop_signal:?}"
        );
    }
}

/// Register `session_id`'s row in the daemon database at `path`, as a
/// foreground launch registers it, and name it for a settlement.
async fn register_launch_row(
    path: &Path,
    workspace: &Path,
    session_id: &str,
) -> crate::session_priority::AdoptedRowLocation {
    let sessions = crate::run_sessions::RunSessions::with_database_path(path, session_id)
        .await
        .expect("open the daemon database");
    sessions
        .register_launch(&crate::run_sessions::LaunchRunDescriptor {
            unit: "agent start",
            role: crate::detach::FOREGROUND_LAUNCH_ROLE,
            worker_noun: "workers",
            prompt: "a re-run launch".to_string(),
            workspace_path: workspace,
            workspace_provider: None,
            continuous_snapshots: None,
            agent: None,
            workers: &[],
            priority: ah_domain_types::SessionPriority::High,
            origin_front_end: ah_domain_types::OriginFrontEnd::Cli,
            description: None,
            name: None,
            manager: None,
        })
        .await;
    crate::session_priority::AdoptedRowLocation::for_tests(session_id, path)
}

/// NI-M7 (2): an agent a launch runs without a recorder that exits with a
/// non-zero code, was not killed by a signal and was not stopped crashed:
/// its execution is lost, and the row reads `interrupted`, not `failed`,
/// exactly as the recorder reads the same exit. A real `/bin/sh` child that
/// exits 5 is waited for as a launch waits for its agent; the launch still
/// ends with the agent's own code. Its row, and a re-run's that exited 3
/// (the sandbox relaunch and the branch-view re-runs), are settled into real
/// SQLite and read back through a second connection. A zero exit stays
/// `completed`, and a failure the launch observed itself (its run returned an
/// error) stays `failed`.
///
/// A re-run that fails on its own before its agent starts exits 1 as a
/// crashing agent does, and the waiting launch has no record that tells the
/// two apart (the re-run neither owns the row nor has a report to annotate),
/// so the re-run's exit 3 here stands for both and reads `interrupted`: a
/// known residual of NI-M7 (2) (`specs/CLI/server.md` § Signals and exit
/// status, the re-run rule).
///
/// @tag session-lifecycle
/// @tag unit
/// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_ni_m7_2_an_unrecorded_agents_non_zero_exit_settles_interrupted() {
    use crate::session_priority::AdoptedRunEnd;
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("daemon.sqlite");

    let mut child = tokio::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("exit 5")
        .spawn()
        .expect("spawn");
    let (_tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (calls, settle) = counting_settle();
    let waited = wait_for_adopted_agent(&mut child, &mut rx, FAST, here(), settle)
        .await
        .expect("wait");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "no stop signal, no settlement"
    );
    assert_eq!(
        waited.exit_code(),
        5,
        "the launch still ends with its agent's code"
    );
    assert_eq!(waited.end(), AdoptedRunEnd::Interrupted);
    let row = register_launch_row(
        &path,
        directory.path(),
        "6f1e5b0e-0000-4000-8000-000000000271",
    )
    .await;
    waited.settle(Some(&row)).await;
    assert_eq!(row_status(&path, &row.session_id).await, "interrupted");

    for (index, (code, expected)) in [(3, "interrupted"), (0, "completed")].into_iter().enumerate()
    {
        let outcome = RerunOutcome {
            status: ExitStatus::from_raw(code << 8),
            stop_signal: None,
        };
        let session_id = format!("6f1e5b0e-0000-4000-8000-00000000027{}", index + 2);
        let row = register_launch_row(&path, directory.path(), &session_id).await;
        outcome.settle(Some(&row)).await;
        assert_eq!(
            row_status(&path, &session_id).await,
            expected,
            "a re-run that exited {code}"
        );
    }

    // A failure the launch observed itself is not a bare exit code: a run
    // that returns an error (an unknown `--branch`, refused before its agent
    // started) is settled from that result by the adopted row's own
    // settlement, the one `ah agent start` runs when its launch returns.
    let session_id = "6f1e5b0e-0000-4000-8000-000000000279";
    register_launch_row(&path, directory.path(), session_id).await;
    let sessions = crate::run_sessions::RunSessions::with_database_path(&path, session_id)
        .await
        .expect("open the daemon database");
    crate::session_priority::AdoptedSessionRow::for_tests(sessions, session_id)
        .settle::<()>(&Err(anyhow::anyhow!("no such branch: no-such-branch")))
        .await;
    assert_eq!(row_status(&path, session_id).await, "failed");
}

/// The status of `session_id`'s row in the database at `path`.
async fn row_status(path: &Path, session_id: &str) -> String {
    let database =
        ah_local_db::Database::open_sqlite_path(path, &ah_local_db::PoolConfig::default())
            .await
            .expect("reopen the daemon database");
    ah_local_db::SessionStore::new(database.pool(), &ah_local_db::TenantContext::default())
        .get(session_id)
        .await
        .expect("read the row")
        .expect("the row is registered")
        .status
}

/// Set in a re-run of [`test_the_agent_dies_with_its_launch`]: where the
/// re-run, standing for the launch, writes its agent's pid.
#[cfg(target_os = "linux")]
const ORPHAN_PROBE_ENV: &str = "AH_LAUNCH_WAIT_TEST_ORPHAN_PROBE";

/// The state letter of `pid` from `/proc/<pid>/stat`, `None` once it is gone.
#[cfg(target_os = "linux")]
fn proc_state(pid: libc::pid_t) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat[stat.rfind(')')? + 1..].split_whitespace().next()?.chars().next()
}

/// An agent spawned the way a launch with an adopted row spawns it
/// ([`die_with_launch`]) dies when the launch is killed outright
/// (`SIGKILL`, which the launch cannot handle), as it did when the launch
/// `exec`ed it and so *was* it: it is not left running, orphaned.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
fn test_the_agent_dies_with_its_launch() {
    if let Ok(dir) = std::env::var(ORPHAN_PROBE_ENV) {
        // The re-run stands for the launch: it spawns its agent (a long
        // sleep), notes the agent's pid, and waits to be killed.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        runtime.block_on(async {
            let mut agent = tokio::process::Command::new("sleep");
            agent.arg("60");
            die_with_launch(&mut agent);
            let agent = agent.spawn().expect("spawn the agent");
            let noted = Path::new(&dir).join("agent.pid");
            let staged = noted.with_extension("tmp");
            std::fs::write(&staged, agent.id().expect("its pid").to_string()).expect("note");
            std::fs::rename(&staged, &noted).expect("note");
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let mut launch = rerun(
        "test_the_agent_dies_with_its_launch",
        &[(ORPHAN_PROBE_ENV, dir.path().to_string_lossy().into_owned())],
    );
    let noted = dir.path().join("agent.pid");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let agent: libc::pid_t = loop {
        if let Some(pid) = std::fs::read_to_string(&noted).ok().and_then(|raw| raw.parse().ok()) {
            break pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the re-run did not spawn its agent"
        );
        // Waiting on the re-run to start its agent.
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        proc_state(agent).map(|state| state != 'Z'),
        Some(true),
        "the agent runs"
    );
    launch.kill().expect("SIGKILL the launch");
    launch.wait().expect("reap the launch");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut state = proc_state(agent);
    while matches!(state, Some(running) if running != 'Z') && std::time::Instant::now() < deadline {
        // Waiting on the kernel to deliver the parent-death signal.
        std::thread::sleep(Duration::from_millis(20));
        state = proc_state(agent);
    }
    let survived = matches!(state, Some(running) if running != 'Z');
    if survived {
        // SAFETY: a plain signal to the orphan this test made.
        unsafe { libc::kill(agent, libc::SIGKILL) };
    }
    assert!(
        !survived,
        "the agent of a launch killed outright dies with it (state {state:?})"
    );
}

/// A stop signal the launch inherited ignored (`nohup`'s `SIGHUP`) stays
/// ignored once the launch handles its stop signals: for the launch, which
/// records no delivery of it, and for an agent it spawns, which inherits it
/// ignored as it would have through `exec` (a shell cannot trap or reset a
/// signal ignored on entry, so it survives its own `SIGHUP`). The other stop
/// signals are handled as before.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
// Signals this whole test process and changes its signal handling, which
// every test shares under a plain `cargo test`: runs alone (`serial(env)`,
// see `crate::test_env`), so no concurrent test spawns a child that inherits
// a disposition set here or has its own listener take these signals.
#[serial_test::serial(env)]
async fn test_a_signal_inherited_ignored_stays_ignored() {
    /// Puts back the `SIGHUP` action this test found, even when it fails. Not
    /// `SIG_DFL`: an earlier test's listener may have installed
    /// `signal_hook_registry`'s handler, which the registry believes is still
    /// in place (it never reinstalls it), and with the default action a later
    /// `SIGHUP` would end the whole test process. `SIG_IGN` is set once more
    /// first, which discards a `SIGHUP` this test raised that is still
    /// pending (POSIX `sigaction`), so the restored action never receives it.
    struct RestoreSighup(libc::sigaction);
    impl Drop for RestoreSighup {
        fn drop(&mut self) {
            // SAFETY: plain syscalls on this process's own action for SIGHUP.
            unsafe {
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                libc::sigaction(libc::SIGHUP, &self.0, std::ptr::null_mut());
            }
        }
    }
    // SAFETY: reads this process's action for SIGHUP into a zeroed struct.
    let found = unsafe {
        let mut found: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGHUP, std::ptr::null(), &mut found);
        found
    };
    let _restore = RestoreSighup(found);
    // SAFETY: this test process starts as `nohup` would have started it;
    // the test runs alone (`serial(env)`), and `_restore` puts the action back.
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
    let (listener, mut signals) = StopSignalListener::install().expect("install");
    assert!(
        is_ignored(libc::SIGHUP).expect("query"),
        "SIGHUP is still ignored"
    );
    let agent = tokio::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("kill -HUP $$; echo survived")
        .output()
        .await
        .expect("run the agent");
    assert_eq!(
        (
            agent.status.code(),
            String::from_utf8_lossy(&agent.stdout).trim()
        ),
        (Some(0), "survived"),
        "the agent inherits SIGHUP ignored: {:?}",
        agent.status
    );
    // SAFETY: plain signals to this process, whose actions are installed.
    let me = unsafe { libc::getpid() };
    unsafe { libc::kill(me, libc::SIGHUP) };
    unsafe { libc::kill(me, libc::SIGTERM) };
    let received = tokio::time::timeout(Duration::from_secs(10), signals.recv())
        .await
        .expect("a record in time")
        .expect("the listener runs");
    assert_eq!(
        received.signal,
        libc::SIGTERM,
        "the ignored SIGHUP leaves no record; SIGTERM is handled"
    );
    drop(listener);
}

/// A terminal hangup to a launch that leads its session is forwarded with
/// the `SIGCONT` the kernel pairs it with, which under `exec` the agent (the
/// session leader then) would have received: an agent stopped with its group
/// wakes up, handles the hangup and exits, instead of staying stopped until
/// the launch kills it after the stop grace.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(target_os = "linux")]
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_terminal_hangup_is_forwarded_with_its_sigcont() {
    let log = log_path("test_a_terminal_hangup_is_forwarded_with_its_sigcont");
    let mut agent = NotingChild::spawn("exit 129", "0").await;
    let pid = agent.child.id().expect("pid") as libc::pid_t;
    // SAFETY: a plain signal to this test's own child.
    unsafe { libc::kill(pid, libc::SIGSTOP) };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while proc_state(pid) != Some('T') {
        assert!(
            std::time::Instant::now() < deadline,
            "the agent did not stop"
        );
        // Waiting on the kernel to stop the child.
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(from(libc::SIGHUP, SignalOrigin::Kernel)).expect("queue");
    let leading = LaunchPosition {
        leads_session: true,
        ..here()
    };
    let (calls, settle) = counting_settle();
    let started = std::time::Instant::now();
    let waited = wait_for_adopted_agent(&mut agent.child, &mut rx, FAST, leading, settle)
        .await
        .expect("wait");
    let took = started.elapsed();
    std::fs::write(&log, format!("{waited:?} {:?} {took:?}", agent.signals())).ok();
    assert_eq!(agent.signals(), vec!["HUP"], "see {}", log.display());
    assert_eq!(
        waited.exit_code(),
        129,
        "the woken agent exits on the hangup itself (not killed after the grace); see {}",
        log.display()
    );
    assert!(took < FAST.exit, "it did not wait out the grace: {took:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// The handler-to-listener records arrive whole: a damaged record (here a
/// short write, which is what a record cut off by a full buffer would be on
/// a byte stream) is dropped by itself, and the record after it reads
/// exactly as it was sent rather than shifted by the damaged one's bytes.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_damaged_record_is_dropped_whole() {
    use std::os::fd::AsRawFd as _;
    let (writer, mut reader) = record_channel().expect("the record channel");
    writer.send([libc::SIGTERM, 2, 4242]);
    let short = [0x5au8; 5];
    // SAFETY: a valid buffer on the channel's own socket.
    let sent = unsafe {
        libc::send(
            writer.0.as_raw_fd(),
            short.as_ptr().cast::<libc::c_void>(),
            short.len(),
            0,
        )
    };
    assert_eq!(sent, 5, "{}", std::io::Error::last_os_error());
    writer.send([libc::SIGHUP, 1, 4343]);
    for expected in [[libc::SIGTERM, 2, 4242], [libc::SIGHUP, 1, 4343]] {
        let record = tokio::time::timeout(Duration::from_secs(10), reader.next())
            .await
            .expect("a record in time");
        assert_eq!(record, Some(expected));
    }
}

/// Set in a re-run of [`test_a_stop_signal_before_the_spawn_ends_the_launch`].
const EARLY_STOP_ENV: &str = "AH_LAUNCH_WAIT_TEST_EARLY_STOP";

/// Between registering its row and spawning its agent, a launch's stop
/// signals are watched ([`PendingStopSignals::watch`]): a `SIGTERM` then ends
/// the launch by `SIGTERM` (there is no agent to forward it to), as it ended
/// the launch before it handled stop signals at all. Once the launch takes
/// the handling over to spawn its agent ([`AdoptedStopSignals::take`]), the
/// watcher no longer acts: the signal is the taker's, and the launch lives.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/CLI/server.md#signals-and-exit-status
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
// Signals this whole test process and changes its signal handling, which
// every test shares under a plain `cargo test`: runs alone (`serial(env)`,
// see `crate::test_env`), so no concurrent test spawns a child that inherits
// a disposition set here or has its own listener take these signals.
#[serial_test::serial(env)]
async fn test_a_stop_signal_before_the_spawn_ends_the_launch() {
    // SAFETY (both branches): plain signals to this process, whose stop
    // signals are handled.
    let me = unsafe { libc::getpid() };
    if std::env::var_os(EARLY_STOP_ENV).is_some() {
        // The re-run: watched, never taken over, then signalled.
        let _watched = PendingStopSignals::install().expect("install").watch(None);
        unsafe { libc::kill(me, libc::SIGTERM) };
        tokio::time::sleep(Duration::from_secs(30)).await;
        return;
    }
    let ended = rerun(
        "test_a_stop_signal_before_the_spawn_ends_the_launch",
        &[(EARLY_STOP_ENV, "1".to_string())],
    )
    .reliable_wait_with_output()
    .expect("wait for the re-run");
    assert_eq!(
        ended.status.signal(),
        Some(libc::SIGTERM),
        "a watched launch ends by the stop signal: {:?}\n{}",
        ended.status,
        String::from_utf8_lossy(&ended.stderr)
    );

    let watched = PendingStopSignals::install().expect("install").watch(None);
    let mut handed = watched.take().await.expect("handed over");
    assert!(watched.take().await.is_none(), "handed over once");
    unsafe { libc::kill(me, libc::SIGTERM) };
    let received = tokio::time::timeout(Duration::from_secs(10), handed.signals.recv())
        .await
        .expect("a record in time")
        .expect("the listener runs");
    assert_eq!(received.signal, libc::SIGTERM, "the taker has the signal");
}

/// The slot the stop path drains ([`LaunchWorktreeSlot`]), with the removal
/// injected: nothing is removed when nothing is registered, a worktree with
/// another token is left to its own guard, the registered one is removed
/// exactly once and with its own token, and the other path then finds the
/// slot empty.
///
/// @tag fs-snapshots
/// @tag unit
/// @spec specs/FS-Snapshots/Git-Based-Snapshots.md#cleanup
#[test]
fn the_launch_worktree_slot_removes_a_registered_worktree_once() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("worktree");
    std::fs::create_dir(&path).expect("worktree dir");
    let worktree = LaunchOwnedWorktree {
        cleanup_token: "git:worktree:session:main".to_string(),
        path,
    };
    let slot = LaunchWorktreeSlot::new();
    let never = |_: &LaunchOwnedWorktree| -> Result<(), String> {
        panic!("nothing to remove, so the removal must not run")
    };
    assert_eq!(
        slot.remove_registered_with(None, "with nothing registered", never),
        WorktreeRemoval::Nothing
    );

    slot.register(worktree.clone());
    assert_eq!(
        slot.remove_registered_with(
            Some("git:worktree:another:main"),
            "for another token",
            never
        ),
        WorktreeRemoval::Nothing,
        "a guard armed for another worktree leaves the registered one alone"
    );

    let removed = std::cell::RefCell::new(Vec::new());
    assert_eq!(
        slot.remove_registered_with(Some(&worktree.cleanup_token), "once", |worktree| {
            removed.borrow_mut().push(worktree.clone());
            Ok(())
        }),
        WorktreeRemoval::Removed
    );
    assert_eq!(removed.into_inner(), vec![worktree]);
    assert_eq!(
        slot.remove_registered_with(None, "a second time", never),
        WorktreeRemoval::Nothing,
        "the path that comes second has nothing to remove"
    );
}

/// A registered worktree whose directory is already gone is not removed
/// again, and a removal that fails is not retried by the next path: either
/// way the slot is empty afterwards.
///
/// @tag fs-snapshots
/// @tag unit
/// @spec specs/FS-Snapshots/Git-Based-Snapshots.md#cleanup
#[test]
fn a_worktree_already_gone_or_failed_to_remove_is_not_removed_again() {
    let scratch = tempfile::tempdir().expect("scratch");
    let never =
        |_: &LaunchOwnedWorktree| -> Result<(), String> { panic!("the removal must not run") };
    let slot = LaunchWorktreeSlot::new();

    slot.register(LaunchOwnedWorktree {
        cleanup_token: "git:worktree:gone:main".to_string(),
        path: scratch.path().join("gone"),
    });
    assert_eq!(
        slot.remove_registered_with(None, "already gone", never),
        WorktreeRemoval::AlreadyGone
    );
    assert_eq!(
        slot.remove_registered_with(None, "after already gone", never),
        WorktreeRemoval::Nothing
    );

    let path = scratch.path().join("stuck");
    std::fs::create_dir(&path).expect("worktree dir");
    slot.register(LaunchOwnedWorktree {
        cleanup_token: "git:worktree:stuck:main".to_string(),
        path,
    });
    assert_eq!(
        slot.remove_registered_with(None, "failing", |_| Err("git refused".to_string())),
        WorktreeRemoval::Failed("git refused".to_string())
    );
    assert_eq!(
        slot.remove_registered_with(None, "after a failure", never),
        WorktreeRemoval::Nothing
    );
}

/// A path that removed the worktree by other means forgets it, by its token
/// only: the stop path then has nothing to do.
///
/// @tag fs-snapshots
/// @tag unit
/// @spec specs/FS-Snapshots/Git-Based-Snapshots.md#cleanup
#[test]
fn a_forgotten_worktree_is_not_removed_by_the_stop_path() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("worktree");
    std::fs::create_dir(&path).expect("worktree dir");
    let slot = LaunchWorktreeSlot::new();
    slot.register(LaunchOwnedWorktree {
        cleanup_token: "git:worktree:session:main".to_string(),
        path,
    });
    slot.forget("git:worktree:another:main");
    let removed = std::cell::Cell::new(0);
    assert_eq!(
        slot.remove_registered_with(None, "still registered", |_| {
            removed.set(removed.get() + 1);
            Ok(())
        }),
        WorktreeRemoval::Removed,
        "forgetting another token changes nothing"
    );
    assert_eq!(removed.get(), 1);

    let path = scratch.path().join("worktree-2");
    std::fs::create_dir(&path).expect("worktree dir");
    slot.register(LaunchOwnedWorktree {
        cleanup_token: "git:worktree:session-2:main".to_string(),
        path,
    });
    slot.forget("git:worktree:session-2:main");
    assert_eq!(
        slot.remove_registered_with(None, "forgotten", |_| {
            panic!("a forgotten worktree is not removed")
        }),
        WorktreeRemoval::Nothing
    );
}

/// The removal runs under the slot's lock: a path that races with it waits,
/// and returns — with nothing to do — only once the removal is complete, so
/// the process never ends in the middle of a `git worktree remove`.
///
/// @tag fs-snapshots
/// @tag unit
/// @spec specs/FS-Snapshots/Git-Based-Snapshots.md#cleanup
#[test]
fn a_racing_path_waits_for_the_removal_in_progress() {
    use std::sync::atomic::AtomicBool;

    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("worktree");
    std::fs::create_dir(&path).expect("worktree dir");
    let slot: &'static LaunchWorktreeSlot = Box::leak(Box::new(LaunchWorktreeSlot::new()));
    slot.register(LaunchOwnedWorktree {
        cleanup_token: "git:worktree:session:main".to_string(),
        path,
    });
    let (in_removal, removal_started) = std::sync::mpsc::channel();
    let (let_finish, may_finish) = std::sync::mpsc::channel::<()>();
    let finished: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));

    let remover = std::thread::spawn(move || {
        slot.remove_registered_with(None, "slowly", |_| {
            in_removal.send(()).expect("the test waits for this");
            may_finish.recv().expect("the test lets the removal finish");
            finished.store(true, Ordering::SeqCst);
            Ok(())
        })
    });
    removal_started.recv().expect("the removal starts");
    let racer = std::thread::spawn(move || {
        let outcome = slot.remove_registered_with(None, "racing", |_| {
            panic!("the worktree is being removed by the other path")
        });
        (outcome, finished.load(Ordering::SeqCst))
    });
    // Widens the window in which the racer is blocked on the lock; the
    // assertions below hold however the threads interleave.
    std::thread::sleep(Duration::from_millis(50));
    let_finish.send(()).expect("the remover waits for this");
    assert_eq!(remover.join().expect("remover"), WorktreeRemoval::Removed);
    let (outcome, removal_was_complete) = racer.join().expect("racer");
    assert_eq!(outcome, WorktreeRemoval::Nothing);
    assert!(
        removal_was_complete,
        "the racing path returned before the removal in progress was complete"
    );
}

/// The launch settles its row 1 s after a stop signal at the latest so that
/// the settlement is written before the recorder's supervisor kills the tree
/// (`specs/CLI/server.md` § "Signals and exit status": the supervisor gives
/// the tree 5 s). The settlement itself (recording the session's Git end,
/// then the row) and the launch's exit must fit in what is left of the
/// supervisor's grace; on a loaded macOS host they took about 1.5 s, behind
/// an agent that took 0.8 s to exit, which 2 s did not cover. This keeps at
/// least 3 s for them, so the two bounds cannot drift apart unnoticed.
#[test]
fn the_supervisor_s_grace_leaves_the_launch_time_to_settle_and_exit() {
    let supervisor = ah_proc_contain::command_supervisor::GRACE;
    let settle = StopGrace::DEFAULT.settle;
    assert!(
        supervisor >= settle + Duration::from_secs(3),
        "the supervisor's grace ({supervisor:?}) leaves the launch less than 3 s after \
         its settle deadline ({settle:?})"
    );
}
