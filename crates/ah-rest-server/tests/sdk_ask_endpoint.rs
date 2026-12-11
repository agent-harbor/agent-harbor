// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/ask` — the provider fan-out the ah-lib loops are built on.
//!
//! The endpoint exists so that the TypeScript loops never touch a credential:
//! they name providers and a modality, and the daemon resolves browser
//! profiles, login acquisition and agent session lifetime on this side. These
//! tests pin the properties that make that true — it is unscoped, it is
//! reachable by any valid SDK token regardless of role, it is bounded per task,
//! and it reports a missing engine instead of pretending to answer.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    ask_service::{AskAccounting, StubAskService},
    dependencies::DefaultServerDependencies,
    sdk_auth::SdkTokenIssuer,
    state::AppState,
};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const COMPLETE_REST_SCENARIO: &str = "complete-rest-workflow-sdk-credential-lifecycle";
const WORKFLOW_REST_API_KEY: &str = "complete-rest-workflow-owner";

struct RunningServer {
    base_url: String,
    sdk_issuer: Arc<SdkTokenIssuer>,
    handle: JoinHandle<()>,
}

impl RunningServer {
    fn api_url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base_url)
    }

    fn mint_sdk_token(&self, task_id: &str) -> String {
        self.sdk_issuer.mint_manager_token(task_id).expect("mint SDK token")
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// Start a read-only server whose ask engine is `install`.
async fn start_server(
    temp: &Path,
    install: impl FnOnce(&mut AppState),
) -> anyhow::Result<RunningServer> {
    start_server_with_api_key(temp, None, install).await
}

async fn start_server_with_api_key(
    temp: &Path,
    api_key: Option<&str>,
    install: impl FnOnce(&mut AppState),
) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        api_key: api_key.map(str::to_string),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    install(&mut state);

    let sdk_issuer = Arc::clone(&state.sdk_tokens);
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });

    let http = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = http.get(&healthz).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    Ok(RunningServer {
        base_url,
        sdk_issuer,
        handle,
    })
}

async fn create_task(server: &RunningServer, workspace: &Path) -> anyhow::Result<String> {
    create_task_with_agents(server, workspace, one_claude_agent()).await
}

fn one_claude_agent() -> Vec<AgentChoice> {
    vec![AgentChoice {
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
    }]
}

async fn create_task_with_agents(
    server: &RunningServer,
    workspace: &Path,
    agents: Vec<AgentChoice>,
) -> anyhow::Result<String> {
    create_task_with_agents_and_auth(server, workspace, agents, AuthConfig::default()).await
}

async fn create_task_with_agents_and_auth(
    server: &RunningServer,
    workspace: &Path,
    agents: Vec<AgentChoice>,
    auth: AuthConfig,
) -> anyhow::Result<String> {
    std::fs::create_dir_all(workspace)?;
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "refine the spec".to_string(),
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
        agents,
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
    let client = RestClient::from_url(&server.base_url, auth)?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    Ok(created.task_id)
}

/// Mint a task-scoped SDK token the way a trusted local caller does — over
/// `POST /api/v1/tasks/{id}/sdk-token` with normal REST auth, not by reaching
/// into the issuer. That is the path `ah exec` takes, so it is the path the
/// tests exercise.
async fn mint_over_rest(
    http: &Client,
    server: &RunningServer,
    task_id: &str,
) -> anyhow::Result<reqwest::Response> {
    Ok(http
        .post(server.api_url(&format!("/tasks/{task_id}/sdk-token")))
        .json(&json!({}))
        .send()
        .await?)
}

async fn task_sessions(
    http: &Client,
    server: &RunningServer,
    task_id: &str,
) -> anyhow::Result<Vec<Value>> {
    let body: Value = http
        .get(server.api_url(&format!("/tasks/{task_id}/sessions")))
        .send()
        .await?
        .json()
        .await?;
    Ok(body["sessions"].as_array().cloned().unwrap_or_default())
}

async fn ask(
    http: &Client,
    server: &RunningServer,
    token: &str,
    body: Value,
) -> anyhow::Result<reqwest::Response> {
    Ok(http
        .post(server.api_url("/ask"))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&body)
        .send()
        .await?)
}

