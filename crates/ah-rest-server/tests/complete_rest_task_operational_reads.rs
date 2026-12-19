// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Complete REST coverage for the task budget and placement read surfaces.
//!
//! These scenarios bind the production router. The only direct state writes are
//! the same executor feature announcement and session events that production
//! executors deliver; task creation, SDK-token minting, graph admission, and all
//! asserted reads cross the HTTP boundary.

use std::{
    collections::HashMap,
    fs::{File, metadata},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::ExecutorFeaturesStore;
use ah_rest_api_contract::{
    BudgetUnit, CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionEvent, SessionStatus, TaskBudget,
};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, models::SessionStore,
};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Map, Value, json};
use tokio::task::{AbortHandle, JoinHandle};
use uuid::Uuid;

const OPERATOR_API_KEY: &str = "complete-rest-task-reads-operator-key";
const INVALID_SDK_TOKEN: &str = "not-a-jwt";

/// A per-test request/response transcript that stays quiet on success.
///
/// `complete` is explicit rather than inferred from `thread::panicking()` so an
/// early `anyhow::Result` return still reports the retained log path and size.
struct TestLog {
    path: PathBuf,
    file: File,
    complete: bool,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-rest-server");
        std::fs::create_dir_all(&directory).expect("create Complete REST test log directory");
        let path = directory.join(format!("{test_name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create Complete REST test log");
        Self {
            path,
            file,
            complete: false,
        }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write Complete REST test log");
    }

    fn record_json(&mut self, label: &str, value: &Value) {
        let rendered = serde_json::to_string_pretty(&redact_secrets(value))
            .expect("render Complete REST log JSON");
        self.record(format!("{label}:\n{rendered}"));
    }

    fn finish(&mut self, secrets: &[(&str, &str)]) -> anyhow::Result<()> {
        self.file.flush()?;
        let transcript = std::fs::read_to_string(&self.path)?;
        anyhow::ensure!(
            transcript.contains("[REDACTED]"),
            "test transcript did not exercise structured secret redaction"
        );
        for (kind, secret) in secrets {
            anyhow::ensure!(!secret.is_empty(), "{kind} redaction probe was empty");
            anyhow::ensure!(
                !transcript.contains(secret),
                "{kind} leaked into the retained test transcript"
            );
        }
        self.complete = true;
        Ok(())
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if self.complete {
            return;
        }
        let _ = self.file.flush();
        let size = metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
    }
}

fn redact_secrets(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| {
                    let normalized = key.to_ascii_lowercase().replace(['_', '-'], "");
                    let value = if normalized.contains("token")
                        || normalized.contains("apikey")
                        || normalized.contains("secret")
                        || normalized.contains("password")
                        || normalized.contains("credential")
                        || matches!(
                            normalized.as_str(),
                            "authorization" | "cookie" | "setcookie" | "jwt"
                        ) {
                        Value::String("[REDACTED]".to_string())
                    } else {
                        redact_secrets(value)
                    };
                    (key.clone(), value)
                })
                .collect::<Map<_, _>>(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(redact_secrets).collect()),
        _ => value.clone(),
    }
}

#[derive(Clone, Copy)]
enum RequestAuth<'a> {
    None,
    Operator,
    Sdk(&'a str),
    InvalidOperator,
    InvalidSdk,
}

impl RequestAuth<'_> {
    fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Operator => "operator-api-key",
            Self::Sdk(_) => "task-sdk-token",
            Self::InvalidOperator => "invalid-operator-api-key",
            Self::InvalidSdk => "invalid-sdk-token",
        }
    }

    fn header(self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Operator => Some(format!("ApiKey {OPERATOR_API_KEY}")),
            Self::Sdk(token) => Some(format!("AhSdkToken {token}")),
            Self::InvalidOperator => Some("ApiKey invalid-operator-api-key".to_string()),
            Self::InvalidSdk => Some(format!("AhSdkToken {INVALID_SDK_TOKEN}")),
        }
    }
}

struct ScenarioRequest<'a> {
    name: &'a str,
    method: Method,
    path: &'a str,
    auth: RequestAuth<'a>,
    body: Option<&'a Value>,
    if_match: Option<&'a str>,
}

impl<'a> ScenarioRequest<'a> {
    fn new(name: &'a str, method: Method, path: &'a str, auth: RequestAuth<'a>) -> Self {
        Self {
            name,
            method,
            path,
            auth,
            body: None,
            if_match: None,
        }
    }

    fn with_body(mut self, body: &'a Value) -> Self {
        self.body = Some(body);
        self
    }

