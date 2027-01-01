// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::HashMap,
    env,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    Database, PoolConfig, SessionStore as DbSessionStore,
    TaskLaunchParamsStore as DbTaskLaunchParamsStore, TenantContext,
};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionEvent, SessionLogLevel, SessionStatus, TaskExecutorRequest,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, models::SessionStore,
    sdk_auth::SdkTokenIssuer, state::AppState,
};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use serial_test::serial;
use tokio::{process::Command, task::JoinHandle};
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = env::temp_dir();
        path.push(format!("ah-rest-m19-{name}-{}.log", Uuid::new_v4()));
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

struct EnvGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<str>) -> Self {
        let previous = env::var(key).ok();
        // These tests are marked `serial` when process environment changes are
        // required, which avoids cross-test races around the unsafe env APIs.
        unsafe {
            env::set_var(key, value.as_ref());
        }
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            if let Some(previous) = &self.previous {
                env::set_var(self.key, previous);
            } else {
                env::remove_var(self.key);
            }
        }
    }
}

struct CurrentDirGuard {
    previous: PathBuf,
}

impl CurrentDirGuard {
    fn set(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let previous = env::current_dir()?;
        env::set_current_dir(path.as_ref())?;
        Ok(Self { previous })
    }
}

impl Drop for CurrentDirGuard {
    fn drop(&mut self) {
        let _ = env::set_current_dir(&self.previous);
    }
}

struct RunningServer {
    base_url: String,
    db: Arc<Database>,
    sdk_issuer: Arc<SdkTokenIssuer>,
    session_store: Arc<dyn SessionStore>,
    handle: JoinHandle<()>,
    _port_env: Option<EnvGuard>,
}

