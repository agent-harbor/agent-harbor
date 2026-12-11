// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! Deleting a session is how an abandoned question leaves the inbox
//! (`specs/Session-Activity-States.md` § Abandoning a session is deleting it,
//! operator decision NI-OD6).
//!
//! - **An interrupted session's question stays.** A lost execution ends
//!   neither the session nor its open question (§ A question outlives its
//!   agent; NI-OD5): the inbox keeps listing it, however long it waits.
//! - **Deleting the session takes it out.** `DELETE /api/v1/sessions/{id}`
//!   of that interrupted session removes its item from `GET /api/v1/inbox`,
//!   and leaves another interrupted session's item where it is. An
//!   interrupted session is already final, so the deletion records no
//!   `cancelled` status: the item leaves because the session does
//!   (fm-mgr on the Bridge-Manager BRM6 step-0 smoke's gap G6, 2026-12-04).
//!
//! # Mocks
//!
//! None but the task controller: a real server over real HTTP on a real
//! SQLite database. The question is appended to the session's events, as a
//! recorder's events arrive, and the interruption is the session's stored
//! status, as the daemon records a lost execution.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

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
        let dir = std::env::temp_dir().join("ah-rest-server-inbox-deleted-session");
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

/// A single-user server (a workstation's daemon or a hub) and its API key.
struct Server {
    harness: RestHarness,
    // Where the server keeps recordings, and so marks a deleted session's
    // (a workstation's daemon and a hub keep one).
    _recordings: tempfile::TempDir,
    base: String,
    key: String,
    client: reqwest::Client,
}

impl Server {
    async fn start() -> Self {
        let key = format!("deleted-key-{}", uuid::Uuid::new_v4().simple());
        let recordings = tempfile::tempdir().expect("recordings dir");
        let config = ServerConfig {
            recordings_dir: Some(recordings.path().to_path_buf()),
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(key.clone()),
            jwt_secret: Some(format!("deleted-secret-{}", uuid::Uuid::new_v4().simple())),
            deployment_mode: DeploymentMode::SingleUser,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        let base = format!("{}/api/v1", harness.rest_url);
        Self {
            harness,
            _recordings: recordings,
            base,
            key,
            client: reqwest::Client::new(),
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.base))
            .header("authorization", format!("ApiKey {}", self.key))
    }

    /// A running session that asks the operator a question.
    async fn asking(&self, text: &str) -> String {
        let store = &self.harness.session_store;
        let session_id = store
            .create_session(&RestHarness::sample_task_request())
            .await
            .expect("create a session")
            .into_iter()
            .next()
            .expect("a session");
        self.set_status(&session_id, SessionStatus::Running).await;
        store
            .add_session_event(&session_id, question(text))
            .await
            .expect("the question");
        session_id
    }

    async fn set_status(&self, session_id: &str, status: SessionStatus) {
        let store = &self.harness.session_store;
        let mut session = store.get_session(session_id).await.expect("read").expect("the session");
        session.session.status = status;
        store.update_session(session_id, &session).await.expect("store the status");
    }

    /// The sessions `GET /api/v1/inbox` lists an item of, in its order.
    async fn inbox_sessions(&self) -> Vec<String> {
        let response = self.request(reqwest::Method::GET, "/inbox").send().await.expect("inbox");
        assert_eq!(response.status(), StatusCode::OK, "GET /inbox");
        let inbox = response.json::<Value>().await.expect("JSON");
        inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| {
                let id = item["id"].as_str().expect("an item id");
                id.split('@').next().expect("an item names its session").to_string()
            })
            .collect()
    }

    /// The inbox's sessions once `done` holds of them (30 s at most).
    async fn inbox_until(&self, what: &str, done: impl Fn(&[String]) -> bool) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let sessions = self.inbox_sessions().await;
            if done(&sessions) {
                return sessions;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the inbox {what}: it lists {sessions:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn question(text: &str) -> SessionEvent {
    SessionEvent::agent_question(
        "q-1",
        SessionAgentQuestionKind::FreeForm,
        text,
        &[],
        u64::try_from(chrono::Utc::now().timestamp_millis()).expect("now"),
    )
}

#[tokio::test]
async fn deleting_an_interrupted_session_takes_its_question_out_of_the_inbox() {
    let mut log = TestLog::new("deleted_interrupted");
    let server = Server::start().await;
    let deleted = server.asking("Which color for the smoke test?").await;
    let kept = server.asking("Which branch?").await;
    log.line(format!("asking: deleted={deleted} kept={kept}"));
    let both = server
        .inbox_until("lists both questions", |s| {
            s.contains(&deleted) && s.contains(&kept)
        })
        .await;
    log.line(format!("waiting: {both:?}"));

    // Both executions are lost. The questions outlive them (NI-OD5, § A
    // question outlives its agent): still listed after the interruption has
    // been taken in.
    server.set_status(&deleted, SessionStatus::Interrupted).await;
    server.set_status(&kept, SessionStatus::Interrupted).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let interrupted = server.inbox_sessions().await;
    log.line(format!("interrupted: {interrupted:?}"));
    assert!(
        interrupted.contains(&deleted) && interrupted.contains(&kept),
        "an interrupted session's question stays in the inbox: {interrupted:?}"
    );

    // Abandoning one is deleting it.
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

    let after = server
        .inbox_until("drops the deleted session's question", |s| {
            !s.contains(&deleted)
        })
        .await;
    log.line(format!("after the deletion: {after:?}"));
    assert_eq!(
        after,
        vec![kept.clone()],
        "the other interrupted session's question stays"
    );

    let gone = server
        .request(reqwest::Method::GET, &format!("/sessions/{deleted}"))
        .send()
        .await
        .expect("show");
    log.line(format!("GET the deleted session: {}", gone.status()));
    assert_eq!(
        gone.status(),
        StatusCode::NOT_FOUND,
        "the session itself is gone"
    );
}
