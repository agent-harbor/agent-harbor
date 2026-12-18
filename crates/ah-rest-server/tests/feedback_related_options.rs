// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Related options in feedback requests, over HTTP (`specs/Agent-Feedback.md`
//! § "Related options").
//!
//! An `options` request may ask up to four questions whose options `requires`
//! choices in other questions. The server refuses (`400`) a request in which
//! some option can never be chosen, naming it, and refuses a response that
//! breaks a requirement, naming the requirement. These tests run the real
//! handler stack over the production database-backed stores, so the questions
//! are read back from the stored request when the answer is checked. Nothing
//! is mocked: the task is a real row created over HTTP.

use std::{
    collections::HashMap,
    fs::{File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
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
        let path = std::env::temp_dir().join(format!(
            "ah-feedback-related-options-{name}-{}.log",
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
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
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

async fn start_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (mut state, _aborts) = deps.into_state_with_abort_handles();
    // Every feedback request names the session that asks it, so an answer is
    // delivered to that session, which needs a task controller. The harness's
    // recording controller stands in for a running agent: these tests are
    // about the feedback API, and a real agent cannot run in them.
    state.task_controller = Some(std::sync::Arc::new(
        ah_rest_server::test_harness::test_controller::TestTaskController::new(),
    )
        as std::sync::Arc<dyn ah_rest_server::dependencies::TaskController>);
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !client
        .get(format!("{base_url}/api/v1/healthz"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never became healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(RunningServer { base_url, handle })
}

/// A task with `sessions` real session rows.
async fn create_task(
    server: &RunningServer,
    workspace: &Path,
    sessions: usize,
) -> anyhow::Result<(String, Vec<String>)> {
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "ask related questions".to_string(),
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
            count: sessions,
            settings: HashMap::new(),
            display_name: None,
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
    };
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client.create_task(&request).await?;
    anyhow::ensure!(
        task.session_ids.len() == sessions,
        "expected {sessions} sessions, got {:?}",
        task.session_ids
    );
    Ok((task.task_id, task.session_ids))
}

async fn send(
    request: reqwest::RequestBuilder,
    log: &mut TestLog,
    label: &str,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    log.record(format!("{label}: {status} {text}"));
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

fn scope_and_store() -> Value {
    json!([
        {
            "header": "Scope",
            "question": "Where does the retry budget apply?",
            "options": [
                { "label": "Per run", "description": "No spec change" },
                { "label": "Fleet-wide", "description": "Adds an FM-AREQ" }
            ]
        },
        {
            "header": "Store",
            "question": "Where is the budget kept?",
            "options": [
                { "label": "In the RunSpec", "requires": "Scope: Per run" },
                { "label": "On the hub", "requires": ["Scope: Fleet-wide"] }
            ]
        }
    ])
}

/// A request in which some option can never be chosen is refused with `400`
/// naming that option, and nothing is stored; a request whose every option
/// can be chosen is created, and reads back with its questions and with its
/// first question's text as its `question`.
///
/// @tag ah-rest-server
/// @spec specs/Agent-Feedback.md
#[tokio::test]
async fn test_a_request_with_an_option_that_can_never_be_chosen_is_refused() -> anyhow::Result<()> {
    let mut log = TestLog::new("impossible-option");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let server = start_server(temp.path()).await?;
    let http = reqwest::Client::new();
    let api = |path: &str| format!("{}/api/v1{path}", server.base_url);
    let (task_id, sessions) = create_task(&server, &workspace, 1).await?;
    let session = &sessions[0];

    // "Scope: Nowhere" needs "Scope: Per run", another answer of the same
    // single-select question, so no answer can contain both.
    let (status, body) = send(
        http.post(api(&format!("/tasks/{task_id}/feedback"))).json(&json!({
            "type": "options",
            "sessionId": session,
            "questions": [
                { "header": "Scope", "question": "Where?", "options": [
                    { "label": "Per run" },
                    { "label": "Nowhere", "requires": "Scope: Per run" }
                ]},
                { "header": "Store", "question": "Kept where?", "options": [
                    { "label": "In the RunSpec", "requires": "Scope: Per run" }
                ]}
            ]
        })),
        &mut log,
        "impossible",
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains(
            "Option Scope: Nowhere can never be chosen: no answer meets its requirement \
             (Scope: Per run)"
        ),
        "{body}"
    );

    // A reference to a choice the request does not offer.
    let (status, body) = send(
        http.post(api(&format!("/tasks/{task_id}/feedback"))).json(&json!({
            "type": "options",
            "sessionId": session,
            "questions": [{ "header": "A", "question": "?", "options": [
                { "label": "x", "requires": "B: y" }
            ]}]
        })),
        &mut log,
        "dangling",
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains("requires B: y, which is not an option"),
        "{body}"
    );

    let listed = http.get(api(&format!("/tasks/{task_id}/feedback"))).send().await?;
    let listed: Value = listed.json().await?;
    assert_eq!(
        listed["total"], 0,
        "a refused request is not stored: {listed}"
    );

    let (status, created) = send(
        http.post(api(&format!("/tasks/{task_id}/feedback"))).json(&json!({
            "type": "options",
            "sessionId": session,
            "questions": scope_and_store(),
        })),
        &mut log,
        "create",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    let fid = created["id"].as_str().expect("feedback id");
    let (status, read) = send(
        http.get(api(&format!("/tasks/{task_id}/feedback/{fid}"))),
        &mut log,
        "read",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["questions"], scope_and_store());
    assert_eq!(read["question"], "Where does the retry budget apply?");

    server.stop().await;
    Ok(())
}

/// Each response is checked against the stored requirements: one that breaks
/// a requirement is refused with `400` naming it and leaves the request
/// pending, as does one naming an unknown question or answering a
/// single-select question twice; one that meets them is recorded verbatim as
/// `{ "answers": { "<header>": [...] } }`.
///
/// @tag ah-rest-server
/// @spec specs/Agent-Feedback.md
#[tokio::test]
async fn test_a_response_that_breaks_a_requirement_is_refused_naming_it() -> anyhow::Result<()> {
    let mut log = TestLog::new("broken-requirement");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let server = start_server(temp.path()).await?;
    let http = reqwest::Client::new();
    let api = |path: &str| format!("{}/api/v1{path}", server.base_url);
    let (task_id, sessions) = create_task(&server, &workspace, 1).await?;
    let session = &sessions[0];

    let (status, created) = send(
        http.post(api(&format!("/tasks/{task_id}/feedback"))).json(&json!({
            "type": "options",
            "sessionId": session,
            "questions": scope_and_store(),
        })),
        &mut log,
        "create",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    let fid = created["id"].as_str().expect("feedback id").to_string();
    let respond = api(&format!("/tasks/{task_id}/feedback/{fid}/respond"));

    for (answers, refusal) in [
        (
            json!({ "Scope": ["Per run"], "Store": ["On the hub"] }),
            "Store: On the hub requires Scope: Fleet-wide, which is not chosen",
        ),
        (
            json!({ "Scope": ["Per run", "Fleet-wide"] }),
            "Question Scope takes one answer",
        ),
        (
            json!({ "Colour": ["Red"] }),
            "Unknown question in answers: Colour",
        ),
    ] {
        let (status, body) = send(
            http.post(&respond).json(&json!({ "response": { "answers": answers } })),
            &mut log,
            "refused answer",
        )
        .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answers}: {body}");
        assert!(body.to_string().contains(refusal), "{answers}: {body}");
    }
    // The flat shape of a plain options request is not an answer here.
    let (status, body) = send(
        http.post(&respond)
            .json(&json!({ "response": { "selectedOptions": ["Per run"] } })),
        &mut log,
        "flat answer",
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, read) = send(
        http.get(api(&format!("/tasks/{task_id}/feedback/{fid}"))),
        &mut log,
        "still pending",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(
        read["status"], "pending",
        "a refused answer changes nothing: {read}"
    );

    let answer = json!({ "answers": { "Scope": ["Fleet-wide"], "Store": ["On the hub"] } });
    let (status, body) = send(
        http.post(&respond).json(&json!({ "response": answer })),
        &mut log,
        "accepted answer",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, read) = send(
        http.get(api(&format!("/tasks/{task_id}/feedback/{fid}"))),
        &mut log,
        "answered",
    )
    .await?;
    assert_eq!(read["status"], "answered", "{read}");
    assert_eq!(read["response"], answer);

    server.stop().await;
    Ok(())
}