    fn with_if_match(mut self, if_match: &'a str) -> Self {
        self.if_match = Some(if_match);
        self
    }
}

struct CapturedResponse {
    status: StatusCode,
    body: Value,
}

struct RunningServer {
    base_url: String,
    session_store: Arc<dyn SessionStore>,
    server_handle: Option<JoinHandle<()>>,
    background_handles: Vec<AbortHandle>,
}

impl RunningServer {
    fn api_url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    async fn end_session(&self, session_id: &str) -> anyhow::Result<()> {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::status(SessionStatus::Completed, u64::MAX),
            )
            .await?;
        Ok(())
    }

    async fn report_usage(
        &self,
        session_id: &str,
        input_tokens: u64,
        output_tokens: u64,
    ) -> anyhow::Result<()> {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::turn_complete("end_turn", input_tokens, output_tokens, u64::MAX - 1),
            )
            .await?;
        Ok(())
    }

    async fn stop(mut self) {
        if let Some(handle) = self.server_handle.take() {
            handle.abort();
            let _ = handle.await;
        }
        for handle in &self.background_handles {
            handle.abort();
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(handle) = self.server_handle.take() {
            handle.abort();
        }
        for handle in &self.background_handles {
            handle.abort();
        }
    }
}

async fn start_server(
    temp: &Path,
    fleet: &[(&str, Vec<FeatureDescriptor>)],
    log: &mut TestLog,
) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        api_key: Some(OPERATOR_API_KEY.to_string()),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (state, background_handles) = deps.into_state_with_abort_handles();

    let feature_store = ExecutorFeaturesStore::new(state.db.pool());
    for (executor_id, features) in fleet {
        feature_store.replace_features(executor_id, features).await?;
        log.record(format!(
            "executor feature announcement: {executor_id} -> {} feature(s)",
            features.len()
        ));
    }

    let session_store = Arc::clone(&state.session_store);
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let server_handle = tokio::spawn(async move {
        bound.serve().await.expect("Complete REST server should run");
    });

    let healthz = format!("{base_url}/api/v1/healthz");
    let http = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = http.get(&healthz).send().await {
            if response.status() == StatusCode::OK {
                log.record(format!(
                    "server ready: GET /api/v1/healthz -> {}",
                    response.status()
                ));
                break;
            }
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    Ok(RunningServer {
        base_url,
        session_store,
        server_handle: Some(server_handle),
        background_handles,
    })
}

async fn send_request(
    http: &Client,
    server: &RunningServer,
    log: &mut TestLog,
    request: ScenarioRequest<'_>,
) -> anyhow::Result<CapturedResponse> {
    let ScenarioRequest {
        name,
        method,
        path,
        auth,
        body,
        if_match,
    } = request;
    log.record(format!(
        "request {name}: {method} {path} auth={}",
        auth.label()
    ));
    if let Some(body) = body {
        log.record_json("request body", body);
    }

    let mut request = http.request(method, server.api_url(path));
    if let Some(authorization) = auth.header() {
        request = request.header("Authorization", authorization);
    }
    if let Some(etag) = if_match {
        request = request.header("If-Match", etag);
    }
    if let Some(body) = body {
        request = request.json(body);
    }

    let response = request.send().await?;
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("<absent>")
        .to_string();
    let raw_body = response.text().await?;
    let body = serde_json::from_str(&raw_body).unwrap_or_else(|_| Value::String(raw_body));
    log.record(format!(
        "response {name}: {status} content-type={content_type}"
    ));
    log.record_json("response body", &body);

    Ok(CapturedResponse { status, body })
}

