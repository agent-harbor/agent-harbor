// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-Hosted-Fleet M20: a direct session's files, one file's metadata, its
//! raw content and its per-file diff are asked of the session's origin over
//! the daemon's reverse stream (`specs/Auto-Daemonization.md` § Daemon as
//! local proxy, item 6; `specs/REST-Service/API.md` `GET
//! /api/v1/daemon-channel`), exactly as its diff is.
//!
//! The handlers run against a real single-user server state; the daemon is
//! played by the test, which holds the origin's reverse stream through
//! [`DaemonChannels::open`] and answers each request the way the daemon's own
//! handlers would. The end-to-end path (a real hub, a real host daemon, the
//! CLI through `--server`) is measured in
//! `crates/ah-cli/tests/direct_sessions_reach_hub_m20.rs`.
//!
//! Each test writes one log and prints its path and size only on failure.

use std::io::Write as _;
use std::path::PathBuf;

use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    DIRECT_SESSION_ORIGIN_HEADER, DaemonDiffAnswer, DaemonFileContent, DirectSessionRegistration,
    ListSessionFilesQuery, ListSessionFilesResponse, SessionFileDiffQuery, SessionFileDiffResponse,
    SessionFileMetadata, SessionFileQuery, SessionStatus, SnapshotReference,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::daemon_channel::{DaemonChannelRequest, OpenedChannel};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::{direct_sessions, sessions, sharing::ShareTokenQuery};
use ah_rest_server::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};
use base64::Engine as _;

const SESSION: &str = "direct-files-session";
const ORIGIN: &str = "origin-device";

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-direct-session-files-{name}-{}.log",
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

/// A single-user server state holding [`SESSION`] as a direct session
/// registered from [`ORIGIN`].
async fn state_with_direct_session(dir: &std::path::Path) -> AppState {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    let (state, _abort) = deps.into_state_with_abort_handles();
    let mut headers = HeaderMap::new();
    headers.insert(
        DIRECT_SESSION_ORIGIN_HEADER,
        HeaderValue::from_static(ORIGIN),
    );
    let registered = direct_sessions::register_direct_session(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(SESSION.to_string()),
        headers,
        Json(DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            status: SessionStatus::Running,
            started_at: None,
            ended_at: None,
        }),
    )
    .await
    .unwrap_or_else(|refusal| panic!("registration refused: {}", refusal.status()));
    assert_eq!(registered.status(), StatusCode::CREATED);
    state
}

fn org() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

fn snapshot(id: &str) -> SnapshotReference {
    SnapshotReference {
        kind: "snapshot".to_string(),
        id: id.to_string(),
        content_id: format!("ah1s:{id}"),
    }
}

fn metadata(path: &str) -> SessionFileMetadata {
    SessionFileMetadata {
        path: path.to_string(),
        old_path: None,
        status: "modified".to_string(),
        lines_added: 1,
        lines_removed: 0,
        binary: false,
        size_bytes: Some(22),
        content_type: Some("text/plain".to_string()),
        session_id: SESSION.to_string(),
        base_snapshot: snapshot("base"),
        snapshot: snapshot("head"),
    }
}

/// Take the next request off the origin's stream, answer it `status` with
/// `body`, and hand the request back for inspection.
async fn answer_next(
    state: &AppState,
    opened: &mut OpenedChannel,
    status: u16,
    body: serde_json::Value,
) -> DaemonChannelRequest {
    let request = tokio::time::timeout(std::time::Duration::from_secs(10), opened.requests.recv())
        .await
        .expect("the hub asks the origin")
        .expect("the stream stays open");
    let id = match &request {
        DaemonChannelRequest::Files { id, .. }
        | DaemonChannelRequest::FileMetadata { id, .. }
        | DaemonChannelRequest::FileContent { id, .. }
        | DaemonChannelRequest::FileDiff { id, .. } => id.clone(),
        other => panic!("unexpected request {other:?}"),
    };
    assert!(state.daemon_channels.answer_json(
        &org(),
        ORIGIN,
        &id,
        DaemonDiffAnswer { status, body }
    ));
    request
}

async fn body_bytes(response: Response) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the response body")
        .to_vec()
}

async fn body_json(response: Response) -> serde_json::Value {
    serde_json::from_slice(&body_bytes(response).await).expect("a JSON body")
}

async fn list_files(state: AppState, query: ListSessionFilesQuery) -> Response {
    sessions::list_session_files(
        Extension(TenantContext::default()),
        State(state),
        Path(SESSION.to_string()),
        Query(query),
        Query(ShareTokenQuery::default()),
    )
    .await
    .unwrap_or_else(axum::response::IntoResponse::into_response)
}

async fn file_metadata(state: AppState, path: &str) -> Response {
    sessions::get_session_file_metadata(
        Extension(TenantContext::default()),
        State(state),
        Path((SESSION.to_string(), path.to_string())),
        Query(SessionFileQuery::default()),
    )
    .await
    .unwrap_or_else(axum::response::IntoResponse::into_response)
}

