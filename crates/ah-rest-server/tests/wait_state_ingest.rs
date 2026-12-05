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
use ah_rest_api_contract::FilterQuery;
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
use axum::extract::{Path, Query, State};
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
/// written so far (on a server that keeps recordings it is the one writer of
/// the rows from them) and the backfill has rebuilt every row left for it
/// (a delivery, a failed mirror: review of milestone M16, findings 1 and 2).
async fn settled_row(state: &AppState) -> Option<SessionWaitStateRecord> {
    ah_rest_server::recording_summaries::catch_up(state)
        .await
        .expect("fold the recordings");
    if let Some(source) = ah_rest_server::wait_state::history_source(state) {
        let mut backfill = ah_rest_server::wait_state::Backfill::for_server(state);
        while ah_rest_server::wait_state::backfill_pass(state.db.pool(), &source, &mut backfill)
            .await
            .expect("a backfill pass")
            .found_work()
        {}
    }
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
/// the recorder's terminal status write it) is brought into the row by the
/// row's readers, through the one projection: reading the session (`GET
/// /api/v1/sessions/{id}`) shows the row re-projected with it, and its
/// catch-up writes the row in the background (review of milestone M16,
/// finding 3: the catch-up must have a production caller; REST-Service/API.md
/// HPA-AREQ4: never on the read's own path).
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
    let shown = ah_rest_server::handlers::sessions::get_session(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(SESSION.to_string()),
    )
    .await
    .unwrap_or_else(|_| panic!("the session reads back"))
    .0
    .session;
    let after = caught_up_row(&state, "interrupted").await;
    assert_eq!(after.state.as_deref(), Some("interrupted"));
    assert_eq!(after.state_source.as_deref(), Some("session-status"));
    assert_eq!(
        shown.activity.state.as_deref(),
        Some("interrupted"),
        "and copied it"
    );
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
/// The replays are dropped by the upload route's own high-water mark before
/// they reach the file; the row's own guard (a position at or below the
/// stream's mark is not applied) is exercised by
/// `wait_state::tests::test_wait_state_seq_guard_ignores_replayed_and_out_of_order_events`
/// and `the_recording_maintainer_builds_and_advances_the_row_in_its_transaction`,
/// which hand the row positions it has applied (review of milestone M16,
/// test gaps).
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

/// A published state, as a recorder that publishes one reports it.
fn published(state: &str, offset: u64) -> SessionEvent {
    SessionEvent::session_activity_observation(
        ah_agent_activity::STATE_EVENT,
        serde_json::json!({"state": state}).to_string(),
        at(offset),
    )
}

/// Review of milestone M16, finding 1 (the reviewer's probe): a delivery is
/// committed by the journal before it is projected into the recording, so a
/// question pushed in between reaches the file before the delivery's resume.
/// In the session's order the resume answered q-1 and q-2 is open; the row
/// says so once the backfill has rebuilt it from the merged history.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review2_probe_late_delivery_projection_reorders_the_stream() {
    let mut log = TestLog::new("late-delivery");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;
    let store = &state.session_store;
    store.add_session_event(SESSION, question(1)).await.expect("q-1");
    let (kind, payload) =
        ah_rest_api_contract::durable_session_event(&resumed(2)).expect("durable form");
    let journal = store
        .session_delivery_store(TenantContext::default().org_id().as_str())
        .expect("a delivery journal");
    let org = TenantContext::default().org_id().as_str().to_string();
    let seq = journal
        .append_projection_event_once(
            SESSION,
            "late-projection",
            0,
            &ah_local_db::SessionDeliveryEvent { kind, payload },
        )
        .await
        .expect("commit the delivery");
    let q2 = SessionEvent::agent_question(
        "q-2",
        SessionAgentQuestionKind::FreeForm,
        "And the tag?",
        &[],
        at(3),
    );
    store.add_session_event(SESSION, q2).await.expect("q-2");
    store
        .project_persisted_delivery_event(SESSION, &org, seq, "late-projection", 0, resumed(2))
        .await
        .expect("project the delivery late");
    let row = settled_row(&state).await.expect("row");
    log.record(format!("row={row:?}"));
    assert!(row.needs_input, "q-2 is open in the session's order");
    assert_eq!(row.question.as_deref(), Some("And the tag?"));
}