fn task_request(workspace: &Path, budget_total: Option<f64>) -> CreateTaskRequest {
    let labels = HashMap::new();

    CreateTaskRequest {
        execution_profile: None,
        // The ceiling is a TYPED field (M27), not a label. A label map has no
        // schema, so a misspelled key produced an UNCAPPED task and said
        // nothing — the one door the refusal path could not see.
        budget: budget_total.map(|total| TaskBudget {
            unit: BudgetUnit::Tokens,
            total,
        }),
        org_id: None,
        project_id: None,
        prompt: "exercise task operational REST reads".to_string(),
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
        labels,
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

async fn create_task(
    http: &Client,
    server: &RunningServer,
    log: &mut TestLog,
    workspace: &Path,
    budget_total: Option<f64>,
) -> anyhow::Result<CreateTaskResponse> {
    std::fs::create_dir_all(workspace)?;
    let body = serde_json::to_value(task_request(workspace, budget_total))?;
    let response = send_request(
        http,
        server,
        log,
        ScenarioRequest::new(
            "create-task",
            Method::POST,
            "/api/v1/tasks",
            RequestAuth::Operator,
        )
        .with_body(&body),
    )
    .await?;
    anyhow::ensure!(
        response.status == StatusCode::CREATED,
        "task creation returned {}: {}",
        response.status,
        response.body
    );
    Ok(serde_json::from_value(response.body)?)
}

async fn settle_startup_sessions(
    http: &Client,
    server: &RunningServer,
    log: &mut TestLog,
    task: &CreateTaskResponse,
) -> anyhow::Result<()> {
    let response = send_request(
        http,
        server,
        log,
        ScenarioRequest::new(
            "list-startup-sessions",
            Method::GET,
            &format!("/api/v1/tasks/{}/sessions", task.task_id),
            RequestAuth::Operator,
        ),
    )
    .await?;
    anyhow::ensure!(
        response.status == StatusCode::OK,
        "failed to list startup sessions"
    );
    let sessions = response.body["sessions"]
        .as_array()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("startup session response omitted the sessions array"))?;
    anyhow::ensure!(
        sessions.len() == 1,
        "one requested agent must create exactly one startup session; got {}",
        sessions.len()
    );
    for session in sessions {
        let session_id = session["id"]
            .as_str()
            .filter(|session_id| !session_id.is_empty())
            .ok_or_else(|| anyhow::anyhow!("startup session omitted its id"))?;
        server.end_session(session_id).await?;
        log.record(format!(
            "executor status event: session {session_id} -> completed"
        ));
    }
    Ok(())
}

async fn mint_sdk_token(
    http: &Client,
    server: &RunningServer,
    log: &mut TestLog,
    task_id: &str,
) -> anyhow::Result<String> {
    let response = send_request(
        http,
        server,
        log,
        ScenarioRequest::new(
            "mint-sdk-token",
            Method::POST,
            &format!("/api/v1/tasks/{task_id}/sdk-token"),
            RequestAuth::Operator,
        ),
    )
    .await?;
    anyhow::ensure!(
        response.status == StatusCode::CREATED,
        "SDK token mint returned {}: {}",
        response.status,
        response.body
    );
    anyhow::ensure!(
        response.body["taskId"] == task_id,
        "mint response task scope drifted"
    );
    response.body["token"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("mint response omitted token"))
}

fn feature(name: &str) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).expect("canonical feature name"),
        version: "1.0.0".to_string(),
        attributes: Default::default(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

fn assert_problem(
    response: &CapturedResponse,
    status: StatusCode,
    title: &str,
    detail_fragment: &str,
) {
    assert_eq!(
        response.status, status,
        "unexpected problem response: {}",
        response.body
    );
    assert_eq!(
        response.body["status"],
        status.as_u16(),
        "{}",
        response.body
    );
    assert_eq!(response.body["title"], title, "{}", response.body);
    assert!(
        response.body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains(detail_fragment)),
        "problem detail must contain {detail_fragment:?}: {}",
        response.body
    );
}

fn assert_auth_error(
    response: &CapturedResponse,
    status: StatusCode,
    error: &str,
    message_fragment: &str,
) {
    assert_eq!(
        response.status, status,
        "unexpected authentication response: {}",
        response.body
    );
    assert_eq!(response.body["error"], error, "{}", response.body);
    assert!(
        response.body["message"]
            .as_str()
            .is_some_and(|message| message.contains(message_fragment)),
        "authentication message must contain {message_fragment:?}: {}",
        response.body
    );
}

