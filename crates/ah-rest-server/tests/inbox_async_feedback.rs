// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! A pending feedback request is an inbox item until it is answered, expired
//! or withdrawn (`specs/Inbox-Prioritization.md` § How the server serves it,
//! the `async_feedback` item; `specs/REST-Service/API.md` § Inbox).
//!
//! - **A request names its session.** It is listed as an `async_feedback` item
//!   whose id is `<sessionId>@<createdAt ms>`, carrying its session and
//!   `requestId`.
//! - **It leaves** when the request is answered or withdrawn, and a request
//!   past its expiry is not listed.
//! - **A request with no session** (one the server raises, such as a
//!   human-response wait's) is listed as `feedback:<requestId>`, with no
//!   `session`, carrying `taskId` and `taskTitle`.
//!
//! # Mocks
//!
//! Two, both stand-ins for an agent that cannot run in a test:
//!
//! - The task controller is the harness's recording one, so an answer is
//!   delivered to the session as it is to a running agent.
//! - The request with no session is written through `FeedbackRequestStore`,
//!   the store the server's own wait operation writes it with
//!   (`handlers::feedback::create_wait_feedback`); raising it through a
//!   workflow's wait operation would need a workflow run, which is not what
//!   this test is about. Everything the inbox reads is the server's real
//!   store, on a real SQLite file.

use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    CreateFeedbackRequestParams, Database, FeedbackRequestStore, FeedbackType, PoolConfig,
    TenantContext,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "ah-inbox-async-feedback-{name}-{}.log",
            Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// A single-user server on a SQLite file in `temp`, with the harness's
/// recording task controller (see the module's "Mocks").
async fn start(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    state.task_controller = Some(std::sync::Arc::new(
        ah_rest_server::test_harness::test_controller::TestTaskController::new(),
    )
        as std::sync::Arc<dyn ah_rest_server::dependencies::TaskController>);
    serve(state).await
}

