// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The AREQ ledger, active branches and Manager conversations over REST
//! (`specs/REST-Service/API.md` § AREQ Ledger and Manager Conversations;
//! FM15, FM17 of `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`).
//!
//! The real server runs on a loopback port through [`RestHarness`], its
//! ledger reading a real git repository in a temporary workspace, and its
//! conversations kept in a temporary directory. No mocks: proposals and
//! withdrawals are card writes made by the same `ah_areq_ledger::writes` the
//! `ah agent areq` commands call.

mod common;

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use ah_areq_ledger::card_edit::CardStatus;
use ah_areq_ledger::source::RepoRoles;
use ah_areq_ledger::writes::{self, Decision, NewProposal};
use ah_areq_ledger::{RolesSource, WorkspaceReader};
use ah_process_output::ReliableOutput;
use ah_rest_server::ServerConfig;
use ah_rest_server::areq_ledger::{AreqLedgerService, AreqLedgerSettings};
use ah_rest_server::manager_conversations::{ConversationSettings, ConversationStore};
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

/// A workspace with one repository, `product` (`dev` and `agents`), holding
/// one spec with one AREQ and one plan citing it.
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("product");
    std::fs::create_dir_all(repo.join("specs")).unwrap();
    std::fs::create_dir_all(repo.join("milestones")).unwrap();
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
    std::fs::write(
        repo.join("milestones/Plan.milestones.org"),
        "#+TITLE: Ledger Plan Milestones\n* Document\n  :PROPERTIES:\n  :landing_branch: manager-ux\n  :END:\n* Milestones\n** M1: Build it\n   :PROPERTIES:\n   :status: in_progress\n   :END:\n   Delivers =P-AREQ1=.\n** M2: Ship it\n   :PROPERTIES:\n   :status: completed\n   :END:\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    git(&repo, &["branch", "agents"]);
    dir
}

/// The fixed roles stand in for `repro ws branch-roles`, which the fixture
/// has no `repro` workspace for.
fn roles(workspace: &Path) -> Vec<RepoRoles> {
    vec![RepoRoles {
        name: "product".into(),
        path: workspace.join("product"),
        mainline: "dev".into(),
        unstable: Some("agents".into()),
        has_latest: false,
    }]
}

/// Every `.org` file under `dir`.
fn walk_org(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk_org(&path));
        } else if path.extension().is_some_and(|e| e == "org") {
            out.push(path);
        }
    }
    out
}

/// Propose a card as `ah agent areq propose` does, returning its key.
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

async fn start(workspace: &Path, conversations: &Path) -> RestHarness {
    let roles = roles(workspace);
    let config = ServerConfig {
        areq_ledger: AreqLedgerService::with_roles(
            AreqLedgerSettings {
                workspace_root: Some(workspace.to_path_buf()),
                ..Default::default()
            },
            roles,
        ),
        manager_conversations: Arc::new(ConversationStore::open(ConversationSettings {
            dir: Some(conversations.to_path_buf()),
            ..Default::default()
        })),
        // Ephemeral loopback ports, as `RestHarness::start` sets them.
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: None,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
            ..Default::default()
        },
        ..ServerConfig::default()
    };
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

/// A live session whose task carries `labels`.
async fn session_with_labels(harness: &RestHarness, labels: &[(&str, &str)]) -> String {
    use ah_rest_server::models::SessionStore as _;
    let mut request = RestHarness::sample_task_request();
    for (key, value) in labels {
        request.labels.insert((*key).to_string(), (*value).to_string());
    }
    harness
        .session_store
        .create_session(&request)
        .await
        .expect("create session")
        .pop()
        .expect("session id")
}

/// A session of the Manager as the server launches one: it carries the role
/// label and its execution contract names the Manager as its launch caller,
/// which is what the Manager routes check (a label alone is a worker's).
async fn launched_manager_session(harness: &RestHarness, role: &str) -> String {
    let session = session_with_labels(harness, &[("ah.manager.role", role)]).await;
    ah_rest_server::test_harness::record_manager_launch(harness.db.as_ref(), &session, role)
        .await
        .expect("record the Manager's launch contract");
    session
}

async fn get(client: &Client, url: String) -> Value {
    let response = client.get(&url).send().await.expect("GET");
    assert_eq!(response.status(), StatusCode::OK, "{url}");
    response.json().await.expect("json")
}

