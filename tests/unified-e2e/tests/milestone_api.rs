// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Milestone Progress API (M15).
//!
//! Tests `GET /api/v1/tasks/{id}/milestones` against a running in-process
//! REST server with a seeded workspace containing `.milestones.org` files.
//!
//! Unlike the M13 unit tests which test the parser directly, these tests
//! exercise the full HTTP round-trip: task creation, workspace discovery,
//! file parsing, and JSON serialization.

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{DEFAULT_TENANT_ID, Database, PoolConfig, SessionStore, TenantContext};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{
    CreateTaskRequest, MilestoneProgressResponse, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType,
};
use ah_rest_client::{RestClient, auth::AuthConfig};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::task::AbortHandle;
use tracing::info;

// =============================================================================
// Helpers
// =============================================================================

/// Return the path to the seeded workspace fixture.
fn fixture_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("fixtures/seeded-workspace")
}

/// Start an in-process REST server on a dynamic port with a known DB path.
///
/// Returns (server_addr, abort_handles, db_path).
async fn start_rest_server_with_db()
-> anyhow::Result<(std::net::SocketAddr, Vec<AbortHandle>, PathBuf)> {
    let db_path = std::env::temp_dir().join(format!(
        "ah_milestone_api_test_{}.sqlite",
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

    // Brief pause for server to start accepting connections.
    tokio::time::sleep(Duration::from_millis(100)).await;

    Ok((bind_addr, bg_abort_handles, db_path))
}

/// Copy a workspace fixture to a temp directory and initialize git.
///
/// Returns (temp_dir_handle, workspace_path). The temp_dir_handle must be
/// kept alive to prevent deletion of the temporary directory.
fn prepare_workspace(fixture_src: &Path) -> (tempfile::TempDir, PathBuf) {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace_dir = temp_dir.path().join("workspace");
    copy_dir_recursive(fixture_src, &workspace_dir);
    init_git_repo(&workspace_dir);
    (temp_dir, workspace_dir)
}

/// Recursively copy a directory.
fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir_recursive(&src_path, &dst_path);
        } else {
            std::fs::copy(&src_path, &dst_path).unwrap();
        }
    }
}

/// Initialize a git repo with an initial commit.
fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .reliable_output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(&["init", "--initial-branch", "main"]);
    run(&["add", "."]);
    run(&[
        "-c",
        "user.email=test@e2e.test",
        "-c",
        "user.name=E2E Test",
        "commit",
        "-m",
        "Initial commit",
    ]);
}

/// Create a minimal task via the REST API.
///
/// Returns the session_id from the response.
async fn create_task_via_rest(rest_client: &RestClient, workspace_path: &Path) -> String {
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Test milestone progress API".to_string(),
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

    response.session_ids[0].clone()
}

/// Look up the task_id for a given session_id by querying the SQLite database.
///
/// The REST API does not currently expose task_id in responses, so we query
/// the database directly. This is acceptable for an integration test since
/// the purpose is to test the milestones HTTP endpoint, not the task_id
/// discovery mechanism.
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
// Test 1: Basic milestone progress API
// =============================================================================

