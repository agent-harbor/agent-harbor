// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for M7: the unified daemon binds the
//! `task_manager_sock` and writes `events.ahr` via the existing
//! `AhrEventWriterRegistry` from `ah-rest-server`.
//!
//! Acceptance coverage map (G1–G4):
//! - G1 — `daemon_writes_events_ahr_matching_session_event_count`:
//!   spawn the in-process daemon with recording enabled, drive
//!   `RegisterSession` + N `SessionEvent`s through `task_manager_sock`,
//!   then read back `events.ahr` and assert the event count + ordering.
//! - G2 — `recorder_auto_spawns_daemon_when_absent`: from a clean state
//!   (no daemon, no PID file) the rewired producer
//!   (`connect_recorder_to_daemon_for_tests`) drives the M3 auto-spawn
//!   path and proceeds to register + write events.
//! - G3 — `per_event_count_matches_scenario`: deterministic 5-event
//!   sequence; assert reconstructed events.len() == 5 in order.
//! - PID file — `pid_file_carries_task_manager_sock`: asserts
//!   `daemon.pid.task_manager_sock` is set and matches the bound path.

#![cfg(unix)]

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_cli::daemon::{DaemonPidFile, ServeArgs};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};
use ah_server::client::EnsureDaemonOptions;
use ah_server::recorder::connect_recorder_to_daemon_for_tests;
use anyhow::Result;
use tokio::io::AsyncWriteExt;

struct TestEnv {
    _tmp: tempfile::TempDir,
    pid_file: PathBuf,
    control_sock: PathBuf,
    task_manager_sock: PathBuf,
    recordings_dir: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = tmp.path().join("daemon.sock");
        let task_manager_sock = tmp.path().join("tm.sock");
        let recordings_dir = tmp.path().join("recordings");
        Self {
            _tmp: tmp,
            pid_file,
            control_sock,
            task_manager_sock,
            recordings_dir,
        }
    }

    fn serve_args_with_recording(&self, idle_timeout: u64) -> ServeArgs {
        ServeArgs {
            idle_timeout: Some(idle_timeout),
            daemon_child: false,
            pid_file: Some(self.pid_file.clone()),
            control_sock: Some(self.control_sock.clone()),
            rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            rest_port: None,
            no_rest: true,
            webui_pid_file: None,
            acp_sock: None,
            no_acp: true,
            task_manager_sock: Some(self.task_manager_sock.clone()),
            no_recording: false,
            recordings_dir: Some(self.recordings_dir.clone()),
            remote_server: None,
            target_tokens_per_sec: None,
            upgrade_from: None,
        }
    }
}

type DaemonHandle = tokio::task::JoinHandle<Result<()>>;

/// Wait until the in-process daemon publishes a PID file that `accept`s, or
/// fail with the daemon's own result if it exits first.
///
/// There is deliberately no deadline of its own: nextest bounds the test
/// (`daemon-spawn-heavy`, 450s). The daemon publishes the PID file only after
/// it has constructed its local task manager, which opens the run's shared
/// `$AH_HOME/state.db`, and the first daemon of a run migrates it: 28s on hms
/// at load ~90 (2026-10-30), against the 5s these tests used to allow. Every
/// later daemon took 0.3-0.8s. A fixed clock therefore failed whichever test
/// came first, and said only "PID file should appear".
async fn wait_for_published_pid_file(
    handle: &mut DaemonHandle,
    path: &std::path::Path,
    accept: impl Fn(&DaemonPidFile) -> bool,
) -> DaemonPidFile {
    loop {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if accept(&parsed) {
                    return parsed;
                }
            }
        }
        tokio::select! {
            result = &mut *handle => panic!(
                "the daemon exited before publishing {}: {result:?}",
                path.display()
            ),
            () = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
    }
}

