// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent, SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::{DefaultServerDependencies, TaskController},
    mock_dependencies::{MockServerDependencies, ScenarioPlaybackOptions},
    state::AppState,
};
use async_trait::async_trait;
use reqwest::StatusCode;
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::JoinHandle,
};
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-m17-{name}-{}.log", Uuid::new_v4()));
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

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;

    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;

    Ok(RunningServer { base_url, handle })
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }

        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn raw_http_get_status(base_url: &str, path: &str) -> anyhow::Result<StatusCode> {
    let authority = base_url
        .strip_prefix("http://")
        .ok_or_else(|| anyhow::anyhow!("test server URL is not http: {base_url}"))?;
    let mut stream = TcpStream::connect(authority).await?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let response = String::from_utf8_lossy(&response);
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or_else(|| anyhow::anyhow!("raw response did not include a status line"))?
        .parse::<u16>()?;

    Ok(StatusCode::from_u16(status)?)
}

fn sample_task_request(workspace: &Path, prompt: &str) -> CreateTaskRequest {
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

/// A `TaskController` that records every structured prompt the delivery
/// boundary hands to the agent.
///
/// Session-bound `/respond` must not merely *mark* a feedback answer delivered:
/// the composed message has to cross the live transport exactly once. Recording
/// the transport is the only way a test can tell an honest `answered` from a
/// bookkeeping-only one, and it is what makes the exact-replay assertion below
/// meaningful (a replay must return the committed answer without re-sending).
#[derive(Default)]
struct RecordingController {
    prompts: Mutex<Vec<(String, String)>>,
}

impl RecordingController {
    fn prompts_for(&self, session_id: &str) -> Vec<String> {
        self.prompts
            .lock()
            .expect("prompt recorder is not poisoned")
            .iter()
            .filter(|(session, _)| session == session_id)
            .map(|(_, message)| message.clone())
            .collect()
    }
}

#[async_trait]
impl TaskController for RecordingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.prompts
            .lock()
            .expect("prompt recorder is not poisoned")
            .push((session_id.to_string(), message.to_string()));
        Ok(())
    }
}

/// Models a live REST-launched session: `executor.rs` launches every REST
/// session with `--non-interactive`, so its one-turn ACP launcher registers a
/// recorder and never a structured-prompt consumer. Leaving `send_prompt` and
/// `structured_prompt_ready` at their trait defaults reproduces that exactly,
/// and `inject_message` records the terminal route the delivery must take.
#[derive(Default)]
struct NoPromptConsumerController {
    terminal: Mutex<Vec<(String, String)>>,
}

impl NoPromptConsumerController {
    fn terminal(&self) -> Vec<(String, String)> {
        self.terminal.lock().expect("terminal recorder is not poisoned").clone()
    }
}

#[async_trait]
impl TaskController for NoPromptConsumerController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.terminal
            .lock()
            .expect("terminal recorder is not poisoned")
            .push((session_id.to_string(), message.to_string()));
        Ok(())
    }
}

/// Bring up the real handler stack over the production database-backed session
/// store (the only store that owns a durable delivery inbox) plus a recording
/// live-transport double.
///
/// `Session-Lifecycle.md` makes the durable inbox a precondition of
/// session-bound delivery, so these tests deliberately use the production store
/// rather than a test store that would have to fake the journal.
async fn create_m17_delivery_server(
    temp: &Path,
) -> anyhow::Result<(RunningServer, AppState, Arc<RecordingController>)> {
    let controller = Arc::new(RecordingController::default());
    let (server, state) = create_m17_delivery_server_with(temp, controller.clone()).await?;
    Ok((server, state, controller))
}

/// The same stack over an explicit live-transport double, so a test can model
/// a launcher that registers no structured-prompt consumer at all.
async fn create_m17_delivery_server_with(
    temp: &Path,
    controller: Arc<dyn TaskController>,
) -> anyhow::Result<(RunningServer, AppState)> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let mut state = DefaultServerDependencies::new_read_only(config).await?.into_state();
    state.task_controller = Some(controller);
    let server = start_server(state.clone()).await?;
    Ok((server, state))
}

/// Create a task over HTTP (so the task + session rows the feedback and
/// delivery journals reference really exist) and force the session into
/// `status`, the liveness the delivery router keys off.
async fn create_task_with_session_status(
    server: &RunningServer,
    state: &AppState,
    workspace: &Path,
    prompt: &str,
    status: SessionStatus,
) -> anyhow::Result<(String, String)> {
    let rest_client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = rest_client.create_task(&sample_task_request(workspace, prompt)).await?;
    let session_id = task.session_ids.first().cloned().expect("session id");
    let mut internal = state
        .session_store
        .get_session(&session_id)
        .await?
        .expect("session exists after create_task");
    internal.session.status = status;
    state.session_store.update_session(&session_id, &internal).await?;
    Ok((task.task_id, session_id))
}

async fn create_session_feedback(
    http: &reqwest::Client,
    base_url: &str,
    task_id: &str,
    session_id: &str,
) -> anyhow::Result<String> {
    let response = http
        .post(format!("{base_url}/api/v1/tasks/{task_id}/feedback"))
        .json(&json!({
            "type": "custom_form",
            "question": "Provide deployment details",
            "sessionId": session_id,
            "context": { "source": "m17-respond-test" },
            "contentDir": "custom-form",
        }))
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    assert_eq!(status, StatusCode::OK, "create feedback body={text}");
    let body: serde_json::Value = serde_json::from_str(&text)?;
    Ok(body["id"].as_str().expect("feedback id").to_string())
}

async fn respond_to_feedback(
    http: &reqwest::Client,
    base_url: &str,
    task_id: &str,
    feedback_id: &str,
    body: serde_json::Value,
) -> anyhow::Result<(StatusCode, serde_json::Value)> {
    let response = http
        .post(format!(
            "{base_url}/api/v1/tasks/{task_id}/feedback/{feedback_id}/respond"
        ))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    let json = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({ "__unparsed_body__": text.clone() }));
    Ok((status, json))
}

async fn get_feedback(
    http: &reqwest::Client,
    base_url: &str,
    task_id: &str,
    feedback_id: &str,
) -> anyhow::Result<serde_json::Value> {
    let response = http
        .get(format!(
            "{base_url}/api/v1/tasks/{task_id}/feedback/{feedback_id}"
        ))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    Ok(response.json().await?)
}

async fn create_m17_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (mut state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(
        abort_handles.is_empty(),
        "M17 tests use read-only dependencies and should not start task execution"
    );
    // Every feedback request names the session that asks it, so an answer is
    // delivered to that session, which needs a task controller. The harness's
    // recording controller stands in for a running agent: these tests are
    // about the feedback API, and a real agent cannot run in them.
    state.task_controller = Some(std::sync::Arc::new(
        ah_rest_server::test_harness::test_controller::TestTaskController::new(),
    )
        as std::sync::Arc<dyn ah_rest_server::dependencies::TaskController>);
    start_server(state).await
}

