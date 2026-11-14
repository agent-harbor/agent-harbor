// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10 integration tests: daemon upstream-streaming of AHR events to a
//! configured `--remote-server`.
//!
//! Acceptance criteria covered:
//! - J2 — in-order delivery (mock server receives 100 events in order)
//! - J3 — network drop + resume (mock returns 503 mid-session, then
//!   recovers; daemon retries and final state has all 100 events)
//! - The usage-timing carrier (`specs/LLM-Request-Capture.md` LRC-AREQ2
//!   "Spending rate"; `specs/Daemon-Hot-Upgrades.md` § Daemon Recording
//!   Aggregator): a runner's usage record that knows its first-usage time
//!   reaches the hub with it, and no build combination leaves a gap in the
//!   uploaded numbering.
//!
//! The mock checks every batch with the hub's own rule
//! (`ah_rest_server::handlers::recording::validate_length_prefixed_frames`,
//! the agent events of a batch running on to its `last_event_seq`) and
//! answers 400 as the hub does, which the uploader treats as terminal; it
//! stands in for the hub only so the test needs no database.

#![cfg(unix)]

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use ah_cli::daemon::ServeArgs;
use ah_recorder::format::Record;
use ah_rest_api_contract::{
    RecordingAppendRequest, RecordingAppendResponse, RecordingFinalizeRequest,
    RecordingFinalizeResponse,
};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_server::client::EnsureDaemonOptions;
use ah_server::recorder::DaemonSessionClient;
use anyhow::Result;
use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Router, response::IntoResponse};
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::Instant;

// ---------------------------------------------------------------------------
// Mock REST server
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MockServerInner {
    received_seqs: Vec<u64>,
    fail_after_seq: Option<u64>,
    /// Each session's accepted sequence numbers and agent-event payloads.
    by_session: std::collections::HashMap<String, Vec<(u64, Vec<u8>)>>,
    /// The batches the hub's rule refused, with why.
    refused: Vec<String>,
}

#[derive(Clone, Default)]
struct MockServer {
    inner: Arc<AsyncMutex<MockServerInner>>,
}

impl MockServer {
    async fn snapshot(&self) -> Vec<u64> {
        self.inner.lock().await.received_seqs.clone()
    }

    async fn set_fail_after(&self, seq: Option<u64>) {
        self.inner.lock().await.fail_after_seq = seq;
    }
}

async fn mock_append(
    State(mock): State<MockServer>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<RecordingAppendRequest>,
) -> Result<Json<RecordingAppendResponse>, (StatusCode, String)> {
    let mut state = mock.inner.lock().await;
    if let Err(error) = ah_rest_server::handlers::recording::validate_length_prefixed_frames(
        &body.frames,
        None,
        Some(body.last_event_seq),
    ) {
        state.refused.push(format!("{session_id}: {error}"));
        return Err((StatusCode::BAD_REQUEST, error.to_string()));
    }
    if let Some(threshold) = state.fail_after_seq {
        let already = state.received_seqs.last().copied().unwrap_or(0);
        if already >= threshold {
            return Err((StatusCode::SERVICE_UNAVAILABLE, "transient".into()));
        }
    }

    let mut frames = body.frames.as_slice();
    let mut seqs_in_batch: Vec<u64> = Vec::new();
    let mut payloads_in_batch: Vec<Vec<u8>> = Vec::new();
    while !frames.is_empty() {
        if frames.len() < 4 {
            return Err((StatusCode::BAD_REQUEST, "truncated prefix".into()));
        }
        let len = u32::from_le_bytes([frames[0], frames[1], frames[2], frames[3]]) as usize;
        frames = &frames[4..];
        if frames.len() < len {
            return Err((StatusCode::BAD_REQUEST, "frame body short".into()));
        }
        let body = &frames[..len];
        frames = &frames[len..];
        let (rec, _) = Record::parse_from_bytes(body)
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("parse: {e}")))?;
        match rec {
            Record::AgentEvent(ev) => {
                seqs_in_batch.push(ev.event_idx as u64);
                payloads_in_batch.push(ev.payload.clone());
            }
            _ => {
                return Err((StatusCode::BAD_REQUEST, "unexpected record variant".into()));
            }
        }
    }

    let last_in_batch = match seqs_in_batch.last().copied() {
        Some(v) => v,
        None => {
            return Err((StatusCode::BAD_REQUEST, "empty batch".into()));
        }
    };
    if last_in_batch != body.last_event_seq {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "last_event_seq mismatch: header {} vs body {}",
                body.last_event_seq, last_in_batch
            ),
        ));
    }

    let session = state.by_session.entry(session_id).or_default();
    let prev = session.last().map(|(seq, _)| *seq).unwrap_or(0);
    for seq in &seqs_in_batch {
        if *seq <= prev && !session.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("non-monotonic seq: prev {prev} new {seq}"),
            ));
        }
    }
    session.extend(seqs_in_batch.iter().copied().zip(payloads_in_batch));
    state.received_seqs.extend(seqs_in_batch);

    Ok(Json(RecordingAppendResponse {
        acknowledged_seq: body.last_event_seq,
    }))
}

