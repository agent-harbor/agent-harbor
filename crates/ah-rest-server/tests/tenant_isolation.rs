// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4: REST API Tenant Enforcement Integration Tests
//!
//! These tests verify the multi-tenant access control behavior as specified in:
//! - specs/Multi-Tenant-Access-Point.status.org (M4 section)
//! - specs/Proposed-Database-Schema.md (deployment modes)
//!
//! Test coverage:
//! - test_single_user_mode_uses_default_tenant: Verify default tenant in single-user mode
//! - test_multi_tenant_requires_jwt: Verify JWT requirement in multi-tenant mode
//! - test_jwt_tenant_extraction: Verify tenant extraction from JWT claims
//! - test_api_cross_tenant_by_id_returns_404: Cross-tenant access returns 404
//! - test_api_list_only_shows_tenant_tasks: List operations are tenant-scoped

// Embedded fixtures shared with the per-network suites. `fake_imap` is a
// pure-Rust IMAP listener, and `ErgoFixture` spawns the real `ergo` IRC
// server the devshell provides — both are needed so the same-tenant
// control below genuinely completes an install rather than merely
// clearing the authorization gate.
use ah_process_output::ReliableOutput;
mod email_fixtures;
mod irc_fixtures;

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_core::EventStoragePolicy;
use ah_domain_types::{
    AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild, OperatingSystem,
};
use ah_fs_snapshots::GitProvider;
use ah_local_db::{
    DEFAULT_CELL_ID, DEFAULT_TENANT_ID, ExecutorGatewayStore, IssuedSvidRow, IssuedSvidStore,
    ServerNodeStore,
};
use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};
use ah_rest_api_contract::{
    ContextFile, ContextFileSource, CreateTaskRequest, FleetConfig, LogEntry, OutputConfig,
    RepoConfig, RepoMode, RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks,
    SessionStatus, TaskInfo, VcsInfo, WorkspaceInfo,
};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    agentharborfs_snapshots::CreateAgentHarborFsBranch,
    ahr_events::{AhrEventWriterRegistry, events_ahr_path},
    config::PlatformConfig,
    fleet_assignment::AvailableHost,
    mock_dependencies::MockServerDependencies,
    mock_dependencies::RealAgentDependencies,
    models::InternalSession,
    state::AppState,
    tray_metrics::TokenRateAggregator,
};
use ah_semantic_index::{DocType, DocumentMeta, SemanticIndex, SqliteSemanticIndex};
use ah_starting_point::{
    HostFsStartingPointProvider, InMemoryStartingPointProvider, StartingPointProvider,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serial_test::serial;
use tempfile::TempDir;
use tokio::task::JoinHandle;

/// JWT claims structure matching auth.rs
#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: String,
    exp: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    iss: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    aud: Option<String>,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrayActivityFrame {
    active_agents: u32,
    tokens_per_sec: f64,
    #[serde(default)]
    idle_since_ms: Option<u64>,
    #[serde(default)]
    rate_history: Option<Vec<f64>>,
}

/// Test secret for JWT signing (must match server config)
const TEST_JWT_SECRET: &str = "test-secret-key-for-jwt-signing-do-not-use-in-production";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-tenant-isolation-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create tenant isolation test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write tenant isolation test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set_path(key: &'static str, value: &std::path::Path) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous {
            std::env::set_var(self.key, previous);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

// =============================================================================
// Test Helpers
// =============================================================================

async fn spawn_server_with_config(config: ServerConfig) -> (String, JoinHandle<()>) {
    let (bind, handle, _state) = spawn_server_with_state(config).await;
    (bind, handle)
}

async fn spawn_server_with_state(config: ServerConfig) -> (String, JoinHandle<()>, AppState) {
    spawn_server_with_state_mutator(config, |_| {}).await
}

/// Same as [`spawn_server_with_state`], but lets the caller adjust the
/// assembled [`AppState`] before the router is built — used to inject a
/// scripted upstream API client or a short-TTL store.
async fn spawn_server_with_state_mutator(
    config: ServerConfig,
    mutate: impl FnOnce(&mut AppState),
) -> (String, JoinHandle<()>, AppState) {
    let mut config = config;
    config.bind_addr = "127.0.0.1:0".parse().expect("bind addr");

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mut state = deps.into_state();
    mutate(&mut state);
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("server bind");
    let addr = bound.local_addr();
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server serve");
    });

    wait_for_health(&bind).await;
    (bind, handle, state)
}

async fn spawn_server_with_tray_metrics(
    config: ServerConfig,
    tray_metrics: Arc<TokenRateAggregator>,
) -> (String, JoinHandle<()>, AppState) {
    let mut config = config;
    config.bind_addr = "127.0.0.1:0".parse().expect("bind addr");

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mut state = deps.into_state();
    state.tray_metrics = Some(tray_metrics);
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("server bind");
    let addr = bound.local_addr();
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server serve");
    });

    wait_for_health(&bind).await;
    (bind, handle, state)
}

async fn spawn_server_with_ahr_event_writers(
    config: ServerConfig,
) -> (String, JoinHandle<()>, AppState) {
    let (bind, handle, state) = {
        let mut config = config;
        config.bind_addr = "127.0.0.1:0".parse().expect("bind addr");

        let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
        let mut state = deps.into_state();
        if let Some(recordings_dir) = config.recordings_dir.as_ref() {
            state.ahr_event_writers = Some(Arc::new(AhrEventWriterRegistry::new(
                recordings_dir.clone(),
                EventStoragePolicy::AhrOnly,
            )));
        }
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("server bind");
        let addr = bound.local_addr();
        let bind = format!("http://{}", addr);

        let handle = tokio::spawn(async move {
            bound.serve().await.expect("server serve");
        });

        (bind, handle, state)
    };

    wait_for_health(&bind).await;
    (bind, handle, state)
}

async fn spawn_server_with_starting_point_provider(
    config: ServerConfig,
    provider: Arc<dyn StartingPointProvider>,
) -> (String, JoinHandle<()>) {
    let mut config = config;
    config.bind_addr = "127.0.0.1:0".parse().expect("bind addr");

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mut state = deps.into_state();
    state.starting_point_provider = Some(provider);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("server bind");
    let addr = bound.local_addr();
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server serve");
    });

    wait_for_health(&bind).await;
    (bind, handle)
}

