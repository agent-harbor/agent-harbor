// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NI-M7 item 6, the hub's half: a deleted direct session's origin is told
//! over its reverse stream until it acknowledges (operator decision,
//! 2026-11-12, `specs/Session-Activity-States.md` § How an execution ends,
//! decision 6; `specs/REST-Service/API.md` `GET /api/v1/daemon-channel`,
//! request kind `sessionDeleted`).
//!
//! Real server states over real SQLite databases. The reverse stream is the
//! real `GET /api/v1/daemon-channel` handler, read as the SSE bytes it
//! serves, and the origin's answers go through the real
//! `POST /api/v1/daemon-channel/{requestId}` handler: the resend on a new
//! stream lives in the stream handler, which the registry alone does not run.

use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use ah_local_db::{DirectSessionDeletions, TeamContext, TenantContext};
use ah_rest_api_contract::{
    DAEMON_CHANNEL_HELLO_EVENT, DAEMON_CHANNEL_REQUEST_EVENT, DIRECT_SESSION_ORIGIN_HEADER,
    DirectSessionRegistration, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::daemon_channel::DaemonChannelRequest;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::{direct_sessions, sessions};
use ah_rest_server::state::AppState;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::{Extension, Json};
use futures::StreamExt;

const ORIGIN: &str = "origin-device";
const OTHER_ORIGIN: &str = "other-device";

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-direct-session-deletion-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// A single-user server state over the database and recordings in `dir`;
/// built twice over one `dir`, the second is the same server restarted.
async fn server(dir: &std::path::Path) -> AppState {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: dir.join("hub.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    deps.into_state_with_abort_handles().0
}

fn org() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

fn origin_headers(origin: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        DIRECT_SESSION_ORIGIN_HEADER,
        HeaderValue::from_static(origin),
    );
    headers
}

async fn register(state: &AppState, session_id: &str, origin: &'static str) {
    let registered = direct_sessions::register_direct_session(
        Extension(TenantContext::default()),
        None,
        State(state.clone()),
        Path(session_id.to_string()),
        origin_headers(origin),
        Json(DirectSessionRegistration::bare(SessionStatus::Completed)),
    )
    .await
    .unwrap_or_else(|refusal| panic!("registration refused: {}", refusal.status()));
    assert_eq!(registered.status(), StatusCode::CREATED);
}

async fn delete(state: &AppState, session_id: &str) {
    sessions::delete_session(
        Extension(TenantContext::default()),
        Extension(TeamContext::new(TenantContext::default(), None)),
        State(state.clone()),
        Path(session_id.to_string()),
        axum::body::Bytes::new(),
    )
    .await
    .unwrap_or_else(|error| panic!("DELETE {session_id}: {error}"));
}

async fn unacknowledged(state: &AppState, origin: &str) -> Vec<String> {
    let mut tx = state.db.begin_tenant_tx(&org()).await.expect("tx");
    let pending = DirectSessionDeletions::unacknowledged(tx.as_mut(), &org(), origin)
        .await
        .expect("read the unacknowledged deletions");
    tx.commit().await.expect("commit");
    pending
}

/// One reverse stream, as the origin's daemon reads it.
struct Stream {
    body: futures::stream::BoxStream<'static, Result<axum::body::Bytes, axum::Error>>,
    buffer: String,
}

impl Stream {
    /// Open `origin`'s stream and read its `hello`.
    async fn open(state: &AppState, origin: &'static str) -> Self {
        let response = direct_sessions::daemon_channel_stream(
            Extension(TenantContext::default()),
            State(state.clone()),
            origin_headers(origin),
        )
        .await
        .unwrap_or_else(|refusal| panic!("stream refused: {}", refusal.status()));
        let mut stream = Self {
            body: response.into_body().into_data_stream().boxed(),
            buffer: String::new(),
        };
        let (event, _) = stream.next_event(Duration::from_secs(10)).await.expect("hello");
        assert_eq!(event, DAEMON_CHANNEL_HELLO_EVENT);
        stream
    }

    /// The next named event and its data, or `None` when none comes within
    /// `wait`. Comments (the keep-alive) are skipped.
    async fn next_event(&mut self, wait: Duration) -> Option<(String, String)> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            while let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                let mut name = None;
                let mut data = String::new();
                for line in block.lines() {
                    if let Some(value) = line.strip_prefix("event:") {
                        name = Some(value.trim().to_string());
                    } else if let Some(value) = line.strip_prefix("data:") {
                        data.push_str(value.trim_start());
                    }
                }
                if let Some(name) = name {
                    return Some((name, data));
                }
            }
            let chunk = tokio::time::timeout_at(deadline, self.body.next()).await.ok()??;
            self.buffer.push_str(&String::from_utf8_lossy(&chunk.ok()?));
        }
    }

    /// The next request, if one comes within `wait`.
    async fn next_request(&mut self, wait: Duration) -> Option<DaemonChannelRequest> {
        loop {
            let (name, data) = self.next_event(wait).await?;
            if name == DAEMON_CHANNEL_REQUEST_EVENT {
                return Some(serde_json::from_str(&data).expect("a request the daemon can read"));
            }
        }
    }

    /// The next request, which must be `sessionDeleted`; its id and session.
    async fn expect_deleted(&mut self, log: &mut TestLog) -> (String, String) {
        let request = self.next_request(Duration::from_secs(10)).await;
        log.record(format!("request: {request:?}"));
        match request {
            Some(DaemonChannelRequest::SessionDeleted { id, session_id }) => (id, session_id),
            other => panic!(
                "expected sessionDeleted, got {other:?}; log: {}",
                log.path.display()
            ),
        }
    }
}