async fn mock_finalize(
    State(_mock): State<MockServer>,
    AxumPath(_session_id): AxumPath<String>,
    Json(_body): Json<RecordingFinalizeRequest>,
) -> impl IntoResponse {
    Json(RecordingFinalizeResponse {
        finalized_at: chrono::Utc::now().to_rfc3339(),
    })
}

async fn spawn_mock_server() -> (MockServer, String, tokio::task::JoinHandle<()>) {
    let mock = MockServer::default();
    let app = Router::new()
        .route("/api/v1/sessions/:id/recording/append", post(mock_append))
        .route(
            "/api/v1/sessions/:id/recording/finalize",
            post(mock_finalize),
        )
        .with_state(mock.clone());

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind 127.0.0.1:0");
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{}", addr);
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (mock, url, join)
}

// ---------------------------------------------------------------------------
// In-process daemon harness (mirrors daemon_reconnect.rs)
// ---------------------------------------------------------------------------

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
}

fn make_inproc_daemon(
    pid_file: PathBuf,
    control_sock: PathBuf,
    task_manager_sock: PathBuf,
    recordings_dir: PathBuf,
    counter: Arc<AtomicUsize>,
    stop_flag: Arc<AtomicBool>,
    remote_url: String,
) -> impl Fn(
    EnsureDaemonOptions,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
+ Send
+ Sync
+ 'static {
    move |_opts| {
        let pid_file = pid_file.clone();
        let control_sock = control_sock.clone();
        let task_manager_sock = task_manager_sock.clone();
        let recordings_dir = recordings_dir.clone();
        let counter = counter.clone();
        let stop_flag = stop_flag.clone();
        let remote_url = remote_url.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            stop_flag.store(false, Ordering::SeqCst);
            let stop_flag_clone = stop_flag.clone();
            let serve_args = ServeArgs {
                idle_timeout: Some(60),
                daemon_child: false,
                pid_file: Some(pid_file.clone()),
                control_sock: Some(control_sock.clone()),
                rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
                rest_port: None,
                no_rest: true,
                webui_pid_file: None,
                acp_sock: None,
                no_acp: true,
                task_manager_sock: Some(task_manager_sock.clone()),
                no_recording: false,
                recordings_dir: Some(recordings_dir.clone()),
                remote_server: Some(remote_url.clone()),
                target_tokens_per_sec: None,
                upgrade_from: None,
            };
            tokio::select! {
                res = serve_args.run() => res,
                _ = async {
                    while !stop_flag_clone.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                } => {
                    let _ = std::fs::remove_file(&pid_file);
                    let _ = std::fs::remove_file(&control_sock);
                    let _ = std::fs::remove_file(&task_manager_sock);
                    Ok(())
                }
            }
        })
    }
}

