// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! N2b coverage: the migrated `send_sse_event` routes `SessionEvent`s
//! through the M9 `DaemonSessionClient` and the events land in the
//! daemon's `events.ahr`. Reverting the migration breaks this test
//! because the legacy code path bypasses the daemon entirely.

use super::{daemon_spawn_args_for_recording, send_sse_event};
use ah_rest_api_contract::types::{SessionEvent, SessionStatus};
use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};
use ah_server::client::EnsureDaemonOptions;
use ah_server::pidfile::{DaemonPidFile, write_pid_file_atomic};
use ah_server::recorder::{DaemonSessionClient, RecordingAggregator};
use chrono::Utc;
use std::path::PathBuf;
use std::time::Duration;

#[test]
fn test_daemon_spawn_args_launch_unified_daemon_child() {
    let (spawn_args, _spawn_env) = daemon_spawn_args_for_recording();
    let args = spawn_args
        .iter()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect::<Vec<_>>();

    assert!(
        args.windows(3).any(|window| window[0] == "daemon"
            && window[1] == "serve"
            && window[2] == "--daemon-child"),
        "daemon session client must spawn the unified daemon, got {args:?}"
    );
    assert!(
        args.windows(2).any(|window| window[0] == "--log-file" && !window[1].is_empty()),
        "daemon child spawn args should include a log file"
    );
    assert!(
        args.windows(2).any(|window| window[0] == "--rest-port" && window[1] == "0"),
        "recording auto-daemons should use an OS-assigned REST port, got {args:?}"
    );
    assert!(
        args.windows(2).any(|window| window[0] == "--pid-file" && !window[1].is_empty()),
        "daemon child spawn args should pin the PID file path"
    );
    assert!(
        args.windows(2)
            .any(|window| window[0] == "--control-sock" && !window[1].is_empty()),
        "daemon child spawn args should pin the control socket path"
    );
    assert!(
        args.windows(2)
            .any(|window| window[0] == "--task-manager-sock" && !window[1].is_empty()),
        "daemon child spawn args should pin the task-manager socket path"
    );
}

struct InProcDaemon {
    _tmp: tempfile::TempDir,
    pid_file: PathBuf,
    control_sock: PathBuf,
    task_manager_sock: PathBuf,
    recordings_dir: PathBuf,
}

impl InProcDaemon {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = tmp.path().join("daemon.sock");
        let task_manager_sock = tmp.path().join("tm.sock");
        let recordings_dir = tmp.path().join("recordings");
        std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
        Self {
            _tmp: tmp,
            pid_file,
            control_sock,
            task_manager_sock,
            recordings_dir,
        }
    }
}

#[derive(Clone)]
struct InProcDaemonHandles {
    pid_file: PathBuf,
    control_sock: PathBuf,
    task_manager_sock: PathBuf,
    recordings_dir: PathBuf,
}

impl From<&InProcDaemon> for InProcDaemonHandles {
    fn from(d: &InProcDaemon) -> Self {
        Self {
            pid_file: d.pid_file.clone(),
            control_sock: d.control_sock.clone(),
            task_manager_sock: d.task_manager_sock.clone(),
            recordings_dir: d.recordings_dir.clone(),
        }
    }
}

async fn run_inproc_daemon(env: InProcDaemonHandles) -> anyhow::Result<()> {
    let InProcDaemonHandles {
        pid_file,
        control_sock,
        task_manager_sock,
        recordings_dir,
    } = env;
    let aggregator = RecordingAggregator::new(recordings_dir);
    let mut control_listener = ah_ipc::IpcListener::bind(&control_sock)?;
    let mut tm_listener = ah_ipc::IpcListener::bind(&task_manager_sock)?;

    // On Unix, `IpcListener::bind` creates a socket file at the given
    // path, so the daemon-client's `read_pid_file` poll - which waits
    // for `task_manager_sock.exists()` before dialing - observes the
    // socket coming online. On Windows the listener is a named pipe and
    // no file is ever created at the filesystem path, so that poll would
    // spin until timeout. Drop placeholder marker files so the poll sees
    // the sockets as published, faithfully emulating the Unix daemon.
    #[cfg(windows)]
    {
        let _ = std::fs::File::create(&control_sock);
        let _ = std::fs::File::create(&task_manager_sock);
    }

    let pid_contents = DaemonPidFile {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        started_at: Utc::now().to_rfc3339(),
        control_sock: control_sock.clone(),
        task_manager_sock: Some(task_manager_sock.clone()),
        ..Default::default()
    };
    write_pid_file_atomic(&pid_file, &pid_contents)?;

    tokio::spawn(async move { while control_listener.accept().await.is_ok() {} });

    tokio::spawn(async move {
        while let Ok(stream) = tm_listener.accept().await {
            let agg = aggregator.clone();
            tokio::spawn(async move {
                let _ = agg.handle_connection(stream).await;
            });
        }
    });

    tokio::time::sleep(Duration::from_secs(30)).await;
    Ok(())
}

