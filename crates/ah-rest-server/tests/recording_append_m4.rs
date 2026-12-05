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
    let (base_url, db, handle, _) = spawn_recording_server_on(recordings_dir, None, false).await;
    (base_url, db, handle)
}

/// A fixed chat-history master key, so a server that indexes uploads opens its
/// session index without touching an OS credential store.
#[derive(Debug)]
struct FixedHistoryKey;

impl ah_local_db::ChatHistoryKeySource for FixedHistoryKey {
    fn load_master_key(
        &self,
    ) -> ah_local_db::chat_history::ChatHistoryResult<ah_local_db::SymmetricKey> {
        Ok(ah_local_db::SymmetricKey::from_bytes([0x5a; 32]))
    }
}

/// [`spawn_recording_server`] on the SQLite file `database_path` (so a
/// second server can reopen what the first committed), or the default
/// database when `None`; with `index`, the server adds uploads to its session
/// index as production's does (`index_recordings_on_upload`, under
/// [`FixedHistoryKey`]).
async fn spawn_recording_server_on(
    recordings_dir: &Path,
    database_path: Option<&Path>,
    index: bool,
) -> (
    String,
    Arc<Database>,
    JoinHandle<()>,
    ah_rest_server::state::AppState,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);

    let mut config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };
    if let Some(path) = database_path {
        config.database_path = path.to_string_lossy().into_owned();
    }
    config.index_recordings_on_upload = index;
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server deps");
    let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();
    if index {
        state.chat_history_keys = Arc::new(FixedHistoryKey);
    }
    let db = state.db.clone();
    let shared = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    wait_for_health(&base_url).await;
    (base_url, db, handle, shared)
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

/// The bytes this process has read through read(2)-family calls so far
/// (`rchar` of `/proc/self/io`, Linux; 0 elsewhere): the server runs in the
/// test's process, so a difference over the appends is what they read
/// (HHP-M5: the xps-nixos append pair read ~500 bytes per byte appended).
fn process_read_bytes() -> u64 {
    std::fs::read_to_string("/proc/self/io")
        .ok()
        .and_then(|io| {
            io.lines()
                .find_map(|line| line.strip_prefix("rchar: "))
                .and_then(|value| value.trim().parse().ok())
        })
        .unwrap_or(0)
}

/// Append a measurement line to the file `AH_TEST_APPEND_REPORT` names, when
/// set: how an HHP-M5 run collects the end-to-end test's timing, commit
/// breakdown and read counts without parsing its log (tests do not print).
fn report_measurement(line: &str) {
    let Ok(path) = std::env::var("AH_TEST_APPEND_REPORT") else {
        return;
    };
    let appended = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut file| writeln!(file, "{line}"));
    if let Err(error) = appended {
        panic!("writing the measurement report {path}: {error}");
    }
}

/// Whether the end-to-end append test enters each session's topic first, as
/// the hub does for a session it holds (its store's publish path):
/// on unless `AH_TEST_APPEND_TOPICS=0`, which leaves every append on the
/// database path (HHP-M5's comparison of I2's ingest slot).
fn enter_topics() -> bool {
    std::env::var("AH_TEST_APPEND_TOPICS").map_or(true, |value| value != "0")
}

/// Enter `session_id`'s topic, unsequenced, from the session the store
/// loads, as the store's publish path does for a session it holds.
async fn enter_topic(state: &ah_rest_server::state::AppState, session_id: &str) {
    use ah_rest_server::active_session::{ActiveSessionMeta, SEQ_UNKNOWN};
    let session = state
        .session_store
        .get_session(session_id)
        .await
        .expect("load the session")
        .expect("the session exists")
        .session;
    let topics = state.session_store.active_sessions().expect("the store keeps topics");
    topics.get_or_enter(session_id, || {
        (ActiveSessionMeta::new(session), SEQ_UNKNOWN)
    });
}

/// Register `session_id` as a direct session of the machine `origin`
/// (`PUT /api/v1/sessions/{id}/direct`), whose recording only `origin` uploads.
async fn register_direct_session(base_url: &str, session_id: &str, origin: &str) {
    use ah_rest_api_contract::{
        DIRECT_SESSION_ORIGIN_HEADER, DirectSessionRegistration, SessionStatus,
    };
    let response = Client::new()
        .put(format!("{base_url}/api/v1/sessions/{session_id}/direct"))
        .header(DIRECT_SESSION_ORIGIN_HEADER, origin)
        .json(&DirectSessionRegistration::bare(SessionStatus::Running))
        .send()
        .await
        .expect("direct registration request");
    assert!(response.status().is_success(), "{response:?}");
}