async fn file_content(state: AppState, path: &str, headers: HeaderMap) -> Response {
    sessions::read_session_file_content(
        Extension(TenantContext::default()),
        State(state),
        Path((SESSION.to_string(), path.to_string())),
        Query(SessionFileQuery::default()),
        Query(ShareTokenQuery::default()),
        headers,
    )
    .await
    .unwrap_or_else(axum::response::IntoResponse::into_response)
}

async fn file_diff(state: AppState, path: &str, query: SessionFileDiffQuery) -> Response {
    sessions::get_session_file_diff(
        Extension(TenantContext::default()),
        State(state),
        Path((SESSION.to_string(), path.to_string())),
        Query(query),
        Query(ShareTokenQuery::default()),
    )
    .await
    .unwrap_or_else(axum::response::IntoResponse::into_response)
}

/// The file list is the origin's, for the query the client sent: filters and
/// pagination reach the origin unchanged, and its answer is relayed as is.
#[tokio::test]
async fn a_direct_sessions_file_list_is_asked_of_its_origin_with_the_clients_query() {
    let mut log = TestLog::new("list");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    let query = ListSessionFilesQuery {
        status: Some("modified,added".to_string()),
        path: Some("src/*".to_string()),
        snapshot_id: None,
        page: Some(2),
        per_page: Some(1),
    };
    let asked = tokio::spawn(list_files(state.clone(), query.clone()));
    let answer = ListSessionFilesResponse {
        items: vec![metadata("src/lib.rs")],
        total: 2,
        page: 2,
        per_page: 1,
        next_page: None,
        base_snapshot: snapshot("base"),
        snapshot: snapshot("head"),
    };
    let request = answer_next(
        &state,
        &mut opened,
        200,
        serde_json::to_value(&answer).unwrap(),
    )
    .await;
    log.record(format!(
        "request: {}",
        serde_json::to_string(&request).unwrap()
    ));
    let DaemonChannelRequest::Files {
        session_id,
        query: sent,
        ..
    } = request
    else {
        panic!("expected a files request, got {request:?}");
    };
    assert_eq!(session_id, SESSION);
    assert_eq!(sent, query);

    let response = asked.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    log.record(format!("relayed: {body}"));
    assert_eq!(body, serde_json::to_value(&answer).unwrap());
}

/// The origin's refusal is the client's: status and body relayed, never
/// replaced by the hub's own (Git-baseline) answer.
#[tokio::test]
async fn the_origins_refusal_is_relayed_as_it_is() {
    let mut log = TestLog::new("refusal");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    let refusal = serde_json::json!({"type": "not_found", "detail": "said by the origin"});
    let asked = tokio::spawn(list_files(state.clone(), ListSessionFilesQuery::default()));
    answer_next(&state, &mut opened, 404, refusal.clone()).await;
    let response = asked.await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = body_json(response).await;
    log.record(format!("relayed: {body}"));
    assert_eq!(body, refusal);

    let asked = tokio::spawn(file_content(state.clone(), "gone.txt", HeaderMap::new()));
    answer_next(&state, &mut opened, 404, refusal.clone()).await;
    let response = asked.await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_json(response).await, refusal);
}

/// An origin still capturing the session's changes answers `503
/// inspection_in_progress`; the client gets that answer, its retry delay
/// back in `Retry-After` included, the same through the hub as on the
/// origin (`specs/CLI/session.md` § "ah session files/file/diff").
#[tokio::test]
async fn an_origins_capture_in_progress_is_relayed_with_its_retry_after() {
    let mut log = TestLog::new("in-progress");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    let in_progress = serde_json::json!({
        "type": "https://docs.example.com/errors/inspection-in-progress",
        "title": "Inspection In Progress",
        "status": 503,
        "detail": "the session's changes are still being captured; retry shortly",
        "code": "inspection_in_progress",
        "retryAfterSeconds": 5,
    });
    let asked = tokio::spawn(list_files(state.clone(), ListSessionFilesQuery::default()));
    answer_next(&state, &mut opened, 503, in_progress.clone()).await;
    let response = asked.await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let retry_after = response.headers().get(axum::http::header::RETRY_AFTER).cloned();
    let body = body_json(response).await;
    log.record(format!("relayed: {retry_after:?} {body}"));
    assert_eq!(body, in_progress);
    assert_eq!(
        retry_after.as_ref().and_then(|value| value.to_str().ok()),
        Some("5"),
        "the origin's retry delay must reach the client; log {}",
        log.path.display()
    );

    let asked = tokio::spawn(file_diff(
        state.clone(),
        "notes.txt",
        SessionFileDiffQuery::default(),
    ));
    answer_next(&state, &mut opened, 503, in_progress.clone()).await;
    let response = asked.await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(response.headers().contains_key(axum::http::header::RETRY_AFTER));
    assert_eq!(body_json(response).await, in_progress);
}