/// Wait until `events.ahr` holds `count` events, or fail with the daemon's
/// result if it exits first. The aggregator writes asynchronously after the
/// client closes its stream, so a fixed sleep read the file mid-flush under
/// load; nextest bounds the wait.
async fn wait_for_recorded_events(
    handle: Option<&mut DaemonHandle>,
    path: &std::path::Path,
    count: usize,
) -> Vec<SessionEvent> {
    let mut handle = handle;
    loop {
        let events = reconstruct_session_events(path).unwrap_or_default();
        if events.len() >= count {
            return events;
        }
        match handle.as_deref_mut() {
            Some(handle) => tokio::select! {
                result = &mut *handle => panic!(
                    "the daemon exited with {} of {count} events in {}: {result:?}",
                    events.len(),
                    path.display()
                ),
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            },
            None => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

/// G1 + G3: drive a deterministic sequence of N `SessionEvent`s through
/// the daemon and assert the resulting `events.ahr` contains exactly N
/// events in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn daemon_writes_events_ahr_matching_session_event_count() {
    let env = TestEnv::new();
    let args = env.serve_args_with_recording(60);

    let mut handle = tokio::spawn(args.run());

    let pid = wait_for_published_pid_file(&mut handle, &env.pid_file, |pid| {
        pid.task_manager_sock.is_some()
    })
    .await;
    let advertised = pid.task_manager_sock.expect("task_manager_sock present");
    assert_eq!(
        advertised, env.task_manager_sock,
        "PID file's task_manager_sock should match the bound path"
    );
    // The daemon binds every advertised socket before it writes the PID file.
    assert!(
        env.task_manager_sock.exists(),
        "task_manager_sock should be bound once the PID file advertises it"
    );

    // Connect, register, send events.
    let session_id = "g1-session";
    let mut stream = tokio::net::UnixStream::connect(&env.task_manager_sock)
        .await
        .expect("connect tm sock");
    let register =
        TaskManagerMessage::RegisterSession(ah_core::task_manager_wire::RegisterSessionPayload {
            session_id: session_id.as_bytes().to_vec(),
            last_event_seq: 0,
        });
    register.write_to(&mut stream).await.expect("write register");

    let events_in: Vec<SessionEvent> = (0..7u64)
        .map(|i| SessionEvent::status(SessionStatus::Running, 1000 + i))
        .collect();
    for ev in &events_in {
        TaskManagerMessage::SessionEvent(ev.clone())
            .write_to(&mut stream)
            .await
            .expect("write event");
    }
    // Close the stream so the daemon's read loop hits EOF and flushes.
    stream.shutdown().await.ok();
    drop(stream);

    let path = events_ahr_path(&env.recordings_dir, session_id);
    let events_out = wait_for_recorded_events(Some(&mut handle), &path, events_in.len()).await;
    assert_eq!(
        events_out.len(),
        events_in.len(),
        "expected {} events on disk, got {}",
        events_in.len(),
        events_out.len()
    );
    // Spot-check the ordering — every event is a Status(Running) with
    // monotonically increasing timestamp.
    let mut last_ts: u64 = 0;
    for ev in &events_out {
        match ev {
            SessionEvent::Status(s) => {
                assert_eq!(s.status, SessionStatus::Running);
                assert!(
                    s.timestamp >= last_ts,
                    "events should be ordered by write order"
                );
                last_ts = s.timestamp;
            }
            other => panic!("unexpected event variant: {other:?}"),
        }
    }

    handle.abort();
    let _ = handle.await;
}

/// G3 (focused): drive exactly 5 events and assert per-event count
/// matches. Mirrors G1's check but pinned at the spec-mentioned size.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn per_event_count_matches_scenario() {
    let env = TestEnv::new();
    let args = env.serve_args_with_recording(60);

    let mut handle = tokio::spawn(args.run());

    let _pid = wait_for_published_pid_file(&mut handle, &env.pid_file, |pid| {
        pid.task_manager_sock.is_some()
    })
    .await;
    assert!(env.task_manager_sock.exists());

    let session_id = "g3-session";
    let mut stream =
        tokio::net::UnixStream::connect(&env.task_manager_sock).await.expect("connect");
    TaskManagerMessage::RegisterSession(ah_core::task_manager_wire::RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 0,
    })
    .write_to(&mut stream)
    .await
    .expect("register");

    // Deterministic 5-event scenario with a mix of variants.
    let events = vec![
        SessionEvent::status(SessionStatus::Queued, 1),
        SessionEvent::status(SessionStatus::Running, 2),
        SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            "step 1".into(),
            None,
            3,
        ),
        SessionEvent::thought("plan".into(), None, 4),
        SessionEvent::status(SessionStatus::Completed, 5),
    ];
    for ev in &events {
        TaskManagerMessage::SessionEvent(ev.clone())
            .write_to(&mut stream)
            .await
            .expect("write");
    }
    stream.shutdown().await.ok();
    drop(stream);

    let path = events_ahr_path(&env.recordings_dir, session_id);
    let out = wait_for_recorded_events(Some(&mut handle), &path, 5).await;
    assert_eq!(out.len(), 5, "expected 5 events, got {}", out.len());

    handle.abort();
    let _ = handle.await;
}