/// HHP-M4/M5 seam: the events of an uploaded batch reach a direct session's
/// topic each at its record's `event_idx`, the producer's number for it. The
/// session is registered as its origin's (`PUT /api/v1/sessions/{id}/direct`),
/// so the store numbers its topic, entered unsequenced as a follower's first
/// read enters it, by the producer (`models::topic_numbering`); nothing is
/// renumbered and the topic keeps its ring.
#[test]
fn uploaded_events_reach_the_topic_at_their_event_idx() {
    // On 8 MiB worker stacks, like `append_commits_are_grouped`: the store's
    // session load overflows a debug build's 2 MiB test thread.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .expect("the test's runtime");
    runtime.block_on(async {
        tokio::spawn(uploaded_events_reach_the_topic_at_their_event_idx_body())
            .await
            .expect("the test body")
    });
}

async fn uploaded_events_reach_the_topic_at_their_event_idx_body() {
    let tmp = TempDir::new().expect("tempdir");
    let recordings = tmp.path().join("recordings");
    let database = tmp.path().join("hub.sqlite");
    let (base_url, db, handle, state) =
        spawn_recording_server_on(&recordings, Some(&database), false).await;
    let session_id = "published-at-event-idx";
    let origin = "seam-origin";
    register_direct_session(&base_url, session_id, origin).await;
    // A follower's first read loads the session into the store and enters its
    // topic, unsequenced; the registration alone writes only the row.
    Box::pin(enter_topic(&state, session_id)).await;
    let renumbers = ah_rest_server::active_session::topic_renumbers_total();

    let event = |seq: u32| {
        ah_rest_api_contract::SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            format!("uploaded frame {seq}"),
            None,
            u64::from(seq),
        )
    };
    let records: Vec<Record> = (1..=3)
        .map(|seq| agent_record(seq, &serde_json::to_vec(&event(seq)).expect("encode")))
        .collect();
    let status = post_binary(
        &Client::new(),
        &base_url,
        session_id,
        encode_frames(&records),
        &[
            ("X-AH-Last-Event-Seq", "3"),
            ("X-AH-Frame-Count", "3"),
            (ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER, origin),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let topic = state
        .session_store
        .active_sessions()
        .and_then(|topics| topics.get(session_id))
        .expect("the session's topic");
    assert_eq!(
        topic.numbering(),
        Some(ah_rest_server::active_session::Numbering::Producer),
        "a direct session's topic is numbered by its producer"
    );
    assert_eq!(topic.history_only(), None, "the topic keeps its ring");
    let backlog = topic.subscribe(None).backlog;
    // The uploads are ids `1`, `2`, `3`; the hub's own events on the topic
    // (the registration's, if it publishes one) are `p.k`, before them.
    let uploaded: Vec<(String, ah_rest_api_contract::SessionEvent)> = backlog
        .iter()
        .map(|encoded| (encoded.id().to_string(), encoded.event().clone()))
        .filter(|(id, _)| !id.contains('.'))
        .collect();
    assert_eq!(
        uploaded,
        (1..=3).map(|seq| (seq.to_string(), event(seq))).collect::<Vec<_>>(),
        "each event at its record's event_idx; the backlog: {:?}",
        backlog.iter().map(|encoded| encoded.id().to_string()).collect::<Vec<_>>()
    );
    assert!(
        backlog.iter().all(|encoded| encoded.id().to_string().starts_with("0.")
            || !encoded.id().to_string().contains('.')),
        "a hub event before the first upload is anchored at 0"
    );
    assert_eq!(
        ah_rest_server::active_session::topic_renumbers_total(),
        renumbers,
        "the producer's numbers agreed with the topic's"
    );

    handle.abort();
    let _ = handle.await;
    db.pool().close().await;
}

/// HHP-M5/HPA-AREQ2 fan-out: an uploaded event reaches a follower of the
/// session's event stream (`GET /api/v1/sessions/{id}/events`) promptly after
/// its append is accepted, with no fixed timer or coalescing interval on the
/// way. Each round appends one event and times its arrival at the follower,
/// from just before the append's request is sent.
#[test]
fn an_uploaded_event_reaches_a_follower_promptly() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .expect("the test's runtime");
    runtime.block_on(async {
        tokio::spawn(an_uploaded_event_reaches_a_follower_promptly_body())
            .await
            .expect("the test body")
    });
}

