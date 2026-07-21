// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing M15 — executor delegation for not-locally-held recordings.
//!
//! These tests exercise the front-door delegation seam added to the M13
//! recording RPCs. They mirror the diff-delegation harness in
//! `session_diff_executor_routing.rs`: a real REST server is wired with an
//! [`ExecutorPresenceRegistry`] + a [`StaticExecutorRouter`] that routes the
//! test session to a stub [`ExecutorPullClient`]. The stub is the test double;
//! the handler under test is real.
//!
//! Crucially, the stub executor renders its answer by calling the SAME public
//! M13 render functions the local fast path uses
//! (`ah_rest_server::handlers::recording_rpc::render_*_from_dir`) against a real
//! `recording.ahr` — so "the M13 handler runs on whichever node holds the
//! recording" is literally true (one implementation, no fork).
//!
//! 1. `test_seek_delegates_to_executor_when_not_held_locally` — the front-door
//!    server does NOT hold the recording; the moment-index / seek RPCs are
//!    delegated to the executor and its rendered answer is relayed back.
//! 2. `test_moment_index_prefers_local_aggregate_when_finalized` — the
//!    front-door server holds a FINALIZED recording; the moment-index RPC is
//!    answered locally with ZERO executor delegation.

use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_executor_control_proto::{
    PullRpcError, PullRpcRequest, PullRpcResponse, RecordingRpcPayload,
};
use ah_local_db::{RecordingsIndexStore, test_insert_minimal_session_row};
use ah_recorder::format::{RecData, RecResize, RecSnapshot, Record};
use ah_recorder::writer::{AhrWriter, WriterConfig};
use ah_rest_api_contract::{
    RecordingHistoryQuery, RecordingMomentIndexResponse, RecordingSeekRequest,
    RecordingSeekResponse,
};
use ah_rest_server::handlers::recording_rpc::{
    render_history_from_dir, render_moment_index_from_dir, render_seek_from_dir,
};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::DefaultServerDependencies,
    executor_presence::{ExecutorPresenceRegistry, PresenceConfig},
    executor_routing::{
        ExecutorPullClient, ExecutorSessionRouter, PullClientError, StaticExecutorRouter,
    },
};
use async_trait::async_trait;
use reqwest::{Client, StatusCode};
use tokio::sync::Mutex;

const TENANT_ZERO: &str = "00000000-0000-0000-0000-000000000000";

// =============================================================================
// Stub executor pull-RPC client that renders from a real recording.ahr using
// the SAME public M13 render code the front-door handler uses locally.
// =============================================================================

struct RecordingStubClient {
    /// The executor's own recordings dir (holds the authoritative recording).
    recordings_dir: PathBuf,
    calls: Mutex<Vec<String>>,
}

impl RecordingStubClient {
    fn new(recordings_dir: PathBuf) -> Self {
        Self {
            recordings_dir,
            calls: Mutex::new(Vec::new()),
        }
    }

    async fn calls(&self) -> Vec<String> {
        self.calls.lock().await.clone()
    }
}

#[async_trait]
impl ExecutorPullClient for RecordingStubClient {
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
        self.calls.lock().await.push(request.method_name().to_string());
        match request {
            PullRpcRequest::GetRecordingMoments { session_id } => {
                let rendered = render_moment_index_from_dir(&self.recordings_dir, &session_id)
                    .expect("executor render moments")
                    .expect("executor holds the recording");
                Ok(PullRpcResponse::RecordingMoments(RecordingRpcPayload {
                    session_id,
                    body_json: serde_json::to_string(&rendered).expect("encode moments"),
                }))
            }
            PullRpcRequest::RecordingSeek {
                session_id,
                request_json,
            } => {
                let req: RecordingSeekRequest =
                    serde_json::from_str(&request_json).expect("decode seek request");
                let rendered = render_seek_from_dir(&self.recordings_dir, &session_id, &req)
                    .expect("executor render seek")
                    .expect("executor holds the recording");
                Ok(PullRpcResponse::RecordingSeek(RecordingRpcPayload {
                    session_id,
                    body_json: serde_json::to_string(&rendered).expect("encode seek"),
                }))
            }
            PullRpcRequest::GetRecordingHistory {
                session_id,
                query_json,
            } => {
                let query: RecordingHistoryQuery =
                    serde_json::from_str(&query_json).expect("decode history query");
                let rendered = render_history_from_dir(&self.recordings_dir, &session_id, &query)
                    .expect("executor render history")
                    .expect("executor holds the recording");
                Ok(PullRpcResponse::RecordingHistory(RecordingRpcPayload {
                    session_id,
                    body_json: serde_json::to_string(&rendered).expect("encode history"),
                }))
            }
            _ => Ok(PullRpcResponse::Error(PullRpcError::not_implemented(
                "recording stub: only recording RPCs are wired",
            ))),
        }
    }
}