fn make_inproc_client(env: &InProcDaemon, session_id: &str) -> DaemonSessionClient {
    let handles = InProcDaemonHandles::from(env);
    DaemonSessionClient::open_for_tests(
        session_id.to_string(),
        env.pid_file.clone(),
        env.control_sock.clone(),
        move |_opts: EnsureDaemonOptions| {
            let handles = handles.clone();
            Box::pin(async move {
                let _ = run_inproc_daemon(handles).await;
                Ok(())
            })
        },
    )
}

async fn wait_for_event_count(
    events_path: &std::path::Path,
    expected: usize,
    timeout: Duration,
) -> Vec<SessionEvent> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if events_path.exists() {
            if let Ok(events) = reconstruct_session_events(events_path) {
                if events.len() >= expected {
                    return events;
                }
            }
        }
        if std::time::Instant::now() >= deadline {
            let got = if events_path.exists() {
                reconstruct_session_events(events_path).unwrap_or_default()
            } else {
                Vec::new()
            };
            panic!(
                "timed out waiting for {expected} events at {}; got {} so far",
                events_path.display(),
                got.len()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The fake child only supplies PTY ownership; watcher parsing, fusion,
/// IPC transport and the daemon AHR writer are real.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn record_direct_fusion_routes_tool_use_into_daemon_events_ahr() {
    use ah_recorder::{AhrWriter, PtyEvent, RecordingSession, WriterConfig};
    let env = InProcDaemon::new();
    let session_id = "sess-direct-fusion";
    let mut client = Some(super::DaemonEventForwarder::new(
        make_inproc_client(&env, session_id),
        None,
    ));
    let writer = AhrWriter::create(
        env._tmp.path().join("recording.ahr"),
        WriterConfig::default(),
    )
    .unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<PtyEvent>();
    drop(tx);
    let mut session = RecordingSession::new(
        None,
        std::thread::spawn(|| Ok(())),
        Box::new(super::fm1_recorder_fusion_tests::NoopChildKiller),
        rx,
        Some(writer),
        None,
    );
    session.enable_fusion_buffer(super::FusionConfig::default());
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/dual_ui/codex.rollout.jsonl");
    let events = super::fm1_recorder_fusion_tests::drain_codex_events(fixture).await;
    assert!(!events.is_empty());
    let mut tool_names = std::collections::HashMap::new();
    let mut projector = ah_agents::NativeSessionApiProjector::default();
    for event in &events {
        super::feed_direct_session_file_event(
            &mut session,
            &mut tool_names,
            &mut projector,
            &mut client,
            event,
        )
        .await;
    }
    session.flush_fusion_all().unwrap();
    session.finalize().await.unwrap();
    send_sse_event(
        &mut client,
        SessionEvent::status(
            SessionStatus::Completed,
            Utc::now().timestamp_millis() as u64,
        ),
    )
    .await
    .unwrap();
    client.take().unwrap().close().await.unwrap();
    let events_path = events_ahr_path(&env.recordings_dir, session_id);
    let events = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let events = reconstruct_session_events(&events_path).unwrap_or_default();
            if matches!(events.last(), Some(SessionEvent::Status(status)) if status.status == SessionStatus::Completed) { break events; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("daemon must persist final status barrier");
    let log = super::session_metadata_tests::write_test_log(
        "record_direct_fusion_routes_tool_use_into_daemon_events_ahr",
        &format!("{events:#?}"),
    );
    assert!(
        events.iter().any(|event| matches!(event, SessionEvent::ToolUse(tool)
        if tool.timestamp > 1_000_000_000_000)),
        "tool_use in milliseconds missing; log={}",
        log.display()
    );
    assert!(
        events.iter().any(|event| matches!(event, SessionEvent::Log(_))),
        "agent log missing; log={}",
        log.display()
    );
}

/// The native old runner of a failed hand-over keeps its daemon connection
/// until the outcome is known (so the daemon's disconnected-recorder grace
/// does not stop the session while the new runner starts), says why it
/// failed with a reason code on that connection, and then closes it and
/// exits `EX_TEMPFAIL`. The daemon is the real aggregator and event writer.
///
/// The rollback that follows the failure (§ Failure and rollback) has
/// nothing to restore here (no state directory), so it fails at once; the
/// daemon is then told why, with the command that resumes the agent's own
/// session by hand, and that the session ended `interrupted`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_native_handover_sends_the_failed_event_and_closes_the_daemon_client() {
    let env = InProcDaemon::new();
    let session_id = "sess-handover-failed";
    let mut forwarder =
        super::DaemonEventForwarder::new(make_inproc_client(&env, session_id), None);
    let emitted = forwarder.emitted_counter();
    forwarder.send(SessionEvent::status(SessionStatus::Running, 1));
    // What the manifest's last sequence is read from: the queue has reached
    // the client, and the connection is still open.
    forwarder.drain().await;
    assert!(emitted.load(std::sync::atomic::Ordering::SeqCst) >= 1);

    let outcome = super::SuccessorOutcome::Failed(
        crate::runner_handover::HandoverFailure::SuccessorExited,
        Vec::new(),
    );
    let dir = tempfile::tempdir().unwrap();
    let context = crate::runner_handover::HandoverContext {
        session_id: session_id.into(),
        generation: 1,
        manifest_path: dir.path().join("s.json"),
        environment: Vec::new(),
        session_socket: dir.path().join("s.sock"),
        recording: None,
        pty: (80, 24),
        workspace: None,
        command: "ah".into(),
        args: Vec::new(),
        software: "claude".into(),
        recorder: Default::default(),
        resume_launch: None,
        launch_sandbox: None,
        own_exe: None,
        rollback: false,
    };
    let plan = crate::runner_handover::StopPlan {
        handoff_file: dir.path().join("s.handoff.json"),
        quit: Vec::new(),
        clear_input: Vec::new(),
        program: "ah".into(),
        native_session_id: "native-1".into(),
        previous_agent: None,
    };
    let slot = super::RecorderTerminalStatus::default();
    let error = super::conclude_native_handover(
        &context,
        &plan,
        &[],
        Some(forwarder),
        outcome,
        Some(&slot),
    )
    .await
    .expect_err("a failed hand-over is an error");
    // The rollback failed too, so the session ended: the launch hosting
    // this runner keeps the terminal status `interrupted` and is not told
    // the session went on under another runner.
    assert_eq!(slot.get(), Some(SessionStatus::Interrupted));
    assert!(
        !slot.handed_over(),
        "a failed rollback leaves no hand-over mark"
    );
    let exit = error
        .downcast_ref::<crate::runner_handover::RunnerExit>()
        .expect("it ends the runner with EX_TEMPFAIL");
    assert_eq!(exit.code, crate::runner_handover::EX_TEMPFAIL);

    let events_path = events_ahr_path(&env.recordings_dir, session_id);
    let events = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let events = reconstruct_session_events(&events_path).unwrap_or_default();
            if events.iter().any(|event| {
                matches!(event,
                SessionEvent::SessionActivityObservation(o) if o.name == b"session.upgrade.failed")
            }) {
                break events;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the daemon must record the failure");
    let payload = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::SessionActivityObservation(o) if o.name == b"session.upgrade.failed" => {
                Some(o.payload.clone())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&payload).unwrap(),
        serde_json::json!({ "reason": "successor-exited" })
    );

    // The rollback could not go on: the daemon is told, and the session
    // ends `interrupted`.
    let events = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let events = reconstruct_session_events(&events_path).unwrap_or_default();
            if events.iter().any(|event| {
                matches!(event,
                SessionEvent::Status(status) if status.status == SessionStatus::Interrupted)
            }) {
                break events;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the daemon must record that the session ended interrupted");
    let failed = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::SessionActivityObservation(o)
                if o.name == b"session.upgrade.rollback_failed" =>
            {
                Some(o.payload.clone())
            }
            _ => None,
        })
        .expect("the rollback's failure is recorded");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&failed).unwrap(),
        serde_json::json!({
            "reason": "native-files-not-restored",
            "resume_command": "claude --resume native-1",
        })
    );
}

