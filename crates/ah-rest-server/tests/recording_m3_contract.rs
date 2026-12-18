// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dev-VM-Sessions M3 — AHR streaming REST contract tests.
//!
//! Covers the four behavioural gaps the M3 audit identified on the
//! `POST /api/v1/sessions/{id}/recording/{append,finalize}` endpoints:
//!
//! 1. Server-side high-water-mark filter for idempotent diff-recovery.
//! 2. 404 on unknown session id in **both** `SingleUser` and
//!    `MultiTenant` deployment modes.
//! 3. Finalize updates the SQLite `recordings_index` row (replacing the
//!    legacy `events.finalized` sidecar marker file).
//! 4. Post-finalize appends are rejected with 409 + a JSON body
//!    carrying the current `acknowledged_seq`.
//!
//! These tests intentionally live in a dedicated file so spec ↔
//! test-name mapping is unambiguous and so the existing
//! `recording_append_m4.rs` "binary/JSON" + "rejects-malformed" suite
//! remains focused on its original framing contract.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ah_local_db::{
    DEFAULT_TENANT_ID, Database, RecordingsIndexStore, test_insert_minimal_session_row,
};
use ah_recorder::{
    ahr_events::AhrEvent,
    format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, RecData, Record},
    reader::AhrReader,
};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionStatus};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, ahr_events::events_ahr_path,
    dependencies::DefaultServerDependencies, models::SessionStore,
};
use futures::StreamExt;
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";
const TEST_JWT_SECRET: &str = "test-secret-key-for-jwt-signing-do-not-use-in-production";

// =============================================================================
// Test harness
// =============================================================================