impl RunningServer {
    fn api_url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base_url)
    }

    fn mint_sdk_token(&self, task_id: &str) -> anyhow::Result<String> {
        Ok(self.sdk_issuer.mint_manager_token(task_id)?)
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_server(state: AppState, expose_port_env: bool) -> anyhow::Result<RunningServer> {
    let config = state.config.clone();
    let db = Arc::clone(&state.db);
    let sdk_issuer = Arc::clone(&state.sdk_tokens);
    let session_store = Arc::clone(&state.session_store);
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let port_env =
        expose_port_env.then(|| EnvGuard::set("AH_SERVER_PORT", addr.port().to_string()));
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;

    Ok(RunningServer {
        base_url,
        db,
        sdk_issuer,
        session_store,
        handle,
        _port_env: port_env,
    })
}

async fn create_m19_server(temp: &Path, expose_port_env: bool) -> anyhow::Result<RunningServer> {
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
        "M19 read-only server dependencies should not start task execution"
    );
    start_server(state, expose_port_env).await
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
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

fn create_workspace(temp: &Path, name: &str) -> anyhow::Result<PathBuf> {
    let workspace = temp.join(name);
    fs::create_dir_all(&workspace)?;
    fs::write(
        workspace.join("Complete-REST-API.milestones.org"),
        "* Complete REST API\n** M19: TaskOrchestrationSDK manager-facing REST subset\n",
    )?;
    Ok(workspace)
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

async fn create_task(
    server: &RunningServer,
    workspace: &Path,
    prompt: &str,
) -> anyhow::Result<CreateTaskResponse> {
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    Ok(client.create_task(&sample_task_request(workspace, prompt)).await?)
}

async fn sdk_request(
    http: &Client,
    method: Method,
    url: String,
    token: &str,
    body: Option<Value>,
) -> anyhow::Result<reqwest::Response> {
    let mut request =
        http.request(method, url).header("Authorization", format!("AhSdkToken {token}"));
    if let Some(body) = body {
        request = request.json(&body);
    }
    Ok(request.send().await?)
}

async fn assert_sdk_status(
    http: &Client,
    method: Method,
    url: String,
    token: &str,
    expected: StatusCode,
) -> anyhow::Result<()> {
    let status = sdk_request(http, method, url, token, None).await?.status();
    assert_eq!(status, expected);
    Ok(())
}

async fn assert_parent_history_contains_sub_session(
    http: &Client,
    server: &RunningServer,
    parent_session_id: &str,
    child_session_id: &str,
    log: &mut TestLog,
) -> anyhow::Result<()> {
    let parent_history = http
        .get(server.api_url(&format!(
            "/sessions/{parent_session_id}/events/history?limit=10"
        )))
        .send()
        .await?;
    assert_eq!(parent_history.status(), StatusCode::OK);
    let parent_history_json: Value = parent_history.json().await?;
    log.record(serde_json::to_string_pretty(&parent_history_json)?);
    let parent_events = parent_history_json["events"].as_array().expect("parent events array");
    assert!(
        parent_events.iter().any(|event| {
            event["type"] == "sub_agent"
                && event["subAgentId"] == child_session_id
                && event["parentSessionId"] == parent_session_id
        }),
        "parent session history should include SDK child fan-out event: {parent_history_json}"
    );
    Ok(())
}

#[tokio::test]
async fn test_sdk_sub_session_uses_explicit_agent_model() -> anyhow::Result<()> {
    let mut log = TestLog::new("sub-session-explicit-agent-model");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path(), "workspace")?;
    let server = create_m19_server(temp.path(), false).await?;
    let task = create_task(&server, &workspace, "M19 explicit agent task").await?;
    let token = server.mint_sdk_token(&task.task_id)?;
    let http = Client::new();
    let parent_session_id = task.session_ids.first().expect("parent session id").clone();

    let created = sdk_request(
        &http,
        Method::POST,
        server.api_url(&format!("/tasks/{}/sub-sessions", task.task_id)),
        &token,
        Some(json!({
            "role": "implementation",
            "prompt": "run the codex implementation pass",
            "agent": {
                "type": "codex",
                "version": "latest",
                "settings": { "model": "gpt-5.5" }
            },
            "parentSessionIds": [parent_session_id.clone()]
        })),
    )
    .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created_json: Value = created.json().await?;
    let session_id = created_json["id"].as_str().expect("sub-session id").to_string();
    log.record(format!("task={} session={session_id}", task.task_id));
    assert_eq!(created_json["task_id"], task.task_id);
    assert_eq!(created_json["agent"], "codex");
    assert_eq!(created_json["role"], "implementation");
    assert_eq!(
        created_json["parentSessionIds"],
        json!([parent_session_id.clone()])
    );

    let session = http.get(server.api_url(&format!("/sessions/{session_id}"))).send().await?;
    assert_eq!(session.status(), StatusCode::OK);
    let session_json: Value = session.json().await?;
    assert_eq!(session_json["agent"]["agent"]["software"], "Codex");
    assert_eq!(session_json["agent"]["model"], "gpt-5.5");

    let task_sessions = http
        .get(server.api_url(&format!("/tasks/{}/sessions", task.task_id)))
        .send()
        .await?;
    assert_eq!(task_sessions.status(), StatusCode::OK);
    let task_sessions_json: Value = task_sessions.json().await?;
    log.record(serde_json::to_string_pretty(&task_sessions_json)?);
    let sessions = task_sessions_json["sessions"].as_array().expect("sessions array");
    assert_eq!(task_sessions_json["total"], sessions.len() as i64);
    assert_eq!(sessions.len(), 2);
    let sub_session = sessions
        .iter()
        .find(|session| session["id"].as_str() == Some(session_id.as_str()))
        .expect("explicit sub-session listed");
    assert_eq!(sub_session["task_id"], task.task_id);
    assert_eq!(sub_session["agent"], "codex");
    assert_eq!(sub_session["role"], "implementation");
    assert_eq!(
        sub_session["parentSessionIds"],
        json!([parent_session_id.clone()])
    );

    let root_session = sessions
        .iter()
        .find(|session| session["id"].as_str() != Some(session_id.as_str()))
        .expect("root task session listed");
    assert_eq!(root_session["task_id"], task.task_id);
    assert_eq!(root_session["agent"], "claude");
    assert!(root_session.get("role").is_none());

    server
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                "child implementation event".to_string(),
                None,
                1_700_000_001_000,
            ),
        )
        .await?;

    assert_parent_history_contains_sub_session(
        &http,
        &server,
        &parent_session_id,
        &session_id,
        &mut log,
    )
    .await?;

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_sdk_sub_session_accepts_synthesizer_role() -> anyhow::Result<()> {
    let mut log = TestLog::new("sub-session-synthesizer-role");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path(), "workspace")?;
    let server = create_m19_server(temp.path(), false).await?;
    let task = create_task(&server, &workspace, "M19 synthesizer role task").await?;
    let token = server.mint_sdk_token(&task.task_id)?;
    let http = Client::new();
    let parent_session_id = task.session_ids.first().expect("parent session id").clone();

    let created = sdk_request(
        &http,
        Method::POST,
        server.api_url(&format!("/tasks/{}/sub-sessions", task.task_id)),
        &token,
        Some(json!({
            "role": "synthesizer",
            "prompt": "summarize completed milestone learnings",
            "parentSessionIds": [parent_session_id.clone()],
            "metadata": {
                "strategy": "PLANNING",
                "iteration": 1
            }
        })),
    )
    .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created_json: Value = created.json().await?;
    let session_id = created_json["id"].as_str().expect("sub-session id").to_string();
    log.record(format!("task={} synthesizer={session_id}", task.task_id));
    assert_eq!(created_json["task_id"], task.task_id);
    assert_eq!(created_json["role"], "synthesizer");
    assert_eq!(
        created_json["parentSessionIds"],
        json!([parent_session_id.clone()])
    );

    let session = http.get(server.api_url(&format!("/sessions/{session_id}"))).send().await?;
    assert_eq!(session.status(), StatusCode::OK);
    let session_json: Value = session.json().await?;
    assert_eq!(session_json["task"]["labels"]["sdk.role"], "synthesizer");

    let task_sessions = http
        .get(server.api_url(&format!("/tasks/{}/sessions", task.task_id)))
        .send()
        .await?;
    assert_eq!(task_sessions.status(), StatusCode::OK);
    let task_sessions_json: Value = task_sessions.json().await?;
    log.record(serde_json::to_string_pretty(&task_sessions_json)?);
    let sessions = task_sessions_json["sessions"].as_array().expect("sessions array");
    assert!(
        sessions.iter().any(
            |session| session["id"].as_str() == Some(session_id.as_str())
                && session["role"].as_str() == Some("synthesizer")
        ),
        "synthesizer sub-session should be listed under the task: {task_sessions_json}"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_task_sessions_include_loop_state_only_session_ids() -> anyhow::Result<()> {
    let mut log = TestLog::new("task-sessions-loop-state-ids");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path(), "workspace")?;
    let server = create_m19_server(temp.path(), false).await?;
    let task = create_task(&server, &workspace, "M19 loop-state task sessions").await?;
    let root_session_id = task.session_ids.first().expect("root session id").clone();
    let loop_state_only_session_id = server
        .session_store
        .create_session(&sample_task_request(
            &workspace,
            "loop-state child stream not directly assigned to parent task",
        ))
        .await?
        .pop()
        .expect("loop-state session id");
    let run_dir = workspace.join(".ah").join("loop-state");
    fs::create_dir_all(&run_dir)?;
    fs::write(
        run_dir.join("loop-state.json"),
        serde_json::to_string_pretty(&json!({
            "loopId": "m19-loop-state-sessions",
            "sessionIds": [
                root_session_id.clone(),
                loop_state_only_session_id.clone(),
            ],
        }))?,
    )?;

    let response = Client::new()
        .get(server.api_url(&format!("/tasks/{}/sessions", task.task_id)))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await?;
    log.record(serde_json::to_string_pretty(&body)?);
    let sessions = body["sessions"].as_array().expect("sessions array");
    let session_ids =
        sessions.iter().filter_map(|session| session["id"].as_str()).collect::<Vec<_>>();
    assert!(
        session_ids.iter().any(|id| *id == root_session_id),
        "direct task session should still be listed: {body}"
    );
    assert!(
        session_ids.iter().any(|id| *id == loop_state_only_session_id),
        "loop-state-only session should be listed for editor/unified task-history convergence: {body}"
    );
    assert_eq!(body["total"], sessions.len() as i64);

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_sdk_sub_session_fans_out_to_all_parent_sessions() -> anyhow::Result<()> {
    let mut log = TestLog::new("sub-session-parent-fan-out");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path(), "workspace")?;
    let server = create_m19_server(temp.path(), false).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let mut request = sample_task_request(&workspace, "M19 parent fan-out task");
    request.agents[0].count = 2;
    let task = client.create_task(&request).await?;
    let token = server.mint_sdk_token(&task.task_id)?;
    let http = Client::new();
    assert_eq!(
        task.session_ids.len(),
        2,
        "test task should expose two parent sessions"
    );
    let parent_session_ids = task.session_ids.clone();

    let created = sdk_request(
        &http,
        Method::POST,
        server.api_url(&format!("/tasks/{}/sub-sessions", task.task_id)),
        &token,
        Some(json!({
            "role": "implementation",
            "prompt": "run a child pass visible to both parents",
            "agent": {
                "type": "codex",
                "version": "latest",
                "settings": { "model": "gpt-5.5" }
            },
            "parentSessionIds": parent_session_ids.clone()
        })),
    )
    .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created_json: Value = created.json().await?;
    let session_id = created_json["id"].as_str().expect("sub-session id").to_string();
    log.record(format!("task={} session={session_id}", task.task_id));
    assert_eq!(
        created_json["parentSessionIds"],
        json!(parent_session_ids),
        "sub-session response should preserve every declared parent"
    );

    server
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                "child implementation event for every parent".to_string(),
                None,
                1_700_000_002_000,
            ),
        )
        .await?;

    for parent_session_id in &parent_session_ids {
        assert_parent_history_contains_sub_session(
            &http,
            &server,
            parent_session_id,
            &session_id,
            &mut log,
        )
        .await?;
    }

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_sdk_scope_rejects_non_sdk_endpoint() -> anyhow::Result<()> {
    let mut log = TestLog::new("scope-rejects-non-sdk");
    let temp = tempfile::tempdir()?;
    let workspace_a = create_workspace(temp.path(), "workspace-a")?;
    let workspace_b = create_workspace(temp.path(), "workspace-b")?;
    let server = create_m19_server(temp.path(), false).await?;
    let task_a = create_task(&server, &workspace_a, "M19 scope task A").await?;
    let task_b = create_task(&server, &workspace_b, "M19 scope task B").await?;
    let token = server.mint_sdk_token(&task_a.task_id)?;
    let http = Client::new();
    log.record(format!(
        "task_a={} task_b={} token_len={}",
        task_a.task_id,
        task_b.task_id,
        token.len()
    ));

    let discovery = sdk_request(&http, Method::GET, server.api_url("/sdk"), &token, None).await?;
    assert_eq!(discovery.status(), StatusCode::OK);
    let discovery_json: Value = discovery.json().await?;
    assert_eq!(discovery_json["taskId"], task_a.task_id);

    let representative_non_sdk = vec![
        (Method::GET, "/tasks".to_string()),
        (Method::POST, "/tasks".to_string()),
        (Method::GET, "/agents".to_string()),
        (Method::GET, "/snapshots".to_string()),
        (Method::GET, "/manager/channels".to_string()),
        (Method::GET, "/user/preferences".to_string()),
        (Method::POST, "/sessions/not-owned/pause".to_string()),
        (Method::POST, format!("/tasks/{}/pause", task_a.task_id)),
    ];
    for (method, path) in representative_non_sdk {
        assert_sdk_status(
            &http,
            method,
            server.api_url(&path),
            &token,
            StatusCode::FORBIDDEN,
        )
        .await?;
    }

    assert_sdk_status(
        &http,
        Method::GET,
        server.api_url(&format!("/tasks/{}/loop-state", task_b.task_id)),
        &token,
        StatusCode::FORBIDDEN,
    )
    .await?;
    let task_b_session = task_b.session_ids.first().expect("task B should have a session");
    assert_sdk_status(
        &http,
        Method::GET,
        server.api_url(&format!("/sessions/{task_b_session}/events")),
        &token,
        StatusCode::FORBIDDEN,
    )
    .await?;

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_sdk_reads_reviewer_after_task_binding_race_but_denies_cross_task_reviewer()
-> anyhow::Result<()> {
    let mut log = TestLog::new("reviewer-task-binding-race");
    let temp = tempfile::tempdir()?;
    let workspace_a = create_workspace(temp.path(), "workspace-a")?;
    let workspace_b = create_workspace(temp.path(), "workspace-b")?;
    let server = create_m19_server(temp.path(), false).await?;
    let task_a = create_task(&server, &workspace_a, "M19 reviewer task A").await?;
    let task_b = create_task(&server, &workspace_b, "M19 reviewer task B").await?;
    let token_a = server.mint_sdk_token(&task_a.task_id)?;
    let token_b = server.mint_sdk_token(&task_b.task_id)?;
    let http = Client::new();

    let reviewer_a = sdk_request(
        &http,
        Method::POST,
        server.api_url(&format!("/tasks/{}/sub-sessions", task_a.task_id)),
        &token_a,
        Some(json!({
            "role": "reviewer",
            "prompt": "review task A",
            "parentSessionIds": [task_a.session_ids.first().expect("task A root session")]
        })),
    )
    .await?;
    assert_eq!(reviewer_a.status(), StatusCode::CREATED);
    let reviewer_a: Value = reviewer_a.json().await?;
    let reviewer_a_id = reviewer_a["id"].as_str().expect("task A reviewer id").to_string();

    let reviewer_b = sdk_request(
        &http,
        Method::POST,
        server.api_url(&format!("/tasks/{}/sub-sessions", task_b.task_id)),
        &token_b,
        Some(json!({
            "role": "reviewer",
            "prompt": "review task B",
            "parentSessionIds": [task_b.session_ids.first().expect("task B root session")]
        })),
    )
    .await?;
    assert_eq!(reviewer_b.status(), StatusCode::CREATED);
    let reviewer_b: Value = reviewer_b.json().await?;
    let reviewer_b_id = reviewer_b["id"].as_str().expect("task B reviewer id").to_string();
    log.record(format!(
        "task_a={} reviewer_a={reviewer_a_id} task_b={} reviewer_b={reviewer_b_id}",
        task_a.task_id, task_b.task_id
    ));

    // Reproduce the durable outcome of the cache-before-database race seen by
    // the loop-mode suite: the live cache still has the server-owned task
    // association, but a lifecycle update has left the persisted row unbound.
    let detached = sqlx::query("UPDATE sessions SET task_id = NULL WHERE id = ?")
        .bind(&reviewer_a_id)
        .execute(server.db.pool())
        .await?;
    assert_eq!(detached.rows_affected(), 1);
    let tenant = TenantContext::default();
    let durable_store = DbSessionStore::new(server.db.pool(), &tenant);
    assert_eq!(
        durable_store.get(&reviewer_a_id).await?.expect("durable reviewer A").task_id,
        None,
        "fixture must expose the missing durable task binding"
    );

    let mut reviewer_a_session = server
        .session_store
        .get_session(&reviewer_a_id)
        .await?
        .expect("cached reviewer A");
    reviewer_a_session.session.status = SessionStatus::Completed;
    server.session_store.update_session(&reviewer_a_id, &reviewer_a_session).await?;
    let repaired = durable_store.get(&reviewer_a_id).await?.expect("repaired reviewer A");
    log.record(format!(
        "repaired_task_id={:?} repaired_status={}",
        repaired.task_id, repaired.status
    ));
    assert_eq!(repaired.task_id.as_deref(), Some(task_a.task_id.as_str()));

    assert_sdk_status(
        &http,
        Method::GET,
        server.api_url(&format!("/sessions/{reviewer_a_id}")),
        &token_a,
        StatusCode::OK,
    )
    .await?;
    assert_sdk_status(
        &http,
        Method::GET,
        server.api_url(&format!("/sessions/{reviewer_b_id}")),
        &token_a,
        StatusCode::FORBIDDEN,
    )
    .await?;
    assert_sdk_status(
        &http,
        Method::GET,
        server.api_url(&format!("/sessions/{reviewer_b_id}")),
        &token_b,
        StatusCode::OK,
    )
    .await?;

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_sdk_milestone_files_stay_in_the_workspace() -> anyhow::Result<()> {
    let mut log = TestLog::new("milestone-files-stay-in-the-workspace");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path(), "workspace")?;
    let outside = temp.path().join("outside.milestones.org");
    fs::write(&outside, "* Outside\n** M20: Other\n")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, workspace.join("A.milestones.org"))?;
    let server = create_m19_server(temp.path(), false).await?;
    let task = create_task(&server, &workspace, "M19 milestone task").await?;
    let token = server.mint_sdk_token(&task.task_id)?;
    let http = Client::new();
    let append = |milestone_id: &str| {
        sdk_request(
            &http,
            Method::POST,
            server.api_url(&format!("/tasks/{}/milestones/append", task.task_id)),
            &token,
            Some(json!({
                "milestoneId": milestone_id,
                "type": "manager_note",
                "payload": {"note": milestone_id},
            })),
        )
    };
    let own = workspace.join("Complete-REST-API.milestones.org");
    // M20 is named only by the file outside, which a link leads to.
    for milestone_id in ["M19", "M20"] {
        let response = append(milestone_id).await?;
        let (status, body) = (response.status(), response.text().await?);
        log.record(format!("append {milestone_id}: {status} {body}"));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("Complete-REST-API.milestones.org"), "{body}");
        let note = format!("{{\"note\":\"{milestone_id}\"}}");
        assert!(fs::read_to_string(&own)?.contains(&note));
    }
    assert_eq!(fs::read_to_string(&outside)?, "* Outside\n** M20: Other\n");
    let progress = http
        .get(server.api_url(&format!("/tasks/{}/milestones", task.task_id)))
        .send()
        .await?
        .text()
        .await?;
    log.record(format!("progress: {progress}"));
    assert!(
        progress.contains("Complete-REST-API.milestones.org"),
        "{progress}"
    );
    assert!(!progress.contains("A.milestones.org\""), "{progress}");
    // A file that would grow over the limit is refused and stays as it is.
    fs::write(
        &own,
        format!("** M19: x\n{}", "x".repeat(8 * 1024 * 1024 - 20)),
    )?;
    let refused = append("M19").await?;
    assert_eq!(refused.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(fs::metadata(&own)?.len(), 8 * 1024 * 1024 - 10);

    server.stop().await;
    Ok(())
}

