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

async fn spawn_recording_server(recordings_dir: &Path) -> (String, Arc<Database>, JoinHandle<()>) {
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

// =============================================================================
// M15: QUIC AHR upstream parity (`ahr_recording_append_over_quic_stream`)
// =============================================================================
//
// Drives the same `AhrEventWriterRegistry` ingest path the HTTP
// /recording/append handler uses, but through the M15
// `quic_recording_ingest::ingest_recording_stream` helper that
// production wires to a QUIC bidi stream. The test uses
// `tokio::io::duplex` in lieu of real QUIC so the round-trip is
// hermetic; the wire format on the duplex is byte-identical to the
// production QUIC stream (length-prefixed AHR frames), and the post-
// ingest assertions on `events.ahr` parity + `/events/history` payload
// prove the same store/registry was driven.

#[tokio::test(flavor = "multi_thread")]
async fn ahr_recording_append_over_quic_stream() {
    use ah_rest_server::{
        ahr_events::AhrEventWriterRegistry, quic_recording_ingest::ingest_recording_stream,
    };
    use std::sync::Arc;
    use tokio::io::{AsyncWriteExt, duplex};

    let mut log = TestLog::new("quic-stream-parity");
    let tmp = TempDir::new().expect("tempdir");
    let (base_url, db, handle) = spawn_recording_server(tmp.path()).await;
    let client = Client::new();
    let http_session = "http-session";
    let quic_session = "quic-session";
    register_session_for_recording(&db, http_session).await;
    register_session_for_recording(&db, quic_session).await;

    // (1) Drive the same batch over HTTP for the baseline.
    let records = vec![
        agent_record(1, b"hello quic"),
        agent_record(2, b"second quic"),
    ];
    let frames = encode_frames(&records);
    let http_status = post_binary(
        &client,
        &base_url,
        http_session,
        frames.clone(),
        &[("X-AH-Last-Event-Seq", "2"), ("X-AH-Frame-Count", "2")],
    )
    .await;
    log.record(format!("HTTP append status: {http_status}"));
    assert_eq!(http_status, StatusCode::OK);

    // (2) Drive the SAME batch over the QUIC ingest helper using
    // `tokio::io::duplex` as the in-process stand-in for a QUIC bidi
    // stream. The registry is constructed against the same
    // recordings_dir so the events.ahr files end up at the same
    // canonical location the HTTP handler would write to.
    let registry = Arc::new(AhrEventWriterRegistry::new(
        tmp.path().to_path_buf(),
        Default::default(),
    ));
    let (mut tx, mut rx) = duplex(64 * 1024);
    let frames_clone = frames.clone();
    let writer_task = tokio::spawn(async move {
        tx.write_all(&frames_clone).await.expect("write quic frames");
        tx.shutdown().await.expect("shutdown duplex");
    });

    let summary = ingest_recording_stream(
        db.clone(),
        registry.clone(),
        tmp.path(),
        &ah_local_db::TenantContext::default(),
        quic_session,
        &mut rx,
    )
    .await
    .expect("ingest quic stream");

    writer_task.await.expect("writer task joined");
    log.record(format!(
        "QUIC ingest: written={}, acknowledged_seq={}",
        summary.written, summary.acknowledged_seq
    ));
    assert_eq!(summary.written, 2);
    assert_eq!(summary.acknowledged_seq, 2);

    // Flush the QUIC-side registry so the bytes hit disk before we
    // compare files.
    registry.flush_session(quic_session);

    // (3) events.ahr parity: byte-for-byte identical between the HTTP
    // and QUIC paths.
    let http_ahr =
        std::fs::read(events_ahr_path(tmp.path(), http_session)).expect("read http events.ahr");
    let quic_ahr =
        std::fs::read(events_ahr_path(tmp.path(), quic_session)).expect("read quic events.ahr");
    assert_eq!(
        http_ahr, quic_ahr,
        "QUIC-ingested events.ahr must be byte-identical to HTTP-ingested events.ahr"
    );

    // (4) Re-ingest the same batch over QUIC — the HWM filter must
    // drop every record (idempotent re-post), exactly like the HTTP
    // path's diff-recovery semantics.
    let (mut tx2, mut rx2) = duplex(64 * 1024);
    let frames_replay = frames.clone();
    let replay_task = tokio::spawn(async move {
        tx2.write_all(&frames_replay).await.expect("write replay");
        tx2.shutdown().await.expect("shutdown replay");
    });
    let replay_summary = ingest_recording_stream(
        db.clone(),
        registry.clone(),
        tmp.path(),
        &ah_local_db::TenantContext::default(),
        quic_session,
        &mut rx2,
    )
    .await
    .expect("re-ingest");
    replay_task.await.expect("replay task joined");
    assert_eq!(
        replay_summary.written, 0,
        "replayed batch must be entirely dropped by the HWM filter"
    );

    // (5) Both paths drive the same `recordings_index` SQLite row
    // through `bump_acknowledged_seq`. Read the rows back and assert
    // they match — this is the same store the HTTP handler reports
    // through `RecordingAppendResponse::acknowledged_seq`.
    use ah_local_db::RecordingsIndexStore;
    let store = RecordingsIndexStore::new(db.pool());
    let http_row = store.get(http_session).await.expect("get http row").expect("http row exists");
    let quic_row = store.get(quic_session).await.expect("get quic row").expect("quic row exists");
    assert_eq!(
        http_row.acknowledged_seq, quic_row.acknowledged_seq,
        "QUIC ingest must drive the SAME recordings_index HWM the HTTP path drives"
    );
    assert_eq!(quic_row.acknowledged_seq, 2, "HWM must reach event_idx 2");

    handle.abort();
}

/// A host that loses power while the server is appending can leave
/// `events.ahr` longer than what reached the disk: ext4 commits the new
/// length but not the data, so the file ends in a run of zero bytes. That
/// is the crash-truncated final block of `specs/ah-agent-record.md` § 5.1
/// ("A truncated final block is detectable and ignorable"), and the next
/// append must recover it and land after the complete blocks, not answer
/// `500` for every later append of the session.
///
/// Observed on a hub after a power loss: 13 sessions' recordings ended in
/// 203 to 1,310 zero bytes, and every append of each was refused with
/// `Failed to open events AHR writer` for more than 30 hours.
#[tokio::test(flavor = "multi_thread")]
async fn an_append_recovers_a_recording_whose_tail_a_crash_zero_filled() {
    use ah_recorder::{
        format::RecData,
        reader::AhrReader,
        writer::{AhrWriter, WriterConfig},
    };

    let mut log = TestLog::new("zero-filled-crash-tail");
    let tmp = TempDir::new().expect("tempdir");
    let (base_url, db, handle) = spawn_recording_server(tmp.path()).await;
    let client = Client::new();
    let session_id = "crashed-host-session";
    register_session_for_recording(&db, session_id).await;
    let events_path = events_ahr_path(tmp.path(), session_id);

    // The recording as the crash left it: one complete block, then the
    // zero-filled bytes of the blocks whose data never reached the disk.
    let mut writer =
        AhrWriter::create(&events_path, WriterConfig::default()).expect("create events.ahr");
    writer
        .append_record(Record::Data(RecData::new(
            1_000_000,
            0,
            b"before the crash".to_vec(),
        )))
        .expect("append the complete block's record");
    writer.flush_current_block().expect("flush the complete block");
    drop(writer);
    let complete_len = metadata(&events_path).expect("stat events.ahr").len();
    File::options()
        .write(true)
        .open(&events_path)
        .and_then(|file| file.set_len(complete_len + 620))
        .expect("zero-fill the crash tail");
    log.record(format!(
        "fixture: {complete_len} bytes of complete blocks + 620 zero bytes"
    ));

    let status = post_binary(
        &client,
        &base_url,
        session_id,
        encode_frames(&[agent_record(1, b"after the crash")]),
        &[("X-AH-Last-Event-Seq", "1"), ("X-AH-Frame-Count", "1")],
    )
    .await;
    log.record(format!("append status: {status}"));
    assert_eq!(
        status,
        StatusCode::OK,
        "an append after a zero-filled crash tail was refused"
    );

    let records = AhrReader::new(&events_path)
        .expect("open the recovered recording")
        .read_all_records()
        .expect("the recovered recording reads to its end");
    log.record(format!("recovered records: {records:?}"));
    assert_eq!(records.len(), 2, "recovered {records:?}");
    assert!(
        matches!(&records[0], Record::Data(data) if data.bytes == b"before the crash"),
        "the complete block before the crash changed: {:?}",
        records[0]
    );
    assert!(
        matches!(&records[1], Record::AgentEvent(event) if event.payload == b"after the crash"),
        "the append did not land after the complete blocks: {:?}",
        records[1]
    );

    handle.abort();
}
