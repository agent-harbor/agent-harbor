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
//! the recording upload route and the session's deletion. On a server that
//! keeps recordings the row is advanced from them by the recording-summary
//! maintainer, so the tests settle it (`recording_summaries::catch_up`)
//! before they read the row from the database. Nothing is mocked: the mock session store takes no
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

/// A single-user server over `dir` (its database and recordings), under
/// the default event storage policy.
async fn open(dir: &std::path::Path, policy: ah_core::EventStoragePolicy) -> AppState {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.join("recordings")),
        event_storage_policy: policy,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    let (state, _abort) = deps.into_state_with_abort_handles();
    state
}

/// A single-user server holding [`SESSION`] as a registered direct session.
async fn server(dir: &std::path::Path) -> AppState {
    let state = open(dir, ah_core::EventStoragePolicy::default()).await;
    register(&state, SessionStatus::Running).await;
    state
}

/// The row once the recording-summary maintainer has folded every recording
/// written so far: on a server that keeps recordings it is the one writer of
/// the rows from them.
async fn settled_row(state: &AppState) -> Option<SessionWaitStateRecord> {
    ah_rest_server::recording_summaries::catch_up(state)
        .await
        .expect("fold the recordings");
    row(state).await
}

/// A park by a recorder that publishes no state (`legacy-park`).
fn legacy_park(offset: u64) -> SessionEvent {
    SessionEvent::session_awaiting_input("claude-stop-hook", at(offset))
}

fn user_input(offset: u64) -> SessionEvent {
    SessionEvent::user_input("go on".to_string(), "text", None, None, at(offset))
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

/// One ordered stream (review findings H1 and M16 plan §3): on a server that
/// keeps recordings, the store mirrors each event it appends into the
/// session's `events.ahr`, and the row is advanced from that file alone, in
/// its order; the store's hook does not apply the SQL copy too. A legacy park
/// released by user input stays released once the recording is folded, and
/// the store stream's mark never moves. The delivery journal's projection
/// append is in the same file and releases the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn store_and_delivery_events_advance_the_row_once_through_the_recording() {
    let mut log = TestLog::new("store-appends");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;

    let store = &state.session_store;
    store.add_session_event(SESSION, question(1)).await.expect("add event");
    let parked = settled_row(&state).await.expect("row");
    log.record(format!("parked={parked:?}"));
    assert!(parked.needs_input);
    assert_eq!(parked.kind.as_deref(), Some("blocked_question"));
    assert_eq!(
        parked.store_seq, 0,
        "the SQL copy is not applied: one stream"
    );
    assert!(parked.recording_seq > 0);

    let (kind, payload) =
        ah_rest_api_contract::durable_session_event(&resumed(2)).expect("durable form");
    let journal = store
        .session_delivery_store(TenantContext::default().org_id().as_str())
        .expect("a database-backed store has a delivery journal");
    let org = TenantContext::default().org_id().as_str().to_string();
    let seq = journal
        .append_projection_event_once(
            SESSION,
            "wait-state-projection",
            0,
            &ah_local_db::SessionDeliveryEvent { kind, payload },
        )
        .await
        .expect("projection append");
    // The journal's projection reaches the recording when it is published.
    store
        .project_persisted_delivery_event(
            SESSION,
            &org,
            seq,
            "wait-state-projection",
            0,
            resumed(2),
        )
        .await
        .expect("publish the projection");
    let released = settled_row(&state).await.expect("row");
    log.record(format!("released={released:?}"));
    assert!(
        !released.needs_input,
        "the projected resume released the wait"
    );
    assert_eq!(released.store_seq, 0);

    // H1: a legacy park, then user input, both pushed through the store.
    store.add_session_event(SESSION, legacy_park(10)).await.expect("park");
    store.add_session_event(SESSION, user_input(11)).await.expect("input");
    let after = settled_row(&state).await.expect("row");
    log.record(format!("after legacy park and input={after:?}"));
    assert!(
        !after.needs_input,
        "user input after a legacy park released it; folding the mirror must not re-open it"
    );
    assert_eq!(after.store_seq, 0, "applied once, from the recording");
}

/// H4: the daemon's own recorder writes its events only to the recording
/// (`AhrEventWriterRegistry::append_event`). A legacy park released by the
/// user's input in the agent's terminal, or by a tool call, is released in
/// the row too: the maintainer reads those records as well as the
/// session-info ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_recordings_release_a_legacy_park_on_input_and_tool_calls() {
    let mut log = TestLog::new("local-releases");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;
    let writers = state.ahr_event_writers.clone().expect("the server's recordings");

    writers.append_event(SESSION, &legacy_park(1)).expect("park");
    let parked = settled_row(&state).await.expect("row");
    log.record(format!("parked={parked:?}"));
    assert!(parked.needs_input);
    writers.append_event(SESSION, &user_input(2)).expect("input");
    let released = settled_row(&state).await.expect("row");
    log.record(format!("after input={released:?}"));
    assert!(
        !released.needs_input,
        "the input in the terminal released the park"
    );

    writers.append_event(SESSION, &legacy_park(3)).expect("park");
    assert!(settled_row(&state).await.expect("row").needs_input);
    let tool = SessionEvent::tool_use(
        "Bash".to_string(),
        "{}".to_string(),
        "t-1".to_string(),
        ah_rest_api_contract::SessionToolStatus::Started,
        at(4),
    );
    writers.append_event(SESSION, &tool).expect("tool");
    assert!(
        !settled_row(&state).await.expect("row").needs_input,
        "a tool call released the park"
    );
}

