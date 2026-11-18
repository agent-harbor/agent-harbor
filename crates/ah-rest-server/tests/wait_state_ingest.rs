// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every ingest path writes the session's persisted wait state
//! (`ah_rest_server::wait_state`, milestone M1 of the persisted wait state,
//! plan §3).
//!
//! Each test builds a real single-user server over a temporary SQLite
//! database and recordings directory (`DefaultServerDependencies`, the
//! production wiring) and drives one ingest path through its production
//! entry point: a direct session's registration and re-registration, the
//! session store's event append, the delivery journal's projection append,
//! the recording upload route and the session's deletion. The row is then
//! read from the database. Nothing is mocked: the mock session store takes no
//! event observers and has no SQL appends, so it could not show a row being
//! written in the append's transaction.

use std::io::Write as _;
use std::path::PathBuf;

use ah_local_db::{SessionWaitStateRecord, SessionWaitStateStore, TenantContext, WaitStateOrigin};
use ah_recorder::format::{RecAgentEvent, Record, session_event_kind_tag};
use ah_rest_api_contract::{
    DIRECT_SESSION_ORIGIN_HEADER, DirectSessionRegistration, SessionAgentQuestionKind,
    SessionDeliverer, SessionEvent, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::{direct_sessions, recording};
use ah_rest_server::state::AppState;
use axum::Extension;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue};

const SESSION: &str = "wait-state-ingest-session";
const ORIGIN: &str = "wait-state-device";
const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";
const T0: u64 = 1_800_000_000_000;

/// The test's own log: quiet on success, its path printed on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!(
            "wait-state-ingest-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map_or(0, |metadata| metadata.len());
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn at(offset_secs: u64) -> u64 {
    T0 + offset_secs * 1000
}

fn question(offset: u64) -> SessionEvent {
    SessionEvent::agent_question(
        "q-1",
        SessionAgentQuestionKind::FreeForm,
        "Which branch?",
        &[],
        at(offset),
    )
}

fn resumed(offset: u64) -> SessionEvent {
    SessionEvent::session_resumed(SessionDeliverer::Human, at(offset))
}

fn origin_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        DIRECT_SESSION_ORIGIN_HEADER,
        HeaderValue::from_static(ORIGIN),
    );
    headers
}

async fn register(state: &AppState, status: SessionStatus) {
    direct_sessions::register_direct_session(
        Extension(TenantContext::default()),
        None,
        State(state.clone()),
        Path(SESSION.to_string()),
        origin_headers(),
        Json(DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            ..DirectSessionRegistration::bare(status)
        }),
    )
    .await
    .unwrap_or_else(|refusal| panic!("registration refused: {}", refusal.status()));
}

/// A single-user server holding [`SESSION`] as a registered direct session.
async fn server(dir: &std::path::Path) -> AppState {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    let (state, _abort) = deps.into_state_with_abort_handles();
    register(&state, SessionStatus::Running).await;
    state
}

async fn row(state: &AppState) -> Option<SessionWaitStateRecord> {
    SessionWaitStateStore::get(state.db.pool(), SESSION).await.expect("read row")
}

/// One length-prefixed AHR frame holding `event` at AHR event index `idx`.
fn frame(idx: u32, event: &SessionEvent) -> Vec<u8> {
    let record = Record::AgentEvent(RecAgentEvent::new(
        1_000_000 + u64::from(idx),
        idx,
        session_event_kind_tag(event),
        serde_json::to_vec(event).expect("event JSON"),
    ));
    let mut body = Vec::new();
    record.write_to(&mut body).expect("serialize record");
    let mut out = (body.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&body);
    out
}

async fn upload(state: &AppState, frames: Vec<u8>) {
    let mut headers = origin_headers();
    headers.insert(
        "content-type",
        HeaderValue::from_static(AHR_FRAMES_CONTENT_TYPE),
    );
    let Json(_acknowledged) = recording::append_recording(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(SESSION.to_string()),
        None,
        headers,
        Bytes::from(frames),
    )
    .await
    .unwrap_or_else(|refusal| panic!("append refused: {}", refusal.status()));
}

