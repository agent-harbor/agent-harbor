// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FM23 step 3a: `ah inbox answer` and `ah inbox approve` (FM-REQ54; operator
//! decisions of 2026-11-26, "decided 2026-11-26 by operator, relayed by
//! fm-mgr": B32 approves `answer` and `approve`, B33 drops `route`).
//!
//! Both commands are thin clients of routes that exist: they read the inbox
//! (`GET /api/v1/inbox`), find the item, and post to the route the WebUI uses:
//! a question's answer (`POST /api/v1/sessions/{id}/feedback/{request}/respond`)
//! (`approve` answers a permission gate with `confirm`: the
//! `/permissions/{req}` route only logs the decision and releases nothing).
//!
//! The real `ah` binary runs with a cleared environment (PATH and a fresh
//! HOME) and only `AH_API_BASE_URL` and `AH_JWT` set, as inside a Manager
//! session, against a recording stub server. No LLM is involved.

use std::{
    process::Command,
    sync::{Arc, Mutex},
};

use ah_domain_types::{AgentSoftware, SessionPriority};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{InboxItem, InboxItemKind, InboxSessionSummary, SessionStatus};
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
};
use clap::CommandFactory;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

const JWT: &str = "manager.minted.jwt";

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    authorization: Option<String>,
    body: Value,
}

#[derive(Clone)]
struct StubState {
    seen: Arc<Mutex<Vec<Seen>>>,
    inbox: Value,
    /// The status and body every POST answers with.
    post_answer: (u16, Value),
}