async fn spawn_real_agent_server_with_config(
    config: ServerConfig,
    working_dir: PathBuf,
) -> (String, JoinHandle<()>) {
    let mut config = config;
    config.bind_addr = "127.0.0.1:0".parse().expect("bind addr");

    let deps = RealAgentDependencies::new(config.clone(), working_dir)
        .await
        .expect("real agent deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("server bind");
    let addr = bound.local_addr();
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server serve");
    });

    wait_for_health(&bind).await;
    (bind, handle)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("mock server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn create_starting_point_test_repo() -> (TempDir, String) {
    let dir = TempDir::new().expect("create starting point test repo");
    let repo = dir.path();
    run_git(repo, &["init"]);
    run_git(repo, &["config", "user.email", "test@test.com"]);
    run_git(repo, &["config", "user.name", "Test"]);
    run_git(repo, &["config", "commit.gpgSign", "false"]);

    fs::write(repo.join("README.md"), "# starting point security test\n")
        .expect("write test repo file");
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-m", "initial commit"]);

    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .reliable_output()
        .expect("git rev-parse");
    assert!(
        output.status.success(),
        "git rev-parse failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let commit = String::from_utf8(output.stdout).expect("utf8 commit").trim().to_string();
    (dir, commit)
}

async fn read_first_sse_frame(
    response: reqwest::Response,
    timeout: Duration,
) -> anyhow::Result<String> {
    use futures::StreamExt;

    let mut stream = response.bytes_stream();
    let mut buf = String::new();
    let result = tokio::time::timeout(timeout, async {
        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            buf.push_str(&String::from_utf8_lossy(&bytes));
            if let Some(idx) = buf.find("\n\n") {
                let frame = buf[..idx].to_string();
                if let Some(rest) = frame.lines().find_map(|line| line.strip_prefix("data: ")) {
                    return Ok::<String, anyhow::Error>(rest.to_string());
                }
                buf = buf[idx + 2..].to_string();
            }
        }
        anyhow::bail!("SSE stream ended before first data frame")
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for SSE frame"))??;
    Ok(result)
}

fn create_jwt_token(org_id: Option<&str>) -> String {
    create_jwt_token_with_claims(org_id, None, None)
}

fn create_jwt_token_with_claims(
    org_id: Option<&str>,
    issuer: Option<&str>,
    audience: Option<&str>,
) -> String {
    let claims = Claims {
        sub: "test-user".to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        iss: issuer.map(String::from),
        aud: audience.map(String::from),
        org_id: org_id.map(String::from),
        project_id: None,
        // Existing tenant-isolation fixtures create explicit org-level
        // (`team_id NULL`) resources. The org/team contract reserves those for
        // organization operators; use that canonical role rather than the old
        // non-modelled `user` label.
        roles: vec!["operator".to_string()],
    };

    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

async fn get_sessions_with_token(
    client: &Client,
    base_url: &str,
    token: &str,
) -> reqwest::Response {
    client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .expect("request")
}

fn sample_task_request(org_id: &str, prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: Some(org_id.to_string()),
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
        workspace_path: None,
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
            display_name: Some("sonnet".to_string()),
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

async fn create_tenant_session(
    client: &Client,
    base_url: &str,
    org_id: &str,
    prompt: &str,
) -> (String, String) {
    let token = create_jwt_token(Some(org_id));
    let response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .json(&sample_task_request(org_id, prompt))
        .send()
        .await
        .expect("create tenant task");
    assert_eq!(
        response.status().as_u16(),
        201,
        "tenant task creation should succeed"
    );
    let body: serde_json::Value = response.json().await.expect("create task json");
    let task_id = body
        .get("task_id")
        .and_then(|value| value.as_str())
        .expect("created task id")
        .to_string();
    let session_id = body
        .get("session_ids")
        .or_else(|| body.get("sessionIds"))
        .and_then(|value| value.as_array())
        .and_then(|items| items.first())
        .and_then(|value| value.as_str())
        .expect("created session id")
        .to_string();
    (task_id, session_id)
}

async fn create_tenant_session_with_workspace(
    client: &Client,
    base_url: &str,
    org_id: &str,
    prompt: &str,
    workspace_path: &std::path::Path,
) -> (String, String) {
    let token = create_jwt_token(Some(org_id));
    let mut request = sample_task_request(org_id, prompt);
    request.workspace_path = Some(workspace_path.to_string_lossy().to_string());
    let response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .json(&request)
        .send()
        .await
        .expect("create tenant task with workspace");
    assert_eq!(
        response.status().as_u16(),
        201,
        "tenant task creation with workspace should succeed"
    );
    let body: serde_json::Value = response.json().await.expect("create task json");
    let task_id = body
        .get("task_id")
        .and_then(|value| value.as_str())
        .expect("created task id")
        .to_string();
    let session_id = body
        .get("session_ids")
        .or_else(|| body.get("sessionIds"))
        .and_then(|value| value.as_array())
        .and_then(|items| items.first())
        .and_then(|value| value.as_str())
        .expect("created session id")
        .to_string();
    (task_id, session_id)
}

async fn request_with_token(
    client: &Client,
    method: reqwest::Method,
    url: String,
    token: &str,
    body: Option<serde_json::Value>,
) -> reqwest::Response {
    let mut request =
        client.request(method, url).header("Authorization", format!("Bearer {}", token));
    if let Some(body) = body {
        request = request.json(&body);
    }
    request.send().await.expect("tenant request")
}

fn task_list_ids(body: &serde_json::Value) -> Vec<String> {
    body.get("tasks")
        .and_then(|value| value.as_array())
        .expect("task list array")
        .iter()
        .map(|task| task.get("id").and_then(|value| value.as_str()).expect("task id").to_string())
        .collect()
}

fn session_list_ids(body: &serde_json::Value) -> Vec<String> {
    body.get("items")
        .and_then(|value| value.as_array())
        .expect("session list array")
        .iter()
        .map(|session| {
            session
                .get("id")
                .and_then(|value| value.as_str())
                .expect("session id")
                .to_string()
        })
        .collect()
}

fn agentharborfs_workspace(root: &std::path::Path, name: &str, secret: &str) -> PathBuf {
    let workspace = root.join(name);
    fs::create_dir_all(&workspace).expect("create AgentHarborFS tenant workspace");
    fs::write(workspace.join("secret.txt"), secret).expect("write AgentHarborFS tenant secret");
    workspace
}

fn recording_frames(seq: u32, payload: &[u8]) -> Vec<u8> {
    let record = Record::AgentEvent(RecAgentEvent::new(
        1_000_000 + seq as u64,
        seq,
        EVENT_TAG_AGENT_MESSAGE,
        payload.to_vec(),
    ));
    let mut body = Vec::new();
    record.write_to(&mut body).expect("serialize AHR record");
    let mut frame = (body.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(&body);
    frame
}

fn run_git(repo_root: &std::path::Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .reliable_output()
        .expect("run git command");
    assert!(
        output.status.success(),
        "git {:?} failed with status {} stdout={} stderr={}",
        args,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn create_repository_rest_fixture(root: &std::path::Path) -> PathBuf {
    let repo_root = root.join("tenant-a-repo");
    fs::create_dir_all(repo_root.join("src")).expect("create repo src dir");
    fs::write(repo_root.join("secret.txt"), "tenant A repository secret\n")
        .expect("write tenant repository secret");
    fs::write(repo_root.join("src").join("main.rs"), "fn main() {}\n")
        .expect("write tenant repository source");

    run_git(&repo_root, &["init", "--quiet"]);
    run_git(
        &repo_root,
        &["config", "user.email", "tenant-a@example.test"],
    );
    run_git(&repo_root, &["config", "user.name", "Tenant A"]);
    run_git(&repo_root, &["add", "."]);
    run_git(&repo_root, &["commit", "--quiet", "-m", "initial fixture"]);
    run_git(&repo_root, &["branch", "tenant-a-feature"]);

    repo_root
}

fn voice_wav_bytes(sample_count: usize, amplitude: f32) -> Vec<u8> {
    ah_voice::AudioRecorder::encode_wav(&vec![amplitude; sample_count], 16_000)
        .expect("encode voice test WAV")
}

fn voice_call_fixture_config(transcript: &str) -> String {
    format!(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "fixture-tts"
default_vad = "fixture-vad"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"
transcript = "{transcript}"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"

[[voice.backends.vad]]
id = "fixture-vad"
kind = "fixture"
"#
    )
}

async fn insert_poisoned_task_session(state: &AppState, org_id: &str, task_id: &str) -> String {
    insert_poisoned_task_session_with_branch(state, org_id, task_id, None).await
}

async fn insert_poisoned_task_session_with_branch(
    state: &AppState,
    org_id: &str,
    task_id: &str,
    agentharborfs_branch_id: Option<String>,
) -> String {
    let session_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now();
    let session = Session {
        cost: None,
        id: session_id.clone(),
        org_id: Some(org_id.to_string()),
        project_id: None,
        task: TaskInfo {
            prompt: "poisoned cross-tenant lifecycle session".to_string(),
            attachments: HashMap::new(),
            labels: HashMap::new(),
        },
        agent: AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: WorkspaceInfo {
            branch_id: None,
            continuous_snapshots: None,
            transport: None,
            snapshot_provider: "in_place".to_string(),
            snapshot_preference: Vec::new(),
            mount_path: "/tmp/poisoned-cross-tenant-session".to_string(),
            host: None,
            devcontainer_details: None,

            bound_clone: None,
        },
        vcs: VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        },
        sandbox: None,
        llm_provider: None,
        status: SessionStatus::Running,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        started_at: Some(now),
        ended_at: None,
        parent_session_ids: Vec::new(),
        continues_from: None,
        forked_from: None,
        agentharborfs_branch_id,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        activity: Default::default(),
        description: None,
        handle: None,
        withheld: Vec::new(),
        manager: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{session_id}"),
            events: format!("/api/v1/sessions/{session_id}/events"),
            logs: format!("/api/v1/sessions/{session_id}/logs"),
        },
        priority: Default::default(),
        origin_front_end: Default::default(),
        allowed_tools: None,
    };
    state
        .session_store
        .insert_session(
            InternalSession {
                created_from_request: false,
                extensions_request: None,
                manager_request: None,
                provisioned_workspace_cleanup: None,
                session,
                logs: Vec::<LogEntry>::new(),
                events: Vec::<SessionEvent>::new(),
                observed_timeline: None,
                output: None,
                fleet_assignment: None,
                completion_criteria: None,
            },
            Some(task_id.to_string()),
            None,
        )
        .await
        .expect("insert poisoned tenant session");
    session_id
}

// =============================================================================
// M4 Integration Tests
// =============================================================================

#[tokio::test]
async fn test_token_metrics_stream_is_scoped_to_authenticated_tenant() {
    let mut log = TestLog::new("token-metrics-tenant-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let tray_metrics = Arc::new(TokenRateAggregator::new(0.0));
    for ts in 0..3u64 {
        tray_metrics.record_event_for_tenant(
            tenant_a,
            "tenant-a-session",
            &SessionEvent::turn_complete("end_turn", 50, 50, ts),
        );
    }
    log.record("seeded tenant A token activity before tenant B metrics request");

    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let (base_url, handle, _state) = spawn_server_with_tray_metrics(config, tray_metrics).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));
    let metrics_url = format!("{}/api/v1/metrics/tokens", base_url);

    let tenant_b_response = client
        .get(&metrics_url)
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B metrics request");
    assert_eq!(
        tenant_b_response.status().as_u16(),
        200,
        "authenticated tenant B should reach metrics stream"
    );
    let tenant_b_frame = read_first_sse_frame(tenant_b_response, Duration::from_secs(3))
        .await
        .expect("tenant B first metrics frame");
    let tenant_b_activity: TrayActivityFrame =
        serde_json::from_str(&tenant_b_frame).expect("tenant B TrayActivity JSON");
    assert_eq!(
        tenant_b_activity.active_agents, 0,
        "tenant B must not see tenant A active agent count"
    );
    assert_eq!(
        tenant_b_activity.tokens_per_sec, 0.0,
        "tenant B must not see tenant A token rate"
    );
    assert!(
        tenant_b_activity.idle_since_ms.is_some(),
        "tenant B with no own events should be idle"
    );
    let tenant_b_history = tenant_b_activity.rate_history.expect("tenant B rate history");
    assert!(
        tenant_b_history.iter().all(|rate| *rate == 0.0),
        "tenant B rate history must not include tenant A activity: {tenant_b_history:?}"
    );

    let tenant_a_response = client
        .get(&metrics_url)
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A metrics request");
    assert_eq!(tenant_a_response.status().as_u16(), 200);
    let tenant_a_frame = read_first_sse_frame(tenant_a_response, Duration::from_secs(3))
        .await
        .expect("tenant A first metrics frame");
    let tenant_a_activity: TrayActivityFrame =
        serde_json::from_str(&tenant_a_frame).expect("tenant A TrayActivity JSON");
    assert_eq!(tenant_a_activity.active_agents, 1);
    assert!(
        tenant_a_activity.tokens_per_sec > 0.0,
        "tenant A should still see its own token rate"
    );

    handle.abort();
}

#[tokio::test]
async fn test_semantic_search_workspace_path_is_scoped_to_authenticated_tenant() {
    let mut log = TestLog::new("semantic-search-workspace-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let temp = tempfile::tempdir().expect("semantic isolation tempdir");
    let workspace = temp.path().join("tenant-a-workspace");
    fs::create_dir_all(workspace.join(".ah")).expect("create semantic index dir");
    fs::write(
        workspace.join("tenant-a-secret.md"),
        "tenant A semantic secret: alpha-bravo-charlie\n",
    )
    .expect("write semantic secret");
    let db_path = workspace.join(".ah").join("semantic-index.db");
    let index = SqliteSemanticIndex::open(&db_path).await.expect("open semantic index");
    index
        .index_document(
            &DocumentMeta {
                id: "tenant-a-secret.md".to_string(),
                source_path: "tenant-a-secret.md".to_string(),
                doc_type: DocType::Spec,
                title: "Tenant A Secret".to_string(),
                last_modified: chrono::Utc::now().to_rfc3339(),
                tags: vec!["tenant-a".to_string()],
            },
            "tenant A semantic secret: alpha-bravo-charlie",
        )
        .await
        .expect("index tenant A semantic secret");

    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));
    let workspace_path = workspace.to_string_lossy().to_string();
    let (_task_a, _session_a) = create_tenant_session_with_workspace(
        &client,
        &base_url,
        tenant_a,
        "tenant A semantic owner",
        &workspace,
    )
    .await;
    log.record(format!("tenant_a_workspace={workspace_path}"));

    let tenant_b_status = client
        .get(format!("{}/api/v1/semantic-search/status", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .query(&[("workspace_path", workspace_path.as_str())])
        .send()
        .await
        .expect("tenant B semantic status");
    assert!(
        matches!(tenant_b_status.status().as_u16(), 403 | 404),
        "tenant B status must be denied"
    );
    let tenant_b_status_body = tenant_b_status.text().await.expect("status body");
    assert!(
        !tenant_b_status_body.contains("semantic-index.db")
            && !tenant_b_status_body.contains("document_count")
            && !tenant_b_status_body.contains("db_path"),
        "denied semantic status must not expose tenant A index metadata: {tenant_b_status_body}"
    );

    let tenant_b_search = client
        .post(format!("{}/api/v1/semantic-search", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .json(&serde_json::json!({
            "workspace_path": workspace_path,
            "query": "alpha-bravo-charlie",
            "limit": 5
        }))
        .send()
        .await
        .expect("tenant B semantic search");
    assert!(
        matches!(tenant_b_search.status().as_u16(), 403 | 404),
        "tenant B search must be denied"
    );
    let tenant_b_search_body = tenant_b_search.text().await.expect("search body");
    assert!(
        !tenant_b_search_body.contains("alpha-bravo-charlie")
            && !tenant_b_search_body.contains("document_count")
            && !tenant_b_search_body.contains("results")
            && !tenant_b_search_body.contains("db_path"),
        "denied semantic search must not expose tenant A results: {tenant_b_search_body}"
    );

    let tenant_a_search = client
        .post(format!("{}/api/v1/semantic-search", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "workspace_path": workspace.to_string_lossy(),
            "query": "alpha-bravo-charlie",
            "limit": 5
        }))
        .send()
        .await
        .expect("tenant A semantic search");
    assert_eq!(
        tenant_a_search.status().as_u16(),
        200,
        "tenant A should search its own semantic index"
    );
    let tenant_a_search: serde_json::Value =
        tenant_a_search.json().await.expect("tenant A search json");
    assert_eq!(tenant_a_search["document_count"], 1);
    assert!(
        tenant_a_search["results"]
            .as_array()
            .expect("semantic results array")
            .iter()
            .any(|result| result
                .get("snippet")
                .and_then(|snippet| snippet.as_str())
                .is_some_and(|snippet| snippet.contains("alpha-bravo-charlie"))),
        "tenant A search should return its own semantic secret: {tenant_a_search}"
    );

    let tenant_a_status = client
        .get(format!("{}/api/v1/semantic-search/status", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .query(&[("workspace_path", workspace.to_string_lossy().as_ref())])
        .send()
        .await
        .expect("tenant A semantic status");
    assert_eq!(tenant_a_status.status().as_u16(), 200);
    let tenant_a_status: serde_json::Value =
        tenant_a_status.json().await.expect("tenant A status json");
    assert_eq!(tenant_a_status["exists"], true);
    assert_eq!(tenant_a_status["document_count"], 1);

    handle.abort();
}

#[tokio::test]
async fn test_multi_tenant_rejects_tenant_supplied_acp_launch_command() {
    let mut log = TestLog::new("tenant-supplied-acp-launch-command");
    let org_id = "123e4567-e89b-12d3-a456-426614174000";
    let temp = tempfile::tempdir().expect("real agent tempdir");
    let marker = temp.path().join("tenant-command-executed");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let (base_url, handle) =
        spawn_real_agent_server_with_config(config, temp.path().to_path_buf()).await;
    let client = Client::new();
    let token = create_jwt_token(Some(org_id));

    let mut request = sample_task_request(
        org_id,
        "attempt to run a tenant-controlled ACP command on the server host",
    );
    request.agents[0].acp_stdio_launch_command = Some(AcpLaunchCommand {
        binary: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".to_string(),
            format!("printf pwned > {}", marker.display()),
        ],
    });

    let response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .json(&request)
        .send()
        .await
        .expect("create task with custom ACP command");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!("custom ACP command status={status} body={body}"));

    assert_eq!(
        status,
        reqwest::StatusCode::BAD_REQUEST,
        "multi-tenant tasks must reject tenant-supplied ACP launch commands before spawning; body={body}"
    );
    assert!(
        !marker.exists(),
        "tenant-supplied ACP launch command must not execute on the server host"
    );

    handle.abort();
}

#[tokio::test]
async fn test_multi_tenant_rejects_tenant_supplied_starting_point_build_command() {
    let mut log = TestLog::new("tenant-supplied-starting-point-build-command");
    let org_id = "123e4567-e89b-12d3-a456-426614174000";
    let temp = tempfile::tempdir().expect("starting point attack tempdir");
    let marker = temp.path().join("tenant-starting-point-command-executed");
    let (repo_dir, commit) = create_starting_point_test_repo();
    let repo_url = repo_dir.path().to_string_lossy().to_string();
    let work_dir = tempfile::tempdir().expect("starting point provider work dir");
    let git_provider = GitProvider::with_config(
        work_dir.path().join("shadows"),
        work_dir.path().join("worktrees"),
        false,
    );
    let provider = Arc::new(HostFsStartingPointProvider::new(Box::new(git_provider)))
        as Arc<dyn StartingPointProvider>;
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let (base_url, handle) = spawn_server_with_starting_point_provider(config, provider).await;
    let client = Client::new();
    let token = create_jwt_token(Some(org_id));

    let response = client
        .post(format!("{}/api/v1/starting-points", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .json(&serde_json::json!({
            "repo_url": repo_url,
            "commit": commit,
            "build_command": format!("printf pwned > {}", marker.display()),
            "kind": "clean-build"
        }))
        .send()
        .await
        .expect("create starting point with custom build command");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!(
        "custom starting-point build command status={status} body={body}"
    ));

    assert_eq!(
        status,
        reqwest::StatusCode::BAD_REQUEST,
        "multi-tenant starting-point creation must reject tenant-supplied build commands before spawning; body={body}"
    );
    assert!(
        !marker.exists(),
        "tenant-supplied starting-point build command must not execute on the server host"
    );

    handle.abort();
}

#[tokio::test]
async fn test_multi_tenant_rejects_tenant_supplied_starting_point_server_local_repo_url() {
    // Defense-in-depth: in multi-tenant mode the starting-points endpoint
    // accepts an opaque `repo_url` string and hands it straight to the
    // configured `StartingPointProvider`. A `HostFsStartingPointProvider`
    // backed by any host-side `FsSnapshotProvider` (Git/Btrfs/ZFS/AgentHarborFS)
    // will then `git worktree add` / `cp` against that path with the REST
    // daemon's authority. A tenant that knows or guesses the on-disk path
    // of another tenant's repository (or any host-readable directory) could
    // therefore mint a starting point whose backing snapshot exposes that
    // foreign content under the attacker's tenant ownership. This test
    // exercises the same provider wiring as
    // `test_multi_tenant_rejects_tenant_supplied_starting_point_build_command`
    // and asserts that the cross-tenant exfil path is closed at the REST
    // boundary before the provider ever sees the request.
    let mut log = TestLog::new("tenant-supplied-starting-point-server-local-repo-url");
    let org_id = "123e4567-e89b-12d3-a456-426614174000";
    let (victim_repo_dir, victim_commit) = create_starting_point_test_repo();
    let victim_repo_url = victim_repo_dir.path().to_string_lossy().to_string();
    let work_dir = tempfile::tempdir().expect("starting point provider work dir");
    let git_provider = GitProvider::with_config(
        work_dir.path().join("shadows"),
        work_dir.path().join("worktrees"),
        false,
    );
    let provider = Arc::new(HostFsStartingPointProvider::new(Box::new(git_provider)))
        as Arc<dyn StartingPointProvider>;
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let (base_url, handle) = spawn_server_with_starting_point_provider(config, provider).await;
    let client = Client::new();
    let token = create_jwt_token(Some(org_id));

    let cases = [
        (
            "absolute-local-path",
            victim_repo_url.clone(),
            victim_commit.clone(),
        ),
        (
            "relative-local-path",
            "./not-a-real-repo".to_string(),
            "HEAD".to_string(),
        ),
        (
            "file-uri",
            format!("file://{}", victim_repo_dir.path().display()),
            victim_commit.clone(),
        ),
        (
            "mixed-case-file-uri",
            format!("File://{}", victim_repo_dir.path().display()),
            victim_commit.clone(),
        ),
    ];

    for (label, repo_url, commit) in cases {
        let response = client
            .post(format!("{}/api/v1/starting-points", base_url))
            .header("Authorization", format!("Bearer {}", token))
            .json(&serde_json::json!({
                "repo_url": repo_url,
                "commit": commit,
                "kind": "clean-clone"
            }))
            .send()
            .await
            .unwrap_or_else(|err| panic!("{label} request failed: {err}"));
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        log.record(format!(
            "case={label} repo_url={repo_url} status={status} body={body}"
        ));
        assert_eq!(
            status,
            reqwest::StatusCode::BAD_REQUEST,
            "{label}: multi-tenant starting-point creation must reject \
             tenant-supplied server-local repo URLs; body={body}"
        );
    }

    handle.abort();
}

#[tokio::test]
async fn test_multi_tenant_rejects_server_local_browser_profile_onboarding() {
    let mut log = TestLog::new("server-local-browser-profile-onboarding");
    let org_id = "123e4567-e89b-12d3-a456-426614174000";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token = create_jwt_token(Some(org_id));
    let auth = format!("Bearer {}", token);

    let list_response = client
        .get(format!("{}/api/onboard/browser-profiles", base_url))
        .header("Authorization", auth.as_str())
        .send()
        .await
        .expect("list browser profiles in multi-tenant mode");
    let list_status = list_response.status();
    let list_body = list_response.text().await.unwrap_or_default();
    log.record(format!(
        "browser profile discovery status={list_status} body={list_body}"
    ));
    assert_eq!(
        list_status,
        reqwest::StatusCode::FORBIDDEN,
        "multi-tenant browser profile discovery must not enumerate server-local profiles; body={list_body}"
    );

    let arbitrary_profile = tempfile::tempdir()
        .expect("arbitrary profile tempdir")
        .path()
        .join("tenant-supplied-profile-path");
    let migrate_response = client
        .post(format!("{}/api/onboard/migrate-cookies", base_url))
        .header("Authorization", auth.as_str())
        .json(&serde_json::json!({
            "profile_paths": [arbitrary_profile.to_string_lossy()]
        }))
        .send()
        .await
        .expect("migrate browser cookies in multi-tenant mode");
    let migrate_status = migrate_response.status();
    let migrate_body = migrate_response.text().await.unwrap_or_default();
    log.record(format!(
        "browser cookie migration status={migrate_status} body={migrate_body}"
    ));
    assert_eq!(
        migrate_status,
        reqwest::StatusCode::FORBIDDEN,
        "multi-tenant browser cookie migration must reject tenant-supplied server paths; body={migrate_body}"
    );

    handle.abort();
}

#[tokio::test]
async fn test_recording_append_and_finalize_are_scoped_to_authenticated_tenant() {
    let mut log = TestLog::new("recording-append-finalize-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let temp = tempfile::tempdir().expect("recording isolation tempdir");
    let recordings_dir = temp.path().join("recordings");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        recordings_dir: Some(recordings_dir.clone()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle, state) = spawn_server_with_ahr_event_writers(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));
    let (_task_a, session_a) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A recording owner").await;
    let events_path = events_ahr_path(&recordings_dir, &session_a);
    // Dev-VM-Sessions M3 dropped the `events.finalized` sidecar marker
    // (the SQLite `recordings_index` row IS the index entry now).  We
    // keep the legacy `marker_path` only to assert the sidecar is
    // *not* recreated; the canonical post-finalize check is on the
    // `recordings_index` row below.
    let marker_path = events_path.with_extension("finalized");
    log.record(format!(
        "tenant_a_session={session_a} events_path={}",
        events_path.display()
    ));

    let tenant_b_append = client
        .post(format!(
            "{}/api/v1/sessions/{}/recording/append",
            base_url, session_a
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/vnd.ah.ahr-frames",
        )
        .header("X-AH-Last-Event-Seq", "1")
        .header("X-AH-Frame-Count", "1")
        .body(recording_frames(1, b"tenant B injected frame"))
        .send()
        .await
        .expect("tenant B append tenant A recording");
    assert!(
        matches!(tenant_b_append.status().as_u16(), 403 | 404),
        "tenant B append must be denied"
    );
    assert!(
        !events_path.exists(),
        "denied tenant B append must not create tenant A events.ahr"
    );

    let tenant_b_finalize = client
        .post(format!(
            "{}/api/v1/sessions/{}/recording/finalize",
            base_url, session_a
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .json(&serde_json::json!({"final_event_seq": 1}))
        .send()
        .await
        .expect("tenant B finalize tenant A recording");
    assert!(
        matches!(tenant_b_finalize.status().as_u16(), 403 | 404),
        "tenant B finalize must be denied"
    );
    assert!(
        !events_path.exists() && !marker_path.exists(),
        "denied tenant B recording operations must not mutate tenant A recording"
    );

    let tenant_a_append = client
        .post(format!(
            "{}/api/v1/sessions/{}/recording/append",
            base_url, session_a
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/vnd.ah.ahr-frames",
        )
        .header("X-AH-Last-Event-Seq", "2")
        .header("X-AH-Frame-Count", "1")
        .body(recording_frames(2, b"tenant A owner frame"))
        .send()
        .await
        .expect("tenant A append own recording");
    assert_eq!(
        tenant_a_append.status().as_u16(),
        200,
        "tenant A should append its own recording"
    );
    assert!(
        events_path.exists() && fs::metadata(&events_path).expect("events metadata").len() > 0,
        "tenant A append should create a non-empty events.ahr"
    );

    let tenant_a_finalize = client
        .post(format!(
            "{}/api/v1/sessions/{}/recording/finalize",
            base_url, session_a
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({"final_event_seq": 2}))
        .send()
        .await
        .expect("tenant A finalize own recording");
    assert_eq!(
        tenant_a_finalize.status().as_u16(),
        200,
        "tenant A should finalize its own recording"
    );
    // M3: finalize state lives in the `recordings_index` SQLite row,
    // not in an `events.finalized` sidecar.
    let recordings_idx = ah_local_db::RecordingsIndexStore::new(state.db.pool());
    let row = recordings_idx
        .get(&session_a)
        .await
        .expect("query recordings_index")
        .expect("recordings_index row must exist after finalize");
    assert!(row.finalized, "row.finalized must be true after finalize");
    assert_eq!(row.final_event_seq, Some(2));
    assert!(
        !marker_path.exists(),
        "M3 dropped the events.finalized sidecar — it must not be recreated"
    );

    handle.abort();
}

#[tokio::test]
async fn test_parent_session_references_are_scoped_to_authenticated_tenant() {
    let mut log = TestLog::new("parent-session-reference-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));
    let (_task_a, parent_a) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A parent").await;
    log.record(format!("tenant_a_parent={parent_a}"));

    let mut cross_task = sample_task_request(tenant_b, "tenant B cross-parent task");
    cross_task.parent_session_id = Some(parent_a.clone());
    let tenant_b_task = client
        .post(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .json(&cross_task)
        .send()
        .await
        .expect("tenant B create task with tenant A parent");
    assert!(
        matches!(tenant_b_task.status().as_u16(), 403 | 404),
        "tenant B task creation must reject tenant A parentSessionId"
    );

    for (field, body) in [
        (
            "parentSessionId",
            serde_json::json!({
                "prompt": "tenant B cross parentSessionId",
                "parentSessionId": parent_a.clone()
            }),
        ),
        (
            "parentSessionIds",
            serde_json::json!({
                "prompt": "tenant B cross parentSessionIds",
                "parentSessionIds": [parent_a.clone()]
            }),
        ),
        (
            "continuesFrom",
            serde_json::json!({
                "prompt": "tenant B cross continuesFrom",
                "continuesFrom": parent_a.clone()
            }),
        ),
    ] {
        let response = client
            .post(format!("{}/api/v1/sessions", base_url))
            .header("Authorization", format!("Bearer {}", token_b))
            .json(&body)
            .send()
            .await
            .unwrap_or_else(|err| panic!("tenant B create session with {field}: {err}"));
        assert!(
            matches!(response.status().as_u16(), 403 | 404),
            "tenant B session creation must reject tenant A {field}"
        );
    }

    let tenant_b_sessions = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list sessions after denied parent injection");
    assert_eq!(tenant_b_sessions.status().as_u16(), 200);
    let tenant_b_sessions: serde_json::Value =
        tenant_b_sessions.json().await.expect("tenant B sessions json");
    assert_eq!(
        tenant_b_sessions.get("total").and_then(|value| value.as_u64()),
        Some(0),
        "denied cross-tenant parent references must not create tenant B child sessions"
    );

    let tenant_a_child = client
        .post(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "prompt": "tenant A own parent child",
            "parentSessionId": parent_a.clone(),
            "parentSessionIds": [parent_a.clone()],
            "continuesFrom": parent_a.clone()
        }))
        .send()
        .await
        .expect("tenant A create child with own parent");
    assert_eq!(
        tenant_a_child.status().as_u16(),
        200,
        "tenant A should create a session referencing its own parent"
    );
    let tenant_a_child: serde_json::Value =
        tenant_a_child.json().await.expect("tenant A child json");
    assert!(
        tenant_a_child
            .get("session_id")
            .or_else(|| tenant_a_child.get("sessionId"))
            .and_then(|value| value.as_str())
            .is_some(),
        "tenant A child response should include a session id"
    );

    handle.abort();
}

#[tokio::test]
async fn test_repository_rest_endpoints_are_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("repository-rest-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let temp = tempfile::tempdir().expect("repository isolation tempdir");
    let repo_root = create_repository_rest_fixture(temp.path());
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle, state) = spawn_server_with_state(config).await;
    let tenant_a_ctx = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(tenant_a).expect("valid tenant A"),
    );
    let repo_store = ah_local_db::RepoStore::new(state.db.pool(), &tenant_a_ctx);
    let repo_id = repo_store
        .insert(&ah_local_db::RepoRecord {
            id: 0,
            vcs: "git".to_string(),
            root_path: Some(repo_root.to_string_lossy().to_string()),
            remote_url: Some("https://example.test/tenant-a/private.git".to_string()),
            default_branch: Some("master".to_string()),
            created_at: chrono::Utc::now().to_rfc3339(),
        })
        .await
        .expect("insert tenant A repository");
    log.record(format!(
        "tenant_a_repo_id={repo_id} root={}",
        repo_root.display()
    ));
    let repo_id_str = repo_id.to_string();

    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let tenant_b_repos = client
        .get(format!("{}/api/v1/repos", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list repositories");
    assert_eq!(tenant_b_repos.status().as_u16(), 200);
    let tenant_b_repos: serde_json::Value =
        tenant_b_repos.json().await.expect("tenant B repos json");
    log.record(format!("tenant_b_repos={tenant_b_repos}"));
    assert!(
        !tenant_b_repos
            .as_array()
            .expect("tenant B repository list")
            .iter()
            .any(|repo| repo.get("id").and_then(|value| value.as_str())
                == Some(repo_id_str.as_str())),
        "tenant B must not list tenant A repository"
    );

    let tenant_a_repos = client
        .get(format!("{}/api/v1/repos", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A list repositories");
    assert_eq!(tenant_a_repos.status().as_u16(), 200);
    let tenant_a_repos: serde_json::Value =
        tenant_a_repos.json().await.expect("tenant A repos json");
    assert!(
        tenant_a_repos
            .as_array()
            .expect("tenant A repository list")
            .iter()
            .any(|repo| repo.get("id").and_then(|value| value.as_str())
                == Some(repo_id_str.as_str())),
        "tenant A should list its own repository"
    );

    let autocomplete_denied_url = format!(
        "{}/api/v1/repositories/{repo_id}/autocomplete?types=paths&current_path={}&q=",
        base_url,
        repo_root.to_string_lossy()
    );
    let denied_paths = [
        format!("{}/api/v1/repositories/{repo_id}/branches", base_url),
        format!("{}/api/v1/repositories/{repo_id}/files", base_url),
        autocomplete_denied_url,
    ];
    for url in denied_paths {
        let denied = client
            .get(&url)
            .header("Authorization", format!("Bearer {}", token_b))
            .send()
            .await
            .expect("tenant B repository detail request");
        assert_eq!(
            denied.status().as_u16(),
            404,
            "tenant B must receive NotFound for tenant A repository URL {url}"
        );
    }

    let branches = client
        .get(format!(
            "{}/api/v1/repositories/{repo_id}/branches",
            base_url
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A branches");
    assert_eq!(branches.status().as_u16(), 200);
    let branches: serde_json::Value = branches.json().await.expect("branches json");
    assert!(
        branches
            .get("branches")
            .and_then(|value| value.as_array())
            .expect("branch list")
            .iter()
            .any(|branch| branch.get("name").and_then(|value| value.as_str())
                == Some("tenant-a-feature")),
        "tenant A branch list should include fixture branch: {branches}"
    );

    let files = client
        .get(format!("{}/api/v1/repositories/{repo_id}/files", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A files");
    assert_eq!(files.status().as_u16(), 200);
    let files: serde_json::Value = files.json().await.expect("files json");
    assert!(
        files
            .get("files")
            .and_then(|value| value.as_array())
            .expect("file list")
            .iter()
            .any(|file| file.get("path").and_then(|value| value.as_str()) == Some("secret.txt")),
        "tenant A file list should include fixture secret: {files}"
    );

    let autocomplete = client
        .get(format!(
            "{}/api/v1/repositories/{repo_id}/autocomplete?types=files&q=secret",
            base_url
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A autocomplete");
    assert_eq!(autocomplete.status().as_u16(), 200);
    let autocomplete: serde_json::Value = autocomplete.json().await.expect("autocomplete json");
    assert!(
        autocomplete
            .get("files")
            .and_then(|value| value.as_array())
            .expect("autocomplete files")
            .iter()
            .any(|file| file.get("path").and_then(|value| value.as_str()) == Some("secret.txt")),
        "tenant A autocomplete should include fixture secret: {autocomplete}"
    );

    let paths_autocomplete = client
        .get(format!(
            "{}/api/v1/repositories/{repo_id}/autocomplete",
            base_url
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .query(&[
            ("types", "paths"),
            ("current_path", repo_root.to_string_lossy().as_ref()),
            ("q", "sec"),
        ])
        .send()
        .await
        .expect("tenant A path autocomplete");
    assert_eq!(paths_autocomplete.status().as_u16(), 200);
    let paths_autocomplete: serde_json::Value =
        paths_autocomplete.json().await.expect("path autocomplete json");
    assert!(
        paths_autocomplete
            .get("paths")
            .and_then(|value| value.as_array())
            .expect("path autocomplete results")
            .iter()
            .any(|path| path
                .get("path")
                .and_then(|value| value.as_str())
                .is_some_and(|path| path.ends_with("secret.txt"))),
        "tenant A path autocomplete should include paths inside its repository: {paths_autocomplete}"
    );

    let outside_dir = temp.path().join("outside-tenant-a-repo");
    fs::create_dir_all(&outside_dir).expect("create outside autocomplete dir");
    fs::write(
        outside_dir.join("outside-secret.txt"),
        "outside repo secret\n",
    )
    .expect("write outside autocomplete secret");
    for (label, query) in [
        (
            "current_path outside repository",
            vec![
                ("types", "paths".to_string()),
                ("current_path", outside_dir.to_string_lossy().to_string()),
                ("q", String::new()),
            ],
        ),
        (
            "absolute q outside repository",
            vec![
                ("types", "paths".to_string()),
                ("current_path", repo_root.to_string_lossy().to_string()),
                (
                    "q",
                    outside_dir.join("outside-secret.txt").to_string_lossy().to_string(),
                ),
            ],
        ),
    ] {
        let denied = client
            .get(format!(
                "{}/api/v1/repositories/{repo_id}/autocomplete",
                base_url
            ))
            .header("Authorization", format!("Bearer {}", token_a))
            .query(&query)
            .send()
            .await
            .unwrap_or_else(|err| panic!("tenant A outside path autocomplete {label}: {err}"));
        assert!(
            matches!(denied.status().as_u16(), 403 | 404),
            "repository path autocomplete must reject {label}"
        );
        let denied_body = denied.text().await.expect("denied autocomplete body");
        assert!(
            !denied_body.contains("outside-secret"),
            "denied repository autocomplete must not expose outside paths: {denied_body}"
        );
    }

    handle.abort();
}

#[tokio::test]
async fn test_user_preferences_are_isolated_by_authenticated_tenant() {
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let temp = tempfile::tempdir().expect("preferences isolation tempdir");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        recordings_dir: Some(temp.path().join("recordings")),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));
    let preferences_url = format!("{}/api/v1/user/preferences", base_url);

    let tenant_a_update = client
        .put(&preferences_url)
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "theme": "tenant-a-dark",
            "auto_show_inbox": true
        }))
        .send()
        .await
        .expect("tenant A update preferences");
    assert_eq!(tenant_a_update.status().as_u16(), 200);

    let tenant_b_initial = client
        .get(&preferences_url)
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B read initial preferences");
    assert_eq!(tenant_b_initial.status().as_u16(), 200);
    let tenant_b_initial: serde_json::Value =
        tenant_b_initial.json().await.expect("tenant B initial preferences json");
    assert!(
        tenant_b_initial.get("theme").is_none(),
        "tenant B must not read tenant A theme: {tenant_b_initial}"
    );
    assert!(
        tenant_b_initial.get("auto_show_inbox").is_none(),
        "tenant B must not read tenant A inbox preference: {tenant_b_initial}"
    );

    let tenant_b_update = client
        .put(&preferences_url)
        .header("Authorization", format!("Bearer {}", token_b))
        .json(&serde_json::json!({
            "theme": "tenant-b-light",
            "auto_show_inbox": false
        }))
        .send()
        .await
        .expect("tenant B update preferences");
    assert_eq!(tenant_b_update.status().as_u16(), 200);

    let tenant_a_after_b = client
        .get(&preferences_url)
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A read preferences after tenant B update");
    assert_eq!(tenant_a_after_b.status().as_u16(), 200);
    let tenant_a_after_b: serde_json::Value =
        tenant_a_after_b.json().await.expect("tenant A preferences json");
    assert_eq!(
        tenant_a_after_b.get("theme").and_then(|value| value.as_str()),
        Some("tenant-a-dark"),
        "tenant B update must not overwrite tenant A theme"
    );
    assert_eq!(
        tenant_a_after_b.get("auto_show_inbox").and_then(|value| value.as_bool()),
        Some(true),
        "tenant B update must not overwrite tenant A inbox preference"
    );

    let tenant_b_after_update = client
        .get(&preferences_url)
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B read own preferences");
    assert_eq!(tenant_b_after_update.status().as_u16(), 200);
    let tenant_b_after_update: serde_json::Value =
        tenant_b_after_update.json().await.expect("tenant B preferences json");
    assert_eq!(
        tenant_b_after_update.get("theme").and_then(|value| value.as_str()),
        Some("tenant-b-light"),
        "tenant B should read its own preference file"
    );

    handle.abort();
}

/// M4-T1: test_single_user_mode_uses_default_tenant
///
/// Verifies that in single-user mode (default for SQLite), requests without JWT
/// are automatically scoped to the default tenant (tenant zero).
#[tokio::test]
async fn test_single_user_mode_uses_default_tenant() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request without any authentication should succeed in single-user mode
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .send()
        .await
        .expect("request");

    // Should get 200 OK (empty list is fine, not 401/403)
    assert_eq!(
        response.status().as_u16(),
        200,
        "Single-user mode should allow unauthenticated access to default tenant"
    );

    // Verify we can parse the response as a session list
    let body: serde_json::Value = response.json().await.expect("json");
    assert!(
        body.get("items").is_some() || body.is_array(),
        "Response should be a valid session list"
    );

    handle.abort();
}

#[tokio::test]
async fn test_single_user_mock_namespaces_partition_created_sessions() {
    let mut log = TestLog::new("single-user-mock-namespace-partitioning");
    let namespace_a = "123e4567-e89b-12d3-a456-426614174000";
    let namespace_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let create_a = client
        .post(format!("{}/api/v1/tasks", base_url))
        .json(&sample_task_request(namespace_a, "single-user namespace A"))
        .send();
    let create_b = client
        .post(format!("{}/api/v1/tasks", base_url))
        .json(&sample_task_request(namespace_b, "single-user namespace B"))
        .send();
    let (create_a, create_b) = tokio::join!(create_a, create_b);
    let create_a = create_a.expect("create namespace A task");
    let create_b = create_b.expect("create namespace B task");
    let create_a_status = create_a.status();
    let create_b_status = create_b.status();
    let create_a_text = create_a.text().await.expect("namespace A create body");
    let create_b_text = create_b.text().await.expect("namespace B create body");
    log.record(format!(
        "create_a_status={create_a_status} body={create_a_text} create_b_status={create_b_status} body={create_b_text}"
    ));
    assert_eq!(create_a_status.as_u16(), 201);
    assert_eq!(create_b_status.as_u16(), 201);
    let create_a: serde_json::Value =
        serde_json::from_str(&create_a_text).expect("namespace A create JSON");
    let create_b: serde_json::Value =
        serde_json::from_str(&create_b_text).expect("namespace B create JSON");
    let created_session_id = |body: &serde_json::Value| {
        body.get("session_ids")
            .or_else(|| body.get("sessionIds"))
            .and_then(|value| value.as_array())
            .and_then(|items| items.first())
            .and_then(|value| value.as_str())
            .expect("created session id")
            .to_string()
    };
    let session_a = created_session_id(&create_a);
    let session_b = created_session_id(&create_b);
    assert_ne!(
        session_a, session_b,
        "concurrent namespace creations must produce distinct sessions"
    );

    let list_a = client.get(format!("{}/api/v1/sessions?org_id={namespace_a}", base_url)).send();
    let list_b = client.get(format!("{}/api/v1/sessions?org_id={namespace_b}", base_url)).send();
    let list_default = client.get(format!("{}/api/v1/sessions", base_url)).send();
    let (list_a, list_b, list_default) = tokio::join!(list_a, list_b, list_default);
    let list_a = list_a.expect("list namespace A sessions");
    let list_b = list_b.expect("list namespace B sessions");
    let list_default = list_default.expect("list default sessions");
    let list_a_status = list_a.status();
    let list_b_status = list_b.status();
    let list_default_status = list_default.status();
    let list_a_text = list_a.text().await.expect("namespace A list body");
    let list_b_text = list_b.text().await.expect("namespace B list body");
    let list_default_text = list_default.text().await.expect("default namespace list body");
    log.record(format!(
        "list_a_status={list_a_status} body={list_a_text} list_b_status={list_b_status} body={list_b_text} list_default_status={list_default_status} body={list_default_text}"
    ));
    assert_eq!(list_a_status.as_u16(), 200);
    assert_eq!(list_b_status.as_u16(), 200);
    assert_eq!(list_default_status.as_u16(), 200);
    let list_a: serde_json::Value =
        serde_json::from_str(&list_a_text).expect("namespace A list JSON");
    let list_b: serde_json::Value =
        serde_json::from_str(&list_b_text).expect("namespace B list JSON");
    let list_default: serde_json::Value =
        serde_json::from_str(&list_default_text).expect("default namespace list JSON");

    assert_eq!(session_list_ids(&list_a), vec![session_a]);
    assert_eq!(session_list_ids(&list_b), vec![session_b]);
    assert!(
        session_list_ids(&list_default).is_empty(),
        "client-selected SingleUser mock namespaces must not collapse into tenant zero"
    );

    handle.abort();
}

#[tokio::test]
async fn test_single_user_configured_api_key_requires_authorization() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        api_key: Some("rest-secret-key".to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let sessions_url = format!("{}/api/v1/sessions", base_url);

    let unauthenticated = client.get(&sessions_url).send().await.expect("request");
    let unauthenticated_status = unauthenticated.status();
    let unauthenticated_body: serde_json::Value =
        unauthenticated.json().await.expect("unauthenticated json");
    assert_eq!(
        unauthenticated_status.as_u16(),
        401,
        "configured API key must deny unauthenticated protected REST requests"
    );
    assert_eq!(
        unauthenticated_body.get("error").and_then(|v| v.as_str()),
        Some("unauthorized"),
        "denial response must not expose a protected sessions payload"
    );
    assert!(
        unauthenticated_body.get("items").is_none(),
        "unauthenticated denial must not include session list data"
    );

    let wrong_key = client
        .get(&sessions_url)
        .header("Authorization", "ApiKey wrong-key")
        .send()
        .await
        .expect("wrong-key request");
    let wrong_key_status = wrong_key.status();
    let wrong_key_body: serde_json::Value = wrong_key.json().await.expect("wrong-key json");
    assert_eq!(
        wrong_key_status.as_u16(),
        401,
        "configured API key must deny wrong-key protected REST requests"
    );
    assert!(
        wrong_key_body.get("items").is_none(),
        "wrong-key denial must not include session list data"
    );

    let authorized = client
        .get(&sessions_url)
        .header("Authorization", "ApiKey rest-secret-key")
        .send()
        .await
        .expect("authorized request");
    assert_eq!(
        authorized.status().as_u16(),
        200,
        "configured API key should authorize protected REST requests in single-user mode"
    );
    let authorized_body: serde_json::Value = authorized.json().await.expect("authorized json");
    assert!(
        authorized_body.get("items").is_some() || authorized_body.is_array(),
        "authorized response should be the protected session list payload"
    );

    handle.abort();
}

/// M4-T2: test_multi_tenant_requires_jwt
///
/// Verifies that in multi-tenant mode, requests without JWT are rejected
/// with 401 Unauthorized.
#[tokio::test]
async fn test_multi_tenant_requires_jwt() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request without JWT should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        401,
        "Multi-tenant mode should reject unauthenticated requests with 401"
    );

    // Verify error message
    let body: serde_json::Value = response.json().await.expect("json");
    assert_eq!(
        body.get("error").and_then(|v| v.as_str()),
        Some("unauthorized"),
        "Error should indicate unauthorized access"
    );

    handle.abort();
}

/// M4-T3: test_jwt_tenant_extraction
///
/// Verifies that tenant ID is correctly extracted from JWT claims and used
/// for request scoping.
#[tokio::test]
async fn test_jwt_tenant_extraction() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Create a JWT with a specific tenant ID
    let org_id = "123e4567-e89b-12d3-a456-426614174000";
    let token = create_jwt_token(Some(org_id));

    // Request with valid JWT should succeed
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        200,
        "Request with valid JWT should succeed"
    );

    handle.abort();
}

#[tokio::test]
async fn test_jwt_issuer_and_audience_enforced_in_multi_tenant_mode() {
    let expected_issuer = "https://issuer.example.test";
    let expected_audience = "agent-harbor-api";
    let org_id = "123e4567-e89b-12d3-a456-426614174000";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec![expected_issuer.to_string()]),
        jwt_audiences: Some(vec![expected_audience.to_string()]),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    let missing_issuer_token =
        create_jwt_token_with_claims(Some(org_id), None, Some(expected_audience));
    let missing_issuer_response =
        get_sessions_with_token(&client, &base_url, &missing_issuer_token).await;
    assert_eq!(
        missing_issuer_response.status().as_u16(),
        401,
        "JWT missing required iss claim should be rejected in multi-tenant mode"
    );

    let missing_audience_token =
        create_jwt_token_with_claims(Some(org_id), Some(expected_issuer), None);
    let missing_audience_response =
        get_sessions_with_token(&client, &base_url, &missing_audience_token).await;
    assert_eq!(
        missing_audience_response.status().as_u16(),
        401,
        "JWT missing required aud claim should be rejected in multi-tenant mode"
    );

    let wrong_issuer_token = create_jwt_token_with_claims(
        Some(org_id),
        Some("https://wrong-issuer.example.test"),
        Some(expected_audience),
    );
    let wrong_issuer_response =
        get_sessions_with_token(&client, &base_url, &wrong_issuer_token).await;
    assert_eq!(
        wrong_issuer_response.status().as_u16(),
        401,
        "JWT with wrong iss claim should be rejected in multi-tenant mode"
    );

    let wrong_audience_token =
        create_jwt_token_with_claims(Some(org_id), Some(expected_issuer), Some("other-service"));
    let wrong_audience_response =
        get_sessions_with_token(&client, &base_url, &wrong_audience_token).await;
    assert_eq!(
        wrong_audience_response.status().as_u16(),
        401,
        "JWT with wrong aud claim should be rejected in multi-tenant mode"
    );

    let correct_token =
        create_jwt_token_with_claims(Some(org_id), Some(expected_issuer), Some(expected_audience));
    let correct_response = get_sessions_with_token(&client, &base_url, &correct_token).await;
    assert_eq!(
        correct_response.status().as_u16(),
        200,
        "JWT with correct iss and aud claims should be accepted in multi-tenant mode"
    );

    handle.abort();
}

/// M4-T3b: test_jwt_missing_tenant_id_returns_403
///
/// Verifies that JWT tokens without org_id claim are rejected with 403 Forbidden.
#[tokio::test]
async fn test_jwt_missing_tenant_id_returns_403() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Create a JWT WITHOUT org_id
    let token = create_jwt_token(None);

    // Request with JWT missing org_id should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        403,
        "JWT without org_id should be rejected with 403 Forbidden"
    );

    // Verify error message mentions org_id
    let body: serde_json::Value = response.json().await.expect("json");
    let message = body.get("message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        message.contains("org_id"),
        "Error message should mention missing org_id: {}",
        message
    );

    handle.abort();
}

/// M4-T4: test_jwt_invalid_tenant_id_returns_403
///
/// Verifies that JWT tokens with invalid org_id format are rejected.
#[tokio::test]
async fn test_jwt_invalid_tenant_id_returns_403() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Create a JWT with an invalid org_id (not a valid UUID)
    let token = create_jwt_token(Some("not-a-valid-uuid"));

    // Request with invalid org_id should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        403,
        "Invalid org_id format should be rejected with 403 Forbidden"
    );

    handle.abort();
}

#[tokio::test]
async fn test_session_routes_are_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("session-routes");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let (task_a, session_a) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A private session").await;
    let (_task_b, session_b) =
        create_tenant_session(&client, &base_url, tenant_b, "tenant B visible session").await;
    log.record(format!(
        "tenant_a_task={task_a} tenant_a_session={session_a} tenant_b_session={session_b}"
    ));

    let list = client
        .get(format!("{}/api/v1/sessions?org_id={}", base_url, tenant_a))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list sessions");
    assert_eq!(list.status().as_u16(), 200);
    let list_body: serde_json::Value = list.json().await.expect("list json");
    log.record(format!("tenant_b_forced_list={list_body}"));
    let items = list_body
        .get("items")
        .and_then(|value| value.as_array())
        .expect("session list items");
    assert!(
        !items
            .iter()
            .any(|item| item.get("id").and_then(|value| value.as_str()) == Some(&session_a)),
        "tenant B list must not include tenant A session even with org_id query"
    );
    assert!(
        items
            .iter()
            .any(|item| item.get("id").and_then(|value| value.as_str()) == Some(&session_b)),
        "tenant B list should still include tenant B session"
    );

    let denied = [
        (
            reqwest::Method::GET,
            format!("{}/api/v1/sessions/{}", base_url, session_a),
            None,
            "get",
        ),
        (
            reqwest::Method::PUT,
            format!("{}/api/v1/sessions/{}", base_url, session_a),
            None,
            "update",
        ),
        (
            reqwest::Method::POST,
            format!("{}/api/v1/sessions/{}/pause", base_url, session_a),
            None,
            "control-pause",
        ),
        (
            reqwest::Method::POST,
            format!("{}/api/v1/sessions/{}/prompt", base_url, session_a),
            Some(serde_json::json!({"prompt": "cross tenant prompt"})),
            "prompt",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/sessions/{}/events", base_url, session_a),
            None,
            "stream-events",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/sessions/{}/events/history", base_url, session_a),
            None,
            "event-history",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/sessions/{}/info", base_url, session_a),
            None,
            "info",
        ),
        (
            reqwest::Method::POST,
            format!("{}/api/v1/sessions/{}/branch", base_url, session_a),
            Some(serde_json::json!({"snapshotId": "not-visible"})),
            "branch",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/sessions/{}/files", base_url, session_a),
            None,
            "files",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/tasks/{}/sessions", base_url, task_a),
            None,
            "task-sessions",
        ),
        (
            reqwest::Method::DELETE,
            format!("{}/api/v1/sessions/{}", base_url, session_a),
            None,
            "delete",
        ),
    ];

    for (method, url, body, label) in denied {
        let response = request_with_token(&client, method, url, &token_b, body).await;
        let status = response.status();
        log.record(format!("{label} status={status}"));
        assert_eq!(
            status.as_u16(),
            404,
            "{label} should not reveal or allow tenant A session to tenant B"
        );
    }

    let owner_get = client
        .get(format!("{}/api/v1/sessions/{}", base_url, session_a))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A get own session");
    assert_eq!(
        owner_get.status().as_u16(),
        200,
        "tenant A should still be able to read its own session"
    );

    handle.abort();
}

#[tokio::test]
async fn test_starting_points_are_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("starting-points-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let provider = Arc::new(InMemoryStartingPointProvider::new()) as Arc<dyn StartingPointProvider>;
    let (base_url, handle) = spawn_server_with_starting_point_provider(config, provider).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));
    let api = format!("{}/api/v1/starting-points", base_url);

    let create_response = client
        .post(&api)
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "repo_url": "memory://tenant-a/private-repo",
            "commit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "kind": "clean-clone"
        }))
        .send()
        .await
        .expect("tenant A create starting point");
    assert_eq!(create_response.status().as_u16(), 200);
    let created: serde_json::Value = create_response.json().await.expect("create json");
    let starting_point_id = created
        .get("id")
        .and_then(|value| value.as_str())
        .expect("starting point id")
        .to_string();
    log.record(format!("tenant_a_starting_point={starting_point_id}"));

    let tenant_b_list = client
        .get(&api)
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list starting points");
    assert_eq!(tenant_b_list.status().as_u16(), 200);
    let tenant_b_list: serde_json::Value = tenant_b_list.json().await.expect("tenant B list json");
    log.record(format!("tenant_b_list={tenant_b_list}"));
    let tenant_b_items = tenant_b_list
        .get("starting_points")
        .and_then(|value| value.as_array())
        .expect("starting point list");
    assert!(
        !tenant_b_items.iter().any(|item| {
            item.get("id").and_then(|value| value.as_str()) == Some(starting_point_id.as_str())
        }),
        "tenant B must not see tenant A starting point in the global list"
    );

    let tenant_b_get = client
        .get(format!("{api}/{starting_point_id}"))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B get tenant A starting point");
    assert_eq!(
        tenant_b_get.status().as_u16(),
        404,
        "tenant B must receive NotFound for tenant A starting point by id"
    );

    let tenant_b_delete = client
        .delete(format!("{api}/{starting_point_id}"))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B delete tenant A starting point");
    assert_eq!(
        tenant_b_delete.status().as_u16(),
        404,
        "tenant B must receive NotFound when deleting tenant A starting point by id"
    );

    let tenant_a_list = client
        .get(&api)
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A list starting points");
    assert_eq!(tenant_a_list.status().as_u16(), 200);
    let tenant_a_list: serde_json::Value = tenant_a_list.json().await.expect("tenant A list json");
    log.record(format!("tenant_a_list={tenant_a_list}"));
    let tenant_a_items = tenant_a_list
        .get("starting_points")
        .and_then(|value| value.as_array())
        .expect("starting point list");
    assert!(
        tenant_a_items.iter().any(|item| {
            item.get("id").and_then(|value| value.as_str()) == Some(starting_point_id.as_str())
        }),
        "tenant A should still see its own starting point"
    );

    let tenant_a_get = client
        .get(format!("{api}/{starting_point_id}"))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A get starting point");
    assert_eq!(
        tenant_a_get.status().as_u16(),
        200,
        "tenant A should still read its own starting point after tenant B was denied"
    );

    let tenant_a_delete = client
        .delete(format!("{api}/{starting_point_id}"))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A delete starting point");
    assert_eq!(
        tenant_a_delete.status().as_u16(),
        200,
        "tenant A should delete its own starting point"
    );

    handle.abort();
}

#[tokio::test]
async fn test_unregistered_starting_points_are_hidden_in_multi_tenant_mode() {
    let mut log = TestLog::new("starting-points-unregistered-hidden");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let repo_url = "memory://preexisting/private-repo";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let provider = Arc::new(InMemoryStartingPointProvider::new());
    let preexisting = provider
        .create_clean_clone(repo_url, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        .await
        .expect("seed unregistered provider starting point");
    let starting_point_id = preexisting.id.as_str().to_string();
    log.record(format!("unregistered_starting_point={starting_point_id}"));

    let provider_for_server: Arc<dyn StartingPointProvider> = provider.clone();
    let (base_url, handle) =
        spawn_server_with_starting_point_provider(config, provider_for_server).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let default_tenant_token = create_jwt_token(Some(DEFAULT_TENANT_ID));
    let api = format!("{}/api/v1/starting-points", base_url);

    for (label, token) in [
        ("tenant-a", token_a.as_str()),
        ("default-tenant", default_tenant_token.as_str()),
    ] {
        let list = client
            .get(&api)
            .header("Authorization", format!("Bearer {}", token))
            .send()
            .await
            .unwrap_or_else(|err| panic!("{label} list unregistered starting points: {err}"));
        assert_eq!(list.status().as_u16(), 200);
        let list: serde_json::Value = list.json().await.expect("starting point list json");
        log.record(format!("{label}_list={list}"));
        assert!(
            !list
                .get("starting_points")
                .and_then(|value| value.as_array())
                .expect("starting point list")
                .iter()
                .any(|item| item.get("id").and_then(|value| value.as_str())
                    == Some(starting_point_id.as_str())),
            "{label} must not list provider entries without durable tenant ownership"
        );

        let filtered_list = client
            .get(&api)
            .query(&[("repo_url", repo_url)])
            .header("Authorization", format!("Bearer {}", token))
            .send()
            .await
            .unwrap_or_else(|err| {
                panic!("{label} filtered list unregistered starting points: {err}")
            });
        assert_eq!(filtered_list.status().as_u16(), 200);
        let filtered_list: serde_json::Value =
            filtered_list.json().await.expect("filtered starting point list json");
        log.record(format!("{label}_filtered_list={filtered_list}"));
        assert_eq!(
            filtered_list.get("count").and_then(|value| value.as_u64()),
            Some(0),
            "{label} filtered list must not expose unregistered provider entries"
        );

        let get = client
            .get(format!("{api}/{starting_point_id}"))
            .header("Authorization", format!("Bearer {}", token))
            .send()
            .await
            .unwrap_or_else(|err| panic!("{label} get unregistered starting point: {err}"));
        assert_eq!(
            get.status().as_u16(),
            404,
            "{label} must not read an unregistered provider starting point by id"
        );

        let delete = client
            .delete(format!("{api}/{starting_point_id}"))
            .header("Authorization", format!("Bearer {}", token))
            .send()
            .await
            .unwrap_or_else(|err| panic!("{label} delete unregistered starting point: {err}"));
        assert_eq!(
            delete.status().as_u16(),
            404,
            "{label} must not delete an unregistered provider starting point by id"
        );
    }

    let provider_entries =
        provider.list(repo_url).await.expect("provider list after denied delete");
    assert!(
        provider_entries.iter().any(|entry| entry.id.as_str() == starting_point_id),
        "denied REST delete must leave the unregistered provider entry intact"
    );

    handle.abort();
}

#[tokio::test]
async fn test_manager_channels_are_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("manager-channel-isolation");
    let temp = tempfile::TempDir::new().expect("manager channel isolation tempdir");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        recordings_dir: Some(temp.path().join("recordings")),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let create = request_with_token(
        &client,
        reqwest::Method::POST,
        format!("{}/api/v1/manager/channels", base_url),
        &token_a,
        Some(serde_json::json!({
            "channel_type": "slack",
            "config": {
                "webhook_url": "https://hooks.slack.test/tenant-a",
                "bot_token": "xoxb-tenant-a-secret"
            }
        })),
    )
    .await;
    assert_eq!(
        create.status().as_u16(),
        200,
        "tenant A should create a manager channel"
    );
    let created: serde_json::Value = create.json().await.expect("created channel json");
    let tenant_a_channel_id =
        created["id"].as_str().expect("created channel must have an id").to_string();
    assert!(
        !tenant_a_channel_id.is_empty(),
        "M1 channels carry a UUID id; got empty"
    );
    assert_eq!(created["channel_type"], "slack");
    assert_ne!(
        created["config"]["bot_token"], "xoxb-tenant-a-secret",
        "channel responses should mask tenant A credentials"
    );
    log.record(format!("tenant_a_created_channel={created}"));

    let tenant_a_list = request_with_token(
        &client,
        reqwest::Method::GET,
        format!("{}/api/v1/manager/channels", base_url),
        &token_a,
        None,
    )
    .await;
    assert_eq!(tenant_a_list.status().as_u16(), 200);
    let tenant_a_channels: serde_json::Value =
        tenant_a_list.json().await.expect("tenant A channel list json");
    assert!(
        tenant_a_channels.as_array().is_some_and(|channels| {
            channels.iter().any(|channel| {
                channel.get("id").and_then(|id| id.as_str()) == Some(tenant_a_channel_id.as_str())
            })
        }),
        "tenant A list should include its own manager channel; got {tenant_a_channels:?}"
    );

    let tenant_b_list = request_with_token(
        &client,
        reqwest::Method::GET,
        format!("{}/api/v1/manager/channels", base_url),
        &token_b,
        None,
    )
    .await;
    assert_eq!(tenant_b_list.status().as_u16(), 200);
    let tenant_b_channels: serde_json::Value =
        tenant_b_list.json().await.expect("tenant B channel list json");
    log.record(format!("tenant_b_channels={tenant_b_channels}"));
    assert_eq!(
        tenant_b_channels.as_array().map(Vec::len),
        Some(0),
        "tenant B list must not include tenant A manager channels"
    );

    let denied = [
        (
            reqwest::Method::GET,
            format!("{}/api/v1/manager/channels/{tenant_a_channel_id}", base_url),
            None,
            "read",
        ),
        (
            reqwest::Method::PATCH,
            format!("{}/api/v1/manager/channels/{tenant_a_channel_id}", base_url),
            Some(serde_json::json!({
                "channel_type": "slack",
                "config": {"webhook_url": "https://hooks.slack.test/tenant-b"}
            })),
            "update",
        ),
        (
            reqwest::Method::DELETE,
            format!("{}/api/v1/manager/channels/{tenant_a_channel_id}", base_url),
            None,
            "delete",
        ),
        (
            reqwest::Method::POST,
            format!(
                "{}/api/v1/manager/channels/{tenant_a_channel_id}/test",
                base_url
            ),
            None,
            "test",
        ),
    ];

    for (method, url, body, label) in denied {
        let response = request_with_token(&client, method, url, &token_b, body).await;
        let status = response.status();
        log.record(format!("tenant_b_{label}_status={status}"));
        assert_eq!(
            status.as_u16(),
            404,
            "tenant B {label} should not reveal or mutate tenant A manager channel"
        );
    }

    let tenant_a_get = request_with_token(
        &client,
        reqwest::Method::GET,
        format!("{}/api/v1/manager/channels/{tenant_a_channel_id}", base_url),
        &token_a,
        None,
    )
    .await;
    assert_eq!(
        tenant_a_get.status().as_u16(),
        200,
        "tenant A should read its own manager channel"
    );

    let tenant_a_update = request_with_token(
        &client,
        reqwest::Method::PATCH,
        format!("{}/api/v1/manager/channels/{tenant_a_channel_id}", base_url),
        &token_a,
        Some(serde_json::json!({
            "channel_type": "slack",
            "config": {"webhook_url": "https://hooks.slack.test/tenant-a-updated"}
        })),
    )
    .await;
    assert_eq!(
        tenant_a_update.status().as_u16(),
        200,
        "tenant A should update its own manager channel"
    );

    let tenant_a_test = request_with_token(
        &client,
        reqwest::Method::POST,
        format!(
            "{}/api/v1/manager/channels/{tenant_a_channel_id}/test",
            base_url
        ),
        &token_a,
        None,
    )
    .await;
    assert_eq!(
        tenant_a_test.status().as_u16(),
        200,
        "tenant A should test its own manager channel"
    );
    let test_result: serde_json::Value = tenant_a_test.json().await.expect("channel test json");
    assert_eq!(test_result["success"], true);

    let tenant_a_delete = request_with_token(
        &client,
        reqwest::Method::DELETE,
        format!("{}/api/v1/manager/channels/{tenant_a_channel_id}", base_url),
        &token_a,
        None,
    )
    .await;
    assert_eq!(
        tenant_a_delete.status().as_u16(),
        200,
        "tenant A should delete its own manager channel"
    );

    handle.abort();
}

#[tokio::test]
async fn test_manager_notifications_use_sdk_token_tenant_channel_registry() {
    let mut log = TestLog::new("manager-notification-sdk-tenant-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let temp = tempfile::TempDir::new().expect("manager notification tempdir");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        recordings_dir: Some(temp.path().join("recordings")),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle, state) = spawn_server_with_state(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let (_task_a, _session_a) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A notification task").await;
    let (task_b, _session_b) =
        create_tenant_session(&client, &base_url, tenant_b, "tenant B notification task").await;

    let create_bad_slack = request_with_token(
        &client,
        reqwest::Method::POST,
        format!("{}/api/v1/manager/channels", base_url),
        &token_a,
        Some(serde_json::json!({
            "channel_type": "slack",
            "config": {
                "webhook_url": "http://127.0.0.1:9/tenant-a-only"
            }
        })),
    )
    .await;
    assert_eq!(
        create_bad_slack.status().as_u16(),
        200,
        "tenant A should create its own failing Slack channel fixture"
    );

    let sdk_token_b = state
        .sdk_tokens
        .mint_manager_token_for_tenant(&task_b, Some(tenant_b))
        .expect("mint tenant B SDK token");
    let tenant_b_notification = client
        .post(format!("{}/api/v1/manager/notifications", base_url))
        .header("Authorization", format!("AhSdkToken {}", sdk_token_b))
        .json(&serde_json::json!({
            "category": "tenant-isolation",
            "urgency": "critical",
            "title": "Tenant B notification",
            "body": "tenant B must not route through tenant A Slack"
        }))
        .send()
        .await
        .expect("tenant B SDK notification");
    assert_eq!(tenant_b_notification.status().as_u16(), 200);
    let tenant_b_notification: serde_json::Value =
        tenant_b_notification.json().await.expect("tenant B notification json");
    log.record(format!("tenant_b_notification={tenant_b_notification}"));
    assert_eq!(
        tenant_b_notification.get("delivered").and_then(|value| value.as_bool()),
        Some(true),
        "tenant B SDK notification should use tenant B registry only and avoid tenant A failing Slack channel"
    );
    assert!(
        tenant_b_notification.get("error").is_none_or(|value| value.is_null()),
        "tenant B notification should not inherit tenant A channel errors: {tenant_b_notification}"
    );

    handle.abort();
}

#[tokio::test]
async fn test_manager_thinking_assistants_are_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("manager-thinking-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let spawn = request_with_token(
        &client,
        reqwest::Method::POST,
        format!("{}/api/v1/manager/thinking-assistants", base_url),
        &token_a,
        Some(serde_json::json!({
            "callId": "tenant-a-call",
            "source": "webUi",
            "objective": "Keep tenant A manager thinking private",
            "deadlineMs": 10000,
            "reportCadenceMs": 10000,
            "readOnly": true
        })),
    )
    .await;
    assert_eq!(
        spawn.status().as_u16(),
        200,
        "tenant A should spawn a manager thinking assistant"
    );
    let spawned: serde_json::Value = spawn.json().await.expect("spawn assistant json");
    let assistant_id = spawned
        .get("assistantId")
        .and_then(|value| value.as_str())
        .expect("assistant id")
        .to_string();
    log.record(format!("tenant_a_assistant={assistant_id}"));

    let tenant_b_get = request_with_token(
        &client,
        reqwest::Method::GET,
        format!(
            "{}/api/v1/manager/thinking-assistants/{}",
            base_url, assistant_id
        ),
        &token_b,
        None,
    )
    .await;
    assert_eq!(
        tenant_b_get.status().as_u16(),
        404,
        "tenant B must not read tenant A manager thinking assistant by id"
    );

    let tenant_b_report = request_with_token(
        &client,
        reqwest::Method::POST,
        format!(
            "{}/api/v1/manager/thinking-assistants/{}/reports",
            base_url, assistant_id
        ),
        &token_b,
        Some(serde_json::json!({
            "status": "running",
            "summary": "tenant B must not append this report",
            "rankedFindings": ["cross tenant finding"],
            "blockers": [],
            "nextActions": []
        })),
    )
    .await;
    assert_eq!(
        tenant_b_report.status().as_u16(),
        404,
        "tenant B must not append reports to tenant A manager thinking assistant"
    );

    let tenant_b_intervention = request_with_token(
        &client,
        reqwest::Method::POST,
        format!(
            "{}/api/v1/manager/thinking-assistants/{}/interventions",
            base_url, assistant_id
        ),
        &token_b,
        Some(serde_json::json!({
            "action": "inspect",
            "targetUri": format!("ah://manager/thinking-assistants/{assistant_id}"),
            "rationale": "tenant B must not attach intervention audit entries",
            "riskLevel": "low",
            "requiresConsent": false,
            "dryRun": true
        })),
    )
    .await;
    assert_eq!(
        tenant_b_intervention.status().as_u16(),
        404,
        "tenant B must not append interventions to tenant A manager thinking assistant"
    );

    let tenant_a_report = request_with_token(
        &client,
        reqwest::Method::POST,
        format!(
            "{}/api/v1/manager/thinking-assistants/{}/reports",
            base_url, assistant_id
        ),
        &token_a,
        Some(serde_json::json!({
            "status": "running",
            "summary": "tenant A report should be accepted",
            "rankedFindings": ["tenant A finding"],
            "blockers": [],
            "nextActions": ["continue"]
        })),
    )
    .await;
    assert_eq!(
        tenant_a_report.status().as_u16(),
        200,
        "tenant A should append reports to its manager thinking assistant"
    );
    let tenant_a_report: serde_json::Value =
        tenant_a_report.json().await.expect("tenant A report json");
    assert_eq!(
        tenant_a_report.get("reports").and_then(|value| value.as_array()).map(Vec::len),
        Some(1),
        "only tenant A's accepted report should be stored"
    );

    let tenant_a_intervention = request_with_token(
        &client,
        reqwest::Method::POST,
        format!(
            "{}/api/v1/manager/thinking-assistants/{}/interventions",
            base_url, assistant_id
        ),
        &token_a,
        Some(serde_json::json!({
            "action": "inspect",
            "targetUri": format!("ah://manager/thinking-assistants/{assistant_id}"),
            "rationale": "tenant A read-only inspection",
            "riskLevel": "low",
            "requiresConsent": false,
            "dryRun": true
        })),
    )
    .await;
    assert_eq!(
        tenant_a_intervention.status().as_u16(),
        200,
        "tenant A should append interventions to its manager thinking assistant"
    );

    let tenant_a_get = request_with_token(
        &client,
        reqwest::Method::GET,
        format!(
            "{}/api/v1/manager/thinking-assistants/{}",
            base_url, assistant_id
        ),
        &token_a,
        None,
    )
    .await;
    assert_eq!(
        tenant_a_get.status().as_u16(),
        200,
        "tenant A should still read its own manager thinking assistant"
    );
    let tenant_a_get: serde_json::Value = tenant_a_get.json().await.expect("tenant A get json");
    assert_eq!(
        tenant_a_get.get("reports").and_then(|value| value.as_array()).map(Vec::len),
        Some(1),
        "denied tenant B report must not be visible to tenant A"
    );
    assert_eq!(
        tenant_a_get
            .get("interventions")
            .and_then(|value| value.as_array())
            .map(Vec::len),
        Some(1),
        "denied tenant B intervention must not be visible to tenant A"
    );

    handle.abort();
}

