// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! An ended turn's inbox item carries the agent's last message of the turn
//! (`specs/REST-Service/API.md` § Inbox, `lastMessage`; `specs/WebUI-PRD.md`
//! WINBOX-AREQ2: the ended-turn card shows it).
//!
//! - **The item carries it.** A session whose agent said something and then
//!   ended its turn is listed by `GET /api/v1/inbox` as an `ended_turn` item
//!   whose `lastMessage` is what it said last.
//! - **Only an ended turn.** A blocked question's item has its `question`
//!   and no `lastMessage`.
//!
//! The server is single-user and keeps a recordings directory, as a
//! workstation's daemon does, so the inbox is read from the sessions' stored
//! wait state.
//!
//! # Mocks
//!
//! None but the task controller: a real server over real HTTP on a real
//! SQLite database; the agent's message and its turn's end are appended to
//! the session's events, as a recorder's events arrive.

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

struct Server {
    harness: RestHarness,
    _recordings: tempfile::TempDir,
    key: String,
    client: reqwest::Client,
}

fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).expect("now")
}

impl Server {
    async fn start() -> Self {
        let key = format!("last-message-{}", uuid::Uuid::new_v4().simple());
        let recordings = tempfile::tempdir().expect("recordings dir");
        let config = ServerConfig {
            recordings_dir: Some(recordings.path().to_path_buf()),
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(key.clone()),
            jwt_secret: Some(format!(
                "last-message-secret-{}",
                uuid::Uuid::new_v4().simple()
            )),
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
        Self {
            harness,
            _recordings: recordings,
            key,
            client: reqwest::Client::new(),
        }
    }

    async fn running_session(&self) -> String {
        let store = &self.harness.session_store;
        let id = store
            .create_session(&RestHarness::sample_task_request())
            .await
            .expect("create a session")
            .into_iter()
            .next()
            .expect("a session");
        let mut session = store.get_session(&id).await.expect("read").expect("the session");
        session.session.status = SessionStatus::Running;
        store.update_session(&id, &session).await.expect("run it");
        id
    }

    async fn append(&self, session_id: &str, event: SessionEvent) {
        self.harness
            .session_store
            .add_session_event(session_id, event)
            .await
            .expect("append");
    }

    /// The session's inbox item, once `GET /api/v1/inbox` lists one (10 s
    /// at most).
    async fn item_of(&self, session_id: &str) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let response = self
                .client
                .get(format!("{}/api/v1/inbox", self.harness.rest_url))
                .header("authorization", format!("ApiKey {}", self.key))
                .send()
                .await
                .expect("inbox");
            assert_eq!(response.status(), StatusCode::OK);
            let inbox: Value = response.json().await.expect("JSON");
            if let Some(item) = inbox["items"]
                .as_array()
                .expect("items")
                .iter()
                .find(|item| item["session"]["id"] == session_id)
            {
                return item.clone();
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no item for {session_id}: {inbox}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test]
async fn an_ended_turn_item_carries_the_agent_s_last_message() {
    let server = Server::start().await;
    let ended = server.running_session().await;
    server
        .append(
            &ended,
            SessionEvent::thought("Looking.".into(), None, now_ms()),
        )
        .await;
    server
        .append(
            &ended,
            SessionEvent::thought("Done: the branch is pushed.".into(), None, now_ms()),
        )
        .await;
    server
        .append(
            &ended,
            SessionEvent::session_awaiting_input("claude-stop-hook", now_ms()),
        )
        .await;

    let item = server.item_of(&ended).await;
    assert_eq!(item["kind"], "ended_turn", "{item}");
    assert_eq!(item["lastMessage"], "Done: the branch is pushed.");

    // A blocked question carries its question, and no last message.
    let asking = server.running_session().await;
    server
        .append(
            &asking,
            SessionEvent::thought("Before I go on:".into(), None, now_ms()),
        )
        .await;
    server
        .append(
            &asking,
            SessionEvent::agent_question(
                "q-1",
                SessionAgentQuestionKind::FreeForm,
                "Which branch?",
                &[],
                now_ms(),
            ),
        )
        .await;
    let item = server.item_of(&asking).await;
    assert_eq!(item["kind"], "blocked_question", "{item}");
    assert!(item.get("lastMessage").is_none(), "{item}");
}