// =============================================================================
// Fixture recording (identical shape to the M13 fixture).
// =============================================================================

/// Write a known `recording.ahr` for `session_id` under `recordings_dir`.
fn write_fixture_recording(recordings_dir: &Path, session_id: &str) {
    let dir = recordings_dir.join(session_id);
    std::fs::create_dir_all(&dir).expect("create session recording dir");
    let path = dir.join("recording.ahr");

    let chunks: Vec<(u64, &[u8])> = vec![
        (0, b"line one\r\n"),    // cumulative 10
        (10, b"line two\r\n"),   // cumulative 20
        (20, b"line three\r\n"), // cumulative 32
    ];
    let snapshots = [
        (3u64, 101u64, 10u64, "after-one"),
        (5, 102, 20, "after-two"),
        (7, 103, 32, "after-three"),
    ];

    let mut writer = AhrWriter::create(&path, WriterConfig::default()).expect("create AHR writer");
    writer
        .append_record(Record::Resize(RecResize::new(1, 80, 24)))
        .expect("write resize");
    let mut ts = 2u64;
    for ((off, bytes), (sts, sid, anchor, label)) in chunks.iter().zip(snapshots.iter()) {
        writer
            .append_record(Record::Data(RecData::new(ts, *off, bytes.to_vec())))
            .expect("write data");
        ts += 1;
        writer
            .append_record(Record::Snapshot(RecSnapshot::new_without_events(
                *sts,
                *sid,
                *anchor,
                label.to_string(),
            )))
            .expect("write snapshot");
        ts += 1;
    }
    writer.finalize().expect("finalize AHR");
}

// =============================================================================
// Harness
// =============================================================================

struct Harness {
    base_url: String,
    stub: Arc<RecordingStubClient>,
}

fn ephemeral_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    addr
}