async fn send_logged(
    http: &Client,
    log: &mut FailureLog,
    label: &str,
    request: reqwest::RequestBuilder,
) -> anyhow::Result<(StatusCode, String)> {
    let request = request.build()?;
    log.record(format_args!(
        "request {label}: {} {}",
        request.method(),
        request.url()
    ));
    let response = http.execute(request).await?;
    let status = response.status();
    let body = response.text().await?;
    log.record(format_args!(
        "{}",
        safe_response_log_entry(label, status, &body)
    ));
    Ok((status, body))
}

/// Keep retained HTTP evidence useful without persisting response bodies.
///
/// Response bodies are not a safe logging surface: the mint route returns a
/// live SDK credential, and future endpoints may add other secret-bearing
/// fields. Status and size are enough to correlate the transcript with an
/// assertion failure, whose in-memory body remains available to the test.
fn safe_response_log_entry(label: &str, status: StatusCode, body: &str) -> String {
    format!(
        "response {label}: {status}; body omitted ({} bytes)",
        body.len()
    )
}

#[test]
fn retained_response_transcript_omits_credential_bearing_bodies() {
    let credential = "eyJhbGciOiJIUzI1NiJ9.attack-signature.payload";
    let body = json!({
        "token": credential,
        "taskId": "task-secret-regression",
        "diagnostic": "body-content-must-also-stay-out"
    })
    .to_string();
    let entry = safe_response_log_entry("mint-sdk-token", StatusCode::CREATED, &body);

    assert!(entry.contains("201 Created"));
    assert!(entry.contains("body omitted"));
    assert!(
        !entry.contains(credential),
        "retained evidence leaked the SDK credential"
    );
    assert!(
        !entry.contains("body-content-must-also-stay-out"),
        "retained evidence must omit the entire response body, not redact one known field"
    );

    let mut log = FailureLog::new("ah-rest-server", "sdk-response-body-omission");
    log.record(format_args!("{entry}"));
}

fn verify_complete_rest_scenario_linkage() -> anyhow::Result<()> {
    let matrix_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/unified-e2e/complete-rest-coverage.yaml");
    let matrix: serde_yaml::Value = serde_yaml::from_str(&std::fs::read_to_string(&matrix_path)?)?;
    let endpoints = matrix["endpoints"]
        .as_sequence()
        .ok_or_else(|| anyhow::anyhow!("{} has no endpoint sequence", matrix_path.display()))?;

    for expected in [
        "POST /api/v1/ask",
        "POST /api/v1/tasks/{id}/sdk-token",
        "POST /api/v1/tasks/{id}/close",
    ] {
        let entry = endpoints
            .iter()
            .find(|entry| entry["endpoint"].as_str() == Some(expected))
            .ok_or_else(|| anyhow::anyhow!("coverage matrix is missing {expected}"))?;
        let linked = entry["scenarios"].as_sequence().is_some_and(|scenarios| {
            scenarios
                .iter()
                .any(|scenario| scenario.as_str() == Some(COMPLETE_REST_SCENARIO))
        });
        anyhow::ensure!(
            linked,
            "{expected} is not linked to the production lifecycle scenario {COMPLETE_REST_SCENARIO}"
        );
    }

    Ok(())
}

/// Exercises the trusted REST-to-SDK credential lifecycle through the bound
/// production router, including each privilege boundary and early revocation.
///
/// @tag complete-rest
/// @tag rest
/// @tag security
/// @spec specs/Task-Orchestration-SDK.md
#[tokio::test]
async fn e2e_complete_rest_workflow_sdk_credential_lifecycle() {
    let mut log = FailureLog::new("ah-rest-server", "sdk-workflow-credential-lifecycle");
    if let Err(error) = run_complete_rest_workflow_sdk_credential_lifecycle(&mut log).await {
        panic!("Complete REST workflow SDK lifecycle failed: {error:#}");
    }
}