async fn serve(state: AppState) -> anyhow::Result<RunningServer> {
    let config = state.config.clone();
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(format!("{base_url}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(RunningServer { base_url, handle })
}

fn task_request(workspace: &Path, prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: prompt.to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// The `async_feedback` items `GET /api/v1/inbox` lists.
async fn feedback_items(http: &reqwest::Client, base_url: &str) -> anyhow::Result<Vec<Value>> {
    let response = http.get(format!("{base_url}/api/v1/inbox")).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await?;
    Ok(body["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|item| item["kind"] == "async_feedback")
        .collect())
}

/// Unix milliseconds of a request's stored `createdAt`.
fn created_ms(request: &Value) -> i64 {
    let text = request["createdAt"].as_str().expect("createdAt");
    chrono::DateTime::parse_from_rfc3339(text)
        .expect("an RFC 3339 createdAt")
        .timestamp_millis()
}

/// A pending request is an `async_feedback` item, `<sessionId>@<createdAt ms>`,
/// carrying its session and `requestId`; answering it takes it out, and so does
/// withdrawing another one.
///
/// Fails if a pending request is not listed (the item was never built), if its
/// id is not its session and creation time, or if it stays after its answer or
/// withdrawal.
#[tokio::test]
async fn a_pending_request_is_an_item_until_answered_or_withdrawn() -> anyhow::Result<()> {
    let mut log = TestLog::new("listed-and-leaves");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let server = start(temp.path()).await?;
    let base = server.base_url.clone();
    let rest = RestClient::from_url(&base, AuthConfig::default())?;
    let task = rest.create_task(&task_request(&workspace, "Pick an audience\nmore")).await?;
    let session = task.session_ids.first().cloned().expect("a session");
    let task_id = task.task_id;
    let http = reqwest::Client::new();

    let mut ids = Vec::new();
    for question in ["Who is it for?", "Which plan?"] {
        let created: Value = http
            .post(format!("{base}/api/v1/tasks/{task_id}/feedback"))
            .json(&json!({ "type": "question", "question": question, "sessionId": session }))
            .send()
            .await?
            .json()
            .await?;
        log.record(format!("created: {created}"));
        ids.push(created["id"].as_str().expect("id").to_string());
    }
    let read = |id: String| {
        let http = http.clone();
        let base = base.clone();
        let task_id = task_id.clone();
        async move {
            http.get(format!("{base}/api/v1/tasks/{task_id}/feedback/{id}"))
                .send()
                .await?
                .json::<Value>()
                .await
        }
    };
    let first = read(ids[0].clone()).await?;

    let items = feedback_items(&http, &base).await?;
    log.record(format!("listed: {items:#?}"));
    assert_eq!(
        items.len(),
        2,
        "both pending requests are items: {items:#?}"
    );
    let item = items
        .iter()
        .find(|item| item["requestId"] == ids[0])
        .expect("the first request's item");
    assert_eq!(item["id"], format!("{session}@{}", created_ms(&first)));
    assert_eq!(item["session"]["id"], session);
    assert!(
        item.get("taskId").is_none(),
        "an item with a session carries no taskId"
    );

    let answered = http
        .post(format!(
            "{base}/api/v1/tasks/{task_id}/feedback/{}/respond",
            ids[0]
        ))
        .json(&json!({ "response": { "text": "Individuals" } }))
        .send()
        .await?;
    let status = answered.status();
    let body = answered.text().await?;
    log.record(format!("answer: {status} {body}"));
    assert!(status.is_success(), "answer: {status} {body}");
    let withdrawn = http
        .delete(format!("{base}/api/v1/tasks/{task_id}/feedback/{}", ids[1]))
        .send()
        .await?;
    let status = withdrawn.status();
    let body = withdrawn.text().await?;
    log.record(format!("withdraw: {status} {body}"));
    assert!(status.is_success(), "withdraw: {status} {body}");

    let items = feedback_items(&http, &base).await?;
    log.record(format!("after: {items:#?}"));
    assert!(
        items.is_empty(),
        "answered and withdrawn requests leave: {items:#?}"
    );
    server.stop().await;
    Ok(())
}

/// A request with no session is listed as `feedback:<requestId>`, with no
/// `session`, carrying its task's id and title (the prompt's first line); one
/// past its expiry is not listed.
///
/// Fails if a request with no session is left out, if it is given a session
/// or an id that `item_session` would read a session from, if its task fields
/// are missing, or if an expired request is still listed.
#[tokio::test]
async fn a_request_with_no_session_is_listed_with_its_task() -> anyhow::Result<()> {
    let mut log = TestLog::new("no-session");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let server = start(temp.path()).await?;
    let base = server.base_url.clone();
    let rest = RestClient::from_url(&base, AuthConfig::default())?;
    let task = rest.create_task(&task_request(&workspace, "Ship the release\ndetails")).await?;
    let task_id = task.task_id;

    // The server's own store, as its wait operation writes it (see "Mocks").
    let db = Database::open_sqlite_path(&temp.path().join("rest.sqlite"), &PoolConfig::default())
        .await?;
    let tenant = TenantContext::default();
    let store = FeedbackRequestStore::for_database(&db, &tenant);
    let raise = |question: &str, expires_at: Option<String>| CreateFeedbackRequestParams {
        task_id: task_id.clone(),
        feedback_type: FeedbackType::Question,
        question: question.to_string(),
        options: None,
        attachments: None,
        context: None,
        session_id: None,
        content_dir: None,
        timeout: None,
        expires_at,
        origin: None,
        questions: None,
    };
    let waiting = store.create(&raise("Approve the release?", None)).await?;
    let past = (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
    let expired = store.create(&raise("Approve the old release?", Some(past))).await?;
    log.record(format!("raised {} and expired {}", waiting.id, expired.id));

    let http = reqwest::Client::new();
    let items = feedback_items(&http, &base).await?;
    log.record(format!("listed: {items:#?}"));
    assert_eq!(
        items.len(),
        1,
        "only the request that has not expired: {items:#?}"
    );
    let item = &items[0];
    assert_eq!(item["id"], format!("feedback:{}", waiting.id));
    assert_eq!(item["requestId"], waiting.id.to_string());
    assert!(item.get("session").is_none(), "no session: {item}");
    assert_eq!(item["taskId"], task_id);
    assert_eq!(item["taskTitle"], "Ship the release");
    server.stop().await;
    Ok(())
}