async fn an_uploaded_event_reaches_a_follower_promptly_body() {
    use futures::StreamExt as _;
    const ROUNDS: u32 = 24;
    let mut log = TestLog::new("fanout-timed");

    let tmp = TempDir::new().expect("tempdir");
    let recordings = tmp.path().join("recordings");
    let database = tmp.path().join("hub.sqlite");
    let (base_url, db, handle, state) =
        spawn_recording_server_on(&recordings, Some(&database), false).await;
    let session_id = "fanout-timed";
    let origin = "fanout-origin";
    register_direct_session(&base_url, session_id, origin).await;
    Box::pin(enter_topic(&state, session_id)).await;

    let client = Client::new();
    let response = client
        .get(format!("{base_url}/api/v1/sessions/{session_id}/events"))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .send()
        .await
        .expect("open the event stream");
    assert!(response.status().is_success(), "{response:?}");
    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    // Let the stream settle (its replay, if any) before the first round.
    let _ = tokio::time::timeout(Duration::from_millis(300), async {
        while let Some(Ok(chunk)) = stream.next().await {
            buffer.extend_from_slice(&chunk);
        }
    })
    .await;
    buffer.clear();

    let mut deliveries = Vec::new();
    let mut appends = Vec::new();
    for round in 1..=ROUNDS {
        let marker = format!("fanout-marker-{round}-");
        let event = ah_rest_api_contract::SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            marker.clone(),
            None,
            u64::from(round),
        );
        let record = agent_record(round, &serde_json::to_vec(&event).expect("encode"));
        let last = round.to_string();
        let sent = std::time::Instant::now();
        let status = post_binary(
            &client,
            &base_url,
            session_id,
            encode_frames(&[record]),
            &[
                ("X-AH-Last-Event-Seq", last.as_str()),
                ("X-AH-Frame-Count", "1"),
                (ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER, origin),
            ],
        )
        .await;
        appends.push(sent.elapsed());
        assert_eq!(status, StatusCode::OK, "round {round}'s append");
        let needle = marker.as_bytes();
        let arrived = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if buffer.windows(needle.len()).any(|window| window == needle) {
                    return sent.elapsed();
                }
                match stream.next().await {
                    Some(Ok(chunk)) => buffer.extend_from_slice(&chunk),
                    other => panic!("the event stream ended in round {round}: {other:?}"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}'s event never reached the follower"));
        deliveries.push(arrived);
        buffer.clear();
        // Rounds apart, so a fixed timer would show as a spread, not a queue.
        tokio::time::sleep(Duration::from_millis(37)).await;
    }

    let millis = |durations: &mut Vec<Duration>| {
        durations.sort();
        let at =
            |q: f64| durations[((durations.len() - 1) as f64 * q) as usize].as_secs_f64() * 1e3;
        (
            at(0.5),
            at(0.99),
            durations.last().map_or(0.0, |d| d.as_secs_f64() * 1e3),
        )
    };
    let (append_p50, append_p99, append_max) = millis(&mut appends);
    let (fanout_p50, fanout_p99, fanout_max) = millis(&mut deliveries);
    let line = format!(
        "fan-out over {ROUNDS} rounds: append p50 {append_p50:.1} ms, p99 {append_p99:.1} ms, \
         max {append_max:.1} ms; delivery from send p50 {fanout_p50:.1} ms, \
         p99 {fanout_p99:.1} ms, max {fanout_max:.1} ms"
    );
    log.record(&line);
    report_measurement(&line);
    // Delivery is measured from just before the append's request, so it
    // includes the append itself (debug on a loaded host, 2026-11-26: p50
    // 8.0 ms, p99 10.7 ms; with the 500 ms legacy tail it was p50 464 ms).
    assert!(
        fanout_p50 < 100.0,
        "an uploaded event waits on its way to the follower: delivery p50 {fanout_p50:.1} ms \
         (append p50 {append_p50:.1} ms)"
    );
    assert!(
        fanout_p99 < 50.0,
        "an uploaded event's delivery p99 is {fanout_p99:.1} ms (append p99 {append_p99:.1} ms)"
    );

    drop(stream);
    handle.abort();
    let _ = handle.await;
    db.pool().close().await;
}

/// Runs `body` on 8 MiB worker stacks, like `append_commits_are_grouped`: the
/// store's session load overflows a debug build's 2 MiB test thread.
fn on_big_stacks<F>(body: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .expect("the test's runtime");
    runtime.block_on(async { tokio::spawn(body).await.expect("the test body") });
}

/// The marker the indexed text of uploaded event `seq` carries.
fn index_marker(seq: u32) -> String {
    format!("<mark-{seq}>")
}

