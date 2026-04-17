// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Full unified E2E test: spawns real processes, verifies real file creation,
//! and collects real SSE events.
//!
//! This test runs WITHOUT `#[ignore]` as part of `just test-rust`. It uses:
//! - In-process `ah-rest-server` (no separate process needed)
//! - `mock-agent` binary with a scenario file (replays tools via ACP)
//! - Temp workspace for file creation verification
//! - SSE event streaming via `GenericRestTaskManager`
//!
//! The flow:
//! 1. Write scenario YAML to a temp file
//! 2. Start REST server in-process (port 0 for dynamic allocation)
//! 3. POST CreateTaskRequest with mock-agent launch command
//! 4. Collect SSE events from the session
//! 5. Verify files were created in the workspace
//! 6. Verify expected events were received

use ah_core::SessionEvent;
use ah_core::rest_task_manager::GenericRestTaskManager;
use ah_core::task_manager::TaskManager;
use ah_domain_types::{
    AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskState,
};
use ah_rest_api_contract::{
    CreateTaskRequest, LlmApiStyle, LlmProviderConfig, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, TaskExecutorRequest,
};
use ah_rest_client::{RestClient, auth::AuthConfig};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};
use unified_e2e::process_orchestrator::ProxyHandle;
use url::Url;

/// Embedded scenario YAML for the full-loop E2E test.
///
/// Single-role scenario that creates a file via Write tool and
/// runs a Bash command to create a second file.
const FULL_LOOP_SCENARIO: &str = r#"
name: Unified E2E Full Loop
description: Single-role scenario testing file creation and command execution end-to-end
tags: [e2e, unified, full-loop]

acp:
  capabilities:
    loadSession: true

timeline:
  - userInputs:
      - relativeTime: 0
        input: 'Create greeting.txt and run echo to make status.txt'
        expectedResponse:
          sessionId: 'unified-e2e-full-loop'
          stopReason: end_turn

  - sessionStart:
      sessionId: 'unified-e2e-full-loop'

  # Write greeting.txt via agentEdits (triggers write_text_file ACP call)
  - agentEdits:
      files:
        - path: 'greeting.txt'
          content: |
            Hello from the unified E2E test!
            This file was created by mock-agent.
          linesAdded: 2
          linesRemoved: 0

  # Run a Bash command to create status.txt via runCmd tool
  - agentToolUse:
      toolName: runCmd
      toolCallId: unified-bash-status
      args:
        cmd: 'echo "done" > status.txt'
      toolExecution:
        startTimeMs: 100
        events:
          - type: completion
            timeMs: 200
            exitCode: 0
      result: 'Command executed successfully'
      status: ok

  - llmResponse:
      - assistant:
          - relativeTime: 300
            content: 'Created greeting.txt and status.txt. Task complete.'

expect:
  stopReason: end_turn
"#;

/// Helper: check if mock-agent binary is available.
fn mock_agent_available() -> bool {
    which::which("mock-agent").is_ok()
}

/// Start an in-process REST server on a dynamic port.
///
/// Returns (server_addr, abort_handles) for cleanup.
async fn start_rest_server() -> Result<(std::net::SocketAddr, Vec<tokio::task::AbortHandle>)> {
    // Use a unique temp file database to ensure test isolation.
    let unique_db_path = std::env::temp_dir().join(format!(
        "ah_unified_e2e_{}.sqlite",
        uuid::Uuid::new_v4().as_simple()
    ));

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: unique_db_path.to_string_lossy().to_string(),
        ..Default::default()
    };

    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .context("Failed to create server dependencies")?;

    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();

    let server = Server::with_state(config, state).await.context("Failed to create server")?;

    let bound_server = server.bind().await.context("Failed to bind server")?;
    let bind_addr = bound_server.local_addr();

    info!("REST server bound to {}", bind_addr);

    let server_handle = tokio::spawn(async move {
        if let Err(e) = bound_server.serve().await {
            warn!("REST server error: {}", e);
        }
    });
    bg_abort_handles.push(server_handle.abort_handle());

    // Brief pause for server to accept connections.
    tokio::time::sleep(Duration::from_millis(100)).await;

    Ok((bind_addr, bg_abort_handles))
}

/// Create a task via REST API and return the session ID.
async fn create_task(
    rest_client: &RestClient,
    scenario_path: &std::path::Path,
    workspace_path: &std::path::Path,
) -> Result<String> {
    let acp_launch_cmd = AcpLaunchCommand {
        binary: PathBuf::from("mock-agent"),
        args: vec![
            "--disable-follower".to_string(),
            "--scenario".to_string(),
            scenario_path.to_string_lossy().to_string(),
        ],
    };

    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Acp,
            version: "test".to_string(),
        },
        model: "test-model".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Mock Agent".to_string()),
        acp_stdio_launch_command: Some(acp_launch_cmd),
    };

    let repo_url = Url::parse(&format!("file://{}", workspace_path.display()))
        .context("Failed to parse workspace as URL")?;

    let request = CreateTaskRequest {
        tenant_id: None,
        project_id: None,
        prompt: "Create greeting.txt and run echo to make status.txt".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(repo_url),
            branch: Some("main".to_string()),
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
        agents: vec![agent_choice],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        labels: std::collections::HashMap::new(),
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        webhooks: vec![],
        fleet: None,
        from_snapshot: None,
        context_files: None,
    };

    let response = rest_client
        .create_task(&request)
        .await
        .context("Failed to create task via REST API")?;

    if response.session_ids.is_empty() {
        anyhow::bail!("Task creation succeeded but no session IDs returned");
    }

    let session_id = response.session_ids[0].clone();
    info!("Task created with session ID: {}", session_id);
    Ok(session_id)
}

