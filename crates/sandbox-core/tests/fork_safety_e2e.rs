// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fork safety of the sandbox launcher in a multithreaded supervisor.
//!
//! `ProcessManager::launch` forks from its caller, which in production is a
//! multithreaded Tokio process (the delegated-agent session manager, `ah`).
//! A child of such a process may only make async-signal-safe calls before it
//! executes something: every lock another thread held at the instant of the
//! fork is copied *held*, with no thread left to release it, and the child's
//! first attempt to take it blocks forever. The sandbox setup (mount tree,
//! namespaces, network, seccomp) is ordinary Rust that logs through
//! `tracing`, allocates and spawns helpers, so it used to run exactly there.
//! It now runs in a freshly executed helper (see `process/setup_helper.rs`).
//!
//! These tests launch real session sandboxes (through the public
//! `SessionSandbox` / `ProcessManager` API, nothing mocked) from a
//! multithreaded runtime while a `tracing` subscriber's lock is held by
//! another thread:
//!
//! - `launch_survives_a_subscriber_lock_held_at_fork_time` makes the hazard
//!   deterministic. Its subscriber takes its lock only when called in a
//!   process other than the test process, i.e. in a forked copy of it, and a
//!   holder thread keeps the lock held throughout. In the test process the
//!   lock is never needed (blocking there would only deadlock the test
//!   itself, not exercise the launcher); in a fork, the lock is in the state
//!   it had at the fork, held, exactly as when a real subscriber's writer
//!   lock is caught mid-write. The old launcher logged in the forked child
//!   (`info!("Setting up namespaces in forked child process")`) and hung on
//!   every run.
//! - `concurrent_sessions_survive_threads_hammering_a_slow_subscriber` is the
//!   realistic stress form: an ordinary subscriber that writes each event to
//!   the test log under a mutex, slowly, while several threads log and
//!   allocate continuously and many sessions launch concurrently. Nothing is
//!   special-cased; with the old launcher a fork almost always lands while
//!   the lock is held and that sandbox never starts.
//! - `the_setup_runs_in_a_freshly_executed_helper` checks the mechanism
//!   itself: the sandbox's first child is a new image of the test binary
//!   (`agent-harbor-sandbox-setup`), and the request that started it does
//!   not leak into an inheriting workload's environment.
//!
//! The helper boundary itself is covered by three more:
//!
//! - `a_setup_warning_reaches_the_supervisors_subscriber`: a real setup
//!   warning raised in the helper process is re-emitted to the supervisor's
//!   subscriber (the helper has none of its own; see `process/setup_log.rs`).
//! - `no_setup_descriptor_reaches_the_workload`: the descriptors handed to the
//!   helper across its `execve` (payload, sync pipes, log pipe, the resolver
//!   control channel, a pinned writable directory) are not inherited by a
//!   workload launched without `close_inherited_fds`; `/proc/self/fd` is
//!   listed inside the workload.
//! - `a_stray_setup_request_is_refused_before_main`: a malformed request
//!   (`AH_SANDBOX_CORE_SETUP_FD` set without a sealed payload) fails closed
//!   with a stderr line and status 1, before the program's `main`.
//!
//! Every launch is bounded: a hang fails the test with a message naming the
//! hazard, after killing the stuck children, instead of hanging nextest.
//!
//! The tests that need one install a process-global subscriber, which is sound because
//! nextest runs every test in its own process (`cargo test` is disabled in
//! this repository).
//!
//! The sandbox needs unprivileged user namespaces; a host without them
//! records a tracked skip (the convention of `session_sandbox_e2e.rs`).
//! Each test writes a unique log under `target/test-logs/sandbox-core/`.

#![cfg(target_os = "linux")]

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;

use ah_process_output::ReliableOutput;
use std::fs::File;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sandbox_core::{
    FilesystemConfig, NamespaceConfig, PinnedDirectory, ProcessConfig, ProcessManager,
    SandboxOutput, SessionCommand, SessionSandbox, SessionSandboxConfig,
};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