/// One file's metadata and per-file diff come from the origin, for the path
/// (and diff context) the client asked about.
#[tokio::test]
async fn one_files_metadata_and_diff_are_asked_of_the_origin() {
    let mut log = TestLog::new("metadata-and-diff");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    let asked = tokio::spawn(file_metadata(state.clone(), "src/lib.rs"));
    let answer = metadata("src/lib.rs");
    let request = answer_next(
        &state,
        &mut opened,
        200,
        serde_json::to_value(&answer).unwrap(),
    )
    .await;
    log.record(format!(
        "request: {}",
        serde_json::to_string(&request).unwrap()
    ));
    assert!(
        matches!(&request, DaemonChannelRequest::FileMetadata { session_id, path, .. }
            if session_id == SESSION && path == "src/lib.rs"),
        "{request:?}"
    );
    let response = asked.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await,
        serde_json::to_value(&answer).unwrap()
    );

    let query = SessionFileDiffQuery {
        snapshot_id: None,
        context: Some(5),
    };
    let asked = tokio::spawn(file_diff(state.clone(), "src/lib.rs", query.clone()));
    let answer = SessionFileDiffResponse {
        path: "src/lib.rs".to_string(),
        old_path: None,
        status: "modified".to_string(),
        diff: "@@ -1 +1,2 @@\n base\n+changed-on-the-origin\n".to_string(),
        lines_added: 1,
        lines_removed: 0,
        binary: false,
        context_lines: 5,
        session_id: SESSION.to_string(),
        base_snapshot: snapshot("base"),
        snapshot: snapshot("head"),
    };
    let request = answer_next(
        &state,
        &mut opened,
        200,
        serde_json::to_value(&answer).unwrap(),
    )
    .await;
    log.record(format!(
        "request: {}",
        serde_json::to_string(&request).unwrap()
    ));
    assert!(
        matches!(&request, DaemonChannelRequest::FileDiff { session_id, path, query: sent, .. }
            if session_id == SESSION && path == "src/lib.rs" && sent == &query),
        "{request:?}"
    );
    let response = asked.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await,
        serde_json::to_value(&answer).unwrap()
    );
}

/// Raw content crosses the JSON channel base64-encoded and reaches the client
/// byte for byte, with the origin's content type; a `Range` is served by the
/// hub from those bytes.
#[tokio::test]
async fn raw_content_reaches_the_client_byte_for_byte_and_honours_a_range() {
    let mut log = TestLog::new("content");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    let bytes: &[u8] = b"\x00\x01\xff\xfe\x80not-utf8\xc3\x28\n";
    let content = DaemonFileContent {
        path: "blob.bin".to_string(),
        snapshot_id: "head".to_string(),
        content_type: "application/octet-stream".to_string(),
        bytes_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
    };

    let asked = tokio::spawn(file_content(state.clone(), "blob.bin", HeaderMap::new()));
    let request = answer_next(
        &state,
        &mut opened,
        200,
        serde_json::to_value(&content).unwrap(),
    )
    .await;
    log.record(format!(
        "request: {}",
        serde_json::to_string(&request).unwrap()
    ));
    assert!(
        matches!(&request, DaemonChannelRequest::FileContent { session_id, path, .. }
            if session_id == SESSION && path == "blob.bin"),
        "{request:?}"
    );
    let response = asked.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "application/octet-stream"
    );
    assert_eq!(response.headers()["x-ah-file-path"], "blob.bin");
    assert_eq!(body_bytes(response).await, bytes);

    let mut range = HeaderMap::new();
    range.insert("range", HeaderValue::from_static("bytes=2-4"));
    let asked = tokio::spawn(file_content(state.clone(), "blob.bin", range));
    answer_next(
        &state,
        &mut opened,
        200,
        serde_json::to_value(&content).unwrap(),
    )
    .await;
    let response = asked.await.unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(body_bytes(response).await, &bytes[2..=4]);
}

/// With no reverse stream from the origin every one of them answers `503
/// origin_unreachable` at once, as the diff does.
#[tokio::test]
async fn without_the_origins_stream_each_answers_origin_unreachable() {
    let mut log = TestLog::new("unreachable");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;

    let responses = [
        list_files(state.clone(), ListSessionFilesQuery::default()).await,
        file_metadata(state.clone(), "a.txt").await,
        file_content(state.clone(), "a.txt", HeaderMap::new()).await,
        file_diff(state.clone(), "a.txt", SessionFileDiffQuery::default()).await,
    ];
    for response in responses {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = body_json(response).await;
        log.record(format!("answered: {body}"));
        assert_eq!(body["code"], "origin_unreachable");
    }
}