/// Verifies the task-scoped budget contract, accounting fields, and SDK auth boundary.
///
/// @tag complete-rest
/// @tag rest
/// @tag security
/// @spec specs/Task-Orchestration-SDK.md#spend-budget
#[tokio::test]
async fn complete_rest_task_budget_reports_structured_spend_and_enforces_sdk_scope()
-> anyhow::Result<()> {
    let mut log =
        TestLog::new("complete-rest-task-budget-reports-structured-spend-and-enforces-sdk-scope");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), &[], &mut log).await?;
    let http = Client::new();

    let task = create_task(
        &http,
        &server,
        &mut log,
        &temp.path().join("budget-task"),
        Some(250_000.0),
    )
    .await?;
    settle_startup_sessions(&http, &server, &mut log, &task).await?;
    let other_task = create_task(
        &http,
        &server,
        &mut log,
        &temp.path().join("other-task"),
        None,
    )
    .await?;
    settle_startup_sessions(&http, &server, &mut log, &other_task).await?;
    let token = mint_sdk_token(&http, &server, &mut log, &task.task_id).await?;

    let invalid = send_request(
        &http,
        &server,
        &mut log,
        ScenarioRequest::new(
            "budget-invalid-sdk-token",
            Method::GET,
            &format!("/api/v1/tasks/{}/budget", task.task_id),
            RequestAuth::InvalidSdk,
        ),
    )
    .await?;
    assert_auth_error(
        &invalid,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "Invalid SDK token",
    );

    let wrong_scope = send_request(
        &http,
        &server,
        &mut log,
        ScenarioRequest::new(
            "budget-cross-task-sdk-token",
            Method::GET,
            &format!("/api/v1/tasks/{}/budget", other_task.task_id),
            RequestAuth::Sdk(&token),
        ),
    )
    .await?;
    assert_problem(
        &wrong_scope,
        StatusCode::FORBIDDEN,
        "Forbidden",
        "different task",
    );

    let spawn_body = json!({
        "role": "reviewer",
        "prompt": "Review the task budget integration scenario."
    });
    let spawned = send_request(
        &http,
        &server,
        &mut log,
        ScenarioRequest::new(
            "spawn-budgeted-session",
            Method::POST,
            &format!("/api/v1/tasks/{}/sub-sessions", task.task_id),
            RequestAuth::Sdk(&token),
        )
        .with_body(&spawn_body),
    )
    .await?;
    assert_eq!(spawned.status, StatusCode::CREATED, "{}", spawned.body);
    let session_id = spawned.body["id"].as_str().expect("spawn response session id");
    server.report_usage(session_id, 12_500, 700).await?;
    server.end_session(session_id).await?;
    log.record(format!(
        "executor events: session {session_id} used 12500 input + 700 output tokens and completed"
    ));

    let budget = send_request(
        &http,
        &server,
        &mut log,
        ScenarioRequest::new(
            "read-budget",
            Method::GET,
            &format!("/api/v1/tasks/{}/budget", task.task_id),
            RequestAuth::Sdk(&token),
        ),
    )
    .await?;
    assert_eq!(budget.status, StatusCode::OK, "{}", budget.body);
    assert_eq!(budget.body["unit"], "tokens", "{}", budget.body);
    assert_eq!(budget.body["total"], 250_000.0, "{}", budget.body);
    assert_eq!(budget.body["spent"], 13_200.0, "{}", budget.body);
    assert_eq!(budget.body["remaining"], 236_800.0, "{}", budget.body);
    assert_eq!(budget.body["reserved"], 0.0, "{}", budget.body);
    assert_eq!(budget.body["breakdown"]["asks"], 0.0, "{}", budget.body);
    assert_eq!(
        budget.body["breakdown"]["sessions"], 13_200.0,
        "{}",
        budget.body
    );

    server.stop().await;
    log.record("server stopped and background workers aborted");
    log.finish(&[
        ("operator API key", OPERATOR_API_KEY),
        ("invalid SDK token", INVALID_SDK_TOKEN),
        ("task SDK JWT", &token),
    ])?;
    Ok(())
}