/// How long the launches may take before the test calls it a hang. Healthy
/// launches take well under a second; the margin absorbs a loaded host.
/// Below nextest's 60 s termination (`.config/nextest.toml`), so a hang is
/// reported by this test, with the stuck children killed and named.
const LAUNCH_BOUND: Duration = Duration::from_secs(20);

// =============================================================================
// Harness
// =============================================================================

/// A per-test log file. Assertion failures name it instead of dumping output.
struct TestLog {
    file: Arc<Mutex<File>>,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/sandbox-core");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self {
            file: Arc::new(Mutex::new(file)),
            path,
        }
    }

    fn note(&self, text: impl AsRef<str>) {
        let mut file = self.file.lock().unwrap_or_else(|p| p.into_inner());
        writeln!(file, "{}", text.as_ref()).expect("write test log");
        file.flush().expect("flush test log");
    }

    fn record(&self, label: &str, output: &SandboxOutput) {
        self.note(format!(
            "== {label}\nstatus={:?} timed_out={}\n-- stdout\n{}\n-- stderr\n{}",
            output.status,
            output.timed_out,
            output.stdout_lossy(),
            output.stderr_lossy()
        ));
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        format!("full output in {} ({size} bytes)", self.path.display())
    }
}

macro_rules! check {
    ($log:expr, $cond:expr, $($fmt:tt)+) => {
        if !$cond {
            panic!("{}; {}", format!($($fmt)+), $log.hint());
        }
    };
}

/// Whether the kernel lets this user create the namespaces a session sandbox
/// uses, probed with `unshare(2)` directly so a sandbox-core bug cannot pass
/// for a missing host capability. Records a tracked skip when it cannot.
fn host_supports_unprivileged_sandboxes(log: &TestLog) -> bool {
    use nix::sched::{CloneFlags, unshare};
    let flags = CloneFlags::CLONE_NEWUSER
        | CloneFlags::CLONE_NEWNS
        | CloneFlags::CLONE_NEWPID
        | CloneFlags::CLONE_NEWNET
        | CloneFlags::CLONE_NEWUTS
        | CloneFlags::CLONE_NEWIPC;
    let mut probe = std::process::Command::new("sh");
    probe.args(["-c", "exit 0"]);
    // SAFETY: the closure only performs the unshare(2) syscall in the forked
    // child before exec.
    unsafe {
        probe.pre_exec(move || unshare(flags).map_err(std::io::Error::from));
    }
    let failure = match probe.status() {
        Ok(status) if status.success() => None,
        Ok(status) => Some(format!("probe exited with {status}")),
        Err(e) => Some(format!("unshare(user|mount|pid|net|uts|ipc) failed: {e}")),
    };
    match failure {
        None => true,
        Some(detail) => {
            let reason = format!(
                "host cannot create unprivileged user namespaces, so session sandboxes \
                 cannot run here: {detail}"
            );
            log.note(&reason);
            ci_skip_tracker::record_skipped_test(&ci_skip_tracker::current_test_name(), &reason);
            false
        }
    }
}

fn host_path() -> String {
    std::env::var("PATH").expect("PATH is set")
}

fn sh(script: &str) -> SessionCommand {
    SessionCommand::new(["sh", "-c", script]).env("PATH", host_path())
}

/// SIGKILL every process this test process forked and has not reaped (and
/// its process group), so a deadlocked launch does not outlive the failing
/// test. Only used on the failure path.
fn kill_stray_children() -> Vec<String> {
    let me = std::process::id().to_string();
    let mut killed = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return killed;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(pid) = name.parse::<i32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // `pid (comm) state ppid ...`; comm may contain spaces, so split
        // after its closing parenthesis.
        let ppid = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(1));
        if ppid == Some(me.as_str()) {
            let wchan = std::fs::read_to_string(entry.path().join("wchan")).unwrap_or_default();
            // SAFETY: kill(2) on our own child and its process group.
            unsafe {
                nix::libc::kill(pid, nix::libc::SIGKILL);
                nix::libc::kill(-pid, nix::libc::SIGKILL);
            }
            killed.push(format!("{pid} (blocked in {wchan:?})"));
        }
    }
    killed
}