/// Every feedback request names the session that asks it: a create without
/// `sessionId` (or with a blank one) is refused with `400` naming the field,
/// and nothing is stored; the same create naming the task's session succeeds,
/// and the request records that session, so it is listed under it.
///
/// Fails if the server accepts a request that no session owns, which would
/// leave an async request that is no session's inbox item, or if it drops the
/// session it was given.
///
/// @tag agent-question
/// @tag ah-rest-server
/// @spec specs/REST-Service/API.md
#[tokio::test]
async fn test_feedback_create_requires_the_asking_session() -> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-create-requires-session");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let server = create_m17_server(temp.path()).await?;
    let rest_client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = rest_client
        .create_task(&sample_task_request(&workspace, "m17 session required"))
        .await?;
    let session_id = task.session_ids.first().cloned().expect("session id");
    let task_id = task.task_id;
    log.record(format!("task_id={task_id} session_id={session_id}"));
    let http = reqwest::Client::new();
    let create = |body: serde_json::Value| {
        http.post(format!(
            "{}/api/v1/tasks/{task_id}/feedback",
            server.base_url
        ))
        .json(&body)
        .send()
    };
    let question = json!({ "type": "question", "question": "Ship it?" });

    for (label, body) in [
        ("missing", question.clone()),
        (
            "blank",
            json!({ "type": "question", "question": "Ship it?", "sessionId": "  " }),
        ),
        (
            "null",
            json!({ "type": "question", "question": "Ship it?", "sessionId": null }),
        ),
    ] {
        let response = create(body).await?;
        let status = response.status();
        let text = response.text().await?;
        log.record(format!("{label}: status={status} body={text}"));
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: body={text}");
        let problem: serde_json::Value = serde_json::from_str(&text)?;
        assert!(
            problem["detail"].as_str().is_some_and(|detail| detail.contains("sessionId")),
            "{label}: the refusal names the field: {text}"
        );
    }
    let listed: serde_json::Value = http
        .get(format!(
            "{}/api/v1/tasks/{task_id}/feedback",
            server.base_url
        ))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(
        listed["total"], 0,
        "a refused create stores nothing: {listed}"
    );

    let mut named = question;
    named["sessionId"] = json!(session_id);
    let response = create(named).await?;
    let status = response.status();
    let text = response.text().await?;
    log.record(format!("named: status={status} body={text}"));
    assert_eq!(status, StatusCode::OK, "body={text}");
    let created: serde_json::Value = serde_json::from_str(&text)?;
    let feedback_id = created["id"].as_str().expect("feedback id");

    let stored = get_feedback(&http, &server.base_url, &task_id, feedback_id).await?;
    assert_eq!(stored["sessionId"], session_id, "stored={stored}");
    let by_session: serde_json::Value = http
        .get(format!(
            "{}/api/v1/tasks/{task_id}/feedback?sessionId={session_id}",
            server.base_url
        ))
        .send()
        .await?
        .json()
        .await?;
    log.record(format!("listed by session: {by_session}"));
    assert_eq!(
        by_session["total"], 1,
        "listed under its session: {by_session}"
    );
    assert_eq!(by_session["items"][0]["id"], feedback_id);

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_feedback_content_serving_security() -> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-content-security");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let server = create_m17_server(temp.path()).await?;
    let rest_client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = rest_client
        .create_task(&sample_task_request(
            &workspace,
            "complete REST M17 feedback",
        ))
        .await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    log.record(format!("task_id={} session_id={session_id}", task.task_id));

    let http = reqwest::Client::new();
    let feedback = http
        .post(format!(
            "{}/api/v1/tasks/{}/feedback",
            server.base_url, task.task_id
        ))
        .json(&json!({
            "type": "custom_form",
            "question": "Provide deployment details",
            "sessionId": session_id,
            "attachments": [
                { "type": "image", "src": "assets/preview.png", "width": 64, "height": 64 }
            ],
            "context": { "source": "m17-test" },
            "timeout": "30m",
            "expiresAt": "2026-05-14T12:30:00Z"
        }))
        .send()
        .await?;
    let feedback_status = feedback.status();
    let feedback_text = feedback.text().await?;
    assert_eq!(feedback_status, StatusCode::OK, "body={feedback_text}");
    let feedback_body: serde_json::Value = serde_json::from_str(&feedback_text)?;
    let feedback_id = feedback_body["id"].as_str().expect("feedback id").to_string();
    assert_eq!(
        feedback_body["links"]["content"],
        format!(
            "/api/v1/tasks/{}/feedback/{feedback_id}/content/",
            task.task_id
        )
    );

    let content_base = format!(
        "{}/api/v1/tasks/{}/feedback/{feedback_id}/content",
        server.base_url, task.task_id
    );
    let index_response = http
        .put(format!("{content_base}/index.html"))
        .header("content-type", "text/html")
        .body(
            r#"<!doctype html><html><body><script src="/api/v1/feedback-client.js"></script><button id="submit">Submit</button><script>document.getElementById('submit').onclick=()=>AhFeedback.submit({deploy:true});</script></body></html>"#,
        )
        .send()
        .await?;
    assert_eq!(index_response.status(), StatusCode::OK);

    let image_response = http
        .put(format!("{content_base}/assets/preview.png"))
        .header("content-type", "image/png")
        .body(vec![137, 80, 78, 71])
        .send()
        .await?;
    assert_eq!(image_response.status(), StatusCode::OK);

    let list_response = http.get(&content_base).header("accept", "application/json").send().await?;
    assert_eq!(list_response.status(), StatusCode::OK);
    assert_eq!(
        list_response.headers()["content-security-policy"],
        "sandbox allow-scripts; default-src 'self' 'unsafe-inline' data: blob: https:; connect-src 'self'; frame-src 'self' https:; form-action 'none'; base-uri 'none'"
    );
    assert_eq!(list_response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        list_response.headers()["cache-control"],
        "private, no-store"
    );
    let listing: serde_json::Value = list_response.json().await?;
    assert_eq!(listing["total"], 2);
    let listed_paths: Vec<String> = listing["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["path"].as_str().expect("path").to_string())
        .collect();
    assert!(listed_paths.contains(&"index.html".to_string()));
    assert!(listed_paths.contains(&"assets/preview.png".to_string()));

    let served_index = http.get(format!("{content_base}/")).send().await?;
    assert_eq!(served_index.status(), StatusCode::OK);
    assert_eq!(
        served_index.headers()["content-type"],
        "text/html; charset=utf-8"
    );
    assert_eq!(served_index.headers()["x-content-type-options"], "nosniff");
    assert!(served_index.text().await?.contains("AhFeedback.submit"));

    let helper = http
        .get(format!("{}/api/v1/feedback-client.js", server.base_url))
        .send()
        .await?;
    assert_eq!(helper.status(), StatusCode::OK);
    assert_eq!(helper.headers()["x-ah-feedback-protocol"], "ah.feedback.v1");
    assert_eq!(helper.headers()["x-ah-feedback-client-version"], "1.0.0");
    // Revalidated, never `immutable`: the URL is not versioned.
    assert_eq!(helper.headers()["cache-control"], "public, no-cache");
    assert!(helper.text().await?.contains("ah.feedback.v1"));

    // The feedback kit beside the helper: its stylesheet and its reference.
    for (path, content_type, needle) in [
        ("feedback-kit.css", "text/css; charset=utf-8", ".ah-actions"),
        (
            "feedback-kit.md",
            "text/markdown; charset=utf-8",
            "data-ah-submit",
        ),
    ] {
        let kit = http.get(format!("{}/api/v1/{path}", server.base_url)).send().await?;
        assert_eq!(kit.status(), StatusCode::OK, "{path}");
        assert_eq!(kit.headers()["content-type"], content_type, "{path}");
        assert_eq!(kit.headers()["cache-control"], "public, no-cache", "{path}");
        assert!(kit.text().await?.contains(needle), "{path}");
    }

    let traversal_status = raw_http_get_status(
        &server.base_url,
        &format!(
            "/api/v1/tasks/{}/feedback/{feedback_id}/content/%2e%2e/secret.html",
            task.task_id
        ),
    )
    .await?;
    assert_eq!(traversal_status, StatusCode::BAD_REQUEST);

    let encoded_backslash_status = raw_http_get_status(
        &server.base_url,
        &format!(
            "/api/v1/tasks/{}/feedback/{feedback_id}/content/assets%5csecret.html",
            task.task_id
        ),
    )
    .await?;
    assert_eq!(encoded_backslash_status, StatusCode::BAD_REQUEST);

    let unsupported = http.put(format!("{content_base}/malware.exe")).body("nope").send().await?;
    assert_eq!(unsupported.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let unsupported_problem: serde_json::Value = unsupported.json().await?;
    assert_eq!(unsupported_problem["title"], "Unsupported Media Type");

    let oversized = http
        .put(format!("{content_base}/too-large.bin"))
        .body(vec![0_u8; (50 * 1024 * 1024) + 1])
        .send()
        .await?;
    assert_eq!(oversized.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let oversized_html = http
        .put(format!("{content_base}/too-large.html"))
        .body(vec![b'a'; (50 * 1024 * 1024) + 1])
        .send()
        .await?;
    assert_eq!(oversized_html.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let oversized_problem: serde_json::Value = oversized_html.json().await?;
    assert_eq!(oversized_problem["title"], "Payload Too Large");

    let content_root =
        workspace.join(".ah").join("feedback").join(&task.task_id).join(&feedback_id);
    let aggregate_path = content_root.join("assets").join("aggregate.mp4");
    File::create(&aggregate_path)?.set_len((500 * 1024 * 1024) + 1)?;
    let aggregate_rejected =
        http.put(format!("{content_base}/notes.txt")).body("small").send().await?;
    assert_eq!(aggregate_rejected.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let deleted = http.delete(format!("{content_base}/assets/preview.png")).send().await?;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    let missing = http.get(format!("{content_base}/assets/preview.png")).send().await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    server.stop().await;
    Ok(())
}

/// `POST .../respond` for feedback bound to a **live** session must deliver the
/// composed answer over the live transport and finalize the feedback row in the
/// same durable transaction that acknowledges the delivery.
///
/// This is the documented `answered` outcome
/// (`specs/REST-Service/API.md`, "Session-bound feedback is finalized by
/// the durable inbox"), and the atomic finalization required by
/// `specs/Session-Lifecycle.md`.
#[tokio::test]
async fn test_session_feedback_respond_delivers_over_live_transport() -> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-respond-live");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let (server, state, controller) = create_m17_delivery_server(temp.path()).await?;
    let (task_id, session_id) = create_task_with_session_status(
        &server,
        &state,
        &workspace,
        "m17 respond over live transport",
        SessionStatus::Running,
    )
    .await?;
    log.record(format!("task_id={task_id} session_id={session_id}"));

    let http = reqwest::Client::new();
    let feedback_id =
        create_session_feedback(&http, &server.base_url, &task_id, &session_id).await?;

    let answer = json!({ "environment": "staging", "release": "m17" });
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": answer, "comment": "ship it" }),
    )
    .await?;
    log.record(format!("respond status={status} body={body}"));
    assert_eq!(status, StatusCode::OK, "respond body={body}");
    assert_eq!(body["status"], "answered", "respond body={body}");
    assert_eq!(
        body["delivery_operation_state"], "delivered",
        "respond body={body}"
    );
    assert!(
        body["delivery_operation_id"].is_string(),
        "a delivered session answer must report its durable operation identity: {body}"
    );
    assert_eq!(body["response"], answer);
    assert_eq!(body["comment"], "ship it");

    // The answer is only honest if it actually crossed the transport, and the
    // composed wire form is answer + blank line + comment.
    let delivered = controller.prompts_for(&session_id);
    assert_eq!(
        delivered.len(),
        1,
        "exactly one message must reach the agent, got {delivered:?}"
    );
    assert_eq!(delivered[0], format!("{}\n\nship it", answer));

    let stored = get_feedback(&http, &server.base_url, &task_id, &feedback_id).await?;
    assert_eq!(stored["status"], "answered", "stored={stored}");
    assert_eq!(stored["response"], answer);
    assert_eq!(stored["comment"], "ship it");
    assert_eq!(stored["sessionId"], session_id);

    // An exact replay (a lost success response) returns the committed decision
    // without re-sending it to the agent.
    let (replay_status, replay_body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": answer, "comment": "ship it" }),
    )
    .await?;
    assert_eq!(replay_status, StatusCode::OK, "replay body={replay_body}");
    assert_eq!(replay_body["status"], "answered");
    assert_eq!(
        controller.prompts_for(&session_id).len(),
        1,
        "an exact replay must not deliver a second copy"
    );

    // A different answer for an already-finalized request is a real conflict.
    let (conflict_status, conflict_body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": { "environment": "production" } }),
    )
    .await?;
    assert_eq!(
        conflict_status,
        StatusCode::CONFLICT,
        "conflict body={conflict_body}"
    );
    assert_eq!(
        controller.prompts_for(&session_id).len(),
        1,
        "a conflicting retry must not deliver anything"
    );

    log.record("live-transport respond verified");
    server.stop().await;
    Ok(())
}

/// `POST .../respond` for feedback bound to a **live** session whose launcher
/// registered no structured-prompt consumer -- the shape of every
/// REST-launched session -- reaches the documented `answered` outcome by
/// delivering the answer over the session's terminal.
///
/// `specs/REST-Service/API.md` admits `409 Conflict` on this route only for a
/// request that is already `answered`, `expired` or `withdrawn`, and
/// `specs/Agent-Feedback.md` has the asking agent blocking on
/// `GET /feedback/{fid}` until the status leaves `pending`. A rejection here
/// therefore strands the requester forever, so delivery is liveness-agnostic:
/// the answer goes to the PTY that wraps the TUI, and the row, the session
/// history and the durable operation finalize in one transaction.
#[tokio::test]
async fn test_session_feedback_respond_to_live_session_without_prompt_consumer_is_answered()
-> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-respond-live-without-consumer");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let controller = Arc::new(NoPromptConsumerController::default());
    let (server, state) = create_m17_delivery_server_with(temp.path(), controller.clone()).await?;
    let (task_id, session_id) = create_task_with_session_status(
        &server,
        &state,
        &workspace,
        "m17 respond to a live session without a prompt consumer",
        SessionStatus::Running,
    )
    .await?;
    log.record(format!("task_id={task_id} session_id={session_id}"));

    let http = reqwest::Client::new();
    let feedback_id =
        create_session_feedback(&http, &server.base_url, &task_id, &session_id).await?;

    let answer = json!({ "environment": "staging", "release": "m17" });
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": answer, "comment": "ship it" }),
    )
    .await?;
    log.record(format!("respond status={status} body={body}"));
    assert_eq!(status, StatusCode::OK, "respond body={body}");
    assert_eq!(body["status"], "answered", "respond body={body}");
    assert_eq!(
        body["delivery_operation_state"], "delivered",
        "respond body={body}"
    );
    let operation_id = body["delivery_operation_id"]
        .as_str()
        .expect("a delivered answer reports its durable operation identity")
        .to_string();

    assert_eq!(
        controller.terminal(),
        vec![(session_id.clone(), format!("{answer}\n\nship it"))],
        "the answer must reach the agent over its terminal exactly once"
    );

    let stored = get_feedback(&http, &server.base_url, &task_id, &feedback_id).await?;
    assert_eq!(stored["status"], "answered", "stored={stored}");
    assert_eq!(stored["response"], answer);
    assert_eq!(stored["comment"], "ship it");

    let events = state.session_store.get_session_events(&session_id).await?;
    let responded = events
        .iter()
        .filter(|event| match event {
            SessionEvent::Log(entry) => {
                String::from_utf8_lossy(&entry.message).contains("\"feedback_responded\"")
            }
            _ => false,
        })
        .count();
    let rendered = events
        .iter()
        .map(|event| match event {
            SessionEvent::Log(entry) => {
                format!("log: {}", String::from_utf8_lossy(&entry.message))
            }
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>();
    log.record(format!(
        "feedback_responded_events={responded} events={rendered:?}"
    ));
    assert_eq!(
        responded, 1,
        "the answer publishes exactly one feedback_responded record: {rendered:?}"
    );

    // An exact replay (a lost success response) returns the committed decision
    // and creates no second durable operation.
    let (replay_status, replay_body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": answer, "comment": "ship it" }),
    )
    .await?;
    log.record(format!("replay status={replay_status} body={replay_body}"));
    assert_eq!(replay_status, StatusCode::OK, "replay body={replay_body}");
    assert_eq!(replay_body["status"], "answered");

    // A different answer for an already-finalized request is a real conflict --
    // the only 409 this route admits.
    let (conflict_status, conflict_body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": { "environment": "production" } }),
    )
    .await?;
    log.record(format!(
        "conflict status={conflict_status} body={conflict_body}"
    ));
    assert_eq!(
        conflict_status,
        StatusCode::CONFLICT,
        "conflict body={conflict_body}"
    );

    let operations = state
        .session_store
        .session_delivery_store(ah_local_db::TenantContext::default().org_id().as_str())
        .expect("durable delivery journal")
        .list_for_session(&session_id)
        .await?;
    log.record(format!("operations={operations:?}"));
    assert_eq!(
        operations
            .iter()
            .map(|operation| (operation.operation_id.as_str(), operation.state.as_str()))
            .collect::<Vec<_>>(),
        vec![(operation_id.as_str(), "delivered")],
        "the replay and the conflict must not create a second durable operation"
    );
    assert_eq!(
        controller.terminal().len(),
        1,
        "neither the replay nor the conflict may deliver a second copy: {:?}",
        controller.terminal()
    );

    log.record("live-without-consumer respond verified");
    server.stop().await;
    Ok(())
}

/// `POST .../respond` for feedback bound to a **dormant** session must reserve
/// the resume durably, materialize the runtime, deliver, and only then finalize
/// the feedback row -- reaching the same documented `answered` outcome.
///
/// This is the path the WebUI E2E `e2e_complete_rest_m17_custom_form_feedback`
/// exercises: a freshly created (`queued`, therefore dormant) session answers a
/// custom form. It regression-guards the durable inbox reservation
/// (`sessions.status -> resuming`) staying visible to the store the resume
/// materializer re-reads status through.
#[tokio::test]
async fn test_session_feedback_respond_resumes_dormant_session() -> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-respond-dormant");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let (server, state, controller) = create_m17_delivery_server(temp.path()).await?;
    // `Queued` is `Dormant` liveness, exactly what `POST /tasks` leaves behind
    // when no executor has picked the session up yet.
    let (task_id, session_id) = create_task_with_session_status(
        &server,
        &state,
        &workspace,
        "m17 respond resumes dormant session",
        SessionStatus::Queued,
    )
    .await?;
    log.record(format!("task_id={task_id} session_id={session_id}"));

    let http = reqwest::Client::new();
    let feedback_id =
        create_session_feedback(&http, &server.base_url, &task_id, &session_id).await?;

    let answer = json!({ "environment": "staging", "checks": ["database", "cache"] });
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": answer }),
    )
    .await?;
    log.record(format!("respond status={status} body={body}"));
    assert_eq!(status, StatusCode::OK, "respond body={body}");
    assert_eq!(body["status"], "answered", "respond body={body}");
    assert_eq!(
        body["delivery_operation_state"], "delivered",
        "respond body={body}"
    );

    let delivered = controller.prompts_for(&session_id);
    assert_eq!(
        delivered.len(),
        1,
        "the resumed runtime must receive the answer exactly once, got {delivered:?}"
    );
    assert_eq!(delivered[0], answer.to_string());

    let stored = get_feedback(&http, &server.base_url, &task_id, &feedback_id).await?;
    assert_eq!(stored["status"], "answered", "stored={stored}");
    assert_eq!(stored["response"], answer);

    // The resume left the session live rather than stranded in `resuming`.
    let internal = state
        .session_store
        .get_session(&session_id)
        .await?
        .expect("session still exists");
    assert_eq!(internal.session.status, SessionStatus::Running);

    log.record("dormant-resume respond verified");
    server.stop().await;
    Ok(())
}

