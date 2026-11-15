// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the hub logs about the direct sessions daemons register with it
//! (`PUT /api/v1/sessions/{id}/direct`) and about their reverse streams
//! (`GET /api/v1/daemon-channel`).
//!
//! `specs/Logging-Guidelines.md` § Log Levels makes a session becoming known,
//! and its status changing, lifecycle events (INFO), and a refused request a
//! failure an operator must be able to see (WARN); § Sensitive Data Handling
//! keeps every credential out. These tests pin the events an operator greps
//! the hub's log for when a daemon says it registered a session the hub does
//! not list, and that no credential or operator text reaches that log.
//!
//! The handlers run against a real single-user server state (no mock): the
//! only stand-in is the test calling the handler functions directly instead
//! of over HTTP, which is the boundary these events are logged behind.
//!
//! Each test writes its tracing output to its own log file, asserts on that
//! file, and prints its path and size only on failure.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;

use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    DIRECT_SESSION_ORIGIN_HEADER, DirectSessionDaemon, DirectSessionOrigin,
    DirectSessionRegistration, SessionStatus, SessionView,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::direct_sessions;
use ah_rest_server::state::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};

struct TestLog {
    path: PathBuf,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-direct-session-logs-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        let subscriber = tracing_subscriber::fmt()
            .with_writer(Mutex::new(file))
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        Self {
            path,
            _guard: guard,
        }
    }

    fn contents(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap_or_default()
    }

    /// The logged lines that contain every one of `needles`.
    fn lines_with(&self, needles: &[&str]) -> Vec<String> {
        self.contents()
            .lines()
            .filter(|line| needles.iter().all(|needle| line.contains(needle)))
            .map(str::to_string)
            .collect()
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

/// A single-user server state with no session.
async fn empty_state(dir: &std::path::Path) -> AppState {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    let (state, _abort) = deps.into_state_with_abort_handles();
    state
}

fn from_origin(origin: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        DIRECT_SESSION_ORIGIN_HEADER,
        HeaderValue::from_str(origin).unwrap(),
    );
    headers
}

fn registration(status: SessionStatus, host: Option<&str>) -> DirectSessionRegistration {
    DirectSessionRegistration {
        agent: Some("claude".to_string()),
        agent_version: Some("2.1.3".to_string()),
        host: host.map(str::to_string),
        ..DirectSessionRegistration::bare(status)
    }
}

async fn register(
    state: &AppState,
    session_id: &str,
    headers: HeaderMap,
    registration: DirectSessionRegistration,
) -> StatusCode {
    let answer: Result<Response, Response> = direct_sessions::register_direct_session(
        Extension(TenantContext::default()),
        None,
        State(state.clone()),
        Path(session_id.to_string()),
        headers,
        Json(registration),
    )
    .await;
    match answer {
        Ok(response) | Err(response) => response.status(),
    }
}