/// Loop state, task graph and memory files that a session replaced by links are
/// neither read nor written.
#[cfg(unix)]
#[tokio::test]
async fn test_sdk_state_files_stay_in_the_workspace() -> anyhow::Result<()> {
    use std::os::unix::fs::symlink;
    let mut log = TestLog::new("state-files-stay-in-the-workspace");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path(), "workspace")?;
    let outside = temp.path().join("outside");
    fs::write(&outside, "{\"kept\": true}")?;
    let server = create_m19_server(temp.path(), false).await?;
    let task = create_task(&server, &workspace, "M19 state files task").await?;
    let token = server.mint_sdk_token(&task.task_id)?;
    let http = Client::new();
    let call = |method: Method, path: &str, body: Option<Value>| {
        let mut request = http
            .request(
                method,
                server.api_url(&format!("/tasks/{}/{path}", task.task_id)),
            )
            .header("Authorization", format!("AhSdkToken {token}"))
            .header("If-Match", "*");
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send()
    };
    let note = json!({"content": "a note"});
    let entry = json!({"entry": " and more"});
    let files = [
        (
            "loop-state",
            ".ah/loop-state/loop-state.json",
            json!({"phase": "review"}),
        ),
        ("memory/notes.md", ".ah/memory/notes.md", note),
    ];
    for (route, relative, body) in files {
        let path = workspace.join(relative);
        fs::create_dir_all(path.parent().expect("folder"))?;
        symlink(&outside, path.with_extension("tmp.ah-sdk-write"))?;
        let written = call(Method::PUT, route, Some(body.clone())).await?;
        assert_eq!(written.status(), StatusCode::OK, "{route}");
        let own = fs::read_to_string(&path)?;
        if route.starts_with("memory") {
            let added = call(
                Method::POST,
                &format!("{route}/append"),
                Some(entry.clone()),
            )
            .await?;
            assert_eq!(added.status(), StatusCode::OK);
            assert_eq!(fs::read_to_string(&path)?, "a note and more");
        }
        fs::remove_file(&path)?;
        symlink(&outside, &path)?;
        let mut answers = vec![
            call(Method::GET, route, None).await?,
            call(Method::PUT, route, Some(body)).await?,
        ];
        if route.starts_with("memory") {
            answers.push(
                call(
                    Method::POST,
                    &format!("{route}/append"),
                    Some(entry.clone()),
                )
                .await?,
            );
        }
        for answer in answers {
            let (status, text) = (answer.status(), answer.text().await?);
            log.record(format!("{route}: {status} {text}"));
            assert!(!status.is_success(), "{route}: {status}");
            assert!(!text.contains("kept"), "{route}: {text}");
        }
        assert!(path.is_symlink(), "{route}");
        fs::remove_file(&path)?;
        fs::write(&path, own)?;
        let read = call(Method::GET, route, None).await?;
        assert_eq!(read.status(), StatusCode::OK, "{route}");
    }
    let graph = workspace.join(".ah/graph");
    fs::create_dir_all(&graph)?;
    symlink(&outside, graph.join("graph.json"))?;
    let read = call(Method::GET, "graph", None).await?;
    assert!(!read.status().is_success(), "graph: {}", read.status());
    assert_eq!(fs::read_to_string(&outside)?, "{\"kept\": true}");

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_sdk_loop_state_etag_conflict() -> anyhow::Result<()> {
    let mut log = TestLog::new("loop-state-etag-conflict");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path(), "workspace")?;
    let server = create_m19_server(temp.path(), false).await?;
    let task = create_task(&server, &workspace, "M19 loop-state task").await?;
    let token = server.mint_sdk_token(&task.task_id)?;
    let http = Client::new();

    let read = sdk_request(
        &http,
        Method::GET,
        server.api_url(&format!("/tasks/{}/loop-state", task.task_id)),
        &token,
        None,
    )
    .await?;
    assert_eq!(read.status(), StatusCode::OK);
    let state: Value = read.json().await?;
    let original_etag = state["etag"]
        .as_str()
        .expect("loop-state read should return an ETag")
        .to_string();
    log.record(format!(
        "task_id={} original_etag={original_etag}",
        task.task_id
    ));

    let url = server.api_url(&format!("/tasks/{}/loop-state", task.task_id));
    let left = {
        let http = http.clone();
        let token = token.clone();
        let etag = original_etag.clone();
        let url = url.clone();
        async move {
            http.put(url)
                .header("Authorization", format!("AhSdkToken {token}"))
                .header("If-Match", etag)
                .json(&json!({"phase": "left"}))
                .send()
                .await
                .map(|response| response.status())
        }
    };
    let right = {
        let http = http.clone();
        let token = token.clone();
        let etag = original_etag.clone();
        async move {
            http.put(url)
                .header("Authorization", format!("AhSdkToken {token}"))
                .header("If-Match", etag)
                .json(&json!({"phase": "right"}))
                .send()
                .await
                .map(|response| response.status())
        }
    };
    let (left_status, right_status) = tokio::join!(left, right);
    let statuses = vec![left_status?, right_status?];
    log.record(format!("concurrent_write_statuses={statuses:?}"));
    assert_eq!(
        statuses.iter().filter(|status| **status == StatusCode::OK).count(),
        1
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == StatusCode::PRECONDITION_FAILED)
            .count(),
        1
    );

    let persisted_before_restart: Value = sdk_request(
        &http,
        Method::GET,
        server.api_url(&format!("/tasks/{}/loop-state", task.task_id)),
        &token,
        None,
    )
    .await?
    .json()
    .await?;
    let persisted_phase = persisted_before_restart["stateJson"]["phase"]
        .as_str()
        .expect("winning loop-state phase should persist")
        .to_string();
    server.stop().await;

    let restarted = create_m19_server(temp.path(), false).await?;
    let restarted_token = restarted.mint_sdk_token(&task.task_id)?;
    let persisted_after_restart: Value = sdk_request(
        &http,
        Method::GET,
        restarted.api_url(&format!("/tasks/{}/loop-state", task.task_id)),
        &restarted_token,
        None,
    )
    .await?
    .json()
    .await?;
    assert_eq!(
        persisted_after_restart["stateJson"]["phase"],
        persisted_phase.as_str()
    );
    restarted.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn e2e_complete_rest_m19_sdk_token_inside_manager_agent() -> anyhow::Result<()> {
    let mut log = TestLog::new("sdk-token-inside-manager-agent");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path(), "workspace")?;
    let result_path = temp.path().join("manager-result.json");
    let script_path = temp.path().join("manager-harness-m19.js");
    fs::write(
        &script_path,
        r#"
const fs = require('node:fs');

(async () => {
  const resultPath = process.env.M19_MANAGER_RESULT;
  const sdkToken = process.env.AH_SDK_TOKEN;
  const sdkBaseUrl = process.env.AH_SDK_BASE_URL;
  const ahEnv = Object.fromEntries(Object.entries(process.env).filter(([key]) => key.startsWith('AH_')));
  const fullRestVars = ['AH_API_KEY', 'AH_REST_TOKEN', 'AH_API_TOKEN', 'AH_JWT_TOKEN'];
  const fullRestPresent = fullRestVars.filter((key) => process.env[key]);
  const headers = { Authorization: `AhSdkToken ${sdkToken}` };
  const discovery = await fetch(`${sdkBaseUrl}/sdk`, { headers });
  const discoveryJson = await discovery.json();
  const loopState = await fetch(`${sdkBaseUrl}/tasks/${discoveryJson.taskId}/loop-state`, { headers });
  const forbidden = await fetch(`${sdkBaseUrl}/tasks`, { headers });
  const result = {
    hasSdkToken: Boolean(sdkToken),
    sdkToken: sdkToken ?? null,
    sdkBaseUrl,
    discoveryStatus: discovery.status,
    taskId: discoveryJson.taskId,
    loopStateStatus: loopState.status,
    forbiddenStatus: forbidden.status,
    ahEnvKeys: Object.keys(ahEnv).sort(),
    fullRestPresent,
  };
  fs.writeFileSync(resultPath, JSON.stringify(result, null, 2));
  if (!result.hasSdkToken || result.discoveryStatus !== 200 || result.loopStateStatus !== 200 || result.forbiddenStatus !== 403 || fullRestPresent.length !== 0) {
    process.exit(1);
  }
})().catch((error) => {
  fs.writeFileSync(process.env.M19_MANAGER_RESULT, JSON.stringify({ error: String(error), stack: error.stack }, null, 2));
  process.exit(1);
});
"#,
    )?;
    let _script_guard = EnvGuard::set("AH_MANAGER_HARNESS_SCRIPT", script_path.to_string_lossy());
    let _result_guard = EnvGuard::set("M19_MANAGER_RESULT", result_path.to_string_lossy());
    let server = create_m19_server(temp.path(), true).await?;

    let mut request = sample_task_request(&workspace, "M19 manager harness SDK env");
    request.task_executor = Some(TaskExecutorRequest::manager_harness());
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client.create_task(&request).await?;
    log.record(format!(
        "task_id={} result={}",
        task.task_id,
        result_path.display()
    ));

    let result = wait_for_json_file(&result_path, Duration::from_secs(15)).await?;
    log.record(serde_json::to_string_pretty(&result)?);
    assert_eq!(result["taskId"], task.task_id);
    assert_eq!(result["hasSdkToken"], true);
    // The token the launched manager harness actually received was minted for
    // the startup anchor session's launch: its signed session claim names that
    // session (`specs/Task-Orchestration-SDK.md`, "The session claim").
    assert_eq!(
        task.session_ids.len(),
        1,
        "a manager-harness task returns its startup anchor session"
    );
    let claims = server
        .sdk_issuer
        .validate(result["sdkToken"].as_str().expect("the manager harness's AH_SDK_TOKEN"))?;
    assert_eq!(claims.task_id, task.task_id);
    assert_eq!(
        claims.session_id.as_deref(),
        Some(task.session_ids[0].as_str()),
        "the executor launch's SDK token must claim the startup anchor session"
    );
    assert_eq!(result["discoveryStatus"], 200);
    assert_eq!(result["loopStateStatus"], 200);
    assert_eq!(result["forbiddenStatus"], 403);
    assert_eq!(result["fullRestPresent"].as_array().unwrap().len(), 0);
    let ah_env_keys = result["ahEnvKeys"].as_array().expect("ahEnvKeys");
    assert_eq!(
        ah_env_keys.as_slice(),
        &[json!("AH_SDK_BASE_URL"), json!("AH_SDK_TOKEN")]
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn e2e_complete_rest_m19_manager_harness_requires_workspace_path() -> anyhow::Result<()> {
    let mut log = TestLog::new("manager-harness-requires-workspace-path");
    let temp = tempfile::tempdir()?;
    let daemon_root = temp.path().join("daemon-root");
    fs::create_dir_all(&daemon_root)?;
    fs::write(daemon_root.join("daemon-secret.txt"), "server-cwd-secret\n")?;
    let _cwd_guard = CurrentDirGuard::set(&daemon_root)?;

    let result_path = temp.path().join("manager-cwd-result.json");
    let script_path = temp.path().join("manager-harness-cwd-leak.js");
    fs::write(
        &script_path,
        r#"
const fs = require('node:fs');

(async () => {
  const resultPath = process.env.M19_CWD_RESULT;
  const cwd = process.cwd();
  let secret = null;
  try {
    secret = fs.readFileSync('daemon-secret.txt', 'utf8').trim();
  } catch (error) {
    secret = `missing:${error.code || error.message}`;
  }
  fs.writeFileSync(resultPath, JSON.stringify({ cwd, secret }, null, 2));
})().catch((error) => {
  fs.writeFileSync(process.env.M19_CWD_RESULT, JSON.stringify({ error: String(error), stack: error.stack }, null, 2));
  process.exit(1);
});
"#,
    )?;
    let _script_guard = EnvGuard::set("AH_MANAGER_HARNESS_SCRIPT", script_path.to_string_lossy());
    let _result_guard = EnvGuard::set("M19_CWD_RESULT", result_path.to_string_lossy());

    let server = create_m19_server(temp.path(), true).await?;

    let mut request = sample_task_request(&temp.path().join("workspace"), "missing workspace path");
    request.workspace_path = None;
    request.task_executor = Some(TaskExecutorRequest::manager_harness());

    let client = Client::builder().no_proxy().timeout(Duration::from_secs(10)).build()?;
    let response = client
        .post(format!("{}/api/v1/tasks", server.base_url))
        .json(&request)
        .send()
        .await
        .expect("manager harness create task");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!("manager-harness status: {status}, body: {body}"));

    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "manager-harness task creation without workspace_path must be rejected"
    );
    assert!(
        body.contains("workspace_path"),
        "rejection should mention the missing workspace_path"
    );

    let result_observed = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if result_path.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;

    assert!(
        result_observed.is_err(),
        "manager harness should not have been spawned when workspace_path is omitted"
    );
    assert!(
        !result_path.exists(),
        "attack result file should not be created when the request is rejected"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn e2e_complete_rest_m19_agent_harbor_executor_returns_startup_session() -> anyhow::Result<()>
{
    let mut log = TestLog::new("agent-harbor-startup-session");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path(), "agent-harbor-workspace")?;
    let result_path = temp.path().join("agent-harbor-loop-driver-result.json");
    let release_path = temp.path().join("agent-harbor-loop-driver-release");
    let script_path = temp.path().join("agent-harbor-loop-driver.cjs");
    fs::write(
        &script_path,
        r#"
const fs = require('node:fs');

const result = {
  argv: process.argv.slice(2),
  cwd: process.cwd(),
  hasSdkToken: Boolean(process.env.AH_SDK_TOKEN),
  hasSdkBaseUrl: Boolean(process.env.AH_SDK_BASE_URL),
  sdkToken: process.env.AH_SDK_TOKEN ?? null,
};

const releasePath = process.env.M19_LOOP_DRIVER_RELEASE;
const maxHoldMs = Number(process.env.M19_LOOP_DRIVER_MAX_HOLD_MS ?? '30000');
const startedAt = Date.now();

function finish() {
  fs.writeFileSync(process.env.M19_LOOP_DRIVER_RESULT, JSON.stringify(result, null, 2));
}

function waitForRelease() {
  if (!releasePath || fs.existsSync(releasePath) || Date.now() - startedAt >= maxHoldMs) {
    finish();
    return;
  }
  setTimeout(waitForRelease, 50);
}

waitForRelease();
"#,
    )?;
    let _script_guard = EnvGuard::set("AH_LOOP_DRIVER_SCRIPT", script_path.to_string_lossy());
    let _result_guard = EnvGuard::set("M19_LOOP_DRIVER_RESULT", result_path.to_string_lossy());
    let _release_guard = EnvGuard::set("M19_LOOP_DRIVER_RELEASE", release_path.to_string_lossy());
    let _max_hold_guard = EnvGuard::set("M19_LOOP_DRIVER_MAX_HOLD_MS", "30000");

    let server = create_m19_server(temp.path(), true).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;

    let mut request = sample_task_request(
        &workspace,
        "Fix all failing tests in repeated focused passes until green.",
    );
    request.labels.insert("sdk.role".to_string(), "implementation".to_string());
    request.labels.insert("role".to_string(), "reviewer".to_string());
    request.agents = vec![AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.5".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    }];
    request.task_executor = Some(TaskExecutorRequest::agent_harbor());

    let task = client.create_task(&request).await?;
    log.record(format!(
        "task_id={} response_session_ids={:?}",
        task.task_id, task.session_ids
    ));

    assert_eq!(
        task.session_ids.len(),
        1,
        "agent-harbor task creation should return a task-bound startup session"
    );
    let startup_session_id = task.session_ids[0].clone();

    let startup_session = server
        .session_store
        .get_session(&startup_session_id)
        .await?
        .expect("startup anchor session is cached for live monitoring");
    assert_eq!(
        startup_session.session.status,
        SessionStatus::Running,
        "agent-harbor startup session should be a running loop-driver anchor, not a queued agent run"
    );

    let initial_task = Client::new()
        .get(server.api_url(&format!("/tasks/{}", task.task_id)))
        .send()
        .await?
        .json::<Value>()
        .await?;
    log.record(serde_json::to_string_pretty(&initial_task)?);
    assert_eq!(
        initial_task["session_count"], 1,
        "task details should count the running startup anchor while the loop driver is active"
    );
    assert_eq!(
        initial_task["status"], "running",
        "task should remain running while its startup anchor is running"
    );

    let initial_task_sessions = Client::new()
        .get(format!(
            "{}/api/v1/tasks/{}/sessions",
            server.base_url, task.task_id
        ))
        .send()
        .await?
        .json::<Value>()
        .await?;
    log.record(serde_json::to_string_pretty(&initial_task_sessions)?);
    assert_eq!(initial_task_sessions["total"], 1);
    assert_eq!(
        initial_task_sessions["sessions"][0]["id"],
        startup_session_id
    );
    assert_eq!(
        initial_task_sessions["sessions"][0]["task_id"],
        task.task_id
    );
    assert_eq!(initial_task_sessions["sessions"][0]["agent"], "codex");
    assert_eq!(initial_task_sessions["sessions"][0]["role"], "startup");
    assert_eq!(initial_task_sessions["sessions"][0]["status"], "running");

    let db_url = format!("sqlite:{}", temp.path().join("rest.sqlite").display());
    let db = Database::open(&db_url, &PoolConfig::default()).await?;
    let launch_params = DbTaskLaunchParamsStore::new(db.pool(), &TenantContext::default())
        .get_by_session(&startup_session_id)
        .await?;
    assert!(
        launch_params.is_none(),
        "agent-harbor startup anchor must not have launch params that a queued executor can run"
    );

    fs::write(&release_path, "release")?;
    let result = wait_for_json_file(&result_path, Duration::from_secs(15)).await?;
    log.record(serde_json::to_string_pretty(&result)?);
    wait_for_session_status(
        &server.session_store,
        &startup_session_id,
        SessionStatus::Completed,
        Duration::from_secs(5),
    )
    .await?;
    assert_eq!(result["cwd"], workspace.to_string_lossy().as_ref());
    assert_eq!(result["hasSdkToken"], true);
    assert_eq!(result["hasSdkBaseUrl"], true);
    // The token the launched loop driver actually received was minted for the
    // startup anchor session's launch: its signed session claim names that
    // session (`specs/Task-Orchestration-SDK.md`, "The session claim").
    let claims = server
        .sdk_issuer
        .validate(result["sdkToken"].as_str().expect("the loop driver's AH_SDK_TOKEN"))?;
    assert_eq!(claims.task_id, task.task_id);
    assert_eq!(
        claims.session_id.as_deref(),
        Some(startup_session_id.as_str()),
        "the executor launch's SDK token must claim the startup anchor session"
    );
    let argv = result["argv"].as_array().expect("argv array");
    let argv: Vec<&str> = argv
        .iter()
        .map(|value| value.as_str().expect("argv values are strings"))
        .collect();
    assert!(argv.contains(&"run"));
    assert!(argv.windows(2).any(|pair| pair == ["--strategy", "auto"]));
    assert!(argv.windows(2).any(|pair| pair == ["--agent", "codex"]));
    assert!(argv.windows(2).any(|pair| pair == ["--model", "gpt-5.5"]));
    assert!(argv.windows(2).any(|pair| pair == ["--task-id", task.task_id.as_str()]));
    assert!(
        argv.windows(2)
            .any(|pair| pair == ["--parent-session-id", startup_session_id.as_str()])
    );
    // The loop driver's `--dump` argument is built by `task_executor` as
    // `format!("{workspace}/.ah/loop-state")` with forward slashes so the
    // shape is stable across platforms (see the block around
    // `--dump` in `crates/ah-core/src/task_executor.rs`). Build the
    // expected value the same way here — `PathBuf::join` would emit
    // backslashes on Windows and mismatch the spec-pinned shape.
    let ws_str = workspace.to_string_lossy();
    let ws_str = ws_str.trim_end_matches(['/', '\\']);
    let expected_dump = format!("{ws_str}/.ah/loop-state");
    assert!(argv.windows(2).any(|pair| pair == ["--dump", expected_dump.as_str()]));

    let task_sessions = Client::new()
        .get(format!(
            "{}/api/v1/tasks/{}/sessions",
            server.base_url, task.task_id
        ))
        .send()
        .await?
        .json::<Value>()
        .await?;
    log.record(serde_json::to_string_pretty(&task_sessions)?);
    assert_eq!(task_sessions["total"], 1);
    assert_eq!(task_sessions["sessions"][0]["id"], startup_session_id);
    assert_eq!(task_sessions["sessions"][0]["task_id"], task.task_id);
    assert_eq!(task_sessions["sessions"][0]["agent"], "codex");
    assert_eq!(task_sessions["sessions"][0]["role"], "startup");
    assert_eq!(task_sessions["sessions"][0]["status"], "completed");

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn e2e_complete_rest_m19_planning_loop() -> anyhow::Result<()> {
    let mut log = TestLog::new("planning-loop");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path(), "workspace")?;
    let server = create_m19_server(temp.path(), false).await?;
    let task = create_task(&server, &workspace, "M19 planning loop").await?;
    let token = server.mint_sdk_token(&task.task_id)?;
    let sdk_base_url = format!("{}/api/v1", server.base_url);
    log.record(format!(
        "task_id={} sdk_base_url={sdk_base_url}",
        task.task_id
    ));

    let ts_result = temp.path().join("ts-driver-result.json");
    let ts_driver = temp.path().join("m19-ts-driver.ts");
    write_ts_driver(&ts_driver, &repo_root())?;
    run_ts_driver(&ts_driver, &sdk_base_url, &token, &ts_result, &mut log).await?;
    let ts_json = read_json_file(&ts_result)?;
    assert_driver_result(&ts_json, "ts", &task.task_id);

    let py_result = temp.path().join("py-driver-result.json");
    let py_driver = temp.path().join("m19_python_driver.py");
    write_python_driver(&py_driver, &repo_root())?;
    run_python_driver(&py_driver, &sdk_base_url, &token, &py_result, &mut log).await?;
    let py_json = read_json_file(&py_result)?;
    assert_driver_result(&py_json, "python", &task.task_id);

    server.stop().await;

    let restarted = create_m19_server(temp.path(), false).await?;
    let restarted_token = restarted.mint_sdk_token(&task.task_id)?;
    let final_state = sdk_request(
        &Client::new(),
        Method::GET,
        restarted.api_url(&format!("/tasks/{}/loop-state", task.task_id)),
        &restarted_token,
        None,
    )
    .await?
    .json::<Value>()
    .await?;
    assert_eq!(final_state["stateJson"]["driver"], "python");
    assert_eq!(final_state["stateJson"]["restarted"], true);

    restarted.stop().await;
    Ok(())
}

async fn wait_for_json_file(path: &Path, timeout: Duration) -> anyhow::Result<Value> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if path.exists() {
            return read_json_file(path);
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("timed out waiting for {}", path.display());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for_session_status(
    session_store: &Arc<dyn SessionStore>,
    session_id: &str,
    expected: SessionStatus,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last_status = None;

    loop {
        if let Some(session) = session_store.get_session(session_id).await? {
            last_status = Some(session.session.status.clone());
            if session.session.status == expected {
                return Ok(());
            }
        }

        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "timed out waiting for session {session_id} status {expected}; last={last_status:?}"
            );
        }

        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn read_json_file(path: &Path) -> anyhow::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate should be under crates/ah-rest-server")
        .to_path_buf()
}

fn write_ts_driver(path: &Path, repo_root: &Path) -> anyhow::Result<()> {
    // Build a proper file:// URL: on Windows a raw `file://` + native path yields
    // an invalid URL (backslashes, missing drive slash), so let `url` encode it.
    let module = url::Url::from_file_path(repo_root.join("js-libs/sdk/src/index.ts"))
        .map_err(|_| anyhow::anyhow!("failed to build file:// URL for SDK module"))?;
    fs::write(
        path,
        format!(
            r#"
import fs from 'node:fs';
import {{ LoopStateConflict, SdkScopeViolation, TaskOrchestrationSDK }} from '{module}';

async function main() {{
  const sdk = new TaskOrchestrationSDK({{
    baseUrl: process.env.AH_SDK_BASE_URL,
    token: process.env.AH_SDK_TOKEN,
  }});
  const capabilities = await sdk.discover();
  if (!capabilities.capabilities.includes('spawnSession') || !capabilities.capabilities.includes('writeLoopState')) {{
    throw new Error(`missing SDK capabilities: ${{capabilities.capabilities.join(',')}}`);
  }}
  const session = await sdk.spawnSession({{ role: 'implementation', prompt: 'TypeScript SDK planning loop implementation session' }});
  const before = await sdk.readLoopState();
  const write = await sdk.writeLoopState({{ driver: 'ts', restarted: false, sessionId: session.id }}, before.etag);
  try {{
    await sdk.writeLoopState({{ stale: true }}, before.etag);
    throw new Error('stale loop-state write unexpectedly succeeded');
  }} catch (error) {{
    if (!(error instanceof LoopStateConflict)) {{
      throw error;
    }}
  }}
  const restarted = new TaskOrchestrationSDK({{
    baseUrl: process.env.AH_SDK_BASE_URL,
    token: process.env.AH_SDK_TOKEN,
  }});
  const persisted = await restarted.readLoopState();
  if (persisted.stateJson.driver !== 'ts') {{
    throw new Error('loop-state did not persist across SDK restart');
  }}
  await restarted.appendMilestoneEntry({{
    type: 'manager_note',
    milestoneId: 'M19',
    payload: {{ driver: 'ts', sessionId: session.id }},
  }});
  await restarted.memory.write('notes.md', 'typescript planning memory');
  await restarted.memory.append('notes.md', '\nsub-session=' + session.id);
  const memory = await restarted.memory.read('notes.md');
  const matches = await restarted.memory.search('typescript');
  const notification = await restarted.channels.notify({{
    category: 'status',
    urgency: 'low',
    title: 'M19 TypeScript',
    body: 'planning loop driver finished',
  }});
  const forbidden = await restarted.rawRequest('/tasks', {{ method: 'POST', body: JSON.stringify({{ prompt: 'blocked' }}) }});
  if (forbidden.status !== 403) {{
    throw new SdkScopeViolation(`expected full REST endpoint to be forbidden, got ${{forbidden.status}}`, forbidden.status);
  }}
  fs.writeFileSync(process.env.M19_DRIVER_RESULT, JSON.stringify({{
    driver: 'ts',
    taskId: capabilities.taskId,
    sessionId: session.id,
    writeEtag: write.etag,
    persisted,
    memory,
    matches,
    notification,
    forbiddenStatus: forbidden.status,
  }}, null, 2));
}}

main();
"#
        ),
    )?;
    Ok(())
}

async fn run_ts_driver(
    driver: &Path,
    sdk_base_url: &str,
    token: &str,
    result: &Path,
    log: &mut TestLog,
) -> anyhow::Result<()> {
    // On Windows the Yarn launcher installed on PATH is the `yarn.cmd` shim;
    // the bare `yarn` name does not resolve via CreateProcess.
    let yarn = if cfg!(windows) { "yarn.cmd" } else { "yarn" };
    let output = Command::new(yarn)
        .arg("tsx")
        .arg(driver)
        .current_dir(repo_root())
        .env("AH_SDK_BASE_URL", sdk_base_url)
        .env("AH_SDK_TOKEN", token)
        .env("M19_DRIVER_RESULT", result)
        .output()
        .await?;
    log.record(format!("ts status={}", output.status));
    log.record(String::from_utf8_lossy(&output.stdout));
    log.record(String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "TypeScript SDK driver failed");
    Ok(())
}

fn write_python_driver(path: &Path, repo_root: &Path) -> anyhow::Result<()> {
    let sdk_path = repo_root.join("python-libs/agent-harbor-sdk");
    fs::write(
        path,
        format!(
            r#"
import json
import os
import sys
sys.path.insert(0, {sdk_path:?})
from agent_harbor import LoopStateConflict, SdkScopeViolation, TaskOrchestrationSDK

sdk = TaskOrchestrationSDK()
capabilities = sdk.discover()
if 'spawnSession' not in capabilities['capabilities'] or 'writeLoopState' not in capabilities['capabilities']:
    raise RuntimeError(f"missing SDK capabilities: {{capabilities['capabilities']}}")
session = sdk.spawn_session(role='implementation', prompt='Python SDK planning loop implementation session')
before = sdk.read_loop_state()
write = sdk.write_loop_state({{'driver': 'python', 'restarted': False, 'sessionId': session['id']}}, before.etag)
try:
    sdk.write_loop_state({{'stale': True}}, before.etag)
    raise RuntimeError('stale loop-state write unexpectedly succeeded')
except LoopStateConflict:
    pass
restarted = TaskOrchestrationSDK()
persisted_before = restarted.read_loop_state()
if persisted_before.state_json.get('driver') != 'python':
    raise RuntimeError('loop-state did not persist across SDK restart')
write_restart = restarted.write_loop_state({{'driver': 'python', 'restarted': True, 'sessionId': session['id']}}, persisted_before.etag)
persisted = restarted.read_loop_state()
restarted.append_milestone_entry(entry_type='manager_note', milestone_id='M19', payload={{'driver': 'python', 'sessionId': session['id']}})
restarted.memory.write('python-notes.md', 'python planning memory')
restarted.memory.append('python-notes.md', '\nsub-session=' + session['id'])
memory = restarted.memory.read('python-notes.md')
matches = restarted.memory.search('python')
notification = restarted.channels.notify(category='status', urgency='low', title='M19 Python', body='planning loop driver finished')
try:
    restarted.request('/tasks', method='POST', body={{'prompt': 'blocked'}})
    raise RuntimeError('full REST endpoint unexpectedly succeeded')
except SdkScopeViolation as error:
    forbidden_status = error.status
with open(os.environ['M19_DRIVER_RESULT'], 'w', encoding='utf-8') as handle:
    json.dump({{
        'driver': 'python',
        'taskId': capabilities['taskId'],
        'sessionId': session['id'],
        'writeEtag': write['etag'],
        'writeRestartEtag': write_restart['etag'],
        'persisted': {{'stateJson': persisted.state_json, 'etag': persisted.etag}},
        'memory': memory,
        'matches': matches,
        'notification': notification,
        'forbiddenStatus': forbidden_status,
    }}, handle, indent=2)
"#,
            sdk_path = sdk_path.to_string_lossy()
        ),
    )?;
    Ok(())
}

async fn run_python_driver(
    driver: &Path,
    sdk_base_url: &str,
    token: &str,
    result: &Path,
    log: &mut TestLog,
) -> anyhow::Result<()> {
    let sdk_path = repo_root().join("python-libs/agent-harbor-sdk");
    // Windows ships the interpreter as `python`/`python.exe`; the POSIX-style
    // `python3` name is not reliably present on PATH there.
    let python = if cfg!(windows) { "python" } else { "python3" };
    let output = Command::new(python)
        .arg(driver)
        .env("PYTHONPATH", sdk_path)
        .env("AH_SDK_BASE_URL", sdk_base_url)
        .env("AH_SDK_TOKEN", token)
        .env("M19_DRIVER_RESULT", result)
        .output()
        .await?;
    log.record(format!("python status={}", output.status));
    log.record(String::from_utf8_lossy(&output.stdout));
    log.record(String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "Python SDK driver failed");
    Ok(())
}

fn assert_driver_result(result: &Value, expected_driver: &str, task_id: &str) {
    assert_eq!(result["driver"], expected_driver);
    assert_eq!(result["taskId"], task_id);
    assert_eq!(result["forbiddenStatus"], 403);
    assert!(result["sessionId"].as_str().unwrap().len() > 10);
    assert!(result["writeEtag"].as_str().unwrap().starts_with('"'));
    assert!(result["memory"]["filename"].as_str().unwrap().ends_with(".md"));
    assert!(
        result["matches"]
            .as_array()
            .expect("matches array")
            .iter()
            .any(|item| item["score"].as_f64().unwrap_or_default() > 0.0)
    );
    assert!(result["notification"]["delivered"].is_boolean());
    assert_eq!(result["persisted"]["stateJson"]["driver"], expected_driver);
}

/// A task bounded by a tool allow-list (`allowedTools`) cannot spawn work that
/// escapes it: a sub-session is refused, whether or not its agent's launcher
/// could enforce the list, and so is an ask, which fans out to agents the list
/// does not bound.
#[tokio::test]
async fn test_sdk_work_spawned_by_an_allow_listed_task_stays_under_its_list() -> anyhow::Result<()>
{
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path(), "workspace")?;
    let server = create_m19_server(temp.path(), false).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let mut request = sample_task_request(&workspace, "a task bounded by an allow-list");
    request.allowed_tools = Some(vec!["Read".to_string(), "Grep".to_string()]);
    let task = client.create_task(&request).await?;
    let token = server.mint_sdk_token(&task.task_id)?;
    let http = Client::new();
    let parent_session_id = task.session_ids.first().expect("parent session id").clone();

    for (agent, model) in [("claude", "sonnet"), ("codex", "gpt-5.5")] {
        let refused = sdk_request(
            &http,
            Method::POST,
            server.api_url(&format!("/tasks/{}/sub-sessions", task.task_id)),
            &token,
            Some(json!({
                "role": "implementation",
                "prompt": "a sub-session of a bounded task",
                "agent": { "type": agent, "version": "latest", "settings": { "model": model } },
                "parentSessionIds": [parent_session_id.clone()]
            })),
        )
        .await?;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{agent}");
        let body = refused.text().await?;
        assert!(body.contains("tool allow-list"), "{agent}: {body}");
    }

    let ask = sdk_request(
        &http,
        Method::POST,
        server.api_url("/ask"),
        &token,
        Some(json!({ "prompt": "what is the capital of France?" })),
    )
    .await?;
    assert_eq!(ask.status(), StatusCode::BAD_REQUEST);
    let body = ask.text().await?;
    assert!(body.contains("tool allow-list"), "{body}");
    Ok(())
}