/// A daemon that accepts the recorder's connections and never reads them:
/// one too slow to read (a blocked event loop). The only stand-in in the
/// test below: it is the real client over a real socket, and what is
/// under test is how the runner reads its own numbering while the daemon
/// stalls it.
async fn run_stalled_daemon(env: InProcDaemonHandles) -> anyhow::Result<()> {
    let InProcDaemonHandles {
        pid_file,
        control_sock,
        task_manager_sock,
        ..
    } = env;
    let mut control_listener = ah_ipc::IpcListener::bind(&control_sock)?;
    let mut tm_listener = ah_ipc::IpcListener::bind(&task_manager_sock)?;
    write_pid_file_atomic(
        &pid_file,
        &DaemonPidFile {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at: Utc::now().to_rfc3339(),
            control_sock: control_sock.clone(),
            task_manager_sock: Some(task_manager_sock.clone()),
            ..Default::default()
        },
    )?;
    tokio::spawn(async move { while control_listener.accept().await.is_ok() {} });
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok(stream) = tm_listener.accept().await {
            held.push(stream);
        }
    });
    tokio::time::sleep(Duration::from_secs(60)).await;
    Ok(())
}

/// `last_emitted_frame_seq` is exact: it covers an event whose send is
/// stalled on a daemon that does not read, because the event is numbered
/// when it is queued. Read after the flush, as it was, the count lagged by
/// the event in flight, the successor's first event took that event's
/// number, and the daemon, which drops a sequence it has seen, lost one of
/// the two (the "drain() undercount" of the LU-M6 hand-off).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn last_emitted_frame_seq_counts_an_event_whose_send_is_stalled() {
    let env = InProcDaemon::new();
    let handles = InProcDaemonHandles::from(&env);
    let client = DaemonSessionClient::open_for_tests(
        "sess-stalled".to_string(),
        env.pid_file.clone(),
        env.control_sock.clone(),
        move |_opts: EnsureDaemonOptions| {
            let handles = handles.clone();
            Box::pin(async move {
                let _ = run_stalled_daemon(handles).await;
                Ok(())
            })
        },
    );
    let mut forwarder = super::DaemonEventForwarder::new(client, None);
    let emitted = forwarder.emitted_counter();
    // Larger than the socket's buffers, so its write cannot finish while
    // the daemon does not read.
    let big = "x".repeat(32 * 1024 * 1024);
    forwarder.send(SessionEvent::log(
        ah_rest_api_contract::SessionLogLevel::Info,
        big,
        None,
        1,
    ));
    // What the hand-over waits for before it reads the number: the queue to
    // be sent, which a stalled daemon does not allow, so it gives up at its
    // bound and not after a fixed pause.
    let started = std::time::Instant::now();
    forwarder.drain().await;
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        emitted.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the event in flight is numbered: the successor must start after it"
    );
}