#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn create_jwt_token(org_id: &str) -> String {
    let claims = Claims {
        sub: "test-user".to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec!["user".to_string()],
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

fn write_test_log(test_name: &str, contents: &str) -> PathBuf {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock should be after epoch")
        .as_nanos();
    let dir = PathBuf::from("target/test-logs/recording-m3-contract");
    std::fs::create_dir_all(&dir).expect("create test log dir");
    let path = dir.join(format!("{test_name}-{}-{now}.log", std::process::id()));
    std::fs::write(&path, contents).expect("write test log");
    path
}

fn log_failure_hint(path: &Path) -> String {
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("test log: {} ({size} bytes)", path.display())
}

struct Harness {
    base_url: String,
    db: Arc<Database>,
    session_store: Arc<dyn SessionStore>,
    recordings_dir: PathBuf,
    handle: JoinHandle<()>,
}

impl Harness {
    fn client(&self) -> Client {
        Client::new()
    }

    async fn shutdown(self) {
        self.handle.abort();
    }
}

async fn spawn_server(deployment_mode: DeploymentMode, recordings_dir: &Path) -> Harness {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");

    let config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings_dir.to_path_buf()),
        deployment_mode,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("default server deps");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let db = state.db.clone();
    let session_store = Arc::clone(&state.session_store);
    let server = Server::with_state(config, state).await.expect("server build");
    let server = server.bind_with_listener(listener).await.expect("attach pre-bound listener");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.serve().await.expect("server run");
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    wait_for_health(&base_url).await;
    Harness {
        base_url,
        db,
        session_store,
        recordings_dir: recordings_dir.to_path_buf(),
        handle,
    }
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
// Frame encoding / decoding helpers
// =============================================================================

fn agent_record(seq: u32, payload: &[u8]) -> Record {
    Record::AgentEvent(RecAgentEvent::new(
        1_000_000 + seq as u64,
        seq,
        EVENT_TAG_AGENT_MESSAGE,
        payload.to_vec(),
    ))
}

fn encode_frame(record: &Record) -> Vec<u8> {
    let mut body = Vec::new();
    record.write_to(&mut body).expect("serialize record");
    let mut frame = (body.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(&body);
    frame
}

fn encode_frames(records: &[Record]) -> Vec<u8> {
    let mut out = Vec::new();
    for r in records {
        out.extend_from_slice(&encode_frame(r));
    }
    out
}

fn agent_seqs(seqs: std::ops::RangeInclusive<u32>) -> Vec<Record> {
    seqs.map(|s| agent_record(s, format!("payload-{s}").as_bytes())).collect()
}

fn data_record(seq: u64, payload: &[u8]) -> Record {
    Record::Data(RecData::new(
        1_000_000 + seq,
        seq.saturating_sub(1),
        payload.to_vec(),
    ))
}

fn read_agent_event_indices(events_path: &Path) -> Vec<u32> {
    let mut reader = AhrReader::new(events_path).expect("open events.ahr");
    let events = reader.read_all_events().expect("read_all_events");
    events
        .into_iter()
        .filter_map(|e| match e {
            AhrEvent::AgentEvent { event_idx, .. } => Some(event_idx),
            _ => None,
        })
        .collect()
}

fn read_data_payloads(events_path: &Path) -> Vec<Vec<u8>> {
    let mut reader = AhrReader::new(events_path).expect("open events.ahr");
    let events = reader.read_all_events().expect("read_all_events");
    events
        .into_iter()
        .filter_map(|event| match event {
            AhrEvent::Data { data, .. } => Some(data),
            _ => None,
        })
        .collect()
}

// =============================================================================
// HTTP helpers
// =============================================================================

async fn post_append(
    client: &Client,
    harness: &Harness,
    session_id: &str,
    records: &[Record],
) -> reqwest::Response {
    let body = encode_frames(records);
    let frame_count = records.len();
    let last_seq = records
        .iter()
        .filter_map(|r| match r {
            Record::AgentEvent(ev) => Some(ev.event_idx),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    client
        .post(format!(
            "{}/api/v1/sessions/{}/recording/append",
            harness.base_url, session_id
        ))
        .header("Content-Type", AHR_FRAMES_CONTENT_TYPE)
        .header("X-AH-Frame-Count", frame_count.to_string())
        .header("X-AH-Last-Event-Seq", last_seq.to_string())
        .bearer_auth(create_jwt_token(DEFAULT_TENANT_ID))
        .body(body)
        .send()
        .await
        .expect("send append")
}

async fn post_append_no_session_check(
    client: &Client,
    harness: &Harness,
    session_id: &str,
    body: Vec<u8>,
    frame_count: usize,
    last_seq: u32,
) -> reqwest::Response {
    client
        .post(format!(
            "{}/api/v1/sessions/{}/recording/append",
            harness.base_url, session_id
        ))
        .header("Content-Type", AHR_FRAMES_CONTENT_TYPE)
        .header("X-AH-Frame-Count", frame_count.to_string())
        .header("X-AH-Last-Event-Seq", last_seq.to_string())
        .bearer_auth(create_jwt_token(DEFAULT_TENANT_ID))
        .body(body)
        .send()
        .await
        .expect("send append")
}

async fn post_finalize(
    client: &Client,
    harness: &Harness,
    session_id: &str,
    final_event_seq: u64,
) -> reqwest::Response {
    client
        .post(format!(
            "{}/api/v1/sessions/{}/recording/finalize",
            harness.base_url, session_id
        ))
        .bearer_auth(create_jwt_token(DEFAULT_TENANT_ID))
        .json(&serde_json::json!({ "final_event_seq": final_event_seq }))
        .send()
        .await
        .expect("send finalize")
}

async fn register_session(harness: &Harness, session_id: &str) {
    test_insert_minimal_session_row(harness.db.pool(), session_id, DEFAULT_TENANT_ID)
        .await
        .expect("register session row");
}

async fn create_session_via_rest(client: &Client, harness: &Harness) -> String {
    // The REST server validates that `workspace_path` is absolute. `/tmp/...`
    // is absolute on POSIX but not on Windows, where the equivalent lives
    // under `%LOCALAPPDATA%\Temp\...`. Use the platform temp directory so
    // the request passes the same validation everywhere.
    let workspace_path = std::env::temp_dir()
        .join("ah-recording-append-live-sse")
        .to_string_lossy()
        .into_owned();
    let response = client
        .post(format!("{}/api/v1/sessions", harness.base_url))
        .bearer_auth(create_jwt_token(DEFAULT_TENANT_ID))
        .json(&serde_json::json!({
            "prompt": "recording append live SSE regression",
            "workspace_path": workspace_path,
        }))
        .send()
        .await
        .expect("create session");
    let status = response.status();
    if status != StatusCode::OK && status != StatusCode::CREATED {
        let body = response.text().await.unwrap_or_default();
        panic!("create session failed with {status}: {body}");
    }
    let body: Value = response.json().await.expect("create session json");
    body["session_id"].as_str().expect("session_id").to_string()
}

// =============================================================================
// Tests
// =============================================================================

/// Round-trips a posted batch through `events.ahr` and asserts the
/// reader observes the same `event_idx` sequence we sent.
#[tokio::test(flavor = "multi_thread")]
async fn recording_append_persists_to_events_ahr_at_expected_path() {
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    register_session(&harness, "s-roundtrip").await;
    let client = harness.client();

    let records = agent_seqs(1..=3);
    let resp = post_append(&client, &harness, "s-roundtrip", &records).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["acknowledged_seq"], 3);

    let events_path = events_ahr_path(&harness.recordings_dir, "s-roundtrip");
    assert!(
        events_path.exists(),
        "events.ahr should be created at {events_path:?}"
    );
    let seqs = read_agent_event_indices(&events_path);
    assert_eq!(seqs, vec![1, 2, 3]);

    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recording_append_broadcasts_uploaded_session_events_to_sse_and_timeline() {
    let log_path = write_test_log(
        "recording-append-broadcasts-uploaded-session-events",
        "verifies uploaded AHR SessionEvent frames reach live SSE subscribers and timeline replay\n",
    );
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    let client = harness.client();
    let session_id = create_session_via_rest(&client, &harness).await;

    let sse_response = client
        .get(format!(
            "{}/api/v1/sessions/{}/events",
            harness.base_url, session_id
        ))
        .bearer_auth(create_jwt_token(DEFAULT_TENANT_ID))
        .send()
        .await
        .expect("open SSE stream");
    assert_eq!(
        sse_response.status(),
        StatusCode::OK,
        "SSE stream did not open; {}",
        log_failure_hint(&log_path)
    );
    let mut sse_stream = sse_response.bytes_stream();

    let message = "recording-backed live event from uploaded AHR";
    let uploaded_event = SessionEvent::log(
        SessionLogLevel::Info,
        message.to_string(),
        None,
        1_700_000_123_456,
    );
    let payload = serde_json::to_vec(&uploaded_event).expect("serialize session event");
    let record = agent_record(1, &payload);
    let resp = post_append(&client, &harness, &session_id, &[record]).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "recording append failed; {}",
        log_failure_hint(&log_path)
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut seen = String::new();
    while tokio::time::Instant::now() < deadline {
        let Some(chunk) = tokio::time::timeout(Duration::from_millis(500), sse_stream.next())
            .await
            .ok()
            .flatten()
        else {
            continue;
        };
        let chunk = chunk.expect("SSE chunk");
        seen.push_str(&String::from_utf8_lossy(&chunk));
        if seen.contains(message) {
            break;
        }
    }
    assert!(
        seen.contains(message),
        "SSE stream did not include uploaded recording event; seen={seen:?}; {}",
        log_failure_hint(&log_path)
    );

    let timeline: Value = client
        .get(format!(
            "{}/api/v1/sessions/{}/timeline",
            harness.base_url, session_id
        ))
        .bearer_auth(create_jwt_token(DEFAULT_TENANT_ID))
        .send()
        .await
        .expect("timeline request")
        .json()
        .await
        .expect("timeline json");
    let labels = timeline["moments"]
        .as_array()
        .expect("timeline moments")
        .iter()
        .filter_map(|moment| moment["label"].as_str())
        .collect::<Vec<_>>();
    assert!(
        labels.iter().any(|label| label.contains(message)),
        "timeline did not replay uploaded AHR event; labels={labels:?}; {}",
        log_failure_hint(&log_path)
    );

    harness.shutdown().await;
}

/// Re-posting an identical batch at the same offset is a no-op: same
/// 200 OK, same `acknowledged_seq`, same on-disk file size, same
/// record count when read back.
#[tokio::test(flavor = "multi_thread")]
async fn recording_repost_at_same_offset_is_idempotent_with_hwm() {
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    register_session(&harness, "s-idem").await;
    let client = harness.client();

    let batch = agent_seqs(1..=3);
    let resp = post_append(&client, &harness, "s-idem", &batch).await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "append failed: {text}");
    let first: Value = serde_json::from_str(&text).unwrap();
    let first_ack = first["acknowledged_seq"].as_u64().unwrap();
    assert_eq!(first_ack, 3);

    let events_path = events_ahr_path(&harness.recordings_dir, "s-idem");
    let first_size = std::fs::metadata(&events_path).unwrap().len();
    let first_seqs = read_agent_event_indices(&events_path);
    assert_eq!(first_seqs, vec![1, 2, 3]);

    // Re-post the same batch.
    let resp2 = post_append(&client, &harness, "s-idem", &batch).await;
    assert_eq!(resp2.status(), StatusCode::OK);
    let second: Value = resp2.json().await.unwrap();
    assert_eq!(
        second["acknowledged_seq"].as_u64().unwrap(),
        first_ack,
        "acknowledged_seq must not advance on identical re-post"
    );
    let second_size = std::fs::metadata(&events_path).unwrap().len();
    assert_eq!(
        first_size, second_size,
        "events.ahr file size must not grow on re-post (got {first_size} -> {second_size})"
    );
    let second_seqs = read_agent_event_indices(&events_path);
    assert_eq!(
        second_seqs,
        vec![1, 2, 3],
        "reader must see exactly the original sequence after re-post"
    );

    harness.shutdown().await;
}

/// Resuming with an overlapping window (`seqs 1..=3` then `seqs 2..=5`)
/// must append only the new suffix.  The reader sees `1..=5` with no
/// duplicates; the server's HWM ends at 5.
#[tokio::test(flavor = "multi_thread")]
async fn recording_partial_resume_appends_only_new_suffix() {
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    register_session(&harness, "s-resume").await;
    let client = harness.client();

    let resp = post_append(&client, &harness, "s-resume", &agent_seqs(1..=3)).await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "append failed: {text}");
    let first: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(first["acknowledged_seq"], 3);

    let resp2 = post_append(&client, &harness, "s-resume", &agent_seqs(2..=5)).await;
    assert_eq!(resp2.status(), StatusCode::OK);
    let second: Value = resp2.json().await.unwrap();
    assert_eq!(second["acknowledged_seq"], 5);

    let events_path = events_ahr_path(&harness.recordings_dir, "s-resume");
    let seqs = read_agent_event_indices(&events_path);
    assert_eq!(
        seqs,
        vec![1, 2, 3, 4, 5],
        "reader must see exactly seqs 1..=5 with no duplicates"
    );

    harness.shutdown().await;
}

/// PTY-only AHR recordings contain `RecData` frames rather than
/// `AgentEvent.event_idx` values. The upload protocol still carries a
/// monotonic frame sequence in `X-AH-Last-Event-Seq`; the server must use
/// that frame sequence for HWM filtering and finalization.
#[tokio::test(flavor = "multi_thread")]
async fn recording_data_only_batch_advances_hwm_and_finalizes() {
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    register_session(&harness, "s-data-only").await;
    let client = harness.client();
    let records = vec![data_record(1, b"pty-one"), data_record(2, b"pty-two")];
    let frames = encode_frames(&records);

    let resp = post_append_no_session_check(
        &client,
        &harness,
        "s-data-only",
        frames.clone(),
        records.len(),
        2,
    )
    .await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "append failed: {text}");
    let first: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(first["acknowledged_seq"], 2);

    let events_path = events_ahr_path(&harness.recordings_dir, "s-data-only");
    let first_size = std::fs::metadata(&events_path).unwrap().len();
    assert_eq!(
        read_data_payloads(&events_path),
        vec![b"pty-one".to_vec(), b"pty-two".to_vec()]
    );

    let resp =
        post_append_no_session_check(&client, &harness, "s-data-only", frames, records.len(), 2)
            .await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "replay append failed: {text}");
    let replay: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(replay["acknowledged_seq"], 2);
    assert_eq!(
        std::fs::metadata(&events_path).unwrap().len(),
        first_size,
        "reposting the same data-only batch must not duplicate AHR records"
    );

    let resp = post_finalize(&client, &harness, "s-data-only", 2).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let store = RecordingsIndexStore::new(harness.db.pool());
    let row = store.get("s-data-only").await.unwrap().unwrap();
    assert!(row.finalized);
    assert_eq!(row.acknowledged_seq, 2);
    assert_eq!(row.final_event_seq, Some(2));

    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recording_mixed_agent_and_pty_batch_uses_transport_sequence_hwm() {
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    register_session(&harness, "s-mixed-agent-pty").await;
    let client = harness.client();

    let initial = agent_seqs(1..=9);
    let resp = post_append(&client, &harness, "s-mixed-agent-pty", &initial).await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "initial append failed: {text}");

    let mixed = vec![
        agent_record(10, b"native event after initial range"),
        data_record(11, b"pty frame sharing the same upload batch"),
    ];
    let resp = post_append_no_session_check(
        &client,
        &harness,
        "s-mixed-agent-pty",
        encode_frames(&mixed),
        mixed.len(),
        11,
    )
    .await;
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "mixed append failed: {text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["acknowledged_seq"], 11);

    let events_path = events_ahr_path(&harness.recordings_dir, "s-mixed-agent-pty");
    let agent_indices = read_agent_event_indices(&events_path);
    assert_eq!(agent_indices, (1..=10).collect::<Vec<_>>());
    let data_payloads = read_data_payloads(&events_path);
    assert_eq!(
        data_payloads,
        vec![b"pty frame sharing the same upload batch".to_vec()]
    );

    harness.shutdown().await;
}