/// Append `count` agent events to the direct session `session_id` of
/// `origin`, numbered on from `seq`, each `len` bytes of text after its
/// marker. Returns how long the append took.
async fn append_marked_events(
    client: &Client,
    base_url: &str,
    session_id: &str,
    origin: &str,
    seq: &mut u32,
    count: usize,
    len: usize,
) -> Duration {
    let records: Vec<Record> = (0..count)
        .map(|_| {
            *seq += 1;
            let event = ah_rest_api_contract::SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                format!("{} {}", index_marker(*seq), "w".repeat(len)),
                None,
                u64::from(*seq),
            );
            agent_record(*seq, &serde_json::to_vec(&event).expect("encode"))
        })
        .collect();
    let (last, frames) = (seq.to_string(), count.to_string());
    let sent = std::time::Instant::now();
    let status = tokio::time::timeout(
        Duration::from_secs(10),
        post_binary(
            client,
            base_url,
            session_id,
            encode_frames(&records),
            &[
                ("X-AH-Last-Event-Seq", last.as_str()),
                ("X-AH-Frame-Count", frames.as_str()),
                (ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER, origin),
            ],
        ),
    )
    .await
    .unwrap_or_else(|_| panic!("the append up to {last} did not answer within 10 s"));
    assert_eq!(status, StatusCode::OK, "the append up to {last}");
    sent.elapsed()
}

/// Wait until `session_id` has no live-append frames queued for its index.
async fn index_queue_drained(state: &ah_rest_server::state::AppState, session_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while state.session_index.append_queued(session_id) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the index queue of {session_id} never drained"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The indexed text of `session_id`'s entry, one string per turn (`None`:
/// no entry).
async fn indexed_turns(
    state: &ah_rest_server::state::AppState,
    session_id: &str,
) -> Option<Vec<String>> {
    let store =
        ah_rest_server::session_index::index_store_when_ready(state, Duration::from_secs(30))
            .await
            .expect("the index store");
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let mut tx = state.db.begin_tenant_tx(&org).await.expect("a tenant transaction");
    let entry = store
        .session_index_entry(tx.as_mut(), &org, session_id)
        .await
        .expect("the entry");
    tx.commit().await.expect("commit");
    entry.map(|entry| entry.payload.turns.into_iter().map(|turn| turn.content).collect())
}

/// HHP-M5: a rebuild of a session's index entry neither holds up the
/// session's appends nor loses the events they upload. A rebuild used to
/// hold the session's events lock while it read, rendered, sealed and wrote
/// the whole entry, so in a daemon's upload shape a fresh session's appends
/// waited seconds (profile: append max 14.3 s, in the write step). It now
/// holds the lock only for its snapshot; the frames appended meanwhile wait
/// in the live-append queue and are added once the rebuild has written.
///
/// A fresh direct session uploads 2,000 events: its entry is created from
/// its first frames, with no rebuild. A rebuild is then held right after its
/// snapshot while 30 more appends arrive: they answer within 100 ms (p99, a
/// debug build), and once the rebuild ends the entry holds every event's
/// text exactly once.
#[test]
fn a_rebuild_neither_holds_up_appends_nor_loses_their_events() {
    on_big_stacks(async {
        let tmp = TempDir::new().expect("tempdir");
        let recordings = tmp.path().join("recordings");
        let database = tmp.path().join("hub.sqlite");
        let (base_url, db, handle, state) =
            spawn_recording_server_on(&recordings, Some(&database), true).await;
        let client = Client::new();
        let (session_id, origin) = ("rebuilt-while-appending", "rebuild-origin");
        register_direct_session(&base_url, session_id, origin).await;
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        let mut seq = 0u32;

        for _ in 0..40 {
            append_marked_events(&client, &base_url, session_id, origin, &mut seq, 50, 400).await;
        }
        index_queue_drained(&state, session_id).await;
        assert_eq!(
            state.session_index.entries_created_from_frames(session_id),
            1,
            "a fresh session's entry is created from its first frames"
        );
        assert_eq!(
            state.session_index.rebuilds_scheduled(session_id),
            0,
            "with no rebuild"
        );

        let (mut held, permits) = state.session_index.hold_rebuilds_after_snapshot();
        ah_rest_server::session_index::schedule_rebuild(&state, &org, session_id);
        let snapshotted = tokio::time::timeout(Duration::from_secs(60), held.recv())
            .await
            .expect("the rebuild takes its snapshot");
        assert_eq!(snapshotted.as_deref(), Some(session_id));

        let mut latencies = Vec::new();
        for round in 0..30 {
            latencies.push(
                append_marked_events(&client, &base_url, session_id, origin, &mut seq, 20, 400)
                    .await,
            );
            if round == 10 {
                // Past a debounce window: the queue's flusher meets the
                // running rebuild and keeps its frames.
                tokio::time::sleep(Duration::from_millis(700)).await;
            }
        }
        latencies.sort();
        let p99 = latencies[(latencies.len() - 1) * 99 / 100];
        assert!(
            p99 < Duration::from_millis(100),
            "appends during the rebuild: p99 {p99:?} (all: {latencies:?})"
        );

        permits.add_permits(1);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        while state.session_index.rebuilds_done(session_id) == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the rebuild never ended"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        index_queue_drained(&state, session_id).await;

        let turns = indexed_turns(&state, session_id).await.expect("the session's entry");
        let text = turns.join("\n");
        let wrong: Vec<(u32, usize)> = (1..=seq)
            .map(|n| (n, text.matches(&index_marker(n)).count()))
            .filter(|(_, count)| *count != 1)
            .collect();
        assert!(
            wrong.is_empty(),
            "every uploaded event is indexed exactly once; (event, times) otherwise: {wrong:?}"
        );
        assert_eq!(state.session_index.rebuilds_discarded(session_id), 0);

        handle.abort();
        let _ = handle.await;
        db.pool().close().await;
    });
}

/// HHP-M5: a re-import while a rebuild runs without the session's events
/// lock makes the rebuild's entry stale (the recording it read is gone); the
/// rebuild sees the advanced recording generation and removes the entry it
/// wrote. The test advances the generation the way a re-import does, while
/// the rebuild is held after its snapshot.
#[test]
fn a_rebuild_overtaken_by_a_reimport_discards_its_entry() {
    on_big_stacks(async {
        let tmp = TempDir::new().expect("tempdir");
        let recordings = tmp.path().join("recordings");
        let database = tmp.path().join("hub.sqlite");
        let (base_url, db, handle, state) =
            spawn_recording_server_on(&recordings, Some(&database), true).await;
        let client = Client::new();
        let (session_id, origin) = ("overtaken-rebuild", "rebuild-origin");
        register_direct_session(&base_url, session_id, origin).await;
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        let mut seq = 0u32;
        for _ in 0..5 {
            append_marked_events(&client, &base_url, session_id, origin, &mut seq, 20, 200).await;
        }
        index_queue_drained(&state, session_id).await;
        assert!(
            indexed_turns(&state, session_id).await.is_some(),
            "premise: an entry"
        );

        let (mut held, permits) = state.session_index.hold_rebuilds_after_snapshot();
        ah_rest_server::session_index::schedule_rebuild(&state, &org, session_id);
        let snapshotted = tokio::time::timeout(Duration::from_secs(60), held.recv())
            .await
            .expect("the rebuild takes its snapshot");
        assert_eq!(snapshotted.as_deref(), Some(session_id));
        // A re-import advances the recording generation (here: starts it).
        let mut tx = db.begin_tenant_tx(&org).await.expect("a tenant transaction");
        ah_local_db::RecordingGenerations::start(tx.as_mut(), &org, session_id)
            .await
            .expect("advance the recording generation");
        tx.commit().await.expect("commit");

        permits.add_permits(1);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        while state.session_index.rebuilds_done(session_id) == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the rebuild never ended"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            state.session_index.rebuilds_discarded(session_id),
            1,
            "the rebuild saw the new generation"
        );
        assert!(
            indexed_turns(&state, session_id).await.is_none(),
            "the stale entry is removed"
        );

        handle.abort();
        let _ = handle.await;
        db.pool().close().await;
    });
}