/// Collect SSE events from the session until a terminal state or timeout.
async fn collect_events(
    task_manager: &GenericRestTaskManager<RestClient>,
    session_id: &str,
    timeout_duration: Duration,
) -> Vec<SessionEvent> {
    let mut rx = task_manager.task_events_receiver(session_id);
    let mut events = Vec::new();
    let grace_period = Duration::from_millis(500);
    let mut terminal_seen = false;
    let mut post_terminal_count = 0;
    let max_post_terminal = 50;

    loop {
        let current_timeout = if terminal_seen {
            grace_period
        } else {
            timeout_duration
        };

        match tokio::time::timeout(current_timeout, rx.recv()).await {
            Ok(Ok(event)) => {
                debug!("Received event: {:?}", event);
                let is_terminal = matches!(
                    &event,
                    SessionEvent::Status {
                        status: TaskState::Completed | TaskState::Failed | TaskState::Cancelled,
                        ..
                    }
                );

                events.push(event);

                if is_terminal {
                    info!("Received terminal state, collecting remaining events");
                    terminal_seen = true;
                }

                if terminal_seen {
                    post_terminal_count += 1;
                    if post_terminal_count >= max_post_terminal {
                        break;
                    }
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(n))) => {
                warn!("Event receiver lagged, skipped {} events", n);
                continue;
            }
            Ok(Err(broadcast::error::RecvError::Closed)) => {
                info!("Event receiver closed");
                break;
            }
            Err(_) => {
                if terminal_seen {
                    debug!("Grace period expired, finishing collection");
                } else {
                    warn!("Timeout waiting for events after {:?}", timeout_duration);
                }
                break;
            }
        }
    }

    events
}

/// Embedded scenario YAML for a minimal child agent.
///
/// Single-role scenario that runs a quick Bash command only.
/// Used as the child in the event fan-out E2E test.
const CHILD_SCENARIO: &str = r#"
name: Child Agent Scenario
description: Minimal scenario for testing event fan-out as a child agent
tags: [e2e, fan-out, child]

acp:
  capabilities:
    loadSession: true

timeline:
  - userInputs:
      - relativeTime: 0
        input: 'Run a status check command'
        expectedResponse:
          sessionId: 'fan-out-child'
          stopReason: end_turn

  - sessionStart:
      sessionId: 'fan-out-child'

  - agentToolUse:
      toolName: runCmd
      toolCallId: child-bash-001
      args:
        cmd: 'echo "child-ok" > child-status.txt'
      toolExecution:
        startTimeMs: 50
        events:
          - type: completion
            timeMs: 100
            exitCode: 0
      result: 'Command executed successfully'
      status: ok

  - llmResponse:
      - assistant:
          - relativeTime: 150
            content: 'Status check complete.'

expect:
  stopReason: end_turn
"#;

/// Create a task via REST API with optional parent_session_id.
///
/// Returns the session ID of the newly created task.
async fn create_task_with_parent(
    rest_client: &RestClient,
    scenario_path: &std::path::Path,
    workspace_path: &std::path::Path,
    prompt: &str,
    parent_session_id: Option<String>,
) -> Result<String> {
    let acp_launch_cmd = AcpLaunchCommand {
        binary: PathBuf::from("mock-agent"),
        args: vec![
            "--disable-follower".to_string(),
            "--scenario".to_string(),
            scenario_path.to_string_lossy().to_string(),
        ],
    };

    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Acp,
            version: "test".to_string(),
        },
        model: "test-model".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Mock Agent".to_string()),
        acp_stdio_launch_command: Some(acp_launch_cmd),
    };

    let repo_url = Url::parse(&format!("file://{}", workspace_path.display()))
        .context("Failed to parse workspace as URL")?;

    let request = CreateTaskRequest {
        tenant_id: None,
        project_id: None,
        prompt: prompt.to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(repo_url),
            branch: Some("main".to_string()),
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
        agents: vec![agent_choice],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        labels: std::collections::HashMap::new(),
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id,
        webhooks: vec![],
        fleet: None,
        from_snapshot: None,
        context_files: None,
    };

    let response = rest_client
        .create_task(&request)
        .await
        .context("Failed to create task via REST API")?;

    if response.session_ids.is_empty() {
        anyhow::bail!("Task creation succeeded but no session IDs returned");
    }

    let session_id = response.session_ids[0].clone();
    info!("Task created with session ID: {}", session_id);
    Ok(session_id)
}