/// In SingleUser mode an unknown session id must yield 404, and no
/// `events.ahr` file should be created on disk.
#[tokio::test(flavor = "multi_thread")]
async fn recording_unknown_session_id_returns_404_in_singleuser_mode() {
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    let client = harness.client();

    let resp = post_append(&client, &harness, "does-not-exist", &agent_seqs(1..=1)).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "SingleUser must 404 on unknown session id"
    );

    let events_path = events_ahr_path(&harness.recordings_dir, "does-not-exist");
    assert!(
        !events_path.exists(),
        "404 path must not materialize events.ahr"
    );

    harness.shutdown().await;
}

/// Same gate in MultiTenant mode — sanity check that the existence
/// check is run uniformly across deployment modes.
#[tokio::test(flavor = "multi_thread")]
async fn recording_unknown_session_id_returns_404_in_multitenant_mode() {
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::MultiTenant, tmp.path()).await;
    let client = harness.client();

    let resp = post_append(&client, &harness, "does-not-exist-mt", &agent_seqs(1..=1)).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "MultiTenant must 404 on unknown session id"
    );

    let events_path = events_ahr_path(&harness.recordings_dir, "does-not-exist-mt");
    assert!(
        !events_path.exists(),
        "404 path must not materialize events.ahr"
    );

    harness.shutdown().await;
}

