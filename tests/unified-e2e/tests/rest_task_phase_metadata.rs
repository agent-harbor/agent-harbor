// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for task phase metadata fields (phase, executive_summary, elapsed_ms).
//!
//! Verifies that `GET /api/v1/tasks/{id}` returns the new metadata fields:
//! - `phase`: read from `.ah/loop-state/loop-state.json`
//! - `executive_summary`: read from `.ah/loop-state/loop-state.json`
//! - `elapsed_ms`: computed from `created_at`

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{DEFAULT_TENANT_ID, Database, PoolConfig, SessionStore, TenantContext};
use ah_rest_api_contract::{
    CreateTaskRequest, LongHorizonTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType,
};
use ah_rest_client::{RestClient, auth::AuthConfig};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::task::AbortHandle;
use unified_e2e::test_prereqs::init_git_repo_with_initial_commit;

// =============================================================================
// Helpers
// =============================================================================

/// Start an in-process REST server on a dynamic port.
///
/// Returns (server_addr, abort_handles, db_path).
async fn start_rest_server() -> anyhow::Result<(std::net::SocketAddr, Vec<AbortHandle>, PathBuf)> {
    let db_path = std::env::temp_dir().join(format!(
        "ah_task_phase_test_{}.sqlite",
        uuid::Uuid::new_v4().as_simple()
    ));

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: db_path.to_string_lossy().to_string(),
        ..Default::default()
    };

    let deps = DefaultServerDependencies::new(config.clone()).await?;
    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();

    let server = Server::with_state(config, state).await?;
    let bound_server = server.bind().await?;
    let bind_addr = bound_server.local_addr();

    let server_handle = tokio::spawn(async move {
        if let Err(e) = bound_server.serve().await {
            tracing::warn!("REST server error: {}", e);
        }
    });
    bg_abort_handles.push(server_handle.abort_handle());

    tokio::time::sleep(Duration::from_millis(100)).await;

    Ok((bind_addr, bg_abort_handles, db_path))
}

/// Initialize a git repo with an initial commit.
fn init_git_repo(dir: &Path) {
    init_git_repo_with_initial_commit(dir, "Initial commit")
        .expect("workspace git initialization should succeed");
}

/// Create a minimal task via the REST API. Returns (task_id, session_id).
async fn create_task_via_rest(rest_client: &RestClient, workspace_path: &Path) -> (String, String) {
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Test task phase metadata".to_string(),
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
        workspace_path: Some(workspace_path.to_string_lossy().to_string()),
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "test".to_string(),
            },
            model: "test-model".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Test Agent".to_string()),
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
        labels: std::collections::HashMap::new(),
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        webhooks: vec![],
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    };

    let response = rest_client.create_task(&request).await.expect("Task creation should succeed");

    assert!(
        !response.session_ids.is_empty(),
        "Task creation must return at least one session ID"
    );

    (response.task_id, response.session_ids[0].clone())
}

/// Look up the task_id for a session from the database.
#[allow(dead_code)]
async fn get_task_id_from_db(db_path: &Path, session_id: &str) -> String {
    let db_url = format!("sqlite:{}", db_path.display());
    let db = Database::open(&db_url, &PoolConfig::default())
        .await
        .expect("Failed to open test database");

    let tenant_ctx = TenantContext::new(ah_local_db::TenantId::new(DEFAULT_TENANT_ID).unwrap());

    let session_store = SessionStore::new(db.pool(), &tenant_ctx);
    let session = session_store
        .get(session_id)
        .await
        .expect("DB query should succeed")
        .unwrap_or_else(|| panic!("Session {} not found in database", session_id));

    session
        .task_id
        .unwrap_or_else(|| panic!("Session {} has no task_id", session_id))
}

// =============================================================================
// Tests
// =============================================================================