/// Test that the milestone progress API returns correct structured data
/// for the seeded workspace fixture which contains Feature.milestones.org.
#[tokio::test(flavor = "multi_thread")]
async fn test_milestone_progress_api() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

    // --- Start server ---
    let (server_addr, abort_handles, db_path) =
        start_rest_server_with_db().await.expect("Failed to start REST server");
    info!("REST server listening on {}", server_addr);

    // --- Prepare workspace ---
    let (_temp_dir, workspace_dir) = prepare_workspace(&fixture_dir());
    info!("Workspace at {}", workspace_dir.display());

    // --- Create task ---
    let base_url = format!("http://{}", server_addr);
    let rest_client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("Failed to create client");

    let session_id = create_task_via_rest(&rest_client, &workspace_dir).await;
    info!("Created task with session {}", session_id);

    // --- Discover task_id from DB ---
    let task_id = get_task_id_from_db(&db_path, &session_id).await;
    info!("Task ID: {}", task_id);

    // --- Call milestones endpoint ---
    let milestones_url = format!("http://{}/api/v1/tasks/{}/milestones", server_addr, task_id);
    let http_client = reqwest::Client::new();
    let resp = http_client
        .get(&milestones_url)
        .send()
        .await
        .expect("Milestones request should succeed");

    assert_eq!(
        resp.status().as_u16(),
        200,
        "Milestones endpoint should return 200 OK, got {}",
        resp.status()
    );

    let body: MilestoneProgressResponse = resp
        .json()
        .await
        .expect("Response should deserialize as MilestoneProgressResponse");

    // --- Assert response structure ---

    // task_id matches
    assert_eq!(body.task_id, task_id, "Response task_id must match request");

    // Exactly one milestone file (Feature.milestones.org)
    assert_eq!(
        body.files.len(),
        1,
        "Should have exactly one milestone file, got {}",
        body.files.len()
    );

    let file = &body.files[0];

    // File metadata
    assert_eq!(
        file.path, "Feature.milestones.org",
        "File path should be Feature.milestones.org"
    );
    assert_eq!(
        file.title, "Greeting and Farewell Feature Milestones",
        "File title should match #+TITLE"
    );
    assert_eq!(
        file.current_milestone.as_deref(),
        Some("M0"),
        "current_milestone should be M0"
    );
    assert_eq!(file.status, "active", "Document status should be active");
    assert_eq!(
        file.last_updated.as_deref(),
        Some("2026-04-07"),
        "last_updated should be 2026-04-07"
    );

    // Two milestones: M0 and M1
    assert_eq!(
        file.milestones.len(),
        2,
        "Should have exactly 2 milestones (M0 and M1)"
    );

    // M0: Greeting Module
    let m0 = &file.milestones[0];
    assert_eq!(m0.id, "M0", "First milestone ID should be M0");
    assert_eq!(m0.title, "Greeting Module", "M0 title");
    assert_eq!(m0.status, "planned", "M0 should be planned");
    assert_eq!(m0.deliverables.total, 3, "M0 should have 3 deliverables");
    assert_eq!(
        m0.deliverables.done, 0,
        "M0 should have 0 done deliverables"
    );
    assert_eq!(
        m0.verifications.pending, 1,
        "M0 should have 1 pending verification"
    );
    assert_eq!(
        m0.verifications.passing, 0,
        "M0 should have 0 passing verifications"
    );
    assert_eq!(
        m0.verifications.failing, 0,
        "M0 should have 0 failing verifications"
    );

    // M1: Farewell Module
    let m1 = &file.milestones[1];
    assert_eq!(m1.id, "M1", "Second milestone ID should be M1");
    assert_eq!(m1.title, "Farewell Module", "M1 title");
    assert_eq!(m1.status, "planned", "M1 should be planned");
    assert_eq!(m1.deliverables.total, 3, "M1 should have 3 deliverables");
    assert_eq!(
        m1.deliverables.done, 0,
        "M1 should have 0 done deliverables"
    );
    assert_eq!(
        m1.verifications.pending, 1,
        "M1 should have 1 pending verification"
    );
    assert_eq!(
        m1.verifications.passing, 0,
        "M1 should have 0 passing verifications"
    );
    assert_eq!(
        m1.verifications.failing, 0,
        "M1 should have 0 failing verifications"
    );

    // Summary
    assert_eq!(
        file.summary.total_milestones, 2,
        "Summary should show 2 total milestones"
    );
    assert_eq!(
        file.summary.completed_milestones, 0,
        "Summary should show 0 completed milestones"
    );
    assert_eq!(
        file.summary.progress_percent, 0,
        "Progress should be 0% (nothing completed)"
    );
    assert_eq!(
        file.summary.current_milestone_title.as_deref(),
        Some("Greeting Module"),
        "Current milestone title should be Greeting Module"
    );

    // Pending feedback (currently stubbed as empty)
    assert!(
        body.pending_feedback.is_empty(),
        "Pending feedback should be empty (feedback endpoints are stubs)"
    );

    info!("test_milestone_progress_api passed");

    // --- Cleanup ---
    for handle in &abort_handles {
        handle.abort();
    }
}

// =============================================================================
// Test 2: Multiple milestone files
// =============================================================================

/// Test that the milestones endpoint discovers and returns multiple
/// `.milestones.org` files when present in the workspace.
#[tokio::test(flavor = "multi_thread")]
async fn test_milestone_progress_multiple_files() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

    // --- Start server ---
    let (server_addr, abort_handles, db_path) =
        start_rest_server_with_db().await.expect("Failed to start REST server");

    // --- Prepare workspace with an extra milestone file ---
    let (_temp_dir, workspace_dir) = prepare_workspace(&fixture_dir());

    // Write a second milestone file with one completed milestone
    let second_milestone = r#"#+TITLE: Infrastructure Milestones

