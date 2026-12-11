// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! A deleted session stays deleted on a single-user server that keeps no
//! recordings directory (`specs/REST-Service/API.md` § `DELETE
//! /api/v1/sessions/{id}`: "a deleted session leaves every channel";
//! `issues/2026-12-05-a-deleted-session-comes-back-on-a-server-without-a-recordings-directory.org`).
//!
//! Such a server found a session it no longer held by its stored events (the
//! legacy path of `require_tenant_session`), and the deletion left those
//! events behind, so `GET /api/v1/sessions/{id}` answered `200` with the
//! deleted session again. The deletion now removes them with the session:
//!
//! - **Gone at once.** After `DELETE`, the detail answers `404` and the list
//!   no longer holds the session.
//! - **Late events are dropped.** An event appended for the session after
//!   its deletion (an agent still flushing) is not stored.
//! - **Gone after a restart.** A server started over the same database
//!   answers `404` too: nothing of the session is left to rebuild it from.
//! - **Not registered again.** A direct session's origin that registers the
//!   deleted session again is refused with `410 Gone`, after a restart too.
//! - **Only that session.** Another session's detail and events are kept.
//!
//! # Mocks
//!
//! None but the task controller: a real server over real HTTP on a real
//! SQLite database, with no recordings directory.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use ah_rest_api_contract::{SessionAgentQuestionKind, SessionEvent, SessionStatus};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::Value;

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
    started: std::time::Instant,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-deleted-session-stays-deleted");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self {
            path,
            file,
            started: std::time::Instant::now(),
        }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(
            self.file,
            "[{:>6} ms] {}",
            self.started.elapsed().as_millis(),
            message.as_ref()
        );
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A single-user server with no recordings directory, and its API key.
struct Server {
    harness: RestHarness,
    key: String,
    client: reqwest::Client,
}

fn config(key: &str) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(key.to_string()),
        jwt_secret: Some(format!("deleted-secret-{}", uuid::Uuid::new_v4().simple())),
        deployment_mode: DeploymentMode::SingleUser,
        recordings_dir: None,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    }
}

impl Server {
    async fn start() -> Self {
        let key = format!("deleted-key-{}", uuid::Uuid::new_v4().simple());
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config(&key)).await;
        Self::of(harness, key)
    }

    /// Another server over this one's database, as after a restart.
    async fn start_over(&self) -> Self {
        let harness = RestHarness::start_with_config_and_database(
            Arc::new(TestTaskController::new()),
            config(&self.key),
            self.harness.db.clone(),
        )
        .await;
        Self::of(harness, self.key.clone())
    }

    fn of(harness: RestHarness, key: String) -> Self {
        Self {
            harness,
            key,
            client: reqwest::Client::new(),
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}/api/v1{path}", self.harness.rest_url))
            .header("authorization", format!("ApiKey {}", self.key))
    }

    /// A running session with a question in its stored events.
    async fn session_with_events(&self, text: &str) -> String {
        let store = &self.harness.session_store;
        let session_id = store
            .create_session(&RestHarness::sample_task_request())
            .await
            .expect("create a session")
            .into_iter()
            .next()
            .expect("a session");
        let mut session = store.get_session(&session_id).await.expect("read").expect("the session");
        session.session.status = SessionStatus::Running;
        store.update_session(&session_id, &session).await.expect("run it");
        store
            .add_session_event(
                &session_id,
                SessionEvent::agent_question(
                    "q-1",
                    SessionAgentQuestionKind::FreeForm,
                    text,
                    &[],
                    u64::try_from(chrono::Utc::now().timestamp_millis()).expect("now"),
                ),
            )
            .await
            .expect("the question");
        session_id
    }

    async fn detail(&self, session_id: &str) -> StatusCode {
        self.request(reqwest::Method::GET, &format!("/sessions/{session_id}"))
            .send()
            .await
            .expect("GET the session")
            .status()
    }

    async fn listed(&self) -> Vec<String> {
        let response = self
            .request(reqwest::Method::GET, "/sessions")
            .send()
            .await
            .expect("GET /sessions");
        assert_eq!(response.status(), StatusCode::OK, "GET /sessions");
        let body = response.json::<Value>().await.expect("JSON");
        let items = body["items"].as_array().or_else(|| body.as_array()).expect("a session list");
        items
            .iter()
            .filter_map(|session| session["id"].as_str().map(str::to_string))
            .collect()
    }
}