struct Stub {
    base_url: String,
    handle: JoinHandle<()>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Stub {
    fn posts(&self) -> Vec<Seen> {
        self.seen
            .lock()
            .expect("seen")
            .iter()
            .filter(|seen| seen.method == "POST")
            .cloned()
            .collect()
    }
    fn all(&self) -> Vec<Seen> {
        self.seen.lock().expect("seen").clone()
    }
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn record(
    State(state): State<StubState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    state.seen.lock().expect("seen").push(Seen {
        method: method.to_string(),
        path: uri.path().to_string(),
        authorization: headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    match (method.as_str(), uri.path()) {
        ("GET", "/api/v1/inbox") => {
            (StatusCode::OK, axum::Json(state.inbox.clone())).into_response()
        }
        ("POST", _) => (
            StatusCode::from_u16(state.post_answer.0).expect("status"),
            axum::Json(state.post_answer.1.clone()),
        )
            .into_response(),
        _ => (
            StatusCode::NOT_FOUND,
            axum::Json(json!({"title": "not found", "status": 404})),
        )
            .into_response(),
    }
}

async fn start_stub(items: Vec<InboxItem>, post_answer: (u16, Value)) -> Stub {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let inbox = json!({
        "items": serde_json::to_value(&items).expect("items json"),
        "generatedAt": chrono::Utc::now(),
    });
    let state = StubState {
        seen: seen.clone(),
        inbox,
        post_answer,
    };
    let app = Router::new().fallback(record).with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("stub server");
    });
    Stub {
        base_url,
        handle,
        seen,
    }
}

fn item(id: &str, kind: InboxItemKind, session: &str, request_id: Option<&str>) -> InboxItem {
    InboxItem {
        id: id.to_string(),
        kind,
        session: Some(InboxSessionSummary {
            id: session.to_string(),
            title: Some("a worker".to_string()),
            host: None,
            agent: AgentSoftware::Claude,
            status: SessionStatus::Running,
            handle: None,
            label: String::new(),
        }),
        priority: SessionPriority::Normal,
        effective_priority: SessionPriority::Normal,
        boost: None,
        position: 1,
        explanation: "Normal priority".to_string(),
        entered_at: chrono::Utc::now(),
        question: Some("SQLite or Postgres?".to_string()),
        cache_warmth: None,
        budget: None,
        server: None,
        server_origin: None,
        task_id: None,
        task_title: None,
        request_id: request_id.map(str::to_string),
        manager: None,
        manager_role: None,
        manager_composing: None,
        security: None,
        areq: None,
        command: None,
        call: None,
        note: None,
        last_message: None,
        manager_disposition: None,
        blocking_live: false,
        question_payload: None,
        rotation: None,
        tags: Vec::new(),
    }
}

struct Run {
    success: bool,
    output: String,
}

fn ah_as_manager(home: &TempDir, stub: &Stub, args: &[&str]) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("AH_API_BASE_URL", &stub.base_url)
        .env("AH_JWT", JWT)
        .args(args)
        .reliable_output()
        .expect("run ah");
    Run {
        success: output.status.success(),
        output: format!(
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    }
}

fn bearer() -> Option<String> {
    Some(format!("Bearer {JWT}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ah_inbox_answer_posts_the_answer_to_the_questions_route_with_the_bearer() {
    let stub = start_stub(
        vec![
            item(
                "other@1",
                InboxItemKind::BlockedQuestion,
                "sess-0",
                Some("req-0"),
            ),
            item(
                "it-1@1793",
                InboxItemKind::BlockedQuestion,
                "sess-1",
                Some("req-7"),
            ),
        ],
        (200, json!({"accepted": true})),
    )
    .await;
    let home = TempDir::new().expect("home");

    let run = ah_as_manager(
        &home,
        &stub,
        &["inbox", "answer", "it-1@1793", "Use SQLite"],
    );
    assert!(run.success, "ah inbox answer failed.\n{}", run.output);

    let posts = stub.posts();
    assert_eq!(posts.len(), 1, "exactly one POST expected: {posts:?}");
    assert_eq!(
        posts[0].path,
        "/api/v1/sessions/sess-1/feedback/req-7/respond"
    );
    assert_eq!(posts[0].authorization, bearer(), "the Manager's Bearer JWT");
    assert_eq!(posts[0].body["response"]["text"], "Use SQLite");
    // It found the item by reading the inbox, with the same credential.
    let reads: Vec<Seen> = stub
        .all()
        .into_iter()
        .filter(|seen| seen.method == "GET" && seen.path == "/api/v1/inbox")
        .collect();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].authorization, bearer());
    stub.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ah_inbox_approve_answers_the_gate_with_confirm_through_the_questions_route() {
    let stub = start_stub(
        vec![item(
            "perm-1@1793",
            InboxItemKind::PermissionGate,
            "sess-2",
            Some("req-9"),
        )],
        (200, json!({"ok": true})),
    )
    .await;
    let home = TempDir::new().expect("home");

    let run = ah_as_manager(&home, &stub, &["inbox", "approve", "perm-1@1793"]);
    assert!(run.success, "ah inbox approve failed.\n{}", run.output);

    let posts = stub.posts();
    assert_eq!(posts.len(), 1, "exactly one POST expected: {posts:?}");
    assert_eq!(
        posts[0].path,
        "/api/v1/sessions/sess-2/feedback/req-9/respond"
    );
    assert_eq!(posts[0].authorization, bearer());
    assert_eq!(posts[0].body, json!({"response": {"confirm": true}}));
    stub.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approving_an_approval_request_is_refused_before_anything_is_posted() {
    // An approval request (AREQ-kind item) is the operator's to decide.
    let stub = start_stub(
        vec![
            item(
                "areq-1@1",
                InboxItemKind::ApprovalRequest,
                "sess-3",
                Some("req-1"),
            ),
            item("ended-1@1", InboxItemKind::EndedTurn, "sess-3", None),
            item(
                "budget-1@1",
                InboxItemKind::BudgetApprovalRequired,
                "sess-3",
                None,
            ),
        ],
        (200, json!({})),
    )
    .await;
    let home = TempDir::new().expect("home");

    let run = ah_as_manager(&home, &stub, &["inbox", "approve", "areq-1@1"]);
    assert!(
        !run.success,
        "approving an approval request must fail.\n{}",
        run.output
    );
    assert!(
        run.output.contains("operator"),
        "the refusal must say the operator decides it.\n{}",
        run.output
    );
    for other in ["ended-1@1", "budget-1@1"] {
        let run = ah_as_manager(&home, &stub, &["inbox", "approve", other]);
        assert!(
            !run.success,
            "{other} is not a permission gate.\n{}",
            run.output
        );
    }
    assert!(
        stub.posts().is_empty(),
        "nothing may be posted: {:?}",
        stub.posts()
    );
    stub.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answer_refuses_what_is_not_a_question_and_what_names_no_request() {
    let stub = start_stub(
        vec![
            item(
                "perm-1@1",
                InboxItemKind::PermissionGate,
                "sess-4",
                Some("req-2"),
            ),
            item("q-1@1", InboxItemKind::BlockedQuestion, "sess-4", None),
        ],
        (200, json!({})),
    )
    .await;
    let home = TempDir::new().expect("home");

    for (id, mentions) in [
        ("perm-1@1", "permission_gate"),
        ("q-1@1", "names no request"),
        ("no-such-item", "no-such-item"),
    ] {
        let run = ah_as_manager(&home, &stub, &["inbox", "answer", id, "text"]);
        assert!(!run.success, "answering {id} must fail.\n{}", run.output);
        assert!(
            run.output.contains(mentions),
            "the refusal for {id} must say why ({mentions}).\n{}",
            run.output
        );
    }
    let run = ah_as_manager(&home, &stub, &["inbox", "approve", "no-such-item"]);
    assert!(
        !run.success,
        "approving an unknown item must fail.\n{}",
        run.output
    );
    assert!(run.output.contains("no-such-item"), "{}", run.output);
    assert!(
        stub.posts().is_empty(),
        "nothing may be posted: {:?}",
        stub.posts()
    );
    stub.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_refusal_is_reported_and_fails_the_command() {
    // The server's consent check (403) reaches the Manager unchanged.
    let stub = start_stub(
        vec![item("it-1@1", InboxItemKind::BlockedQuestion, "sess-5", Some("req-3"))],
        (
            403,
            json!({"title": "Forbidden", "status": 403,
                   "detail": "session sess-5 has not consented to a Manager answering its questions"}),
        ),
    )
    .await;
    let home = TempDir::new().expect("home");

    let run = ah_as_manager(&home, &stub, &["inbox", "answer", "it-1@1", "yes"]);
    assert!(!run.success, "a 403 must fail the command.\n{}", run.output);
    assert!(
        run.output.contains("consent"),
        "the reason is shown.\n{}",
        run.output
    );
    stub.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_200_not_accepted_answer_fails_both_commands_with_the_servers_message() {
    let stub = start_stub(
        vec![
            item(
                "q-1@1",
                InboxItemKind::BlockedQuestion,
                "sess-6",
                Some("req-4"),
            ),
            item(
                "perm-1@1",
                InboxItemKind::PermissionGate,
                "sess-6",
                Some("req-5"),
            ),
        ],
        (
            200,
            json!({"accepted": false, "reason": "question_not_held",
                   "message": "This question is not waiting for an answer any more."}),
        ),
    )
    .await;
    let home = TempDir::new().expect("home");
    for args in [
        ["inbox", "answer", "q-1@1", "yes"].as_slice(),
        ["inbox", "approve", "perm-1@1"].as_slice(),
    ] {
        let run = ah_as_manager(&home, &stub, args);
        assert!(
            !run.success,
            "{args:?} must fail on accepted:false.\n{}",
            run.output
        );
        assert!(
            run.output.contains("not waiting for an answer"),
            "the server's message is shown for {args:?}.\n{}",
            run.output
        );
    }
    stub.stop().await;
}

/// `route` is dropped (B33): the clap tree has `answer` and `approve` under
/// `inbox`, and no `route`.
#[test]
fn the_inbox_tree_has_answer_and_approve_and_no_route() {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            let mut root = ah_cli::Cli::command();
            root.build();
            let inbox = root.find_subcommand("inbox").expect("ah inbox");
            let names: Vec<&str> = inbox.get_subcommands().map(|sub| sub.get_name()).collect();
            assert!(
                names.contains(&"answer"),
                "ah inbox answer missing: {names:?}"
            );
            assert!(
                names.contains(&"approve"),
                "ah inbox approve missing: {names:?}"
            );
            assert!(
                !names.contains(&"route"),
                "ah inbox route was dropped: {names:?}"
            );
        })
        .expect("spawn")
        .join()
        .expect("tree check panicked");
}

#[test]
fn ah_inbox_route_is_rejected_by_clap() {
    let home = TempDir::new().expect("home");
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .args(["inbox", "route", "item", "session"])
        .reliable_output()
        .expect("run ah");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unrecognized subcommand") || stderr.contains("invalid"),
        "clap should reject `route`: {stderr}"
    );
}