fn multi_thread_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("build a multithreaded runtime")
}

/// The parts of `tracing::Subscriber` both test subscribers leave inert.
macro_rules! inert_span_methods {
    () => {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    };
}

// =============================================================================
// Deterministic: a subscriber lock held at the instant of the fork
// =============================================================================

/// Takes `lock` for every event delivered in a process other than `owner`,
/// i.e. in a forked copy of the test process (see the module documentation
/// for why that is the faithful, deterministic form of the hazard).
struct LockedAtForkSubscriber {
    lock: Arc<Mutex<()>>,
    owner: u32,
}

impl Subscriber for LockedAtForkSubscriber {
    inert_span_methods!();

    fn event(&self, _: &Event<'_>) {
        // getpid(2) is async-signal-safe.
        if std::process::id() != self.owner {
            let _held = self.lock.lock();
        }
    }
}

/// A session launched from a multithreaded runtime starts and runs while
/// another thread holds the subscriber's lock. With the old launcher the
/// forked child logged during setup, blocked on the copied lock, and the
/// launch never returned (the bound below turned that into a failure).
#[test]
fn launch_survives_a_subscriber_lock_held_at_fork_time() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let log = TestLog::new("launch_survives_a_subscriber_lock_held_at_fork_time");
    if !host_supports_unprivileged_sandboxes(&log) {
        return;
    }
    let lock = Arc::new(Mutex::new(()));
    tracing::subscriber::set_global_default(LockedAtForkSubscriber {
        lock: Arc::clone(&lock),
        owner: std::process::id(),
    })
    .expect("install the test subscriber (nextest runs each test in its own process)");

    // Hold the lock on a thread of its own for the whole launch, as a
    // sibling thread caught writing a log line would.
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _guard = lock.lock().expect("lock the subscriber");
        held_tx.send(()).expect("report the lock as held");
        let _ = release_rx.recv();
    });
    held_rx.recv().expect("the holder thread took the lock");

    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = SessionSandbox::new(SessionSandboxConfig::isolated(workspace.path(), vec![]))
        .expect("valid session config");
    let outcome = multi_thread_runtime().block_on(async {
        tokio::time::timeout(
            LAUNCH_BOUND,
            sandbox.run(&sh("echo started"), Some(LAUNCH_BOUND)),
        )
        .await
    });
    let _ = release_tx.send(());
    holder.join().expect("holder thread");

    let output = match outcome {
        Ok(result) => result.expect("launch the session"),
        Err(_) => {
            let killed = kill_stray_children();
            log.note(format!("stuck children killed: {killed:?}"));
            panic!(
                "the sandbox launch did not finish within {LAUNCH_BOUND:?} while another \
                 thread held the tracing subscriber's lock: the forked child took a lock \
                 copied in its held state (not async-signal-safe after fork); {}",
                log.hint()
            );
        }
    };
    log.record("session", &output);
    check!(log, output.success(), "the session command failed");
    check!(
        log,
        output.stdout_lossy().trim() == "started",
        "unexpected stdout"
    );
}

// =============================================================================
// Stress: many concurrent launches against a slow, contended subscriber
// =============================================================================

/// An ordinary subscriber: writes every event to the test log under a
/// mutex, and is slow about it (as a subscriber writing to a busy terminal,
/// pipe or disk is), so the lock is held most of the time.
struct SlowWriterSubscriber {
    log: Arc<Mutex<File>>,
}

impl Subscriber for SlowWriterSubscriber {
    inert_span_methods!();