/// The count covers the events still queued behind a stalled one, not only
/// the one in flight: they are numbered when accepted, so the successor
/// starts after all of them even though the worker never reached them and
/// `drain` gave up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn last_emitted_frame_seq_counts_events_queued_behind_a_stalled_one() {
    let env = InProcDaemon::new();
    let handles = InProcDaemonHandles::from(&env);
    let client = DaemonSessionClient::open_for_tests(
        "sess-stalled-queue".to_string(),
        env.pid_file.clone(),
        env.control_sock.clone(),
        move |_opts: EnsureDaemonOptions| {
            let handles = handles.clone();
            Box::pin(async move {
                let _ = run_stalled_daemon(handles).await;
                Ok(())
            })
        },
    );
    let mut forwarder = super::DaemonEventForwarder::new(client, Some(10));
    let emitted = forwarder.emitted_counter();
    let big = "x".repeat(32 * 1024 * 1024);
    forwarder.send(SessionEvent::log(
        ah_rest_api_contract::SessionLogLevel::Info,
        big,
        None,
        1,
    ));
    // Let the worker take the first and stall in its flush.
    tokio::time::sleep(Duration::from_millis(300)).await;
    forwarder.send(SessionEvent::status(SessionStatus::Running, 2));
    forwarder.send(SessionEvent::status(SessionStatus::Running, 3));
    assert_eq!(
        emitted.load(std::sync::atomic::Ordering::SeqCst),
        13,
        "10 from the predecessor, then the stalled event and the two queued behind it"
    );
}