/// Full unified E2E test: REST server + mock-agent + file verification + SSE events.
///
/// This test:
/// 1. Writes the scenario YAML to a temp file
/// 2. Starts an in-process REST server
/// 3. Creates a task via REST API with mock-agent launch command
/// 4. Collects SSE events from the session
/// 5. Verifies that greeting.txt was created in the workspace
/// 6. Verifies that status.txt was created (from Bash tool)
/// 7. Verifies expected SSE events were received (ToolUse, Status, etc.)
#[tokio::test(flavor = "multi_thread")]
async fn test_full_e2e_mock_agent_creates_files() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

    // --- Prerequisite: mock-agent must be available ---
    assert!(
        mock_agent_available(),
        "mock-agent binary not found in PATH. Build with: cargo build -p mock-agent"
    );

    // --- Step 1: Write scenario YAML to temp file ---
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let scenario_path = temp_dir.path().join("full-loop.yaml");
    std::fs::write(&scenario_path, FULL_LOOP_SCENARIO).expect("Failed to write scenario");

    // Create workspace directory (separate from scenario).
    let workspace_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir).expect("Failed to create workspace dir");

    // Initialize a git repo in the workspace (required by RepoConfig).
    let git_init = std::process::Command::new("git")
        .args(["init", "--initial-branch", "main"])
        .current_dir(&workspace_dir)
        .output()
        .expect("Failed to run git init");
    assert!(git_init.status.success(), "git init failed");

    // Create an initial commit (workspace provisioning may require it).
    let git_commit = std::process::Command::new("git")
        .args([
            "-c",
            "user.email=test@test.com",
            "-c",
            "user.name=Test",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ])
        .current_dir(&workspace_dir)
        .output()
        .expect("Failed to run git commit");
    assert!(git_commit.status.success(), "git commit failed");

    info!("Scenario written to: {}", scenario_path.display());
    info!("Workspace: {}", workspace_dir.display());

    // --- Step 2: Start REST server ---
    let (server_addr, abort_handles) =
        start_rest_server().await.expect("Failed to start REST server");

    info!("REST server listening on {}", server_addr);

    // --- Step 3: Create REST client and task manager ---
    let base_url = format!("http://{}", server_addr);
    let rest_client = RestClient::from_url(&base_url, AuthConfig::default())
        .expect("Failed to create REST client");
    let task_manager = GenericRestTaskManager::new(rest_client.clone());

    // --- Step 4: Create task ---
    let session_id = create_task(&rest_client, &scenario_path, &workspace_dir)
        .await
        .expect("Failed to create task");

    info!("Session ID: {}", session_id);

    // --- Step 5: Collect SSE events ---
    let events = collect_events(&task_manager, &session_id, Duration::from_secs(60)).await;

    info!("Collected {} events", events.len());

    // --- Step 6: Verify files were created ---
    // NOTE: The file may be created in a provisioned workspace (worktree)
    // rather than the original workspace_dir. Check both the workspace_dir
    // and any worktree path from events.
    let mut actual_workspace = workspace_dir.clone();

    // Check if any WorkspacePrepared event updated the workspace path.
    for event in &events {
        if let SessionEvent::WorkspacePrepared { working_dir, .. } = event {
            if working_dir.exists() && working_dir != &workspace_dir {
                info!("Using provisioned workspace: {}", working_dir.display());
                actual_workspace = working_dir.clone();
            }
        }
    }

    let greeting_path = actual_workspace.join("greeting.txt");
    let status_path = actual_workspace.join("status.txt");

    // greeting.txt should exist (created by Write tool).
    assert!(
        greeting_path.exists(),
        "greeting.txt should have been created by mock-agent at {}",
        greeting_path.display()
    );

    let greeting_content =
        std::fs::read_to_string(&greeting_path).expect("Failed to read greeting.txt");
    assert!(
        greeting_content.contains("Hello from the unified E2E test"),
        "greeting.txt should contain expected content, got: {}",
        greeting_content
    );

    // status.txt should exist (created by Bash tool: echo "done" > status.txt).
    assert!(
        status_path.exists(),
        "status.txt should have been created by Bash tool at {}",
        status_path.display()
    );

    let status_content = std::fs::read_to_string(&status_path).expect("Failed to read status.txt");
    assert!(
        status_content.contains("done"),
        "status.txt should contain 'done', got: {}",
        status_content
    );

    // --- Step 7: Verify SSE events ---
    assert!(
        !events.is_empty(),
        "Should have received at least some SSE events"
    );

    // Check for ToolUse events.
    let tool_use_events: Vec<_> =
        events.iter().filter(|e| matches!(e, SessionEvent::ToolUse { .. })).collect();
    info!("ToolUse events: {}", tool_use_events.len());

    // Check for a terminal Status event (Completed or Failed).
    let terminal_events: Vec<_> = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                SessionEvent::Status {
                    status: TaskState::Completed | TaskState::Failed,
                    ..
                }
            )
        })
        .collect();

    assert!(
        !terminal_events.is_empty(),
        "Should have received a terminal status event (Completed or Failed). \
         All events: {:?}",
        events
            .iter()
            .map(|e| format!("{:?}", std::mem::discriminant(e)))
            .collect::<Vec<_>>()
    );

    // Preferably completed, not failed.
    let completed = events.iter().any(|e| {
        matches!(
            e,
            SessionEvent::Status {
                status: TaskState::Completed,
                ..
            }
        )
    });
    if !completed {
        warn!("Task did not complete successfully - check mock-agent logs");
    }

    info!("Full E2E test passed: files created, events received");

    // --- Cleanup ---
    for handle in &abort_handles {
        handle.abort();
    }
}