/// How many transactions the server's recording-summary maintainer has
/// committed (0 where the server keeps no summaries).
fn fold_commits(state: &ah_rest_server::state::AppState) -> u64 {
    state
        .ahr_event_writers
        .as_ref()
        .and_then(|registry| registry.recording_summaries())
        .map_or(0, |maintainer| maintainer.fold_commits())
}

/// The end-to-end append test's shape: how many sessions append at once
/// (`AH_TEST_APPEND_SESSIONS`, default 10) and how many appends each makes in
/// turn (`AH_TEST_APPEND_ROUNDS`, default 10). HHP-M5's experiments: longer
/// sessions grow the session index's entries; one session appending alone
/// attributes the reads to the steps of one append at a time.
fn append_shape() -> (u32, u32) {
    let knob = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|&value| value > 0)
            .unwrap_or(10)
    };
    (
        knob("AH_TEST_APPEND_SESSIONS"),
        knob("AH_TEST_APPEND_ROUNDS"),
    )
}

/// Whether the end-to-end append test indexes uploads, as production does:
/// on unless `AH_TEST_APPEND_INDEX=0`, the HHP-M5 experiment that tells the
/// session index's writes apart from the other writers an append waits for.
fn index_uploads() -> bool {
    std::env::var("AH_TEST_APPEND_INDEX").map_or(true, |value| value != "0")
}