/// Bad framing (declared length > body) returns 400 and does not
/// create any AHR file on disk.  This mirrors the existing m4
/// "truncated frame body" case but lives here so the M3 spec → test
/// mapping covers the framing failure mode end-to-end.
#[tokio::test(flavor = "multi_thread")]
async fn recording_bad_framing_returns_400() {
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    register_session(&harness, "s-badframe").await;
    let client = harness.client();

    // Declared 10 bytes, body has 3.
    let mut bad = 10u32.to_le_bytes().to_vec();
    bad.extend_from_slice(&[1u8, 2, 3]);
    let resp = post_append_no_session_check(
        &client,
        &harness,
        "s-badframe",
        bad,
        /* frame_count */ 1,
        /* last_seq */ 0,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let events_path = events_ahr_path(&harness.recordings_dir, "s-badframe");
    assert!(
        !events_path.exists(),
        "events.ahr must not be created on 400"
    );

    harness.shutdown().await;
}

/// Finalize updates the SQLite index row (replacing the legacy
/// `events.finalized` sidecar) and blocks further appends with a
/// structured 409 body.
#[tokio::test(flavor = "multi_thread")]
async fn recording_finalize_updates_index_row_and_blocks_further_appends() {
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    register_session(&harness, "s-final").await;
    let client = harness.client();

    let resp = post_append(&client, &harness, "s-final", &agent_seqs(1..=3)).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = post_finalize(&client, &harness, "s-final", 3).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert!(
        body["finalized_at"].as_str().map(|s| !s.is_empty()).unwrap_or(false),
        "response must carry an RFC-3339 finalized_at timestamp"
    );

    // Inspect the SQLite recordings_index row directly.
    let store = RecordingsIndexStore::new(harness.db.pool());
    let row = store
        .get("s-final")
        .await
        .expect("query recordings_index")
        .expect("row must exist");
    assert!(row.finalized, "row.finalized must be true after finalize");
    assert_eq!(row.final_event_seq, Some(3));
    assert!(
        row.finalized_at.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
        "row.finalized_at must be set"
    );

    // Capture file state for the post-finalize append check.
    let events_path = events_ahr_path(&harness.recordings_dir, "s-final");

    // Auto-Daemonization.md § "Event writer lifetime": the finalize
    // closes the session's cached events writer. The server runs in this
    // process, so its descriptors are this process's.
    #[cfg(target_os = "linux")]
    {
        let target = events_path.canonicalize().expect("canonicalize events.ahr");
        let open = std::fs::read_dir("/proc/self/fd")
            .expect("list /proc/self/fd")
            .flatten()
            .filter(|entry| std::fs::read_link(entry.path()).is_ok_and(|link| link == target))
            .count();
        assert_eq!(
            open, 0,
            "a finalized recording keeps no events.ahr descriptor open"
        );
    }
    let pre_size = std::fs::metadata(&events_path).unwrap().len();
    let pre_seqs = read_agent_event_indices(&events_path);

    let resp = post_append(&client, &harness, "s-final", &agent_seqs(4..=4)).await;
    assert_eq!(
        resp.status(),
        StatusCode::CONFLICT,
        "post-finalize append must 409"
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body["acknowledged_seq"].as_u64(),
        Some(3),
        "409 body must carry the current acknowledged_seq"
    );
    assert_eq!(
        body["error"].as_str(),
        Some("session finalized"),
        "409 body must carry the structured error message"
    );

    let post_size = std::fs::metadata(&events_path).unwrap().len();
    assert_eq!(
        pre_size, post_size,
        "post-finalize append must not grow events.ahr"
    );
    let post_seqs = read_agent_event_indices(&events_path);
    assert_eq!(pre_seqs, post_seqs, "events.ahr contents must be unchanged");

    harness.shutdown().await;
}

/// A lifecycle status is an observation, not an upload seal. This reproduces
/// the production race where startup reconciliation emitted Stopped just
/// before the live recorder emitted Running and uploaded its native transcript.
#[tokio::test(flavor = "multi_thread")]
async fn terminal_status_allows_recovery_and_append_until_explicit_finalize() {
    let log_path = write_test_log(
        "terminal-status-allows-recovery-and-append",
        "reproduces premature Stopped followed by Running and native recording upload\n",
    );
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    let client = harness.client();
    let session_id = create_session_via_rest(&client, &harness).await;

    harness
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::status(SessionStatus::Stopped, 1_783_752_798_926),
        )
        .await
        .expect("persist premature stopped status");
    harness
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::status(SessionStatus::Running, 1_783_752_799_008),
        )
        .await
        .expect("persist recovery running status");

    let store = RecordingsIndexStore::new(harness.db.pool());
    let before_append = store
        .get(&session_id)
        .await
        .expect("query recording index before append")
        .expect("REST status writes should create recording index row");
    assert!(
        !before_append.finalized,
        "terminal status must not seal recording uploads; {}",
        log_failure_hint(&log_path)
    );
    let append_seq =
        u32::try_from(before_append.acknowledged_seq + 1).expect("test sequence should fit u32");
    let response = post_append(
        &client,
        &harness,
        &session_id,
        &[agent_record(
            append_seq,
            b"native transcript after status recovery",
        )],
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "recording append after terminal-to-running recovery must succeed; {}",
        log_failure_hint(&log_path)
    );

    let response = post_finalize(&client, &harness, &session_id, append_seq as u64).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "explicit finalize should seal the recovered recording; {}",
        log_failure_hint(&log_path)
    );
    let response = post_append(
        &client,
        &harness,
        &session_id,
        &[agent_record(
            append_seq + 1,
            b"must be rejected after explicit finalize",
        )],
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::CONFLICT,
        "only explicit finalize should block later appends; {}",
        log_failure_hint(&log_path)
    );

    let body: Value = response.json().await.expect("post-finalize conflict JSON");
    assert_eq!(body["error"], "session finalized");
    assert_eq!(body["acknowledged_seq"], append_seq as u64);
    harness.shutdown().await;
}