/// A session that is already being materialized (`provisioning`, i.e.
/// `Resuming` liveness) has an owning materializer, so the answer is queued
/// behind it instead of being delivered inline.
///
/// `specs/REST-Service/API.md` documents this as the `pending` success
/// outcome: the answer is durably committed and will be delivered, and the
/// feedback row stays `pending` until the materializer acknowledges. Pinning it
/// keeps the endpoint from being "fixed" by finalizing the feedback row before
/// delivery is acknowledged, which is precisely what
/// `specs/Session-Lifecycle.md` forbids.
#[tokio::test]
async fn test_session_feedback_respond_reports_pending_when_queued_behind_materializer()
-> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-respond-pending");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let (server, state, controller) = create_m17_delivery_server(temp.path()).await?;
    let (task_id, session_id) = create_task_with_session_status(
        &server,
        &state,
        &workspace,
        "m17 respond queues behind materializer",
        SessionStatus::Provisioning,
    )
    .await?;
    log.record(format!("task_id={task_id} session_id={session_id}"));

    let http = reqwest::Client::new();
    let feedback_id =
        create_session_feedback(&http, &server.base_url, &task_id, &session_id).await?;

    let answer = json!({ "environment": "staging" });
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": answer }),
    )
    .await?;
    log.record(format!("respond status={status} body={body}"));
    assert_eq!(status, StatusCode::OK, "respond body={body}");
    assert_eq!(body["status"], "pending", "respond body={body}");
    assert_eq!(
        body["delivery_operation_state"], "pending",
        "respond body={body}"
    );
    assert_eq!(
        body["message"], "Feedback response queued for the active session materializer",
        "respond body={body}"
    );
    assert!(
        controller.prompts_for(&session_id).is_empty(),
        "a queued answer must not be delivered inline"
    );

    // The feedback row is finalized by the materializer, not by the accepting
    // request: it stays pending, and the accepted answer is not yet published.
    let stored = get_feedback(&http, &server.base_url, &task_id, &feedback_id).await?;
    assert_eq!(stored["status"], "pending", "stored={stored}");

    log.record("queued-pending respond verified");
    server.stop().await;
    Ok(())
}