/// G2: when no daemon is running, the rewired producer
/// (`connect_recorder_to_daemon_for_tests`) auto-spawns one through the
/// M3 helper, then proceeds to register + send events. Counter pattern
/// asserts the spawn closure ran exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn recorder_auto_spawns_daemon_when_absent() {
    let env = TestEnv::new();
    assert!(!env.pid_file.exists(), "pre-condition: no PID file");
    assert!(!env.task_manager_sock.exists(), "pre-condition: no tm sock");

    let counter = Arc::new(AtomicUsize::new(0));
    let counter_for_closure = counter.clone();
    let pid_file = env.pid_file.clone();
    let control_sock = env.control_sock.clone();
    let task_manager_sock = env.task_manager_sock.clone();
    let recordings_dir = env.recordings_dir.clone();

    let inproc = move |_o: EnsureDaemonOptions| -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<()>> + Send>,
    > {
        let counter = counter_for_closure.clone();
        let pid_file = pid_file.clone();
        let control_sock = control_sock.clone();
        let task_manager_sock = task_manager_sock.clone();
        let recordings_dir = recordings_dir.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            ServeArgs {
                idle_timeout: Some(30),
                daemon_child: false,
                pid_file: Some(pid_file),
                control_sock: Some(control_sock),
                rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
                rest_port: None,
                no_rest: true,
                webui_pid_file: None,
                acp_sock: None,
                no_acp: true,
                task_manager_sock: Some(task_manager_sock),
                no_recording: false,
                recordings_dir: Some(recordings_dir),
                remote_server: None,
                target_tokens_per_sec: None,
                upgrade_from: None,
            }
            .run()
            .await
        })
    };

    let session_id = "g2-session";
    let mut stream = tokio::time::timeout(
        Duration::from_secs(6),
        connect_recorder_to_daemon_for_tests(
            env.pid_file.clone(),
            env.control_sock.clone(),
            session_id,
            inproc,
        ),
    )
    .await
    .expect("connect_recorder_to_daemon_for_tests timed out")
    .expect("connect_recorder_to_daemon_for_tests failed");

    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "rewired producer must auto-spawn the daemon exactly once"
    );

    // Send a single event so we can verify the registration handshake
    // routed correctly.
    TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
        .write_to(&mut stream)
        .await
        .expect("write event");
    stream.shutdown().await.ok();
    drop(stream);

    let path = events_ahr_path(&env.recordings_dir, session_id);
    let events = wait_for_recorded_events(None, &path, 1).await;
    assert_eq!(events.len(), 1, "expected 1 event, got {}", events.len());
}

/// PID file: `daemon.pid.task_manager_sock` is populated when recording
/// is enabled and matches the bound socket path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn pid_file_carries_task_manager_sock() {
    let env = TestEnv::new();
    let args = env.serve_args_with_recording(60);

    let mut handle = tokio::spawn(args.run());

    let pid = wait_for_published_pid_file(&mut handle, &env.pid_file, |pid| {
        pid.task_manager_sock.is_some()
    })
    .await;
    assert_eq!(
        pid.task_manager_sock.unwrap(),
        env.task_manager_sock,
        "daemon.pid.task_manager_sock must match the bound path"
    );
    // The daemon pre-binds every advertised IPC socket before it writes the PID
    // file (`run_unified_server`, phase 2a), so the inode exists by now.
    assert!(
        env.task_manager_sock.exists(),
        "tm sock should be bound at {} when the PID file advertises it",
        env.task_manager_sock.display()
    );

    handle.abort();
    let _ = handle.await;
}