/// `drain` waits for the queue to be sent and no longer than that: with a
/// healthy daemon it returns as soon as the events are through, with no
/// fixed pause.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drain_returns_once_the_queued_events_are_sent() {
    let env = InProcDaemon::new();
    let session_id = "sess-drain-prompt";
    let mut forwarder =
        super::DaemonEventForwarder::new(make_inproc_client(&env, session_id), None);
    for n in 1..=3 {
        forwarder.send(SessionEvent::status(SessionStatus::Running, n));
    }
    let started = std::time::Instant::now();
    forwarder.drain().await;
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        forwarder.emitted_counter().load(std::sync::atomic::Ordering::SeqCst),
        3
    );
    let events_path = events_ahr_path(&env.recordings_dir, session_id);
    wait_for_event_count(&events_path, 3, Duration::from_secs(10)).await;
}

/// A deliberately unread bounded channel models a stalled socket writer;
/// the producer's real queue path must stay nonblocking and count overflow.
#[tokio::test]
async fn recorder_daemon_backpressure_never_blocks_the_producer() {
    let log = std::env::temp_dir().join(format!(
        "recorder-backpressure-{}.log",
        uuid::Uuid::new_v4()
    ));
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let mut client = super::DaemonEventForwarder {
        tx,
        worker: tokio::spawn(async {}),
        dropped: 0,
        emitted: Default::default(),
        accepted: Default::default(),
        settled: Default::default(),
        account_handoff: Box::new(super::ProducerAccountHandoff::disabled("backpressure")),
    };
    for _ in 0..100 {
        client.send(SessionEvent::status(SessionStatus::Running, 1));
    }
    std::fs::write(&log, format!("dropped={}\n", client.dropped)).unwrap();
    assert_eq!(client.dropped, 99, "{}", log.display());
    client.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn record_send_sse_event_routes_status_into_daemon_events_ahr() {
    let env = InProcDaemon::new();
    let session_id = "sess-record-1";
    let mut client = Some(super::DaemonEventForwarder::new(
        make_inproc_client(&env, session_id),
        None,
    ));

    let status_event =
        SessionEvent::status(SessionStatus::Running, Utc::now().timestamp_millis() as u64);
    send_sse_event(&mut client, status_event).await.expect("send");

    let completed_event = SessionEvent::status(
        SessionStatus::Completed,
        Utc::now().timestamp_millis() as u64,
    );
    send_sse_event(&mut client, completed_event).await.expect("send");

    // Drain pending events to disk.
    if let Some(c) = client.take() {
        c.close().await.expect("close");
    }

    let events_path = events_ahr_path(&env.recordings_dir, session_id);
    let events = wait_for_event_count(&events_path, 2, Duration::from_secs(10)).await;
    assert_eq!(events.len(), 2, "expected exactly two status events");
    match (&events[0], &events[1]) {
        (SessionEvent::Status(first), SessionEvent::Status(second)) => {
            assert_eq!(first.status, SessionStatus::Running);
            assert_eq!(second.status, SessionStatus::Completed);
        }
        other => panic!("unexpected event variants: {other:?}"),
    }
}

// The full recorder's projection numbers the session's account handoff
// (FM2 Spec Changes records 20 and 22); its test lives in a file of its
// own to keep this one under the repository's large-file limit.
mod account_handoff;