#[tokio::test]
async fn a_deleted_session_is_not_found_again_without_a_recordings_directory() {
    let mut log = TestLog::new("deleted_without_recordings");
    let server = Server::start().await;
    let deleted = server.session_with_events("Which color?").await;
    let kept = server.session_with_events("Which branch?").await;
    log.line(format!("sessions: deleted={deleted} kept={kept}"));

    // Negative control: both are found before the deletion.
    assert_eq!(
        server.detail(&deleted).await,
        StatusCode::OK,
        "found before its deletion"
    );
    assert_eq!(server.detail(&kept).await, StatusCode::OK);

    let response = server
        .request(reqwest::Method::DELETE, &format!("/sessions/{deleted}"))
        .send()
        .await
        .expect("delete");
    log.line(format!("DELETE: {}", response.status()));
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "DELETE /sessions/{deleted}"
    );

    let after = server.detail(&deleted).await;
    log.line(format!("GET after the deletion: {after}"));
    assert_eq!(
        after,
        StatusCode::NOT_FOUND,
        "a deleted session is not found again"
    );
    let listed = server.listed().await;
    log.line(format!("listed: {listed:?}"));
    assert!(
        !listed.contains(&deleted),
        "the list does not hold it: {listed:?}"
    );
    assert!(
        listed.contains(&kept),
        "the other session is listed: {listed:?}"
    );

    // An agent still flushing after the deletion appends one more event: it
    // is dropped, so it does not bring the session back.
    let late = server
        .harness
        .session_store
        .add_session_event(
            &deleted,
            SessionEvent::agent_question(
                "q-late",
                SessionAgentQuestionKind::FreeForm,
                "A late question?",
                &[],
                u64::try_from(chrono::Utc::now().timestamp_millis()).expect("now"),
            ),
        )
        .await;
    log.line(format!("late append: {late:?}"));
    assert_eq!(
        server.detail(&deleted).await,
        StatusCode::NOT_FOUND,
        "a late event does not bring it back"
    );

    // Nothing of it is left to rebuild it from, so a restart does not
    // bring it back either.
    let restarted = server.start_over().await;
    let after_restart = restarted.detail(&deleted).await;
    log.line(format!("GET after a restart: {after_restart}"));
    assert_eq!(
        after_restart,
        StatusCode::NOT_FOUND,
        "still gone after a restart"
    );
    // The restarted server read the record of the deletion back: an agent
    // still flushing now does not store a new history under the id, and
    // what it would have stored cannot bring the session back.
    restarted
        .harness
        .session_store
        .add_session_event(
            &deleted,
            SessionEvent::agent_question(
                "q-after-restart",
                SessionAgentQuestionKind::FreeForm,
                "Still there?",
                &[],
                u64::try_from(chrono::Utc::now().timestamp_millis()).expect("now"),
            ),
        )
        .await
        .expect("a late append is dropped, not refused");
    assert_eq!(
        restarted.detail(&deleted).await,
        StatusCode::NOT_FOUND,
        "a late event after a restart does not bring it back"
    );
    let events = restarted
        .harness
        .session_store
        .get_session_events(&deleted)
        .await
        .expect("read its events");
    assert!(
        events.is_empty(),
        "its stored events went with it, and none came back: {} left",
        events.len()
    );

    // Only that session: the other keeps its detail and its events.
    assert_eq!(
        restarted.detail(&kept).await,
        StatusCode::OK,
        "the other session is kept"
    );
    let kept_events = restarted
        .harness
        .session_store
        .get_session_events(&kept)
        .await
        .expect("read events");
    assert!(
        !kept_events.is_empty(),
        "the other session keeps its events"
    );
}

/// A direct session's origin that missed the deletion and registers the
/// session again is refused with `410 Gone`, on a server with no recordings
/// directory too (`specs/REST-Service/API.md` § "Direct sessions": "a
/// deleted session ... is not created again").
#[tokio::test]
async fn a_deleted_direct_session_is_not_registered_again_without_a_recordings_directory() {
    let mut log = TestLog::new("deleted_direct_reregistration");
    let server = Server::start().await;
    let session_id = format!("direct-{}", uuid::Uuid::new_v4().simple());
    let register = || async {
        server
            .request(
                reqwest::Method::PUT,
                &format!("/sessions/{session_id}/direct"),
            )
            .header("x-ah-device-id", "origin-a")
            .json(
                &ah_rest_api_contract::direct_sessions::DirectSessionRegistration::bare(
                    SessionStatus::Completed,
                ),
            )
            .send()
            .await
            .expect("PUT /direct")
            .status()
    };
    let first = register().await;
    log.line(format!("first registration: {first}"));
    assert_eq!(first, StatusCode::CREATED, "registered");

    let deleted = server
        .request(reqwest::Method::DELETE, &format!("/sessions/{session_id}"))
        .send()
        .await
        .expect("delete");
    log.line(format!("DELETE: {}", deleted.status()));
    assert_eq!(deleted.status(), StatusCode::OK);

    let again = register().await;
    log.line(format!("registration after the deletion: {again}"));
    assert_eq!(again, StatusCode::GONE, "not created again");
    assert_eq!(server.detail(&session_id).await, StatusCode::NOT_FOUND);

    // After a restart too.
    let restarted = server.start_over().await;
    let after_restart = restarted
        .request(
            reqwest::Method::PUT,
            &format!("/sessions/{session_id}/direct"),
        )
        .header("x-ah-device-id", "origin-a")
        .json(
            &ah_rest_api_contract::direct_sessions::DirectSessionRegistration::bare(
                SessionStatus::Completed,
            ),
        )
        .send()
        .await
        .expect("PUT /direct")
        .status();
    log.line(format!("registration after a restart: {after_restart}"));
    assert_eq!(
        after_restart,
        StatusCode::GONE,
        "still refused after a restart"
    );
}