/// A first registration is logged with what identifies the session and where
/// it came from: its origin device id, host, agent and status.
#[tokio::test]
async fn a_first_registration_is_logged_with_its_origin_host_agent_and_status() {
    let log = TestLog::new("first-registration");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    let status = register(
        &state,
        "s-first",
        from_origin("origin-a"),
        registration(SessionStatus::Running, Some("build-07")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let lines = log.lines_with(&["direct_session_registered", "session_id=s-first"]);
    assert_eq!(lines.len(), 1, "{lines:#?}");
    let line = &lines[0];
    assert!(line.contains(" INFO "), "{line}");
    for field in [
        "origin_device_id=origin-a",
        "host=build-07",
        "agent=claude",
        "status=running",
    ] {
        assert!(line.contains(field), "missing {field}: {line}");
    }
}

/// A re-registration that changes the status is logged at INFO with the
/// status it replaced; one that changes nothing is not logged at INFO, so a
/// daemon reconnecting with forty sessions does not flood the log.
#[tokio::test]
async fn a_status_change_is_logged_and_an_unchanged_re_registration_is_not() {
    let log = TestLog::new("status-change");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    for status in [
        SessionStatus::Running,
        SessionStatus::Running,
        SessionStatus::Completed,
    ] {
        let answer = register(
            &state,
            "s-status",
            from_origin("origin-a"),
            registration(status, Some("build-07")),
        )
        .await;
        assert!(answer.is_success(), "{answer}");
    }
    let updated: Vec<String> = log
        .lines_with(&["direct_session_updated", "session_id=s-status"])
        .into_iter()
        .filter(|line| line.contains(" INFO "))
        .collect();
    assert_eq!(updated.len(), 1, "only the status change: {updated:#?}");
    assert!(updated[0].contains("status=completed"), "{}", updated[0]);
    assert!(
        updated[0].contains("previous_status=running"),
        "{}",
        updated[0]
    );
    assert!(
        updated[0].contains("origin_device_id=origin-a"),
        "{}",
        updated[0]
    );
    let unchanged: Vec<String> = log
        .lines_with(&["direct_session_updated", "session_id=s-status"])
        .into_iter()
        .filter(|line| line.contains(" DEBUG "))
        .collect();
    assert_eq!(
        unchanged.len(),
        1,
        "the unchanged one at DEBUG: {unchanged:#?}"
    );
    assert!(
        unchanged[0].contains("previous_status=running"),
        "{}",
        unchanged[0]
    );
}

/// A session id is caller-controlled path text the handler accepts with a
/// newline in it; it is logged as `invalid`, so it cannot forge a log line.
#[tokio::test]
async fn a_session_id_that_could_forge_a_log_line_is_not_echoed() {
    let log = TestLog::new("log-injection");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    let forged = "s-evil\n2026-11-03T00:00:00Z  INFO forged: direct_session_registered";
    let status = register(
        &state,
        forged,
        from_origin("origin-a"),
        registration(SessionStatus::Running, Some("build-07")),
    )
    .await;
    // Whatever the handler answers, the id is not echoed.
    let _ = status;
    let contents = log.contents();
    assert!(!contents.contains("INFO forged"), "{contents}");
    assert!(!contents.contains("s-evil"), "{contents}");
    assert!(
        contents.lines().any(|line| line.contains("session_id=invalid")),
        "{contents}"
    );
}

/// A re-registration that no longer names the host an earlier one did erases
/// it from the hub's record (`runtime_config` rebuilds the workspace from the
/// current registration alone). That loss is a WARN naming the host lost.
#[tokio::test]
async fn a_re_registration_that_drops_a_known_host_warns() {
    let log = TestLog::new("host-dropped");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    for host in [Some("build-07"), None] {
        let answer = register(
            &state,
            "s-host",
            from_origin("origin-a"),
            registration(SessionStatus::Running, host),
        )
        .await;
        assert!(answer.is_success(), "{answer}");
    }
    let dropped = log.lines_with(&["direct_session_host_dropped", "session_id=s-host"]);
    assert_eq!(dropped.len(), 1, "{dropped:#?}");
    assert!(dropped[0].contains(" WARN "), "{}", dropped[0]);
    assert!(
        dropped[0].contains("previous_host=build-07"),
        "{}",
        dropped[0]
    );
    assert!(
        dropped[0].contains("origin_device_id=origin-a"),
        "{}",
        dropped[0]
    );
}

/// Every refused registration is logged at WARN with a reason an operator can
/// act on; before, each was answered to the daemon only.
#[tokio::test]
async fn each_refused_registration_is_logged_with_its_reason() {
    let log = TestLog::new("refusals");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;

    // No origin header.
    let status = register(
        &state,
        "s-no-origin",
        HeaderMap::new(),
        registration(SessionStatus::Running, None),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A session id that is a path component the recordings tree refuses.
    let status = register(
        &state,
        "..",
        from_origin("origin-a"),
        registration(SessionStatus::Running, None),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A registration that does not validate (an over-long host).
    let status = register(
        &state,
        "s-invalid",
        from_origin("origin-a"),
        registration(SessionStatus::Running, Some(&"h".repeat(10_000))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Registered by one machine, then claimed by another.
    let status = register(
        &state,
        "s-claimed",
        from_origin("origin-a"),
        registration(SessionStatus::Running, None),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let status = register(
        &state,
        "s-claimed",
        from_origin("origin-b"),
        registration(SessionStatus::Running, None),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let refused = |needles: &[&str]| {
        let mut all = vec!["direct_session_registration_refused"];
        all.extend_from_slice(needles);
        let lines = log.lines_with(&all);
        assert_eq!(lines.len(), 1, "{needles:?}: {lines:#?}");
        assert!(lines[0].contains(" WARN "), "{}", lines[0]);
        lines[0].clone()
    };
    refused(&["session_id=s-no-origin", "reason=missing_origin"]);
    refused(&["reason=invalid_session_id", "origin_device_id=origin-a"]);
    let invalid = refused(&["session_id=s-invalid", "reason=invalid_registration"]);
    assert!(
        invalid.contains("detail=host must be"),
        "the rule is named: {invalid}"
    );
    assert!(
        !invalid.contains("hhhhhhhh"),
        "the value is not echoed: {invalid}"
    );
    let conflict = refused(&["session_id=s-claimed", "reason=origin_mismatch"]);
    assert!(conflict.contains("origin_device_id=origin-b"), "{conflict}");
    assert!(
        conflict.contains("registered_origin=origin-a"),
        "{conflict}"
    );
}

/// A daemon's reverse stream opening and closing are both logged with the
/// origin that holds it, so "is this machine's daemon connected to the hub"
/// is answered from the log.
#[tokio::test]
async fn a_reverse_stream_open_and_close_are_logged_with_its_origin() {
    let log = TestLog::new("reverse-stream");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    let response = direct_sessions::daemon_channel_stream(
        Extension(TenantContext::default()),
        State(state.clone()),
        from_origin("origin-a"),
    )
    .await
    .unwrap_or_else(|refusal| panic!("refused: {}", refusal.status()));
    let opened = log.lines_with(&["daemon_channel_opened", "origin_device_id=origin-a"]);
    assert_eq!(opened.len(), 1, "{opened:#?}");
    assert!(opened[0].contains(" INFO "), "{}", opened[0]);
    assert!(opened[0].contains("generation="), "{}", opened[0]);
    drop(response);
    let closed = log.lines_with(&["daemon_channel_closed", "origin_device_id=origin-a"]);
    assert_eq!(closed.len(), 1, "{closed:#?}");
    assert!(closed[0].contains(" INFO "), "{}", closed[0]);
    assert!(closed[0].contains("lived_ms="), "{}", closed[0]);
}

/// No credential and no operator text reaches the hub's log: not a token
/// pasted into a session's description, not the description itself, and not
/// the request's bearer token. (The handler is called directly, so the
/// bearer canary guards against the handler logging its headers; the
/// authentication middleware's own logging is not exercised here.)
#[tokio::test]
async fn the_registration_log_never_carries_a_credential_or_the_description() {
    const BEARER: &str = "ahpx_canary0123456789abcdef";
    const PASTED: &str = "ahps_canary0123456789abcdef";
    const DESCRIPTION: &str = "triage the canary build";
    let log = TestLog::new("no-credentials");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    let mut headers = from_origin("origin-a");
    headers.insert(
        axum::http::header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {BEARER}")).unwrap(),
    );
    for status in [SessionStatus::Running, SessionStatus::Completed] {
        let mut sent = registration(status, Some("build-07"));
        sent.description = Some(format!("{DESCRIPTION} {PASTED}"));
        let answer = register(&state, "s-secret", headers.clone(), sent).await;
        assert!(answer.is_success(), "{answer}");
    }
    // A refusal too: the conflict path.
    let answer = register(
        &state,
        "s-secret",
        {
            let mut other = headers.clone();
            other.insert(
                DIRECT_SESSION_ORIGIN_HEADER,
                HeaderValue::from_static("origin-b"),
            );
            other
        },
        registration(SessionStatus::Running, None),
    )
    .await;
    assert_eq!(answer, StatusCode::CONFLICT);
    let contents = log.contents();
    assert!(
        contents.contains("direct_session_registered"),
        "the registration was logged"
    );
    assert!(
        !contents.contains(BEARER),
        "the bearer token reached the log"
    );
    assert!(!contents.contains(PASTED), "a pasted token reached the log");
    assert!(
        !contents.contains(DESCRIPTION),
        "the description reached the log"
    );
    assert!(
        !contents.contains("ahpx_"),
        "an ahpx_ token reached the log"
    );
    assert!(
        !contents.contains("ahps_"),
        "an ahps_ token reached the log"
    );
}

fn daemon(version: &str, commit: Option<&str>, instance: &str) -> DirectSessionDaemon {
    DirectSessionDaemon {
        version: Some(version.to_string()),
        commit: commit.map(str::to_string),
        instance: Some(instance.to_string()),
    }
}

/// The session as `GET /api/v1/sessions/{id}` answers it.
async fn view_of(state: &AppState, session_id: &str) -> SessionView {
    ah_rest_server::handlers::sessions::get_session(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(session_id.to_string()),
    )
    .await
    .expect("the session reads back")
    .0
}

/// The hub logs which daemon registered a session and shows it in the
/// session's `origin` (Fleet-Observability.md D6, operator decision of
/// 2026-11-04), so a session a stale worktree daemon records is visible from
/// the hub.
#[tokio::test]
async fn a_registration_logs_and_shows_the_daemon_that_sent_it() {
    let log = TestLog::new("daemon-registered");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    let sent = daemon(
        "0.6.16-dev+3c6591578f",
        Some("3c6591578f8a0e2b9d1c4f7a6e5b3d2c1a0f9e8d"),
        "agent-harbor-db613607",
    );
    let status = register(
        &state,
        "s-daemon",
        from_origin("origin-a"),
        DirectSessionRegistration {
            daemon: sent.clone(),
            ..registration(SessionStatus::Running, Some("build-07"))
        },
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let lines = log.lines_with(&["direct_session_registered", "session_id=s-daemon"]);
    assert_eq!(lines.len(), 1, "{lines:#?}");
    for field in [
        "daemon_version=0.6.16-dev+3c6591578f",
        "daemon_commit=3c6591578f8a0e2b9d1c4f7a6e5b3d2c1a0f9e8d",
        "daemon_instance=agent-harbor-db613607",
    ] {
        assert!(lines[0].contains(field), "missing {field}: {}", lines[0]);
    }
    let view = view_of(&state, "s-daemon").await;
    assert_eq!(
        view.origin,
        Some(DirectSessionOrigin { daemon: sent }),
        "the hub shows the daemon"
    );
    let json = serde_json::to_value(&view).expect("serialize the view");
    assert_eq!(
        json["origin"]["daemonInstance"], "agent-harbor-db613607",
        "{json}"
    );
}

/// A session handed to another daemon of the machine — the primary daemon
/// after an upgrade replaced a worktree one — is logged at INFO with the
/// daemon it replaced, and the hub shows the new one.
#[tokio::test]
async fn a_change_of_daemon_is_logged_with_the_daemon_it_replaced() {
    let log = TestLog::new("daemon-changed");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    for sent in [
        daemon("0.6.15", None, "agent-harbor-db613607"),
        daemon("0.6.15", None, "agent-harbor-db613607"),
        daemon("0.6.16", None, "primary"),
    ] {
        let answer = register(
            &state,
            "s-handover",
            from_origin("origin-a"),
            DirectSessionRegistration {
                daemon: sent,
                ..registration(SessionStatus::Running, Some("build-07"))
            },
        )
        .await;
        assert!(answer.is_success(), "{answer}");
    }
    let updated: Vec<String> = log
        .lines_with(&["direct_session_updated", "session_id=s-handover"])
        .into_iter()
        .filter(|line| line.contains(" INFO "))
        .collect();
    assert_eq!(updated.len(), 1, "only the change of daemon: {updated:#?}");
    for field in [
        "daemon_version=0.6.16",
        "previous_daemon_version=0.6.15",
        "daemon_instance=primary",
        "previous_daemon_instance=agent-harbor-db613607",
    ] {
        assert!(
            updated[0].contains(field),
            "missing {field}: {}",
            updated[0]
        );
    }
    let view = view_of(&state, "s-handover").await;
    assert_eq!(
        view.origin.map(|origin| origin.daemon),
        Some(daemon("0.6.16", None, "primary"))
    );
}

/// A daemon from before D6 names no daemon: the hub logs that as not
/// reported and still shows an `origin`, empty, so the session reads as
/// recorded by an older daemon.
#[tokio::test]
async fn a_daemon_that_names_nothing_is_shown_as_not_reported() {
    let log = TestLog::new("daemon-not-reported");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    let status = register(
        &state,
        "s-old-daemon",
        from_origin("origin-a"),
        registration(SessionStatus::Running, None),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let line = log
        .lines_with(&["direct_session_registered", "session_id=s-old-daemon"])
        .remove(0);
    for field in [
        "daemon_version=not reported",
        "daemon_commit=not reported",
        "daemon_instance=not reported",
    ] {
        assert!(line.contains(field), "missing {field}: {line}");
    }
    let view = view_of(&state, "s-old-daemon").await;
    assert_eq!(view.origin, Some(DirectSessionOrigin::default()));
}

/// A daemon field that breaks its rule is refused like any other: `400`,
/// logged with the rule it broke and never the value sent, so a path a
/// daemon might send is not written to the hub's log either.
#[tokio::test]
async fn an_invalid_daemon_field_is_refused_without_echoing_it() {
    let log = TestLog::new("daemon-refused");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    let status = register(
        &state,
        "s-bad-daemon",
        from_origin("origin-a"),
        DirectSessionRegistration {
            daemon: daemon("0.6.16", None, "/home/someone/agent-harbor"),
            ..registration(SessionStatus::Running, Some("build-07"))
        },
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let refused = log.lines_with(&["session_id=s-bad-daemon", "reason=invalid_registration"]);
    assert_eq!(refused.len(), 1, "{refused:#?}");
    assert!(
        refused[0].contains("detail=daemonInstance must be"),
        "{}",
        refused[0]
    );
    assert!(
        !log.contents().contains("/home/someone"),
        "the value is not echoed"
    );
}

/// A daemon whose commit alone changed (a release build of another commit
/// with the same version) is logged at INFO with both commits, so the line
/// shows what changed.
#[tokio::test]
async fn a_change_of_commit_alone_is_logged_with_both_commits() {
    let log = TestLog::new("daemon-commit-changed");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    for commit in ["1111111111aa", "2222222222bb"] {
        let answer = register(
            &state,
            "s-commit",
            from_origin("origin-a"),
            DirectSessionRegistration {
                daemon: daemon("0.6.16", Some(commit), "primary"),
                ..registration(SessionStatus::Running, Some("build-07"))
            },
        )
        .await;
        assert!(answer.is_success(), "{answer}");
    }
    let updated: Vec<String> = log
        .lines_with(&["direct_session_updated", "session_id=s-commit"])
        .into_iter()
        .filter(|line| line.contains(" INFO "))
        .collect();
    assert_eq!(updated.len(), 1, "{updated:#?}");
    assert!(
        updated[0].contains("daemon_commit=2222222222bb"),
        "{}",
        updated[0]
    );
    assert!(
        updated[0].contains("previous_daemon_commit=1111111111aa"),
        "{}",
        updated[0]
    );
}

/// A session the hub recorded before it kept the registering daemon has no
/// `origin` until its daemon registers it again, and that re-registration is
/// not logged as a change of daemon: nothing says the daemon changed, so a
/// hub upgrade does not log every live session at INFO.
#[tokio::test]
async fn a_record_from_before_the_hub_kept_the_daemon_is_not_a_change() {
    let log = TestLog::new("daemon-hub-upgrade");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    let sent = DirectSessionRegistration {
        daemon: daemon("0.6.16", None, "primary"),
        ..registration(SessionStatus::Running, Some("build-07"))
    };
    let first = register(&state, "s-upgrade", from_origin("origin-a"), sent.clone()).await;
    assert_eq!(first, StatusCode::CREATED);
    // The record as a hub from before D6 wrote it: no `origin` key.
    let tenant = TenantContext::default();
    let store = ah_local_db::SessionStore::for_database(&state.db, &tenant);
    let record = store.get("s-upgrade").await.unwrap().expect("the record");
    let mut config: serde_json::Value =
        serde_json::from_str(record.runtime_config.as_deref().unwrap()).unwrap();
    config.as_object_mut().unwrap().remove("origin");
    store.update_runtime_config("s-upgrade", &config.to_string()).await.unwrap();
    assert_eq!(view_of(&state, "s-upgrade").await.origin, None);
    let again = register(&state, "s-upgrade", from_origin("origin-a"), sent).await;
    assert!(again.is_success(), "{again}");
    let info: Vec<String> = log
        .lines_with(&["direct_session_updated", "session_id=s-upgrade"])
        .into_iter()
        .filter(|line| line.contains(" INFO "))
        .collect();
    assert!(info.is_empty(), "not a change: {info:#?}");
    assert_eq!(
        view_of(&state, "s-upgrade").await.origin.map(|origin| origin.daemon),
        Some(daemon("0.6.16", None, "primary"))
    );
}

/// Append `body` to `session_id`'s recording as `headers` send it.
async fn append(state: &AppState, session_id: &str, headers: HeaderMap, body: &[u8]) -> StatusCode {
    let answer = ah_rest_server::handlers::recording::append_recording(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(session_id.to_string()),
        None,
        headers,
        axum::body::Bytes::copy_from_slice(body),
    )
    .await;
    match answer {
        Ok(_) => StatusCode::OK,
        Err(response) => response.status(),
    }
}

/// A refused recording append is logged at WARN as `recording_append_refused`
/// with the session, the status it was answered and why
/// (Fleet-Observability.md § 3.3): here an unknown session and a body that is
/// not a frame buffer. The refusals already logged under their own names (a
/// wrong origin, `direct_session_upload_refused`) are not logged twice.
#[tokio::test]
async fn a_refused_recording_append_is_logged_with_its_reason() {
    let log = TestLog::new("append-refused");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;

    let unknown = append(&state, "sess-unknown", from_origin("origin-a"), b"").await;
    assert_eq!(unknown, StatusCode::NOT_FOUND);

    assert_eq!(
        register(
            &state,
            "sess-append",
            from_origin("origin-a"),
            registration(SessionStatus::Running, None)
        )
        .await,
        StatusCode::CREATED
    );
    let mut garbage = from_origin("origin-a");
    garbage.insert(
        "content-type",
        HeaderValue::from_static("application/vnd.ah.ahr-frames"),
    );
    let framing = append(
        &state,
        "sess-append",
        garbage,
        b"\xff\xff\xff\xff not frames",
    )
    .await;
    assert_eq!(framing, StatusCode::BAD_REQUEST);

    let wrong_origin = append(&state, "sess-append", from_origin("origin-b"), b"").await;
    assert_eq!(wrong_origin, StatusCode::FORBIDDEN);

    let refused = log.lines_with(&[" WARN ", "event=\"recording_append_refused\""]);
    assert_eq!(
        refused.len(),
        2,
        "{refused:#?}; log: {}",
        log.path.display()
    );
    for (line, fields) in refused.iter().zip([
        [
            "session_id=sess-unknown",
            "status=404",
            "reason=\"unknown_session\"",
        ],
        ["session_id=sess-append", "status=400", "reason=\"framing\""],
    ]) {
        for field in fields {
            assert!(line.contains(field), "{field} missing: {line}");
        }
    }
}

/// A refused append's session id comes from the request path: one that could
/// forge a log line, or that looks like a token, is logged as `invalid`
/// (Fleet-Observability.md § 3.1).
#[tokio::test]
async fn a_refused_append_does_not_echo_a_forging_session_id() {
    let log = TestLog::new("append-forged-id");
    let dir = tempfile::tempdir().unwrap();
    let state = empty_state(dir.path()).await;
    let forged = "x\n2026-11-07T00:00:00Z  INFO event=\"forged\"";
    let status = append(&state, forged, from_origin("origin-a"), b"").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let refused = log.lines_with(&["event=\"recording_append_refused\""]);
    assert_eq!(refused.len(), 1, "{refused:#?}");
    assert!(refused[0].contains("session_id=invalid"), "{}", refused[0]);
    // Other hub logs still echo a path session id raw (issues/
    // 2026-11-07-the-hub-logs-request-path-session-ids-raw-so-a-request-can-forge-a-log-line.org);
    // this event does not.
    assert!(!refused[0].contains("forged"), "{}", refused[0]);
}