    fn event(&self, event: &Event<'_>) {
        let mut file = self.log.lock().unwrap_or_else(|p| p.into_inner());
        let _ = writeln!(
            file,
            "[pid {}] {} {}",
            std::process::id(),
            event.metadata().level(),
            event.metadata().name()
        );
        std::thread::sleep(Duration::from_micros(300));
    }
}

/// Twelve sessions launched concurrently from a multithreaded runtime all
/// start and run, while four threads log and allocate without pause through
/// a slow subscriber. Fails (with the stuck children named in the log) if
/// any launch hangs.
#[test]
fn concurrent_sessions_survive_threads_hammering_a_slow_subscriber() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    const SESSIONS: usize = 12;
    const HAMMERS: usize = 4;

    let log = TestLog::new("concurrent_sessions_survive_threads_hammering_a_slow_subscriber");
    if !host_supports_unprivileged_sandboxes(&log) {
        return;
    }
    tracing::subscriber::set_global_default(SlowWriterSubscriber {
        log: Arc::clone(&log.file),
    })
    .expect("install the test subscriber (nextest runs each test in its own process)");

    let stop = Arc::new(AtomicBool::new(false));
    let hammers: Vec<_> = (0..HAMMERS)
        .map(|index| {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut round = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    tracing::info!(index, round, "hammering the subscriber");
                    // Keep the allocator busy too (varying sizes, so the
                    // allocations cross size classes and arenas).
                    let buffer = vec![round as u8; 64 + (round * 977) % 65_536];
                    std::hint::black_box(&buffer);
                    round = round.wrapping_add(1);
                }
            })
        })
        .collect();

    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = Arc::new(
        SessionSandbox::new(SessionSandboxConfig::isolated(workspace.path(), vec![]))
            .expect("valid session config"),
    );
    let outcome = multi_thread_runtime().block_on(async {
        let runs: Vec<_> = (0..SESSIONS)
            .map(|index| {
                let sandbox = Arc::clone(&sandbox);
                tokio::spawn(async move {
                    let output = sandbox
                        .run(&sh(&format!("echo session-{index}")), Some(LAUNCH_BOUND))
                        .await;
                    (index, output)
                })
            })
            .collect();
        tokio::time::timeout(LAUNCH_BOUND, async {
            let mut outputs = Vec::new();
            for run in runs {
                outputs.push(run.await.expect("session task"));
            }
            outputs
        })
        .await
    });
    stop.store(true, Ordering::Relaxed);
    for hammer in hammers {
        hammer.join().expect("hammer thread");
    }

    let outputs = match outcome {
        Ok(outputs) => outputs,
        Err(_) => {
            let killed = kill_stray_children();
            log.note(format!("stuck children killed: {killed:?}"));
            panic!(
                "concurrent sandbox launches did not finish within {LAUNCH_BOUND:?} while \
                 other threads were logging: a forked child blocked on a lock held at fork \
                 time ({} stuck children); {}",
                killed.len(),
                log.hint()
            );
        }
    };
    for (index, output) in outputs {
        let output = output.unwrap_or_else(|e| panic!("session {index} failed to launch: {e}"));
        log.record(&format!("session {index}"), &output);
        check!(log, output.success(), "session {index} failed");
        check!(
            log,
            output.stdout_lossy().trim() == format!("session-{index}"),
            "session {index}: unexpected stdout"
        );
    }
}

// =============================================================================
// Mechanism: the setup runs in a freshly executed helper
// =============================================================================