/// Spawn a REST server whose `recordings_dir` is `front_door_recordings` and
/// route `session_id` to the executor stub (backed by `executor_recordings`).
/// When `finalize_local` is set, the local recording is marked finalized in the
/// `recordings_index` — the freshness-policy signal that makes the front door
/// answer locally without delegating.
async fn spawn_server(
    session_id: &str,
    executor_id: &str,
    front_door_recordings: PathBuf,
    executor_recordings: PathBuf,
    finalize_local: bool,
) -> Harness {
    let addr = ephemeral_addr();
    let config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(front_door_recordings),
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server deps");
    let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    state.executor_presence = presence.clone();

    let stub = Arc::new(RecordingStubClient::new(executor_recordings));
    let stub_dyn: Arc<dyn ExecutorPullClient> = stub.clone();
    let router = Arc::new(StaticExecutorRouter::new());
    router.set_executor_route(session_id, executor_id, stub_dyn).await;
    state.executor_session_router = Some(router as Arc<dyn ExecutorSessionRouter>);

    presence.register(executor_id, executor_id, Instant::now()).await;

    test_insert_minimal_session_row(state.db.pool(), session_id, TENANT_ZERO)
        .await
        .expect("seed session row");

    if finalize_local {
        let store = RecordingsIndexStore::new(state.db.pool());
        store
            .ensure_row(session_id, "recording.ahr")
            .await
            .expect("ensure recordings_index row");
        store
            .mark_finalized(session_id, 0, "2026-07-17T00:00:00Z")
            .await
            .expect("mark recording finalized");
    }

    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = server.run().await;
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });

    wait_for_health(&base_url).await;
    Harness { base_url, stub }
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// =============================================================================
// 1. Delegation when the recording is not held locally.
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn test_seek_delegates_to_executor_when_not_held_locally() {
    let temp = tempfile::tempdir().expect("tempdir");
    let front_door_recordings = temp.path().join("front-door-recordings");
    let executor_recordings = temp.path().join("executor-recordings");
    std::fs::create_dir_all(&front_door_recordings).expect("mk front door dir");
    std::fs::create_dir_all(&executor_recordings).expect("mk executor dir");

    let session_id = "sess-recording-delegated";
    let executor_id = "exec-recording-1";

    // The recording exists ONLY on the executor side; the front door does not
    // hold it (its recordings dir has no entry for this session).
    write_fixture_recording(&executor_recordings, session_id);

    let harness = spawn_server(
        session_id,
        executor_id,
        front_door_recordings,
        executor_recordings.clone(),
        false,
    )
    .await;

    let client = Client::new();

    // ---- moment index is delegated + relayed ----
    let moments_url = format!(
        "{}/api/v1/sessions/{}/recording/moments",
        harness.base_url, session_id
    );
    let response = client.get(&moments_url).send().await.expect("GET /recording/moments");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "delegated moment index must succeed, not 404"
    );
    let body: RecordingMomentIndexResponse = response.json().await.expect("decode moment index");

    // The relayed answer must equal the executor's authoritative render, but
    // keyed by the REST-facing session id.
    let oracle = render_moment_index_from_dir(&executor_recordings, session_id)
        .expect("render oracle")
        .expect("held on executor");
    assert_eq!(body.total_bytes, oracle.total_bytes);
    assert_eq!(body.moments.len(), 3, "three delegated moments");
    let ids: Vec<&str> = body.moments.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["101", "102", "103"]);
    assert_eq!(
        body.session_id, session_id,
        "relayed body must be keyed by the REST-facing session id"
    );

    // ---- seek is delegated + relayed ----
    let seek_url = format!(
        "{}/api/v1/sessions/{}/recording/seek",
        harness.base_url, session_id
    );
    let seek_request = RecordingSeekRequest {
        moment_id: Some("102".to_string()),
        include_grid: Some(true),
        include_events: Some(true),
        ..Default::default()
    };
    let seek_response = client
        .post(&seek_url)
        .json(&seek_request)
        .send()
        .await
        .expect("POST /recording/seek");
    assert_eq!(
        seek_response.status(),
        StatusCode::OK,
        "delegated seek must succeed"
    );
    let seek_body: RecordingSeekResponse = seek_response.json().await.expect("decode seek");

    let seek_oracle = render_seek_from_dir(&executor_recordings, session_id, &seek_request)
        .expect("render seek oracle")
        .expect("held on executor");
    assert_eq!(seek_body.anchor_byte, 20, "after-two anchor byte");
    assert_eq!(seek_body.anchor_byte, seek_oracle.anchor_byte);
    assert_eq!(
        seek_body.grid, seek_oracle.grid,
        "relayed grid must be the executor's rendered grid"
    );
    let grid = seek_body.grid.as_ref().expect("grid present");
    let joined = grid.join("\n");
    assert!(joined.contains("line one") && joined.contains("line two"));
    assert!(
        !joined.contains("line three"),
        "seek at moment two must not include later content"
    );
    assert_eq!(seek_body.session_id, session_id);

    // ---- the executor stub actually received the delegated calls ----
    let calls = harness.stub.calls().await;
    assert_eq!(
        calls,
        vec![
            "get_recording_moments".to_string(),
            "recording_seek".to_string()
        ],
        "both RPCs must have been delegated to the executor stub"
    );
}

// =============================================================================
// 2. Finalized local recording is answered locally with ZERO delegation.
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn test_moment_index_prefers_local_aggregate_when_finalized() {
    let temp = tempfile::tempdir().expect("tempdir");
    let front_door_recordings = temp.path().join("front-door-recordings");
    let executor_recordings = temp.path().join("executor-recordings");
    std::fs::create_dir_all(&front_door_recordings).expect("mk front door dir");
    std::fs::create_dir_all(&executor_recordings).expect("mk executor dir");

    let session_id = "sess-recording-finalized-local";
    let executor_id = "exec-recording-2";

    // The recording is held BOTH locally and on the executor. The freshness
    // policy must prefer the local finalized aggregate and never delegate.
    write_fixture_recording(&front_door_recordings, session_id);
    write_fixture_recording(&executor_recordings, session_id);

    let harness = spawn_server(
        session_id,
        executor_id,
        front_door_recordings,
        executor_recordings,
        true, // finalize the local recording
    )
    .await;

    let client = Client::new();
    let moments_url = format!(
        "{}/api/v1/sessions/{}/recording/moments",
        harness.base_url, session_id
    );
    let response = client.get(&moments_url).send().await.expect("GET /recording/moments");
    assert_eq!(response.status(), StatusCode::OK);
    let body: RecordingMomentIndexResponse = response.json().await.expect("decode moment index");
    assert_eq!(body.session_id, session_id);
    assert_eq!(body.moments.len(), 3);
    assert_eq!(body.total_bytes, 32);

    // The executor stub must have received ZERO calls — the finalized local
    // aggregate is authoritative.
    let calls = harness.stub.calls().await;
    assert!(
        calls.is_empty(),
        "a finalized locally-held recording must NOT delegate to the executor; got {calls:?}"
    );
}
