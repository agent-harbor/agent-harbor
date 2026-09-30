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
        extras: None,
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
/// while still recording any PTY/recorder fallback that must not happen.
#[derive(Default)]
struct NoPromptConsumerController {
    fallbacks: Mutex<Vec<(String, String)>>,
}

impl NoPromptConsumerController {
    fn fallbacks(&self) -> Vec<(String, String)> {
        self.fallbacks.lock().expect("fallback recorder is not poisoned").clone()
    }
}

#[async_trait]
impl TaskController for NoPromptConsumerController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.fallbacks
            .lock()
            .expect("fallback recorder is not poisoned")
            .push((session_id.to_string(), message.to_string()));
        Ok(())
    }

    async fn inject_bytes(&self, session_id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        self.fallbacks.lock().expect("fallback recorder is not poisoned").push((
            session_id.to_string(),
            String::from_utf8_lossy(bytes).to_string(),
        ));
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
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(
        abort_handles.is_empty(),
        "M17 tests use read-only dependencies and should not start task execution"
    );
    start_server(state).await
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
    assert_eq!(
        helper.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );
    assert!(helper.text().await?.contains("ah.feedback.v1"));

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
/// REST-launched session -- reaches the documented `answered` outcome.
///
/// `specs/REST-Service/API.md` admits `409 Conflict` on this route only for a
/// request that is already `answered`, `expired` or `withdrawn`, and
/// `specs/Agent-Feedback.md` has the asking agent blocking on
/// `GET /feedback/{fid}` until the status leaves `pending`. A rejection here
/// therefore strands the requester forever, so the pending request is treated
/// as the registered consumer of its own answer: the row, the session history
/// and the durable operation still finalize in one transaction, and nothing is
/// pushed to a recorder or a PTY.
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

    assert!(
        controller.fallbacks().is_empty(),
        "a session without a structured consumer must receive nothing: {:?}",
        controller.fallbacks()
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
    assert!(
        controller.fallbacks().is_empty(),
        "no retry may fall back to the recorder: {:?}",
        controller.fallbacks()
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