/// The sandbox's first child is a new image of this very binary (the setup
/// helper, `argv[0]` `agent-harbor-sandbox-setup`), not a forked copy of the
/// test process; and the helper's setup request (`AH_SANDBOX_CORE_SETUP_FD`)
/// does not reach a workload that inherits the supervisor's environment
/// (the `ProcessManager` default), which still gets the inherited `PATH`.
#[test]
fn the_setup_runs_in_a_freshly_executed_helper() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let log = TestLog::new("the_setup_runs_in_a_freshly_executed_helper");
    if !host_supports_unprivileged_sandboxes(&log) {
        return;
    }
    let runtime = multi_thread_runtime();

    // A session whose first child stays around (it waits for the
    // PID-namespace init) while we look at it from the host.
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = SessionSandbox::new(SessionSandboxConfig::isolated(workspace.path(), vec![]))
        .expect("valid session config");
    let (cmdline, exe) = runtime.block_on(async {
        let child = tokio::time::timeout(LAUNCH_BOUND, sandbox.spawn(&sh("sleep 30")))
            .await
            .expect("launch within the bound")
            .expect("launch the session");
        let proc_dir = PathBuf::from(format!("/proc/{}", child.id()));
        let cmdline = std::fs::read(proc_dir.join("cmdline")).unwrap_or_default();
        let exe = std::fs::read_link(proc_dir.join("exe")).ok();
        child.kill().expect("kill the session");
        let _ = child.wait_with_output_timeout(LAUNCH_BOUND).await;
        (cmdline, exe)
    });
    log.note(format!(
        "first child cmdline={:?} exe={exe:?}",
        String::from_utf8_lossy(&cmdline)
    ));
    check!(
        log,
        cmdline == b"agent-harbor-sandbox-setup\0",
        "the sandbox's first child is not the freshly executed setup helper"
    );
    check!(
        log,
        exe == std::fs::read_link("/proc/self/exe").ok(),
        "the setup helper is not an image of the supervisor's own binary"
    );

    // An inheriting workload: the ProcessManager default environment policy.
    let config = ProcessConfig {
        command: vec!["sh".into(), "-c".into(), "env".into()],
        working_dir: Some(workspace.path().display().to_string()),
        ..ProcessConfig::default()
    };
    let manager = ProcessManager::with_config(config).with_namespace_config(NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: false,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    });
    let output = runtime.block_on(async {
        tokio::time::timeout(LAUNCH_BOUND, async {
            manager.spawn_captured().await?.wait_with_output_timeout(LAUNCH_BOUND).await
        })
        .await
        .expect("finish within the bound")
        .expect("run the inheriting workload")
    });
    log.record("inheriting workload env", &output);
    check!(log, output.success(), "the inheriting workload failed");
    let env = output.stdout_lossy();
    check!(
        log,
        !env.contains("AH_SANDBOX_CORE_SETUP_FD"),
        "the setup request leaked into the workload's environment"
    );
    check!(
        log,
        env.lines().any(|line| line == format!("PATH={}", host_path())),
        "the workload did not inherit the supervisor's PATH"
    );
}

// =============================================================================
// Observability: the helper's diagnostics reach the supervisor's subscriber
// =============================================================================

/// One event as the supervisor's subscriber saw it.
#[derive(Debug, Clone)]
struct SeenEvent {
    level: tracing::Level,
    target: String,
    /// The message followed by ` name=value` for every other field.
    text: String,
}

/// Records every event delivered to it (in this process).
#[derive(Clone, Default)]
struct RecordingSubscriber {
    events: Arc<Mutex<Vec<SeenEvent>>>,
}

impl Subscriber for RecordingSubscriber {
    inert_span_methods!();

    fn event(&self, event: &Event<'_>) {
        struct Text(String);
        impl tracing::field::Visit for Text {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write as _;
                let _ = write!(self.0, " {}={value:?}", field.name());
            }
        }
        let mut text = Text(String::new());
        event.record(&mut text);
        self.events.lock().unwrap_or_else(|p| p.into_inner()).push(SeenEvent {
            level: *event.metadata().level(),
            target: event.metadata().target().to_string(),
            text: text.0,
        });
    }
}