/// Mismatched `final_event_seq` is a daemon bug: the server's HWM is
/// 3 but the daemon claims final_event_seq=5 (i.e., 4 and 5 were
/// never received).  Server returns 409.
#[tokio::test(flavor = "multi_thread")]
async fn recording_finalize_with_mismatched_final_event_seq_returns_409() {
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    register_session(&harness, "s-mismatch").await;
    let client = harness.client();

    let resp = post_append(&client, &harness, "s-mismatch", &agent_seqs(1..=3)).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = post_finalize(&client, &harness, "s-mismatch", 5).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["acknowledged_seq"].as_u64(), Some(3));
    assert_eq!(body["received_final_event_seq"].as_u64(), Some(5));

    // Row must remain non-finalized so a corrected daemon can retry.
    let store = RecordingsIndexStore::new(harness.db.pool());
    let row = store.get("s-mismatch").await.unwrap().unwrap();
    assert!(!row.finalized);
    assert_eq!(row.final_event_seq, None);

    harness.shutdown().await;
}

/// Finalizing a session that has no `sessions` row must 404.
#[tokio::test(flavor = "multi_thread")]
async fn recording_finalize_unknown_session_returns_404() {
    let tmp = TempDir::new().unwrap();
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    let client = harness.client();

    let resp = post_finalize(&client, &harness, "never-existed", 0).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    harness.shutdown().await;
}