#[tokio::test]
async fn ledger_lists_filters_and_approves_over_rest() {
    let ws = workspace();
    let conversations = tempfile::tempdir().unwrap();
    let harness = start(ws.path(), conversations.path()).await;
    let client = Client::new();
    let base = format!("{}/api/v1", harness.rest_url);

    let ledger = get(&client, format!("{base}/areqs")).await;
    assert_eq!(ledger["complete"], true, "{ledger}");
    let p1 = &ledger["items"][0];
    assert_eq!(p1["key"], "product:P-AREQ1");
    assert_eq!(p1["stage"], "planned");
    assert_eq!(p1["milestones"][0]["id"], "M1");
    assert_eq!(ledger["counts"]["undelivered"], 1);

    // A card written as `ah agent areq propose` writes it, on its
    // `areq/propose-<id>` branch, then a refresh: it is in the ledger at
    // once, before it lands.
    let key = propose(ws.path(), "Ledger in the TUI", "conv_x");
    assert_eq!(key, "product:P-AREQ2");
    let proposed = get(&client, format!("{base}/areqs?stage=proposed&refresh=true")).await;
    assert_eq!(proposed["items"].as_array().unwrap().len(), 1);
    assert_eq!(proposed["items"][0]["key"], key.as_str());
    assert_eq!(proposed["items"][0]["conversationId"], "conv_x");

    // Unknown filters are refused.
    let bad = client.get(format!("{base}/areqs?stage=nope")).send().await.unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // Edit inline, then approve in one click.
    let reworded = client
        .patch(format!("{base}/areqs/{key}"))
        .json(&json!({ "text": "The TUI shows the AREQ ledger." }))
        .send()
        .await
        .unwrap();
    assert_eq!(reworded.status(), StatusCode::OK);
    // An agent session's credential is refused, whatever role the local
    // deployment grants: approval is the operator's (P3).
    let by_agent = client
        .post(format!("{base}/areqs/{key}/approve"))
        .header(
            "authorization",
            format!(
                "{} not-a-real-token",
                ah_rest_server::data_auth::SESSION_TOKEN_SCHEME
            ),
        )
        .send()
        .await
        .unwrap();
    assert!(
        matches!(
            by_agent.status(),
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
        ),
        "{}",
        by_agent.status()
    );
    let still = get(&client, format!("{base}/areqs/{key}")).await;
    assert_eq!(still["stage"], "proposed");

    let approved: Value = client
        .post(format!("{base}/areqs/{key}/approve"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(approved["stage"], "approved", "{approved}");
    assert_eq!(approved["text"], "The TUI shows the AREQ ledger.");
    assert_eq!(approved["provenance"], "developer");
    assert_eq!(approved["approval"]["landing"]["state"], "pending");
    assert_eq!(approved["approval"]["landing"]["via"], "land_queue");
    assert_eq!(
        approved["approval"]["landing"]["branch"],
        "areq/approve-p-areq2"
    );
    // The approval left a journal entry for the Manager's next fork
    // (Manager-Agent.md § Approving: "Each action appends a journal entry").
    let journal: Vec<String> = walk_org(&ws.path().join(".ah/manager-journal"))
        .into_iter()
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect();
    assert!(
        journal.iter().any(|e| e.starts_with("* AREQ approve: product:P-AREQ2")
            && e.contains("branch:areq/approve-p-areq2")),
        "{journal:?}"
    );
    let again = client.post(format!("{base}/areqs/{key}/approve")).send().await.unwrap();
    assert_eq!(again.status(), StatusCode::CONFLICT);
    let missing = client.get(format!("{base}/areqs/product:P-AREQ9")).send().await.unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // Active branches: the plan's `:landing_branch:` groups it, with its
    // progress; the repository has no such branch yet, so the plan is read
    // on its agentic mainline. `/initiatives` is the deprecated alias.
    let branches = get(&client, format!("{base}/active-branches")).await;
    let alias = get(&client, format!("{base}/initiatives")).await;
    assert_eq!(branches["items"], alias["items"]);
    let branch = &branches["items"][0];
    assert_eq!(branch["id"], "branch:manager-ux");
    assert_eq!(branch["title"], "manager-ux");
    assert_eq!(branch["state"], "running");
    assert_eq!(
        branch["undeliveredAreqs"], 1,
        "P-AREQ1 is planned for manager-ux"
    );
    let campaign = &branch["campaigns"][0];
    assert_eq!(campaign["title"], "Ledger Plan");
    assert_eq!(campaign["milestonesCompleted"], 1);
    assert_eq!(campaign["milestonesTotal"], 2);
    assert_eq!(campaign["currentMilestone"], "M1");
    assert_eq!(campaign["branch"], "agents");

    harness.shutdown();
}

#[tokio::test]
async fn conversations_start_reply_settle_and_reopen_over_rest() {
    let ws = workspace();
    let conversations = tempfile::tempdir().unwrap();
    let harness = start(ws.path(), conversations.path()).await;
    let client = Client::new();
    let base = format!("{}/api/v1/manager/conversations", harness.rest_url);

    let created = client
        .post(&base)
        .json(&json!({ "message": "Where is the ledger?\nDetails follow." }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = created.json().await.unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["title"], "Where is the ledger?");
    assert_eq!(created["origin"], "operator");
    assert_eq!(created["unread"], false);
    assert_eq!(created["turns"][0]["author"], "operator");

    // This server runs no Manager, so the operator's message is answered by
    // a system turn that says so, never by silence (FM-AREQ47).
    let mut notice = Value::Null;
    for _ in 0..100 {
        let turns = get(&client, format!("{base}/{id}/turns?afterSeq=1")).await;
        if let Some(turn) = turns["items"].as_array().and_then(|t| t.first()) {
            notice = turn.clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(notice["author"], "system", "{notice}");
    assert!(
        notice["text"].as_str().unwrap().contains("No Manager"),
        "{notice}"
    );

    // The Manager answers (as `ah agent conversation reply` posts it, with
    // its session's capability token: the author comes from the token).
    let manager_session = launched_manager_session(&harness, "evaluation").await;
    let manager_token = harness
        .sdk_tokens
        .mint_session_capability_token(&manager_session, &[])
        .expect("mint");
    let reply = client
        .post(format!("{base}/{id}/turns"))
        .header("authorization", format!("AhSessionToken {manager_token}"))
        .json(&json!({ "text": "On FM15.", "author": "manager", "forkSessionId": "forged" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::CREATED);
    let listed = get(&client, base.clone()).await;
    assert_eq!(listed["hideSettledAfterSecs"], 259_200);
    assert_eq!(listed["items"][0]["unread"], true);
    assert_eq!(listed["items"][0]["lastTurn"]["author"], "manager");
    let turns = get(&client, format!("{base}/{id}/turns?afterSeq=2")).await;
    assert_eq!(
        turns["items"][0]["forkSessionId"],
        manager_session.as_str(),
        "taken from the token, not the body"
    );

    let read = client.post(format!("{base}/{id}/read")).send().await.unwrap();
    assert_eq!(read.status(), StatusCode::NO_CONTENT);

    // A proposed AREQ of the conversation blocks settling it.
    let blocking = propose(ws.path(), "Blocks settle", &id);
    let _ = get(
        &client,
        format!("{}/api/v1/areqs?refresh=true", harness.rest_url),
    )
    .await;
    let badge = get(&client, format!("{base}/{id}")).await;
    assert_eq!(badge["waiting"]["proposedAreqs"], 1);
    let refused = client.post(format!("{base}/{id}/settle")).send().await.unwrap();
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let input = WorkspaceReader::new(ws.path(), RolesSource::Fixed(roles(ws.path()))).read();
    writes::decide(
        &input,
        &blocking,
        Decision::Withdraw { reason: None },
        "manager",
        chrono::Utc::now(),
    )
    .unwrap();
    let _ = get(
        &client,
        format!("{}/api/v1/areqs?refresh=true", harness.rest_url),
    )
    .await;

    let settled: Value = client
        .post(format!("{base}/{id}/settle"))
        .json(&json!({ "note": "answered" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(settled["state"], "settled", "{settled}");
    assert!(settled["hidesAt"].is_string());

    let reopened: Value = client
        .post(format!("{base}/{id}/reopen"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reopened["state"], "active");

    let missing = client.get(format!("{base}/conv_missing")).send().await.unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    harness.shutdown();
}

#[tokio::test]
async fn only_the_managers_session_posts_manager_turns() {
    let ws = workspace();
    let conversations = tempfile::tempdir().unwrap();
    let harness = start(ws.path(), conversations.path()).await;
    let client = Client::new();
    let base = format!("{}/api/v1/manager/conversations", harness.rest_url);
    let created: Value = client
        .post(&base)
        .json(&json!({ "message": "hello" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap().to_string();

    // Without an agent credential the caller is the operator, whatever the body says.
    let forged = client
        .post(format!("{base}/{id}/turns"))
        .json(&json!({ "text": "I am the Manager", "author": "manager" }))
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), StatusCode::FORBIDDEN);
    let forged_start = client
        .post(&base)
        .json(&json!({ "message": "x", "origin": "event" }))
        .send()
        .await
        .unwrap();
    assert_eq!(forged_start.status(), StatusCode::FORBIDDEN);

    // A session that is not the Manager's may not take part.
    let worker = session_with_labels(&harness, &[]).await;
    let worker_token = harness.sdk_tokens.mint_session_capability_token(&worker, &[]).unwrap();
    let by_worker = client
        .post(format!("{base}/{id}/turns"))
        .header("authorization", format!("AhSessionToken {worker_token}"))
        .json(&json!({ "text": "hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(by_worker.status(), StatusCode::FORBIDDEN);

    // A worker that carries the Manager's role label is not the Manager: a task
    // launch can set any label, so the route checks the session's execution
    // contract (the server's Manager launch is its only writer of the caller).
    let spoofer = session_with_labels(&harness, &[("ah.manager.role", "evaluation")]).await;
    let spoofer_token = harness.sdk_tokens.mint_session_capability_token(&spoofer, &[]).unwrap();
    let by_spoofer = client
        .post(format!("{base}/{id}/turns"))
        .header("authorization", format!("AhSessionToken {spoofer_token}"))
        .json(&json!({ "text": "I carry the label" }))
        .send()
        .await
        .unwrap();
    assert_eq!(by_spoofer.status(), StatusCode::FORBIDDEN);

    // The Manager's session starts one: its message is a Manager turn, origin event.
    let manager = launched_manager_session(&harness, "evaluation").await;
    let token = harness.sdk_tokens.mint_session_capability_token(&manager, &[]).unwrap();
    let started: Value = client
        .post(&base)
        .header("authorization", format!("AhSessionToken {token}"))
        .json(&json!({ "message": "The release failed", "title": "Release" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(started["origin"], "event", "{started}");
    assert_eq!(started["turns"][0]["author"], "manager");
    assert_eq!(started["unread"], true);

    // It may read the ledger, but never decide on an AREQ.
    let ledger = client
        .get(format!("{}/api/v1/areqs", harness.rest_url))
        .header("authorization", format!("AhSessionToken {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(ledger.status(), StatusCode::OK);
    let approve = client
        .post(format!(
            "{}/api/v1/areqs/product:P-AREQ1/approve",
            harness.rest_url
        ))
        .header("authorization", format!("AhSessionToken {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(approve.status(), StatusCode::FORBIDDEN);
    harness.shutdown();
}

/// FM-AREQ40: an event only tells the server to recompute sooner. A commit
/// on a branch the ledger reads (what a push does to the server's view)
/// shows in `GET /api/v1/areqs` within the refresher's watch interval, with
/// no `refresh=true` and long before the five-minute timer.
#[tokio::test]
async fn a_moved_branch_is_in_the_ledger_without_waiting_for_the_timer() {
    let ws = workspace();
    let conversations = tempfile::tempdir().unwrap();
    let harness = start(ws.path(), conversations.path()).await;
    let client = Client::new();
    let base = format!("{}/api/v1", harness.rest_url);
    let has = |ledger: &Value, key: &str| {
        ledger["items"].as_array().unwrap().iter().any(|e| e["key"] == key)
    };
    let before = get(&client, format!("{base}/areqs")).await;
    assert!(has(&before, "product:P-AREQ1"), "{before}");
    assert!(!has(&before, "product:P-AREQ2"));

    let repo = ws.path().join("product");
    git(&repo, &["checkout", "-q", "agents"]);
    std::fs::write(
        repo.join("specs/Product.md"),
        "# P\n\n### P-AREQ1: Ledger works\n\nText.\n\n### P-AREQ2: Pushed later\n\nNew text.\n",
    )
    .unwrap();
    git(&repo, &["commit", "-q", "-am", "add P-AREQ2"]);

    let deadline = std::time::Instant::now() + ah_rest_server::areq_ledger::WATCH_INTERVAL * 3;
    loop {
        let ledger = get(&client, format!("{base}/areqs")).await;
        if has(&ledger, "product:P-AREQ2") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the moved branch was not picked up within three watch intervals"
        );
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    harness.shutdown();
}