* Document
  :PROPERTIES:
  :current_milestone: M1
  :last_updated: 2026-04-07
  :status: active
  :END:

* Milestones

** M0: CI Setup
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Create .github/workflows/ci.yml
    - [x] Add linting step

*** Verification
    - test_name: test_ci_pipeline
      description: CI pipeline runs successfully
      status: passing

** M1: Deployment
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [x] Create Dockerfile
    - [ ] Add Kubernetes manifests
    - [ ] Configure secrets

*** Verification
    - test_name: test_docker_build
      description: Docker image builds successfully
      status: passing
    - test_name: test_k8s_deploy
      description: K8s deployment succeeds
      status: pending
"#;

    std::fs::write(
        workspace_dir.join("Infrastructure.milestones.org"),
        second_milestone,
    )
    .expect("Failed to write second milestone file");

    // Re-add and commit to git so the workspace is clean
    let run_git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&workspace_dir)
            .reliable_output()
            .unwrap()
    };
    run_git(&["add", "."]);
    run_git(&[
        "-c",
        "user.email=test@e2e.test",
        "-c",
        "user.name=E2E Test",
        "commit",
        "-m",
        "Add infrastructure milestones",
    ]);

    // --- Create task ---
    let base_url = format!("http://{}", server_addr);
    let rest_client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("Failed to create client");

    let session_id = create_task_via_rest(&rest_client, &workspace_dir).await;
    let task_id = get_task_id_from_db(&db_path, &session_id).await;

    // --- Call milestones endpoint ---
    let milestones_url = format!("http://{}/api/v1/tasks/{}/milestones", server_addr, task_id);
    let resp: MilestoneProgressResponse = reqwest::get(&milestones_url)
        .await
        .expect("Request should succeed")
        .json()
        .await
        .expect("Should deserialize");

    // --- Assertions ---

    assert_eq!(resp.task_id, task_id);
    assert_eq!(
        resp.files.len(),
        2,
        "Should have 2 milestone files, got {}",
        resp.files.len()
    );

    // Files are sorted by path (discover_milestone_files sorts them)
    let feature_file = resp
        .files
        .iter()
        .find(|f| f.path == "Feature.milestones.org")
        .expect("Should contain Feature.milestones.org");
    let infra_file = resp
        .files
        .iter()
        .find(|f| f.path == "Infrastructure.milestones.org")
        .expect("Should contain Infrastructure.milestones.org");

    // Feature file: unchanged from fixture
    assert_eq!(feature_file.milestones.len(), 2);
    assert_eq!(feature_file.summary.total_milestones, 2);
    assert_eq!(feature_file.summary.completed_milestones, 0);
    assert_eq!(feature_file.summary.progress_percent, 0);

    // Infrastructure file: M0 completed, M1 in_progress
    assert_eq!(
        infra_file.title, "Infrastructure Milestones",
        "Infra file title"
    );
    assert_eq!(
        infra_file.current_milestone.as_deref(),
        Some("M1"),
        "Current milestone should be M1"
    );
    assert_eq!(infra_file.milestones.len(), 2, "Should have M0 and M1");

    let infra_m0 = &infra_file.milestones[0];
    assert_eq!(infra_m0.id, "M0");
    assert_eq!(infra_m0.title, "CI Setup");
    assert_eq!(infra_m0.status, "completed");
    assert_eq!(infra_m0.deliverables.total, 2);
    assert_eq!(infra_m0.deliverables.done, 2);
    assert_eq!(infra_m0.verifications.passing, 1);
    assert_eq!(infra_m0.verifications.pending, 0);

    let infra_m1 = &infra_file.milestones[1];
    assert_eq!(infra_m1.id, "M1");
    assert_eq!(infra_m1.title, "Deployment");
    assert_eq!(infra_m1.status, "in_progress");
    assert_eq!(infra_m1.deliverables.total, 3);
    assert_eq!(infra_m1.deliverables.done, 1);
    assert_eq!(infra_m1.verifications.passing, 1);
    assert_eq!(infra_m1.verifications.pending, 1);
    assert_eq!(infra_m1.verifications.failing, 0);

    // Summary: 1 of 2 completed = 50%
    assert_eq!(infra_file.summary.total_milestones, 2);
    assert_eq!(infra_file.summary.completed_milestones, 1);
    assert_eq!(infra_file.summary.progress_percent, 50);
    assert_eq!(
        infra_file.summary.current_milestone_title.as_deref(),
        Some("Deployment"),
        "Current milestone title should be Deployment"
    );

    info!("test_milestone_progress_multiple_files passed");

    // --- Cleanup ---
    for handle in &abort_handles {
        handle.abort();
    }
}

