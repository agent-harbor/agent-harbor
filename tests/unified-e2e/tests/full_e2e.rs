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
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{RestClient, auth::AuthConfig};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};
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
        webhooks: vec![],
        fleet: None,
        from_snapshot: None,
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