/// H2: under `EventStoragePolicy::AhrOnly` the store writes each event only
/// to the recording, numbered from its in-memory event list, which a restart
/// empties. The row's recording position is the record's place in the file,
/// so a question pushed after a restart still reaches the row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ahr_only_events_after_a_restart_still_advance_the_row() {
    let mut log = TestLog::new("ahr-only-restart");
    let dir = tempfile::tempdir().expect("temp dir");
    let policy = ah_core::EventStoragePolicy::AhrOnly;
    let state = open(dir.path(), policy).await;
    register(&state, SessionStatus::Running).await;
    for offset in 1..=3 {
        state
            .session_store
            .add_session_event(SESSION, resumed(offset))
            .await
            .expect("event");
    }
    let before = settled_row(&state).await.expect("row");
    log.record(format!("before restart={before:?}"));
    assert!(!before.needs_input);
    drop(state);

    let state = open(dir.path(), policy).await;
    state
        .session_store
        .add_session_event(SESSION, question(10))
        .await
        .expect("question");
    let after = settled_row(&state).await.expect("row");
    log.record(format!("after restart={after:?}"));
    assert!(
        after.needs_input,
        "the question pushed after the restart reached the row"
    );
    assert!(after.recording_seq > before.recording_seq);
}

/// H3: a status written to the `sessions` table by a writer outside this
/// server's store (here directly, as the daemon's start-up interruption and
/// the recorder's terminal status write it) is brought into the row by
/// `catch_up_statuses`, through the one projection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_status_written_outside_the_store_is_caught_up_into_the_row() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;
    let before = settled_row(&state).await.expect("row");
    assert_eq!(before.status.as_deref(), Some("running"));

    sqlx::query("UPDATE sessions SET status = 'interrupted' WHERE id = ?")
        .bind(SESSION)
        .execute(state.db.pool())
        .await
        .expect("an outside status write");
    let changed = ah_rest_server::wait_state::catch_up_statuses(state.db.pool(), None)
        .await
        .expect("catch up");
    assert_eq!(changed, 1);
    let after = row(&state).await.expect("row");
    assert_eq!(after.status.as_deref(), Some("interrupted"));
    assert_eq!(after.state.as_deref(), Some("interrupted"));
    assert_eq!(after.state_source.as_deref(), Some("session-status"));
    assert_eq!(
        ah_rest_server::wait_state::catch_up_statuses(state.db.pool(), None)
            .await
            .expect("again"),
        0,
        "nothing left to catch up"
    );
}

/// M5: a session created through the store (`POST /api/v1/tasks`,
/// `create_session`) has its empty, complete row before its first event, and
/// its first event advances it rather than starting a `partial` one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rest_created_session_starts_with_a_live_row() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = open(dir.path(), ah_core::EventStoragePolicy::default()).await;
    let request: ah_rest_api_contract::CreateTaskRequest =
        serde_json::from_value(serde_json::json!({
            "prompt": "a live row",
            "repo": {"mode": "none"},
            "runtime": {"type": "local"},
            "output": {"format": "text", "flavor": "native"},
            "agents": [{
                "agent": {"software": "claude", "version": "latest"},
                "model": "test-model",
                "count": 1,
            }],
        }))
        .expect("a minimal task request");
    let id = state
        .session_store
        .create_session(&request)
        .await
        .expect("create")
        .pop()
        .expect("id");
    state.session_store.add_session_event(&id, question(1)).await.expect("question");
    ah_rest_server::recording_summaries::catch_up(&state).await.expect("fold");
    let row = SessionWaitStateStore::get(state.db.pool(), &id)
        .await
        .expect("read")
        .expect("row");
    assert_eq!(
        row.origin,
        WaitStateOrigin::Live,
        "created with its session"
    );
    assert!(row.needs_input);
}

/// The recording upload route writes frames to the server's recording, and
/// the row follows them once folded. A replayed upload (a daemon that lost
/// its acknowledgement) writes nothing new, so it never moves the row back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recording_uploads_advance_the_row_and_replays_do_not_move_it_back() {
    let mut log = TestLog::new("recording-uploads");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;

    let mut batch = frame(1, &question(1));
    batch.extend(frame(2, &resumed(2)));
    upload(&state, batch).await;
    let after = settled_row(&state).await.expect("row");
    log.record(format!("after first upload={after:?}"));
    assert!(!after.needs_input);

    upload(&state, frame(3, &question(3))).await;
    let parked = settled_row(&state).await.expect("row");
    assert!(parked.needs_input);

    let mut replay = frame(1, &question(1));
    replay.extend(frame(2, &resumed(2)));
    upload(&state, replay).await;
    upload(&state, frame(2, &resumed(2))).await;
    let kept = settled_row(&state).await.expect("row");
    log.record(format!("after replays={kept:?}"));
    assert!(
        kept.needs_input,
        "a replayed resume released a newer question"
    );
    assert_eq!(kept.recording_seq, parked.recording_seq);
    assert_eq!(kept.entered_at, parked.entered_at);
}
