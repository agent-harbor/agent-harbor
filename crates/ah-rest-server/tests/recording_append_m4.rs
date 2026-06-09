// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs::{File, metadata},
    io::Write,
    net::TcpListener,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ah_local_db::{Database, test_insert_minimal_session_row};
use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};
use ah_rest_server::{
    Server, ServerConfig, ahr_events::events_ahr_path, dependencies::DefaultServerDependencies,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use reqwest::{Client, StatusCode};
use serde_json::json;
use tempfile::TempDir;
use tokio::task::JoinHandle;
use uuid::Uuid;

const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";
type MalformedAppendCase = (
    &'static str,
    Vec<u8>,
    Vec<(&'static str, &'static str)>,
    StatusCode,
);

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-rest-m4-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

async fn spawn_recording_server(
    recordings_dir: &Path,
) -> (String, Arc<Database>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server deps");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let db = state.db.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    wait_for_health(&base_url).await;
    (base_url, db, handle)
}

/// Insert a minimal `sessions` row directly via SQL so the M3 recording
/// endpoints' "session must exist" gate is satisfied.  Production code
/// would create the session via `POST /api/v1/sessions`; tests that
/// only exercise the recording endpoints bypass that path.
pub(crate) async fn register_session_for_recording(db: &Database, session_id: &str) {
    // Default tenant matches `TenantContext::default()` used in SingleUser mode.
    test_insert_minimal_session_row(
        db.pool(),
        session_id,
        "00000000-0000-0000-0000-000000000000",
    )
    .await
    .expect("register session row for recording test");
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
    for record in records {
        out.extend_from_slice(&encode_frame(record));
    }
    out
}

async fn post_binary(
    client: &Client,
    base_url: &str,
    session_id: &str,
    body: Vec<u8>,
    headers: &[(&str, &str)],
) -> StatusCode {
    let mut request = client
        .post(format!(
            "{base_url}/api/v1/sessions/{session_id}/recording/append"
        ))
        .header("Content-Type", AHR_FRAMES_CONTENT_TYPE)
        .body(body);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await.expect("recording append request");
    response.status()
}

#[tokio::test(flavor = "multi_thread")]
async fn test_recording_append_binary_and_json_are_byte_equivalent() {
    let mut log = TestLog::new("binary-json-equivalent");
    let tmp = TempDir::new().expect("tempdir");
    let (base_url, db, handle) = spawn_recording_server(tmp.path()).await;
    // M3 gate: 404 on unknown session id. Register the two sessions
    // this test posts to so the gate lets us through.
    register_session_for_recording(&db, "binary-session").await;
    register_session_for_recording(&db, "json-session").await;
    let client = Client::new();
    let records = vec![agent_record(1, b"first"), agent_record(2, b"second")];
    let frames = encode_frames(&records);

    let binary_status = post_binary(
        &client,
        &base_url,
        "binary-session",
        frames.clone(),
        &[("X-AH-Last-Event-Seq", "2"), ("X-AH-Frame-Count", "2")],
    )
    .await;
    log.record(format!("binary append status: {binary_status}"));
    assert_eq!(binary_status, StatusCode::OK);

    let json_status = client
        .post(format!(
            "{base_url}/api/v1/sessions/json-session/recording/append"
        ))
        .json(&json!({
            "frames": B64.encode(&frames),
            "lastEventSeq": 2
        }))
        .send()
        .await
        .expect("legacy JSON append")
        .status();
    log.record(format!("legacy JSON append status: {json_status}"));
    assert_eq!(json_status, StatusCode::OK);

    let binary_ahr = std::fs::read(events_ahr_path(tmp.path(), "binary-session"))
        .expect("read binary events.ahr");
    let json_ahr =
        std::fs::read(events_ahr_path(tmp.path(), "json-session")).expect("read json events.ahr");
    assert_eq!(binary_ahr, json_ahr);

    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn test_recording_append_rejects_malformed_binary_headers() {
    let mut log = TestLog::new("rejects-malformed");
    let tmp = TempDir::new().expect("tempdir");
    let (base_url, db, handle) = spawn_recording_server(tmp.path()).await;
    let client = Client::new();
    let session_id = "reject-session";
    register_session_for_recording(&db, session_id).await;
    let events_path = events_ahr_path(tmp.path(), session_id);

    let baseline_status = post_binary(
        &client,
        &base_url,
        session_id,
        encode_frames(&[agent_record(1, b"baseline")]),
        &[("X-AH-Last-Event-Seq", "1"), ("X-AH-Frame-Count", "1")],
    )
    .await;
    assert_eq!(baseline_status, StatusCode::OK);
    let baseline = std::fs::read(&events_path).expect("read baseline events.ahr");

    let stale_seq = encode_frames(&[agent_record(2, b"stale seq")]);
    let one_frame = encode_frames(&[agent_record(2, b"one frame")]);
    let mut truncated = encode_frames(&[agent_record(2, b"valid first")]);
    truncated.extend_from_slice(&10u32.to_le_bytes());
    truncated.extend_from_slice(&[1, 2, 3]);
    let mut trailing_junk = encode_frames(&[agent_record(2, b"junk suffix")]);
    trailing_junk.extend_from_slice(&[9, 9]);

    let cases: Vec<MalformedAppendCase> = vec![
        (
            "frame-count mismatch",
            one_frame.clone(),
            vec![("X-AH-Last-Event-Seq", "2"), ("X-AH-Frame-Count", "2")],
            StatusCode::BAD_REQUEST,
        ),
        (
            "bad frame-count header",
            one_frame.clone(),
            vec![
                ("X-AH-Last-Event-Seq", "2"),
                ("X-AH-Frame-Count", "not-a-number"),
            ],
            StatusCode::BAD_REQUEST,
        ),
        (
            "stale sequence header",
            stale_seq,
            vec![("X-AH-Last-Event-Seq", "1"), ("X-AH-Frame-Count", "1")],
            StatusCode::BAD_REQUEST,
        ),
        (
            "bad sequence header",
            one_frame.clone(),
            vec![
                ("X-AH-Last-Event-Seq", "not-a-number"),
                ("X-AH-Frame-Count", "1"),
            ],
            StatusCode::BAD_REQUEST,
        ),
        (
            "truncated frame body",
            truncated,
            vec![],
            StatusCode::BAD_REQUEST,
        ),
        (
            "trailing junk",
            trailing_junk,
            vec![],
            StatusCode::BAD_REQUEST,
        ),
    ];

    for (name, body, headers, expected_status) in cases {
        let status = post_binary(&client, &base_url, session_id, body, &headers).await;
        log.record(format!("{name}: {status}"));
        assert_eq!(status, expected_status, "{name}");
        let current = std::fs::read(&events_path).expect("read events.ahr after rejection");
        assert_eq!(current, baseline, "{name} mutated events.ahr");
    }

    let unsupported = client
        .post(format!(
            "{base_url}/api/v1/sessions/{session_id}/recording/append"
        ))
        .header("Content-Type", "application/octet-stream")
        .body(one_frame)
        .send()
        .await
        .expect("unsupported content-type request")
        .status();
    log.record(format!("unsupported content-type: {unsupported}"));
    assert_eq!(unsupported, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let current = std::fs::read(&events_path).expect("read events.ahr after 415");
    assert_eq!(
        current, baseline,
        "unsupported content type mutated events.ahr"
    );

    handle.abort();
}