/// The mock control plane the WebUI Playwright suite runs against must support
/// session-bound feedback delivery.
///
/// `webui/e2e-tests/start-servers.sh` starts `mock_server
/// --no-default-scenarios`, which selects `MockControlSessionStore`. When that
/// store had no durable inbox, `/respond` answered every session-bound
/// submission with `501 Not Implemented` -- a *harness* capability gap that read
/// on the wire exactly like a product limitation, and which silently inverted
/// the endpoint's semantics for the whole browser suite.
///
/// This test is the Rust-side guard for that: it drives the same store the E2E
/// harness uses and asserts the documented outcome, so the browser suite can
/// never again be the only thing that notices.
#[tokio::test]
async fn test_mock_control_plane_delivers_session_feedback() -> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-respond-mock-control-plane");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        enable_cors: true,
        ..ServerConfig::default()
    };
    // No scenario files => `MockControlSessionStore`, i.e. the exact control
    // plane `--no-default-scenarios` gives the Playwright suite.
    let state = MockServerDependencies::with_options(config, ScenarioPlaybackOptions::default())
        .await?
        .into_state();
    let server = start_server(state.clone()).await?;

    let rest_client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = rest_client
        .create_task(&sample_task_request(
            &workspace,
            "m17 mock control plane feedback",
        ))
        .await?;
    let session_id = task.session_ids.first().cloned().expect("session id");
    log.record(format!("task_id={} session_id={session_id}", task.task_id));

    let http = reqwest::Client::new();
    let feedback_id =
        create_session_feedback(&http, &server.base_url, &task.task_id, &session_id).await?;

    let answer = json!({ "environment": "staging", "release": "m17" });
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task.task_id,
        &feedback_id,
        json!({ "response": answer }),
    )
    .await?;
    log.record(format!("respond status={status} body={body}"));
    assert_ne!(
        status,
        StatusCode::NOT_IMPLEMENTED,
        "the mock control plane must own a durable delivery inbox: {body}"
    );
    assert_eq!(status, StatusCode::OK, "respond body={body}");
    assert_eq!(body["status"], "answered", "respond body={body}");
    assert_eq!(
        body["delivery_operation_state"], "delivered",
        "respond body={body}"
    );

    let stored = get_feedback(&http, &server.base_url, &task.task_id, &feedback_id).await?;
    assert_eq!(stored["status"], "answered", "stored={stored}");
    assert_eq!(stored["response"], answer);

    log.record("mock control plane respond verified");
    server.stop().await;
    Ok(())
}

/// Minimal scenario whose timeline is idle for the duration of a test.
///
/// `ah_scenario_format::PlaybackIterator::new` unconditionally prepends
/// `queued` then `running` at t=0, so *every* scenario session starts live.
/// After that pair, this fixture's next event is an hour out, which makes the
/// session status stable for the test and lets it pin the liveness it wants to
/// exercise instead of racing the playback producer.
const IDLE_AFTER_START_SCENARIO: &str = r#"
name: m17-scenario-delivery-idle
initialPrompt: m17 scenario control plane delivery
timeline:
  - llmResponse:
      - think:
          - relativeTime: 3600000
            content: 'idle while the delivery regression drives the session explicitly'
"#;

/// Scenario whose timeline moves the session *after* `POST /tasks` has
/// returned, so a status observed in SQL afterwards can only have come from
/// playback's write-through and not from `create_task`'s session-row UPSERT.
const DELAYED_STATUS_SCENARIO: &str = r#"
name: m17-scenario-delayed-status
initialPrompt: m17 scenario delayed status
timeline:
  - advanceMs: 1500
  - status: paused
  - llmResponse:
      - think:
          - relativeTime: 3600000
            content: 'idle after the delayed transition'
"#;

/// Bring up the scenario-driven mock server -- the store `mock_server
/// --scenarios <dir>` installs (`ScenarioSessionStore`).
async fn create_scenario_mock_server(temp: &Path) -> anyhow::Result<(RunningServer, AppState)> {
    let scenario = temp.join("m17-scenario-delivery-idle.yaml");
    fs::write(&scenario, IDLE_AFTER_START_SCENARIO)?;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        enable_cors: true,
        ..ServerConfig::default()
    };
    // A non-empty `scenario_files` is what selects `ScenarioSessionStore` over
    // `MockControlSessionStore` in `MockServerDependencies::with_options`.
    let state = MockServerDependencies::with_options(
        config,
        ScenarioPlaybackOptions {
            scenario_files: vec![scenario],
            speed_multiplier: 1.0,
            linger_after_timeline_secs: None,
            symbols: None,
        },
    )
    .await?
    .into_state();
    let server = start_server(state.clone()).await?;
    Ok((server, state))
}

/// Create a task on the scenario server and pin its session to `status`.
///
/// Playback is an *asynchronous* status producer for this store, so the pin has
/// to happen after the timeline's mandatory `queued`/`running` pair, not before
/// it. Waiting for `Running` synchronises with that documented start of every
/// timeline rather than masking a race: the fixture's next event is an hour
/// away, so nothing moves the session afterwards. `update_session` then writes
/// the pinned status to both the cache and the durable `sessions` row, so the
/// two agree regardless of how playback's write-through interleaved with
/// `create_task`'s session-row UPSERT.
async fn create_scenario_task_pinned_to(
    server: &RunningServer,
    state: &AppState,
    workspace: &Path,
    prompt: &str,
    status: SessionStatus,
) -> anyhow::Result<(String, String)> {
    let rest_client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = rest_client.create_task(&sample_task_request(workspace, prompt)).await?;
    let session_id = task.session_ids.first().cloned().expect("session id");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let observed = state
            .session_store
            .get_session(&session_id)
            .await?
            .expect("session exists after create_task")
            .session
            .status;
        if observed == SessionStatus::Running {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "scenario playback never reached Running (observed {observed})"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mut internal = state
        .session_store
        .get_session(&session_id)
        .await?
        .expect("session exists after playback start");
    internal.session.status = status;
    state.session_store.update_session(&session_id, &internal).await?;
    Ok((task.task_id, session_id))
}

/// The scenario-driven mock server must support session-bound feedback
/// delivery, exactly like the no-scenario mock control plane.
///
/// `ScenarioSessionStore` had the same durable-inbox gap
/// `MockControlSessionStore` was fixed for: it inherited
/// `SessionStore::session_delivery_store`'s `None` default, so every
/// session-bound `POST /tasks/{id}/feedback/{fid}/respond` answered
/// `501 Not Implemented`. That is a harness capability gap read on the wire as
/// a product limitation -- `DatabaseSessionStore` always returns `Some`, so the
/// 501 is unreachable in production and was therefore invisible to the whole
/// Rust suite.
///
/// This case pins the two mechanisms that make session-bound delivery work for
/// a cache-backed store, and fails if either regresses:
///
/// 1. the durable inbox exists (otherwise: `501`); and
/// 2. `get_session` reports the resume the inbox reserved directly in SQL
///    (otherwise `RestSessionResumer::materialize_handle` aborts the dormant
///    resume as `NotRunning`, the answer is never transported, and the session
///    never reaches `Running`).
///
/// The asserted outcomes are the ones `specs/REST-Service/API.md`
/// documents for `/respond`.
#[tokio::test]
async fn test_scenario_control_plane_delivers_session_feedback() -> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-respond-scenario-control-plane");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let (server, state) = create_scenario_mock_server(temp.path()).await?;
    let (task_id, session_id) = create_scenario_task_pinned_to(
        &server,
        &state,
        &workspace,
        "m17 scenario control plane feedback",
        // Dormant, so the answer has to travel the durable reserve -> resume
        // recipe and therefore exercises the SQL status read-back too.
        SessionStatus::Queued,
    )
    .await?;
    log.record(format!("task_id={task_id} session_id={session_id}"));

    let http = reqwest::Client::new();
    let feedback_id =
        create_session_feedback(&http, &server.base_url, &task_id, &session_id).await?;

    let answer = json!({ "environment": "staging", "release": "m17-scenario" });
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": answer }),
    )
    .await?;
    log.record(format!("respond status={status} body={body}"));
    assert_ne!(
        status,
        StatusCode::NOT_IMPLEMENTED,
        "the scenario control plane must own a durable delivery inbox: {body}"
    );
    assert_eq!(status, StatusCode::OK, "respond body={body}");
    assert_eq!(body["status"], "answered", "respond body={body}");
    assert_eq!(
        body["delivery_operation_state"], "delivered",
        "respond body={body}"
    );

    let stored = get_feedback(&http, &server.base_url, &task_id, &feedback_id).await?;
    assert_eq!(stored["status"], "answered", "stored={stored}");
    assert_eq!(stored["response"], answer);

    // The resume left the session live rather than stranded in `resuming`,
    // which is only possible if the store adopted the durable inbox's SQL
    // status transitions.
    let internal = state
        .session_store
        .get_session(&session_id)
        .await?
        .expect("session still exists");
    assert_eq!(internal.session.status, SessionStatus::Running);

    log.record("scenario control plane respond verified");
    server.stop().await;
    Ok(())
}