async fn wait_until<F: Fn() -> bool>(predicate: F, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    predicate()
}

// ---------------------------------------------------------------------------
// J2 — in-order delivery
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn j2_in_order_delivery_to_mock_server() {
    let env = TestEnv::new();
    let counter = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let (mock, url, _join) = spawn_mock_server().await;

    let inproc = make_inproc_daemon(
        env.pid_file.clone(),
        env.control_sock.clone(),
        env.task_manager_sock.clone(),
        env.recordings_dir.clone(),
        counter.clone(),
        stop_flag.clone(),
        url,
    );

    let session_id = "j2-session";
    let mut client = DaemonSessionClient::open_for_tests(
        session_id.to_string(),
        env.pid_file.clone(),
        env.control_sock.clone(),
        inproc,
    );

    for ts in 1..=100u64 {
        client.send(SessionEvent::status(SessionStatus::Running, ts)).await.unwrap();
    }

    // Bounded wait: the uploader flushes every ~250ms and batches up to
    // 32 frames; 100 events should complete within a few seconds well
    // under the 30s spec ceiling.
    let mock_for_check = mock.clone();
    let saw_all = wait_until(
        || {
            let m = mock_for_check.clone();
            // Block-on a short async — we cannot here, so use try_lock.
            let s = m.inner.try_lock();
            match s {
                Ok(g) => g.received_seqs.len() >= 100,
                Err(_) => false,
            }
        },
        Duration::from_secs(30),
    )
    .await;
    assert!(saw_all, "mock server should receive all 100 frames");

    let received = mock.snapshot().await;
    assert_eq!(
        received.len(),
        100,
        "expected 100 events at the mock, got {}",
        received.len()
    );
    let expected: Vec<u64> = (1..=100u64).collect();
    assert_eq!(received, expected, "received seq order must be 1..=100");

    let _ = client.close().await;
    stop_flag.store(true, Ordering::SeqCst);
    let pid_file = env.pid_file.clone();
    let _ = wait_until(move || !pid_file.exists(), Duration::from_secs(3)).await;
}

// ---------------------------------------------------------------------------
// J3 — network drop + resume
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn j3_network_drop_then_resume() {
    let env = TestEnv::new();
    let counter = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let (mock, url, _join) = spawn_mock_server().await;

    // Configure the mock to start failing once it has acknowledged frames
    // through seq=50 (matches the spec's "after frame 50").
    mock.set_fail_after(Some(50)).await;

    let inproc = make_inproc_daemon(
        env.pid_file.clone(),
        env.control_sock.clone(),
        env.task_manager_sock.clone(),
        env.recordings_dir.clone(),
        counter.clone(),
        stop_flag.clone(),
        url,
    );

    let session_id = "j3-session";
    let mut client = DaemonSessionClient::open_for_tests(
        session_id.to_string(),
        env.pid_file.clone(),
        env.control_sock.clone(),
        inproc,
    );

    for ts in 1..=100u64 {
        client.send(SessionEvent::status(SessionStatus::Running, ts)).await.unwrap();
    }

    let mock_for_phase1 = mock.clone();
    let saw_50 = wait_until(
        || match mock_for_phase1.inner.try_lock() {
            Ok(g) => g.received_seqs.len() >= 50,
            Err(_) => false,
        },
        Duration::from_secs(30),
    )
    .await;
    assert!(saw_50, "mock should ack at least 50 frames before failing");

    // Mock should remain stuck around 50 for a brief window — the daemon's
    // backoff is 1s on the first transient error.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mid = mock.snapshot().await;
    assert!(
        mid.len() >= 50 && mid.len() < 100,
        "mock should be stuck under 100 (got {})",
        mid.len()
    );

    // "Restart" the mock server: clear the fail-after threshold so future
    // appends succeed.
    mock.set_fail_after(None).await;

    // Bounded wait: the uploader's first backoff is 1s, then 2s, then 5s.
    // 100 frames should arrive within ~10s after recovery.
    let mock_for_phase2 = mock.clone();
    let saw_all = wait_until(
        || match mock_for_phase2.inner.try_lock() {
            Ok(g) => g.received_seqs.len() >= 100,
            Err(_) => false,
        },
        Duration::from_secs(30),
    )
    .await;
    assert!(saw_all, "mock should receive all 100 frames after recovery");

    let received = mock.snapshot().await;
    assert_eq!(
        received.len(),
        100,
        "expected exactly 100 frames at the mock, got {}",
        received.len()
    );

    // Verify ordering and uniqueness.
    let mut sorted = VecDeque::from(received.clone());
    let mut prev = 0u64;
    while let Some(v) = sorted.pop_front() {
        assert!(v > prev, "non-monotonic seq: {prev} -> {v}");
        prev = v;
    }
    let expected: Vec<u64> = (1..=100u64).collect();
    assert_eq!(
        received, expected,
        "received seq sequence must be 1..=100 with no duplicates and no gaps"
    );

    let _ = client.close().await;
    stop_flag.store(true, Ordering::SeqCst);
    let pid_file = env.pid_file.clone();
    let _ = wait_until(move || !pid_file.exists(), Duration::from_secs(3)).await;
}