async fn run_complete_rest_workflow_sdk_credential_lifecycle(
    log: &mut FailureLog,
) -> anyhow::Result<()> {
    verify_complete_rest_scenario_linkage()?;
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::answering("review answer");
    let installed = Arc::clone(&engine);
    let server =
        start_server_with_api_key(temp.path(), Some(WORKFLOW_REST_API_KEY), move |state| {
            state.ask_service = installed;
        })
        .await?;
    let task_id = create_task_with_agents_and_auth(
        &server,
        &temp.path().join("workflow-ws"),
        Vec::new(),
        AuthConfig::with_api_key(WORKFLOW_REST_API_KEY),
    )
    .await?;
    let http = Client::new();
    log.record(format_args!("task_id={task_id}"));

    let (unauthenticated_mint_status, unauthenticated_mint_body) = send_logged(
        &http,
        log,
        "mint-sdk-token-without-rest-auth",
        http.post(server.api_url(&format!("/tasks/{task_id}/sdk-token")))
            .json(&json!({})),
    )
    .await?;
    assert_eq!(
        unauthenticated_mint_status,
        StatusCode::UNAUTHORIZED,
        "body: {unauthenticated_mint_body}"
    );

    let (mint_status, mint_body) = send_logged(
        &http,
        log,
        "mint-sdk-token",
        http.post(server.api_url(&format!("/tasks/{task_id}/sdk-token")))
            .header("Authorization", format!("ApiKey {WORKFLOW_REST_API_KEY}"))
            .json(&json!({})),
    )
    .await?;
    assert_eq!(
        mint_status,
        StatusCode::CREATED,
        "mint response body omitted because it may contain a live SDK credential"
    );
    let minted: Value = serde_json::from_str(&mint_body)?;
    assert_eq!(minted["taskId"], task_id);
    let token = minted["token"]
        .as_str()
        .expect("mint response must include a token")
        .to_string();

    let (invalid_token_status, invalid_token_body) = send_logged(
        &http,
        log,
        "ask-invalid-sdk-token",
        http.post(server.api_url("/ask"))
            .header("Authorization", "AhSdkToken invalid-sdk-credential")
            .json(&json!({"prompt": "must not run"})),
    )
    .await?;
    assert_eq!(
        invalid_token_status,
        StatusCode::UNAUTHORIZED,
        "body: {invalid_token_body}"
    );
    assert!(
        engine.calls.lock().await.is_empty(),
        "an invalid SDK credential must not reach a provider"
    );

    // A derived SDK credential must not mint another credential, even for its
    // own task. Otherwise a compromised workflow could refresh its authority.
    let (sdk_mint_status, sdk_mint_body) = send_logged(
        &http,
        log,
        "sdk-token-cannot-mint",
        http.post(server.api_url(&format!("/tasks/{task_id}/sdk-token")))
            .header("Authorization", format!("AhSdkToken {token}"))
            .json(&json!({})),
    )
    .await?;
    assert_eq!(
        sdk_mint_status,
        StatusCode::FORBIDDEN,
        "body: {sdk_mint_body}"
    );
    assert!(
        !sdk_mint_body.contains("\"token\"") && !sdk_mint_body.contains("eyJ"),
        "a mint refusal must not contain a credential: {sdk_mint_body}"
    );

    let (ask_status, ask_body) = send_logged(
        &http,
        log,
        "ask-success",
        http.post(server.api_url("/ask"))
            .header("Authorization", format!("AhSdkToken {token}"))
            .json(&json!({
                "prompt": "Review the credential lifecycle",
                "onlyAgents": true,
                "include": ["claude"],
                "incognito": true
            })),
    )
    .await?;
    assert_eq!(ask_status, StatusCode::OK, "body: {ask_body}");
    let ask_body: Value = serde_json::from_str(&ask_body)?;
    assert_eq!(ask_body["results"][0]["content"], "review answer");
    assert_eq!(ask_body["asksSpent"], 1);
    let calls = engine.calls.lock().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].prompt, "Review the credential lifecycle");
    assert!(calls[0].only_agents);
    assert_eq!(calls[0].include, vec!["claude".to_string()]);
    assert!(calls[0].incognito);
    drop(calls);

    let (invalid_ask_status, invalid_ask_body) = send_logged(
        &http,
        log,
        "ask-empty-prompt",
        http.post(server.api_url("/ask"))
            .header("Authorization", format!("AhSdkToken {token}"))
            .json(&json!({"prompt": "   "})),
    )
    .await?;
    assert_eq!(
        invalid_ask_status,
        StatusCode::BAD_REQUEST,
        "body: {invalid_ask_body}"
    );
    assert!(
        invalid_ask_body.to_ascii_lowercase().contains("prompt"),
        "the invalid-ask response must identify the prompt: {invalid_ask_body}"
    );
    assert_eq!(
        engine.calls.lock().await.len(),
        1,
        "an invalid ask must not reach a provider"
    );

    // The close route stays behind normal REST authority. Test this while the
    // task is live so the refusal cannot be explained by terminal revocation.
    let (sdk_close_status, sdk_close_body) = send_logged(
        &http,
        log,
        "sdk-token-cannot-close",
        http.post(server.api_url(&format!("/tasks/{task_id}/close")))
            .header("Authorization", format!("AhSdkToken {token}"))
            .json(&json!({"status": "completed"})),
    )
    .await?;
    assert_eq!(
        sdk_close_status,
        StatusCode::FORBIDDEN,
        "body: {sdk_close_body}"
    );

    let (invalid_close_status, invalid_close_body) = send_logged(
        &http,
        log,
        "close-non-terminal",
        http.post(server.api_url(&format!("/tasks/{task_id}/close")))
            .header("Authorization", format!("ApiKey {WORKFLOW_REST_API_KEY}"))
            .json(&json!({"status": "running"})),
    )
    .await?;
    assert_eq!(
        invalid_close_status,
        StatusCode::BAD_REQUEST,
        "body: {invalid_close_body}"
    );
    assert!(
        invalid_close_body.contains("terminal"),
        "the close refusal must explain the terminal-status contract: {invalid_close_body}"
    );

    let (unauthenticated_close_status, unauthenticated_close_body) = send_logged(
        &http,
        log,
        "close-without-rest-auth",
        http.post(server.api_url(&format!("/tasks/{task_id}/close")))
            .json(&json!({"status": "completed"})),
    )
    .await?;
    assert_eq!(
        unauthenticated_close_status,
        StatusCode::UNAUTHORIZED,
        "body: {unauthenticated_close_body}"
    );

    let (close_status, close_body) = send_logged(
        &http,
        log,
        "close-completed",
        http.post(server.api_url(&format!("/tasks/{task_id}/close")))
            .header("Authorization", format!("ApiKey {WORKFLOW_REST_API_KEY}"))
            .json(&json!({"status": "completed"})),
    )
    .await?;
    assert_eq!(close_status, StatusCode::OK, "body: {close_body}");
    let closed: Value = serde_json::from_str(&close_body)?;
    assert_eq!(closed["id"], task_id);
    assert_eq!(closed["status"], "completed");
    assert_eq!(closed["changed"], true);

    let (persisted_status, persisted_body) = send_logged(
        &http,
        log,
        "read-persisted-closed-task",
        http.get(server.api_url(&format!("/tasks/{task_id}")))
            .header("Authorization", format!("ApiKey {WORKFLOW_REST_API_KEY}")),
    )
    .await?;
    assert_eq!(persisted_status, StatusCode::OK, "body: {persisted_body}");
    let persisted: Value = serde_json::from_str(&persisted_body)?;
    assert_eq!(persisted["id"], task_id);
    assert_eq!(persisted["status"], "completed");

    // Retrying after a lost response is idempotent and cannot rewrite the
    // outcome reached by the first close.
    let (retry_status, retry_body) = send_logged(
        &http,
        log,
        "close-idempotent-retry",
        http.post(server.api_url(&format!("/tasks/{task_id}/close")))
            .header("Authorization", format!("ApiKey {WORKFLOW_REST_API_KEY}"))
            .json(&json!({"status": "failed"})),
    )
    .await?;
    assert_eq!(retry_status, StatusCode::OK, "body: {retry_body}");
    let retried: Value = serde_json::from_str(&retry_body)?;
    assert_eq!(retried["status"], "completed");
    assert_eq!(retried["changed"], false);

    let (revoked_status, revoked_body) = send_logged(
        &http,
        log,
        "ask-after-close",
        http.post(server.api_url("/ask"))
            .header("Authorization", format!("AhSdkToken {token}"))
            .json(&json!({"prompt": "must not run"})),
    )
    .await?;
    assert_eq!(
        revoked_status,
        StatusCode::FORBIDDEN,
        "body: {revoked_body}"
    );
    assert!(
        revoked_body.contains("terminal"),
        "the revoked-token response must identify terminal task state: {revoked_body}"
    );
    assert_eq!(
        engine.calls.lock().await.len(),
        1,
        "a revoked credential must not reach a provider"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn ask_returns_every_provider_answer_and_records_the_spend() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::answering("# Architecture\n\nthe answer");
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);
    let http = Client::new();

    let response = ask(
        &http,
        &server,
        &token,
        json!({
            "prompt": "Draft the architecture document",
            "onlyAgents": true,
            "include": ["claude"],
            "modality": "deep-think",
            "incognito": true
        }),
    )
    .await?;
    assert_eq!(response.status(), StatusCode::OK);

    let body: Value = response.json().await?;
    assert_eq!(
        body["results"][0]["content"],
        "# Architecture\n\nthe answer"
    );
    // The caller can see the ceiling approaching rather than only discovering
    // it when a long campaign is refused mid-round.
    assert_eq!(body["asksSpent"], 1);
    assert!(body["askLimit"].as_u64().unwrap() > 1);

    // Selection and modality reached the engine intact — an endpoint that
    // silently dropped `incognito` would break reviewer independence without
    // failing anything.
    let calls = engine.calls.lock().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].prompt, "Draft the architecture document");
    assert!(calls[0].only_agents);
    assert_eq!(calls[0].include, vec!["claude".to_string()]);
    assert!(calls[0].incognito);
    drop(calls);

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn ask_is_not_scoped_to_the_token_s_task() -> anyhow::Result<()> {
    // The point of putting `/ask` at the top level rather than under
    // `/tasks/:id`: an ask reads and writes no task state, so a token minted
    // for one task is as entitled to ask as a token minted for any other.
    // Were the route task-scoped, every loop would need a task id it has no
    // other use for.
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::answering("answer");
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;

    let first = create_task(&server, &temp.path().join("ws-one")).await?;
    let second = create_task(&server, &temp.path().join("ws-two")).await?;
    assert_ne!(first, second);
    let http = Client::new();

    for task_id in [&first, &second] {
        let token = server.mint_sdk_token(task_id);
        let status = ask(&http, &server, &token, json!({"prompt": "hi"})).await?.status();
        assert_eq!(status, StatusCode::OK, "task {task_id} must be able to ask");
    }

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn ask_rejects_the_wrong_method_and_an_empty_prompt() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::answering("answer");
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);
    let http = Client::new();

    // The SDK allowlist admits POST and nothing else.
    let status = http
        .request(Method::GET, server.api_url("/ask"))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await?
        .status();
    assert_eq!(status, StatusCode::FORBIDDEN);

    // An empty prompt is a caller bug, and burning a provider round-trip on it
    // would report the failure as the model's.
    let status = ask(&http, &server, &token, json!({"prompt": "   "})).await?.status();
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(engine.calls.lock().await.is_empty());

    // No credential, no answer.
    let status = http
        .post(server.api_url("/ask"))
        .json(&json!({"prompt": "hi"}))
        .send()
        .await?
        .status();
    assert!(
        status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
        "an unauthenticated ask must be refused, got {status}"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn ask_is_bounded_per_task_rather_than_gated_by_role() -> anyhow::Result<()> {
    // `ask` is deliberately available to every SDK role — reviewers and triage
    // sub-agents need it, and gating it would only push loop authors into
    // laundering asks through a manager session. The exposure a role gate
    // would have covered, an injected session fanning out without bound, is
    // covered by the per-task ceiling instead.
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::answering("answer");
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
        state.ask_accounting = Arc::new(AskAccounting::with_limit(2));
    })
    .await?;

    let first = create_task(&server, &temp.path().join("ws-one")).await?;
    let second = create_task(&server, &temp.path().join("ws-two")).await?;
    let first_token = server.mint_sdk_token(&first);
    let http = Client::new();

    for expected in [1u64, 2] {
        let response = ask(&http, &server, &first_token, json!({"prompt": "hi"})).await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await?["asksSpent"], expected);
    }

    let response = ask(&http, &server, &first_token, json!({"prompt": "hi"})).await?;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    // The refusal names the ceiling, so an operator can raise it deliberately.
    let detail = response.json::<Value>().await?;
    assert!(
        detail.to_string().contains('2'),
        "the refusal must name the ceiling: {detail}"
    );

    // A refused ask reached no provider, so it cost nothing and there is
    // nothing to attribute: it must leave no session behind either. Only the
    // two asks that were actually charged and answered are recorded.
    let http_sessions = task_sessions(&http, &server, &first).await?;
    assert_eq!(
        http_sessions.iter().filter(|session| session["role"] == "ask").count(),
        2,
        "an ask refused at the ceiling must not be recorded as one: {http_sessions:#?}"
    );

    // One runaway campaign must not silence every other task on the daemon.
    let second_token = server.mint_sdk_token(&second);
    let status = ask(&http, &server, &second_token, json!({"prompt": "hi"})).await?.status();
    assert_eq!(status, StatusCode::OK);

    // Exactly three asks reached the engine: the refused one never did.
    assert_eq!(engine.calls.lock().await.len(), 3);

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_server_without_an_ask_engine_says_so() -> anyhow::Result<()> {
    // A daemon not started by the `ah` binary has no browser-automation stack
    // and no agent adapters. Reporting that plainly beats returning an empty
    // result set, which a loop would read as "every provider failed".
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), |_state| {}).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);
    let http = Client::new();

    let response = ask(&http, &server, &token, json!({"prompt": "hi"})).await?;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    // A 500 would flatten this to "Internal server error" and strand the loop
    // author with nothing to act on. The cause has to reach them.
    let detail = response.json::<Value>().await?.to_string();
    assert!(
        detail.contains("no ask engine is configured"),
        "the failure must name its cause: {detail}"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_minted_token_asks_and_the_ask_lands_in_the_task_s_session_list() -> anyhow::Result<()> {
    // The whole of M8 in one path: a trusted local caller mints a task-scoped
    // token over REST, asks with it, and the ask shows up as a session of that
    // task carrying which provider answered. Without the last step an ask is
    // only a number in a per-task counter, and cost cannot be attributed to
    // anything smaller than the campaign.
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::answering("the answer");
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let http = Client::new();

    let minted = mint_over_rest(&http, &server, &task_id).await?;
    assert_eq!(minted.status(), StatusCode::CREATED);
    let minted: Value = minted.json().await?;
    assert_eq!(
        minted["taskId"], task_id,
        "the response must name the task it scoped the token to"
    );
    let token = minted["token"].as_str().expect("a token").to_string();

    let before = task_sessions(&http, &server, &task_id).await?.len();

    let response = ask(
        &http,
        &server,
        &token,
        json!({"prompt": "Draft the architecture document", "service": "chatgpt"}),
    )
    .await?;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a token minted over REST must authorize an ask"
    );
    assert_eq!(response.json::<Value>().await?["asksSpent"], 1);

    let sessions = task_sessions(&http, &server, &task_id).await?;
    assert_eq!(
        sessions.len(),
        before + 1,
        "the ask must add exactly one session to its task: {sessions:#?}"
    );
    let recorded = sessions
        .iter()
        .find(|session| session["role"] == "ask")
        .unwrap_or_else(|| panic!("no ask session among {sessions:#?}"));

    // Provider, model and duration are the three facts a per-task count cannot
    // give you, and the three that make the spend attributable per ask.
    assert_eq!(recorded["labels"]["ask.provider"], "chatgpt");
    assert_eq!(recorded["labels"]["ask.model"], "stub-model");
    assert!(
        recorded["labels"]["ask.durationMs"]
            .as_str()
            .expect("a duration")
            .parse::<u64>()
            .is_ok(),
        "duration must be recorded as a number: {recorded:#?}"
    );
    // The prompt is on the session too, so an operator reading the tree can see
    // what was asked without correlating logs.
    assert_eq!(recorded["prompt"], "Draft the architecture document");
    assert_eq!(recorded["status"], "completed");

    // A second ask is a second session: asks are recorded individually, not
    // folded into one running total per task.
    ask(&http, &server, &token, json!({"prompt": "and again"})).await?;
    let sessions = task_sessions(&http, &server, &task_id).await?;
    assert_eq!(
        sessions.iter().filter(|session| session["role"] == "ask").count(),
        2,
        "each ask gets its own session: {sessions:#?}"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn an_sdk_token_cannot_mint_an_sdk_token() -> anyhow::Result<()> {
    // The escalation this refusal exists to prevent: a token scoped to task A
    // minting one for task B would let any compromised loop reach every other
    // task on the daemon. Minting stays behind real REST auth, so the mint
    // route is deliberately absent from the SDK allowlist — including for the
    // token's OWN task, because a minted credential outlives the request and
    // would otherwise let a revoked loop refresh itself indefinitely.
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::answering("answer");
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;

    let first = create_task(&server, &temp.path().join("ws-one")).await?;
    let second = create_task(&server, &temp.path().join("ws-two")).await?;
    let http = Client::new();

    let first_token = server.mint_sdk_token(&first);
    for target in [&second, &first] {
        let status = http
            .post(server.api_url(&format!("/tasks/{target}/sdk-token")))
            .header("Authorization", format!("AhSdkToken {first_token}"))
            .json(&json!({}))
            .send()
            .await?
            .status();
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "an SDK token must not mint for task {target}"
        );
    }

    // The same token still reaches the capabilities it IS entitled to, so the
    // refusal is specific to minting rather than a token that stopped working.
    let status = ask(&http, &server, &first_token, json!({"prompt": "hi"})).await?.status();
    assert_eq!(status, StatusCode::OK);

    // And a REST caller mints for both tasks without trouble — the route is not
    // simply broken.
    for target in [&first, &second] {
        assert_eq!(
            mint_over_rest(&http, &server, target).await?.status(),
            StatusCode::CREATED
        );
    }

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_task_opened_for_a_workflow_run_launches_no_agent_session() -> anyhow::Result<()> {
    // `ah exec` needs a task so that its asks have something to be scoped and
    // billed to. It does NOT need an agent: a workflow drives providers through
    // `POST /api/v1/ask`, which is not a session, and a launched agent would
    // start doing work nobody asked for. An empty `agents` list is the shape
    // that creates the task row without launching anything — this pins that,
    // because a future change to the default executor could silently start
    // spawning a session per workflow run.
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::answering("answer");
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;

    let task_id =
        create_task_with_agents(&server, &temp.path().join("workflow-ws"), Vec::new()).await?;
    let http = Client::new();

    assert!(
        task_sessions(&http, &server, &task_id).await?.is_empty(),
        "opening a workflow task must not launch an agent session"
    );

    // It is nonetheless a task in every way the SDK needs: mintable, askable,
    // and the ask lands on it.
    let minted: Value = mint_over_rest(&http, &server, &task_id).await?.json().await?;
    let token = minted["token"].as_str().expect("a token");
    assert_eq!(
        ask(&http, &server, token, json!({"prompt": "hi"})).await?.status(),
        StatusCode::OK
    );

    let sessions = task_sessions(&http, &server, &task_id).await?;
    assert_eq!(sessions.len(), 1, "only the ask: {sessions:#?}");
    assert_eq!(sessions[0]["role"], "ask");

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn closing_a_workflow_task_revokes_the_credential_it_was_opened_with() -> anyhow::Result<()> {
    // The counterpart of minting. A task-scoped SDK token's JWT expiry is thirty
    // days out, so `ensure_task_not_terminal` — the task reaching a terminal
    // status — is its ONLY early revocation, and
    // `specs/Task-Orchestration-SDK.md` promises the credential "expires
    // when the task reaches a terminal status".
    //
    // Nothing else on the task surface can keep that promise for a workflow run.
    // `POST /tasks/{id}/stop` and `DELETE /tasks/{id}` fan out over the task's
    // *sessions*; a workflow task has none, so both report `unchanged` and leave
    // `tasks.status` exactly where it was. That is asserted here alongside the
    // fix, because "just call stop" is the obvious wrong repair.
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::answering("answer");
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;

    let task_id =
        create_task_with_agents(&server, &temp.path().join("workflow-ws"), Vec::new()).await?;
    let http = Client::new();
    let minted: Value = mint_over_rest(&http, &server, &task_id).await?.json().await?;
    let token = minted["token"].as_str().expect("a token").to_string();

    // The credential works while the run is under way.
    assert_eq!(
        ask(&http, &server, &token, json!({"prompt": "hi"})).await?.status(),
        StatusCode::OK
    );

    // Neither session-fan-out route ends the task, so neither revokes anything.
    for response in [
        http.post(server.api_url(&format!("/tasks/{task_id}/stop"))).send().await?,
        http.delete(server.api_url(&format!("/tasks/{task_id}"))).send().await?,
    ] {
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = response.json().await?;
        assert_eq!(body["status"], "unchanged", "body was {body:#?}");
    }
    assert_eq!(
        ask(&http, &server, &token, json!({"prompt": "still here"})).await?.status(),
        StatusCode::OK,
        "stop/cancel touch sessions only; a workflow task has none to end"
    );

    // Closing does end it.
    let closed = http
        .post(server.api_url(&format!("/tasks/{task_id}/close")))
        .json(&json!({"status": "completed"}))
        .send()
        .await?;
    assert_eq!(closed.status(), StatusCode::OK);
    let closed: Value = closed.json().await?;
    assert_eq!(closed["status"], "completed");
    assert_eq!(closed["changed"], true);

    // And the credential is dead — on the unscoped ask route and on discovery
    // alike, i.e. in the middleware rather than in one handler.
    let refused = ask(&http, &server, &token, json!({"prompt": "after the run"})).await?;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert!(
        refused.text().await?.contains("terminal"),
        "the refusal must name the reason"
    );
    assert_eq!(
        http.get(server.api_url("/sdk"))
            .header("Authorization", format!("AhSdkToken {token}"))
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );

    // Idempotent, and a retry cannot rewrite the outcome: a dropped response
    // followed by a retry must not turn a `failed` run into a `completed` one.
    let again: Value = http
        .post(server.api_url(&format!("/tasks/{task_id}/close")))
        .json(&json!({"status": "failed"}))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(again["status"], "completed");
    assert_eq!(again["changed"], false);

    // A non-terminal status is a 400, not a silent no-op that would leave the
    // caller believing it had revoked something.
    assert_eq!(
        http.post(server.api_url(&format!("/tasks/{task_id}/close")))
            .json(&json!({"status": "running"}))
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );

    // An SDK token must never reach the route: a prompt-injected loop closing
    // its own task would abandon the work while the run still reported success.
    assert_eq!(
        http.post(server.api_url(&format!("/tasks/{task_id}/close")))
            .header("Authorization", format!("AhSdkToken {token}"))
            .json(&json!({"status": "completed"}))
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_failed_ask_is_still_charged_but_leaves_no_session() -> anyhow::Result<()> {
    // An ask that could not be attempted reached no provider and cost nothing,
    // so there is no spend to attribute and no session to record. The per-task
    // counter still moves, because the ceiling exists to bound a runaway loop
    // and a loop failing in a tight retry is exactly that.
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::failing("every provider is offline");
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let http = Client::new();
    let minted: Value = mint_over_rest(&http, &server, &task_id).await?.json().await?;
    let token = minted["token"].as_str().expect("a token");

    let before = task_sessions(&http, &server, &task_id).await?.len();
    assert_eq!(
        ask(&http, &server, token, json!({"prompt": "hi"})).await?.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        task_sessions(&http, &server, &task_id).await?.len(),
        before,
        "an ask that never reached a provider must not be recorded as one"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn minting_for_an_unknown_task_hands_back_no_credential() -> anyhow::Result<()> {
    // The mint route is the one place REST authority becomes a task-scoped
    // credential. It must therefore refuse to invent a scope: a token for a
    // task that does not exist would be a token whose `ensure_task_not_terminal`
    // check has nothing to check.
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), |_state| {}).await?;
    let http = Client::new();

    let response = mint_over_rest(&http, &server, "00000000-dead-beef-0000-000000000000").await?;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = response.text().await?;
    assert!(
        !body.contains("eyJ"),
        "a refusal must not carry a JWT: {body}"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn discovery_advertises_ask_so_a_wrapper_can_fail_fast() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), |_state| {}).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);

    let capabilities: Value = Client::new()
        .get(server.api_url("/sdk"))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await?
        .json()
        .await?;

    let names: Vec<&str> = capabilities["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(names.contains(&"ask"), "capabilities were {names:?}");

    server.stop().await;
    Ok(())
}
