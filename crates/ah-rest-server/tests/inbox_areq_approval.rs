// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! An AREQ the Manager proposed is an inbox item until a person decides it
//! (`specs/Inbox-Prioritization.md` § Inbox Items, `areq_approval`;
//! `specs/Manager-Agent.md` FM-AREQ40; `specs/REST-Service/API.md` § Inbox).
//!
//! - **A proposal is listed.** An AREQ in the ledger's `proposed` stage makes
//!   `GET /api/v1/inbox` list an `areq_approval` item carrying
//!   `areq {key, title}`, on the Manager session that answered the
//!   proposal's conversation last (its `currentSessionId`).
//! - **Its priority.** `normal`, `high` when that session is high or urgent.
//! - **A decided proposal leaves.** `POST /api/v1/areqs/{key}/approve` moves
//!   the AREQ out of `proposed`, and its item out of the inbox.
//!
//! # Mocks
//!
//! None but the task controller: the real server through [`RestHarness`],
//! its ledger reading a real git repository written by the same
//! `ah_areq_ledger::writes` the `ah agent areq propose` command calls, and
//! its conversations kept in a temporary directory.

mod common;

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ah_areq_ledger::card_edit::CardStatus;
use ah_areq_ledger::source::RepoRoles;
use ah_areq_ledger::writes::{self, NewProposal};
use ah_areq_ledger::{RolesSource, WorkspaceReader};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::SessionStatus;
use ah_rest_api_contract::areq_ledger::{CreateConversationRequest, TurnAuthor};
use ah_rest_server::ServerConfig;
use ah_rest_server::areq_ledger::{AreqLedgerService, AreqLedgerSettings};
use ah_rest_server::manager_conversations::{ConversationSettings, ConversationStore};
use ah_rest_server::models::SessionStore as _;
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("product");
    std::fs::create_dir_all(repo.join("specs")).unwrap();
    git(&repo, &["init", "-q", "-b", "dev"]);
    for (key, value) in [
        ("user.email", "fixture@example.invalid"),
        ("user.name", "Fixture"),
        ("commit.gpgsign", "false"),
        ("core.hooksPath", "/dev/null"),
    ] {
        git(&repo, &["config", key, value]);
    }
    std::fs::write(
        repo.join("specs/Product.md"),
        "# P\n\n### P-AREQ1: Ledger works\n\nText.\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    git(&repo, &["branch", "agents"]);
    dir
}

fn roles(workspace: &Path) -> Vec<RepoRoles> {
    vec![RepoRoles {
        name: "product".into(),
        path: workspace.join("product"),
        mainline: "dev".into(),
        unstable: Some("agents".into()),
        has_latest: false,
    }]
}

fn propose(workspace: &Path, title: &str, conversation: &str) -> String {
    let input = WorkspaceReader::new(workspace, RolesSource::Fixed(roles(workspace))).read();
    let prepared = writes::propose(
        &input,
        NewProposal {
            repo: "product".into(),
            spec: "specs/Product.md".into(),
            branch: None,
            namespace: None,
            title: title.into(),
            text: format!("{title}."),
            words: format!("\"{title}\""),
            conversation: Some(conversation.into()),
            status: CardStatus::Proposed,
            by: "manager".into(),
            policy: Some("judgement".into()),
        },
        chrono::Utc::now(),
    )
    .unwrap();
    format!("product:{}", prepared.id)
}

struct Server {
    harness: RestHarness,
    conversations: Arc<ConversationStore>,
    client: Client,
    base: String,
}

async fn start(workspace: &Path, conversations: &Path) -> Server {
    let store = Arc::new(ConversationStore::open(ConversationSettings {
        dir: Some(conversations.to_path_buf()),
        ..Default::default()
    }));
    let config = ServerConfig {
        areq_ledger: AreqLedgerService::with_roles(
            AreqLedgerSettings {
                workspace_root: Some(workspace.to_path_buf()),
                ..Default::default()
            },
            roles(workspace),
        ),
        manager_conversations: Arc::clone(&store),
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: None,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
            ..Default::default()
        },
        ..ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let base = format!("{}/api/v1", harness.rest_url);
    Server {
        harness,
        conversations: store,
        client: Client::new(),
        base,
    }
}

impl Server {
    /// A running session at `priority`: the Manager session the proposal's
    /// conversation is answered by.
    async fn manager_session(&self, priority: ah_domain_types::SessionPriority) -> String {
        let store = &self.harness.session_store;
        let mut request = RestHarness::sample_task_request();
        request.labels.insert("ah.manager.role".into(), "conversation".into());
        let id = store
            .create_session(&request)
            .await
            .expect("create a session")
            .into_iter()
            .next()
            .expect("a session");
        let mut session = store.get_session(&id).await.expect("read").expect("the session");
        session.session.status = SessionStatus::Running;
        store.update_session(&id, &session).await.expect("store it");
        // Its priority is set as a person sets it.
        let level = serde_json::to_value(priority).expect("a priority");
        let response = self
            .client
            .patch(format!("{}/sessions/{id}", self.base))
            .json(&json!({ "priority": level }))
            .send()
            .await
            .expect("PATCH the session");
        assert!(
            response.status().is_success(),
            "PATCH priority: {}",
            response.status()
        );
        id
    }