/// A warning the setup raises in the helper process reaches the
/// supervisor's subscriber, at its level, under the forwarding target, with
/// the sandbox's PID, by the time the launch's outcome is reported. The
/// warning is a real one: a static-mode filesystem policy whose second
/// overlay lies inside the first, which the setup skips with a warning
/// (`static-mode overlay skipped`) and otherwise runs normally.
#[test]
fn a_setup_warning_reaches_the_supervisors_subscriber() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    use sandbox_core::FilesystemConfig;

    let log = TestLog::new("a_setup_warning_reaches_the_supervisors_subscriber");
    if !host_supports_unprivileged_sandboxes(&log) {
        return;
    }
    let subscriber = RecordingSubscriber::default();
    tracing::subscriber::set_global_default(subscriber.clone())
        .expect("install the test subscriber (nextest runs each test in its own process)");

    let workspace = tempfile::TempDir::new().expect("workspace");
    let outer = workspace.path().join("outer");
    let inner = outer.join("inner");
    std::fs::create_dir_all(&inner).expect("create the overlay directories");
    let string = |p: &std::path::Path| p.to_str().expect("UTF-8 test path").to_string();
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let manager = ProcessManager::with_config(ProcessConfig {
        command: vec!["sh".into(), "-c".into(), "echo ran".into()],
        working_dir: Some(string(workspace.path())),
        env: vec![("PATH".to_string(), host_path())],
        ..ProcessConfig::default()
    })
    .with_namespace_config(NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: false,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    })
    .with_filesystem_config(FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![(string(workspace.path()), string(workspace.path()))],
        working_dir: Some(string(workspace.path())),
        overlay_paths: vec![string(&outer), string(&inner)],
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: true,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    });
    let output = multi_thread_runtime().block_on(async {
        tokio::time::timeout(LAUNCH_BOUND, async {
            manager.spawn_captured().await?.wait_with_output_timeout(LAUNCH_BOUND).await
        })
        .await
        .expect("finish within the bound")
        .expect("run the sandbox")
    });
    log.record("sandbox", &output);
    let events = subscriber.events.lock().unwrap_or_else(|p| p.into_inner()).clone();
    for event in &events {
        log.note(format!("{} {} {}", event.level, event.target, event.text));
    }
    check!(log, output.success(), "the sandbox failed");
    check!(
        log,
        output.stdout_lossy().trim() == "ran",
        "unexpected stdout"
    );
    let warning = events.iter().find(|event| {
        event.level == tracing::Level::WARN
            && event.target == "sandbox_core::setup"
            && event.text.contains("static-mode overlay skipped")
    });
    check!(
        log,
        warning.is_some(),
        "the setup helper's `static-mode overlay skipped` warning did not reach the \
         supervisor's subscriber as a WARN event under `sandbox_core::setup`"
    );
    let warning = warning.expect("checked above");
    check!(
        log,
        warning.text.contains(&format!("sandbox_pid={}", output_pid(&events)))
            && warning.text.contains(&string(&inner)),
        "the forwarded warning lacks the sandbox PID or the skipped path: {:?}",
        warning.text
    );
}

/// The PID the forwarded events carry (all of them name the same sandbox).
fn output_pid(events: &[SeenEvent]) -> String {
    events
        .iter()
        .filter(|event| event.target == "sandbox_core::setup")
        .find_map(|event| {
            let start = event.text.find("sandbox_pid=")? + "sandbox_pid=".len();
            let digits: String =
                event.text[start..].chars().take_while(char::is_ascii_digit).collect();
            (!digits.is_empty()).then_some(digits)
        })
        .unwrap_or_default()
}

// =============================================================================
// Containment: nothing of the setup machinery reaches the workload
// =============================================================================