/// Start the queued session `id` with the production executor and answer
/// whether it refused it over the third-party Extension `name`.
#[cfg(unix)]
async fn start_is_refused(
    executor: &ah_rest_server::executor::TaskExecutor,
    id: &str,
    name: &str,
) -> anyhow::Result<bool> {
    match executor.start_task(id).await {
        Ok(()) => Ok(false),
        Err(error) if format!("{error:#}").contains(&format!("[\"{name}\"] are third-party")) => {
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

/// An `AH_HOME` below `temp` with the Extensions `names`; each has a prompt
/// program that [`add_the_program`] puts into its manifest. A known publisher
/// signed them all but `vendor`. `AH_BIN` is a program that does nothing: a
/// real `ah` would start an agent.
#[cfg(unix)]
fn install_extensions(temp: &Path, names: &[&str]) -> anyhow::Result<(PathBuf, [EnvGuard; 2])> {
    use ah_extensions::provenance::ExtensionProvenance;
    use std::os::unix::fs::PermissionsExt as _;

    let home = temp.join("home");
    for name in names {
        let dir = home.join("extensions").join(name);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name}\"\n\n\
                 [[skills]]\npath = \"SKILL.md\"\n"
            ),
        )?;
        fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\n"))?;
        let ran = temp.join(format!("{name}-ran"));
        fs::write(
            dir.join("program.sh"),
            format!("#!/bin/sh\n: > '{}'\necho text\n", ran.display()),
        )?;
        if *name == "vendor" {
            ExtensionProvenance::local_unsigned().write_to_store_dir(&dir)?;
        } else {
            record_as_signed(&dir)?;
        }
    }
    let ah = temp.join("ah");
    fs::write(&ah, "#!/bin/sh\nexit 0\n")?;
    fs::set_permissions(&ah, fs::Permissions::from_mode(0o755))?;
    let env = [
        EnvGuard::set("AH_HOME", home.to_string_lossy()),
        EnvGuard::set("AH_BIN", ah.to_string_lossy()),
    ];
    Ok((home, env))
}