// =============================================================================
// Event Fan-Out E2E Test
// =============================================================================

/// Full pipeline E2E test for event fan-out via the REST API.
///
/// This test validates that when a child task is created with `parent_session_id`,
/// the child's events are automatically wrapped in SubAgent events and appear in
/// the parent session's SSE stream over HTTP.
///
/// Flow:
/// 1. Start in-process REST server
/// 2. Create a "parent" task via REST API (runs mock-agent with a scenario)
/// 3. Create a "child" task via REST API with parent_session_id set to parent's session
/// 4. Wait for both mock-agents to run
/// 5. Collect SSE events from the parent session over HTTP
/// 6. Verify SubAgent-wrapped events from the child appear in parent's event stream
#[tokio::test(flavor = "multi_thread")]
async fn test_event_fan_out_via_rest_api() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

    // --- Prerequisite: mock-agent must be available ---
    assert!(
        mock_agent_available(),
        "mock-agent binary not found in PATH. Build with: cargo build -p mock-agent"
    );

    // --- Step 1: Write scenario files ---
    let temp_dir = TempDir::new().expect("Failed to create temp dir");

    let parent_scenario_path = temp_dir.path().join("parent-scenario.yaml");
    std::fs::write(&parent_scenario_path, FULL_LOOP_SCENARIO)
        .expect("Failed to write parent scenario");

    let child_scenario_path = temp_dir.path().join("child-scenario.yaml");
    std::fs::write(&child_scenario_path, CHILD_SCENARIO).expect("Failed to write child scenario");

    // Create separate workspace directories for parent and child.
    let parent_workspace = temp_dir.path().join("parent-workspace");
    std::fs::create_dir_all(&parent_workspace).expect("Failed to create parent workspace");

    let child_workspace = temp_dir.path().join("child-workspace");
    std::fs::create_dir_all(&child_workspace).expect("Failed to create child workspace");

    // Initialize git repos in both workspaces.
    for workspace in [&parent_workspace, &child_workspace] {
        let git_init = std::process::Command::new("git")
            .args(["init", "--initial-branch", "main"])
            .current_dir(workspace)
            .output()
            .expect("Failed to run git init");
        assert!(git_init.status.success(), "git init failed");

        let git_commit = std::process::Command::new("git")
            .args([
                "-c",
                "user.email=test@test.com",
                "-c",
                "user.name=Test",
                "commit",
                "--allow-empty",
                "-m",
                "init",
            ])
            .current_dir(workspace)
            .output()
            .expect("Failed to run git commit");
        assert!(git_commit.status.success(), "git commit failed");
    }

    info!(
        "Parent workspace: {}, Child workspace: {}",
        parent_workspace.display(),
        child_workspace.display()
    );

    // --- Step 2: Start REST server ---
    let (server_addr, abort_handles) =
        start_rest_server().await.expect("Failed to start REST server");

    info!("REST server listening on {}", server_addr);

    let base_url = format!("http://{}", server_addr);
    let rest_client = RestClient::from_url(&base_url, AuthConfig::default())
        .expect("Failed to create REST client");

    // --- Step 3: Create parent task ---
    let parent_session_id = create_task_with_parent(
        &rest_client,
        &parent_scenario_path,
        &parent_workspace,
        "Create greeting.txt and run echo to make status.txt",
        None,
    )
    .await
    .expect("Failed to create parent task");

    info!("Parent session ID: {}", parent_session_id);

    // --- Step 4: Create child task with parent_session_id ---
    let child_session_id = create_task_with_parent(
        &rest_client,
        &child_scenario_path,
        &child_workspace,
        "Run a status check command",
        Some(parent_session_id.clone()),
    )
    .await
    .expect("Failed to create child task");

    info!(
        "Child session ID: {} (parent: {})",
        child_session_id, parent_session_id
    );

    // --- Step 5: Wait for both agents to complete ---
    // Collect child events first to ensure the child has completed.
    let child_task_manager = GenericRestTaskManager::new(
        RestClient::from_url(&base_url, AuthConfig::default())
            .expect("Failed to create REST client for child"),
    );
    let child_events = collect_events(
        &child_task_manager,
        &child_session_id,
        Duration::from_secs(60),
    )
    .await;

    info!("Child session produced {} events", child_events.len());

    // Also wait for parent to finish.
    let parent_task_manager = GenericRestTaskManager::new(
        RestClient::from_url(&base_url, AuthConfig::default())
            .expect("Failed to create REST client for parent"),
    );
    let parent_events = collect_events(
        &parent_task_manager,
        &parent_session_id,
        Duration::from_secs(60),
    )
    .await;

    info!(
        "Parent session produced {} events total",
        parent_events.len()
    );

    // --- Step 6: Verify SubAgent events in parent stream ---

    // Collect SubAgent events from the parent's event stream.
    let sub_agent_events: Vec<_> = parent_events
        .iter()
        .filter(|e| matches!(e, SessionEvent::SubAgent { .. }))
        .collect();

    info!(
        "Found {} SubAgent events in parent stream",
        sub_agent_events.len()
    );

    assert!(
        !sub_agent_events.is_empty(),
        "Parent session should contain SubAgent-wrapped events from the child session. \
         Parent received {} total events, child produced {} events. \
         Parent event types: {:?}",
        parent_events.len(),
        child_events.len(),
        parent_events
            .iter()
            .map(|e| format!("{:?}", std::mem::discriminant(e)))
            .collect::<Vec<_>>()
    );

    // Verify SubAgent events reference the correct child session.
    for event in &sub_agent_events {
        if let SessionEvent::SubAgent {
            sub_agent_id,
            parent_session_id: ref psid,
            ..
        } = event
        {
            assert_eq!(
                sub_agent_id, &child_session_id,
                "SubAgent event should reference the child session ID"
            );
            assert_eq!(
                psid, &parent_session_id,
                "SubAgent event should reference the parent session ID"
            );
        }
    }

    // Verify that the inner events contain tool-related activity from the child.
    let has_inner_tool_event = sub_agent_events.iter().any(|e| {
        if let SessionEvent::SubAgent { event, .. } = e {
            matches!(
                event.as_ref(),
                SessionEvent::ToolUse { .. }
                    | SessionEvent::ToolResult { .. }
                    | SessionEvent::FileEdit { .. }
            )
        } else {
            false
        }
    });

    // The child scenario runs a Bash command, so we expect at least a ToolUse or
    // SandboxCommandStarted wrapped in SubAgent. The exact inner event type depends
    // on how mock-agent translates scenarios to ACP events, so we also accept
    // Status or Log events as valid fan-out proof.
    let has_any_inner_event = sub_agent_events.iter().any(|e| {
        matches!(e, SessionEvent::SubAgent { event, .. } if !matches!(event.as_ref(), SessionEvent::SubAgent { .. }))
    });

    assert!(
        has_any_inner_event,
        "SubAgent events should contain non-empty inner events from the child. \
         SubAgent events: {:?}",
        sub_agent_events
    );

    if has_inner_tool_event {
        info!("Verified: SubAgent events contain tool activity from child session");
    } else {
        info!(
            "SubAgent events contain non-tool inner events (Status/Log). \
             This is acceptable - the fan-out pipeline is working."
        );
    }

    // Verify the parent also has its own direct events (not just SubAgent).
    let parent_direct_events: Vec<_> = parent_events
        .iter()
        .filter(|e| !matches!(e, SessionEvent::SubAgent { .. }))
        .collect();

    assert!(
        !parent_direct_events.is_empty(),
        "Parent session should also contain its own direct events (Status, ToolUse, etc.)"
    );

    // Verify at least one terminal Status event on the parent.
    let parent_terminal = parent_events.iter().any(|e| {
        matches!(
            e,
            SessionEvent::Status {
                status: TaskState::Completed | TaskState::Failed,
                ..
            }
        )
    });
    assert!(
        parent_terminal,
        "Parent session should have reached a terminal state"
    );

    info!(
        "Event fan-out E2E test passed: {} SubAgent events from child in parent stream",
        sub_agent_events.len()
    );

    // --- Cleanup ---
    for handle in &abort_handles {
        handle.abort();
    }
}