// =============================================================================
// Test 3: Pending feedback inclusion
// =============================================================================

/// Test that the milestones response includes the pending_feedback field.
///
/// Since feedback endpoints are currently stubs, this verifies the field
/// is present and empty. When feedback is implemented, this test should
/// be extended to create a feedback request and verify it appears.
#[tokio::test(flavor = "multi_thread")]
async fn test_milestone_progress_pending_feedback_empty() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

    let (server_addr, abort_handles, db_path) =
        start_rest_server_with_db().await.expect("Failed to start REST server");

    let (_temp_dir, workspace_dir) = prepare_workspace(&fixture_dir());

    let base_url = format!("http://{}", server_addr);
    let rest_client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("Failed to create client");

    let session_id = create_task_via_rest(&rest_client, &workspace_dir).await;
    let task_id = get_task_id_from_db(&db_path, &session_id).await;

    // Call milestones endpoint
    let milestones_url = format!("http://{}/api/v1/tasks/{}/milestones", server_addr, task_id);
    let resp: MilestoneProgressResponse = reqwest::get(&milestones_url)
        .await
        .expect("Request should succeed")
        .json()
        .await
        .expect("Should deserialize");

    // pending_feedback field must be present and empty
    assert!(
        resp.pending_feedback.is_empty(),
        "pending_feedback should be an empty array (feedback is currently stubbed), got {} items",
        resp.pending_feedback.len()
    );

    // The field should serialize as an empty JSON array (not null/missing).
    // Verify via raw JSON to ensure the serialization format is correct.
    let raw_resp = reqwest::get(&milestones_url).await.unwrap().text().await.unwrap();
    let raw_json: serde_json::Value = serde_json::from_str(&raw_resp).unwrap();

    assert!(
        raw_json.get("pendingFeedback").is_some(),
        "Response JSON must contain 'pendingFeedback' field"
    );
    assert_eq!(
        raw_json["pendingFeedback"],
        serde_json::json!([]),
        "pendingFeedback must be an empty array"
    );

    // Also verify the camelCase serialization of other fields
    assert!(
        raw_json.get("taskId").is_some(),
        "Response must use camelCase: taskId"
    );
    assert!(
        raw_json.get("files").is_some(),
        "Response must contain 'files' field"
    );

    let first_file = &raw_json["files"][0];
    assert!(
        first_file.get("currentMilestone").is_some(),
        "File must use camelCase: currentMilestone"
    );
    assert!(
        first_file.get("lastUpdated").is_some(),
        "File must use camelCase: lastUpdated"
    );

    let first_milestone = &first_file["milestones"][0];
    assert!(
        first_milestone.get("deliverables").is_some(),
        "Milestone must contain 'deliverables'"
    );
    assert!(
        first_milestone.get("verifications").is_some(),
        "Milestone must contain 'verifications'"
    );

    info!("test_milestone_progress_pending_feedback_empty passed");

    for handle in &abort_handles {
        handle.abort();
    }
}

// =============================================================================
// Test 4: Error cases
// =============================================================================

/// Test that requesting milestones for a non-existent task returns 404.
#[tokio::test(flavor = "multi_thread")]
async fn test_milestone_progress_task_not_found() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

    let (server_addr, abort_handles, _db_path) =
        start_rest_server_with_db().await.expect("Failed to start REST server");

    let fake_task_id = uuid::Uuid::new_v4().to_string();
    let milestones_url = format!(
        "http://{}/api/v1/tasks/{}/milestones",
        server_addr, fake_task_id
    );

    let resp = reqwest::get(&milestones_url).await.expect("Request should complete");

    assert_eq!(
        resp.status().as_u16(),
        404,
        "Non-existent task should return 404, got {}",
        resp.status()
    );

    info!("test_milestone_progress_task_not_found passed");

    for handle in &abort_handles {
        handle.abort();
    }
}