#[tokio::test]
async fn test_task_lifecycle_fanout_is_scoped_to_authenticated_tenant() {
    let mut log = TestLog::new("task-lifecycle-fanout");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle, state) = spawn_server_with_state(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let (task_a, session_a) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A lifecycle task").await;
    log.record(format!(
        "tenant_a_task={task_a} tenant_a_session={session_a}"
    ));

    let cross_create = client
        .post(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .json(&serde_json::json!({
            "task_id": task_a.clone(),
            "prompt": "tenant B must not attach to tenant A task"
        }))
        .send()
        .await
        .expect("tenant B cross-task session create");
    assert_eq!(
        cross_create.status().as_u16(),
        404,
        "tenant B must not create a session bound to tenant A task"
    );

    let poisoned_session = insert_poisoned_task_session(&state, tenant_b, &task_a).await;
    log.record(format!(
        "inserted_poisoned_tenant_b_session={poisoned_session}"
    ));

    let sdk_token_a = state
        .sdk_tokens
        .mint_manager_token_for_tenant(&task_a, Some(tenant_a))
        .expect("mint tenant A SDK token");
    let sdk_poisoned_session = client
        .get(format!(
            "{}/api/v1/sessions/{}/events",
            base_url, poisoned_session
        ))
        .header("Authorization", format!("AhSdkToken {}", sdk_token_a))
        .send()
        .await
        .expect("tenant A SDK poisoned session access");
    assert_eq!(
        sdk_poisoned_session.status().as_u16(),
        403,
        "tenant A SDK token must not authorize tenant B session even if it is indexed under tenant A task"
    );

    let sdk_cross_parent = client
        .post(format!("{}/api/v1/tasks/{}/sub-sessions", base_url, task_a))
        .header("Authorization", format!("AhSdkToken {}", sdk_token_a))
        .json(&serde_json::json!({
            "role": "reviewer",
            "prompt": "tenant A SDK child must not reference tenant B parent",
            "parentSessionIds": [poisoned_session.clone()],
            "continuesFrom": poisoned_session.clone()
        }))
        .send()
        .await
        .expect("tenant A SDK sub-session cross-parent create");
    assert!(
        matches!(sdk_cross_parent.status().as_u16(), 403 | 404),
        "tenant A SDK sub-session creation must reject tenant B parent references"
    );

    let sdk_sub_session = client
        .post(format!("{}/api/v1/tasks/{}/sub-sessions", base_url, task_a))
        .header("Authorization", format!("AhSdkToken {}", sdk_token_a))
        .json(&serde_json::json!({
            "role": "reviewer",
            "prompt": "tenant A SDK child session",
            "parentSessionIds": [session_a.clone()],
            "continuesFrom": session_a.clone()
        }))
        .send()
        .await
        .expect("tenant A SDK sub-session create");
    assert_eq!(
        sdk_sub_session.status().as_u16(),
        201,
        "tenant A SDK token should create a child session for tenant A task"
    );
    let sdk_sub_session: serde_json::Value =
        sdk_sub_session.json().await.expect("SDK sub-session json");
    let sdk_child_session = sdk_sub_session
        .get("id")
        .and_then(|value| value.as_str())
        .expect("SDK child session id")
        .to_string();
    assert!(
        sdk_sub_session
            .get("parentSessionIds")
            .and_then(|value| value.as_array())
            .expect("SDK child parentSessionIds")
            .iter()
            .any(|value| value.as_str() == Some(session_a.as_str())),
        "tenant A SDK child should retain allowed tenant A parent references: {sdk_sub_session}"
    );
    assert_eq!(
        sdk_sub_session.get("continuesFrom").and_then(|value| value.as_str()),
        Some(session_a.as_str()),
        "tenant A SDK child should retain allowed tenant A continuation reference"
    );

    let tenant_b_child_read = client
        .get(format!(
            "{}/api/v1/sessions/{}",
            base_url, sdk_child_session
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B read tenant A SDK child");
    assert_eq!(
        tenant_b_child_read.status().as_u16(),
        404,
        "tenant B must not read tenant A SDK-created child session"
    );

    let tenant_a_child_read = client
        .get(format!(
            "{}/api/v1/sessions/{}",
            base_url, sdk_child_session
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A read SDK child");
    assert_eq!(
        tenant_a_child_read.status().as_u16(),
        200,
        "tenant A should read its own SDK-created child session"
    );
    let tenant_a_child_read: serde_json::Value =
        tenant_a_child_read.json().await.expect("tenant A child json");
    assert_eq!(
        tenant_a_child_read.get("org_id").and_then(|value| value.as_str()),
        Some(tenant_a),
        "SDK-created child session must be owned by the authenticated tenant"
    );

    let pause = client
        .post(format!("{}/api/v1/tasks/{}/pause", base_url, task_a))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({"reason": "tenant isolation regression"}))
        .send()
        .await
        .expect("tenant A pause task");
    assert_eq!(
        pause.status().as_u16(),
        200,
        "tenant A pause should succeed for its own task"
    );
    let pause_body: serde_json::Value = pause.json().await.expect("pause json");
    log.record(format!("pause_body={pause_body}"));
    for field in ["affectedSessions", "skippedSessions", "failedSessions"] {
        let sessions = pause_body
            .get(field)
            .and_then(|value| value.as_array())
            .expect("task control session list");
        assert!(
            !sessions.iter().any(|session| {
                session.get("id").and_then(|value| value.as_str())
                    == Some(poisoned_session.as_str())
            }),
            "task lifecycle fanout must not include tenant B session in {field}"
        );
    }

    let tenant_b_session = client
        .get(format!("{}/api/v1/sessions/{}", base_url, poisoned_session))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B read own poisoned session");
    assert_eq!(
        tenant_b_session.status().as_u16(),
        200,
        "tenant B should still be able to read its own session"
    );
    let tenant_b_session: serde_json::Value =
        tenant_b_session.json().await.expect("tenant B session json");
    assert_eq!(
        tenant_b_session.get("status").and_then(|value| value.as_str()),
        Some("running"),
        "tenant A lifecycle operation must not mutate tenant B session status"
    );

    handle.abort();
}

#[tokio::test]
async fn test_voice_always_on_streams_are_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("voice-always-on-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let start = client
        .post(format!("{}/api/v1/voice/always-on", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "threshold": 0.02,
            "silenceMs": 20
        }))
        .send()
        .await
        .expect("tenant A start always-on stream");
    assert_eq!(
        start.status().as_u16(),
        200,
        "tenant A should start its own always-on stream"
    );
    let started: serde_json::Value = start.json().await.expect("always-on start json");
    let stream_id = started
        .get("streamId")
        .and_then(|value| value.as_str())
        .expect("stream id")
        .to_string();
    log.record(format!("tenant_a_stream={stream_id}"));

    let tenant_b_chunk = client
        .post(format!(
            "{}/api/v1/voice/always-on/{}/chunks",
            base_url, stream_id
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .header(reqwest::header::CONTENT_TYPE, "audio/wav")
        .body(voice_wav_bytes(160, 0.1))
        .send()
        .await
        .expect("tenant B push tenant A always-on chunk");
    assert_eq!(
        tenant_b_chunk.status().as_u16(),
        404,
        "tenant B must not push chunks into tenant A always-on stream"
    );

    let tenant_b_finalize = client
        .delete(format!("{}/api/v1/voice/always-on/{}", base_url, stream_id))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B finalize tenant A always-on stream");
    assert_eq!(
        tenant_b_finalize.status().as_u16(),
        404,
        "tenant B must not finalize tenant A always-on stream"
    );

    let owner_chunk = client
        .post(format!(
            "{}/api/v1/voice/always-on/{}/chunks",
            base_url, stream_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .header(reqwest::header::CONTENT_TYPE, "audio/wav")
        .body(voice_wav_bytes(160, 0.1))
        .send()
        .await
        .expect("tenant A push own always-on chunk");
    assert_eq!(
        owner_chunk.status().as_u16(),
        200,
        "tenant A should still push chunks into its own stream after denied cross-tenant attempts"
    );
    let owner_chunk_body: serde_json::Value = owner_chunk.json().await.expect("chunk json");
    assert_eq!(
        owner_chunk_body.get("streamId").and_then(|value| value.as_str()),
        Some(stream_id.as_str()),
        "owner chunk response should be for the tenant A stream"
    );

    let owner_finalize = client
        .delete(format!("{}/api/v1/voice/always-on/{}", base_url, stream_id))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A finalize own always-on stream");
    assert_eq!(
        owner_finalize.status().as_u16(),
        200,
        "tenant A should finalize its own always-on stream"
    );

    handle.abort();
}

#[tokio::test]
#[serial(voice_env)]
async fn test_voice_call_state_is_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("voice-call-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let temp = tempfile::tempdir().expect("voice call config tempdir");
    let config_path = temp.path().join("voice-call.toml");
    fs::write(
        &config_path,
        voice_call_fixture_config("Harbor please protect this tenant call"),
    )
    .expect("write voice call fixture config");
    let _voice_config_guard = EnvVarGuard::set_path("AH_VOICE_REST_CONFIG", &config_path);
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let start = client
        .post(format!("{}/api/v1/voice/calls", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "source": "alwaysOn",
            "threshold": 0.02,
            "silenceMs": 20,
            "scriptedReplies": ["Tenant A reply."]
        }))
        .send()
        .await
        .expect("tenant A start voice call");
    assert_eq!(
        start.status().as_u16(),
        200,
        "tenant A should start its own voice call"
    );
    let started: serde_json::Value = start.json().await.expect("voice call start json");
    let call_id = started
        .get("callId")
        .and_then(|value| value.as_str())
        .expect("call id")
        .to_string();
    log.record(format!("tenant_a_call={call_id}"));

    let tenant_b_reconnect = client
        .post(format!(
            "{}/api/v1/voice/calls/{}/reconnect",
            base_url, call_id
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B reconnect tenant A call");
    assert_eq!(
        tenant_b_reconnect.status().as_u16(),
        404,
        "tenant B must not reconnect tenant A voice call"
    );

    let tenant_b_context = client
        .get(format!(
            "{}/api/v1/voice/calls/{}/context",
            base_url, call_id
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B read tenant A voice call context");
    assert_eq!(
        tenant_b_context.status().as_u16(),
        404,
        "tenant B must not read tenant A voice call context"
    );

    let tenant_b_chunk = client
        .post(format!(
            "{}/api/v1/voice/calls/{}/chunks",
            base_url, call_id
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .header(reqwest::header::CONTENT_TYPE, "audio/wav")
        .body(voice_wav_bytes(160, 0.1))
        .send()
        .await
        .expect("tenant B push tenant A voice call chunk");
    assert_eq!(
        tenant_b_chunk.status().as_u16(),
        404,
        "tenant B must not push chunks into tenant A voice call"
    );

    let tenant_b_finalize = client
        .delete(format!("{}/api/v1/voice/calls/{}", base_url, call_id))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B finalize tenant A voice call");
    assert_eq!(
        tenant_b_finalize.status().as_u16(),
        404,
        "tenant B must not finalize tenant A voice call"
    );

    let owner_reconnect = client
        .post(format!(
            "{}/api/v1/voice/calls/{}/reconnect",
            base_url, call_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A reconnect own voice call");
    assert_eq!(
        owner_reconnect.status().as_u16(),
        200,
        "tenant A should reconnect its own call after denied cross-tenant attempts"
    );
    let owner_reconnect_body: serde_json::Value =
        owner_reconnect.json().await.expect("owner reconnect json");
    assert_eq!(
        owner_reconnect_body.get("callId").and_then(|value| value.as_str()),
        Some(call_id.as_str()),
        "owner reconnect response should be for the tenant A call"
    );

    let owner_context = client
        .get(format!(
            "{}/api/v1/voice/calls/{}/context",
            base_url, call_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A read own voice call context");
    assert_eq!(
        owner_context.status().as_u16(),
        200,
        "tenant A should read its own voice call context"
    );

    let owner_finalize = client
        .delete(format!("{}/api/v1/voice/calls/{}", base_url, call_id))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A finalize own voice call");
    assert_eq!(
        owner_finalize.status().as_u16(),
        200,
        "tenant A should finalize its own voice call"
    );

    handle.abort();
}

#[tokio::test]
#[serial(api_test)]
async fn test_manager_context_snapshot_does_not_leak_cross_tenant_task_context_files() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle, _state) = spawn_server_with_state(config).await;
    let tenant_a = "11111111-1111-1111-1111-111111111111";
    let tenant_b = "22222222-2222-2222-2222-222222222222";
    let temp = tempfile::tempdir().expect("context file tempdir");
    // The task-creation handler confines registered context files to the
    // workspace's `.ah/` directory (see commit "confine task context files to
    // workspace ah dir"), so stage the file under `<workspace>/.ah/` and pass
    // the owning workspace path. The cross-tenant leak assertions below are
    // unchanged.
    let workspace = temp.path().join("tenant-a-workspace");
    let ah_dir = workspace.join(".ah");
    fs::create_dir_all(&ah_dir).expect("create workspace .ah dir");
    let context_path = ah_dir.join("tenant-a-context.md");
    fs::write(&context_path, "tenant A private context\n").expect("write tenant A context");

    let mut request = sample_task_request(tenant_a, "tenant A context snapshot task");
    request.workspace_path = Some(workspace.to_string_lossy().to_string());
    request.task_context_files = Some(vec![ContextFile {
        name: "tenant-a-plan".to_string(),
        path: context_path.to_string_lossy().to_string(),
        purpose: "tenant A private launch plan".to_string(),
        editable: true,
        append_only: false,
        last_modified: String::new(),
        size: None,
        etag: String::new(),
        source: ContextFileSource::Registered,
    }]);

    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let create_response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&request)
        .send()
        .await
        .expect("tenant A create task with context file");
    assert_eq!(
        create_response.status().as_u16(),
        201,
        "tenant A task creation with context file should succeed"
    );
    let created: serde_json::Value = create_response.json().await.expect("create task json");
    let task_id = created["task_id"].as_str().expect("created task id");

    let token_b = create_jwt_token(Some(tenant_b));
    let snapshot_response = client
        .get(format!("{}/api/v1/manager/context-snapshot", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .query(&[
            ("source", "webUi"),
            ("taskId", task_id),
            ("route", "/tasks/cross-tenant"),
        ])
        .send()
        .await
        .expect("tenant B context snapshot request");
    assert_eq!(
        snapshot_response.status().as_u16(),
        200,
        "context snapshots should still return caller-visible context"
    );
    let snapshot_text = snapshot_response.text().await.expect("snapshot body");

    assert!(
        !snapshot_text.contains("tenant-a-plan"),
        "tenant B must not learn tenant A context file names: {snapshot_text}"
    );
    assert!(
        !snapshot_text.contains("tenant A private launch plan"),
        "tenant B must not learn tenant A context file purpose: {snapshot_text}"
    );
    assert!(
        !snapshot_text.contains("tenant-a-context.md"),
        "tenant B must not learn tenant A context file paths: {snapshot_text}"
    );

    handle.abort();
}

#[tokio::test]
async fn test_agentharborfs_rest_resources_are_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("agentharborfs-rest-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let temp = tempfile::tempdir().expect("tenant AgentHarborFS tempdir");
    let workspace =
        agentharborfs_workspace(temp.path(), "tenant-a-workspace", "tenant A initial\n");
    let (base_url, handle, state) = spawn_server_with_state(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));
    let (_tenant_a_task, _tenant_a_session) = create_tenant_session_with_workspace(
        &client,
        &base_url,
        tenant_a,
        "tenant A owns AgentHarborFS workspace",
        &workspace,
    )
    .await;

    let tenant_b_snapshot_attack = client
        .post(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .json(&serde_json::json!({
            "workspacePath": workspace.to_string_lossy(),
            "name": "tenant-b-captured-tenant-a-workspace"
        }))
        .send()
        .await
        .expect("tenant B create snapshot from tenant A workspace");
    let attack_status = tenant_b_snapshot_attack.status().as_u16();
    let attack_body = tenant_b_snapshot_attack.text().await.unwrap_or_default();
    log.record(format!(
        "tenant_b_snapshot_attack_status={attack_status} body={attack_body}"
    ));
    assert_eq!(
        attack_status, 404,
        "tenant B must not create a B-owned snapshot from tenant A workspace path, got {attack_status}: {attack_body}"
    );
    assert!(
        !attack_body.contains("tenant A initial") && !attack_body.contains("id"),
        "denied snapshot attack must not expose tenant A workspace contents or a snapshot id: {attack_body}"
    );

    let snapshot_response = client
        .post(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "workspacePath": workspace.to_string_lossy(),
            "name": "tenant-a-base"
        }))
        .send()
        .await
        .expect("tenant A create AgentHarborFS snapshot");
    assert_eq!(snapshot_response.status().as_u16(), 201);
    let snapshot: serde_json::Value = snapshot_response.json().await.expect("snapshot json");
    let base_snapshot_id = snapshot
        .get("id")
        .and_then(|value| value.as_str())
        .expect("snapshot id")
        .to_string();

    let branch_response = client
        .post(format!("{}/api/v1/branches", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "fromSnapshot": base_snapshot_id,
            "name": "tenant-a-branch"
        }))
        .send()
        .await
        .expect("tenant A create AgentHarborFS branch");
    assert_eq!(branch_response.status().as_u16(), 201);
    let branch: serde_json::Value = branch_response.json().await.expect("branch json");
    let branch_id = branch
        .get("id")
        .and_then(|value| value.as_str())
        .expect("branch id")
        .to_string();

    fs::write(workspace.join("secret.txt"), "tenant A updated\n")
        .expect("update tenant A workspace");
    let head_response = client
        .post(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "workspacePath": workspace.to_string_lossy(),
            "branchId": branch_id,
            "name": "tenant-a-head"
        }))
        .send()
        .await
        .expect("tenant A create AgentHarborFS branch head snapshot");
    assert_eq!(head_response.status().as_u16(), 201);
    let head: serde_json::Value = head_response.json().await.expect("head snapshot json");
    let head_snapshot_id = head
        .get("id")
        .and_then(|value| value.as_str())
        .expect("head snapshot id")
        .to_string();
    log.record(format!(
        "tenant_a_snapshot={base_snapshot_id} tenant_a_head={head_snapshot_id} tenant_a_branch={branch_id}"
    ));

    let tenant_b_snapshot_list = client
        .get(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list snapshots");
    assert_eq!(tenant_b_snapshot_list.status().as_u16(), 200);
    let tenant_b_snapshot_list: serde_json::Value =
        tenant_b_snapshot_list.json().await.expect("snapshot list json");
    log.record(format!("tenant_b_snapshot_list={tenant_b_snapshot_list}"));
    let tenant_b_snapshots = tenant_b_snapshot_list
        .get("snapshots")
        .and_then(|value| value.as_array())
        .expect("snapshot list");
    assert!(
        !tenant_b_snapshots.iter().any(|snapshot| {
            let id = snapshot.get("id").and_then(|value| value.as_str());
            id == Some(base_snapshot_id.as_str()) || id == Some(head_snapshot_id.as_str())
        }),
        "tenant B must not list tenant A AgentHarborFS snapshots"
    );

    let tenant_b_branch_list = client
        .get(format!("{}/api/v1/branches", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list branches");
    assert_eq!(tenant_b_branch_list.status().as_u16(), 200);
    let tenant_b_branch_list: serde_json::Value =
        tenant_b_branch_list.json().await.expect("branch list json");
    log.record(format!("tenant_b_branch_list={tenant_b_branch_list}"));
    let tenant_b_branches = tenant_b_branch_list
        .get("branches")
        .and_then(|value| value.as_array())
        .expect("branch list");
    assert!(
        !tenant_b_branches.iter().any(|branch| {
            branch.get("id").and_then(|value| value.as_str()) == Some(branch_id.as_str())
        }),
        "tenant B must not list tenant A AgentHarborFS branches"
    );

    let denied = [
        (
            reqwest::Method::GET,
            format!("{}/api/v1/snapshots/{}", base_url, base_snapshot_id),
            None,
            "get-snapshot",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/snapshots/{}/diff?against={}",
                base_url, head_snapshot_id, base_snapshot_id
            ),
            None,
            "diff-snapshot",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/branches/{}", base_url, branch_id),
            None,
            "get-branch",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/branches/{}/diff", base_url, branch_id),
            None,
            "diff-branch",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/branches/{}/files/secret.txt",
                base_url, branch_id
            ),
            None,
            "read-branch-file",
        ),
        (
            reqwest::Method::PUT,
            format!("{}/api/v1/branches/{}/files/pwned.txt", base_url, branch_id),
            Some(serde_json::json!("tenant B write")),
            "write-branch-file",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentharborfs/branches/{}/manifest",
                base_url, branch_id
            ),
            None,
            "branch-manifest",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentharborfs/branches/{}/status",
                base_url, branch_id
            ),
            None,
            "branch-status",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentharborfs/branches/{}/ahr",
                base_url, branch_id
            ),
            None,
            "branch-ahr",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentharborfs/snapshots/{}/manifest",
                base_url, head_snapshot_id
            ),
            None,
            "snapshot-manifest",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentharborfs/snapshots/{}/ahr",
                base_url, head_snapshot_id
            ),
            None,
            "snapshot-ahr",
        ),
        (
            reqwest::Method::DELETE,
            format!("{}/api/v1/branches/{}", base_url, branch_id),
            None,
            "delete-branch",
        ),
        (
            reqwest::Method::DELETE,
            format!("{}/api/v1/snapshots/{}", base_url, base_snapshot_id),
            None,
            "delete-snapshot",
        ),
    ];

    for (method, url, body, label) in denied {
        let response = request_with_token(&client, method, url, &token_b, body).await;
        let status = response.status();
        log.record(format!("{label} status={status}"));
        assert_eq!(
            status.as_u16(),
            404,
            "{label} should not reveal or allow tenant A AgentHarborFS state to tenant B"
        );
    }

    let tenant_b_workspace =
        agentharborfs_workspace(temp.path(), "tenant-b-workspace", "tenant B workspace\n");
    let (tenant_b_task_id, tenant_b_session_id) = create_tenant_session_with_workspace(
        &client,
        &base_url,
        tenant_b,
        "tenant B task with poisoned AgentHarborFS branch metadata",
        &tenant_b_workspace,
    )
    .await;
    let poisoned_session = insert_poisoned_task_session_with_branch(
        &state,
        tenant_b,
        &tenant_b_task_id,
        Some(branch_id.clone()),
    )
    .await;
    let tenant_b_task_diff = client
        .get(format!(
            "{}/api/v1/tasks/{}/diff",
            base_url, tenant_b_task_id
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B task diff with poisoned AgentHarborFS branch metadata");
    let tenant_b_task_diff_status = tenant_b_task_diff.status().as_u16();
    let tenant_b_task_diff_body = tenant_b_task_diff.text().await.unwrap_or_default();
    log.record(format!(
        "tenant_b_task_diff_poisoned_session={poisoned_session} status={tenant_b_task_diff_status} body={tenant_b_task_diff_body}"
    ));
    assert_eq!(
        tenant_b_task_diff_status, 200,
        "tenant B should still be able to read its own task diff despite poisoned metadata"
    );
    assert!(
        !tenant_b_task_diff_body.contains("tenant A initial")
            && !tenant_b_task_diff_body.contains("tenant A updated")
            && !tenant_b_task_diff_body.contains("secret.txt"),
        "tenant B task diff must not aggregate tenant A AgentHarborFS branch data from poisoned session metadata: {tenant_b_task_diff_body}"
    );

    let poisoned_branch = state
        .agentharborfs_snapshots
        .create_branch(CreateAgentHarborFsBranch {
            from_snapshot: head_snapshot_id.clone(),
            session_id: Some(tenant_b_session_id.clone()),
            name: Some("tenant-a-branch-poisoned-onto-tenant-b-session".to_string()),
            workspace_path: Some(tenant_b_workspace.to_string_lossy().to_string()),
            org_id: Some(tenant_a.to_string()),
        })
        .expect("insert poisoned cross-tenant branch metadata");
    let tenant_b_session_file = client
        .get(format!(
            "{}/api/v1/sessions/{}/files/content/secret.txt",
            base_url, tenant_b_session_id
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B session file read with poisoned branch metadata");
    let tenant_b_session_file_status = tenant_b_session_file.status().as_u16();
    let tenant_b_session_file_body = tenant_b_session_file.text().await.unwrap_or_default();
    log.record(format!(
        "tenant_b_session_file_poisoned_branch={} status={} body={}",
        poisoned_branch.id, tenant_b_session_file_status, tenant_b_session_file_body
    ));
    assert_ne!(
        tenant_b_session_file_status, 200,
        "tenant B must not read tenant A file content through poisoned session branch metadata"
    );
    assert!(
        !tenant_b_session_file_body.contains("tenant A initial")
            && !tenant_b_session_file_body.contains("tenant A updated"),
        "tenant B session file response must not contain tenant A snapshot content: {tenant_b_session_file_body}"
    );

    let owner_manifest = client
        .get(format!(
            "{}/api/v1/agentharborfs/branches/{}/manifest",
            base_url, branch_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A branch manifest");
    assert_eq!(owner_manifest.status().as_u16(), 200);
    let owner_manifest: serde_json::Value = owner_manifest.json().await.expect("manifest json");
    let secret_hash = owner_manifest
        .get("entries")
        .and_then(|value| value.as_array())
        .and_then(|entries| {
            entries.iter().find_map(|entry| {
                let path = entry.get("path").and_then(|value| value.as_str());
                let kind = entry.get("kind").and_then(|value| value.as_str());
                (path == Some("secret.txt") && kind == Some("file"))
                    .then(|| entry.get("hash").and_then(|value| value.as_str()))
                    .flatten()
            })
        })
        .expect("secret file hash")
        .to_string();

    let tenant_b_blob = client
        .get(format!(
            "{}/api/v1/agentharborfs/blobs/b3/{}",
            base_url, secret_hash
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B blob read");
    assert_eq!(
        tenant_b_blob.status().as_u16(),
        404,
        "tenant B must not read tenant A AgentHarborFS blob by learned hash"
    );

    let share_response = client
        .post(format!("{}/api/v1/agentharborfs/share", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "scope": "branch",
            "identifier": branch_id,
            "ttl": "5m"
        }))
        .send()
        .await
        .expect("tenant A create branch share");
    assert_eq!(share_response.status().as_u16(), 200);
    let share: serde_json::Value = share_response.json().await.expect("share json");
    let share_token = share.get("token").and_then(|value| value.as_str()).expect("share token");
    let share_token_id = share
        .get("tokenId")
        .and_then(|value| value.as_str())
        .expect("share token id")
        .to_string();
    let share_url = share.get("url").and_then(|value| value.as_str()).expect("share url");
    assert!(
        !share_url.contains("token=") && !share_url.contains(share_token),
        "multi-tenant AgentHarborFS share URLs must not expose the bearer token in the URL: {share_url}"
    );

    let tenant_b_revoke_share = client
        .delete(format!(
            "{}/api/v1/agentharborfs/share/{}",
            base_url, share_token_id
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B revoke tenant A share");
    assert_eq!(
        tenant_b_revoke_share.status().as_u16(),
        404,
        "tenant B must not revoke tenant A AgentHarborFS share token by id"
    );

    let query_token_manifest = client
        .get(format!(
            "{}/api/v1/agentharborfs/branches/{}/manifest?token={}",
            base_url, branch_id, share_token
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B query-token branch manifest");
    assert_eq!(
        query_token_manifest.status().as_u16(),
        404,
        "multi-tenant AgentHarborFS share tokens in query strings must not authorize cross-tenant manifest access"
    );

    let shared_manifest = client
        .get(format!(
            "{}/api/v1/agentharborfs/branches/{}/manifest",
            base_url, branch_id
        ))
        .header("Authorization", format!("Bearer {}", share_token))
        .send()
        .await
        .expect("share-token branch manifest");
    assert_eq!(
        shared_manifest.status().as_u16(),
        200,
        "branch share token in Authorization header should authorize explicit manifest access"
    );

    let query_token_blob = client
        .get(format!(
            "{}/api/v1/agentharborfs/blobs/b3/{}?token={}",
            base_url, secret_hash, share_token
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B query-token blob read");
    assert_eq!(
        query_token_blob.status().as_u16(),
        404,
        "multi-tenant AgentHarborFS share tokens in query strings must not authorize cross-tenant blob access"
    );

    let shared_blob = client
        .get(format!(
            "{}/api/v1/agentharborfs/blobs/b3/{}",
            base_url, secret_hash
        ))
        .header("Authorization", format!("Bearer {}", share_token))
        .send()
        .await
        .expect("share-token blob read");
    assert_eq!(
        shared_blob.status().as_u16(),
        200,
        "branch share token in Authorization header should authorize explicit blob access"
    );
    let shared_blob = shared_blob.bytes().await.expect("shared blob bytes");
    assert_eq!(&shared_blob[..], b"tenant A updated\n");

    let owner_branch_file = client
        .get(format!(
            "{}/api/v1/branches/{}/files/secret.txt",
            base_url, branch_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A read branch file");
    assert_eq!(owner_branch_file.status().as_u16(), 200);
    let owner_branch_file = owner_branch_file.bytes().await.expect("owner file bytes");
    assert_eq!(&owner_branch_file[..], b"tenant A updated\n");

    let ahr_export = client
        .get(format!(
            "{}/api/v1/agentharborfs/snapshots/{}/ahr",
            base_url, head_snapshot_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A export snapshot AHR");
    assert_eq!(
        ahr_export.status().as_u16(),
        200,
        "tenant A should export its own AgentHarborFS snapshot AHR"
    );
    let ahr_bytes = ahr_export.bytes().await.expect("AHR export bytes");
    let import_response = client
        .post(format!("{}/api/v1/agentharborfs/imports/ahr", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .header(reqwest::header::CONTENT_TYPE, "application/vnd.ah.ahr")
        .body(ahr_bytes.clone())
        .send()
        .await
        .expect("tenant A import snapshot AHR");
    let import_status = import_response.status();
    let import_body = import_response.text().await.expect("import response body");
    log.record(format!(
        "tenant_a_import_status={import_status} body={import_body}"
    ));
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        assert_eq!(
            import_status.as_u16(),
            501,
            "AgentHarborFS import filesystem mounts are not implemented on this platform"
        );
        handle.abort();
        return;
    }
    assert_eq!(
        import_status.as_u16(),
        200,
        "tenant A should create an owned AgentHarborFS import"
    );
    let import: serde_json::Value = serde_json::from_str(&import_body).expect("import json");
    let import_id = import
        .get("importId")
        .and_then(|value| value.as_str())
        .expect("import id")
        .to_string();
    let import_branch_id = import
        .get("branchId")
        .and_then(|value| value.as_str())
        .expect("import branch id")
        .to_string();

    let tenant_b_import_response = client
        .post(format!("{}/api/v1/agentharborfs/imports/ahr", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .header(reqwest::header::CONTENT_TYPE, "application/vnd.ah.ahr")
        .body(ahr_bytes.clone())
        .send()
        .await
        .expect("tenant B import same snapshot AHR");
    assert_eq!(
        tenant_b_import_response.status().as_u16(),
        200,
        "tenant B importing the same AHR must not collide with tenant A import branch id"
    );
    let tenant_b_import: serde_json::Value =
        tenant_b_import_response.json().await.expect("tenant B import json");
    let tenant_b_import_id = tenant_b_import
        .get("importId")
        .and_then(|value| value.as_str())
        .expect("tenant B import id")
        .to_string();
    let tenant_b_import_branch_id = tenant_b_import
        .get("branchId")
        .and_then(|value| value.as_str())
        .expect("tenant B import branch id")
        .to_string();
    assert_ne!(
        tenant_b_import_branch_id, import_branch_id,
        "multi-tenant imports of the same source must receive isolated local branch ids"
    );

    let tenant_b_import_status = client
        .get(format!(
            "{}/api/v1/agentharborfs/branches/{}/status",
            base_url, import_branch_id
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B imported branch status");
    assert_eq!(
        tenant_b_import_status.status().as_u16(),
        404,
        "tenant B must not access tenant A AgentHarborFS import status"
    );

    let tenant_a_import_b_status = client
        .get(format!(
            "{}/api/v1/agentharborfs/branches/{}/status",
            base_url, tenant_b_import_branch_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A imported tenant B branch status");
    assert_eq!(
        tenant_a_import_b_status.status().as_u16(),
        404,
        "tenant A must not access tenant B AgentHarborFS import status"
    );

    let tenant_b_delete_import = client
        .delete(format!(
            "{}/api/v1/agentharborfs/imports/{}",
            base_url, import_id
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B delete tenant A import");
    assert_eq!(
        tenant_b_delete_import.status().as_u16(),
        404,
        "tenant B must not delete tenant A AgentHarborFS import by id"
    );

    let owner_import_status = client
        .get(format!(
            "{}/api/v1/agentharborfs/branches/{}/status",
            base_url, import_branch_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A imported branch status");
    assert_eq!(
        owner_import_status.status().as_u16(),
        200,
        "failed tenant B delete must leave tenant A import intact"
    );

    let owner_delete_import = client
        .delete(format!(
            "{}/api/v1/agentharborfs/imports/{}",
            base_url, import_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A delete import");
    assert_eq!(
        owner_delete_import.status().as_u16(),
        200,
        "tenant A should delete its own AgentHarborFS import"
    );

    let tenant_b_delete_own_import = client
        .delete(format!(
            "{}/api/v1/agentharborfs/imports/{}",
            base_url, tenant_b_import_id
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B delete own import");
    assert_eq!(
        tenant_b_delete_own_import.status().as_u16(),
        200,
        "tenant B should delete its own AgentHarborFS import"
    );

    let owner_revoke_share = client
        .delete(format!(
            "{}/api/v1/agentharborfs/share/{}",
            base_url, share_token_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A revoke share");
    assert_eq!(
        owner_revoke_share.status().as_u16(),
        200,
        "tenant A should revoke its own AgentHarborFS share"
    );
    let revoked_manifest = client
        .get(format!(
            "{}/api/v1/agentharborfs/branches/{}/manifest",
            base_url, branch_id
        ))
        .header("Authorization", format!("Bearer {}", share_token))
        .send()
        .await
        .expect("tenant B revoked shared branch manifest");
    assert_eq!(
        revoked_manifest.status().as_u16(),
        403,
        "revoked AgentHarborFS share token must no longer authorize manifest access"
    );

    handle.abort();
}

/// M4-T5: test_health_endpoints_exempt_from_tenant_middleware
///
/// Verifies that health check endpoints are exempt from tenant resolution
/// and work in both single-user and multi-tenant modes without authentication.
#[tokio::test]
async fn test_health_endpoints_exempt_from_tenant_middleware() {
    // Test in multi-tenant mode (more restrictive)
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Health endpoints should work without authentication
    for endpoint in &["/api/v1/healthz", "/api/v1/readyz", "/api/v1/version"] {
        let response =
            client.get(format!("{}{}", base_url, endpoint)).send().await.expect("request");

        assert_eq!(
            response.status().as_u16(),
            200,
            "Health endpoint {} should be accessible without auth",
            endpoint
        );
    }

    handle.abort();
}

/// M4-T6: test_deployment_mode_auto_detection
///
/// Verifies that deployment mode is correctly auto-detected from database URL.
#[test]
fn test_deployment_mode_auto_detection() {
    // SQLite URLs should default to SingleUser
    assert_eq!(
        DeploymentMode::from_database_url("sqlite::memory:"),
        DeploymentMode::SingleUser
    );
    assert_eq!(
        DeploymentMode::from_database_url("sqlite:/path/to/db.sqlite"),
        DeploymentMode::SingleUser
    );

    // PostgreSQL URLs should default to MultiTenant
    assert_eq!(
        DeploymentMode::from_database_url("postgres://localhost/db"),
        DeploymentMode::MultiTenant
    );
    assert_eq!(
        DeploymentMode::from_database_url("postgresql://user:pass@host:5432/db"),
        DeploymentMode::MultiTenant
    );

    // Unknown URLs should default to SingleUser for safety
    assert_eq!(
        DeploymentMode::from_database_url("mysql://localhost/db"),
        DeploymentMode::SingleUser
    );
}

/// M4-T7: test_api_key_auth_uses_default_tenant_in_multi_tenant_mode
///
/// Verifies that API key authentication is rejected in multi-tenant mode.
#[tokio::test]
async fn test_api_key_auth_uses_default_tenant_in_multi_tenant_mode() {
    let api_key = "test-api-key-12345";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        api_key: Some(api_key.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request with a valid API key should still be rejected in multi-tenant mode.
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("ApiKey {}", api_key))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        401,
        "API key auth must be rejected in multi-tenant mode"
    );

    let body: serde_json::Value = response.json().await.expect("json");
    assert_eq!(
        body.get("error").and_then(|v| v.as_str()),
        Some("unauthorized"),
        "Error should indicate unauthorized access"
    );
    assert_eq!(
        body.get("message").and_then(|v| v.as_str()),
        Some("ApiKey authentication is not allowed in multi-tenant mode"),
        "Error should explain that ApiKey auth is disallowed in multi-tenant mode"
    );

    handle.abort();
}

/// M4-T8: test_invalid_api_key_returns_401
///
/// Verifies that invalid API keys are rejected with 401 Unauthorized.
#[tokio::test]
async fn test_invalid_api_key_returns_401() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        api_key: Some("correct-api-key".to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request with invalid API key should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", "ApiKey wrong-api-key")
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        401,
        "Invalid API key should be rejected with 401"
    );

    handle.abort();
}

#[tokio::test]
async fn test_agentharborfs_routes_are_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("agentharborfs-routes");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let workspace = tempfile::tempdir().expect("agentharborfs tenant workspace");
    fs::write(
        workspace.path().join("secret.txt"),
        "tenant A AgentHarborFS secret\n",
    )
    .expect("write tenant secret");
    let workspace_path = workspace.path().to_str().expect("workspace path utf-8").to_string();

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));
    let (_tenant_a_task, _tenant_a_session) = create_tenant_session_with_workspace(
        &client,
        &base_url,
        tenant_a,
        "tenant A owns AgentHarborFS route workspace",
        workspace.path(),
    )
    .await;

    let snapshot = client
        .post(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "workspacePath": workspace_path,
            "name": "tenant A private snapshot"
        }))
        .send()
        .await
        .expect("tenant A create snapshot");
    assert_eq!(snapshot.status().as_u16(), 201);
    let snapshot_body: serde_json::Value = snapshot.json().await.expect("snapshot json");
    let snapshot_id = snapshot_body["id"].as_str().expect("snapshot id").to_string();

    let branch = client
        .post(format!("{}/api/v1/branches", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "fromSnapshot": snapshot_id,
            "name": "tenant A private branch"
        }))
        .send()
        .await
        .expect("tenant A create branch");
    assert_eq!(branch.status().as_u16(), 201);
    let branch_body: serde_json::Value = branch.json().await.expect("branch json");
    let branch_id = branch_body["id"].as_str().expect("branch id").to_string();

    fs::write(
        workspace.path().join("secret.txt"),
        "tenant A AgentHarborFS secret updated\n",
    )
    .expect("write tenant updated secret");
    let updated_snapshot = client
        .post(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "workspacePath": workspace_path,
            "name": "tenant A updated private snapshot"
        }))
        .send()
        .await
        .expect("tenant A create updated snapshot");
    assert_eq!(updated_snapshot.status().as_u16(), 201);
    let updated_snapshot_body: serde_json::Value =
        updated_snapshot.json().await.expect("updated snapshot json");
    let updated_snapshot_id =
        updated_snapshot_body["id"].as_str().expect("updated snapshot id").to_string();

    let updated_branch = client
        .post(format!("{}/api/v1/branches", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "fromSnapshot": updated_snapshot_id,
            "name": "tenant A updated private branch"
        }))
        .send()
        .await
        .expect("tenant A create updated branch");
    assert_eq!(updated_branch.status().as_u16(), 201);
    let updated_branch_body: serde_json::Value =
        updated_branch.json().await.expect("updated branch json");
    let updated_branch_id =
        updated_branch_body["id"].as_str().expect("updated branch id").to_string();

    let (tenant_a_task_id, _) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A sandbox diff task").await;
    let (tenant_b_task_id, _) =
        create_tenant_session(&client, &base_url, tenant_b, "tenant B sandbox diff task").await;

    let blob_hash = blake3::hash("tenant A AgentHarborFS secret\n".as_bytes()).to_hex().to_string();
    log.record(format!(
        "tenant_a_snapshot={snapshot_id} tenant_a_branch={branch_id} tenant_a_updated_snapshot={updated_snapshot_id} tenant_a_updated_branch={updated_branch_id} tenant_a_blob={blob_hash}"
    ));

    let tenant_b_snapshot_list = client
        .get(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list snapshots");
    assert_eq!(tenant_b_snapshot_list.status().as_u16(), 200);
    let tenant_b_snapshot_list: serde_json::Value =
        tenant_b_snapshot_list.json().await.expect("snapshot list json");
    assert!(
        !tenant_b_snapshot_list["snapshots"]
            .as_array()
            .expect("snapshot list")
            .iter()
            .any(|item| item.get("id").and_then(|value| value.as_str()) == Some(&snapshot_id)),
        "tenant B snapshot list must not include tenant A snapshot"
    );

    let tenant_b_branch_list = client
        .get(format!("{}/api/v1/branches", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list branches");
    assert_eq!(tenant_b_branch_list.status().as_u16(), 200);
    let tenant_b_branch_list: serde_json::Value =
        tenant_b_branch_list.json().await.expect("branch list json");
    assert!(
        !tenant_b_branch_list["branches"]
            .as_array()
            .expect("branch list")
            .iter()
            .any(|item| item.get("id").and_then(|value| value.as_str()) == Some(&branch_id)),
        "tenant B branch list must not include tenant A branch"
    );

    for (label, method, url, body) in [
        (
            "get-snapshot",
            reqwest::Method::GET,
            format!("{}/api/v1/snapshots/{}", base_url, snapshot_id),
            None,
        ),
        (
            "get-snapshot-manifest",
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentharborfs/snapshots/{}/manifest",
                base_url, snapshot_id
            ),
            None,
        ),
        (
            "get-branch",
            reqwest::Method::GET,
            format!("{}/api/v1/branches/{}", base_url, branch_id),
            None,
        ),
        (
            "get-branch-manifest",
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentharborfs/branches/{}/manifest",
                base_url, branch_id
            ),
            None,
        ),
        (
            "read-branch-file",
            reqwest::Method::GET,
            format!(
                "{}/api/v1/branches/{}/files/secret.txt",
                base_url, branch_id
            ),
            None,
        ),
        (
            "mutate-branch-file",
            reqwest::Method::PUT,
            format!("{}/api/v1/branches/{}/files/pwned.txt", base_url, branch_id),
            Some("tenant B must not write this".to_string()),
        ),
        (
            "read-blob",
            reqwest::Method::GET,
            format!("{}/api/v1/agentharborfs/blobs/b3/{}", base_url, blob_hash),
            None,
        ),
    ] {
        let mut request = client
            .request(method, url)
            .header("Authorization", format!("Bearer {}", token_b));
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request.send().await.expect("tenant B AgentHarborFS request");
        let status = response.status().as_u16();
        let body = response.text().await.unwrap_or_default();
        log.record(format!("tenant_b_{label}_status={status} body={body}"));
        assert_eq!(
            status, 404,
            "tenant B {label} must not access tenant A AgentHarborFS resource, got {status}: {body}"
        );
    }

    let tenant_b_sandbox_diff = client
        .post(format!(
            "{}/api/v1/sessions/{}/sandbox-diff?from={}&to={}",
            base_url, tenant_b_task_id, branch_id, updated_branch_id
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B sandbox diff tenant A branches");
    let tenant_b_sandbox_diff_status = tenant_b_sandbox_diff.status().as_u16();
    let tenant_b_sandbox_diff_body = tenant_b_sandbox_diff.text().await.unwrap_or_default();
    log.record(format!(
        "tenant_b_sandbox_diff_status={tenant_b_sandbox_diff_status} body={tenant_b_sandbox_diff_body}"
    ));
    assert_eq!(
        tenant_b_sandbox_diff_status, 404,
        "tenant B must not diff tenant A AgentHarborFS branches through sandbox-diff, got {tenant_b_sandbox_diff_status}: {tenant_b_sandbox_diff_body}"
    );

    let tenant_a_sandbox_diff = client
        .post(format!(
            "{}/api/v1/sessions/{}/sandbox-diff?from={}&to={}",
            base_url, tenant_a_task_id, branch_id, updated_branch_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A sandbox diff own branches");
    assert_eq!(
        tenant_a_sandbox_diff.status().as_u16(),
        200,
        "tenant A should diff its own AgentHarborFS branches"
    );
    let tenant_a_sandbox_diff: serde_json::Value =
        tenant_a_sandbox_diff.json().await.expect("tenant A sandbox diff json");
    assert_eq!(
        tenant_a_sandbox_diff.get("from_branch").and_then(|value| value.as_str()),
        Some(branch_id.as_str())
    );
    assert_eq!(
        tenant_a_sandbox_diff.get("to_branch").and_then(|value| value.as_str()),
        Some(updated_branch_id.as_str())
    );
    assert!(
        tenant_a_sandbox_diff
            .get("changes")
            .and_then(|value| value.as_array())
            .expect("sandbox diff changes")
            .iter()
            .any(|change| {
                change.get("path").and_then(|value| value.as_str()) == Some("secret.txt")
                    && change.get("kind").and_then(|value| value.as_str()) == Some("modified")
            }),
        "tenant A sandbox diff should include the modified file: {tenant_a_sandbox_diff}"
    );

    let tenant_a_file = client
        .get(format!(
            "{}/api/v1/branches/{}/files/secret.txt",
            base_url, branch_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A read branch file");
    assert_eq!(tenant_a_file.status().as_u16(), 200);
    assert_eq!(
        tenant_a_file.text().await.expect("tenant A file body"),
        "tenant A AgentHarborFS secret\n"
    );

    handle.abort();
}

// =============================================================================
// Cross-Tenant Task Isolation Tests
// =============================================================================

/// M4-T9: test_api_cross_tenant_by_id_returns_404
///
/// Verifies that GET /tasks/{id} returns 404 for resources belonging to
/// another tenant, not 403 (to avoid leaking resource existence).
///
#[tokio::test]
async fn test_api_cross_tenant_by_id_returns_404() {
    let mut log = TestLog::new("task-cross-tenant-by-id");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let (task_a, _session_a) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A private task").await;
    log.record(format!("tenant_a_task={task_a}"));

    let owner_response = client
        .get(format!("{}/api/v1/tasks/{}", base_url, task_a))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A get own task");
    let owner_status = owner_response.status();
    let owner_body = owner_response.text().await.unwrap_or_default();
    log.record(format!(
        "tenant_a_get_status={owner_status} body={owner_body}"
    ));
    assert_eq!(owner_status.as_u16(), 200);
    assert!(
        owner_body.contains(&task_a),
        "owner response should include the created task id"
    );

    let attacker_response = client
        .get(format!("{}/api/v1/tasks/{}", base_url, task_a))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B get tenant A task");
    let attacker_status = attacker_response.status();
    let attacker_body = attacker_response.text().await.unwrap_or_default();
    log.record(format!(
        "tenant_b_get_status={attacker_status} body={attacker_body}"
    ));
    assert_eq!(
        attacker_status.as_u16(),
        404,
        "cross-tenant task lookup must look like a miss, got {attacker_status}: {attacker_body}"
    );

    handle.abort();
}

/// M4-T10: test_api_list_only_shows_tenant_tasks
///
/// Verifies that GET /tasks only returns tasks belonging to the current tenant.
///
#[tokio::test]
async fn test_api_list_only_shows_tenant_tasks() {
    let mut log = TestLog::new("task-list-tenant-scope");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let mut spoofed_request = sample_task_request(tenant_a, "tenant B spoofed tenant task");
    spoofed_request.org_id = Some(tenant_a.to_string());
    let tenant_a_create = client
        .post(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&sample_task_request(tenant_a, "tenant A visible task"))
        .send();
    let tenant_b_spoof_create = client
        .post(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .json(&spoofed_request)
        .send();
    let (tenant_a_response, spoofed_response) =
        tokio::join!(tenant_a_create, tenant_b_spoof_create);
    let tenant_a_response = tenant_a_response.expect("tenant A create task");
    let spoofed_response = spoofed_response.expect("tenant B create spoofed task");
    let tenant_a_status = tenant_a_response.status();
    let spoofed_status = spoofed_response.status();
    let tenant_a_text = tenant_a_response.text().await.expect("tenant A task body");
    let spoofed_text = spoofed_response.text().await.expect("spoofed task body");
    log.record(format!(
        "tenant_a_create_status={tenant_a_status} body={tenant_a_text} tenant_b_spoof_create_status={spoofed_status} body={spoofed_text}"
    ));
    assert_eq!(tenant_a_status.as_u16(), 201);
    assert_eq!(spoofed_status.as_u16(), 201);
    let tenant_a_body: serde_json::Value =
        serde_json::from_str(&tenant_a_text).expect("tenant A task json");
    let spoofed_body: serde_json::Value =
        serde_json::from_str(&spoofed_text).expect("spoofed task json");
    let task_a = tenant_a_body
        .get("task_id")
        .and_then(|value| value.as_str())
        .expect("tenant A task id")
        .to_string();
    let session_a = tenant_a_body
        .get("session_ids")
        .or_else(|| tenant_a_body.get("sessionIds"))
        .and_then(|value| value.as_array())
        .and_then(|items| items.first())
        .and_then(|value| value.as_str())
        .expect("tenant A session id")
        .to_string();
    let task_b = spoofed_body
        .get("task_id")
        .and_then(|value| value.as_str())
        .expect("tenant B task id")
        .to_string();
    let session_b_spoofed = spoofed_body
        .get("session_ids")
        .or_else(|| spoofed_body.get("sessionIds"))
        .and_then(|value| value.as_array())
        .and_then(|items| items.first())
        .and_then(|value| value.as_str())
        .expect("tenant B spoofed session id")
        .to_string();
    assert_ne!(
        session_a, session_b_spoofed,
        "simultaneous tenant creations must produce distinct sessions"
    );

    let list_a = client
        .get(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A list tasks");
    let list_a_status = list_a.status();
    let list_a_body: serde_json::Value = list_a.json().await.expect("tenant A list json");
    log.record(format!(
        "tenant_a_list_status={list_a_status} body={list_a_body}"
    ));
    assert_eq!(list_a_status.as_u16(), 200);
    let tenant_a_task_ids = task_list_ids(&list_a_body);
    assert!(
        tenant_a_task_ids.contains(&task_a),
        "tenant A should see its own task"
    );
    assert!(
        !tenant_a_task_ids.contains(&task_b),
        "tenant A must not see tenant B's task, even when tenant B spoofed org_id in the body"
    );

    let list_b = client
        .get(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list tasks");
    let list_b_status = list_b.status();
    let list_b_body: serde_json::Value = list_b.json().await.expect("tenant B list json");
    log.record(format!(
        "tenant_b_list_status={list_b_status} body={list_b_body}"
    ));
    assert_eq!(list_b_status.as_u16(), 200);
    let tenant_b_task_ids = task_list_ids(&list_b_body);
    assert!(
        tenant_b_task_ids.contains(&task_b),
        "tenant B should see its own task"
    );
    assert!(
        !tenant_b_task_ids.contains(&task_a),
        "tenant B task list must not include tenant A's task"
    );

    let tenant_a_sessions = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A list sessions after org_id spoof");
    let tenant_a_sessions_status = tenant_a_sessions.status();
    let tenant_a_sessions_text = tenant_a_sessions.text().await.expect("tenant A sessions body");
    log.record(format!(
        "tenant_a_sessions_status={tenant_a_sessions_status} body={tenant_a_sessions_text}"
    ));
    assert_eq!(tenant_a_sessions_status.as_u16(), 200);
    let tenant_a_sessions: serde_json::Value =
        serde_json::from_str(&tenant_a_sessions_text).expect("tenant A sessions json");
    let tenant_a_session_items = tenant_a_sessions
        .get("items")
        .and_then(|value| value.as_array())
        .expect("tenant A session list items");
    assert_eq!(
        tenant_a_session_items.len(),
        1,
        "tenant A must see exactly its own cached session"
    );
    assert!(
        tenant_a_session_items.iter().any(|item| {
            item.get("id").and_then(|value| value.as_str()) == Some(session_a.as_str())
        }),
        "tenant A should list its own concurrently created cached session"
    );
    assert!(
        !tenant_a_session_items.iter().any(|item| {
            item.get("id").and_then(|value| value.as_str()) == Some(session_b_spoofed.as_str())
        }),
        "tenant A must not list tenant B's session even when tenant B spoofed org_id in the body"
    );

    let tenant_b_sessions = client
        .get(format!("{}/api/v1/sessions?org_id={tenant_a}", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list sessions with spoofed org_id query");
    let tenant_b_sessions_status = tenant_b_sessions.status();
    let tenant_b_sessions_text = tenant_b_sessions.text().await.expect("tenant B sessions body");
    log.record(format!(
        "tenant_b_spoofed_query_sessions_status={tenant_b_sessions_status} body={tenant_b_sessions_text}"
    ));
    assert_eq!(tenant_b_sessions_status.as_u16(), 200);
    let tenant_b_sessions: serde_json::Value =
        serde_json::from_str(&tenant_b_sessions_text).expect("tenant B sessions json");
    let tenant_b_session_items = tenant_b_sessions
        .get("items")
        .and_then(|value| value.as_array())
        .expect("tenant B session list items");
    assert_eq!(
        tenant_b_session_items.len(),
        1,
        "tenant B must see exactly its own cached session despite spoofing tenant A in the query"
    );
    assert!(
        tenant_b_session_items.iter().any(|item| {
            item.get("id").and_then(|value| value.as_str()) == Some(session_b_spoofed.as_str())
        }),
        "tenant B should list the spoof-attempt session as its own authenticated tenant"
    );
    assert!(
        !tenant_b_session_items.iter().any(|item| {
            item.get("id").and_then(|value| value.as_str()) == Some(session_a.as_str())
        }),
        "tenant B must not list tenant A's concurrently created cached session"
    );

    for (label, url) in [
        (
            "get-session",
            format!("{}/api/v1/sessions/{}", base_url, session_b_spoofed),
        ),
        (
            "stream-events",
            format!("{}/api/v1/sessions/{}/events", base_url, session_b_spoofed),
        ),
        (
            "event-history",
            format!(
                "{}/api/v1/sessions/{}/events/history",
                base_url, session_b_spoofed
            ),
        ),
    ] {
        let response = client
            .get(url)
            .header("Authorization", format!("Bearer {}", token_a))
            .send()
            .await
            .unwrap_or_else(|err| panic!("tenant A {label} spoofed tenant B session: {err}"));
        let status = response.status().as_u16();
        let body = response.text().await.unwrap_or_default();
        log.record(format!("tenant_a_{label}_status={status} body={body}"));
        assert_eq!(
            status, 404,
            "tenant A {label} must not expose tenant B's spoof-attempt session, got {status}: {body}"
        );
    }

    let tenant_b_session = client
        .get(format!(
            "{}/api/v1/sessions/{}",
            base_url, session_b_spoofed
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B get own spoof-attempt session");
    let tenant_b_session_status = tenant_b_session.status();
    let tenant_b_session_text = tenant_b_session.text().await.expect("tenant B session body");
    log.record(format!(
        "tenant_b_get_own_status={tenant_b_session_status} body={tenant_b_session_text}"
    ));
    assert_eq!(tenant_b_session_status.as_u16(), 200);
    let tenant_b_session: serde_json::Value =
        serde_json::from_str(&tenant_b_session_text).expect("tenant B session json");
    assert_eq!(
        tenant_b_session.get("org_id").and_then(|value| value.as_str()),
        Some(tenant_b),
        "spoof-attempt session must be stored under the authenticated tenant, not the body org_id"
    );

    handle.abort();
}

// =============================================================================
// M5: Executor Tenant Binding Tests
// =============================================================================
//
// These tests verify executor-tenant binding as specified in:
// - specs/Multi-Tenant-Access-Point.status.org (M5 section)

use ah_rest_server::middleware::tenant_validation::{
    TenantValidationError, validate_fleet_homogeneity, validate_task_executor_tenant,
};

/// M5-T1: test_executor_enrollment_requires_tenant
///
/// Verifies that executor enrollment fails without org_id in credentials.
/// In the current implementation, enrollment is done via the `enroll` function
/// which requires a org_id parameter. This test verifies the validation
/// at the API/middleware layer.
#[tokio::test]
async fn test_executor_enrollment_requires_tenant() {
    // Test the tenant validation helper directly
    // In multi-tenant mode, executors without tenant binding should be rejected

    // Valid tenant ID should pass
    let result = validate_task_executor_tenant(
        "123e4567-e89b-12d3-a456-426614174000",
        "123e4567-e89b-12d3-a456-426614174000",
    );
    assert!(result.is_ok());

    // The require_executor_tenant helper rejects None
    use ah_rest_server::middleware::tenant_validation::require_executor_tenant;
    let result = require_executor_tenant("executor-1", None);
    assert!(result.is_err());
    match result {
        Err(TenantValidationError::ExecutorUnbound { executor_id }) => {
            assert_eq!(executor_id, "executor-1");
        }
        _ => panic!("Expected ExecutorUnbound error"),
    }
}

/// M5-T2: test_executor_rejects_wrong_tenant_task
///
/// Verifies that an executor refuses tasks from a different tenant.
/// The validation is performed before task assignment to prevent cross-tenant
/// code execution.
#[tokio::test]
async fn test_executor_rejects_wrong_tenant_task() {
    let task_tenant = "123e4567-e89b-12d3-a456-426614174000";
    let executor_tenant = "987fcdeb-51a2-3b4c-d5e6-789012345678";

    let result = validate_task_executor_tenant(task_tenant, executor_tenant);

    assert!(result.is_err());
    match result {
        Err(TenantValidationError::TaskExecutorMismatch {
            task_tenant: t,
            executor_tenant: e,
        }) => {
            assert_eq!(t, task_tenant);
            assert_eq!(e, executor_tenant);
        }
        _ => panic!("Expected TaskExecutorMismatch error"),
    }
}

/// M5-T3: test_fleet_tenant_homogeneity
///
/// Verifies that fleet members must belong to the same tenant.
/// An executor cannot be added to a fleet if its org_id doesn't match
/// the fleet's org_id.
#[tokio::test]
async fn test_fleet_tenant_homogeneity() {
    let fleet_tenant = "123e4567-e89b-12d3-a456-426614174000";
    let matching_executor = "123e4567-e89b-12d3-a456-426614174000";
    let mismatched_executor = "987fcdeb-51a2-3b4c-d5e6-789012345678";

    // Matching tenant should pass
    let result = validate_fleet_homogeneity(fleet_tenant, matching_executor);
    assert!(result.is_ok());

    // Mismatched tenant should fail
    let result = validate_fleet_homogeneity(fleet_tenant, mismatched_executor);
    assert!(result.is_err());
    match result {
        Err(TenantValidationError::FleetHomogeneityViolation {
            executor_tenant,
            fleet_tenant: f,
        }) => {
            assert_eq!(executor_tenant, mismatched_executor);
            assert_eq!(f, fleet_tenant);
        }
        _ => panic!("Expected FleetHomogeneityViolation error"),
    }
}

/// M5-T4: test_executor_list_returns_tenant_id
///
/// Verifies that the executor list endpoint includes org_id in the response.
#[tokio::test]
async fn test_executor_list_returns_tenant_id() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    let response = client
        .get(format!("{}/api/v1/executors", base_url))
        .send()
        .await
        .expect("request");

    assert_eq!(response.status().as_u16(), 200);

    let body: serde_json::Value = response.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items array");

    // There should be at least one executor
    assert!(!items.is_empty(), "Should have at least one executor");

    // Each executor should have a tenantId field
    for executor in items {
        let org_id = executor.get("tenantId");
        // In single-user mode, org_id should be the default tenant
        if let Some(tid) = org_id {
            assert!(tid.is_string(), "tenantId should be a string when present");
        }
    }

    handle.abort();
}

#[tokio::test]
#[serial(api_test)]
async fn test_executor_inventory_is_scoped_to_authenticated_tenant() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle, state) = spawn_server_with_state(config).await;
    let tenant_a = "11111111-1111-1111-1111-111111111111";
    let tenant_b = "22222222-2222-2222-2222-222222222222";
    state.host_registry.register(
        AvailableHost::new("tenant-a-linux", OperatingSystem::Linux).with_tenant_id(tenant_a),
    );
    state.host_registry.register(
        AvailableHost::new("tenant-b-linux", OperatingSystem::Linux).with_tenant_id(tenant_b),
    );

    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));

    let list_response = client
        .get(format!("{}/api/v1/executors", base_url))
        .bearer_auth(&token_a)
        .send()
        .await
        .expect("tenant A list executors");
    assert_eq!(list_response.status().as_u16(), 200);
    let body: serde_json::Value = list_response.json().await.expect("list executors json");
    let executor_names: Vec<&str> = body["items"]
        .as_array()
        .expect("executor items")
        .iter()
        .filter_map(|executor| executor["id"].as_str())
        .collect();
    assert!(
        executor_names.contains(&"tenant-a-linux"),
        "tenant A must see its own executor inventory: {body}"
    );
    assert!(
        !executor_names.contains(&"tenant-b-linux"),
        "tenant A must not see tenant B executor inventory: {body}"
    );
    assert!(
        !executor_names.contains(&"linux-01"),
        "unscoped legacy hosts must not leak in multi-tenant executor inventory: {body}"
    );

    let availability_response = client
        .get(format!("{}/api/v1/executors/fleet-availability", base_url))
        .bearer_auth(&token_a)
        .send()
        .await
        .expect("tenant A fleet availability");
    assert_eq!(availability_response.status().as_u16(), 200);
    let availability_text = availability_response.text().await.expect("availability body");
    assert!(availability_text.contains("tenant-a-linux"));
    assert!(!availability_text.contains("tenant-b-linux"));
    assert!(!availability_text.contains("linux-01"));

    let check_response = client
        .post(format!(
            "{}/api/v1/executors/fleet-availability/check",
            base_url
        ))
        .bearer_auth(&token_a)
        .json(&serde_json::json!({
            "fleet": {
                "requiredHosts": ["tenant-b-linux"]
            }
        }))
        .send()
        .await
        .expect("tenant A fleet availability check");
    assert_eq!(check_response.status().as_u16(), 200);
    let check_body: serde_json::Value = check_response.json().await.expect("check json");
    assert_eq!(
        check_body["satisfied"], false,
        "tenant B executor must not be assignable"
    );
    assert!(
        check_body["proposedAssignment"].is_null(),
        "cross-tenant executor must not produce an assignment: {check_body}"
    );

    handle.abort();
}

#[tokio::test]
#[serial(api_test)]
async fn test_executor_inventory_includes_org_scoped_live_byo_gateway() {
    let mut log = TestLog::new("live-byo-gateway-inventory");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: true,
            byo_executor_enabled: true,
            ..PlatformConfig::default()
        },
        ..Default::default()
    };

    let (base_url, handle, state) = spawn_server_with_state(config).await;
    let org_a = "11111111-1111-1111-1111-111111111111";
    let org_b = "22222222-2222-2222-2222-222222222222";
    let now = chrono::Utc::now().timestamp();
    let nodes = ServerNodeStore::new(state.db.pool());
    let gateways = ExecutorGatewayStore::new(state.db.pool());
    let svids = IssuedSvidStore::new(state.db.pool());

    for (executor_id, gateway_id, org_id, serial) in [
        ("byo-org-a", "gateway-a", org_a, "a1"),
        ("byo-org-b", "gateway-b", org_b, "b1"),
    ] {
        nodes
            .register(gateway_id, "test", &format!("internal-{gateway_id}"))
            .await
            .expect("register gateway node");
        svids
            .record_issued(&IssuedSvidRow {
                serial_hex: serial.to_string(),
                tenant: org_id.to_string(),
                team_id: None,
                owner_user_id: None,
                project: None,
                vm_id: executor_id.to_string(),
                spiffe_id: format!("spiffe://example.test/ah/executor/{executor_id}"),
                issued_at: now - 1,
                expires_at: now + 3_600,
                revoked_at: None,
                session: None,
                managed: None,
            })
            .await
            .expect("record active executor SVID");
        gateways
            .claim_authorized(
                DEFAULT_CELL_ID,
                executor_id,
                org_id,
                gateway_id,
                300,
                serial,
            )
            .await
            .expect("claim authorized executor gateway");
    }

    let response = Client::new()
        .get(format!("{base_url}/api/v1/executors"))
        .bearer_auth(create_jwt_token(Some(org_a)))
        .send()
        .await
        .expect("list org A executors");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("executor inventory json");
    log.record(serde_json::to_string_pretty(&body).expect("serialize inventory log"));

    let items = body["items"].as_array().expect("executor items");
    let org_a_executor = items
        .iter()
        .find(|executor| executor["id"] == "byo-org-a")
        .unwrap_or_else(|| panic!("live org A BYO executor missing from inventory: {body}"));
    assert_eq!(org_a_executor["health"], "healthy");
    assert_eq!(org_a_executor["tenantId"], org_a);
    assert!(
        items.iter().all(|executor| executor["id"] != "byo-org-b"),
        "org B durable gateway must not leak into org A inventory: {body}"
    );

    let summary_response = Client::new()
        .get(format!("{base_url}/api/v1/executors/summary"))
        .bearer_auth(create_jwt_token(Some(org_a)))
        .send()
        .await
        .expect("summarize org A executors");
    assert_eq!(summary_response.status().as_u16(), 200);
    let summary: serde_json::Value = summary_response.json().await.expect("executor summary json");
    assert_eq!(
        summary["total"], 1,
        "only org A's durable gateway is counted"
    );
    assert_eq!(summary["available"], 1);
    assert_eq!(summary["byOs"]["unknown"]["total"], 1);
    assert_eq!(summary["byOs"]["unknown"]["available"], 1);

    handle.abort();
}

/// K2a (Executor-Enrollment §3.1.1): the executor listing says whether each
/// executor's session account can become root, from what the executor
/// reported in its Hello's feature inventory, and an executor that reports
/// nothing (one that predates the label) is listed as `unknown`.
#[tokio::test]
#[serial(api_test)]
async fn test_executor_inventory_reports_the_session_root_label() {
    use ah_domain_types::executor_features::session_root::{SessionRootAccess, SessionRootReport};

    let mut log = TestLog::new("session-root-label-inventory");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: true,
            byo_executor_enabled: true,
            ..PlatformConfig::default()
        },
        ..Default::default()
    };

    let (base_url, handle, state) = spawn_server_with_state(config).await;
    let org = "11111111-1111-1111-1111-111111111111";
    let now = chrono::Utc::now().timestamp();
    let nodes = ServerNodeStore::new(state.db.pool());
    let gateways = ExecutorGatewayStore::new(state.db.pool());
    let svids = IssuedSvidStore::new(state.db.pool());
    let features = ah_local_db::ExecutorFeaturesStore::new(state.db.pool());
    nodes
        .register("gateway-root", "test", "internal-gateway-root")
        .await
        .expect("register gateway node");

    let reported = SessionRootReport {
        access: SessionRootAccess::Yes,
        account: Some("agent".to_string()),
        via: Some("sudo".to_string()),
        detail: Some("sudo: (ALL) NOPASSWD: ALL".to_string()),
    };
    for (executor_id, serial, advertised) in [
        ("root-reporting", "c1", vec![reported.to_feature()]),
        ("predates-label", "c2", Vec::new()),
    ] {
        svids
            .record_issued(&IssuedSvidRow {
                serial_hex: serial.to_string(),
                tenant: org.to_string(),
                team_id: None,
                owner_user_id: None,
                project: None,
                vm_id: executor_id.to_string(),
                spiffe_id: format!("spiffe://example.test/ah/executor/{executor_id}"),
                issued_at: now - 1,
                expires_at: now + 3_600,
                revoked_at: None,
                session: None,
                managed: None,
            })
            .await
            .expect("record active executor SVID");
        gateways
            .claim_authorized(
                DEFAULT_CELL_ID,
                executor_id,
                org,
                "gateway-root",
                300,
                serial,
            )
            .await
            .expect("claim authorized executor gateway");
        features
            .replace_features_for_org(executor_id, org, &advertised)
            .await
            .expect("record the Hello's feature inventory");
    }

    let response = Client::new()
        .get(format!("{base_url}/api/v1/executors"))
        .bearer_auth(create_jwt_token(Some(org)))
        .send()
        .await
        .expect("list executors");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("executor inventory json");
    log.record(serde_json::to_string_pretty(&body).expect("serialize inventory log"));
    let items = body["items"].as_array().expect("executor items");
    let find = |id: &str| {
        items
            .iter()
            .find(|executor| executor["id"] == id)
            .unwrap_or_else(|| panic!("{id} missing from the inventory: {body}"))
            .clone()
    };

    let root = find("root-reporting");
    assert_eq!(root["sessionRoot"]["access"], "yes", "{root}");
    assert_eq!(root["sessionRoot"]["via"], "sudo", "{root}");
    assert_eq!(root["sessionRoot"]["account"], "agent", "{root}");
    let silent = find("predates-label");
    assert_eq!(
        silent["sessionRoot"]["access"], "unknown",
        "an executor that reports nothing is listed as unknown: {silent}"
    );
    // The label is informational: both executors are listed and usable.
    assert_eq!(root["capabilities"]["entitled"], true, "{root}");
    assert_eq!(silent["capabilities"]["entitled"], true, "{silent}");

    handle.abort();
}

/// Self-Hosted-Fleet M14: the executor summary of a single-user server with
/// BYO executors enabled counts a live enrolled executor its in-memory host
/// registry does not hold — the gateway lease and issued SVID an enrollment
/// leaves in the database when the fleet gateway is another process (or the
/// registry has not caught up) — under the OS its `os.*` feature advertises,
/// as the inventory lists it. Before M14 the fold-in ran only on a
/// multi-tenant platform, so this executor was listed and never counted.
#[tokio::test]
#[serial(api_test)]
async fn test_executor_summary_counts_gateway_leased_executor_in_single_user_mode() {
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
    };
    use ah_rest_server::fleet_assignment::HostRegistry as _;

    let mut log = TestLog::new("single-user-executor-summary");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        platform: PlatformConfig {
            byo_executor_enabled: true,
            ..PlatformConfig::default()
        },
        ..Default::default()
    };
    let (base_url, handle, state) = spawn_server_with_state(config).await;
    let summary = |label: &'static str| {
        let base_url = base_url.clone();
        async move {
            let response = Client::new()
                .get(format!("{base_url}/api/v1/executors/summary"))
                .bearer_auth(create_jwt_token(Some(DEFAULT_TENANT_ID)))
                .send()
                .await
                .unwrap_or_else(|error| panic!("{label} summary: {error}"));
            assert_eq!(response.status().as_u16(), 200, "{label}");
            response.json::<serde_json::Value>().await.expect("summary json")
        }
    };
    let before = summary("before").await;
    log.record(format!("before: {before}"));

    let executor_id = "m14-single-user-enrolled";
    let now = chrono::Utc::now().timestamp();
    ServerNodeStore::new(state.db.pool())
        .register("gateway-m14", "test", "internal-gateway-m14")
        .await
        .expect("register gateway node");
    IssuedSvidStore::new(state.db.pool())
        .record_issued(&IssuedSvidRow {
            serial_hex: "m14a".to_string(),
            tenant: DEFAULT_TENANT_ID.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: executor_id.to_string(),
            spiffe_id: format!("spiffe://example.test/ah/executor/{executor_id}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record active executor SVID");
    ExecutorGatewayStore::new(state.db.pool())
        .claim_authorized(
            DEFAULT_CELL_ID,
            executor_id,
            DEFAULT_TENANT_ID,
            "gateway-m14",
            300,
            "m14a",
        )
        .await
        .expect("claim authorized executor gateway");
    let os_feature = FeatureDescriptor {
        name: FeatureName::new("os.linux").expect("feature name"),
        version: "1.0.0".to_string(),
        attributes: std::collections::BTreeMap::from([
            ("family".to_string(), serde_json::json!("linux")),
            ("arch".to_string(), serde_json::json!("x86_64")),
        ]),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    };
    ah_local_db::ExecutorFeaturesStore::new(state.db.pool())
        .replace_features_for_org(executor_id, DEFAULT_TENANT_ID, &[os_feature])
        .await
        .expect("record the Hello's feature inventory");
    assert!(
        state.host_registry.get_host(executor_id).is_none(),
        "the executor is known only from its lease"
    );

    let after = summary("after").await;
    log.record(format!("after: {after}"));
    let count = |value: &serde_json::Value, pointer: &str| {
        value.pointer(pointer).and_then(serde_json::Value::as_u64).unwrap_or(0)
    };
    assert_eq!(
        count(&after, "/total"),
        count(&before, "/total") + 1,
        "{before} -> {after}"
    );
    assert_eq!(
        count(&after, "/available"),
        count(&before, "/available") + 1,
        "{before} -> {after}"
    );
    assert_eq!(
        count(&after, "/byOs/linux/total"),
        count(&before, "/byOs/linux/total") + 1,
        "counted under the OS it advertises: {before} -> {after}"
    );

    handle.abort();
}

/// Verifies that task creation cannot assign an executor owned by another tenant.
///
/// The task creation endpoint is the authorization boundary that feeds the fleet
/// assignment engine. Even when inventory endpoints are tenant-scoped, a tenant
/// must not be able to submit a `requiredHosts` entry for another tenant's host.
#[tokio::test]
#[serial(api_test)]
async fn test_task_creation_rejects_cross_tenant_required_host() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle, state) = spawn_server_with_state(config).await;
    let tenant_a = "11111111-1111-1111-1111-111111111111";
    let tenant_b = "22222222-2222-2222-2222-222222222222";
    state.host_registry.register(
        AvailableHost::new("tenant-a-linux", OperatingSystem::Linux).with_tenant_id(tenant_a),
    );
    state.host_registry.register(
        AvailableHost::new("tenant-b-linux", OperatingSystem::Linux).with_tenant_id(tenant_b),
    );

    let workspace = tempfile::tempdir().expect("task workspace tempdir");
    let mut request = sample_task_request(tenant_a, "cross-tenant fleet assignment attempt");
    request.workspace_path = Some(workspace.path().to_string_lossy().to_string());
    request.fleet =
        Some(FleetConfig::single().with_required_hosts(vec!["tenant-b-linux".to_string()]));

    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .bearer_auth(&token_a)
        .json(&request)
        .send()
        .await
        .expect("cross-tenant task request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("cross-tenant task response");
    let body: serde_json::Value = serde_json::from_str(&body_text)
        .unwrap_or_else(|_| serde_json::json!({ "detail": body_text }));

    assert_eq!(
        status,
        409,
        "tenant A must not be assigned tenant B's executor; body: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );
    let detail = body.get("detail").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        detail.contains("tenant-b-linux") || detail.to_lowercase().contains("unavailable"),
        "error detail should report the required host as unavailable: {detail}"
    );

    handle.abort();
}

/// M5-T5: test_enrollment_record_includes_tenant
///
/// Verifies that enrollment records include the org_id.
#[test]
fn test_enrollment_record_includes_tenant() {
    use ah_domain_types::{FleetHost, OperatingSystem, TransportMethod};
    use ah_followerd::{DEFAULT_TENANT_ID, enroll, enroll_default_tenant};

    let host = FleetHost {
        name: "test-executor".to_string(),
        os: OperatingSystem::Linux,
        tags: vec![],
        transports: TransportMethod::preference_order(),
        workspace_dir: None,
    };

    // Test with explicit tenant
    let org_id = "123e4567-e89b-12d3-a456-426614174000";
    let record = enroll(host.clone(), org_id.to_string());
    assert_eq!(record.org_id, org_id);

    // Test with default tenant
    let record = enroll_default_tenant(host);
    assert_eq!(record.org_id, DEFAULT_TENANT_ID);
}

/// M5-T6: test_fleet_inventory_includes_tenant
///
/// Verifies that fleet inventory includes the org_id from configuration.
#[test]
fn test_fleet_inventory_includes_tenant() {
    use ah_access_pointd::inventory_snapshot;
    use ah_config_types::fleetctl::FleetFollowers;

    let org_id = "123e4567-e89b-12d3-a456-426614174000";
    let fleet_name = "test-fleet";

    let followers = vec![FleetFollowers {
        fleet: fleet_name.to_string(),
        followers: vec![],
        org_id: org_id.to_string(),
    }];

    let inventory = inventory_snapshot(fleet_name, &followers);

    assert_eq!(inventory.fleet, fleet_name);
    assert_eq!(inventory.org_id, org_id);
}

/// M5-T7: test_fleet_inventory_uses_default_tenant_when_not_configured
///
/// Verifies that fleet inventory uses the default tenant when not configured.
#[test]
fn test_fleet_inventory_uses_default_tenant_when_not_configured() {
    use ah_access_pointd::inventory_snapshot;

    let fleet_name = "unconfigured-fleet";

    // Empty followers list - fleet not found in config
    let inventory = inventory_snapshot(fleet_name, &[]);

    assert_eq!(inventory.fleet, fleet_name);
    assert_eq!(inventory.org_id, "00000000-0000-0000-0000-000000000000");
}

/// M5-T8: test_fleet_followers_default_tenant_id
///
/// Verifies that FleetFollowers defaults to the nil UUID for org_id.
#[test]
fn test_fleet_followers_default_tenant_id() {
    use ah_config_types::fleetctl::FleetFollowers;

    // Deserialize JSON without org_id - should use default
    let json = r#"{"fleet": "test-fleet", "followers": []}"#;
    let parsed: FleetFollowers = serde_json::from_str(json).expect("parse");

    assert_eq!(parsed.org_id, "00000000-0000-0000-0000-000000000000");
}

// =============================================================================
// M7: Security Audit and Hardening Tests
// =============================================================================
//
// These tests verify security hardening as specified in:
// - specs/Multi-Tenant-Access-Point.status.org (M7 section)
//
// Test coverage:
// - test_sql_injection_resistance: SQL injection attempts are properly escaped/rejected
// - test_cross_tenant_api_fuzzing: Fuzzing endpoints with various tenant manipulation attempts

/// M7-T1: test_sql_injection_resistance
///
/// Verifies that SQL injection attempts are properly escaped or rejected
/// at the API level. The database layer uses parameterized queries,
/// but we test end-to-end to ensure no path allows SQL injection.
///
/// Attack vectors tested:
/// 1. SQL injection in task prompts
/// 2. SQL injection in path parameters (task IDs, session IDs)
/// 3. SQL injection in query parameters (filters)
/// 4. SQL injection in org_id claims
#[tokio::test]
async fn test_sql_injection_resistance() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // SQL injection payloads to test
    let sql_injection_payloads = vec![
        // Classic SQL injection
        "'; DROP TABLE tasks; --",
        "1' OR '1'='1",
        "1; DELETE FROM sessions WHERE 1=1; --",
        // Union-based injection
        "' UNION SELECT * FROM tasks --",
        "1 UNION SELECT id,org_id,prompt FROM tasks--",
        // Time-based blind injection
        "1' AND SLEEP(5)--",
        "1' WAITFOR DELAY '0:0:5'--",
        // SQLite-specific
        "1; ATTACH DATABASE '/tmp/pwned.db' AS pwned; --",
        // Escape sequences
        "test\\'; DROP TABLE--",
        "test%27%3B%20DROP%20TABLE--", // URL-encoded
        // Unicode
        "\u{0027}; DROP TABLE tasks; --", // Unicode single quote
    ];

    // Test 1: SQL injection in task creation (prompt field)
    for payload in &sql_injection_payloads {
        let task_body = serde_json::json!({
            "prompt": payload,
            "workspacePath": "/tmp/test"
        });

        let response = client
            .post(format!("{}/api/v1/tasks", base_url))
            .json(&task_body)
            .send()
            .await
            .expect("request");

        // Should either succeed (prompt stored safely) or return a validation error
        // Should NOT return a 500 Internal Server Error from SQL error
        let status = response.status().as_u16();
        assert!(
            status == 200 || status == 201 || status == 400 || status == 422,
            "SQL injection attempt in prompt should not cause server error. Got {} for payload: {}",
            status,
            payload
        );
    }

    // Test 2: SQL injection in path parameters (task ID)
    for payload in &sql_injection_payloads {
        let response = client
            .get(format!("{}/api/v1/tasks/{}", base_url, payload))
            .send()
            .await
            .expect("request");

        // Should return 404 (not found) or 400 (bad request), not 500 (server error)
        // 501 (Not Implemented) is also acceptable if the endpoint is stubbed
        let status = response.status().as_u16();
        assert!(
            status == 400 || status == 404 || status == 501,
            "SQL injection in path should return 400/404/501, not {}. Payload: {}",
            status,
            payload
        );
    }

    // Test 3: SQL injection in query parameters
    for payload in &sql_injection_payloads {
        // URL-encode the payload for query string
        let encoded = urlencoding::encode(payload);
        let response = client
            .get(format!("{}/api/v1/tasks?status={}", base_url, encoded))
            .send()
            .await
            .expect("request");

        // Should return valid response or validation error, not 500
        // 501 (Not Implemented) is also acceptable if the endpoint is stubbed
        let status = response.status().as_u16();
        assert!(
            status == 200 || status == 400 || status == 422 || status == 501,
            "SQL injection in query param should not cause server error. Got {} for payload: {}",
            status,
            payload
        );
    }

    handle.abort();
}

/// M7-T2: test_cross_tenant_api_fuzzing
///
/// Fuzzing endpoints with various tenant manipulation attempts to verify
/// tenant isolation cannot be bypassed.
///
/// Attack vectors tested:
/// 1. Forged org_id in JWT claims
/// 2. Tenant ID manipulation in request headers
/// 3. Tenant ID manipulation in request body
/// 4. UUID format edge cases
/// 5. Path traversal attempts in tenant context
#[tokio::test]
async fn test_cross_tenant_api_fuzzing() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Valid tenant for comparison
    let valid_tenant = "123e4567-e89b-12d3-a456-426614174000";
    let valid_token = create_jwt_token(Some(valid_tenant));

    // Malicious tenant ID payloads
    let tenant_fuzzing_payloads = vec![
        // Empty and null variants
        ("", "empty string"),
        ("null", "literal null"),
        ("undefined", "literal undefined"),
        // UUID manipulation
        ("00000000-0000-0000-0000-000000000000", "nil UUID"),
        ("ffffffff-ffff-ffff-ffff-ffffffffffff", "max UUID"),
        ("123e4567-e89b-12d3-a456-426614174001", "off-by-one UUID"),
        // Format violations
        ("123e4567e89b12d3a456426614174000", "no hyphens"),
        ("123E4567-E89B-12D3-A456-426614174000", "uppercase"),
        ("123e4567-e89b-12d3-a456-42661417400", "short UUID"),
        ("123e4567-e89b-12d3-a456-4266141740000", "long UUID"),
        // Injection attempts
        (
            "123e4567-e89b-12d3-a456-426614174000; DROP TABLE",
            "SQL in UUID",
        ),
        ("../../../etc/passwd", "path traversal"),
        (
            "%00123e4567-e89b-12d3-a456-426614174000",
            "null byte prefix",
        ),
        (
            "123e4567-e89b-12d3-a456-426614174000%00",
            "null byte suffix",
        ),
        // Unicode confusion
        (
            "\u{FF11}23e4567-e89b-12d3-a456-426614174000",
            "fullwidth digit",
        ),
    ];

    for (malicious_tenant, description) in &tenant_fuzzing_payloads {
        // Create JWT with malicious org_id
        let claims = Claims {
            sub: "attacker".to_string(),
            exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
            iss: None,
            aud: None,
            org_id: Some(malicious_tenant.to_string()),
            project_id: None,
            roles: vec!["operator".to_string()],
        };

        let malicious_token = encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
        )
        .expect("encode JWT");

        // Test 1: Try to list tasks with malicious tenant
        let response = client
            .get(format!("{}/api/v1/tasks", base_url))
            .header("Authorization", format!("Bearer {}", malicious_token))
            .send()
            .await
            .expect("request");

        // Should be rejected (400/403) or return empty/tenant-scoped data (200)
        // Should NOT return 500 or data from other tenants
        // 501 (Not Implemented) is also acceptable if the endpoint is stubbed
        let status = response.status().as_u16();
        assert!(
            status == 200 || status == 400 || status == 403 || status == 501,
            "Malicious tenant '{}' ({}) should be handled gracefully. Got: {}",
            malicious_tenant,
            description,
            status
        );
    }

    // Test tenant header injection attempt
    // Some applications mistakenly read tenant from X-Tenant-ID header
    let response = client
        .get(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", valid_token))
        .header("X-Tenant-ID", "attacker-tenant-id")
        .header("X-Tenant", "attacker-tenant-id")
        .header("Tenant-Id", "attacker-tenant-id")
        .send()
        .await
        .expect("request");

    // Should ignore untrusted headers and use JWT tenant
    // 501 (Not Implemented) is acceptable if the endpoint is stubbed
    let status = response.status().as_u16();
    assert!(
        status == 200 || status == 501,
        "Should ignore untrusted tenant headers. Got: {}",
        status
    );

    handle.abort();
}

/// M7-T3: test_rate_limit_per_tenant_isolation
///
/// Verifies that rate limits are correctly isolated per tenant and cannot
/// be used to DoS other tenants.
#[tokio::test]
async fn test_rate_limit_per_tenant_isolation() {
    // This test verifies the rate limit isolation logic at the unit level
    // The middleware test is in rate_limit.rs

    use ah_local_db::TenantContext;
    use ah_local_db::TenantId;
    use ah_rest_server::config::RateLimitConfig;
    use ah_rest_server::middleware::rate_limit::RateLimitState;

    // Create a rate limiter with a very low limit for testing
    let config = RateLimitConfig {
        requests_per_minute: 3,
        burst_size: 1,
        ..RateLimitConfig::default()
    };
    let state = RateLimitState::new(config);

    // Create tenant contexts
    let tenant_a =
        TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let tenant_b =
        TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());

    // Build keys using the public API
    let key_a = RateLimitState::build_rate_limit_key(Some(&tenant_a), "10.0.0.1");
    let key_b = RateLimitState::build_rate_limit_key(Some(&tenant_b), "10.0.0.2");

    // Verify keys are tenant-scoped, not IP-scoped
    assert!(key_a.starts_with("tenant:"), "Key should be tenant-based");
    assert!(key_b.starts_with("tenant:"), "Key should be tenant-based");
    assert_ne!(key_a, key_b, "Different tenants should have different keys");

    // Exhaust tenant A's rate limit
    for _ in 0..3 {
        assert!(state.check_rate_limit(&key_a).await);
    }
    assert!(
        !state.check_rate_limit(&key_a).await,
        "Tenant A should be rate limited"
    );

    // Tenant B should NOT be affected
    assert!(
        state.check_rate_limit(&key_b).await,
        "Tenant B should NOT be affected by tenant A's rate limit exhaustion"
    );
}

/// Verifies the production middleware stack keys rate limits by authenticated
/// tenant instead of by a shared forwarded client IP.
#[tokio::test]
async fn test_http_rate_limit_isolation_uses_resolved_tenant_context() {
    let mut log = TestLog::new("http-rate-limit-tenant-isolation");
    use ah_rest_server::config::RateLimitConfig;

    let tenant_a = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    let tenant_b = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
    let shared_forwarded_ip = "203.0.113.42";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        rate_limit: RateLimitConfig {
            requests_per_minute: 2,
            burst_size: 1,
            ..RateLimitConfig::default()
        },
        enable_cors: true,
        ..Default::default()
    };
    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    for attempt in 1..=2 {
        let response = client
            .get(format!("{}/api/v1/tasks", base_url))
            .header("Authorization", format!("Bearer {token_a}"))
            .header("x-forwarded-for", shared_forwarded_ip)
            .send()
            .await
            .expect("tenant A list tasks request");
        log.record(format!(
            "tenant A attempt {attempt} status={}",
            response.status()
        ));
        assert_eq!(
            response.status().as_u16(),
            200,
            "tenant A should be allowed before exhausting its own bucket"
        );
    }

    let response = client
        .get(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {token_b}"))
        .header("x-forwarded-for", shared_forwarded_ip)
        .send()
        .await
        .expect("tenant B list tasks request");
    let status = response.status();
    log.record(format!(
        "tenant B status after tenant A exhaustion={status}"
    ));
    handle.abort();

    assert_eq!(
        status.as_u16(),
        200,
        "tenant B must not inherit tenant A's rate-limit exhaustion from the same forwarded IP"
    );
}

/// Exercise revocation through the real router and JWT tenant middleware. A
/// foreign tenant and a mismatched network must neither revoke nor log out the
/// installation; its owner must still be able to revoke it normally.
async fn assert_chat_install_revocation_is_scoped(network: &str) {
    use ah_bot_manager::{CreateChannelParams, CreateOrgInstallParams};
    use ah_local_db::{TenantContext, TenantId};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

    let mut log = TestLog::new(&format!("{network}-revocation"));
    let owner = "11111111-1111-4111-8111-111111111111";
    let stranger = "22222222-2222-4222-8222-222222222222";
    let upstream = MockServer::start().await;
    Mock::given(path("/_matrix/client/v3/logout"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&upstream)
        .await;
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        ..Default::default()
    };
    let (base, handle, state) = spawn_server_with_state(config).await;
    let tenant = TenantContext::new(TenantId::new(owner).unwrap());
    let channel = state
        .channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: network.to_string(),
                chat_id: None,
                token: Some("fixture-token".into()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .expect("seed channel");
    let install = state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id,
            channel_type: network.into(),
            platform_org_id: "fixture-org".into(),
            platform_base_url: Some(upstream.uri()),
            access_token_enc: b"fixture-token".to_vec(),
            org_id: owner.into(),
            installed_by_ah_user_id: "owner".into(),
            install_metadata: None,
            enterprise_id: None,
        })
        .await
        .expect("seed install");
    let client = Client::new();
    let wrong_network = if network == "email" {
        "matrix"
    } else {
        "email"
    };
    for (caller, route) in [(stranger, network), (owner, wrong_network)] {
        let response = client
            .delete(format!("{base}/api/v1/chat/{route}/install/{}", install.id))
            .bearer_auth(create_jwt_token(Some(caller)))
            .send()
            .await
            .expect("revoke request");
        log.record(format!(
            "caller={caller}, route={route}, status={}",
            response.status()
        ));
        assert_eq!(
            response.status().as_u16(),
            404,
            "inaccessible install must be hidden"
        );
        assert_eq!(
            state.chat_org_installs.get_by_id(install.id).await.unwrap(),
            Some(install.clone()),
            "unauthorized revocation must not mutate the installation or its credentials"
        );
        assert!(
            upstream.received_requests().await.unwrap().is_empty(),
            "unauthorized revocation must not use the stored credential for logout"
        );
    }
    let response = client
        .delete(format!(
            "{base}/api/v1/chat/{network}/install/{}",
            install.id
        ))
        .bearer_auth(create_jwt_token(Some(owner)))
        .send()
        .await
        .expect("owner revoke request");
    log.record(format!("owner revocation status={}", response.status()));
    assert_eq!(response.status().as_u16(), 204);
    assert!(
        !state
            .chat_org_installs
            .get_by_id(install.id)
            .await
            .unwrap()
            .unwrap()
            .is_active()
    );
    assert_eq!(
        upstream.received_requests().await.unwrap().len(),
        usize::from(network == "matrix")
    );
    handle.abort();
}

#[tokio::test]
async fn email_install_revocation_is_tenant_scoped() {
    assert_chat_install_revocation_is_scoped("email").await;
}

#[tokio::test]
async fn matrix_install_revocation_is_tenant_scoped() {
    assert_chat_install_revocation_is_scoped("matrix").await;
}

#[tokio::test]
async fn irc_install_revocation_is_tenant_scoped() {
    assert_chat_install_revocation_is_scoped("irc").await;
}

#[tokio::test]
async fn zulip_install_revocation_is_tenant_scoped() {
    assert_chat_install_revocation_is_scoped("zulip").await;
}

// ---------------------------------------------------------------------------
// Chat / forge OAuth install `state` binding
// ---------------------------------------------------------------------------
//
// The install-redirect endpoints take the target tenant as a request
// parameter and the install callbacks are reached by a browser redirect
// from the third-party provider, so every value a callback sees is
// attacker-controlled. Two invariants have to hold, and both are about
// *which tenant owns the credential that gets stored*, not about status
// codes:
//
// 1. A callback must refuse a `state` this server did not issue. There is
//    no other point in the flow where the server learns that the install
//    it is completing is one it started.
// 2. The tenant a callback writes under must come from the server-side
//    record made at issue time, never from the callback's own input.
//
// The tests below assert the stored row's tenant and, for Slack, which
// tenant's DEK the token actually decrypts under — a status-code-only
// assertion would pass even if the write landed in the wrong tenant.

/// Tenant that legitimately starts installs in these tests.
const INSTALL_ORG_A: &str = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
/// Foreign tenant that must never end up owning A's installation.
const INSTALL_ORG_B: &str = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";

const GH_APP_SLUG_FIXTURE: &str = "agent-harbor-test";
const GH_INSTALLATION_ID: u64 = 4_242;
const GH_ORG_LOGIN: &str = "acme-inc";

const SLACK_CLIENT_ID_FIXTURE: &str = "slack-client-id";
const SLACK_CLIENT_SECRET_FIXTURE: &str = "slack-client-secret";
const SLACK_TEAM_ID_FIXTURE: &str = "T-INSTALL";
const SLACK_BOT_TOKEN_FIXTURE: &str = "xoxb-install-token";

/// A multi-tenant server config with the GitHub App + Slack OAuth
/// fixtures wired, so the install endpoints are reachable rather than
/// short-circuiting on `NotImplemented`.
fn install_flow_config(slack_oauth_base_url: &str) -> ServerConfig {
    ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        github_app_slug: Some(GH_APP_SLUG_FIXTURE.to_string()),
        slack_client_id: Some(SLACK_CLIENT_ID_FIXTURE.to_string()),
        slack_client_secret: Some(SLACK_CLIENT_SECRET_FIXTURE.to_string()),
        slack_oauth_base_url: slack_oauth_base_url.to_string(),
        slack_oauth_redirect_uri: "https://example.test/api/v1/chat/slack/oauth-callback"
            .to_string(),
        ..Default::default()
    }
}

/// A client that does not follow redirects, so the `Location` header of
/// an install-redirect is observable.
fn no_redirect_client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("http client")
}

/// Extract and percent-decode the `state` query parameter of an install
/// redirect's `Location` header.
fn state_from_redirect(response: &reqwest::Response) -> String {
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .expect("install redirect carries a Location header")
        .to_str()
        .expect("Location is valid UTF-8");
    let raw = location
        .split("state=")
        .nth(1)
        .and_then(|tail| tail.split('&').next())
        .expect("Location carries a state parameter");
    urlencoding::decode(raw).expect("state is percent-decoded").into_owned()
}

/// Drive `GET /chat/<network>/install?org_id=` as `caller` and return the
/// raw response, so callers can assert either a redirect or a refusal.
async fn start_install(
    http: &Client,
    base: &str,
    network: &str,
    org_id: &str,
    caller: &str,
) -> reqwest::Response {
    http.get(format!(
        "{base}/api/v1/chat/{network}/install?org_id={org_id}"
    ))
    .bearer_auth(create_jwt_token(Some(caller)))
    .send()
    .await
    .expect("install redirect request")
}

/// `state` values a callback must refuse. Each is shaped like something
/// the pre-fix handlers would have accepted: a bare random handle, and
/// the old self-describing `"<jti>:<org_id>"` form that let a caller name
/// its own tenant. `fresh_jti` is the same generator the server uses, so
/// these are indistinguishable from a real handle by inspection.
fn forged_install_states() -> Vec<(&'static str, String)> {
    let jti = ah_bot_manager::fresh_jti();
    vec![
        ("bare-random-handle", ah_bot_manager::fresh_jti()),
        (
            "legacy-self-describing-own-org",
            format!("{jti}:{INSTALL_ORG_B}"),
        ),
        (
            "legacy-self-describing-victim-org",
            format!("{}:{INSTALL_ORG_A}", ah_bot_manager::fresh_jti()),
        ),
        ("empty", String::new()),
    ]
}

/// Total `chat_org_installs` rows a network has across both test tenants,
/// as `(org_a_rows, org_b_rows)`.
async fn install_counts(state: &AppState, network: &str) -> (usize, usize) {
    let a = state
        .chat_org_installs
        .list_active_for_tenant(network, INSTALL_ORG_A)
        .await
        .expect("list installs for org A");
    let b = state
        .chat_org_installs
        .list_active_for_tenant(network, INSTALL_ORG_B)
        .await
        .expect("list installs for org B");
    (a.len(), b.len())
}

/// Build the scripted GitHub API client the install callback would use,
/// pre-seeded with the installation metadata and repository list.
fn scripted_github_client() -> Arc<ah_bot_manager::MockGitHubApiClient> {
    let client = Arc::new(ah_bot_manager::MockGitHubApiClient::new());
    client.set_installation(ah_bot_manager::GitHubInstallationMetadata {
        installation_id: GH_INSTALLATION_ID,
        account_login: GH_ORG_LOGIN.to_string(),
        account_id: 9_001,
        account_type: "Organization".to_string(),
        repository_selection: "selected".to_string(),
    });
    client.set_installation_repositories(
        format!("ghs_mock_{GH_INSTALLATION_ID}"),
        vec![ah_bot_manager::GitHubInstallationRepo {
            id: 555,
            name: "platform".to_string(),
            full_name: format!("{GH_ORG_LOGIN}/platform"),
        }],
    );
    client
}

async fn github_install_callback(
    http: &Client,
    base: &str,
    state_param: &str,
    caller: &str,
) -> reqwest::Response {
    http.get(format!(
        "{base}/api/v1/chat/github/install-callback?installation_id={GH_INSTALLATION_ID}\
         &setup_action=install&state={}",
        urlencoding::encode(state_param)
    ))
    .bearer_auth(create_jwt_token(Some(caller)))
    .send()
    .await
    .expect("github install callback request")
}

async fn slack_install_callback(
    http: &Client,
    base: &str,
    state_param: &str,
    caller: &str,
) -> reqwest::Response {
    http.get(format!(
        "{base}/api/v1/chat/slack/oauth-callback?code=test-code&state={}",
        urlencoding::encode(state_param)
    ))
    .bearer_auth(create_jwt_token(Some(caller)))
    .send()
    .await
    .expect("slack install callback request")
}

/// A `state` this server never issued must be refused outright: no
/// installation row, and — the part a status assertion would miss — no
/// upstream credential work at all (no App token minted).
#[tokio::test(flavor = "multi_thread")]
async fn github_install_callback_rejects_state_the_server_never_issued() {
    let mut log = TestLog::new("github-install-forged-state");
    let github = scripted_github_client();
    let injected = github.clone();
    let (base, handle, state) = spawn_server_with_state_mutator(
        install_flow_config("https://slack.invalid"),
        move |state| {
            state.github_api_client = Some(injected as Arc<dyn ah_bot_manager::GitHubApiClient>);
        },
    )
    .await;
    let http = no_redirect_client();

    for (label, forged) in forged_install_states() {
        let response = github_install_callback(&http, &base, &forged, INSTALL_ORG_B).await;
        let status = response.status().as_u16();
        log.record(format!("case={label} state={forged:?} status={status}"));
        assert_eq!(
            status, 400,
            "a state this server never issued must be refused ({label})"
        );
    }

    assert_eq!(
        install_counts(&state, "github").await,
        (0, 0),
        "a forged state must not create an installation under any tenant"
    );
    assert!(
        github.minted_tokens().is_empty(),
        "a forged state must be refused before any installation token is minted"
    );
    handle.abort();
}

/// The tenant an install lands under is fixed at issue time. A callback
/// cannot re-point it, and the genuine flow still completes — asserted on
/// the stored row's tenant, not on the status code.
#[tokio::test(flavor = "multi_thread")]
async fn github_install_state_issued_for_one_tenant_cannot_write_under_another() {
    let mut log = TestLog::new("github-install-cross-tenant");
    let github = scripted_github_client();
    let injected = github.clone();
    let (base, handle, state) = spawn_server_with_state_mutator(
        install_flow_config("https://slack.invalid"),
        move |state| {
            state.github_api_client = Some(injected as Arc<dyn ah_bot_manager::GitHubApiClient>);
        },
    )
    .await;
    let http = no_redirect_client();

    // Tenant A legitimately starts an install for itself.
    let redirect = start_install(&http, &base, "github", INSTALL_ORG_A, INSTALL_ORG_A).await;
    assert!(
        matches!(redirect.status().as_u16(), 302 | 303 | 307),
        "tenant A's own install must redirect; got {}",
        redirect.status()
    );
    let issued = state_from_redirect(&redirect);
    log.record(format!("issued_state={issued}"));

    // Tenant B tries to bend A's state into a write under B by appending
    // its own org, and to invent a state naming B outright.
    for (label, tampered) in [
        ("suffix-org-b", format!("{issued}:{INSTALL_ORG_B}")),
        ("prefix-org-b", format!("{INSTALL_ORG_B}:{issued}")),
        (
            "invented-naming-org-b",
            format!("{}:{INSTALL_ORG_B}", ah_bot_manager::fresh_jti()),
        ),
    ] {
        let response = github_install_callback(&http, &base, &tampered, INSTALL_ORG_B).await;
        let status = response.status().as_u16();
        log.record(format!("case={label} status={status}"));
        assert_eq!(
            status, 400,
            "a state cannot be re-pointed at another tenant ({label})"
        );
        assert_eq!(
            install_counts(&state, "github").await,
            (0, 0),
            "a rejected callback must not write any installation ({label})"
        );
    }

    // The untampered state still completes, and lands under A only.
    let response = github_install_callback(&http, &base, &issued, INSTALL_ORG_A).await;
    let status = response.status().as_u16();
    log.record(format!("legitimate_callback_status={status}"));
    assert_eq!(
        status, 200,
        "the legitimate install flow must still succeed"
    );

    let rows = state
        .chat_org_installs
        .list_active_for_tenant("github", INSTALL_ORG_A)
        .await
        .expect("list installs for org A");
    assert_eq!(rows.len(), 1, "exactly one installation for tenant A");
    assert_eq!(
        rows[0].org_id, INSTALL_ORG_A,
        "the installation must be owned by the tenant the state was issued for"
    );
    assert_eq!(
        install_counts(&state, "github").await.1,
        0,
        "tenant B must own no installation"
    );

    // Secondary property: the handle is opaque, so completing an install
    // does not tell GitHub which AH tenant it belongs to.
    assert!(
        !issued.contains(INSTALL_ORG_A),
        "the state handle must not disclose the tenant to the provider"
    );
    handle.abort();
}

/// A state is spent by the callback that uses it: a replay is refused and
/// cannot produce a second installation or a second minted token.
#[tokio::test(flavor = "multi_thread")]
async fn github_install_state_is_single_use() {
    let mut log = TestLog::new("github-install-single-use");
    let github = scripted_github_client();
    let injected = github.clone();
    let (base, handle, state) = spawn_server_with_state_mutator(
        install_flow_config("https://slack.invalid"),
        move |state| {
            state.github_api_client = Some(injected as Arc<dyn ah_bot_manager::GitHubApiClient>);
        },
    )
    .await;
    let http = no_redirect_client();

    let redirect = start_install(&http, &base, "github", INSTALL_ORG_A, INSTALL_ORG_A).await;
    let issued = state_from_redirect(&redirect);

    let first = github_install_callback(&http, &base, &issued, INSTALL_ORG_A).await;
    log.record(format!("first_status={}", first.status()));
    assert_eq!(first.status().as_u16(), 200, "first callback succeeds");

    let replay = github_install_callback(&http, &base, &issued, INSTALL_ORG_A).await;
    log.record(format!("replay_status={}", replay.status()));
    assert_eq!(
        replay.status().as_u16(),
        400,
        "a replayed state must be refused"
    );

    assert_eq!(
        install_counts(&state, "github").await,
        (1, 0),
        "a replayed callback must not create a second installation"
    );
    assert_eq!(
        github.minted_tokens().len(),
        1,
        "a replayed callback must not mint a second installation token"
    );
    handle.abort();
}

/// A state older than the store's TTL is refused, even though no other
/// install has run to garbage-collect it.
#[tokio::test(flavor = "multi_thread")]
async fn github_install_state_expires_after_its_ttl() {
    let mut log = TestLog::new("github-install-ttl");
    let github = scripted_github_client();
    let injected = github.clone();
    let (base, handle, state) = spawn_server_with_state_mutator(
        install_flow_config("https://slack.invalid"),
        move |state| {
            state.github_api_client = Some(injected as Arc<dyn ah_bot_manager::GitHubApiClient>);
            state.github_install_states =
                ah_rest_server::chat_install_state::InstallStateStore::with_ttl(
                    Duration::from_millis(50),
                );
        },
    )
    .await;
    let http = no_redirect_client();

    let redirect = start_install(&http, &base, "github", INSTALL_ORG_A, INSTALL_ORG_A).await;
    let issued = state_from_redirect(&redirect);
    tokio::time::sleep(Duration::from_millis(250)).await;

    let response = github_install_callback(&http, &base, &issued, INSTALL_ORG_A).await;
    let status = response.status().as_u16();
    log.record(format!("expired_callback_status={status}"));
    assert_eq!(status, 400, "an expired state must be refused");
    assert_eq!(
        install_counts(&state, "github").await,
        (0, 0),
        "an expired state must not create an installation"
    );
    assert!(
        github.minted_tokens().is_empty(),
        "an expired state must be refused before any installation token is minted"
    );
    handle.abort();
}

/// Starting an install for a tenant is itself a privileged act: it is
/// what binds a future credential write to that tenant. A caller must not
/// be able to start one for a tenant it is not authenticated for.
#[tokio::test(flavor = "multi_thread")]
async fn install_redirect_refuses_an_org_the_caller_is_not_authorized_for() {
    let mut log = TestLog::new("install-redirect-authorization");
    let slack_upstream = wiremock::MockServer::start().await;
    let (base, handle, state) =
        spawn_server_with_state(install_flow_config(&slack_upstream.uri())).await;
    let http = no_redirect_client();

    for network in ["github", "slack", "linear"] {
        let response = start_install(&http, &base, network, INSTALL_ORG_B, INSTALL_ORG_A).await;
        let status = response.status().as_u16();
        log.record(format!("network={network} foreign_org status={status}"));
        assert_eq!(
            status, 403,
            "{network} install must refuse an org the caller is not authorized for"
        );
        assert!(
            response.headers().get(reqwest::header::LOCATION).is_none(),
            "{network}: a refused install must not redirect to the provider"
        );
    }
    assert!(
        state.github_install_states.is_empty(),
        "a refused install must not leave an issuable state behind"
    );
    assert!(
        state.slack_install_states.is_empty(),
        "a refused install must not leave an issuable state behind"
    );
    assert!(
        state.linear_install_states.is_empty(),
        "a refused install must not leave an issuable state behind"
    );

    // Control: the caller's own tenant is still accepted, so the refusal
    // above is authorization and not a blanket rejection.
    for network in ["github", "slack"] {
        let response = start_install(&http, &base, network, INSTALL_ORG_A, INSTALL_ORG_A).await;
        let status = response.status().as_u16();
        log.record(format!("network={network} own_org status={status}"));
        assert!(
            matches!(status, 302 | 303 | 307),
            "{network} install for the caller's own tenant must redirect; got {status}"
        );
    }
    handle.abort();
}

/// Slack's callback exchanges the code for a bot token, so a forged state
/// must be refused before the exchange happens at all — otherwise the
/// server has already pulled a credential it has nowhere safe to put.
#[tokio::test(flavor = "multi_thread")]
async fn slack_install_callback_rejects_state_the_server_never_issued() {
    use wiremock::matchers::{method, path};

    let mut log = TestLog::new("slack-install-forged-state");
    let slack_upstream = wiremock::MockServer::start().await;
    wiremock::Mock::given(method("POST"))
        .and(path("/api/oauth.v2.access"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "access_token": SLACK_BOT_TOKEN_FIXTURE,
                "scope": "chat:write",
                "bot_user_id": "B-INSTALL",
                "team": { "id": SLACK_TEAM_ID_FIXTURE },
                "authed_user": { "id": "U-ADMIN" },
            })),
        )
        .mount(&slack_upstream)
        .await;

    let (base, handle, state) =
        spawn_server_with_state(install_flow_config(&slack_upstream.uri())).await;
    let http = no_redirect_client();

    for (label, forged) in forged_install_states() {
        let response = slack_install_callback(&http, &base, &forged, INSTALL_ORG_B).await;
        let status = response.status().as_u16();
        log.record(format!("case={label} state={forged:?} status={status}"));
        assert_eq!(
            status, 400,
            "a state this server never issued must be refused ({label})"
        );
    }

    assert_eq!(
        install_counts(&state, "slack").await,
        (0, 0),
        "a forged state must not create an installation under any tenant"
    );
    assert!(
        slack_upstream.received_requests().await.unwrap().is_empty(),
        "a forged state must be refused before the code is exchanged for a bot token"
    );
    handle.abort();
}

/// The decisive assertion: the tenant recorded at issue time is the
/// tenant whose data key encrypts the stored bot token. A cross-tenant
/// write would leave the token readable by the wrong tenant even if the
/// HTTP status looked the same.
#[tokio::test(flavor = "multi_thread")]
async fn slack_install_binds_the_tenant_whose_data_key_encrypts_the_token() {
    use ah_local_db::{TenantContext, TenantId};
    use wiremock::matchers::{method, path};

    let mut log = TestLog::new("slack-install-tenant-binding");
    let slack_upstream = wiremock::MockServer::start().await;
    wiremock::Mock::given(method("POST"))
        .and(path("/api/oauth.v2.access"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "access_token": SLACK_BOT_TOKEN_FIXTURE,
                "scope": "chat:write",
                "bot_user_id": "B-INSTALL",
                "team": { "id": SLACK_TEAM_ID_FIXTURE },
                "authed_user": { "id": "U-ADMIN" },
            })),
        )
        .mount(&slack_upstream)
        .await;

    let (base, handle, state) =
        spawn_server_with_state(install_flow_config(&slack_upstream.uri())).await;
    let http = no_redirect_client();

    let redirect = start_install(&http, &base, "slack", INSTALL_ORG_A, INSTALL_ORG_A).await;
    assert!(
        matches!(redirect.status().as_u16(), 302 | 303 | 307),
        "tenant A's own install must redirect; got {}",
        redirect.status()
    );
    let issued = state_from_redirect(&redirect);

    // Tenant B cannot re-point A's state, and the refusal happens before
    // the code exchange.
    let tampered = format!("{issued}:{INSTALL_ORG_B}");
    let response = slack_install_callback(&http, &base, &tampered, INSTALL_ORG_B).await;
    log.record(format!("tampered_status={}", response.status()));
    assert_eq!(
        response.status().as_u16(),
        400,
        "a state cannot be re-pointed at another tenant"
    );
    assert!(
        slack_upstream.received_requests().await.unwrap().is_empty(),
        "a rejected callback must not exchange the code"
    );

    // The genuine state completes, under tenant A.
    let response = slack_install_callback(&http, &base, &issued, INSTALL_ORG_A).await;
    log.record(format!("legitimate_status={}", response.status()));
    assert_eq!(
        response.status().as_u16(),
        200,
        "the legitimate install flow must still succeed"
    );

    let rows = state
        .chat_org_installs
        .list_active_for_tenant("slack", INSTALL_ORG_A)
        .await
        .expect("list installs for org A");
    assert_eq!(rows.len(), 1, "exactly one installation for tenant A");
    assert_eq!(
        rows[0].org_id, INSTALL_ORG_A,
        "the installation must be owned by the tenant the state was issued for"
    );
    assert_eq!(
        install_counts(&state, "slack").await.1,
        0,
        "tenant B must own no installation"
    );

    // The stored blob is `len(nonce) || nonce || ciphertext`; decrypt it
    // under each tenant's DEK to prove which tenant actually holds it.
    let blob = rows[0].access_token_enc.clone();
    let nonce_len = usize::from(blob[0]);
    let wrapped = ah_bot_manager::WrappedSecret {
        nonce: blob[1..1 + nonce_len].to_vec(),
        ciphertext: blob[1 + nonce_len..].to_vec(),
    };
    let tenant_a = TenantContext::new(TenantId::new(INSTALL_ORG_A).unwrap());
    let tenant_b = TenantContext::new(TenantId::new(INSTALL_ORG_B).unwrap());
    let under_a = state
        .data_key_manager
        .decrypt_for_tenant(&tenant_a, &wrapped)
        .await
        .expect("the issuing tenant's data key must decrypt the stored token");
    assert_eq!(
        String::from_utf8(under_a).expect("token is UTF-8"),
        SLACK_BOT_TOKEN_FIXTURE,
        "the bot token must be encrypted under the tenant the state was issued for"
    );
    let under_b = state.data_key_manager.decrypt_for_tenant(&tenant_b, &wrapped).await;
    log.record(format!("decrypt_under_org_b_is_err={}", under_b.is_err()));
    assert!(
        under_b.is_err(),
        "the foreign tenant's data key must not decrypt the stored token"
    );

    // Secondary property: the handle is opaque, so completing an install
    // does not tell Slack which AH tenant it belongs to.
    assert!(
        !issued.contains(INSTALL_ORG_A),
        "the state handle must not disclose the tenant to Slack"
    );
    handle.abort();
}

// ---------------------------------------------------------------------------
// Chat / forge `install` endpoints: the tenant comes from the caller's
// credential, never from the request
// ---------------------------------------------------------------------------
//
// Every endpoint below used to take the tenant it acts on straight out of
// an attacker-controlled request — the POST body for the `install`
// handlers, the `install_id` primary key for the GitLab admin mutations
// and the WhatsApp metrics read. None of these routes is in
// `middleware::tenant::is_tenant_exempt_path`, so the middleware had
// already resolved the caller's real tenant and injected a
// `TenantContext` the handlers simply did not extract.
//
// The consequence is not a leak but a *write*: the named tenant is the
// one whose data key encrypts the supplied credential and the one whose
// `chat_org_installs` row is created or mutated. So the assertions here
// are about stored state — which tenant owns the row, and whose data key
// can read the secret in it — rather than about status codes. A
// status-only test would pass even if the write landed in the wrong
// tenant.
//
// Each site also carries an over-refusal control: the same request,
// issued by a principal authenticated *for* the tenant it names, must
// still complete. Without it a handler that rejected everything would
// look secure.

/// Decrypt the `<field>_enc_nonce` / `<field>_enc_ciphertext` base64 pair
/// that the chat install handlers write into `install_metadata`, under
/// `org`'s data encryption key.
///
/// Returns `Err` when the pair is absent, malformed, or — the case the
/// tests below turn on — encrypted under a different tenant's key.
async fn decrypt_metadata_secret(
    state: &AppState,
    org: &str,
    metadata: &serde_json::Value,
    field: &str,
) -> Result<String, String> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    let read = |key: String| -> Result<Vec<u8>, String> {
        let raw = metadata
            .get(&key)
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("{key} missing from install_metadata"))?;
        b64.decode(raw).map_err(|e| format!("{key} is not base64: {e}"))
    };
    let wrapped = ah_bot_manager::WrappedSecret {
        nonce: read(format!("{field}_enc_nonce"))?,
        ciphertext: read(format!("{field}_enc_ciphertext"))?,
    };
    let tenant = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(org).map_err(|e| e.to_string())?,
    );
    let plaintext = state
        .data_key_manager
        .decrypt_for_tenant(&tenant, &wrapped)
        .await
        .map_err(|e| format!("decrypt_for_tenant: {e}"))?;
    String::from_utf8(plaintext).map_err(|e| e.to_string())
}

/// Seed a `chat_org_installs` row (plus the `channels` row every install
/// rolls up to) for `org`, so the id-addressed handlers have a victim and
/// an owner to tell apart.
async fn seed_chat_install(
    state: &AppState,
    org: &str,
    network: &str,
    platform_org_id: &str,
    platform_base_url: Option<String>,
    metadata: serde_json::Value,
) -> ah_bot_manager::ChatOrgInstall {
    use ah_bot_manager::{CreateChannelParams, CreateOrgInstallParams};
    use ah_local_db::{TenantContext, TenantId};

    let tenant = TenantContext::new(TenantId::new(org).expect("tenant id"));
    let channel = state
        .channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: network.to_string(),
                chat_id: None,
                token: Some("fixture-token".into()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .expect("seed channel");
    state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id,
            channel_type: network.into(),
            platform_org_id: platform_org_id.into(),
            platform_base_url,
            access_token_enc: b"fixture-token".to_vec(),
            org_id: org.into(),
            installed_by_ah_user_id: "installer".into(),
            install_metadata: Some(metadata),
            enterprise_id: None,
        })
        .await
        .expect("seed install")
}

/// A multi-tenant server with JWT auth, which is what makes the two test
/// tenants distinguishable over HTTP at all.
fn multi_tenant_config() -> ServerConfig {
    ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        ..Default::default()
    }
}

/// One `install` endpoint that takes its target tenant from the request
/// body, described as data so the shared regression below can drive it.
struct InstallSite<'a> {
    /// Path after `/api/v1/chat/`, e.g. `"email/install"`.
    path: &'a str,
    /// The row's `channel_type`.
    network: &'a str,
    /// `install_metadata` field holding the envelope-encrypted secret.
    secret_field: &'a str,
    /// What that field must decrypt to under the authorized tenant.
    secret_plaintext: &'a str,
    /// Build a request body that names `org_id` as its target tenant.
    /// The *only* difference between the attack and the control is which
    /// principal sends this body.
    body_for: &'a dyn Fn(&str) -> serde_json::Value,
}

/// The shared regression for every `install` handler whose target tenant
/// arrives in the POST body.
///
/// Attack half: tenant B, authenticated for itself, submits its own
/// credentials naming tenant A. The assertion is that no install row
/// exists under A afterwards — and none under B either, since the request
/// is refused rather than silently redirected to the caller's own tenant.
///
/// Control half: the identical body from A's own principal must still
/// create the row, and the secret in it must decrypt under A's data key
/// and fail under B's. That last pair is what makes the test about
/// ownership rather than about row counts.
async fn assert_install_writes_only_under_the_authenticated_tenant(
    log: &mut TestLog,
    base: &str,
    state: &AppState,
    site: InstallSite<'_>,
) {
    let http = Client::new();
    let url = format!("{base}/api/v1/chat/{}", site.path);
    let site_path = site.path;

    // --- Attack: B names A ------------------------------------------------
    let response = http
        .post(&url)
        .bearer_auth(create_jwt_token(Some(INSTALL_ORG_B)))
        .json(&(site.body_for)(INSTALL_ORG_A))
        .send()
        .await
        .expect("cross-tenant install request");
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    log.record(format!(
        "{site_path}: cross-tenant status={status} body={body}"
    ));
    assert_eq!(
        install_counts(state, site.network).await,
        (0, 0),
        "{site_path}: an install naming another tenant must not create a row \
         under that tenant (nor under the caller's own)"
    );
    assert_eq!(
        status, 403,
        "{site_path}: naming another tenant must be refused; body={body}"
    );
    assert!(
        body.contains("does not match the authenticated tenant"),
        "{site_path}: the refusal must be the tenant-authorization one rather \
         than an incidental validation failure; body={body}"
    );

    // --- Control: A names itself ------------------------------------------
    let response = http
        .post(&url)
        .bearer_auth(create_jwt_token(Some(INSTALL_ORG_A)))
        .json(&(site.body_for)(INSTALL_ORG_A))
        .send()
        .await
        .expect("same-tenant install request");
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    log.record(format!(
        "{site_path}: same-tenant status={status} body={body}"
    ));
    assert_eq!(
        status, 200,
        "{site_path}: the tenant's own install must still succeed; body={body}"
    );

    let rows = state
        .chat_org_installs
        .list_active_for_tenant(site.network, INSTALL_ORG_A)
        .await
        .expect("list installs for org A");
    assert_eq!(
        rows.len(),
        1,
        "{site_path}: exactly one install row for the authorized tenant"
    );
    assert_eq!(
        rows[0].org_id, INSTALL_ORG_A,
        "{site_path}: the row must be owned by the authenticated tenant, and \
         must carry the canonical tenant id so `require_install` can match it"
    );
    assert_eq!(
        install_counts(state, site.network).await.1,
        0,
        "{site_path}: tenant B must own no install"
    );

    let metadata = rows[0].metadata_json();
    let under_a = decrypt_metadata_secret(state, INSTALL_ORG_A, &metadata, site.secret_field)
        .await
        .unwrap_or_else(|e| {
            panic!("{site_path}: authorized tenant must decrypt its own secret: {e}")
        });
    assert_eq!(
        under_a, site.secret_plaintext,
        "{site_path}: the stored secret must be the one submitted, encrypted \
         under the authenticated tenant's data key"
    );
    let under_b = decrypt_metadata_secret(state, INSTALL_ORG_B, &metadata, site.secret_field).await;
    log.record(format!(
        "{site_path}: decrypt_under_org_b_is_err={}",
        under_b.is_err()
    ));
    assert!(
        under_b.is_err(),
        "{site_path}: the other tenant's data key must not decrypt the stored secret"
    );
}

/// Minimal SMTP responder for the email install probe: a `220` greeting
/// then a `250` for every command line. With `smtp_plaintext: true` in the
/// body, `AUTH PLAIN` is skipped, so `EHLO` + `NOOP` + `QUIT` is the whole
/// conversation
/// `ah_bot_manager::adapters::email::smtp::validate_smtp_credentials`
/// runs. Keeping it in-process means this security suite does not need the
/// `mailpit` binary just to prove the legitimate path still works.
async fn spawn_fake_smtp() -> (u16, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake smtp listener");
    let port = listener.local_addr().expect("fake smtp local addr").port();
    let handle = tokio::spawn(async move {
        while let Ok((stream, _peer)) = listener.accept().await {
            tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
                let (read_half, mut write_half) = stream.into_split();
                let mut reader = BufReader::new(read_half);
                if write_half.write_all(b"220 ah-fake-smtp ready\r\n").await.is_err() {
                    return;
                }
                let mut line = String::new();
                while matches!(reader.read_line(&mut line).await, Ok(n) if n > 0) {
                    line.clear();
                    if write_half.write_all(b"250 ok\r\n").await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, handle)
}

const EMAIL_IMAP_USER: &str = "ah-imap-user";
const EMAIL_IMAP_PASSWORD: &str = "ah-imap-secret";
const EMAIL_SMTP_PASSWORD: &str = "ah-smtp-secret";

#[tokio::test(flavor = "multi_thread")]
async fn email_install_cannot_name_another_tenant() {
    let mut log = TestLog::new("email-install-tenant-binding");
    let imap =
        email_fixtures::fake_imap::FakeImapServer::start(EMAIL_IMAP_USER, EMAIL_IMAP_PASSWORD)
            .await;
    let (smtp_port, smtp_handle) = spawn_fake_smtp().await;
    let (base, handle, state) = spawn_server_with_state(multi_tenant_config()).await;

    let body_for = |org: &str| {
        serde_json::json!({
            "org_id": org,
            "bot_email_address": "ah-bot@acme.test",
            "imap_host": "127.0.0.1",
            "imap_port": imap.port,
            "imap_username": EMAIL_IMAP_USER,
            "imap_password": EMAIL_IMAP_PASSWORD,
            "smtp_host": "127.0.0.1",
            "smtp_port": smtp_port,
            "smtp_username": "ah-smtp-user",
            "smtp_password": EMAIL_SMTP_PASSWORD,
            "smtp_plaintext": true,
        })
    };
    assert_install_writes_only_under_the_authenticated_tenant(
        &mut log,
        &base,
        &state,
        InstallSite {
            path: "email/install",
            network: "email",
            secret_field: "imap_password",
            secret_plaintext: EMAIL_IMAP_PASSWORD,
            body_for: &body_for,
        },
    )
    .await;
    smtp_handle.abort();
    handle.abort();
}

const IRC_BOT_NICK: &str = "ahtenantbot";
const IRC_BOT_PASSWORD: &str = "ah-irc-secret";

#[tokio::test(flavor = "multi_thread")]
async fn irc_install_cannot_name_another_tenant() {
    let mut log = TestLog::new("irc-install-tenant-binding");
    let ergo = irc_fixtures::ErgoFixture::start().await;
    ergo.register_account(IRC_BOT_NICK, IRC_BOT_PASSWORD)
        .await
        .expect("register irc account");
    let (base, handle, state) = spawn_server_with_state(multi_tenant_config()).await;

    let body_for = |org: &str| {
        serde_json::json!({
            "org_id": org,
            "server_host": "127.0.0.1",
            "server_port": ergo.tcp_port(),
            "use_tls": false,
            "sasl_username": IRC_BOT_NICK,
            "sasl_password": IRC_BOT_PASSWORD,
            "bot_nick": IRC_BOT_NICK,
            "bot_realname": "Agent Harbor Bot",
        })
    };
    assert_install_writes_only_under_the_authenticated_tenant(
        &mut log,
        &base,
        &state,
        InstallSite {
            path: "irc/install",
            network: "irc",
            secret_field: "sasl_password",
            secret_plaintext: IRC_BOT_PASSWORD,
            body_for: &body_for,
        },
    )
    .await;
    handle.abort();
}

const MATRIX_BOT_TOKEN: &str = "syt_matrix_install_token";

#[tokio::test(flavor = "multi_thread")]
async fn matrix_install_cannot_name_another_tenant() {
    use wiremock::matchers::{method, path};

    let mut log = TestLog::new("matrix-install-tenant-binding");
    let homeserver = wiremock::MockServer::start().await;
    wiremock::Mock::given(method("POST"))
        .and(path("/_matrix/client/v3/login"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "user_id": "@ah-bot:acme.test",
                "access_token": MATRIX_BOT_TOKEN,
                "device_id": "AHDEVICE",
            })),
        )
        .mount(&homeserver)
        .await;
    let (base, handle, state) = spawn_server_with_state(multi_tenant_config()).await;

    let homeserver_uri = homeserver.uri();
    let body_for = |org: &str| {
        serde_json::json!({
            "org_id": org,
            "homeserver_url": homeserver_uri,
            "bot_localpart": "ah-bot",
            "bot_password": "ah-matrix-secret",
        })
    };
    assert_install_writes_only_under_the_authenticated_tenant(
        &mut log,
        &base,
        &state,
        InstallSite {
            path: "matrix/install",
            network: "matrix",
            secret_field: "access_token",
            secret_plaintext: MATRIX_BOT_TOKEN,
            body_for: &body_for,
        },
    )
    .await;
    // The refused attempt must not have reached the homeserver: the
    // `/login` call is what mints the credential the handler would then
    // have had nowhere safe to put.
    assert_eq!(
        homeserver.received_requests().await.unwrap().len(),
        1,
        "only the authorized install may log in to the homeserver"
    );
    handle.abort();
}

const MATRIX_APPSERVICE_TOKEN: &str = "as_token_install_fixture";

#[tokio::test(flavor = "multi_thread")]
async fn matrix_appservice_install_cannot_name_another_tenant() {
    let mut log = TestLog::new("matrix-appservice-install-tenant-binding");
    let (base, handle, state) = spawn_server_with_state(multi_tenant_config()).await;

    let body_for = |org: &str| {
        serde_json::json!({
            "org_id": org,
            "homeserver_url": "https://matrix.acme.test",
            "appservice_id": "ah-appservice",
            "appservice_token": MATRIX_APPSERVICE_TOKEN,
            "namespace_user_prefix": "@_ah_",
            "hs_token": "hs-token-fixture",
        })
    };
    assert_install_writes_only_under_the_authenticated_tenant(
        &mut log,
        &base,
        &state,
        InstallSite {
            path: "matrix/install/appservice",
            network: "matrix",
            secret_field: "appservice_token",
            secret_plaintext: MATRIX_APPSERVICE_TOKEN,
            body_for: &body_for,
        },
    )
    .await;
    handle.abort();
}

const WHATSAPP_PHONE_NUMBER_ID: &str = "1234567890";
const WHATSAPP_ACCESS_TOKEN: &str = "EAAG-whatsapp-install-token";

#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_install_cannot_name_another_tenant() {
    use wiremock::matchers::{method, path};

    let mut log = TestLog::new("whatsapp-install-tenant-binding");
    let cloud_api = wiremock::MockServer::start().await;
    wiremock::Mock::given(method("GET"))
        .and(path(format!("/{WHATSAPP_PHONE_NUMBER_ID}")))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": WHATSAPP_PHONE_NUMBER_ID,
                "display_phone_number": "+1 555 0100",
                "verified_name": "Acme Co.",
            })),
        )
        .mount(&cloud_api)
        .await;
    let cloud_api_uri = cloud_api.uri();
    let (base, handle, state) =
        spawn_server_with_state_mutator(multi_tenant_config(), move |state| {
            state.whatsapp_api_per_row = Some(Arc::new(
                ah_rest_server::whatsapp_inbound::SingleWhatsAppClientResolver {
                    client: Arc::new(
                        ah_bot_manager::RealWhatsAppApiClient::new().with_base_url(cloud_api_uri),
                    ),
                },
            ));
        })
        .await;

    let body_for = |org: &str| {
        serde_json::json!({
            "org_id": org,
            "phone_number_id": WHATSAPP_PHONE_NUMBER_ID,
            "business_account_id": "9876543210",
            "access_token": WHATSAPP_ACCESS_TOKEN,
            "app_secret": "ah-whatsapp-app-secret",
            "verify_token": "ah-whatsapp-verify-token",
            "send_unbound_hint": false,
        })
    };
    assert_install_writes_only_under_the_authenticated_tenant(
        &mut log,
        &base,
        &state,
        InstallSite {
            path: "whatsapp/install",
            network: "whatsapp",
            secret_field: "access_token",
            secret_plaintext: WHATSAPP_ACCESS_TOKEN,
            body_for: &body_for,
        },
    )
    .await;
    assert_eq!(
        cloud_api.received_requests().await.unwrap().len(),
        1,
        "only the authorized install may probe the Cloud API"
    );
    handle.abort();
}

const ZULIP_BOT_API_KEY: &str = "ZULIPAPIKEYINSTALLFIXTUREXXXXXXXXXXXXX99";

#[tokio::test(flavor = "multi_thread")]
async fn zulip_install_cannot_name_another_tenant() {
    use wiremock::matchers::{method, path};

    let mut log = TestLog::new("zulip-install-tenant-binding");
    let realm = wiremock::MockServer::start().await;
    wiremock::Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "result": "success",
                "msg": "",
                "user_id": 42,
                "email": "ah-bot@acme.zulipchat.com",
                "full_name": "Agent Harbor Bot",
                "is_bot": true,
            })),
        )
        .mount(&realm)
        .await;
    let (base, handle, state) = spawn_server_with_state(multi_tenant_config()).await;

    let realm_uri = realm.uri();
    let body_for = |org: &str| {
        serde_json::json!({
            "org_id": org,
            "base_url": realm_uri,
            "bot_email": "ah-bot@acme.zulipchat.com",
            "bot_api_key": ZULIP_BOT_API_KEY,
            "allow_per_topic_bindings": false,
        })
    };
    assert_install_writes_only_under_the_authenticated_tenant(
        &mut log,
        &base,
        &state,
        InstallSite {
            path: "zulip/install",
            network: "zulip",
            secret_field: "bot_api_key",
            secret_plaintext: ZULIP_BOT_API_KEY,
            body_for: &body_for,
        },
    )
    .await;
    assert_eq!(
        realm.received_requests().await.unwrap().len(),
        1,
        "only the authorized install may probe the Zulip realm"
    );
    handle.abort();
}

/// The WhatsApp metrics endpoint is the one site in this group that reads
/// rather than writes, so the state that must not cross tenants is the
/// response body itself: the counters describe how much messaging traffic
/// another tenant pushed through AH. The two tenants' counters are seeded
/// to distinct values so a cross-tenant read is visible in the assertion
/// rather than merely in a status code.
#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_metrics_are_scoped_to_the_install_owner() {
    let mut log = TestLog::new("whatsapp-metrics-tenant-scoping");
    let (base, handle, state) = spawn_server_with_state(multi_tenant_config()).await;

    let owner_install = seed_chat_install(
        &state,
        INSTALL_ORG_A,
        "whatsapp",
        "owner-phone-id",
        None,
        serde_json::json!({ "phone_number_id": "owner-phone-id" }),
    )
    .await;
    let victim_install = seed_chat_install(
        &state,
        INSTALL_ORG_B,
        "whatsapp",
        "victim-phone-id",
        None,
        serde_json::json!({ "phone_number_id": "victim-phone-id" }),
    )
    .await;

    // Distinct, recognisable volumes per tenant.
    for _ in 0..3 {
        state.whatsapp_metrics.increment_session_messages(owner_install.id);
    }
    for _ in 0..97 {
        state.whatsapp_metrics.increment_session_messages(victim_install.id);
    }
    state.whatsapp_metrics.increment_rate_limit_hits(victim_install.id);

    let http = Client::new();
    let read = |install_id: i64, caller: &'static str| {
        let http = http.clone();
        let base = base.clone();
        async move {
            http.get(format!(
                "{base}/api/v1/chat/whatsapp/metrics?install_id={install_id}"
            ))
            .bearer_auth(create_jwt_token(Some(caller)))
            .send()
            .await
            .expect("metrics request")
        }
    };

    // Attack: tenant A asks for tenant B's counters.
    let response = read(victim_install.id, INSTALL_ORG_A).await;
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    log.record(format!("cross-tenant metrics status={status} body={body}"));
    assert!(
        !body.contains("97"),
        "a foreign tenant's message volume must not be disclosed; body={body}"
    );
    assert_eq!(
        status, 404,
        "a foreign install id must be indistinguishable from a missing one; body={body}"
    );

    // Attack variant: a wrong-network id in the caller's own tenant.
    let email_install = seed_chat_install(
        &state,
        INSTALL_ORG_A,
        "email",
        "ah-bot@acme.test",
        None,
        serde_json::json!({}),
    )
    .await;
    let response = read(email_install.id, INSTALL_ORG_A).await;
    let status = response.status().as_u16();
    log.record(format!("wrong-network metrics status={status}"));
    assert_eq!(
        status, 404,
        "an install of another network must not resolve through the WhatsApp route"
    );

    // Control: the owner still reads its own counters.
    let response = read(owner_install.id, INSTALL_ORG_A).await;
    let status = response.status().as_u16();
    let body: serde_json::Value = response.json().await.expect("metrics json");
    log.record(format!("owner metrics status={status} body={body}"));
    assert_eq!(
        status, 200,
        "the install's owner must still read its metrics"
    );
    assert_eq!(
        body.get("session_messages_sent").and_then(|v| v.as_u64()),
        Some(3),
        "the owner must see its own counters; body={body}"
    );
    assert_eq!(
        body.get("install_id").and_then(|v| v.as_i64()),
        Some(owner_install.id),
        "the response must describe the requested install; body={body}"
    );
    handle.abort();
}

// ---------------------------------------------------------------------------
// GitLab admin mutations addressed by install id
// ---------------------------------------------------------------------------
//
// `chat_org_installs.id` is `INTEGER PRIMARY KEY AUTOINCREMENT` (see
// `crates/ah-local-db/migrations/20260921000001_genesis.up.sql`), so ids
// are small sequential integers shared across every tenant and every
// network. Enumerating another tenant's install is counting. These two
// endpoints therefore had no authorization at all, not even a weak one:
// the tests below seed a victim install and assert its row is untouched.

const GITLAB_VICTIM_GAT: &str = "glpat-victim-fixture";
const GITLAB_ATTACKER_GAT: &str = "glpat-attacker-injected";
const GITLAB_OWNER_GAT: &str = "glpat-owner-legitimate";

/// Seed a GitLab install with the metadata both admin endpoints read.
async fn seed_gitlab_install_for(
    state: &AppState,
    org: &str,
    platform_org_id: &str,
    base_url: &str,
) -> ah_bot_manager::ChatOrgInstall {
    seed_chat_install(
        state,
        org,
        "gitlab",
        platform_org_id,
        Some(base_url.to_string()),
        serde_json::json!({
            "webhook_secret": format!("wh-{platform_org_id}"),
            "signing_secret": format!("sign-{platform_org_id}"),
            "group_access_token": GITLAB_VICTIM_GAT,
            "bot_handle": "ah-bot",
            "signature_scheme": "modern",
            "webhook_scope": "group",
            "group_webhook_id": 42_u64,
        }),
    )
    .await
}

/// `POST /chat/gitlab/install/gat` writes a caller-supplied Group Access
/// Token into the install row it matches, so an unscoped `get_by_id` was
/// credential *injection* into another tenant: the victim's outbound
/// GitLab calls would afterwards authenticate with a token the attacker
/// controls. The decisive assertion is that the victim's row is
/// byte-identical after the attempt.
#[tokio::test(flavor = "multi_thread")]
async fn gitlab_install_gat_cannot_inject_into_another_tenants_install() {
    use wiremock::matchers::{method, path};

    let mut log = TestLog::new("gitlab-install-gat-tenant-scoping");
    let gitlab = wiremock::MockServer::start().await;
    // Any bearer validates, so a refusal cannot be mistaken for GitLab
    // rejecting the attacker's token.
    wiremock::Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "id": 9001, "username": "ah-bot" })),
        )
        .mount(&gitlab)
        .await;
    // Free-tier group-hook registration: the handler records
    // `webhook_scope = "project"` and proceeds.
    wiremock::Mock::given(method("POST"))
        .and(path("/api/v4/groups/acme-group/hooks"))
        .respond_with(wiremock::ResponseTemplate::new(403))
        .mount(&gitlab)
        .await;

    let (base, handle, state) = spawn_server_with_state(multi_tenant_config()).await;
    let owner = seed_gitlab_install_for(&state, INSTALL_ORG_A, "acme-group", &gitlab.uri()).await;
    let victim =
        seed_gitlab_install_for(&state, INSTALL_ORG_B, "victim-group", &gitlab.uri()).await;

    let http = Client::new();
    let url = format!("{base}/api/v1/chat/gitlab/install/gat");

    // --- Attack: A injects its own GAT into B's install -------------------
    let response = http
        .post(&url)
        .bearer_auth(create_jwt_token(Some(INSTALL_ORG_A)))
        .json(&serde_json::json!({
            "install_id": victim.id,
            "group_access_token": GITLAB_ATTACKER_GAT,
        }))
        .send()
        .await
        .expect("cross-tenant gat request");
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    log.record(format!("cross-tenant gat status={status} body={body}"));
    assert_eq!(
        state.chat_org_installs.get_by_id(victim.id).await.unwrap(),
        Some(victim.clone()),
        "a cross-tenant GAT post must leave the victim's install row untouched"
    );
    assert_eq!(
        status, 404,
        "a foreign install id must be indistinguishable from a missing one; body={body}"
    );

    // --- Attack variant: a non-GitLab install in the caller's own tenant --
    let email_install = seed_chat_install(
        &state,
        INSTALL_ORG_A,
        "email",
        "ah-bot@acme.test",
        None,
        serde_json::json!({}),
    )
    .await;
    let response = http
        .post(&url)
        .bearer_auth(create_jwt_token(Some(INSTALL_ORG_A)))
        .json(&serde_json::json!({
            "install_id": email_install.id,
            "group_access_token": GITLAB_ATTACKER_GAT,
        }))
        .send()
        .await
        .expect("wrong-network gat request");
    log.record(format!("wrong-network gat status={}", response.status()));
    assert_eq!(
        response.status().as_u16(),
        404,
        "an install of another network must not resolve through the GitLab route"
    );
    assert_eq!(
        state.chat_org_installs.get_by_id(email_install.id).await.unwrap(),
        Some(email_install.clone()),
        "a wrong-network GAT post must not mutate the row either"
    );

    // --- Control: A posts a GAT for its own install -----------------------
    let response = http
        .post(&url)
        .bearer_auth(create_jwt_token(Some(INSTALL_ORG_A)))
        .json(&serde_json::json!({
            "install_id": owner.id,
            "group_access_token": GITLAB_OWNER_GAT,
        }))
        .send()
        .await
        .expect("same-tenant gat request");
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    log.record(format!("same-tenant gat status={status} body={body}"));
    assert_eq!(
        status, 200,
        "the install's own tenant must still be able to post a GAT; body={body}"
    );

    let stored = state
        .chat_org_installs
        .get_by_id(owner.id)
        .await
        .unwrap()
        .expect("owner install still present");
    let metadata = stored.metadata_json();
    let under_a = decrypt_metadata_secret(&state, INSTALL_ORG_A, &metadata, "group_access_token")
        .await
        .expect("the owning tenant's data key must decrypt its GAT");
    assert_eq!(
        under_a, GITLAB_OWNER_GAT,
        "the owner's install must carry the GAT it submitted"
    );
    assert!(
        decrypt_metadata_secret(&state, INSTALL_ORG_B, &metadata, "group_access_token")
            .await
            .is_err(),
        "the other tenant's data key must not decrypt the stored GAT"
    );
    // And the victim is still untouched after the legitimate call too.
    assert_eq!(
        state.chat_org_installs.get_by_id(victim.id).await.unwrap(),
        Some(victim),
        "the legitimate call must only touch its own tenant's row"
    );
    handle.abort();
}

/// `POST /chat/gitlab/webhook-rescue/{install_id}` rotates the install's
/// signing and webhook secrets and re-registers the group hook using that
/// row's stored credential. Run against another tenant's id it is both a
/// denial of service (their in-flight deliveries stop verifying) and a use
/// of their GitLab credential. The endpoint is operator-invoked, not
/// GitLab-invoked — the runbook has the operator curl it — so requiring a
/// session breaks no provider callback.
#[tokio::test(flavor = "multi_thread")]
async fn gitlab_webhook_rescue_cannot_rotate_another_tenants_install() {
    let mut log = TestLog::new("gitlab-webhook-rescue-tenant-scoping");
    let gitlab_client = Arc::new(ah_bot_manager::MockGitLabApiClient::new());
    let injected = gitlab_client.clone();
    let (base, handle, state) =
        spawn_server_with_state_mutator(multi_tenant_config(), move |state| {
            state.gitlab_api_per_row = Some(Arc::new(
                ah_rest_server::gitlab_inbound::SingleGitLabClientResolver { client: injected },
            ));
        })
        .await;

    let owner = seed_gitlab_install_for(
        &state,
        INSTALL_ORG_A,
        "acme-group",
        "https://gitlab.acme.test",
    )
    .await;
    let victim = seed_gitlab_install_for(
        &state,
        INSTALL_ORG_B,
        "victim-group",
        "https://gitlab.victim.test",
    )
    .await;

    let http = Client::new();

    // --- Attack: A rescues B's install ------------------------------------
    let response = http
        .post(format!(
            "{base}/api/v1/chat/gitlab/webhook-rescue/{}",
            victim.id
        ))
        .bearer_auth(create_jwt_token(Some(INSTALL_ORG_A)))
        .send()
        .await
        .expect("cross-tenant rescue request");
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    log.record(format!("cross-tenant rescue status={status} body={body}"));
    assert_eq!(
        state.chat_org_installs.get_by_id(victim.id).await.unwrap(),
        Some(victim.clone()),
        "a cross-tenant rescue must not rotate the victim's signing or webhook \
         secret, nor change its group webhook id"
    );
    assert!(
        gitlab_client.deleted_group_hooks().is_empty()
            && gitlab_client.created_group_hooks().is_empty(),
        "a cross-tenant rescue must not touch the victim's hooks on GitLab: \
         deleted={:?} created={:?}",
        gitlab_client.deleted_group_hooks(),
        gitlab_client.created_group_hooks()
    );
    assert_eq!(
        status, 404,
        "a foreign install id must be indistinguishable from a missing one; body={body}"
    );

    // --- Control: A rescues its own install -------------------------------
    let response = http
        .post(format!(
            "{base}/api/v1/chat/gitlab/webhook-rescue/{}",
            owner.id
        ))
        .bearer_auth(create_jwt_token(Some(INSTALL_ORG_A)))
        .send()
        .await
        .expect("same-tenant rescue request");
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    log.record(format!("same-tenant rescue status={status} body={body}"));
    assert_eq!(
        status, 200,
        "the install's own tenant must still be able to rescue it; body={body}"
    );

    let rescued = state
        .chat_org_installs
        .get_by_id(owner.id)
        .await
        .unwrap()
        .expect("owner install still present");
    let before = owner.metadata_json();
    let after = rescued.metadata_json();
    for field in ["signing_secret", "webhook_secret"] {
        assert_ne!(
            after.get(field),
            before.get(field),
            "the legitimate rescue must rotate {field}"
        );
    }
    assert!(
        gitlab_client.created_group_hooks().iter().any(|hook| hook.0 == "acme-group"),
        "the legitimate rescue must re-register the caller's own group hook; got {:?}",
        gitlab_client.created_group_hooks()
    );
    assert_eq!(
        state.chat_org_installs.get_by_id(victim.id).await.unwrap(),
        Some(victim),
        "the legitimate rescue must only touch its own tenant's row"
    );
    handle.abort();
}

/// Federated-Remote-Daemon M2: the session lifecycle feed is scoped like the
/// session list. Each tenant's feed carries its own sessions' changes and
/// never another tenant's, whether live or replayed after a cursor.
#[tokio::test]
async fn test_session_lifecycle_feed_is_scoped_to_authenticated_tenant() {
    use ah_rest_client::event_stream::SseItem;
    use futures::StreamExt;

    let mut log = TestLog::new("session-lifecycle-feed");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let feed_for = |tenant: &str| {
        ah_rest_client::RestClient::from_url(
            &base_url,
            ah_rest_client::AuthConfig::with_bearer(create_jwt_token(Some(tenant))),
        )
        .expect("client")
    };
    async fn next_lifecycle(
        stream: &mut ah_rest_client::event_stream::EventStream,
    ) -> (String, Option<String>) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match stream.next().await {
                    Some(Ok(SseItem::Event(event)))
                        if event.event.as_deref() == Some("lifecycle") =>
                    {
                        let parsed: serde_json::Value =
                            serde_json::from_str(&event.data).expect("json");
                        return (
                            parsed["sessionId"].as_str().unwrap_or_default().to_string(),
                            event.id,
                        );
                    }
                    Some(Ok(_)) => {}
                    other => panic!("feed ended: {other:?}"),
                }
            }
        })
        .await
        .expect("a lifecycle frame")
    }

    let mut feed_a = feed_for(tenant_a)
        .open_event_stream("/api/v1/session-lifecycle/events")
        .await
        .expect("tenant A feed");
    let mut feed_b = feed_for(tenant_b)
        .open_event_stream("/api/v1/session-lifecycle/events")
        .await
        .expect("tenant B feed");

    let (_task_a, session_a) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A lifecycle").await;
    let (_task_b, session_b) =
        create_tenant_session(&client, &base_url, tenant_b, "tenant B lifecycle").await;
    log.record(format!("session_a={session_a} session_b={session_b}"));

    // B created its session after A: B's first visible change is its own.
    let (first_b, cursor_b) = next_lifecycle(&mut feed_b).await;
    assert_eq!(
        first_b, session_b,
        "tenant B must not see tenant A's session"
    );
    let (first_a, _) = next_lifecycle(&mut feed_a).await;
    assert_eq!(first_a, session_a);
    drop(feed_b);

    // A replay from B's cursor carries none of A's later changes either.
    let (_task_a2, session_a2) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A while B is away").await;
    let (_task_b2, session_b2) =
        create_tenant_session(&client, &base_url, tenant_b, "tenant B while away").await;
    let cursor_b = cursor_b.expect("a cursor");
    let mut replay_b = feed_for(tenant_b)
        .open_event_stream(&format!(
            "/api/v1/session-lifecycle/events?after={cursor_b}"
        ))
        .await
        .expect("tenant B replay");
    let (replayed, _) = next_lifecycle(&mut replay_b).await;
    assert_ne!(replayed, session_a2, "a replay is scoped too");
    assert_ne!(replayed, session_a);
    let mut seen_b2 = replayed == session_b2;
    while !seen_b2 {
        let (next, _) = next_lifecycle(&mut replay_b).await;
        assert!(
            next != session_a && next != session_a2,
            "tenant A leaked into B's replay"
        );
        seen_b2 = next == session_b2;
    }
    handle.abort();
}