    /// A conversation the Manager answered last from `session`.
    fn conversation_answered_by(&self, session: &str) -> String {
        let tenant = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        let now = chrono::Utc::now();
        let conversation = self
            .conversations
            .create(
                &tenant,
                CreateConversationRequest {
                    message: "Should the ledger have an approval step?".into(),
                    title: None,
                    origin: None,
                    split_from: None,
                    origin_reason: None,
                    origin_event: None,
                    mandate: None,
                    asker: None,
                },
                TurnAuthor::Operator,
                now,
            )
            .expect("create a conversation");
        let id = conversation.summary.id;
        self.conversations
            .post_turn(
                Some(&tenant),
                &id,
                TurnAuthor::Manager,
                "I proposed an AREQ for it.",
                Some(session.to_string()),
                now,
            )
            .expect("the Manager's turn");
        id
    }

    async fn refresh_ledger(&self) {
        let response = self
            .client
            .get(format!("{}/areqs?refresh=true", self.base))
            .send()
            .await
            .expect("refresh");
        assert_eq!(response.status(), StatusCode::OK);
    }

    async fn areq_items(&self) -> Vec<Value> {
        let response = self.client.get(format!("{}/inbox", self.base)).send().await.expect("inbox");
        assert_eq!(response.status(), StatusCode::OK);
        let inbox: Value = response.json().await.expect("JSON");
        inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .filter(|item| item["kind"] == "areq_approval")
            .cloned()
            .collect()
    }

    async fn areq_items_until(&self, what: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let items = self.areq_items().await;
            if done(&items) {
                return items;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the inbox {what}: {items:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test]
async fn a_proposed_areq_is_an_areq_approval_item_until_it_is_approved() {
    let ws = workspace();
    let conversations = tempfile::tempdir().unwrap();
    let server = start(ws.path(), conversations.path()).await;
    let manager = server.manager_session(ah_domain_types::SessionPriority::Normal).await;
    assert!(server.areq_items().await.is_empty(), "no proposal, no item");

    let conversation = server.conversation_answered_by(&manager);
    let key = propose(ws.path(), "Approval step", &conversation);
    server.refresh_ledger().await;

    let items = server.areq_items_until("lists the proposal", |items| !items.is_empty()).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(
        items[0]["areq"],
        json!({ "key": key, "title": "Approval step" })
    );
    assert_eq!(
        items[0]["session"]["id"],
        manager.as_str(),
        "on the Manager session"
    );
    assert_eq!(items[0]["priority"], "normal");

    let approved = server
        .client
        .post(format!("{}/areqs/{key}/approve", server.base))
        .send()
        .await
        .expect("approve");
    assert!(
        approved.status().is_success(),
        "approve: {}",
        approved.status()
    );
    server.refresh_ledger().await;
    server
        .areq_items_until("drops the approved AREQ", |items| items.is_empty())
        .await;
}

#[tokio::test]
async fn a_proposal_answered_from_a_high_session_is_high() {
    let ws = workspace();
    let conversations = tempfile::tempdir().unwrap();
    let server = start(ws.path(), conversations.path()).await;
    let manager = server.manager_session(ah_domain_types::SessionPriority::Urgent).await;
    let conversation = server.conversation_answered_by(&manager);
    propose(ws.path(), "Urgent step", &conversation);
    server.refresh_ledger().await;
    let items = server.areq_items_until("lists the proposal", |items| !items.is_empty()).await;
    assert_eq!(items[0]["priority"], "high", "high, never more: {items:?}");
}

#[tokio::test]
async fn a_proposal_no_visible_session_answers_is_not_listed() {
    let ws = workspace();
    let conversations = tempfile::tempdir().unwrap();
    let server = start(ws.path(), conversations.path()).await;
    // Negative control: a session exists, but the conversation names one
    // the server does not hold.
    server.manager_session(ah_domain_types::SessionPriority::Normal).await;
    let conversation = server.conversation_answered_by("no-such-session");
    let key = propose(ws.path(), "Orphan step", &conversation);
    server.refresh_ledger().await;
    // The AREQ does await approval: only its session is missing.
    let proposed: Value = server
        .client
        .get(format!("{}/areqs?stage=proposed", server.base))
        .send()
        .await
        .expect("GET /areqs")
        .json()
        .await
        .expect("JSON");
    assert!(
        proposed["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|entry| entry["key"] == key.as_str()),
        "the ledger has the proposal: {proposed}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        server.areq_items().await.is_empty(),
        "no session to list it on"
    );
}

/// The ledger's first computation is a change for the inbox only when it
/// finds AREQs awaiting approval (`AreqLedgerService::refresh`): with a
/// proposal in the workspace, the first computation wakes the inbox's
/// readers. The order is explicit: the waiter is registered first, then the
/// computation runs to its end, then the waiter is polled once. (The empty
/// case, which wakes nobody, is `areq_ledger::wake_tests` in the library.)
#[tokio::test]
async fn test_a_first_ledger_with_a_proposal_wakes_the_inbox_readers() {
    use futures::FutureExt as _;
    let workspace = workspace();
    propose(workspace.path(), "Wake the readers", "conv-wake");
    let service = AreqLedgerService::with_roles(
        AreqLedgerSettings {
            workspace_root: Some(workspace.path().to_path_buf()),
            ..Default::default()
        },
        roles(workspace.path()),
    );
    let signal = Arc::new(tokio::sync::Notify::new());
    service.wake_on_change(Arc::clone(&signal));
    let woken = signal.notified();
    tokio::pin!(woken);
    woken.as_mut().enable();

    let ledger = service.refresh().await.expect("the ledger computes");
    assert!(
        ledger
            .items
            .iter()
            .any(|item| item.stage == ah_rest_api_contract::areq_ledger::AreqStage::Proposed),
        "the proposal is in the ledger: {:?}",
        ledger.items
    );
    assert!(
        woken.as_mut().now_or_never().is_some(),
        "the first ledger with a proposal wakes the inbox's readers"
    );
}