/// Verifies operator-only placement reads, empty/not-found states, and full records.
///
/// @tag complete-rest
/// @tag rest
/// @tag security
/// @spec specs/Task-Orchestration-SDK.md#requirements-not-resources
#[tokio::test]
async fn complete_rest_task_placements_reports_empty_and_structured_records_with_operator_auth()
-> anyhow::Result<()> {
    let mut log = TestLog::new(
        "complete-rest-task-placements-reports-empty-and-structured-records-with-operator-auth",
    );
    let temp = tempfile::tempdir()?;
    let fleet = [
        ("linux-executor", vec![feature("os.linux")]),
        ("windows-executor", vec![feature("os.windows")]),
    ];
    let server = start_server(temp.path(), &fleet, &mut log).await?;
    let http = Client::new();
    let task = create_task(
        &http,
        &server,
        &mut log,
        &temp.path().join("placement-task"),
        None,
    )
    .await?;
    settle_startup_sessions(&http, &server, &mut log, &task).await?;
    let token = mint_sdk_token(&http, &server, &mut log, &task.task_id).await?;
    let placements_path = format!("/api/v1/tasks/{}/placements", task.task_id);

    let unauthenticated = send_request(
        &http,
        &server,
        &mut log,
        ScenarioRequest::new(
            "placements-without-operator-auth",
            Method::GET,
            &placements_path,
            RequestAuth::None,
        ),
    )
    .await?;
    assert_auth_error(
        &unauthenticated,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "Missing or invalid Authorization header",
    );

    let invalid_operator = send_request(
        &http,
        &server,
        &mut log,
        ScenarioRequest::new(
            "placements-with-invalid-operator-auth",
            Method::GET,
            &placements_path,
            RequestAuth::InvalidOperator,
        ),
    )
    .await?;
    assert_auth_error(
        &invalid_operator,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "Invalid API key",
    );

    let empty = send_request(
        &http,
        &server,
        &mut log,
        ScenarioRequest::new(
            "read-empty-placements",
            Method::GET,
            &placements_path,
            RequestAuth::Operator,
        ),
    )
    .await?;
    assert_eq!(empty.status, StatusCode::OK, "{}", empty.body);
    assert_eq!(empty.body["taskId"], task.task_id, "{}", empty.body);
    assert_eq!(empty.body["placements"], json!([]), "{}", empty.body);

    let missing = send_request(
        &http,
        &server,
        &mut log,
        ScenarioRequest::new(
            "read-missing-task-placements",
            Method::GET,
            "/api/v1/tasks/complete-rest-missing-task/placements",
            RequestAuth::Operator,
        ),
    )
    .await?;
    assert_problem(
        &missing,
        StatusCode::NOT_FOUND,
        "Task Not Found",
        "complete-rest-missing-task",
    );

    let sdk_refused = send_request(
        &http,
        &server,
        &mut log,
        ScenarioRequest::new(
            "placements-with-sdk-token",
            Method::GET,
            &placements_path,
            RequestAuth::Sdk(&token),
        ),
    )
    .await?;
    assert_problem(
        &sdk_refused,
        StatusCode::FORBIDDEN,
        "Forbidden",
        "not authorized for this REST endpoint",
    );

    let graph = json!({
        "nodes": [{
            "id": "build-windows-installer",
            "role": "implementation",
            "prompt": "Build the Windows installer.",
            "requires": [{ "feature": "os.windows" }]
        }]
    });
    let admitted = send_request(
        &http,
        &server,
        &mut log,
        ScenarioRequest::new(
            "place-windows-graph-node",
            Method::PUT,
            &format!("/api/v1/tasks/{}/graph", task.task_id),
            RequestAuth::Sdk(&token),
        )
        .with_body(&graph)
        .with_if_match("*"),
    )
    .await?;
    assert_eq!(admitted.status, StatusCode::OK, "{}", admitted.body);
    let node = admitted.body["nodes"]
        .as_array()
        .expect("graph response nodes")
        .iter()
        .find(|node| node["id"] == "build-windows-installer")
        .expect("admitted graph node");
    let session_id = node["sessionId"].as_str().expect("placed session id");

    let populated = send_request(
        &http,
        &server,
        &mut log,
        ScenarioRequest::new(
            "read-populated-placements",
            Method::GET,
            &placements_path,
            RequestAuth::Operator,
        ),
    )
    .await?;
    assert_eq!(populated.status, StatusCode::OK, "{}", populated.body);
    assert_eq!(populated.body["taskId"], task.task_id, "{}", populated.body);
    let records = populated.body["placements"].as_array().expect("placements array");
    assert_eq!(records.len(), 1, "{}", populated.body);
    let record = &records[0];
    assert_eq!(record["sessionId"], session_id, "{record}");
    assert_eq!(record["taskId"], task.task_id, "{record}");
    assert_eq!(record["nodeId"], "build-windows-installer", "{record}");
    assert_eq!(record["role"], "implementation", "{record}");
    assert_eq!(record["agent"], "claude", "{record}");
    assert_eq!(record["model"], "sonnet", "{record}");
    assert_eq!(record["executorId"], "windows-executor", "{record}");
    assert_eq!(
        record["requiredFeatures"][0]["name"], "os.windows",
        "{record}"
    );
    assert_eq!(
        record["requiredFeatures"][0]["version_req"], "*",
        "{record}"
    );
    assert!(
        record.get("tier").is_none(),
        "unset tier should be omitted: {record}"
    );

    server.end_session(session_id).await?;
    log.record(format!(
        "executor status event: placed session {session_id} -> completed"
    ));
    server.stop().await;
    log.record("server stopped and background workers aborted");
    log.finish(&[
        ("operator API key", OPERATOR_API_KEY),
        ("task SDK JWT", &token),
    ])?;
    Ok(())
}