// ---------------------------------------------------------------------------
// The usage-timing carrier on the runner's task-manager connection
// ---------------------------------------------------------------------------

/// A usage record of request `request_id`, with its first-usage time
/// (0: unknown, as a runner that predates the time sends it).
fn usage_record(request_id: &str, first_usage_at_ms: u64) -> SessionEvent {
    SessionEvent::LlmUsage(ah_rest_api_contract::SessionLlmUsageEvent {
        request_id: request_id.as_bytes().to_vec(),
        role: b"main".to_vec(),
        model: b"claude-opus-5-5".to_vec(),
        source: b"local-proxy".to_vec(),
        started_at_ms: 1_000,
        completed_at_ms: 9_000,
        timestamp: 9,
        first_usage_at_ms,
        ..Default::default()
    })
}

/// Wait until the mock holds `count` frames of `session`, or the deadline.
async fn wait_for_session(mock: &MockServer, session: &str, count: usize) -> Vec<(u64, Vec<u8>)> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let frames = mock.inner.lock().await.by_session.get(session).cloned().unwrap_or_default();
        if frames.len() >= count || Instant::now() >= deadline {
            return frames;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The `firstUsageAtMs` of the usage record in each uploaded payload that is
/// one, by request id.
fn uploaded_first_usage(frames: &[(u64, Vec<u8>)]) -> Vec<(String, Option<u64>)> {
    frames
        .iter()
        .filter_map(|(_, payload)| serde_json::from_slice::<serde_json::Value>(payload).ok())
        .filter(|event| event["type"] == "llm_usage")
        .map(|event| {
            (
                event["requestId"].as_str().unwrap_or_default().to_string(),
                event["firstUsageAtMs"].as_u64(),
            )
        })
        .collect()
}

/// This runner (`DaemonSessionClient`) to this daemon: a usage record that
/// knows its time is preceded by a carrier numbered 0, so the daemon's
/// upload runs on 1..=5 with no gap (the hub's rule accepts every batch),
/// and the record reaches the hub with `firstUsageAtMs`; a record without a
/// time reaches it without.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_timed_usage_record_is_uploaded_with_its_time_and_without_a_gap() {
    let env = TestEnv::new();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let (mock, url, _join) = spawn_mock_server().await;
    let inproc = make_inproc_daemon(
        env.pid_file.clone(),
        env.control_sock.clone(),
        env.task_manager_sock.clone(),
        env.recordings_dir.clone(),
        Arc::new(AtomicUsize::new(0)),
        stop_flag.clone(),
        url,
    );
    let session = "timing-session";
    let mut client = DaemonSessionClient::open_for_tests(
        session.to_string(),
        env.pid_file.clone(),
        env.control_sock.clone(),
        inproc,
    );
    client.send(SessionEvent::status(SessionStatus::Running, 1)).await.unwrap();
    client.send(usage_record("req-timed", 4_500)).await.unwrap();
    client.send(SessionEvent::status(SessionStatus::Running, 3)).await.unwrap();
    client.send(usage_record("req-untimed", 0)).await.unwrap();
    client.send(SessionEvent::status(SessionStatus::Running, 5)).await.unwrap();

    let frames = wait_for_session(&mock, session, 5).await;
    let refused = mock.inner.lock().await.refused.clone();
    assert!(
        refused.is_empty(),
        "the hub's rule refused a batch: {refused:?}"
    );
    assert_eq!(
        frames.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5],
        "the upload runs on with no gap"
    );
    assert_eq!(
        uploaded_first_usage(&frames),
        vec![
            ("req-timed".to_string(), Some(4_500)),
            ("req-untimed".to_string(), None)
        ]
    );

    let _ = client.close().await;
    stop_flag.store(true, Ordering::SeqCst);
    let pid_file = env.pid_file.clone();
    let _ = wait_until(move || !pid_file.exists(), Duration::from_secs(3)).await;
}