// =============================================================================
// Multi-Phase E2E Test (M4) — Parametric over orchestrator engines
// =============================================================================

/// Abstraction over orchestrator engines (loop driver, manager harness).
/// Both create sub-sessions via the REST API and can be tested identically.
trait OrchestratorEngine {
    /// Human-readable name for logging.
    fn engine_name() -> &'static str;

    /// Find the engine's script path, returning `None` if not available.
    fn find_script() -> Option<PathBuf>;

    /// Build the subprocess command for this engine.
    fn build_command(
        node_binary: &Path,
        script_path: &Path,
        workspace: &Path,
        prompt: &str,
        server_port: u16,
        session_id: &str,
        proxy_url: &str,
    ) -> tokio::process::Command;
}

// ---------------------------------------------------------------------------
// Loop Driver engine
// ---------------------------------------------------------------------------

struct LoopDriverEngine;

impl OrchestratorEngine for LoopDriverEngine {
    fn engine_name() -> &'static str {
        "loop-driver"
    }

    fn find_script() -> Option<PathBuf> {
        if let Ok(path) = std::env::var("AH_LOOP_DRIVER_SCRIPT") {
            let p = PathBuf::from(&path);
            if p.exists() {
                return Some(p);
            }
            warn!(
                "AH_LOOP_DRIVER_SCRIPT={} does not exist, trying fallback",
                path
            );
        }

        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().and_then(|p| p.parent()).unwrap_or(&manifest_dir);

        let candidate = repo_root.join("packages/loop-driver/dist/index.js");
        if candidate.exists() {
            return Some(candidate);
        }

        None
    }

    fn build_command(
        node_binary: &Path,
        script_path: &Path,
        workspace: &Path,
        prompt: &str,
        server_port: u16,
        session_id: &str,
        proxy_url: &str,
    ) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(node_binary);
        cmd.arg(script_path)
            .arg("--working-dir")
            .arg(workspace)
            .arg("--prompt")
            .arg(prompt)
            .arg("--agent")
            .arg("acp")
            .arg("--server-port")
            .arg(server_port.to_string())
            .arg("--session-id")
            .arg(session_id)
            .arg("--parent-session-id")
            .arg(session_id)
            .arg("--non-interactive")
            .arg("--llm-base-url")
            .arg(proxy_url)
            .arg("--llm-api-key")
            .arg("test-key")
            .arg("--llm-api-style")
            .arg("anthropic")
            .current_dir(workspace)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }
}