/// LLM-Traffic-Sources M3, the hub's half (`specs/LLM-Traffic-Sources.md`
/// § "To the hub"): a hub whose only copy of a remote-relay session is the
/// daemon's upload reports the session's proxy-served requests as `metadata`,
/// not `unknown`, from that upload alone (no event in its store, no proxy
/// file). The upload carries what the recorder sends its daemon: its
/// monitoring record — which claims request capture, because the relay bound
/// the notification socket — the relay's declaration and its records, and the
/// session's end. The events are built with the contract's own encoder.
///
/// @tag llm-traffic
/// @spec specs/LLM-Traffic-Sources.md#sources
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_traffic_reports_a_relay_session_from_the_daemons_upload() {
    use ah_rest_api_contract::llm_traffic_sources::{
        CAPTURE_REMOTE_RELAY, ProxyCaptureSource, ProxyRequestRecord, ProxyRequestsBatch,
        RelayTunnelRecord, RelayTunnelsBatch, RelayTunnelsSource, SourcesDeclaration,
        TrafficSourceEvent,
    };
    let tmp = TempDir::new().expect("tempdir");
    let harness = spawn_server(DeploymentMode::SingleUser, tmp.path()).await;
    let client = harness.client();
    let session_id = "relay-session-upload";
    register_session(&harness, session_id).await;

    let record = |seq: u64| ProxyRequestRecord {
        seq,
        at: "2026-11-06T10:00:01.000Z".to_string(),
        method: "POST".to_string(),
        host: "api.anthropic.com".to_string(),
        path: "/v1/messages".to_string(),
        status: 200,
        request_bytes: 10,
        response_bytes: 20,
        latency_ms: 300,
        account: "work".to_string(),
        login_rejected: false,
    };
    let sources = [
        TrafficSourceEvent::Monitoring(serde_json::json!({
            "enabled": true, "llm_request_capture": true, "notification_socket": true,
        })),
        TrafficSourceEvent::Sources(SourcesDeclaration {
            proxy_capture: Some(ProxyCaptureSource {
                origin: "https://proxy.test:8443".to_string(),
                capture_session_id: "cs-upload".to_string(),
            }),
            relay_tunnels: Some(RelayTunnelsSource { declared: true }),
            ..SourcesDeclaration::own_capture(CAPTURE_REMOTE_RELAY, false)
        }),
        TrafficSourceEvent::ProxyRequests(ProxyRequestsBatch {
            capture_session_id: "cs-upload".to_string(),
            records: vec![record(1), record(2)],
            is_final: true,
        }),
        TrafficSourceEvent::RelayTunnels(RelayTunnelsBatch {
            capture_session_id: "cs-upload".to_string(),
            records: vec![RelayTunnelRecord {
                seq: 1,
                target: "api.anthropic.com:443".to_string(),
                outcome: "tunnelled".to_string(),
                status: 200,
                ..RelayTunnelRecord::default()
            }],
            is_final: true,
        }),
    ];
    let mut events: Vec<SessionEvent> = sources
        .iter()
        .map(|source| source.to_event(Some(session_id), 1_762_423_200_000))
        .collect();
    events.push(SessionEvent::status(
        SessionStatus::Completed,
        1_762_423_300_000,
    ));
    let records: Vec<Record> = events
        .iter()
        .enumerate()
        .map(|(index, event)| {
            agent_record(
                u32::try_from(index).expect("small") + 1,
                &serde_json::to_vec(event).expect("an event serializes"),
            )
        })
        .collect();
    let resp = post_append(&client, &harness, session_id, &records).await;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let log = write_test_log(
        "llm_traffic_reports_a_relay_session_from_the_daemons_upload",
        &format!("append: {status} {body}\n"),
    );
    assert!(
        status.is_success(),
        "the upload is accepted: {status} {body}; {}",
        log_failure_hint(&log)
    );

    let base = format!(
        "{}/api/v1/sessions/{session_id}/llm-traffic",
        harness.base_url
    );
    let get = |url: String| {
        let client = client.clone();
        async move {
            let response = client
                .get(url)
                .bearer_auth(create_jwt_token(DEFAULT_TENANT_ID))
                .send()
                .await
                .expect("GET");
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            (status, text)
        }
    };
    let (availability_status, availability) = get(format!("{base}/availability")).await;
    let (list_status, list) = get(format!("{base}?inference=false")).await;
    let log = write_test_log(
        "llm_traffic_reports_a_relay_session_from_the_daemons_upload",
        &format!(
            "append: {status} {body}\navailability: {availability_status} {availability}\n\
             list: {list_status} {list}\n"
        ),
    );
    let hint = log_failure_hint(&log);
    let availability: Value = serde_json::from_str(&availability).expect("availability JSON");
    assert_eq!(availability["state"], "metadata", "{hint}");
    assert_eq!(availability["reason"], "proxy_metadata_only", "{hint}");
    let list: Value = serde_json::from_str(&list).expect("list JSON");
    let ids: Vec<&str> = list["exchanges"]
        .as_array()
        .map(|exchanges| exchanges.iter().filter_map(|e| e["id"].as_str()).collect())
        .unwrap_or_default();
    assert_eq!(ids, ["proxy-cs-upload-1", "proxy-cs-upload-2"], "{hint}");
    assert_eq!(list["tunnels"].as_array().map(Vec::len), Some(1), "{hint}");

    harness.shutdown().await;
}