/// `POST /sessions/{id}/prompt` shares the same durable-inbox precondition as
/// `/respond` (`handlers/sessions.rs`, "session delivery requires the durable
/// inbox"), and had no mock-harness coverage at all -- so a scenario-driven
/// server silently answered every prompt with `501 Not Implemented` too.
#[tokio::test]
async fn test_scenario_control_plane_delivers_session_prompt() -> anyhow::Result<()> {
    let mut log = TestLog::new("prompt-scenario-control-plane");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let (server, state) = create_scenario_mock_server(temp.path()).await?;
    let (task_id, session_id) = create_scenario_task_pinned_to(
        &server,
        &state,
        &workspace,
        "m17 scenario control plane prompt",
        SessionStatus::Queued,
    )
    .await?;
    log.record(format!("task_id={task_id} session_id={session_id}"));

    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            server.base_url
        ))
        .json(&json!({ "prompt": "scenario prompt must reach the resumed runtime" }))
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    let body: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|_| json!({ "__unparsed_body__": text }));
    log.record(format!("prompt status={status} body={body}"));

    assert_ne!(
        status,
        StatusCode::NOT_IMPLEMENTED,
        "the scenario control plane must own a durable delivery inbox: {body}"
    );
    assert_eq!(status, StatusCode::OK, "prompt body={body}");
    assert_eq!(body["accepted"], true, "prompt body={body}");
    assert_eq!(body["deliveryState"], "delivered", "prompt body={body}");

    let internal = state
        .session_store
        .get_session(&session_id)
        .await?
        .expect("session still exists");
    assert_eq!(internal.session.status, SessionStatus::Running);

    log.record("scenario control plane prompt verified");
    server.stop().await;
    Ok(())
}

/// A *live* scenario session must be delivered to over its live transport, not
/// resumed.
///
/// `sessions.status` is the durable inbox's live-vs-dormant routing input
/// (`SessionDeliveryOperation::enqueued_status`), and for a cache-backed store
/// the only thing that keeps that column truthful is the status write-through in
/// `ScenarioSessionStore::update_session` / `update_status`. Without it every
/// scenario session looks `queued` to the inbox no matter how far its timeline
/// has advanced, so a response to a *running* session takes the dormant resume
/// recipe: it reserves `resuming`, publishes `Resuming` to every SSE subscriber
/// and forces the session back to `Running`, overwriting whatever liveness the
/// scenario timeline had established.
///
/// The "no `Resuming` event" assertion is what distinguishes the two routes:
/// both end up `delivered`, only the dormant one churns the session's status.
#[tokio::test]
async fn test_scenario_control_plane_delivers_to_live_session_without_resuming()
-> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-respond-scenario-live-route");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let (server, state) = create_scenario_mock_server(temp.path()).await?;
    // Pinning through `update_session` both sets the cached status and writes it
    // through to the durable row, and clears the session's buffered events, so
    // everything observed below was produced by the delivery itself.
    let (task_id, session_id) = create_scenario_task_pinned_to(
        &server,
        &state,
        &workspace,
        "m17 scenario control plane live feedback",
        SessionStatus::Running,
    )
    .await?;
    log.record(format!("task_id={task_id} session_id={session_id}"));

    let http = reqwest::Client::new();
    let feedback_id =
        create_session_feedback(&http, &server.base_url, &task_id, &session_id).await?;
    let answer = json!({ "environment": "production", "release": "m17-scenario-live" });
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": answer }),
    )
    .await?;
    log.record(format!("respond status={status} body={body}"));
    assert_eq!(status, StatusCode::OK, "respond body={body}");
    assert_eq!(body["status"], "answered", "respond body={body}");
    assert_eq!(
        body["delivery_operation_state"], "delivered",
        "respond body={body}"
    );

    let events = state.session_store.get_session_events(&session_id).await?;
    let resuming_events = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                ah_rest_api_contract::SessionEvent::Status(status)
                    if status.status == SessionStatus::Resuming
            )
        })
        .count();
    log.record(format!(
        "resuming_events={resuming_events} events={events:?}"
    ));
    assert_eq!(
        resuming_events, 0,
        "a live session must be delivered to directly, never resumed: {events:?}"
    );

    let internal = state
        .session_store
        .get_session(&session_id)
        .await?
        .expect("session still exists");
    assert_eq!(internal.session.status, SessionStatus::Running);

    log.record("scenario control plane live route verified");
    server.stop().await;
    Ok(())
}

/// Scenario *timeline* status transitions must reach the durable `sessions` row.
///
/// `update_session` is not the only status producer for this store: timeline
/// playback drives `status` from a spawned task through `update_status`. That
/// path needs the same write-through, for the same reason
/// ([`test_scenario_control_plane_delivers_to_live_session_without_resuming`]):
/// `sessions.status` is the durable inbox's routing input.
///
/// The fixture's transitions are deliberately scheduled ~1.5s out, i.e. after
/// `POST /tasks` has returned and therefore after `create_task`'s session-row
/// UPSERT (`ON CONFLICT(id) DO UPDATE SET ... status = excluded.status`) has
/// already written `queued`. Observing `paused` in SQL afterwards can only mean
/// playback wrote it through.
#[tokio::test]
async fn test_scenario_playback_status_reaches_the_durable_session_row() -> anyhow::Result<()> {
    let mut log = TestLog::new("scenario-playback-status-write-through");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let scenario = temp.path().join("m17-scenario-delayed-status.yaml");
    fs::write(&scenario, DELAYED_STATUS_SCENARIO)?;
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        enable_cors: true,
        ..ServerConfig::default()
    };
    let state = MockServerDependencies::with_options(
        config,
        ScenarioPlaybackOptions {
            scenario_files: vec![scenario],
            speed_multiplier: 1.0,
            linger_after_timeline_secs: None,
            symbols: None,
        },
    )
    .await?
    .into_state();
    let server = start_server(state.clone()).await?;

    let rest_client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = rest_client
        .create_task(&sample_task_request(
            &workspace,
            "m17 scenario playback status write-through",
        ))
        .await?;
    let session_id = task.session_ids.first().cloned().expect("session id");
    log.record(format!("task_id={} session_id={session_id}", task.task_id));

    // Synchronise with the timeline's scheduled `paused` transition.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let observed = state
            .session_store
            .get_session(&session_id)
            .await?
            .expect("session exists after create_task")
            .session
            .status;
        if observed == SessionStatus::Paused {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "scenario playback never reached Paused (observed {observed})"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let persisted = ah_local_db::SessionStore::for_database(
        state.db.as_ref(),
        &ah_local_db::TenantContext::default(),
    )
    .get(&session_id)
    .await?
    .expect("create_task persisted a session row");
    log.record(format!("persisted_status={}", persisted.status));
    assert_eq!(
        persisted.status, "paused",
        "timeline playback must write its status through to the durable row"
    );

    log.record("scenario playback status write-through verified");
    server.stop().await;
    Ok(())
}

// =============================================================================
// Design-First Product Development M1: annotated visual feedback
// =============================================================================
//
// Every test below runs the real handler stack over the production database
// store. Attachments are fixture images uploaded through the real content
// endpoint, the respond side is driven by the test as the WebUI would drive
// it, and no test renders through a design tool or a model.

/// A 2x1 RGBA PNG: the smallest fixture that is a real, decodable image.
const FIXTURE_MOCKUP_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0xf4, 0x22, 0x7f,
    0x8a, 0x00, 0x00, 0x00, 0x0e, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x42, 0xff, 0x01, 0x0f, 0xf9, 0x03, 0xfd, 0x85, 0x11, 0x99, 0x76, 0x00, 0x00, 0x00, 0x00, 0x49,
    0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// Create a feedback request from a raw JSON body and return its id.
async fn create_feedback_with(
    http: &reqwest::Client,
    base_url: &str,
    task_id: &str,
    body: serde_json::Value,
) -> anyhow::Result<String> {
    let response = http
        .post(format!("{base_url}/api/v1/tasks/{task_id}/feedback"))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    assert_eq!(status, StatusCode::OK, "create feedback body={text}");
    let body: serde_json::Value = serde_json::from_str(&text)?;
    Ok(body["id"].as_str().expect("feedback id").to_string())
}

/// Upload a fixture image into a feedback content directory, as a remote agent
/// would (`PUT .../content/{path}`).
async fn upload_fixture_image(
    http: &reqwest::Client,
    base_url: &str,
    task_id: &str,
    feedback_id: &str,
    path: &str,
) -> anyhow::Result<()> {
    let response = http
        .put(format!(
            "{base_url}/api/v1/tasks/{task_id}/feedback/{feedback_id}/content/{path}"
        ))
        .header("content-type", "image/png")
        .body(FIXTURE_MOCKUP_PNG.to_vec())
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK, "upload {path}");
    Ok(())
}

/// Every string anywhere inside a JSON value.
fn json_strings(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) => out.push(text.clone()),
        serde_json::Value::Array(items) => items.iter().for_each(|item| json_strings(item, out)),
        serde_json::Value::Object(map) => map.values().for_each(|item| json_strings(item, out)),
        _ => {}
    }
}