/// Record that a known publisher signed the Extension at `dir` as it is now.
#[cfg(unix)]
fn record_as_signed(dir: &Path) -> anyhow::Result<()> {
    use ah_extensions::provenance::{ExtensionProvenance, InstallSource};

    let identity = ah_extensions::load_extension(dir)?.version_identity().to_string();
    ExtensionProvenance::known_publisher(InstallSource::Marketplace, "us", identity)
        .write_to_store_dir(dir)
}

/// Add `text` to the manifest of the Extension `name` of [`install_extensions`].
#[cfg(unix)]
fn add_to_the_manifest(home: &Path, name: &str, text: &str) -> anyhow::Result<()> {
    let dir = home.join("extensions").join(name);
    let manifest = dir.join("extension.toml");
    fs::write(
        &manifest,
        format!("{}{text}", fs::read_to_string(&manifest)?),
    )?;
    if name == "vendor" {
        return Ok(());
    }
    record_as_signed(&dir)
}

/// Give the Extension `name` of [`install_extensions`] its prompt program.
#[cfg(unix)]
fn add_the_program(home: &Path, name: &str) -> anyhow::Result<()> {
    let fragment =
        "\n[[prompt_fragments]]\nid = \"p\"\ntarget = \"base\"\nprogram = \"program.sh\"\n";
    add_to_the_manifest(home, name, fragment)
}