/// Review of milestone M16, finding 2 (the reviewer's probe): an event whose
/// mirror into the recording fails is in SQL only. The row is rebuilt from
/// the merged history and holds it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review2_probe_failed_ahr_mirror_loses_the_event_for_the_row() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut log = TestLog::new("failed-mirror");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;
    let lock = dir.path().join("recordings").join(SESSION).join("events.ahr.lock");
    assert!(
        settled_row(&state).await.is_some(),
        "the registered session's row"
    );
    std::fs::create_dir_all(lock.parent().expect("the session directory"))
        .expect("the session directory");
    std::fs::write(&lock, b"").expect("the lock file");
    std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let pushed = state.session_store.add_session_event(SESSION, question(1)).await;
    std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o644)).expect("chmod back");
    pushed.expect("the push succeeds without its mirror");
    let row = settled_row(&state).await.expect("row");
    log.record(format!("row={row:?}"));
    assert!(
        row.needs_input,
        "the question stored in SQL alone reached the row"
    );
}

/// H1, the release: on a server that keeps recordings the row is advanced
/// from the file alone. The recorder publishes `waiting_on_operator` after a
/// legacy park (written by a writer the maintainer is not told of, as the
/// daemon's recorder can be), and then user input is pushed through the
/// store: in the file's order the input comes after the published state, so
/// it releases nothing (a recorder that publishes state is released only by
/// its state). Applying the SQL copy too would apply the input before the
/// maintainer has folded the published state, and release the wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_input_after_a_published_wait_does_not_release_it() {
    let mut log = TestLog::new("published-wait");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;
    state
        .session_store
        .add_session_event(SESSION, legacy_park(1))
        .await
        .expect("park");
    assert!(settled_row(&state).await.expect("row").needs_input);
    // The server's writer closed (its notification folded now), then a
    // writer beside the server's registry: no fold is triggered by it.
    state.ahr_event_writers.as_ref().expect("recordings").finalize_session(SESSION);
    assert!(settled_row(&state).await.expect("row").needs_input);
    let beside = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        dir.path().join("recordings"),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    beside
        .append_event(SESSION, &published("waiting_on_operator", 2))
        .expect("publish");
    beside.finalize_session(SESSION);
    state
        .session_store
        .add_session_event(SESSION, user_input(3))
        .await
        .expect("input");
    let row = settled_row(&state).await.expect("row");
    log.record(format!("row={row:?}"));
    assert!(
        row.needs_input,
        "the input came after the published wait in the session's one stream"
    );
    assert_eq!(row.store_seq, 0, "one stream");
}

/// The other half of the one-stream rule: a server without a recordings
/// directory advances the row in the transaction of each `session_events`
/// append, at once, on the store stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_without_recordings_advances_the_row_in_the_append() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: None,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    let (state, _abort) = deps.into_state_with_abort_handles();
    register(&state, SessionStatus::Running).await;
    state
        .session_store
        .add_session_event(SESSION, question(1))
        .await
        .expect("question");
    // No fold, no backfill: the append wrote it.
    let parked = row(&state).await.expect("row");
    assert!(parked.needs_input, "{parked:?}");
    assert!(parked.store_seq > 0);
    assert_eq!(parked.recording_seq, 0);
    state
        .session_store
        .add_session_event(SESSION, resumed(2))
        .await
        .expect("resume");
    assert!(!row(&state).await.expect("row").needs_input);
}