/// The descriptors open in this process that a child would inherit across
/// `execve` (no `FD_CLOEXEC`), by `/proc/self/fd` link target.
fn inheritable_targets_of_this_process() -> Vec<String> {
    let mut targets = Vec::new();
    for entry in std::fs::read_dir("/proc/self/fd").expect("list /proc/self/fd").flatten() {
        let Ok(fd) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        // SAFETY: fcntl(F_GETFD) only queries the flags.
        let flags = unsafe { nix::libc::fcntl(fd, nix::libc::F_GETFD) };
        if flags >= 0 && flags & nix::libc::FD_CLOEXEC == 0 {
            if let Ok(target) = std::fs::read_link(entry.path()) {
                targets.push(target.to_string_lossy().into_owned());
            }
        }
    }
    targets
}

/// A workload launched without `close_inherited_fds` (the interactive
/// `exec_as_pid1_status` path, which passes on what the caller left
/// inheritable) holds none of the descriptors the launcher handed the setup
/// helper: not the payload memfd, the synchronisation pipes or the log pipe,
/// and not the resolver control channel, a capability the guest must never
/// hold (`ProcessConfig::resolver_control_fd`), nor the descriptor of a
/// pinned writable directory (`ProcessManager::with_pinned_bind`; the
/// listing directory itself is pinned and bound, so the bind is exercised).
/// Each of them crossed the helper's `execve` only because the forked child
/// cleared its close-on-exec flag. Lists `/proc/self/fd` inside the
/// workload.
#[test]
fn no_setup_descriptor_reaches_the_workload() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    use std::os::fd::AsRawFd as _;

    let log = TestLog::new("no_setup_descriptor_reaches_the_workload");
    if !host_supports_unprivileged_sandboxes(&log) {
        return;
    }
    // Outside /tmp, which the sandbox replaces with a private tmpfs.
    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/sandbox-core")
        .join(format!("fd-listing-{}", std::process::id()));
    std::fs::create_dir_all(&out_dir).expect("create the listing directory");
    let out_dir = std::fs::canonicalize(&out_dir).expect("canonical listing directory");
    let listing = out_dir.join("fds");
    let pinned = PinnedDirectory::open(&out_dir).expect("pin the listing directory");
    let pinned_target = std::fs::read_link(format!("/proc/self/fd/{}", pinned.as_fd().as_raw_fd()))
        .expect("pinned directory target")
        .to_string_lossy()
        .into_owned();
    let (_broker_end, resolver_end) =
        std::os::unix::net::UnixStream::pair().expect("resolver control socketpair");
    let resolver_target = std::fs::read_link(format!("/proc/self/fd/{}", resolver_end.as_raw_fd()))
        .expect("resolver socket target")
        .to_string_lossy()
        .into_owned();
    let allowed = inheritable_targets_of_this_process();

    let script = format!("ls -l /proc/self/fd/ > '{}'", listing.display());
    let manager = ProcessManager::with_config(ProcessConfig {
        command: vec!["sh".into(), "-c".into(), script],
        resolver_control_fd: Some(resolver_end.as_raw_fd()),
        ..ProcessConfig::default()
    })
    .with_namespace_config(NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: false,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    })
    .with_filesystem_config(FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![(
            out_dir.to_string_lossy().into(),
            out_dir.to_string_lossy().into(),
        )],
        working_dir: None,
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    })
    .with_pinned_bind(&pinned);
    let status = manager.exec_as_pid1_status().expect("run the workload");
    let text = std::fs::read_to_string(&listing).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&out_dir);
    log.note(format!(
        "status={status:?}\nresolver end={resolver_target}\npinned={pinned_target}\n\
         allowed={allowed:?}\n-- workload fds\n{text}"
    ));
    check!(log, status.success(), "the workload failed");
    // `ls -l` lines end in `N -> target`; the first line is `total 0`.
    let entries: Vec<(i32, String)> = text
        .lines()
        .filter_map(|line| {
            let (left, target) = line.split_once(" -> ")?;
            let fd = left.split_whitespace().last()?.parse().ok()?;
            Some((fd, target.to_string()))
        })
        .collect();
    check!(
        log,
        !entries.is_empty(),
        "the workload listed no descriptors"
    );
    let leaked: Vec<&(i32, String)> = entries
        .iter()
        .filter(|(fd, target)| {
            // The standard streams, what this process itself leaves
            // inheritable, and `ls`'s own handle on the directory it lists.
            !(*fd <= 2 || allowed.contains(target) || target.ends_with("/fd"))
        })
        .collect();
    check!(
        log,
        leaked.is_empty(),
        "descriptors of the sandbox setup reached the workload: {leaked:?}"
    );
    check!(
        log,
        !entries.iter().any(|(_, target)| *target == resolver_target),
        "the resolver control channel reached the workload"
    );
    check!(
        log,
        !entries.iter().any(|(_, target)| *target == pinned_target),
        "the pinned directory's descriptor reached the workload"
    );
}