/// A comment placed at a point on an attachment is returned with that location
/// in a coordinate space the agent can resolve.
///
/// The request is session-bound, so the answer crosses the real durable
/// delivery into the asking session. The test checks the location on both
/// paths an agent reads it from — the recorded row (`GET /feedback/{fid}`) and
/// the message the session received — and resolves it to the attachment's own
/// pixels with nothing but the response and the contract helpers. Fails if the
/// anchor is lost, which leaves the agent with prose it must disambiguate --
/// the round trip this milestone removes.
///
/// @tag agent-question
/// @tag ah-rest-server
/// @spec specs/Agent-Feedback.md
#[tokio::test]
async fn test_an_anchored_comment_round_trips_with_its_location() -> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-anchored-comment");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let (server, state, controller) = create_m17_delivery_server(temp.path()).await?;
    let (task_id, session_id) = create_task_with_session_status(
        &server,
        &state,
        &workspace,
        "m17 anchored comment",
        SessionStatus::Running,
    )
    .await?;
    let http = reqwest::Client::new();

    let request = |src: &str| {
        json!({
            "type": "question",
            "question": "Is this checkout screen what you had in mind?",
            "sessionId": session_id,
            "attachments": [{
                "id": "checkout",
                "type": "image",
                "src": src,
                "width": 640,
                "height": 360,
                "caption": "Checkout mockup"
            }]
        })
    };
    let anchored = |target: &str| {
        json!({
            "response": {
                "text": "Mostly right",
                "annotations": [{
                    "attachmentId": target,
                    "mark": { "kind": "pin", "at": { "x": 0.25, "y": 0.75 } },
                    "comment": "This button is too small"
                }]
            }
        })
    };

    // Failure path first, on the same scaffolding: an anchor naming an
    // attachment the request never offered is refused, nothing is delivered,
    // and the request stays answerable.
    let rejected_id = create_feedback_with(
        &http,
        &server.base_url,
        &task_id,
        request("assets/checkout.png"),
    )
    .await?;
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &rejected_id,
        anchored("checkout-v1"),
    )
    .await?;
    log.record(format!(
        "unknown-target respond status={status} body={body}"
    ));
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={body}");
    assert!(
        controller.prompts_for(&session_id).is_empty(),
        "a refused anchor must not reach the agent"
    );
    let still_pending = get_feedback(&http, &server.base_url, &task_id, &rejected_id).await?;
    assert_eq!(still_pending["status"], "pending");

    // The accepted case.
    let feedback_id = create_feedback_with(
        &http,
        &server.base_url,
        &task_id,
        request("assets/checkout.png"),
    )
    .await?;
    upload_fixture_image(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        "assets/checkout.png",
    )
    .await?;
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        anchored("checkout"),
    )
    .await?;
    log.record(format!("respond status={status} body={body}"));
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["status"], "answered", "body={body}");

    // Path 1: the recorded row, read with the typed contract as an agent
    // using the SDK would.
    let stored = get_feedback(&http, &server.base_url, &task_id, &feedback_id).await?;
    log.record(format!("stored={stored}"));
    let recorded: ah_rest_api_contract::FeedbackResponse = serde_json::from_value(stored)?;
    let annotations = recorded.annotations().map_err(anyhow::Error::msg)?;
    assert_eq!(
        annotations.len(),
        1,
        "the anchored comment must be returned"
    );
    let comment = &annotations[0];
    assert_eq!(comment.comment.as_deref(), Some("This button is too small"));
    assert_eq!(comment.attachment_id, "checkout");
    let at = comment.anchor_point();
    assert_eq!((at.x, at.y), (0.25, 0.75));
    // Resolvable: the response alone names the attachment and its extent, so
    // the agent lands on the exact pixel of the 640x360 mockup.
    let (attachment, owner) = recorded
        .annotated_attachment(comment)
        .map_err(anyhow::Error::msg)?
        .expect("the anchored attachment is part of the response");
    assert_eq!(owner, None);
    assert_eq!(attachment.src, "assets/checkout.png");
    let (width, height) = (
        f64::from(attachment.width.expect("width")),
        f64::from(attachment.height.expect("height")),
    );
    assert_eq!(at.to_pixels(width, height), (160.0, 270.0));

    // Path 2: what the asking session actually received carries the same
    // anchor, so an agent reading its own transcript needs no second lookup.
    let delivered = controller.prompts_for(&session_id);
    assert_eq!(delivered.len(), 1, "delivered={delivered:?}");
    let delivered_answer: serde_json::Value = serde_json::from_str(&delivered[0])?;
    assert_eq!(
        ah_rest_api_contract::feedback_annotations_from_response(&delivered_answer)
            .map_err(anyhow::Error::msg)?,
        annotations
    );

    server.stop().await;
    Ok(())
}

/// The response exposes marks and anchors as data an agent can enumerate, not
/// as a composited image.
///
/// One mark of each drawing kind is submitted; the recorded response must hold
/// them as an array of typed geometry whose every coordinate is a number in the
/// attachment's `[0, 1]` space, and nothing in it may be image data. The same
/// scaffolding with the payload swapped for a picture — a data URL in place of
/// the array, a `bitmap` mark, a mark on a video — is refused. Fails if an
/// agent has to look at a picture of the feedback to act on it.
///
/// @tag agent-question
/// @tag ah-rest-server
/// @spec specs/Agent-Feedback.md
#[tokio::test]
async fn test_annotations_are_returned_as_structured_data() -> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-annotations-structured");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let server = create_m17_server(temp.path()).await?;
    let rest_client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = rest_client
        .create_task(&sample_task_request(
            &workspace,
            "m17 structured annotations",
        ))
        .await?;
    let session_id = task.session_ids.first().cloned().expect("session id");
    let task_id = task.task_id;
    let http = reqwest::Client::new();

    let feedback_id = create_feedback_with(
        &http,
        &server.base_url,
        &task_id,
        json!({
            "type": "confirmation",
            "question": "Ship this settings page?",
            "sessionId": session_id,
            "attachments": [
                { "id": "settings", "type": "image", "src": "assets/settings.png", "width": 800, "height": 600 },
                { "id": "walkthrough", "type": "video", "src": "assets/walkthrough.mp4" }
            ]
        }),
    )
    .await?;
    upload_fixture_image(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        "assets/settings.png",
    )
    .await?;

    let respond_with = |annotations: serde_json::Value| json!({ "response": { "confirmed": false, "annotations": annotations } });
    let pin = |target: &str| json!({ "attachmentId": target, "mark": { "kind": "pin", "at": { "x": 0.5, "y": 0.5 } } });

    for (label, payload) in [
        (
            "composited bitmap instead of marks",
            json!(
                "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAFgwJ/lP0wYQAAAABJRU5ErkJggg=="
            ),
        ),
        (
            "bitmap mark kind",
            json!([{ "attachmentId": "settings", "mark": { "kind": "bitmap", "png": "iVBORw0KGgo=" } }]),
        ),
        ("mark on a video", json!([pin("walkthrough")])),
    ] {
        let (status, body) = respond_to_feedback(
            &http,
            &server.base_url,
            &task_id,
            &feedback_id,
            respond_with(payload),
        )
        .await?;
        log.record(format!("{label}: status={status} body={body}"));
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{label} must be refused: {body}"
        );
    }
    assert_eq!(
        get_feedback(&http, &server.base_url, &task_id, &feedback_id).await?["status"],
        "pending"
    );

    let marks = json!([
        {
            "attachmentId": "settings",
            "mark": { "kind": "freehand", "points": [
                { "x": 0.1, "y": 0.2 }, { "x": 0.15, "y": 0.25 }, { "x": 0.2, "y": 0.2 }
            ] }
        },
        {
            "attachmentId": "settings",
            "mark": { "kind": "rectangle", "from": { "x": 0.5, "y": 0.1 }, "to": { "x": 0.9, "y": 0.3 } },
            "comment": "Group these toggles"
        },
        {
            "attachmentId": "settings",
            "mark": { "kind": "strikethrough", "from": { "x": 0.1, "y": 0.8 }, "to": { "x": 0.7, "y": 0.8 } }
        },
        {
            "attachmentId": "settings",
            "mark": { "kind": "pin", "at": { "x": 0.95, "y": 0.05 } },
            "comment": "Where is the close button?"
        }
    ]);
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        respond_with(marks),
    )
    .await?;
    log.record(format!("respond status={status} body={body}"));
    assert_eq!(status, StatusCode::OK, "body={body}");

    let stored = get_feedback(&http, &server.base_url, &task_id, &feedback_id).await?;
    log.record(format!("stored={stored}"));
    let returned = stored["response"]["annotations"]
        .as_array()
        .expect("annotations are returned as a JSON array");
    let kinds: Vec<&str> = returned
        .iter()
        .map(|item| item["mark"]["kind"].as_str().expect("kind"))
        .collect();
    assert_eq!(kinds, ["freehand", "rectangle", "strikethrough", "pin"]);

    // Every coordinate is plain numeric data inside the attachment.
    let mut coordinates = 0;
    for item in returned {
        let mark = &item["mark"];
        let points: Vec<&serde_json::Value> = match mark["kind"].as_str() {
            Some("freehand") => mark["points"].as_array().expect("points").iter().collect(),
            Some("pin") => vec![&mark["at"]],
            _ => vec![&mark["from"], &mark["to"]],
        };
        for point in points {
            for axis in ["x", "y"] {
                let value = point[axis].as_f64().expect("coordinate is a number");
                assert!((0.0..=1.0).contains(&value), "{axis}={value}");
                coordinates += 1;
            }
        }
    }
    assert_eq!(coordinates, 2 * (3 + 2 + 2 + 1));

    // Nothing in the recorded answer is image data an agent would have to
    // look at.
    let mut strings = Vec::new();
    json_strings(&stored["response"], &mut strings);
    assert!(
        strings
            .iter()
            .all(|text| !text.starts_with("data:") && !text.contains("base64")),
        "response contains image data: {strings:?}"
    );

    // The typed view enumerates the same marks.
    let recorded: ah_rest_api_contract::FeedbackResponse = serde_json::from_value(stored.clone())?;
    let typed = recorded.annotations().map_err(anyhow::Error::msg)?;
    assert_eq!(
        typed.iter().map(|annotation| annotation.mark.kind()).collect::<Vec<_>>(),
        kinds
    );
    assert_eq!(
        typed
            .iter()
            .filter_map(|annotation| annotation.comment.as_deref())
            .collect::<Vec<_>>(),
        ["Group these toggles", "Where is the close button?"]
    );

    server.stop().await;
    Ok(())
}