/// The item id of a wait is the session and the start of the wait on the
/// session's own clock, never the time its events reached a server
/// (`specs/Inbox-Prioritization.md` § A fleet's inbox through the local
/// daemon, "A server's own sessions are not repeated from the hub"). A hub
/// that a direct session's recording is uploaded to, well after the agent
/// parked, lists the wait under the id its origin lists it under, so the
/// origin's merged inbox and its scheduler recognise the hub's copy as their
/// own item.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_direct_sessions_item_id_on_the_hub_is_its_origins() {
    let mut log = TestLog::new("item-id-origin-clock");
    let hub_dir = tempfile::tempdir().expect("temp dir");
    let origin_dir = tempfile::tempdir().expect("temp dir");
    let hub = server(hub_dir.path()).await;
    let origin = server(origin_dir.path()).await;

    // The origin's own store holds the park; the hub receives it by upload,
    // now, long after the park's own time (T0 is in 2027).
    origin
        .session_store
        .add_session_event(SESSION, question(1))
        .await
        .expect("origin event");
    upload(&hub, frame(1, &question(1))).await;
    settled_row(&hub).await.expect("hub row");
    settled_row(&origin).await.expect("origin row");

    let item_of = |state: AppState| async move {
        let inbox = ah_rest_server::inbox::inbox_for(
            &state,
            &ah_rest_api_contract::FilterQuery::default(),
            TenantContext::default().org_id().as_str(),
            None,
            true,
        )
        .await
        .expect("inbox");
        inbox.items.into_iter().map(|item| item.id).collect::<Vec<_>>()
    };
    let on_hub = item_of(hub.clone()).await;
    let on_origin = item_of(origin.clone()).await;
    log.record(format!("hub items={on_hub:?} origin items={on_origin:?}"));
    let expected = format!("{SESSION}@{}", at(1));
    assert_eq!(
        on_origin,
        std::slice::from_ref(&expected),
        "log: {}",
        log.path.display()
    );
    assert_eq!(
        on_hub,
        on_origin,
        "the hub's id is the origin's; log: {}",
        log.path.display()
    );
}

/// M16, third review gap 4: an operator's answer delivered through the
/// delivery journal (committed, then projected into the recording at once).
/// Once the maintainer has folded the recording, the answered question has
/// left the inbox; the backfill is not run here (it may be busy elsewhere).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_delivered_answer_leaves_the_inbox_without_the_backfill() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.path().join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    let (state, aborts) = deps.into_state_with_abort_handles();
    // The background backfill is stopped: it may be busy elsewhere.
    for abort in aborts {
        abort.abort();
    }
    register(&state, SessionStatus::Running).await;
    let store = &state.session_store;
    store.add_session_event(SESSION, question(1)).await.expect("q-1");
    ah_rest_server::recording_summaries::catch_up(&state).await.expect("fold");
    assert!(row(&state).await.expect("row").needs_input);
    let (kind, payload) =
        ah_rest_api_contract::durable_session_event(&resumed(2)).expect("durable form");
    let journal = store
        .session_delivery_store(TenantContext::default().org_id().as_str())
        .expect("a delivery journal");
    let org = TenantContext::default().org_id().as_str().to_string();
    let seq = journal
        .append_projection_event_once(
            SESSION,
            "answer",
            0,
            &ah_local_db::SessionDeliveryEvent { kind, payload },
        )
        .await
        .expect("commit the delivery");
    store
        .project_persisted_delivery_event(SESSION, &org, seq, "answer", 0, resumed(2))
        .await
        .expect("project the delivery");
    ah_rest_server::recording_summaries::catch_up(&state).await.expect("fold");
    let after = row(&state).await.expect("row");
    let inbox = ah_rest_server::inbox::inbox_for(
        &state,
        &Default::default(),
        ah_local_db::DEFAULT_TENANT_ID,
        None,
        true,
    )
    .await
    .expect("inbox");
    assert!(
        inbox.items.is_empty(),
        "the answered question left the inbox: needs_input={} origin={:?} items={} unknown={}",
        after.needs_input,
        after.origin,
        inbox.items.len(),
        inbox.unknown
    );
}