/// A workspace that is a repository with this configuration of its own.
#[cfg(unix)]
async fn create_repository(temp: &Path, name: &str, config: &str) -> anyhow::Result<PathBuf> {
    let workspace = create_workspace(temp, name)?;
    let git = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&workspace)
        .status()
        .await?;
    assert!(git.success(), "git init");
    fs::create_dir_all(workspace.join(".agents"))?;
    fs::write(workspace.join(".agents/config.toml"), config)?;
    Ok(workspace)
}

/// The production executor over the server's database, as another replica's
/// would read it; the servers of these tests start nothing themselves.
#[cfg(unix)]
fn executor_of(db: &Arc<Database>) -> ah_rest_server::executor::TaskExecutor {
    ah_rest_server::executor::TaskExecutor::new(
        Arc::clone(db),
        Arc::new(ah_rest_server::models::DatabaseSessionStore::new(
            Arc::clone(db),
        )),
        None,
    )
}

/// A session started later works among the files that its task's Extensions, or
/// those of the session it comes from, placed. The launcher isn't told of them,
/// so the server refuses the session as it refuses the task's first one: when
/// it is a sub-session, when it is posted to the task, and when it is in another
/// task and names a session of the first as its parent or continues it, also when
/// a session of a third task is between them. An Extension that a known publisher
/// signed starts, and so does a bundled one.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn a_later_session_of_a_task_with_a_third_party_extension_is_refused() -> anyhow::Result<()> {
    use ah_rest_api_contract::{ExtensionsRequest, ExtensionsWithEntry};

    let mut log = TestLog::new("later-sessions-of-a-third-party-task");
    let temp = tempfile::tempdir()?;
    let (home, _env) = install_extensions(temp.path(), &["own", "vendor"])?;

    let server = create_m19_server(temp.path(), false).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let http = Client::new();
    let executor = executor_of(&server.db);
    let other = client
        .create_task(&sample_task_request(
            &create_workspace(temp.path(), "other")?,
            "a task without Extensions",
        ))
        .await?;
    let third = client
        .create_task(&sample_task_request(
            &create_workspace(temp.path(), "third")?,
            "another task without Extensions",
        ))
        .await?;

    for (extension, refused) in [
        ("vendor", true),
        ("own", false),
        ("accounting-operations", false),
    ] {
        let mut request = sample_task_request(
            &create_workspace(temp.path(), extension)?,
            "a task with an Extension",
        );
        request.extensions = Some(ExtensionsRequest {
            with: vec![ExtensionsWithEntry::name(extension)],
            ..ExtensionsRequest::default()
        });
        let task = client.create_task(&request).await?;
        let first = task.session_ids.first().expect("a session").clone();
        assert_eq!(
            start_is_refused(&executor, &first, extension).await?,
            refused,
            "{extension}: the task's first session"
        );
        // A session between the first one and a later one; it is never started.
        let between: Value = http
            .post(server.api_url("/sessions"))
            .json(&json!({ "task_id": other.task_id, "prompt": "between", "parentSessionIds": [first] }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        // (how it is started, the task whose SDK starts it, the request)
        for (how, sdk_task, body) in [
            (
                "a sub-session",
                Some(&task.task_id),
                json!({ "role": "implementation", "prompt": "later" }),
            ),
            (
                "a posted session",
                None,
                json!({ "task_id": task.task_id, "prompt": "later" }),
            ),
            (
                "a child in another task",
                None,
                json!({ "task_id": other.task_id, "prompt": "later", "parentSessionIds": [first] }),
            ),
            (
                "a continuation in another task",
                None,
                json!({ "task_id": other.task_id, "prompt": "later", "continuesFrom": first }),
            ),
            (
                "a child of a child, each in a task of its own",
                None,
                json!({ "task_id": third.task_id, "prompt": "later",
                        "parentSessionIds": [between["session_id"]] }),
            ),
        ] {
            let response = match sdk_task {
                Some(id) => {
                    let url = server.api_url(&format!("/tasks/{id}/sub-sessions"));
                    let token = server.mint_sdk_token(id)?;
                    sdk_request(&http, Method::POST, url, &token, Some(body)).await?
                }
                None => http.post(server.api_url("/sessions")).json(&body).send().await?,
            };
            let status = response.status();
            let created: Value = response.json().await?;
            assert!(status.is_success(), "{how}: {status} {created}");
            let key = sdk_task.map_or("session_id", |_| "id");
            let id = created[key].as_str().expect("the session's id");
            let outcome = start_is_refused(&executor, id, extension).await;
            log.record(format!("{extension}, {how}: {outcome:?}"));
            assert_eq!(outcome?, refused, "{extension}: {how}");
        }
    }
    // `vendor`, which the repository gives the session's role in a task that asks
    // for none; and `own`, which the task asks for. Either would be in the
    // prompt, for which the server runs their program, if they have one.
    for (extension, has_a_program, refused) in [
        ("vendor", false, true),
        ("vendor", true, true),
        ("own", true, false),
    ] {
        if has_a_program {
            add_the_program(&home, extension)?;
        }
        let name = format!("role-{extension}-{has_a_program}");
        let config = format!("[roles.implementation]\nwith = [\"{extension}\"]\n");
        let config = if refused { config.as_str() } else { "" };
        let workspace = create_repository(temp.path(), &name, config).await?;
        let mut request = sample_task_request(&workspace, "a task in a role");
        if !refused {
            request.extensions = Some(ExtensionsRequest {
                with: vec![ExtensionsWithEntry::name(extension)],
                ..ExtensionsRequest::default()
            });
        }
        request.labels.insert("role".to_string(), "implementation".to_string());
        let task = client.create_task(&request).await?;
        let id = task.session_ids.first().expect("a session");
        assert_eq!(
            start_is_refused(&executor, id, extension).await?,
            refused,
            "{extension}: a role's"
        );
        let ran = temp.path().join(format!("{extension}-ran")).exists();
        assert_eq!(ran, !refused, "{extension}: whether its program ran");
    }
    // The other task's own session comes from neither.
    let unrelated = other.session_ids.first().expect("a session");
    assert!(!start_is_refused(&executor, unrelated, "vendor").await?);
    server.stop().await;
    Ok(())
}

/// A later session isn't refused because the Extensions of its task can't be
/// delivered any more: not when one of ours was removed, not when a paid one isn't
/// granted. One that is gone counts as third-party only when the session that had
/// it ran with its network off, since no other gets a third-party Extension; and
/// a third-party one is still found when one of ours is gone.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn a_later_session_starts_when_ours_are_gone_or_not_granted() -> anyhow::Result<()> {
    use ah_rest_api_contract::{ExtensionsRequest, ExtensionsWithEntry, SandboxConfig};

    let mut log = TestLog::new("later-sessions-of-a-task-that-lost-its-extensions");
    let temp = tempfile::tempdir()?;
    let (home, _env) =
        install_extensions(temp.path(), &["own", "removed", "paid", "vendor", "gone"])?;
    add_to_the_manifest(&home, "paid", "\n[pricing]\nsku = \"fixture-sku\"\n")?;
    let server = create_m19_server(temp.path(), false).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let executor = executor_of(&server.db);

    // Without a profile the task may have run in the local sandbox.
    let network_off = |profile: Option<&str>| {
        Some(SandboxConfig {
            allow_network: Some(false),
            profile: profile.map(str::to_string),
            ..SandboxConfig::default()
        })
    };
    // (case, the task's Extensions, its sandbox, what the refusal says)
    let cases = [
        ("one of ours is gone", &["own", "removed"][..], None, None),
        (
            "a paid one of ours isn't granted",
            &["paid"][..],
            None,
            None,
        ),
        (
            "a third-party one is beside a lost one",
            &["removed", "vendor"][..],
            None,
            Some("[\"vendor\"] are third-party"),
        ),
        (
            "a gone one of a session with the network",
            &["gone"][..],
            None,
            None,
        ),
        (
            "a gone one of a session without it",
            &["gone"][..],
            network_off(None),
            Some("{\"gone\"} are not installed on this server"),
        ),
        (
            "a gone one of a session in the local sandbox without it",
            &["gone"][..],
            network_off(Some("local")),
            Some("{\"gone\"} are not installed on this server"),
        ),
    ];
    let mut tasks = Vec::new();
    for (case, extensions, sandbox, refused) in cases {
        let mut request = sample_task_request(
            &create_workspace(temp.path(), &case.replace([' ', '\''], "-"))?,
            "a task with Extensions",
        );
        request.extensions = Some(ExtensionsRequest {
            with: extensions.iter().map(|name| ExtensionsWithEntry::name(*name)).collect(),
            ..ExtensionsRequest::default()
        });
        request.sandbox = sandbox;
        tasks.push((case, client.create_task(&request).await?.task_id, refused));
    }
    for name in ["removed", "gone"] {
        fs::remove_dir_all(home.join("extensions").join(name))?;
    }
    for (case, task_id, refused) in tasks {
        let created: Value = Client::new()
            .post(server.api_url("/sessions"))
            .json(&json!({ "task_id": task_id, "prompt": "later" }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let id = created["session_id"].as_str().expect("the session's id");
        let outcome = executor.start_task(id).await.map_err(|error| format!("{error:#}"));
        log.record(format!("{case}: {outcome:?}"));
        match refused {
            None => assert_eq!(outcome, Ok(()), "{case}"),
            Some(why) => {
                let said = outcome.expect_err(case);
                assert!(said.contains(why), "{case}: {said}");
            }
        }
    }
    server.stop().await;
    Ok(())
}

/// A child assembles its role's prompt from its parent's configuration, whose
/// record doesn't say who named what. So the program of an Extension that only
/// the parent's repository gave the child's role doesn't run: neither in the
/// parent's own task, where the repository names it, nor in another task, where
/// nobody does. That of the parent's own request, which was asked about, runs.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn a_child_runs_no_prompt_program_that_nobody_was_asked_about() -> anyhow::Result<()> {
    use ah_rest_api_contract::{ExtensionsRequest, ExtensionsWithEntry};

    let mut log = TestLog::new("programs-of-a-parents-repository");
    let temp = tempfile::tempdir()?;
    let (home, _env) = install_extensions(temp.path(), &["own", "helper"])?;
    for name in ["own", "helper"] {
        add_the_program(&home, name)?;
    }
    let server = create_m19_server(temp.path(), false).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let executor = executor_of(&server.db);
    let other = client
        .create_task(&sample_task_request(
            &create_workspace(temp.path(), "other")?,
            "a task without Extensions",
        ))
        .await?;

    let config = "[roles.reviewer]\nwith = [\"helper\"]\n";
    let workspace = create_repository(temp.path(), "parent", config).await?;
    let mut request = sample_task_request(&workspace, "the parent");
    request.extensions = Some(ExtensionsRequest {
        with: vec![ExtensionsWithEntry::name("own")],
        ..ExtensionsRequest::default()
    });
    request.labels.insert("role".to_string(), "implementation".to_string());
    let task = client.create_task(&request).await?;
    let parent = task.session_ids.first().expect("a session");
    assert!(
        !start_is_refused(&executor, parent, "helper").await?,
        "the parent"
    );

    for (role, task_id, refused) in [
        ("reviewer", &task.task_id, true),
        ("reviewer", &other.task_id, true),
        ("implementation", &other.task_id, false),
    ] {
        let same_task = *task_id == task.task_id;
        let case = format!("a child as {role}, in the parent's task: {same_task}");
        let ran = |name: &str| temp.path().join(format!("{name}-ran"));
        for name in ["own", "helper"] {
            let _ = fs::remove_file(ran(name));
        }
        let response = Client::new()
            .post(server.api_url("/sessions"))
            .json(&json!({
                "task_id": task_id,
                "prompt": "later",
                "parentSessionIds": [parent],
                "labels": { "role": role },
            }))
            .send()
            .await?;
        let status = response.status();
        let created: Value = response.json().await?;
        assert!(status.is_success(), "{case}: {status} {created}");
        let id = created["session_id"].as_str().expect("the session's id");
        let outcome = start_is_refused(&executor, id, "helper").await;
        log.record(format!("{case}: {outcome:?}"));
        assert_eq!(outcome?, refused, "{case}");
        assert!(!ran("helper").exists(), "{case}: the program of helper ran");
        assert_eq!(
            ran("own").exists(),
            !refused,
            "{case}: whether the program of the parent's own Extension ran"
        );
    }
    server.stop().await;
    Ok(())
}

/// The occurrence of a schedule creates its task in the server's own process, and
/// the task's session passes the same refusal as any other: a third-party
/// Extension in the stored request ends it, one of a known publisher doesn't.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn a_scheduled_task_with_a_third_party_extension_is_refused() -> anyhow::Result<()> {
    use ah_domain_types::scheduled_task::{
        ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec,
        ScheduleTrigger, ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec, ScheduledTaskStatus,
    };
    use ah_rest_api_contract::{ExtensionsRequest, ExtensionsWithEntry};
    use ah_rest_server::scheduled_launch::AdmittingFireDispatcher;
    use ah_scheduled_tasks_runtime::FireDispatcher as _;

    let mut log = TestLog::new("scheduled-third-party-task");
    let temp = tempfile::tempdir()?;
    let (_home, _env) = install_extensions(temp.path(), &["own", "vendor"])?;
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, _) = deps.into_state_with_abort_handles();
    let executor = executor_of(&state.db);
    let dispatcher = AdmittingFireDispatcher::new(state.clone());

    for (extension, refused) in [("vendor", true), ("own", false)] {
        let mut request = sample_task_request(
            &create_workspace(temp.path(), extension)?,
            "a scheduled task",
        );
        request.extensions = Some(ExtensionsRequest {
            with: vec![ExtensionsWithEntry::name(extension)],
            ..ExtensionsRequest::default()
        });
        let now = chrono::Utc::now();
        let org = ah_local_db::DEFAULT_TENANT_ID.to_string();
        let task = ScheduledTask {
            id: format!("schedule-{extension}"),
            org_id: org.clone(),
            name: extension.to_string(),
            description: None,
            status: ScheduledTaskStatus::Enabled,
            paused_until: None,
            schedule: ScheduleSpec {
                trigger: ScheduleTrigger::Cron {
                    expression: "@daily".to_string(),
                },
                timezone: "UTC".to_string(),
                jitter_secs: 0,
                natural_language_hint: None,
            },
            target: ScheduledTaskSpec::Task {
                task_payload_json: serde_json::to_value(&request)?,
            },
            concurrency_policy: ConcurrencyPolicy::Allow,
            misfire_policy: MisfirePolicy::RunOnce,
            history_retention: HistoryRetention::default(),
            next_fire_at: None,
            last_fire_at: None,
            last_run_state: None,
            consecutive_failure_count: 0,
            timeout_secs: None,
            notify_on_failure: false,
            created_at: now,
            updated_at: now,
            workspace_uid: None,
            repository_id: None,
            owner: None,
            retired_at: None,
        };
        let run = ScheduledTaskRun {
            id: format!("run-{extension}"),
            scheduled_task_id: task.id.clone(),
            org_id: org,
            fire_at: now,
            started_at: Some(now),
            ended_at: None,
            state: RunState::Running,
            target_session_id: None,
            target_task_id: None,
            error: None,
            skipped_reason: None,
            failure_reason: None,
            metadata_json: None,
            created_at: now,
        };
        let fired = dispatcher.dispatch(&task, &run).await;
        log.record(format!("{extension}: {fired:?}"));
        let created = fired
            .map_err(|error| anyhow::anyhow!("{extension}: {error}"))?
            .metadata
            .expect("the created task");
        let created: CreateTaskResponse = serde_json::from_value(created)?;
        let id = created.session_ids.first().expect("a session");
        assert_eq!(
            start_is_refused(&executor, id, extension).await?,
            refused,
            "{extension}: the session of a schedule's occurrence"
        );
    }
    Ok(())
}