/// A runner that predates the carrier (its frames written as such a runner
/// writes them: records numbered 1, 2, 3, no carrier), and a carrier this
/// daemon cannot use (a frame numbered 0 that is no usage timing): the
/// upload still runs on 1..=3 and the record has no time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn an_older_runner_and_a_stray_carrier_leave_no_gap() {
    use ah_core::task_manager_wire::{
        RegisterSessionPayload, SessionEventSeqPayload, TaskManagerMessage,
    };
    use ssz::Encode as _;
    let env = TestEnv::new();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let (mock, url, _join) = spawn_mock_server().await;
    let inproc = make_inproc_daemon(
        env.pid_file.clone(),
        env.control_sock.clone(),
        env.task_manager_sock.clone(),
        env.recordings_dir.clone(),
        Arc::new(AtomicUsize::new(0)),
        stop_flag.clone(),
        url,
    );
    // Start the daemon through a client of another session.
    let mut boot = DaemonSessionClient::open_for_tests(
        "boot-session".to_string(),
        env.pid_file.clone(),
        env.control_sock.clone(),
        inproc,
    );
    boot.send(SessionEvent::status(SessionStatus::Running, 1)).await.unwrap();

    let session = "older-runner-session";
    let mut stream = ah_ipc::connect(&env.task_manager_sock).await.expect("connect");
    TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session.as_bytes().to_vec(),
        last_event_seq: 0,
    })
    .write_to(&mut stream)
    .await
    .unwrap();
    let frames = [
        SessionEventSeqPayload::new(1, &SessionEvent::status(SessionStatus::Running, 1)),
        SessionEventSeqPayload {
            seq: ah_core::task_manager_wire::USAGE_TIMING_CARRIER_SEQ,
            event_bytes: SessionEvent::status(SessionStatus::Running, 2).as_ssz_bytes(),
        },
        SessionEventSeqPayload::new(2, &usage_record("req-older", 0)),
        SessionEventSeqPayload::new(3, &SessionEvent::status(SessionStatus::Running, 3)),
    ];
    for frame in frames {
        TaskManagerMessage::SessionEventSeq(frame).write_to(&mut stream).await.unwrap();
    }

    let uploaded = wait_for_session(&mock, session, 3).await;
    let refused = mock.inner.lock().await.refused.clone();
    assert!(
        refused.is_empty(),
        "the hub's rule refused a batch: {refused:?}"
    );
    assert_eq!(
        uploaded.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(
        uploaded_first_usage(&uploaded),
        vec![("req-older".to_string(), None)]
    );

    drop(stream);
    let _ = boot.close().await;
    stop_flag.store(true, Ordering::SeqCst);
    let pid_file = env.pid_file.clone();
    let _ = wait_until(move || !pid_file.exists(), Duration::from_secs(3)).await;
}