// =============================================================================
// Fail closed: a stray or malformed setup request never runs anything
// =============================================================================

/// A program linking sandbox-core that finds `AH_SANDBOX_CORE_SETUP_FD` set
/// without a valid request (not a number; a descriptor that is not a sealed
/// memfd) refuses with one `agent-harbor sandbox:` line on stderr and exit
/// status 1, before its `main` runs: this very test binary is started that
/// way with `--list`, which would otherwise list the tests and succeed.
#[test]
fn a_stray_setup_request_is_refused_before_main() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let log = TestLog::new("a_stray_setup_request_is_refused_before_main");
    let exe = std::env::current_exe().expect("the test binary");
    for (value, reason) in [
        ("not-a-number", "does not name a descriptor"),
        // stdin, /dev/null below: a descriptor, but not a sealed memfd.
        ("0", "does not name a sealed sandbox setup request"),
    ] {
        let output = std::process::Command::new(&exe)
            .arg("--list")
            .env("AH_SANDBOX_CORE_SETUP_FD", value)
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .expect("run the test binary");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        log.note(format!(
            "== value {value:?}: {:?}\n-- stdout\n{stdout}\n-- stderr\n{stderr}",
            output.status
        ));
        check!(
            log,
            output.status.code() == Some(1),
            "value {value:?}: expected exit status 1"
        );
        check!(
            log,
            stdout.is_empty(),
            "value {value:?}: the program's main ran"
        );
        check!(
            log,
            stderr.starts_with("agent-harbor sandbox: ") && stderr.contains(reason),
            "value {value:?}: expected a refusal naming {reason:?}"
        );
    }
}

/// `exec_as_pid1_status_observed` names the child it waits for while that
/// child runs — a direct child of this process — and the status is still the
/// command's; once it returns that child has been reaped. A caller that reaps
/// other children meanwhile (a subreaper reaping adopted orphans) relies on
/// exactly this PID to leave the waited-for child alone.
#[test]
fn the_observed_child_is_the_one_waited_for() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let log = TestLog::new("the_observed_child_is_the_one_waited_for");
    if !host_supports_unprivileged_sandboxes(&log) {
        return;
    }
    let manager = ProcessManager::with_config(ProcessConfig {
        command: vec!["sh".into(), "-c".into(), "sleep 0.2; exit 3".into()],
        ..ProcessConfig::default()
    });
    let mut observed = Vec::new();
    let status = manager
        .exec_as_pid1_status_observed(&mut |pid| {
            let parent =
                std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|stat| {
                    let rest = stat.rsplit_once(')')?.1.to_string();
                    rest.split_whitespace().nth(1)?.parse::<u32>().ok()
                });
            observed.push((pid, parent));
        })
        .expect("run the workload");
    log.note(format!("status={status:?} observed={observed:?}"));
    check!(
        log,
        status.code() == Some(3),
        "the command's status is reported"
    );
    check!(log, observed.len() == 1, "the child is named once");
    let (pid, parent) = observed[0];
    check!(
        log,
        parent == Some(std::process::id()),
        "the named process was a running child of this process"
    );
    check!(
        log,
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "the named child has been reaped"
    );
}
