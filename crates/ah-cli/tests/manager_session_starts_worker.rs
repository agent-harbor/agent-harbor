// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FM23 step 2b: the ordinary CLI works from inside a Manager session.
//!
//! A Manager session's environment carries exactly two things the CLI reads:
//! `AH_API_BASE_URL` (the hub; the CLI appends `/api/v1`) and `AH_JWT` (a
//! Bearer token). There is no `--server` flag, no configuration file and no
//! local daemon. Each command a Manager prompt tells it to run must reach the
//! server `AH_API_BASE_URL` names with `Authorization: Bearer $AH_JWT`:
//! `ah task create`, `ah session new`, `ah <agent>`, `ah session list`,
//! `ah agent status` and `ah agent command message` (FM23 step 4a; the latter
//! also reads the session's own `AH_SESSION_ID`, which every session has).
//!
//! Every test drives the real `ah` binary, with a cleared environment (PATH
//! and a fresh HOME only), against an in-process stub that records every
//! request. No LLM is involved.

use std::{
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
};

use ah_process_output::ReliableOutput;
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
};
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

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<Seen>>>);

impl Capture {
    fn all(&self) -> Vec<Seen> {
        self.0.lock().expect("capture").clone()
    }
    fn matching(&self, method: &str, path_prefix: &str) -> Vec<Seen> {
        self.all()
            .into_iter()
            .filter(|s| s.method == method && s.path.starts_with(path_prefix))
            .collect()
    }
}

struct Stub {
    base_url: String,
    handle: JoinHandle<()>,
    capture: Capture,
}

impl Stub {
    async fn stop(self) -> Capture {
        self.handle.abort();
        let _ = self.handle.await;
        self.capture
    }
}

async fn record(
    State(capture): State<Capture>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let authorization = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let parsed = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    capture.0.lock().expect("capture").push(Seen {
        method: method.to_string(),
        path: uri.path().to_string(),
        authorization,
        body: parsed,
    });
    match (method.as_str(), uri.path()) {
        ("POST", "/api/v1/tasks") => (
            StatusCode::CREATED,
            axum::Json(json!({
                "task_id": "fm23-task",
                "session_ids": ["fm23-session"],
                "status": "running",
                "links": {
                    "self": "/api/v1/tasks/fm23-task",
                    "events": "/api/v1/tasks/fm23-task/events",
                    "logs": "/api/v1/tasks/fm23-task/logs",
                },
            })),
        )
            .into_response(),
        ("POST", path) if path.starts_with("/api/v1/sessions/") && path.ends_with("/messages") => (
            StatusCode::OK,
            axum::Json(json!({
                "correlationId": "stub",
                "resolved": ["fm23-worker"],
                "note": "delivered",
                "decision": "deliver",
            })),
        )
            .into_response(),
        ("GET", "/api/v1/sessions") => (
            StatusCode::OK,
            axum::Json(json!({
                "items": [],
                "total": 0,
                "pagination": {"page": 1, "perPage": 50, "total": 0, "totalPages": 0},
            })),
        )
            .into_response(),
        _ => (
            StatusCode::NOT_FOUND,
            axum::Json(json!({"type": "about:blank", "title": "not found", "status": 404})),
        )
            .into_response(),
    }
}

async fn start_stub() -> Stub {
    let capture = Capture::default();
    let app = Router::new().fallback(record).with_state(capture.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("stub server");
    });
    Stub {
        base_url,
        handle,
        capture,
    }
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} failed");
}

/// A fresh HOME and a committed git repository; nothing configures `ah`.
struct Fixture {
    home: TempDir,
    repo: TempDir,
}

fn fixture() -> Fixture {
    let home = TempDir::new().expect("home");
    let repo = TempDir::new().expect("repo");
    git(repo.path(), &["init", "-b", "main"]);
    git(repo.path(), &["config", "user.email", "t@example.com"]);
    git(repo.path(), &["config", "user.name", "T"]);
    std::fs::write(repo.path().join("README.md"), "x").expect("seed");
    git(repo.path(), &["add", "README.md"]);
    git(repo.path(), &["commit", "-m", "initial"]);
    Fixture { home, repo }
}

struct Run {
    success: bool,
    output: String,
}