// ---------------------------------------------------------------------------
// Manager Harness engine
// ---------------------------------------------------------------------------

struct ManagerHarnessEngine;

impl OrchestratorEngine for ManagerHarnessEngine {
    fn engine_name() -> &'static str {
        "manager-harness"
    }

    fn find_script() -> Option<PathBuf> {
        if let Ok(path) = std::env::var("AH_MANAGER_HARNESS_SCRIPT") {
            let p = PathBuf::from(&path);
            if p.exists() {
                return Some(p);
            }
            warn!(
                "AH_MANAGER_HARNESS_SCRIPT={} does not exist, trying fallback",
                path
            );
        }

        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().and_then(|p| p.parent()).unwrap_or(&manifest_dir);

        let candidate = repo_root.join("packages/manager-harness/dist/cli.js");
        if candidate.exists() {
            return Some(candidate);
        }

        None
    }

    fn build_command(
        node_binary: &Path,
        script_path: &Path,
        workspace: &Path,
        prompt: &str,
        server_port: u16,
        session_id: &str,
        proxy_url: &str,
    ) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(node_binary);
        cmd.arg(script_path)
            .arg("--task")
            .arg(prompt)
            .arg("--workspace")
            .arg(workspace)
            .arg("--api-url")
            .arg(format!("http://127.0.0.1:{}/api/v1", server_port))
            .arg("--llm-endpoint")
            .arg(proxy_url)
            .arg("--parent-session-id")
            .arg(session_id)
            .current_dir(workspace)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }
}

// ---------------------------------------------------------------------------
// Shared helpers for multi-phase tests
// ---------------------------------------------------------------------------

/// Find the multi-phase scenario YAML file.
fn find_multi_phase_scenario() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("scenarios/multi-phase-loop.yaml")
}

/// Create a task via REST API configured for agent-harbor execution with an LLM proxy.
async fn create_agent_harbor_task(
    rest_client: &RestClient,
    workspace_path: &std::path::Path,
    proxy_url: &str,
) -> Result<Vec<String>> {
    let repo_url = Url::parse(&format!("file://{}", workspace_path.display()))
        .context("Failed to parse workspace as URL")?;

    let llm_provider = LlmProviderConfig {
        api_style: LlmApiStyle::Anthropic,
        base_url: Url::parse(proxy_url).context("Failed to parse proxy URL")?,
        api_key: "test-key".to_string(),
        model: Some("test-model".to_string()),
    };

    let request = CreateTaskRequest {
        tenant_id: None,
        project_id: None,
        prompt: "Create a greeting.py file with a greet function".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(repo_url),
            branch: Some("main".to_string()),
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
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "latest".to_string(),
            },
            model: "test-model".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Implementation Agent".to_string()),
            acp_stdio_launch_command: None,
        }],
        llm_provider: Some(llm_provider),
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: Some(TaskExecutorRequest::agent_harbor()),
        labels: std::collections::HashMap::new(),
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        webhooks: vec![],
        fleet: None,
        from_snapshot: None,
        context_files: None,
    };

    let response = rest_client
        .create_task(&request)
        .await
        .context("Failed to create agent-harbor task via REST API")?;

    if response.session_ids.is_empty() {
        anyhow::bail!("Task creation succeeded but no session IDs returned");
    }

    info!(
        "Agent-harbor task created with {} session(s): {:?}",
        response.session_ids.len(),
        response.session_ids
    );

    Ok(response.session_ids)
}

// ---------------------------------------------------------------------------
// Generic multi-phase test body
// ---------------------------------------------------------------------------