/// Several candidate designs in one request carry their own annotations and
/// one expressed preference.
///
/// Three candidates are offered as options, each with its own mockup. The user
/// prefers B, marks B twice and C once, and leaves A alone. The recorded
/// response must attribute every mark to the candidate it was drawn on, and
/// still carry exactly one preference. Fails if a mark on the second candidate
/// arrives attributed to the first, which makes a comparison request worse than
/// three separate ones.
///
/// @tag agent-question
/// @tag ah-rest-server
/// @spec specs/Agent-Feedback.md
#[tokio::test]
async fn test_variant_comparison_annotates_each_candidate_independently() -> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-variant-comparison");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let server = create_m17_server(temp.path()).await?;
    let rest_client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = rest_client
        .create_task(&sample_task_request(&workspace, "m17 variant comparison"))
        .await?;
    let session_id = task.session_ids.first().cloned().expect("session id");
    let task_id = task.task_id;
    let http = reqwest::Client::new();

    let candidates = |ids: [&str; 3]| {
        let options: Vec<serde_json::Value> = ["a", "b", "c"]
            .iter()
            .zip(ids)
            .map(|(option, id)| {
                json!({
                    "id": option,
                    "label": format!("Layout {}", option.to_uppercase()),
                    "attachments": [{
                        "id": id,
                        "type": "image",
                        "src": format!("assets/layout-{option}.png"),
                        "width": 1200,
                        "height": 800
                    }]
                })
            })
            .collect();
        json!({
            "type": "options",
            "question": "Which dashboard layout? Mark what you would change.",
            "sessionId": session_id,
            "options": options
        })
    };

    // Ids are what keep candidates apart, so two candidates sharing one is
    // refused at creation rather than left to misattribute marks later.
    let clash = http
        .post(format!(
            "{}/api/v1/tasks/{task_id}/feedback",
            server.base_url
        ))
        .json(&candidates(["layout-a", "layout-b", "layout-a"]))
        .send()
        .await?;
    assert_eq!(clash.status(), StatusCode::BAD_REQUEST);

    let feedback_id = create_feedback_with(
        &http,
        &server.base_url,
        &task_id,
        candidates(["layout-a", "layout-b", "layout-c"]),
    )
    .await?;
    for option in ["a", "b", "c"] {
        upload_fixture_image(
            &http,
            &server.base_url,
            &task_id,
            &feedback_id,
            &format!("assets/layout-{option}.png"),
        )
        .await?;
    }

    let mark_on = |target: &str, claimed: Option<&str>, comment: &str| {
        let mut annotation = json!({
            "attachmentId": target,
            "mark": { "kind": "rectangle", "from": { "x": 0.1, "y": 0.1 }, "to": { "x": 0.4, "y": 0.3 } },
            "comment": comment
        });
        if let Some(claimed) = claimed {
            annotation["optionId"] = json!(claimed);
        }
        annotation
    };

    // A client that attributes a mark on B to A is refused, not corrected.
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": {
            "selectedOptions": ["b"],
            "annotations": [mark_on("layout-b", Some("a"), "misattributed")]
        } }),
    )
    .await?;
    log.record(format!("misattributed: status={status} body={body}"));
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={body}");

    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({
            "response": {
                "selectedOptions": ["b"],
                "annotations": [
                    mark_on("layout-b", None, "Sidebar too wide"),
                    {
                        "attachmentId": "layout-c",
                        "mark": { "kind": "strikethrough", "from": { "x": 0.2, "y": 0.5 }, "to": { "x": 0.8, "y": 0.5 } },
                        "comment": "Never this chart"
                    },
                    {
                        "attachmentId": "layout-b",
                        "mark": { "kind": "pin", "at": { "x": 0.9, "y": 0.1 } },
                        "comment": "Keep this avatar menu"
                    }
                ]
            },
            "comment": "B, with the two changes marked"
        }),
    )
    .await?;
    log.record(format!("respond status={status} body={body}"));
    assert_eq!(status, StatusCode::OK, "body={body}");

    let stored = get_feedback(&http, &server.base_url, &task_id, &feedback_id).await?;
    log.record(format!("stored={stored}"));
    let recorded: ah_rest_api_contract::FeedbackResponse = serde_json::from_value(stored.clone())?;
    let annotations = recorded.annotations().map_err(anyhow::Error::msg)?;

    // Each mark is attributed to the candidate it was drawn on...
    let attributed: Vec<(Option<&str>, &str)> = annotations
        .iter()
        .map(|annotation| {
            (
                annotation.option_id.as_deref(),
                annotation.attachment_id.as_str(),
            )
        })
        .collect();
    assert_eq!(
        attributed,
        [
            (Some("b"), "layout-b"),
            (Some("c"), "layout-c"),
            (Some("b"), "layout-b")
        ]
    );
    // ...so grouping by candidate needs no join and leaves A untouched.
    let per_candidate = |option: &str| {
        annotations
            .iter()
            .filter(|annotation| annotation.option_id.as_deref() == Some(option))
            .filter_map(|annotation| annotation.comment.as_deref())
            .collect::<Vec<_>>()
    };
    assert!(per_candidate("a").is_empty());
    assert_eq!(
        per_candidate("b"),
        ["Sidebar too wide", "Keep this avatar menu"]
    );
    assert_eq!(per_candidate("c"), ["Never this chart"]);
    // Every attribution agrees with the attachment the response itself lists
    // under that option.
    for annotation in &annotations {
        let (_, owner) = recorded
            .annotated_attachment(annotation)
            .map_err(anyhow::Error::msg)?
            .expect("annotated attachment");
        assert_eq!(owner, annotation.option_id.as_deref());
    }
    // ...and the comparison still expresses exactly one preference.
    assert_eq!(stored["response"]["selectedOptions"], json!(["b"]));
    assert_eq!(stored["comment"], "B, with the two changes marked");

    // Candidates that share an image source and carry no ids cannot be told
    // apart, so a mark addressed by that source is refused as ambiguous.
    let ambiguous_id = create_feedback_with(
        &http,
        &server.base_url,
        &task_id,
        json!({
            "type": "options",
            "question": "Same mockup, two captions",
            "sessionId": session_id,
            "options": [
                { "id": "x", "label": "X", "attachments": [{ "type": "image", "src": "assets/same.png" }] },
                { "id": "y", "label": "Y", "attachments": [{ "type": "image", "src": "assets/same.png" }] }
            ]
        }),
    )
    .await?;
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &ambiguous_id,
        json!({ "response": {
            "selectedOptions": ["x"],
            "annotations": [mark_on("assets/same.png", None, "which one?")]
        } }),
    )
    .await?;
    log.record(format!("ambiguous: status={status} body={body}"));
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={body}");

    server.stop().await;
    Ok(())
}