/// Creation (a direct session's registration) gives the session an empty,
/// complete row; a re-registration with another status re-projects it; the
/// session's deletion removes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_state_rows_follow_creation_re_registration_and_deletion() {
    let mut log = TestLog::new("lifecycle");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;

    let created = row(&state).await.expect("a registered session has its row");
    log.record(format!("created={created:?}"));
    assert_eq!(created.origin, WaitStateOrigin::Live);
    assert_eq!(created.status.as_deref(), Some("running"));
    assert!(!created.needs_input);

    register(&state, SessionStatus::Stopped).await;
    let restated = row(&state).await.expect("row");
    log.record(format!("re-registered={restated:?}"));
    assert_eq!(restated.status.as_deref(), Some("stopped"));

    state.session_store.delete_session(SESSION).await.expect("delete");
    assert!(row(&state).await.is_none(), "the row goes with its session");
}

/// The session store's event append (`DatabaseSessionStore::persist_event_to_sqlite`)
/// advances the row in the append's transaction, and the delivery journal's
/// projection append does the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn store_and_delivery_appends_advance_the_row() {
    let mut log = TestLog::new("store-appends");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;

    state
        .session_store
        .add_session_event(SESSION, question(1))
        .await
        .expect("add event");
    let parked = row(&state).await.expect("row");
    log.record(format!("parked={parked:?}"));
    assert!(parked.needs_input);
    assert_eq!(parked.kind.as_deref(), Some("blocked_question"));
    assert!(parked.store_seq > 0, "the store event's seq is the mark");

    let (kind, payload) =
        ah_rest_api_contract::durable_session_event(&resumed(2)).expect("durable form");
    let journal = state
        .session_store
        .session_delivery_store(TenantContext::default().org_id().as_str())
        .expect("a database-backed store has a delivery journal");
    let seq = journal
        .append_projection_event_once(
            SESSION,
            "wait-state-projection",
            0,
            &ah_local_db::SessionDeliveryEvent { kind, payload },
        )
        .await
        .expect("projection append");
    let released = row(&state).await.expect("row");
    log.record(format!("released={released:?}"));
    assert_eq!(released.store_seq, seq);
    assert!(
        !released.needs_input,
        "the projected resume released the wait"
    );
}

/// The recording upload route advances the row before broadcasting, and a
/// replayed or out-of-order upload never moves it backwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recording_uploads_advance_the_row_and_replays_do_not_move_it_back() {
    let mut log = TestLog::new("recording-uploads");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;

    // Frames 1 and 2 (the route numbers a session's first frame 1): a
    // question, then a resume.
    let mut batch = frame(1, &question(1));
    batch.extend(frame(2, &resumed(2)));
    upload(&state, batch).await;
    let after = row(&state).await.expect("row");
    log.record(format!("after first upload={after:?}"));
    assert_eq!(after.recording_seq, 3, "event index 2, plus one");
    assert!(!after.needs_input);

    // Frame 3: a new question.
    upload(&state, frame(3, &question(3))).await;
    let parked = row(&state).await.expect("row");
    assert!(parked.needs_input);
    assert_eq!(parked.recording_seq, 4);

    // The first batch replayed (a daemon that lost its acknowledgement), and
    // frame 2 alone, out of order: the resume must not release the newer
    // question. The upload route's high-water mark drops them before the
    // row sees them, and the row's own guard would refuse them too.
    let mut replay = frame(1, &question(1));
    replay.extend(frame(2, &resumed(2)));
    upload(&state, replay).await;
    upload(&state, frame(2, &resumed(2))).await;
    let kept = row(&state).await.expect("row");
    log.record(format!("after replays={kept:?}"));
    assert!(
        kept.needs_input,
        "a replayed resume released a newer question"
    );
    assert_eq!(kept.recording_seq, 4);
    assert_eq!(kept.entered_at, parked.entered_at);
}