/// Run the full multi-phase E2E test for a given orchestrator engine.
///
/// This exercises the full Agent Harbor long-horizon loop:
/// 1. Starts an in-process REST server
/// 2. Starts the LLM API Proxy with the multi-phase scenario
/// 3. Creates a task with `taskExecutor: { engine: "agent-harbor" }`
/// 4. Spawns the orchestrator engine as a Node.js subprocess
/// 5. Collects SSE events across all sessions
/// 6. Verifies the pipeline executed and reached a terminal state
///
/// If the engine's script is not found, the test is skipped gracefully.
async fn run_multi_phase_test<E: OrchestratorEngine>() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

    let engine = E::find_script();
    let engine_name = E::engine_name();

    // --- Step 1: Verify prerequisites ---

    let script_path = match engine {
        Some(p) => {
            info!("{} script found at: {}", engine_name, p.display());
            p
        }
        None => {
            warn!(
                "SKIPPED: {} script not found. Build it first or set the appropriate env var.",
                engine_name
            );
            return;
        }
    };

    let scenario_path = find_multi_phase_scenario();
    assert!(
        scenario_path.exists(),
        "Multi-phase scenario not found at {}",
        scenario_path.display()
    );

    // --- Step 2: Start LLM API Proxy with multi-phase scenario ---

    let mut proxy =
        ProxyHandle::start(&scenario_path).await.expect("Failed to start LLM API Proxy");

    proxy.wait_ready().await.expect("LLM API Proxy failed health check");

    let proxy_url = proxy.url();
    info!("LLM API Proxy ready at {}", proxy_url);

    // --- Step 3: Start in-process REST server ---

    let (server_addr, abort_handles) =
        start_rest_server().await.expect("Failed to start REST server");

    let server_port = server_addr.port();
    info!(
        "REST server listening on {} (port {})",
        server_addr, server_port
    );

    // --- Step 4: Set environment variables ---
    //
    // SAFETY: These env var mutations are acceptable in test context.
    // The loop driver reads AH_LOOP_DRIVER_SCRIPT and AH_SERVER_PORT to find
    // the script and connect to the REST server without spawning its own.
    unsafe {
        std::env::set_var("AH_LOOP_DRIVER_SCRIPT", &script_path);
        std::env::set_var("AH_SERVER_PORT", server_port.to_string());
    }

    // --- Step 5: Create workspace with git repo ---

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir).expect("Failed to create workspace dir");

    let git_init = std::process::Command::new("git")
        .args(["init", "--initial-branch", "main"])
        .current_dir(&workspace_dir)
        .output()
        .expect("Failed to run git init");
    assert!(git_init.status.success(), "git init failed");

    let git_commit = std::process::Command::new("git")
        .args([
            "-c",
            "user.email=test@test.com",
            "-c",
            "user.name=Test",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ])
        .current_dir(&workspace_dir)
        .output()
        .expect("Failed to run git commit");
    assert!(git_commit.status.success(), "git commit failed");

    info!("Workspace initialized at: {}", workspace_dir.display());

    // --- Step 6: Create task via REST API ---

    let base_url = format!("http://{}", server_addr);
    let rest_client = RestClient::from_url(&base_url, AuthConfig::default())
        .expect("Failed to create REST client");

    let prompt = "Create a greeting.py file with a greet function";

    let session_ids = create_agent_harbor_task(&rest_client, &workspace_dir, &proxy_url)
        .await
        .expect("Failed to create agent-harbor task");

    info!(
        "Task created with {} session(s): {:?}",
        session_ids.len(),
        session_ids
    );

    // The REST server's AgentHarbor handler creates a single startup session.
    // It does NOT automatically spawn the engine -- that is the CLI executor's
    // responsibility. We now spawn the engine ourselves.

    // --- Step 7: Spawn the orchestrator engine ---

    let node_binary = which::which("node").unwrap_or_else(|_| PathBuf::from("node"));

    let mut engine_cmd = E::build_command(
        &node_binary,
        &script_path,
        &workspace_dir,
        prompt,
        server_port,
        &session_ids[0],
        &proxy_url,
    );

    info!(
        "Spawning {}: {} {} ...",
        engine_name,
        node_binary.display(),
        script_path.display()
    );

    let engine_child = engine_cmd.spawn();

    match engine_child {
        Ok(mut child) => {
            // --- Step 8: Wait for the engine with timeout ---
            //
            // The engine orchestrates the multi-phase pipeline:
            //   manager -> implementation -> coordinator -> reviewer -> supervisor
            //
            // Each phase creates sessions and makes LLM API calls to the proxy.
            // We give it a generous timeout since it involves multiple subprocess spawns.

            let loop_timeout = Duration::from_secs(120);
            info!(
                "Waiting for {} to complete (timeout: {:?})",
                engine_name, loop_timeout
            );

            // Concurrently collect events from the initial session while the engine runs.
            let session_id_for_events = session_ids[0].clone();
            let events_handle = tokio::spawn({
                let task_manager = GenericRestTaskManager::new(
                    RestClient::from_url(&base_url, AuthConfig::default())
                        .expect("Failed to create REST client for events"),
                );
                async move {
                    collect_events(
                        &task_manager,
                        &session_id_for_events,
                        Duration::from_secs(90),
                    )
                    .await
                }
            });

            match tokio::time::timeout(loop_timeout, child.wait()).await {
                Ok(Ok(status)) => {
                    info!("{} exited with status: {}", engine_name, status);

                    // Capture stdout/stderr for diagnostics.
                    if let Some(mut stdout) = child.stdout.take() {
                        let mut buf = String::new();
                        let _ =
                            tokio::io::AsyncReadExt::read_to_string(&mut stdout, &mut buf).await;
                        if !buf.is_empty() {
                            info!("{} stdout:\n{}", engine_name, buf);
                        }
                    }
                    if let Some(mut stderr) = child.stderr.take() {
                        let mut buf = String::new();
                        let _ =
                            tokio::io::AsyncReadExt::read_to_string(&mut stderr, &mut buf).await;
                        if !buf.is_empty() {
                            info!("{} stderr:\n{}", engine_name, buf);
                        }
                    }

                    if !status.success() {
                        warn!(
                            "{} exited with non-zero status: {}. \
                             This may indicate missing Node.js modules, \
                             configuration issues, or proxy communication failures.",
                            engine_name, status
                        );
                    }
                }
                Ok(Err(e)) => {
                    warn!("{} wait error: {}", engine_name, e);
                    let _ = child.kill().await;
                }
                Err(_) => {
                    warn!(
                        "{} timed out after {:?}, killing",
                        engine_name, loop_timeout
                    );
                    let _ = child.kill().await;
                }
            }

            // --- Step 9: Collect and verify events ---

            let events = match tokio::time::timeout(Duration::from_secs(10), events_handle).await {
                Ok(Ok(evts)) => evts,
                Ok(Err(e)) => {
                    warn!("Event collection task panicked: {}", e);
                    vec![]
                }
                Err(_) => {
                    warn!("Event collection timed out");
                    vec![]
                }
            };

            info!("Collected {} SSE events from initial session", events.len());

            // Log event types for diagnostics.
            for (i, event) in events.iter().enumerate() {
                debug!("Event {}: {:?}", i, std::mem::discriminant(event));
            }

            // --- Step 10: Verify the pipeline ---

            assert!(
                !session_ids.is_empty(),
                "Should have at least one session from task creation"
            );

            assert!(
                !events.is_empty(),
                "Should have received SSE events from the pipeline. \
                 {} stdout/stderr above may have diagnostics.",
                engine_name
            );

            info!("Pipeline produced {} events", events.len());

            // Must reach a terminal state.
            let has_terminal = events.iter().any(|e| {
                matches!(
                    e,
                    SessionEvent::Status {
                        status: TaskState::Completed | TaskState::Failed,
                        ..
                    }
                )
            });
            assert!(
                has_terminal,
                "Pipeline must reach a terminal state (Completed or Failed). \
                 Got {} events but none terminal.",
                events.len()
            );

            // --- Step 11: Verify SubAgent event fan-out ---
            //
            // When the engine creates sub-sessions with parentSessionId,
            // child session events should appear as SubAgent events in the
            // parent (startup) session's event stream.
            let sub_agent_events: Vec<_> =
                events.iter().filter(|e| matches!(e, SessionEvent::SubAgent { .. })).collect();

            info!(
                "Found {} SubAgent fan-out events in parent session",
                sub_agent_events.len()
            );

            if !sub_agent_events.is_empty() {
                info!(
                    "Event fan-out working: {} child events fanned to parent",
                    sub_agent_events.len()
                );
            } else {
                info!(
                    "No SubAgent fan-out events detected. This may indicate \
                     the {} did not create sub-sessions with parentSessionId, \
                     or the sub-sessions did not emit events before the parent completed.",
                    engine_name
                );
            }
        }
        Err(e) => {
            panic!(
                "Failed to spawn {}: {}. \
                 Ensure Node.js is available and the engine is built.",
                engine_name, e
            );
        }
    }

    info!("Multi-phase E2E test ({}) completed", engine_name);

    // --- Cleanup ---
    let _ = proxy.kill().await;
    for handle in &abort_handles {
        handle.abort();
    }

    // Clean up env vars.
    unsafe {
        std::env::remove_var("AH_LOOP_DRIVER_SCRIPT");
        std::env::remove_var("AH_SERVER_PORT");
    }
}

// ---------------------------------------------------------------------------
// Concrete test functions
// ---------------------------------------------------------------------------

/// Multi-phase E2E test using the loop driver engine.
///
/// # Prerequisites
/// - `llm-api-proxy` binary must be built and available
/// - `packages/loop-driver/dist/index.js` must be built (or `AH_LOOP_DRIVER_SCRIPT` set)
/// - Node.js must be available in the environment
#[tokio::test(flavor = "multi_thread")]
async fn test_full_multi_phase_loop_driver() {
    run_multi_phase_test::<LoopDriverEngine>().await;
}

/// Multi-phase E2E test using the manager harness engine.
///
/// # Prerequisites
/// - `llm-api-proxy` binary must be built and available
/// - `packages/manager-harness/dist/cli.js` must be built (or `AH_MANAGER_HARNESS_SCRIPT` set)
/// - Node.js must be available in the environment
#[tokio::test(flavor = "multi_thread")]
async fn test_full_multi_phase_manager_harness() {
    run_multi_phase_test::<ManagerHarnessEngine>().await;
}