/// A mockup built from a capture carries that association through to the
/// feedback request.
///
/// The request offers the captured screen exactly as `ah desktop capture-pass`
/// lays it out (`assets/captures/fixture-settings.png`) and a mockup derived
/// from it whose attachment names it as `sourceCapture`. The association must
/// survive creation and `GET`, the capture must be reachable through the
/// content endpoint at the path the association names, and a mark the user
/// draws on the mockup must come back carrying the source capture — in the
/// recorded row and in what the asking session receives — so the agent can
/// resolve it onto the real screen's own pixels. The same scaffolding refuses a
/// source capture that is not a content path or sits on a video, and an
/// annotation that claims a different source than its mockup has. Fails if the
/// link is lost, which is what makes an annotation unmappable back to the real
/// product.
///
/// @tag ah-cli
/// @tag computer-use
/// @tag agent-question
/// @tag ah-rest-server
/// @spec specs/Computer-Use/Skills/Desktop-Automation.md
/// @spec specs/Design-First-Product-Development.md
/// @spec specs/Agent-Feedback.md
#[tokio::test]
async fn test_a_derived_mockup_names_its_source_capture() -> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-derived-mockup-source-capture");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let (server, state, controller) = create_m17_delivery_server(temp.path()).await?;
    let (task_id, session_id) = create_task_with_session_status(
        &server,
        &state,
        &workspace,
        "m3 derived mockup",
        SessionStatus::Running,
    )
    .await?;
    let http = reqwest::Client::new();

    const CAPTURE_SRC: &str = "assets/captures/fixture-settings.png";
    let source = json!({ "screen": "fixture-settings", "src": CAPTURE_SRC });
    let request = |mockup_source: serde_json::Value, mockup_type: &str| {
        json!({
            "type": "question",
            "question": "Is this the change you want on the settings screen?",
            "sessionId": session_id,
            "attachments": [
                {
                    "id": "capture-fixture-settings",
                    "type": "image",
                    "src": CAPTURE_SRC,
                    "width": 484,
                    "height": 322,
                    "caption": "Captured screen: Fixture Settings"
                },
                {
                    "id": "mockup-settings",
                    "type": mockup_type,
                    "src": "assets/mockup-settings.png",
                    "width": 968,
                    "height": 644,
                    "caption": "Proposed settings",
                    "sourceCapture": mockup_source
                }
            ]
        })
    };

    // Refused on the same scaffolding: a source that is not a content path,
    // and a source capture on a video, which no mark can be drawn on.
    for (label, body) in [
        (
            "traversal",
            request(
                json!({ "screen": "fixture-settings", "src": "../captures/x.png" }),
                "image",
            ),
        ),
        (
            "url",
            request(
                json!({ "screen": "fixture-settings", "src": "https://example.test/x.png" }),
                "image",
            ),
        ),
        ("video", request(source.clone(), "video")),
    ] {
        let response = http
            .post(format!(
                "{}/api/v1/tasks/{task_id}/feedback",
                server.base_url
            ))
            .json(&body)
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        log.record(format!("refused {label}: status={status} body={text}"));
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: body={text}");
        assert!(
            text.contains("sourceCapture"),
            "{label}: the refusal names the field: {text}"
        );
    }

    // The accepted case.
    let feedback_id = create_feedback_with(
        &http,
        &server.base_url,
        &task_id,
        request(source.clone(), "image"),
    )
    .await?;
    upload_fixture_image(&http, &server.base_url, &task_id, &feedback_id, CAPTURE_SRC).await?;
    upload_fixture_image(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        "assets/mockup-settings.png",
    )
    .await?;

    // The association survives creation, typed as the contract reads it.
    let created = get_feedback(&http, &server.base_url, &task_id, &feedback_id).await?;
    log.record(format!("created={created}"));
    let created: ah_rest_api_contract::FeedbackResponse = serde_json::from_value(created)?;
    let attachments = created.attachments.as_deref().expect("attachments");
    let mockup = attachments.iter().find(|a| a.id.as_deref() == Some("mockup-settings")).unwrap();
    let named = mockup.source_capture.as_ref().expect("the mockup names its source capture");
    assert_eq!(
        (named.screen.as_str(), named.src.as_str()),
        ("fixture-settings", CAPTURE_SRC)
    );
    // ...and names a file the request actually serves.
    let capture_file = http
        .get(format!(
            "{}/api/v1/tasks/{task_id}/feedback/{feedback_id}/content/{}",
            server.base_url, named.src
        ))
        .send()
        .await?;
    assert_eq!(capture_file.status(), StatusCode::OK);
    assert_eq!(capture_file.bytes().await?.as_ref(), FIXTURE_MOCKUP_PNG);

    // An annotation that claims another source than its mockup's is refused.
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": { "text": "no", "annotations": [{
            "attachmentId": "mockup-settings",
            "mark": { "kind": "pin", "at": { "x": 0.5, "y": 0.5 } },
            "sourceCapture": { "screen": "about-fixture", "src": "assets/captures/about-fixture.png" }
        }] } }),
    )
    .await?;
    log.record(format!(
        "mismatched source respond status={status} body={body}"
    ));
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={body}");
    assert!(controller.prompts_for(&session_id).is_empty());

    // The user marks the mockup (and, separately, the real capture).
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &feedback_id,
        json!({ "response": { "text": "Close, but the banner is too tall", "annotations": [
            {
                "attachmentId": "mockup-settings",
                "mark": { "kind": "rectangle",
                          "from": { "x": 0.25, "y": 0.125 }, "to": { "x": 0.75, "y": 0.25 } },
                "comment": "Too tall"
            },
            {
                "attachmentId": "capture-fixture-settings",
                "mark": { "kind": "pin", "at": { "x": 0.5, "y": 0.5 } },
                "comment": "Keep this as it is today"
            }
        ] } }),
    )
    .await?;
    log.record(format!("respond status={status} body={body}"));
    assert_eq!(status, StatusCode::OK, "body={body}");

    let stored = get_feedback(&http, &server.base_url, &task_id, &feedback_id).await?;
    log.record(format!("stored={stored}"));
    let recorded: ah_rest_api_contract::FeedbackResponse = serde_json::from_value(stored)?;
    let annotations = recorded.annotations().map_err(anyhow::Error::msg)?;
    assert_eq!(annotations.len(), 2);
    let on_mockup = &annotations[0];
    assert_eq!(
        on_mockup.source_capture.as_ref(),
        Some(named),
        "a mark on the mockup carries the screen it derives from"
    );
    assert_eq!(
        annotations[1].source_capture, None,
        "a mark on the capture itself derives from nothing"
    );

    // Mappable back to the real product: the source names the capture
    // attachment, and the mark's location resolves onto the capture's own
    // pixels, whatever size the mockup was drawn at.
    let source = on_mockup.source_capture.as_ref().unwrap();
    let capture = recorded
        .attachments
        .as_deref()
        .unwrap()
        .iter()
        .find(|attachment| attachment.src == source.src)
        .expect("the source capture is one of the request's attachments");
    let anchor = on_mockup.anchor_point();
    assert_eq!(
        anchor.to_pixels(
            f64::from(capture.width.unwrap()),
            f64::from(capture.height.unwrap())
        ),
        (242.0, 60.375)
    );

    // What the asking session received carries the same association.
    let delivered = controller.prompts_for(&session_id);
    assert_eq!(delivered.len(), 1, "delivered={delivered:?}");
    let delivered_answer: serde_json::Value = serde_json::from_str(&delivered[0])?;
    assert_eq!(
        ah_rest_api_contract::feedback_annotations_from_response(&delivered_answer)
            .map_err(anyhow::Error::msg)?,
        annotations
    );

    server.stop().await;
    Ok(())
}

/// The Draft answer's two read inputs come from their stores
/// (`specs/Manager-Agent-Invocations.md` § Draft answer): the session's
/// `ah session status` from its record, and the operator's recent answers to
/// it from the feedback store. An answer the operator gave over `/respond` is
/// shown; one the Manager delivered through `deliver_manager_decision`, and a
/// request still pending, are not.
#[tokio::test]
async fn draft_answer_inputs_are_read_from_the_session_and_the_feedback_store() -> anyhow::Result<()>
{
    use ah_manager_agent::decision::{
        ConsentBoundary, DecisionContext, DecisionFramework, DecisionPoint, ManagerSituation,
        PromptAssembler, ScriptedManagerLlm, read_operator_answers, session_status_of,
    };

    let mut log = TestLog::new("draft-answer-inputs");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let (server, state, _controller) = create_m17_delivery_server(temp.path()).await?;
    let (task_id, session_id) = create_task_with_session_status(
        &server,
        &state,
        &workspace,
        "port the cache layer\nthen the CLI",
        SessionStatus::Running,
    )
    .await?;
    let http = reqwest::Client::new();

    // The operator answers one request over the feedback route.
    let operator_fr =
        create_session_feedback(&http, &server.base_url, &task_id, &session_id).await?;
    let (status, body) = respond_to_feedback(
        &http,
        &server.base_url,
        &task_id,
        &operator_fr,
        json!({ "response": "staging", "comment": "ship it" }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "respond body={body}");

    // The Manager answers another through its own delivery.
    let manager_fr =
        create_session_feedback(&http, &server.base_url, &task_id, &session_id).await?;
    let decision_point =
        DecisionPoint::parked(manager_fr.clone(), "Provide deployment details", vec![]);
    let framework = DecisionFramework::new(
        PromptAssembler::new(ah_lib_loader::AhLib::embedded()),
        ScriptedManagerLlm::new().with(
            ManagerSituation::AnswerImplementerQuestion,
            r#"{"action":"answer_blocking_question","answer":"production"}"#,
        ),
    );
    let outcome = framework
        .decide(
            &decision_point,
            &DecisionContext::neutral("/repo/specs"),
            &ConsentBoundary::permissive(),
        )
        .await?;
    ah_rest_server::session_delivery::deliver_manager_decision(
        state.session_store.clone(),
        state.task_controller.clone(),
        state.db.pool().clone(),
        ah_local_db::TenantContext::default(),
        &session_id,
        SessionStatus::Running,
        &decision_point,
        &outcome,
    )
    .await?;
    let manager_answer = get_feedback(&http, &server.base_url, &task_id, &manager_fr).await?;
    assert_eq!(manager_answer["status"], "answered", "{manager_answer}");

    // A third is still pending.
    create_session_feedback(&http, &server.base_url, &task_id, &session_id).await?;

    let answers = read_operator_answers(
        &state.db,
        &ah_local_db::TenantContext::default(),
        &session_id,
        5,
    )
    .await?;
    log.record(format!("operator answers={answers:?}"));
    assert_eq!(answers.len(), 1, "only the operator's answer: {answers:?}");
    assert_eq!(answers[0].request_id, operator_fr);
    assert_eq!(answers[0].question, "Provide deployment details");
    assert_eq!(answers[0].answer, "staging");
    assert_eq!(answers[0].comment.as_deref(), Some("ship it"));
    assert!(answers[0].answered_at.is_some());

    let session = state.session_store.get_session(&session_id).await?.expect("session").session;
    let status_line = session_status_of(&session);
    log.record(format!("session status={status_line}"));
    assert!(
        status_line.starts_with("goal: port the cache layer; state: running"),
        "{status_line}"
    );
    assert!(status_line.contains(&format!("updated: {}", session.updated_at.to_rfc3339())));

    server.stop().await;
    Ok(())
}