/// Answer request `id` as `origin`, the way the daemon does.
async fn answer(state: &AppState, origin: &'static str, id: &str, status: u16) -> StatusCode {
    let mut headers = origin_headers(origin);
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let body = serde_json::json!({"status": status, "body": null}).to_string();
    match direct_sessions::daemon_channel_answer(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(id.to_string()),
        headers,
        Body::from(body),
    )
    .await
    {
        Ok(response) => response.status(),
        Err(response) => response.status(),
    }
}

/// Wait until `origin` has `expected` unacknowledged deletions: the answer
/// is applied by the task that sent the request, shortly after the POST.
async fn settle_to(state: &AppState, origin: &str, expected: &[&str]) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let pending = unacknowledged(state, origin).await;
        if pending == expected || tokio::time::Instant::now() >= deadline {
            return pending;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A deletion while the origin's stream is live reaches it at once; its
/// `204` makes the hub forget the deletion; another origin hears nothing.
#[tokio::test]
async fn test_ni_m7_6_a_live_origin_is_told_at_the_deletion_and_its_204_is_kept() {
    let mut log = TestLog::new("live");
    let dir = tempfile::tempdir().unwrap();
    let state = server(dir.path()).await;
    register(&state, "s-live", ORIGIN).await;
    let mut stream = Stream::open(&state, ORIGIN).await;
    let mut other = Stream::open(&state, OTHER_ORIGIN).await;

    delete(&state, "s-live").await;
    let (id, session) = stream.expect_deleted(&mut log).await;
    assert_eq!(session, "s-live");
    assert_eq!(
        unacknowledged(&state, ORIGIN).await,
        vec!["s-live".to_string()],
        "kept until the origin answers"
    );
    assert_eq!(answer(&state, ORIGIN, &id, 204).await, StatusCode::OK);
    assert_eq!(
        settle_to(&state, ORIGIN, &[]).await,
        Vec::<String>::new(),
        "a 204 is the acknowledgement; log: {}",
        log.path.display()
    );
    assert!(
        other.next_request(Duration::from_secs(1)).await.is_none(),
        "another origin is not told"
    );
}

/// A deletion made while the origin is away is sent on its next stream; an
/// answer that is not `204` (a daemon that failed to delete, or one that
/// predates the kind) keeps it, so the stream after gets it again; once it
/// is acknowledged, later streams carry nothing.
#[tokio::test]
async fn test_ni_m7_6_an_unacknowledged_deletion_is_sent_on_every_new_stream() {
    let mut log = TestLog::new("resend");
    let dir = tempfile::tempdir().unwrap();
    let state = server(dir.path()).await;
    register(&state, "s-away", ORIGIN).await;
    delete(&state, "s-away").await;
    assert_eq!(
        unacknowledged(&state, ORIGIN).await,
        vec!["s-away".to_string()]
    );

    let mut first = Stream::open(&state, ORIGIN).await;
    let (id, session) = first.expect_deleted(&mut log).await;
    assert_eq!(session, "s-away");
    assert_eq!(answer(&state, ORIGIN, &id, 500).await, StatusCode::OK);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        unacknowledged(&state, ORIGIN).await,
        vec!["s-away".to_string()],
        "a 500 is not an acknowledgement"
    );
    drop(first);

    let mut second = Stream::open(&state, ORIGIN).await;
    let (id, session) = second.expect_deleted(&mut log).await;
    assert_eq!(session, "s-away", "sent again on the next stream");
    assert_eq!(answer(&state, ORIGIN, &id, 204).await, StatusCode::OK);
    assert_eq!(settle_to(&state, ORIGIN, &[]).await, Vec::<String>::new());
    drop(second);

    let mut third = Stream::open(&state, ORIGIN).await;
    assert!(
        third.next_request(Duration::from_secs(1)).await.is_none(),
        "an acknowledged deletion is not sent again"
    );
}