/// `--no-recording` honors the disable-recorder override: the daemon
/// binds only the control socket and `daemon.pid.task_manager_sock`
/// stays unset.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn no_recording_flag_skips_listener() {
    let env = TestEnv::new();
    let mut args = env.serve_args_with_recording(60);
    args.no_recording = true;

    let mut handle = tokio::spawn(args.run());
    let parsed = wait_for_published_pid_file(&mut handle, &env.pid_file, |_| true).await;
    assert!(
        env.control_sock.exists(),
        "control socket should be bound once the PID file is published"
    );
    assert!(
        parsed.task_manager_sock.is_none(),
        "daemon.pid.task_manager_sock must be unset when --no-recording is given"
    );
    assert!(
        !env.task_manager_sock.exists(),
        "task_manager_sock must not be bound when --no-recording is given"
    );

    handle.abort();
    let _ = handle.await;
}

/// How a test ends a recorder it started (NI-M7 (1)).
#[derive(Debug, Clone, Copy)]
enum RecorderEnd {
    /// A signal to the recorder's own process, as a reboot or a logout
    /// (`SIGTERM`), or a person's Ctrl-C (`SIGINT`), sends one.
    OwnSignal(libc::c_int),
    /// A stop sent to the recorder as a `TaskManagerMessage::Signal` on its
    /// session socket, as a follower sends `ah session stop`'s.
    StopRequest(u32),
}