/// Test that GET /api/v1/tasks/{id} returns phase and executive_summary
/// when a loop-state.json file exists in the workspace.
#[tokio::test(flavor = "multi_thread")]
async fn test_get_task_with_loop_state_metadata() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();

    // 1. Start server
    let (server_addr, _abort_handles, _db_path) =
        start_rest_server().await.expect("Failed to start REST server");

    let base_url: url::Url = format!("http://{}", server_addr).parse().unwrap();
    let rest_client = RestClient::new(base_url.clone(), AuthConfig::with_api_key("test"));

    // 2. Prepare workspace with loop-state.json
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir).unwrap();

    // Create .ah/loop-state/loop-state.json with phase and executive_summary
    let loop_state_dir = workspace_dir.join(".ah").join("loop-state");
    std::fs::create_dir_all(&loop_state_dir).unwrap();
    std::fs::write(
        loop_state_dir.join("loop-state.json"),
        serde_json::json!({
            "phase": "implementation",
            "executiveSummary": "Building the auth module with JWT support"
        })
        .to_string(),
    )
    .unwrap();

    // Initialize git repo
    init_git_repo(&workspace_dir);

    // 3. Create a task
    let (task_id, _session_id) = create_task_via_rest(&rest_client, &workspace_dir).await;

    // 4. Fetch the task via GET /api/v1/tasks/{id}
    let task: LongHorizonTaskResponse = rest_client
        .get_task(&task_id)
        .await
        .expect("GET /api/v1/tasks/{id} should succeed");

    // 5. Verify the new metadata fields
    assert_eq!(task.id, task_id);
    assert_eq!(task.phase.as_deref(), Some("implementation"));
    assert_eq!(
        task.executive_summary.as_deref(),
        Some("Building the auth module with JWT support")
    );
    assert!(
        task.elapsed_ms.is_some(),
        "elapsed_ms should be computed from created_at"
    );
    // elapsed_ms should be non-negative (task was just created, so very small)
    assert!(
        task.elapsed_ms.unwrap() < 60_000,
        "elapsed_ms should be reasonable (< 60s for a just-created task)"
    );
}

/// Test that GET /api/v1/tasks/{id} returns None for phase and
/// executive_summary when no loop-state.json exists.
#[tokio::test(flavor = "multi_thread")]
async fn test_get_task_without_loop_state() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();

    // 1. Start server
    let (server_addr, _abort_handles, _db_path) =
        start_rest_server().await.expect("Failed to start REST server");

    let base_url: url::Url = format!("http://{}", server_addr).parse().unwrap();
    let rest_client = RestClient::new(base_url.clone(), AuthConfig::with_api_key("test"));

    // 2. Prepare workspace WITHOUT loop-state.json
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir).unwrap();
    init_git_repo(&workspace_dir);

    // 3. Create a task
    let (task_id, _session_id) = create_task_via_rest(&rest_client, &workspace_dir).await;

    // 4. Fetch the task via GET /api/v1/tasks/{id}
    let task: LongHorizonTaskResponse = rest_client
        .get_task(&task_id)
        .await
        .expect("GET /api/v1/tasks/{id} should succeed");

    // 5. Verify phase and executive_summary are None
    assert_eq!(task.id, task_id);
    assert!(
        task.phase.is_none(),
        "phase should be None without loop-state.json"
    );
    assert!(
        task.executive_summary.is_none(),
        "executive_summary should be None without loop-state.json"
    );
    // elapsed_ms should still be present
    assert!(
        task.elapsed_ms.is_some(),
        "elapsed_ms should always be computed"
    );
}

/// Test that CreateTaskResponse also includes the phase metadata fields
/// (all None for a freshly created task).
#[tokio::test(flavor = "multi_thread")]
async fn test_create_task_response_has_phase_fields() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();

    // 1. Start server
    let (server_addr, _abort_handles, _db_path) =
        start_rest_server().await.expect("Failed to start REST server");

    let base_url: url::Url = format!("http://{}", server_addr).parse().unwrap();
    let rest_client = RestClient::new(base_url.clone(), AuthConfig::with_api_key("test"));

    // 2. Prepare workspace
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir).unwrap();
    init_git_repo(&workspace_dir);

    // 3. Create a task and check the response directly
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Test create response fields".to_string(),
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
        workspace_path: Some(workspace_dir.to_string_lossy().to_string()),
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "test".to_string(),
            },
            model: "test-model".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Test Agent".to_string()),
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
        labels: std::collections::HashMap::new(),
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        webhooks: vec![],
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    };

    let response = rest_client.create_task(&request).await.expect("Task creation should succeed");

    // For a freshly created task, all phase metadata fields should be None
    assert!(
        response.phase.is_none(),
        "phase should be None for freshly created task"
    );
    assert!(
        response.executive_summary.is_none(),
        "executive_summary should be None for freshly created task"
    );
    assert!(
        response.elapsed_ms.is_none(),
        "elapsed_ms should be None for freshly created task"
    );
}