/// `append_commits_are_grouped` (HHP-M5, audit rows I3 and X3), end to end:
/// 100 appends to 10 sessions running at once, under `synchronous=FULL`.
/// The appends share the high-water-mark commits that are in flight when
/// they arrive, so they never take more commits than there are appends (the
/// count and the time are logged). How many share one commit depends on the
/// disk's flush time against the arrival rate, so the "a handful of commits"
/// bound is asserted where arrivals are controlled:
/// `ah_local_db::group_commit::tests::bumps_arriving_together_share_a_commit`.
/// Every acknowledged frame is in the recording, once, after the server is
/// restarted on the same files, and the restarted server filters a
/// retransmission of all of them by the committed marks.
#[test]
fn append_commits_are_grouped() {
    // The body runs as a task on worker threads with 8 MiB stacks, not on
    // the test thread: in a debug build the store's session load and the
    // hub's request handling nest deep enough to overflow a 2 MiB thread
    // (issues/2026-10-18-debug-build-tokio-worker-threads-run-server-tasks-
    // near-their-2-mib-stack.org). A panic in it fails the test.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .expect("the test's runtime");
    runtime.block_on(async {
        tokio::spawn(append_commits_are_grouped_body()).await.expect("the test body")
    });
}

async fn append_commits_are_grouped_body() {
    use ah_recorder::reader::AhrReader;

    let mut log = TestLog::new("append-commits-are-grouped");
    let tmp = TempDir::new().expect("tempdir");
    let recordings = tmp.path().join("recordings");
    let database = tmp.path().join("hub.sqlite");
    let (base_url, db, handle, state) =
        spawn_recording_server_on(&recordings, Some(&database), index_uploads()).await;
    let client = Client::new();
    let (session_count, rounds) = append_shape();
    let appends = session_count * rounds;
    let sessions: Vec<String> =
        (0..session_count).map(|index| format!("grouped-{index}")).collect();
    for session_id in &sessions {
        register_session_for_recording(&db, session_id).await;
        if enter_topics() {
            // Boxed: the store's session load is a large future, and the test
            // thread's 2 MiB stack polls this test's own.
            Box::pin(enter_topic(&state, session_id)).await;
        }
    }
    let commits_before = db.hwm_group_commits();
    let fold_commits_before = fold_commits(&state);
    // The server runs in this process: its per-step append timing
    // (`ah_rest_server::append_timing`) covers exactly the appends below.
    ah_rest_server::append_timing::reset();
    ah_rest_server::append_timing::set_read_attribution(true);
    let read_before = process_read_bytes();
    let appended_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));

    // Each session sends its 10 frames one append at a time, in order (a
    // client waits for one acknowledgement before the next); the 10
    // sessions run at once.
    let append = {
        let (client, base_url) = (client.clone(), base_url.clone());
        let appended_bytes = Arc::clone(&appended_bytes);
        move |session_id: String, seq: u32| {
            let client = client.clone();
            let base_url = base_url.clone();
            let appended_bytes = Arc::clone(&appended_bytes);
            async move {
                let seq_header = seq.to_string();
                // A session event's JSON, as a live recording carries: the
                // session index tokenizes it.
                let body = encode_frames(&[agent_record(
                    seq,
                    &serde_json::to_vec(&ah_rest_api_contract::SessionEvent::log(
                        ah_rest_api_contract::SessionLogLevel::Info,
                        format!("{session_id} wrote frame {seq} of its recording"),
                        None,
                        u64::from(seq),
                    ))
                    .expect("encode the event"),
                )]);
                appended_bytes.fetch_add(body.len() as u64, std::sync::atomic::Ordering::Relaxed);
                let response = client
                    .post(format!(
                        "{base_url}/api/v1/sessions/{session_id}/recording/append"
                    ))
                    .header("Content-Type", AHR_FRAMES_CONTENT_TYPE)
                    .header("X-AH-Last-Event-Seq", seq_header.as_str())
                    .header("X-AH-Frame-Count", "1")
                    .body(body)
                    .send()
                    .await
                    .expect("append request");
                assert_eq!(response.status(), StatusCode::OK, "{session_id} seq {seq}");
                let body: serde_json::Value = response.json().await.expect("append response");
                body["acknowledged_seq"].as_u64().expect("acknowledged_seq")
            }
        }
    };
    let started = std::time::Instant::now();
    let senders: Vec<_> = sessions
        .iter()
        .map(|session_id| {
            let session_id = session_id.clone();
            let append = append.clone();
            tokio::spawn(async move {
                let mut acknowledged = 0;
                for seq in 1..=rounds {
                    acknowledged = append(session_id.clone(), seq).await;
                    assert_eq!(acknowledged, u64::from(seq), "{session_id}");
                }
                acknowledged
            })
        })
        .collect();
    for sender in senders {
        assert_eq!(sender.await.expect("sender"), u64::from(rounds));
    }
    let elapsed = started.elapsed();
    // The debounced index updates and the summary folds the appends caused
    // run after them: let them finish before reading the count.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let read_bytes = process_read_bytes().saturating_sub(read_before);
    let appended = appended_bytes.load(std::sync::atomic::Ordering::Relaxed).max(1);
    let read_line = format!(
        "index_uploads={} read {read_bytes} bytes for {appended} bytes appended: {:.1} per byte",
        index_uploads(),
        read_bytes as f64 / appended as f64
    );
    log.record(&read_line);
    report_measurement(&read_line);
    let commits = db.hwm_group_commits() - commits_before;
    log.record(format!(
        "{appends} appends to {session_count} sessions in {elapsed:?}: {commits} commits"
    ));
    // Where the group commits' time went: waiting for SQLite's write lock
    // (statements) against the fsync (commit), means per commit.
    let breakdown = db.hwm_commit_breakdown();
    let per_commit = |total: Duration| total.as_secs_f64() * 1e3 / breakdown.commits.max(1) as f64;
    let commit_line = format!(
        "hwm commits {}: acquire {:.3}ms statements {:.3}ms commit {:.3}ms (means per commit)",
        breakdown.commits,
        per_commit(breakdown.acquire),
        per_commit(breakdown.statements),
        per_commit(breakdown.commit),
    );
    log.record(format!(
        "session index on upload: {}; topics entered: {}",
        index_uploads(),
        enter_topics()
    ));
    log.record(&commit_line);
    report_measurement(&format!(
        "index_uploads={} topics={} {commit_line}",
        index_uploads(),
        enter_topics()
    ));
    // The recording summaries' folds commit beside the high-water marks, on
    // the same SQLite writer (HHP-M5, audit row I10).
    let fold_line = format!(
        "summary fold commits: {} for {appends} appends",
        fold_commits(&state).saturating_sub(fold_commits_before)
    );
    log.record(&fold_line);
    report_measurement(&fold_line);
    let steps = ah_rest_server::append_timing::report();
    log.record(format!("append steps (mean/runs): {steps}"));
    // On stdout too, so a run's output shows where an append's time goes
    // (HHP-M5) without opening the log.
    report_measurement(&format!("append steps (mean/runs): {steps}"));
    assert!(
        (1..=appends as u64).contains(&commits),
        "{appends} appends took {commits} high-water-mark commits; log {}",
        log.path.display()
    );

    handle.abort();
    let _ = handle.await;
    db.pool().close().await;
    drop(db);

    let (base_url, db, handle, _) =
        spawn_recording_server_on(&recordings, Some(&database), index_uploads()).await;
    for session_id in &sessions {
        let path = events_ahr_path(&recordings, session_id);
        let indexes: Vec<u32> = AhrReader::new(&path)
            .expect("open the recording")
            .read_all_records()
            .expect("read the recording")
            .into_iter()
            .filter_map(|record| match record {
                Record::AgentEvent(event) => Some(event.event_idx),
                _ => None,
            })
            .collect();
        assert_eq!(
            indexes,
            (1..=rounds).collect::<Vec<u32>>(),
            "{session_id} after a restart"
        );
        // A retransmission of every frame is filtered by the committed mark.
        let status = post_binary(
            &client,
            &base_url,
            session_id,
            encode_frames(&(1..=rounds).map(|seq| agent_record(seq, b"again")).collect::<Vec<_>>()),
            &[
                ("X-AH-Last-Event-Seq", rounds.to_string().as_str()),
                ("X-AH-Frame-Count", rounds.to_string().as_str()),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let after = AhrReader::new(&path)
            .expect("open the recording")
            .read_all_records()
            .expect("read the recording")
            .len();
        assert_eq!(
            after, rounds as usize,
            "{session_id}: a retransmission after the restart was written again"
        );
    }
    handle.abort();
    drop(db);
}

/// FHA-M5: an append whose first frame is past the session's next sequence
/// number (its uploader dropped frames, or the server lost them) is still
/// taken, and the gap is counted (`ah_hub_recording_seq_gaps_total`, and its
/// frames in `ah_hub_recording_seq_gap_frames_total`) instead of being a
/// silent hole; consecutive appends count nothing. The counters are the
/// process's; nextest runs each test in its own process.
#[tokio::test(flavor = "multi_thread")]
async fn an_append_after_a_gap_is_counted_and_a_consecutive_one_is_not() {
    let mut log = TestLog::new("seq-gap");
    let tmp = TempDir::new().expect("tempdir");
    let (base_url, db, handle) = spawn_recording_server(tmp.path()).await;
    register_session_for_recording(&db, "gap-session").await;
    let client = Client::new();
    let hub = ah_hub_metrics::hub();
    let gaps = || hub.recording_seq_gaps_total.with(&[]).get();
    let gap_frames = || hub.recording_seq_gap_frames_total.with(&[]).get();
    let append = |seqs: std::ops::RangeInclusive<u32>| {
        let records: Vec<Record> = seqs.clone().map(|seq| agent_record(seq, b"event")).collect();
        let last = seqs.end().to_string();
        let count = records.len().to_string();
        (encode_frames(&records), last, count)
    };

    for range in [1..=3, 4..=5] {
        let (body, last, count) = append(range);
        let status = post_binary(
            &client,
            &base_url,
            "gap-session",
            body,
            &[("X-AH-Last-Event-Seq", &last), ("X-AH-Frame-Count", &count)],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    log.record(format!(
        "after consecutive appends: gaps={} frames={}",
        gaps(),
        gap_frames()
    ));
    assert_eq!(gaps(), 0, "consecutive appends count no gap");

    // 6..=8 were never sent.
    let (body, last, count) = append(9..=10);
    let status = post_binary(
        &client,
        &base_url,
        "gap-session",
        body,
        &[
            ("X-AH-Last-Event-Seq", &last),
            ("X-AH-Frame-Count", &count),
            ("X-AH-Device-Id", "device-a"),
        ],
    )
    .await;
    log.record(format!(
        "after the gap: status={status} gaps={} frames={}",
        gaps(),
        gap_frames()
    ));
    assert_eq!(
        status,
        StatusCode::OK,
        "an append after a gap is still taken"
    );
    assert_eq!(gaps(), 1);
    assert_eq!(gap_frames(), 3);
    assert!(
        hub.render().contains("ah_hub_recording_seq_gaps_total 1"),
        "the counter is on /metrics"
    );

    // Consecutive again: no more gaps.
    let (body, last, count) = append(11..=12);
    let status = post_binary(
        &client,
        &base_url,
        "gap-session",
        body,
        &[("X-AH-Last-Event-Seq", &last), ("X-AH-Frame-Count", &count)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(gaps(), 1);
    handle.abort();
}

/// FHA-M5: the QUIC recording ingest counts a skipped sequence number the
/// way the append route does (one helper, `record_seq_gap`): each agent event
/// past the highest number before it plus one is a gap, against the session's
/// acknowledged number at the stream's start, then the stream's own. A
/// consecutive stream counts nothing, and every record is still taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_quic_ingest_after_a_gap_is_counted_and_a_consecutive_one_is_not() {
    use ah_rest_server::{
        ahr_events::AhrEventWriterRegistry, quic_recording_ingest::ingest_recording_stream,
    };
    use tokio::io::{AsyncWriteExt, duplex};

    let mut log = TestLog::new("quic-seq-gap");
    let tmp = TempDir::new().expect("tempdir");
    let (_base_url, db, handle) = spawn_recording_server(tmp.path()).await;
    register_session_for_recording(&db, "quic-gap-session").await;
    let registry = Arc::new(AhrEventWriterRegistry::new(
        tmp.path().to_path_buf(),
        Default::default(),
    ));
    let hub = ah_hub_metrics::hub();
    let gaps = || hub.recording_seq_gaps_total.with(&[]).get();
    let gap_frames = || hub.recording_seq_gap_frames_total.with(&[]).get();
    let ingest = |seqs: Vec<u32>| {
        let db = db.clone();
        let registry = registry.clone();
        let dir = tmp.path().to_path_buf();
        async move {
            let records: Vec<Record> =
                seqs.iter().map(|seq| agent_record(*seq, b"event")).collect();
            let frames = encode_frames(&records);
            let (mut tx, mut rx) = duplex(64 * 1024);
            let writer = tokio::spawn(async move {
                tx.write_all(&frames).await.expect("write quic frames");
                tx.shutdown().await.expect("shutdown duplex");
            });
            let summary = ingest_recording_stream(
                db,
                registry,
                &dir,
                &ah_local_db::TenantContext::default(),
                "quic-gap-session",
                &mut rx,
            )
            .await
            .expect("ingest quic stream");
            writer.await.expect("writer task joined");
            summary
        }
    };

    let summary = ingest(vec![1, 2, 3]).await;
    assert_eq!(summary.acknowledged_seq, 3);
    log.record(format!(
        "after a consecutive stream: gaps={} frames={}",
        gaps(),
        gap_frames()
    ));
    assert_eq!(gaps(), 0, "a consecutive stream counts no gap");

    // 4..=6 were never sent (a gap against the acknowledged number), then 9
    // skips 8 (a gap inside the stream); a repeat of 3 is no gap.
    let summary = ingest(vec![3, 7, 9, 10]).await;
    log.record(format!(
        "after the gaps: written={} acknowledged={} gaps={} frames={}",
        summary.written,
        summary.acknowledged_seq,
        gaps(),
        gap_frames()
    ));
    assert_eq!(
        summary.written, 3,
        "the records after a gap are still taken"
    );
    assert_eq!(summary.acknowledged_seq, 10);
    assert_eq!(gaps(), 2);
    assert_eq!(gap_frames(), 4);

    // Consecutive again: no more gaps.
    ingest(vec![11, 12]).await;
    assert_eq!(gaps(), 2);
    handle.abort();
}