/// Start a real `ah agent record --headless` (`--passthrough` or the native
/// recorder) of a long `sleep`, reporting to this test's in-process daemon,
/// end it with `end` once its agent runs and its first event is recorded,
/// and answer the status events the daemon recorded for the session, in
/// order. Everything is real: the `ah` binary, the daemon (in process, as
/// the other tests of this file run it), its `events.ahr`, the PTY and the
/// signal. The recorder's output goes to a log under `target/test-logs/`,
/// whose path the assertions print.
async fn recorded_statuses_after(
    label: &str,
    passthrough: bool,
    end: RecorderEnd,
) -> (Vec<SessionStatus>, PathBuf) {
    let env = TestEnv::new();
    let mut handle = tokio::spawn(env.serve_args_with_recording(120).run());
    wait_for_published_pid_file(&mut handle, &env.pid_file, |pid| {
        pid.task_manager_sock.is_some()
    })
    .await;

    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ni-m7-1");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    let log_path = log_dir.join(format!("{label}-{}.log", std::process::id()));
    let log = std::fs::File::create(&log_path).expect("log file");
    let home = env._tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    let started = env._tmp.path().join("agent-started");
    let session_socket = env._tmp.path().join("ses.sock");
    let session_id = format!("ni-m7-1-{label}");

    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    command.args(["agent", "record", "--headless"]);
    if passthrough {
        command.arg("--passthrough");
    }
    command
        .args(["--session-id", &session_id])
        .arg("--task-manager-socket")
        .arg(&env.task_manager_sock)
        .arg("--session-socket")
        .arg(&session_socket)
        .arg("--out-file")
        .arg(env._tmp.path().join("rec.ahr"))
        .args(["--", "sh", "-c", "touch \"$0\"; exec sleep 300"])
        .arg(&started)
        .env("HOME", &home)
        .env("AH_HOME", home.join("ah"))
        .env("AH_DAEMON_PID_FILE", &env.pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &env.control_sock)
        // The daemon is this test's; the recorder must not start another.
        .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
        .env("RUST_LOG", "info")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log.try_clone().expect("log")))
        .stderr(std::process::Stdio::from(log));
    for name in [
        "AH_SESSION_ID",
        "AH_TASK_MANAGER_SOCKET",
        "AH_TASK_MANAGER_DIRECT_SOCKET",
        "AH_DAEMON_INPROC",
        "AH_RECORDINGS_DIR",
        "AH_LOG_FILE",
        "AH_RECORDER_IPC_SOCKET",
        "AH_CMDTRACE_SOCKET",
        "AH_CMDTRACE_SESSION_SOCKET",
        "TMUX",
    ] {
        command.env_remove(name);
    }
    let mut tree = ah_test_process_tree::ProcessTree::new(label);
    let recorder = tree.spawn(&mut command).expect("spawn ah agent record");
    let recorder_pid = recorder.id() as libc::pid_t;
    let hint = |what: &str| {
        format!(
            "{what}; recorder log: {} ({} bytes)",
            log_path.display(),
            std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        )
    };

    // The agent runs and the daemon has the session's first event.
    let events_path = events_ahr_path(&env.recordings_dir, &session_id);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        if started.exists()
            && session_socket.exists()
            && !reconstruct_session_events(&events_path).unwrap_or_default().is_empty()
        {
            break;
        }
        if let Ok(Some(status)) = recorder.try_wait() {
            panic!(
                "{}",
                hint(&format!(
                    "the recorder ended ({status}) before its agent ran"
                ))
            );
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{}",
            hint("the recorder's agent did not start")
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // A follower that sent a stop is held open until the recorder ends: one
    // that closes at once is also read to the end, but nothing needs to race
    // that here.
    let mut _follower = None;
    match end {
        RecorderEnd::OwnSignal(signal) => {
            // SAFETY: a signal to the recorder this test spawned and has not
            // reaped.
            assert_eq!(unsafe { libc::kill(recorder_pid, signal) }, 0);
        }
        RecorderEnd::StopRequest(signal) => {
            let mut follower =
                ah_ipc::connect(&session_socket).await.expect("connect to the session socket");
            TaskManagerMessage::Signal(signal)
                .write_to(&mut follower)
                .await
                .expect("send the stop");
            follower.flush().await.ok();
            _follower = Some(follower);
        }
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let exit = loop {
        if let Ok(Some(status)) = recorder.try_wait() {
            break status;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{}",
            hint(&format!("the recorder outlived {end:?}"))
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let statuses = |events: &[SessionEvent]| {
        events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let recorded = loop {
        let recorded = statuses(&reconstruct_session_events(&events_path).unwrap_or_default());
        if recorded.last().is_some_and(SessionStatus::is_terminal) {
            break recorded;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{}",
            hint(&format!(
                "the recorder ended ({exit}) without a terminal status: {recorded:?}"
            ))
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    drop(tree);
    handle.abort();
    let _ = handle.await;
    (recorded, log_path)
}

/// The terminal status the daemon recorded for a recorder ended by `end`.
async fn assert_recorder_ends(
    label: &str,
    passthrough: bool,
    end: RecorderEnd,
    expected: SessionStatus,
) {
    let (recorded, log_path) = recorded_statuses_after(label, passthrough, end).await;
    assert_eq!(
        recorded.last(),
        Some(&expected),
        "{end:?} to the {} recorder: statuses {recorded:?}; recorder log: {}",
        if passthrough { "passthrough" } else { "native" },
        log_path.display()
    );
}

/// NI-M7 (1): a `SIGTERM` the native recorder receives (a reboot, a
/// logout) is a lost execution: the session's terminal status is
/// `interrupted`, not `stopped`.
///
/// @tag session-lifecycle
/// @tag integration
/// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_ni_m7_1_a_sigterm_to_the_native_recorder_is_interrupted() {
    assert_recorder_ends(
        "native-sigterm",
        false,
        RecorderEnd::OwnSignal(libc::SIGTERM),
        SessionStatus::Interrupted,
    )
    .await;
}

/// NI-M7 (1): the same for the headless passthrough recorder (the one fleet
/// and detached sessions run).
///
/// @tag session-lifecycle
/// @tag integration
/// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_ni_m7_1_a_sigterm_to_the_passthrough_recorder_is_interrupted() {
    assert_recorder_ends(
        "passthrough-sigterm",
        true,
        RecorderEnd::OwnSignal(libc::SIGTERM),
        SessionStatus::Interrupted,
    )
    .await;
}

/// NI-M7 (1): a deliberate stop stays `stopped`. A stop request on the
/// recorder's session socket, whose number is `SIGTERM`'s, is read as a stop
/// whatever the number, as `ah session stop`'s reaches the recorder over its
/// task-manager connection; and a headless passthrough recorder's `SIGINT`
/// (a person's Ctrl-C) is a stop.
///
/// @tag session-lifecycle
/// @tag integration
/// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_ni_m7_1_a_deliberate_stop_of_a_recorder_stays_stopped() {
    assert_recorder_ends(
        "native-stop-request",
        false,
        RecorderEnd::StopRequest(libc::SIGTERM as u32),
        SessionStatus::Stopped,
    )
    .await;
    assert_recorder_ends(
        "passthrough-sigint",
        true,
        RecorderEnd::OwnSignal(libc::SIGINT),
        SessionStatus::Stopped,
    )
    .await;
}