/// The row once its background catch-up has written `status` (within 10 s).
async fn caught_up_row(state: &AppState, status: &str) -> SessionWaitStateRecord {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let row = row(state).await.expect("row");
        if row.status.as_deref() == Some(status) {
            return row;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the background catch-up wrote {status} within 10 s; the row: {row:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// `GET /api/v1/sessions` as the CLI sends it, through `filters`.
async fn list(state: &AppState, filters: FilterQuery) -> Vec<ah_rest_api_contract::Session> {
    ah_rest_server::handlers::sessions::list_sessions(
        Extension(TenantContext::default()),
        Extension(ah_local_db::TeamContext::new(
            TenantContext::default(),
            None,
        )),
        State(state.clone()),
        Query(filters),
        axum::http::Extensions::new(),
    )
    .await
    .unwrap_or_else(|refusal| panic!("the list is refused: {refusal:?}"))
    .0
    .items
}

/// REST-Service/API.md HPA-AREQ4 (hotfix hff15): the session list and the
/// session detail write nothing on their request path. Production hff12:
/// the list caught the drifted wait rows it listed up in a write
/// transaction before answering, holding a main-pool connection while it
/// waited for the SQLite writer (`GET /api/v1/sessions` 52.5 s on average).
///
/// Here another connection holds the SQLite write lock while three lists
/// and a detail read a row whose status drifted: each answers within 5 s,
/// with the status the `sessions` table holds (the row re-projected in
/// memory). Once the lock is released, the background catch-up writes the
/// row, once however many reads saw it drift.
///
/// Revert check: the catch-up before the copy (`catch_up_statuses` in
/// `copy_rows_reporting_stale`): the first list waits for the writer and
/// the 5 s bound fails ("waited for the SQLite writer").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_a_session_list_over_a_drifted_row_writes_nothing_and_shows_its_new_status() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;
    assert_eq!(
        settled_row(&state).await.expect("row").status.as_deref(),
        Some("running")
    );
    sqlx::query("UPDATE sessions SET status = 'interrupted' WHERE id = ?")
        .bind(SESSION)
        .execute(state.db.pool())
        .await
        .expect("an outside status write");
    let metrics = ah_hub_metrics::hub();
    let rows_written_before = metrics.wait_state_catch_up_rows_total.with(&[]).get();

    // Another writer holds the SQLite write lock for the whole read.
    let mut writer = state.db.pool().acquire().await.expect("a connection");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *writer)
        .await
        .expect("take the write lock");

    let reads = async {
        let lists = futures::future::join3(
            list(&state, FilterQuery::default()),
            list(&state, FilterQuery::default()),
            list(&state, FilterQuery::default()),
        );
        let detail = ah_rest_server::handlers::sessions::get_session(
            Extension(TenantContext::default()),
            State(state.clone()),
            Path(SESSION.to_string()),
        );
        futures::future::join(lists, detail).await
    };
    let ((first, second, third), detail) =
        tokio::time::timeout(std::time::Duration::from_secs(5), reads).await.expect(
            "a read waited for the SQLite writer: it wrote on its request path (HPA-AREQ4)",
        );
    for listed in [&first, &second, &third] {
        let shown = listed
            .iter()
            .find(|session| session.id == SESSION)
            .expect("the session is listed");
        assert_eq!(
            shown.activity.state.as_deref(),
            Some("interrupted"),
            "the list shows the row re-projected with the session's status"
        );
    }
    let detail = detail.unwrap_or_else(|_| panic!("the session reads back")).0.session;
    assert_eq!(detail.activity.state.as_deref(), Some("interrupted"));
    assert_eq!(
        row(&state).await.expect("row").status.as_deref(),
        Some("running"),
        "nothing was written while the lock was held"
    );

    sqlx::query("ROLLBACK").execute(&mut *writer).await.expect("release the lock");
    drop(writer);
    let after = caught_up_row(&state, "interrupted").await;
    assert_eq!(after.state.as_deref(), Some("interrupted"));
    assert_eq!(
        metrics.wait_state_catch_up_rows_total.with(&[]).get() - rows_written_before,
        1,
        "the drifted row is written once, however many reads saw it"
    );
}

/// REST-Service/API.md HPA-AREQ4: each `GET /api/v1/sessions` is counted by
/// page size bucket, status filter, path and offset, the request mix the
/// hub's log could not give (it logs no query strings).
///
/// Revert check: no `SessionListObservation` in `list_sessions`: no count
/// moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_each_session_list_is_counted_by_page_size_status_path_and_offset() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server(dir.path()).await;
    let count =
        |labels: [&str; 4]| ah_hub_metrics::hub().session_list_requests_total.with(&labels).get();
    let cases = [
        (FilterQuery::default(), ["<=50", "no", "store", "no"]),
        (
            FilterQuery {
                per_page: Some(200),
                offset: Some(0),
                ..FilterQuery::default()
            },
            ["<=200", "no", "store", "yes"],
        ),
        (
            FilterQuery {
                per_page: Some(0),
                ..FilterQuery::default()
            },
            ["0", "no", "store", "no"],
        ),
    ];
    for (filters, labels) in cases {
        let before = count(labels);
        list(&state, filters).await;
        assert_eq!(
            count(labels) - before,
            1,
            "one list counted under {labels:?}"
        );
    }
}