impl Fixture {
    /// Run the real `ah` with ONLY `PATH`, a fresh `HOME` and `extra_env`.
    fn ah(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Run {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.home.path())
            .current_dir(self.repo.path())
            .args(args);
        for (k, v) in extra_env {
            command.env(k, v);
        }
        let output = command.reliable_output().expect("run ah");
        Run {
            success: output.status.success(),
            output: format!(
                "stdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        }
    }

    /// What a Manager session's environment holds.
    fn ah_as_manager(&self, stub: &Stub, args: &[&str]) -> Run {
        self.ah(
            args,
            &[("AH_API_BASE_URL", &stub.base_url), ("AH_JWT", JWT)],
        )
    }
}

fn bearer() -> Option<String> {
    Some(format!("Bearer {JWT}"))
}

fn assert_task_creation(seen: &[Seen], prompt: &str, run: &Run) -> Seen {
    assert_eq!(
        seen.len(),
        1,
        "exactly one POST /api/v1/tasks expected.\n{}",
        run.output
    );
    let call = seen[0].clone();
    assert_eq!(
        call.authorization,
        bearer(),
        "the task creation must carry the Manager's Bearer JWT"
    );
    assert_eq!(
        call.body.get("prompt").and_then(Value::as_str),
        Some(prompt),
        "the request body is a task creation with the caller's prompt"
    );
    call
}

fn assert_labels(call: &Seen, expected: &[(&str, &str)]) {
    let labels = call.body.get("labels").cloned().unwrap_or(Value::Null);
    for (k, v) in expected {
        assert_eq!(
            labels.get(*k).and_then(Value::as_str),
            Some(*v),
            "label {k} missing from the request body: {labels}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ah_session_new_and_ah_task_create_work_from_inside_a_manager_session() {
    let stub = start_stub().await;
    let fx = fixture();

    // ah task create: the label flag takes the conversation convention today.
    let run = fx.ah_as_manager(
        &stub,
        &[
            "task",
            "create",
            "fm23-worker",
            "--prompt",
            "task create worker",
            "--non-interactive",
            "--push-to-remote",
            "false",
            "--labels",
            "ah.conversation=conv-1",
        ],
    );
    assert!(run.success, "ah task create failed.\n{}", run.output);
    let call = assert_task_creation(
        &stub.capture.matching("POST", "/api/v1/tasks"),
        "task create worker",
        &run,
    );
    assert_labels(&call, &[("ah.conversation", "conv-1")]);

    // ah session new, with the conversation label.
    let before = stub.capture.all().len();
    let run = fx.ah_as_manager(
        &stub,
        &[
            "session",
            "new",
            "--agent",
            "claude",
            "--non-interactive",
            "--detach",
            "--label",
            "ah.conversation=conv-2",
            "--label",
            "campaign=fm23",
            "session new worker",
        ],
    );
    assert!(run.success, "ah session new failed.\n{}", run.output);
    let posts: Vec<Seen> = stub.capture.all()[before..]
        .iter()
        .filter(|s| s.method == "POST" && s.path == "/api/v1/tasks")
        .cloned()
        .collect();
    let call = assert_task_creation(&posts, "session new worker", &run);
    assert_labels(
        &call,
        &[("ah.conversation", "conv-2"), ("campaign", "fm23")],
    );

    // ah <agent>, with the same flags.
    let before = stub.capture.all().len();
    let run = fx.ah_as_manager(
        &stub,
        &[
            "claude",
            "--non-interactive",
            "--detach",
            "--label",
            "ah.conversation=conv-3",
            "agent launcher worker",
        ],
    );
    assert!(run.success, "ah claude failed.\n{}", run.output);
    let posts: Vec<Seen> = stub.capture.all()[before..]
        .iter()
        .filter(|s| s.method == "POST" && s.path == "/api/v1/tasks")
        .cloned()
        .collect();
    let call = assert_task_creation(&posts, "agent launcher worker", &run);
    assert_labels(&call, &[("ah.conversation", "conv-3")]);

    stub.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ah_session_list_and_ah_agent_status_reach_the_hub_with_the_bearer_jwt() {
    let stub = start_stub().await;
    let fx = fixture();

    let run = fx.ah_as_manager(&stub, &["session", "list"]);
    assert!(run.success, "ah session list failed.\n{}", run.output);
    let lists = stub.capture.matching("GET", "/api/v1/sessions");
    assert!(
        !lists.is_empty(),
        "no GET /api/v1/sessions.\n{}",
        run.output
    );
    assert!(
        lists.iter().all(|s| s.authorization == bearer()),
        "ah session list must present the Bearer JWT: {lists:?}"
    );

    // The stub answers 404 for the session, so the command fails; what matters
    // is that it reached the named hub, authenticated, and not localhost:3001.
    let run = fx.ah_as_manager(&stub, &["agent", "status", "--session", "sess-42"]);
    let status = stub.capture.matching("GET", "/api/v1/sessions/sess-42");
    assert!(
        !status.is_empty(),
        "ah agent status never reached AH_API_BASE_URL.\n{}",
        run.output
    );
    assert!(
        status.iter().all(|s| s.authorization == bearer()),
        "ah agent status must present the Bearer JWT: {status:?}"
    );

    stub.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explicit_server_flag_wins_over_the_environment_for_agent_status() {
    let from_env = start_stub().await;
    let from_flag = start_stub().await;
    let fx = fixture();

    let _ = fx.ah_as_manager(
        &from_env,
        &[
            "agent",
            "status",
            "--session",
            "sess-7",
            "--server",
            &from_flag.base_url,
        ],
    );
    let flagged = from_flag.stop().await;
    let env = from_env.stop().await;
    assert_eq!(
        flagged.matching("GET", "/api/v1/sessions/sess-7").len(),
        1,
        "--server names the server"
    );
    assert!(
        env.all().is_empty(),
        "the environment must not be contacted when --server is given"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_launch_label_is_refused_before_any_request() {
    let stub = start_stub().await;
    let fx = fixture();
    let run = fx.ah_as_manager(
        &stub,
        &[
            "session",
            "new",
            "--agent",
            "claude",
            "--non-interactive",
            "--detach",
            "--label",
            "no-equals-sign",
            "worker",
        ],
    );
    let capture = stub.stop().await;
    assert!(!run.success, "a label without k=v must be refused");
    assert!(
        run.output.contains("k=v"),
        "the refusal names the syntax.\n{}",
        run.output
    );
    assert!(capture.all().is_empty(), "nothing may be sent");
}

/// Control: with neither variable set, `ah task create` keeps its local
/// behaviour and does not contact any server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_create_without_the_manager_environment_stays_local() {
    let stub = start_stub().await;
    let fx = fixture();
    let ah_home = TempDir::new().expect("ah home");
    let db = ah_home.path().join("daemon.sqlite");
    let run = fx.ah(
        &[
            "task",
            "create",
            "fm23-local",
            "--prompt",
            "local only",
            "--non-interactive",
            "--push-to-remote",
            "false",
        ],
        &[
            ("AH_HOME", ah_home.path().to_str().expect("utf8")),
            ("AH_DAEMON_DB_PATH", db.to_str().expect("utf8")),
            ("AH_TASK_FORCE_MOCK_MANAGER", "1"),
            // A credential alone names no server: routing is unchanged.
            ("AH_JWT", JWT),
        ],
    );
    let capture = stub.stop().await;
    assert!(run.success, "the local task create failed.\n{}", run.output);
    assert!(
        capture.all().is_empty(),
        "with no AH_API_BASE_URL the stub must never be contacted: {:?}",
        capture.all()
    );
}

/// `ah agent conversation list|reply` inside a Manager session keep using the
/// session's capability token on the daemon's session listener. The minted
/// credential in the same environment must not redirect them to the hub or
/// replace the token's scheme.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conversation_commands_keep_using_the_session_token_beside_the_minted_credential() {
    let hub = start_stub().await;
    let listener = start_stub().await;
    let fx = fixture();
    let session_url = format!("{}/api/v1", listener.base_url);
    let env = [
        ("AH_API_BASE_URL", hub.base_url.as_str()),
        ("AH_JWT", JWT),
        ("AH_SESSION_ID", "mgr-session"),
        ("AH_SESSION_TOKEN", "session-capability"),
        ("AH_DAEMON_SESSION_URL", session_url.as_str()),
    ];
    let _ = fx.ah(&["agent", "conversation", "list"], &env);
    let _ = fx.ah(
        &[
            "agent",
            "conversation",
            "reply",
            "conv-1",
            "--message",
            "hello",
        ],
        &env,
    );
    let hub = hub.stop().await;
    let listener = listener.stop().await;
    assert!(
        hub.all().is_empty(),
        "the conversation commands must not go to the hub: {:?}",
        hub.all()
    );
    let seen = listener.all();
    assert!(
        seen.iter().any(|s| s.method == "GET" && s.path.starts_with("/api/v1/manager")),
        "list reaches the session listener: {seen:?}"
    );
    assert!(
        seen.iter().any(|s| s.method == "POST" && s.path.ends_with("/turns")),
        "reply reaches the session listener: {seen:?}"
    );
    assert!(
        seen.iter()
            .all(|s| s.authorization.as_deref() == Some("AhSessionToken session-capability")),
        "the session token, not the Bearer JWT, authenticates them: {seen:?}"
    );
}

/// `--label` is refused when no server is named (a local launch would drop it)
/// and when it names a namespace the server owns; nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_label_without_a_server_or_in_a_server_owned_namespace_is_refused() {
    let stub = start_stub().await;
    let fx = fixture();
    let base = [
        "session",
        "new",
        "--agent",
        "claude",
        "--non-interactive",
        "--detach",
        "--label",
    ];

    let mut args = base.to_vec();
    args.extend(["ah.conversation=c1", "worker"]);
    let no_server = fx.ah(&args, &[("AH_JWT", JWT)]);
    assert!(
        !no_server.success,
        "no server: must be refused.\n{}",
        no_server.output
    );
    assert!(
        no_server.output.contains("--label") && no_server.output.contains("server"),
        "{}",
        no_server.output
    );

    let mut args = base.to_vec();
    args.extend(["ah.manager.role=manager", "worker"]);
    let reserved = fx.ah_as_manager(&stub, &args);
    assert!(
        !reserved.success,
        "reserved namespace: must be refused.\n{}",
        reserved.output
    );
    assert!(
        reserved.output.contains("ah.manager.role"),
        "{}",
        reserved.output
    );

    let capture = stub.stop().await;
    assert!(
        capture.all().is_empty(),
        "nothing may be sent: {:?}",
        capture.all()
    );
}

/// FM23 step 4a (approved 2026-11-28 by operator, relayed by fm-mgr): a
/// Manager briefs another session with `ah agent command message`. With the
/// Manager session's environment (`AH_API_BASE_URL`, `AH_JWT`, and its own
/// `AH_SESSION_ID`; no `AH_REMOTE_SERVER`), the command POSTs the cross-agent
/// request to `AH_API_BASE_URL` at `/api/v1/sessions/<own session>/messages`
/// with `Authorization: Bearer $AH_JWT`. The recipient (`id:<session>`, or a
/// responsibility label such as `@<campaign>`) is resolved by the server from
/// the request body: no lookup route is called first.
///
/// Mutation: drop the credential from the dispatcher and this goes red.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ah_agent_command_message_reaches_the_hub_with_the_bearer_jwt() {
    let stub = start_stub().await;
    let fx = fixture();
    let env = [
        ("AH_API_BASE_URL", stub.base_url.as_str()),
        ("AH_JWT", JWT),
        ("AH_SESSION_ID", "mgr-session"),
    ];
    let by_id = fx.ah(
        &[
            "agent",
            "command",
            "message",
            "id:fm23-worker",
            "--message",
            "a briefing",
        ],
        &env,
    );
    let by_label = fx.ah(
        &[
            "agent",
            "command",
            "message",
            "@fm23-campaign",
            "--message",
            "another briefing",
        ],
        &env,
    );
    let capture = stub.stop().await;
    assert!(by_id.success, "message id: failed.\n{}", by_id.output);
    assert!(
        by_label.success,
        "message @label failed.\n{}",
        by_label.output
    );
    let all = capture.all();
    assert_eq!(
        all.len(),
        2,
        "exactly the two message POSTs, no lookup first: {all:?}\n{}\n{}",
        by_id.output,
        by_label.output
    );
    for seen in &all {
        assert_eq!(seen.method, "POST", "{seen:?}");
        assert_eq!(
            seen.path, "/api/v1/sessions/mgr-session/messages",
            "{seen:?}"
        );
        assert_eq!(
            seen.authorization,
            bearer(),
            "the message must carry the Manager's Bearer JWT: {seen:?}"
        );
        assert_eq!(
            seen.body.get("from_session").and_then(Value::as_str),
            Some("mgr-session"),
            "{seen:?}"
        );
    }
    assert_eq!(
        all[0].body.pointer("/recipient/ById/id").and_then(Value::as_str),
        Some("fm23-worker"),
        "{:?}",
        all[0]
    );
    // The text goes out below the line that names the sending session
    // as its client claims (`agent_message_claim_tag`); the host in it is this
    // machine's name.
    let text = all[0].body.get("body").and_then(Value::as_str).expect("a text");
    let (tag, briefing) = text.split_once('\n').expect("a sender line above the text");
    assert!(
        tag.starts_with("[agent message from mgr-session (")
            && tag.ends_with(", as the sending client says; not typed by the operator]"),
        "{tag}"
    );
    assert_eq!(briefing, "a briefing");
    assert_eq!(
        all[1].body.pointer("/recipient/ByResponsibility/label").and_then(Value::as_str),
        Some("@fm23-campaign"),
        "{:?}",
        all[1]
    );
}