/// The unacknowledged deletions outlive the server: a restarted server over
/// the same database sends them on the origin's first stream.
#[tokio::test]
async fn test_ni_m7_6_unacknowledged_deletions_survive_a_restart() {
    let mut log = TestLog::new("restart");
    let dir = tempfile::tempdir().unwrap();
    {
        let state = server(dir.path()).await;
        register(&state, "s-before-restart", ORIGIN).await;
        delete(&state, "s-before-restart").await;
    }
    let restarted = server(dir.path()).await;
    let mut stream = Stream::open(&restarted, ORIGIN).await;
    let (id, session) = stream.expect_deleted(&mut log).await;
    assert_eq!(session, "s-before-restart");
    assert_eq!(answer(&restarted, ORIGIN, &id, 204).await, StatusCode::OK);
    assert_eq!(
        settle_to(&restarted, ORIGIN, &[]).await,
        Vec::<String>::new()
    );
}

/// A deletion whose row survives (the store refused the delete) is not told
/// to the origin: the server still holds the session, so the origin must not
/// delete its copy. The failed DELETE forgets the deletion it recorded, and a
/// retried DELETE that succeeds records and sends it.
#[tokio::test]
async fn test_ni_m7_6_a_delete_the_store_refused_is_not_told_to_the_origin() {
    let mut log = TestLog::new("refused-delete");
    let dir = tempfile::tempdir().unwrap();
    let state = server(dir.path()).await;
    register(&state, "s-refused", ORIGIN).await;
    // The store refuses to delete this row, as a failed write would.
    sqlx::query(
        "CREATE TRIGGER refuse_s_refused BEFORE DELETE ON sessions \
         WHEN old.id = 's-refused' BEGIN SELECT RAISE(ABORT, 'injected refusal'); END",
    )
    .execute(state.db.pool())
    .await
    .expect("install the refusal");
    let mut stream = Stream::open(&state, ORIGIN).await;

    let refused = sessions::delete_session(
        Extension(TenantContext::default()),
        Extension(TeamContext::new(TenantContext::default(), None)),
        State(state.clone()),
        Path("s-refused".to_string()),
        axum::body::Bytes::new(),
    )
    .await;
    log.record(format!(
        "refused DELETE: {:?}",
        refused.as_ref().err().map(ToString::to_string)
    ));
    assert!(refused.is_err(), "premise: the store refused the delete");
    assert!(
        unacknowledged(&state, ORIGIN).await.is_empty(),
        "a deletion whose row survives is forgotten; log: {}",
        log.path.display()
    );
    assert!(
        stream.next_request(Duration::from_secs(1)).await.is_none(),
        "the origin is not told; log: {}",
        log.path.display()
    );

    sqlx::query("DROP TRIGGER refuse_s_refused")
        .execute(state.db.pool())
        .await
        .expect("remove the refusal");
    delete(&state, "s-refused").await;
    let (id, session) = stream.expect_deleted(&mut log).await;
    assert_eq!(session, "s-refused", "the retried DELETE tells it");
    assert_eq!(answer(&state, ORIGIN, &id, 204).await, StatusCode::OK);
    assert_eq!(settle_to(&state, ORIGIN, &[]).await, Vec::<String>::new());
}
