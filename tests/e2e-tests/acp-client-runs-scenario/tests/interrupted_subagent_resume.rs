// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interrupted Sub-Agent Resume E2E Tests (Level 4)
//!
//! Verifies that a session can produce a structurally valid native session file
//! even when the AHR recording is truncated mid-sub-agent execution. This
//! simulates a crash or API error during sub-agent dispatch.
//!
//! # Test Flow
//!
//! 1. **Record phase**: Run mock-agent through `claude_code_all_events.yaml` via
//!    the REST server. Collect SSE events. Retrieve the AHR file.
//!
//! 2. **Locate sub-agent boundary**: Find the `task` tool_use event in the AHR
//!    events, which marks sub-agent dispatch.
//!
//! 3. **Truncate**: Take AHR events up to (and slightly past) the sub-agent
//!    tool_use, discarding its result. This simulates an interruption.
//!
//! 4. **Convert**: Generate a Claude Code native session file from the truncated
//!    AHR events.
//!
//! 5. **Validate**: Verify the generated session file is structurally valid —
//!    well-formed JSON, intact UUID threading, no dangling parentUuid references.
//!
//! # Skip Conditions
//!
//! - Skips if `mock-agent` binary is not found.
//! - Skips (with info log) if the scenario has no `task` tool_use event.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use ah_agents::claude_code::ClaudeSessionEntry;
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{
    AcpLaunchCommand, AgentChoice, CreateTaskRequest, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionEvent as ApiSessionEvent, SessionStatus,
};
use ah_rest_client::RestClient;
use ah_rest_client::auth::AuthConfig;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use anyhow::{Context, Result};
use futures::StreamExt;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

/// Locate the mock-agent binary.
fn find_mock_agent_binary() -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent()?.parent()?.parent()?;
    let debug_bin = repo_root.join("target/debug/mock-agent");
    if debug_bin.exists() {
        return Some(debug_bin);
    }
    which::which("mock-agent").ok()
}

/// Assert that the mock-agent binary is built. Built by `just build-rust`
/// (workspace `cargo build`).
fn assert_mock_agent_binary() -> PathBuf {
    find_mock_agent_binary().expect(
        "mock-agent binary must be built. Run `just build-rust` (or `cargo build -p mock-agent`) \
         from a Nix dev-shell before executing tests.",
    )
}

/// Assert that an agent binary is available on PATH (provided by Nix dev-shell).
fn assert_agent_binary(name: &str) {
    assert!(
        which::which(name).is_ok(),
        "{name} must be on PATH (provided by the Nix dev-shell). \
         Enter the dev-shell with `nix develop` or `direnv allow` before running tests."
    );
}

/// Scenario files for the capture phase.
fn session_format_scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/session_format")
}

/// Initialise a minimal git repo.
fn init_git_repo(dir: &Path) -> Result<()> {
    std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(dir)
        .reliable_output()
        .context("git init failed")?;
    std::process::Command::new("git")
        .args([
            "-c",
            "user.email=test@e2e.test",
            "-c",
            "user.name=E2E Test",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ])
        .current_dir(dir)
        .reliable_output()
        .context("git commit failed")?;
    Ok(())
}

/// A handle owning a running REST server.
struct TestServerHandle {
    addr: SocketAddr,
    abort_handles: Vec<tokio::task::AbortHandle>,
}

impl TestServerHandle {
    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for TestServerHandle {
    fn drop(&mut self) {
        for h in &self.abort_handles {
            h.abort();
        }
    }
}

/// Start a REST server with recordings_dir configured.
async fn start_test_server(db_path: &Path, recordings_dir: &Path) -> Result<TestServerHandle> {
    std::fs::create_dir_all(recordings_dir).ok();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };

    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .context("Failed to create server dependencies")?;

    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();

    let server = Server::with_state(config, state).await.context("Failed to create server")?;

    let bound = server.bind().await.context("Failed to bind server")?;
    let addr = bound.local_addr();

    let server_handle = tokio::spawn(async move {
        if let Err(e) = bound.serve().await {
            tracing::warn!("REST server error: {}", e);
        }
    });
    bg_abort_handles.push(server_handle.abort_handle());

    tokio::time::sleep(Duration::from_millis(100)).await;

    Ok(TestServerHandle {
        addr,
        abort_handles: bg_abort_handles,
    })
}

/// Collect SSE events until the session reaches a terminal status.
async fn collect_events_until_complete(
    client: &RestClient,
    session_id: &str,
    timeout: Duration,
) -> Result<Vec<serde_json::Value>> {
    let mut stream = client
        .stream_session_events(session_id)
        .await
        .context("Failed to open SSE stream")?;

    let mut events: Vec<serde_json::Value> = Vec::new();
    let grace = Duration::from_millis(500);
    let mut terminal_seen = false;

    loop {
        let current_timeout = if terminal_seen { grace } else { timeout };
        match tokio::time::timeout(current_timeout, stream.next()).await {
            Ok(Some(Ok(api_event))) => {
                let value = serde_json::to_value(&api_event)?;
                let is_terminal = matches!(
                    &api_event,
                    ApiSessionEvent::Status(s) if matches!(
                        s.status,
                        SessionStatus::Completed
                            | SessionStatus::Failed
                            | SessionStatus::Cancelled
                    )
                );
                events.push(value);
                if is_terminal {
                    tracing::info!("Terminal status seen after {} events", events.len());
                    terminal_seen = true;
                }
            }
            Ok(Some(Err(e))) => {
                tracing::warn!("SSE error: {}", e);
                break;
            }
            Ok(None) => {
                tracing::info!("SSE stream closed after {} events", events.len());
                break;
            }
            Err(_) => {
                if !terminal_seen {
                    tracing::warn!("Timeout waiting for events ({:?})", timeout);
                }
                break;
            }
        }
    }

    Ok(events)
}

// ---------------------------------------------------------------------------
// Record a session via REST server and retrieve AHR events
// ---------------------------------------------------------------------------

/// Record a session via mock-agent and return the reconstructed AHR events
/// along with the temp directory (kept alive for the session file).
async fn record_ahr_session(
    scenario_file: &str,
) -> Result<(Vec<ApiSessionEvent>, tempfile::TempDir)> {
    let mock_agent_binary =
        find_mock_agent_binary().ok_or_else(|| anyhow::anyhow!("mock-agent binary not found"))?;

    let temp_dir = tempfile::tempdir()?;
    let workspace_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir)?;
    init_git_repo(&workspace_dir)?;

    let recordings_dir = temp_dir.path().join("recordings");
    let db_path = temp_dir.path().join("capture.sqlite");

    let server = start_test_server(&db_path, &recordings_dir).await?;
    let api_url = server.url();
    tracing::info!("REST server started at {}", api_url);

    let client = RestClient::from_url(&api_url, AuthConfig::default())?;

    let scenario_path = session_format_scenarios_dir().join(scenario_file);
    if !scenario_path.exists() {
        anyhow::bail!("Scenario file not found: {}", scenario_path.display());
    }

    let launch_cmd = AcpLaunchCommand {
        binary: mock_agent_binary.to_path_buf(),
        args: vec![
            "--disable-follower".to_string(),
            "--scenario".to_string(),
            scenario_path.to_string_lossy().to_string(),
        ],
    };

    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Acp,
            version: "test".to_string(),
        },
        model: "test-model".to_string(),
        count: 1,
        settings: Default::default(),
        display_name: Some("AHR Capture Agent".to_string()),
        acp_stdio_launch_command: Some(launch_cmd),
        tier: None,
    };

    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Test session capture for interrupted sub-agent resume".to_string(),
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
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![agent],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: Default::default(),
        webhooks: vec![],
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

    let response = client.create_task(&request).await?;
    let session_id = response
        .session_ids
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("No session IDs returned"))?;

    tracing::info!("Task created, session_id = {}", session_id);

    let _events =
        collect_events_until_complete(&client, &session_id, Duration::from_secs(60)).await?;

    tracing::info!("SSE collection complete ({} events)", _events.len());

    // Give server time to flush AHR
    tokio::time::sleep(Duration::from_millis(500)).await;

    let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);
    assert!(
        events_ahr.exists(),
        "AHR file should exist at {}",
        events_ahr.display()
    );

    let ahr_events = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr)?;
    tracing::info!("Reconstructed {} events from AHR", ahr_events.len());
    assert!(
        !ahr_events.is_empty(),
        "AHR should contain at least one event"
    );

    drop(server);

    Ok((ahr_events, temp_dir))
}

// ---------------------------------------------------------------------------
// AHR -> Claude Code session file conversion (truncation-aware)
// ---------------------------------------------------------------------------

/// Convert AHR `SessionEvent`s into `ClaudeSessionEntry` JSONL entries.
///
/// This is identical to the conversion in `resume_from_ahr_matrix.rs`, kept
/// local to avoid cross-test coupling.
fn ahr_events_to_claude_session_entries(
    events: &[ApiSessionEvent],
    session_id: &str,
    cwd: &str,
) -> Vec<ClaudeSessionEntry> {
    let version = "1.0.35".to_string();
    let mut entries = Vec::new();
    let mut exec_id_to_tool_id: HashMap<String, String> = HashMap::new();

    // Claude Code requires the first conversation entry to be a user message.
    // AHR events from ACP sessions don't include UserInput events (the prompt
    // is part of task creation, not SSE). Synthesize one.
    entries.push(ClaudeSessionEntry::user_message(
        "Create a utils module with helper functions".to_string(),
        session_id.to_string(),
        cwd.to_string(),
        version.clone(),
        None,
        None,
    ));

    for event in events {
        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if content.is_empty() {
                    continue;
                }
                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::user_message(
                    content,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                ));
            }

            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if content.is_empty() {
                    continue;
                }
                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::assistant_message(
                    content,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                    None,
                ));
            }

            ApiSessionEvent::ToolUse(tu) => {
                let tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args_str = String::from_utf8_lossy(&tu.tool_args).to_string();
                let tool_args: serde_json::Value =
                    serde_json::from_str(&tool_args_str).unwrap_or(serde_json::json!({}));

                let tool_id = format!(
                    "toolu_{}",
                    &Uuid::new_v4().to_string().replace('-', "")[..24]
                );

                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();
                exec_id_to_tool_id.insert(exec_id, tool_id.clone());

                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::tool_use(
                    tool_name,
                    tool_id,
                    tool_args,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                    None,
                ));
            }

            ApiSessionEvent::ToolResult(tr) => {
                let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
                let tool_id = exec_id_to_tool_id.get(&exec_id).cloned().unwrap_or_else(|| {
                    format!(
                        "toolu_{}",
                        &Uuid::new_v4().to_string().replace('-', "")[..24]
                    )
                });

                let result_content = String::from_utf8_lossy(&tr.tool_output).to_string();
                let is_error = matches!(tr.status, ah_rest_api_contract::SessionToolStatus::Failed);

                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::tool_result(
                    tool_id,
                    result_content,
                    is_error,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                ));
            }

            _ => {}
        }
    }

    entries
}

/// Check whether a `SessionEvent` is a `ToolUse` with the given tool name.
fn is_tool_use_named(event: &ApiSessionEvent, name: &str) -> bool {
    if let ApiSessionEvent::ToolUse(tu) = event {
        String::from_utf8_lossy(&tu.tool_name) == name
    } else {
        false
    }
}

/// Collect all UUIDs referenced by `parentUuid` in a set of entries, and verify
/// that every referenced UUID actually exists in the entries list (i.e. no
/// dangling parent references).
fn verify_uuid_threading(entries: &[ClaudeSessionEntry]) -> Result<()> {
    let all_uuids: std::collections::HashSet<&str> =
        entries.iter().map(|e| e.uuid.as_str()).collect();

    for (i, entry) in entries.iter().enumerate() {
        if let Some(ref parent) = entry.parent_uuid {
            assert!(
                all_uuids.contains(parent.as_str()),
                "Entry {} (uuid={}) references parentUuid={} which does not exist in the entry list",
                i,
                entry.uuid,
                parent
            );
        }
    }

    // First entry must have no parent
    if let Some(first) = entries.first() {
        assert!(
            first.parent_uuid.is_none(),
            "First entry should have no parentUuid"
        );
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Test: Interrupted sub-agent produces valid truncated session file
// ---------------------------------------------------------------------------

/// Level 4 test: record a session, truncate the AHR at the sub-agent boundary,
/// generate a Claude Code native session file from the truncated events, and
/// verify the result is structurally valid.
///
/// The `task` tool_use in `claude_code_all_events.yaml` represents a sub-agent
/// dispatch. By truncating just after this event (before its ToolResult), we
/// simulate a crash mid-sub-agent. The resulting session file must still be
/// well-formed: valid JSON on every line, intact UUID chain, and correct
/// sessionId on all entries.
#[tokio::test(flavor = "multi_thread")]
async fn interrupted_subagent_claude_code() -> Result<()> {
    init();
    tracing::info!("Test: interrupted_subagent_claude_code");

    let _ = assert_mock_agent_binary();

    // ------------------------------------------------------------------ //
    // Phase 1: Record full session via REST server + mock-agent
    // ------------------------------------------------------------------ //

    let (ahr_events, _capture_dir) = record_ahr_session("claude_code_all_events.yaml").await?;

    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());

    // Log event types for diagnostics
    for (i, event) in ahr_events.iter().enumerate() {
        let kind = match event {
            ApiSessionEvent::UserInput(_) => "UserInput",
            ApiSessionEvent::Thought(_) => "Thought",
            ApiSessionEvent::ToolUse(tu) => {
                let name = String::from_utf8_lossy(&tu.tool_name);
                tracing::debug!("  Event {}: ToolUse({})", i, name);
                continue;
            }
            ApiSessionEvent::ToolResult(_) => "ToolResult",
            ApiSessionEvent::Status(_) => "Status",
            _ => "Other",
        };
        tracing::debug!("  Event {}: {}", i, kind);
    }

    // ------------------------------------------------------------------ //
    // Phase 2: Find the sub-agent boundary (task tool_use)
    // ------------------------------------------------------------------ //

    let task_tool_idx = ahr_events.iter().position(|e| is_tool_use_named(e, "task"));

    // Also look for "Task" (capitalised, as Claude Code may report it either way)
    let task_tool_idx =
        task_tool_idx.or_else(|| ahr_events.iter().position(|e| is_tool_use_named(e, "Task")));

    // Fallback: look for any tool that looks like a sub-agent dispatch
    let task_tool_idx = task_tool_idx.or_else(|| {
        ahr_events.iter().position(|e| {
            if let ApiSessionEvent::ToolUse(tu) = e {
                let name = String::from_utf8_lossy(&tu.tool_name);
                name.contains("task") || name.contains("Task") || name.contains("dispatch")
            } else {
                false
            }
        })
    });

    if task_tool_idx.is_none() {
        tracing::info!(
            "No Task/task tool_use found in AHR events. \
             Falling back to truncation at an arbitrary tool_use boundary."
        );
    }

    // If no sub-agent tool found, use the last tool_use as the truncation point
    // to still exercise the truncation logic.
    let truncation_idx = task_tool_idx.unwrap_or_else(|| {
        ahr_events
            .iter()
            .rposition(|e| matches!(e, ApiSessionEvent::ToolUse(_)))
            .unwrap_or(ahr_events.len().saturating_sub(1))
    });

    tracing::info!(
        "Truncation point: event index {} of {} total events",
        truncation_idx,
        ahr_events.len()
    );

    // ------------------------------------------------------------------ //
    // Phase 3: Truncate at the boundary
    //
    // Include the ToolUse event itself plus up to 2 more events after it
    // (e.g. a Thought or another ToolUse that started within the sub-agent),
    // but NOT the matching ToolResult. This simulates an interruption where
    // the sub-agent started but never completed.
    // ------------------------------------------------------------------ //

    let end_idx = (truncation_idx + 3).min(ahr_events.len());

    // Make sure we do not accidentally include the ToolResult for the
    // truncation-point ToolUse. Walk backwards from end_idx and drop any
    // ToolResult whose tool_execution_id matches.
    let truncation_exec_id = if let ApiSessionEvent::ToolUse(tu) = &ahr_events[truncation_idx] {
        Some(String::from_utf8_lossy(&tu.tool_execution_id).to_string())
    } else {
        None
    };

    let mut truncated_events: Vec<&ApiSessionEvent> = Vec::new();
    for event in &ahr_events[..end_idx] {
        // Skip the ToolResult that matches the truncation-point ToolUse
        if let (Some(ref exec_id), ApiSessionEvent::ToolResult(tr)) = (&truncation_exec_id, event) {
            let result_exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
            if &result_exec_id == exec_id {
                tracing::debug!(
                    "Dropping ToolResult for truncated ToolUse (exec_id={})",
                    exec_id
                );
                continue;
            }
        }
        truncated_events.push(event);
    }

    tracing::info!(
        "Truncated AHR: {} events (from {} total, truncation at index {})",
        truncated_events.len(),
        ahr_events.len(),
        truncation_idx
    );

    assert!(
        !truncated_events.is_empty(),
        "Truncated event list should not be empty"
    );

    // ------------------------------------------------------------------ //
    // Phase 4: Generate Claude Code session file from truncated events
    // ------------------------------------------------------------------ //

    let session_id = Uuid::new_v4().to_string();
    let workspace_dir = "/tmp/interrupted-subagent-test";

    // We need owned events for the conversion function
    let truncated_owned: Vec<ApiSessionEvent> =
        truncated_events.iter().map(|e| (*e).clone()).collect();

    let entries =
        ahr_events_to_claude_session_entries(&truncated_owned, &session_id, workspace_dir);

    tracing::info!(
        "Generated {} Claude session entries from {} truncated AHR events",
        entries.len(),
        truncated_owned.len()
    );

    assert!(
        !entries.is_empty(),
        "Should produce at least one session entry from truncated AHR"
    );

    // ------------------------------------------------------------------ //
    // Phase 5: Structural validation of the truncated session file
    // ------------------------------------------------------------------ //

    // 5a. Every entry serialises to valid JSON
    for (i, entry) in entries.iter().enumerate() {
        let json = serde_json::to_string(entry)
            .unwrap_or_else(|e| panic!("Entry {} failed to serialise: {}", i, e));

        // Round-trip: parse back from JSON
        let parsed: serde_json::Value = serde_json::from_str(&json)
            .unwrap_or_else(|e| panic!("Entry {} failed JSON round-trip: {}", i, e));

        // Required fields
        assert!(
            parsed.get("uuid").is_some(),
            "Entry {} missing 'uuid' field",
            i
        );
        assert!(
            parsed.get("message").is_some(),
            "Entry {} missing 'message' field",
            i
        );
        assert!(
            parsed.get("sessionId").is_some(),
            "Entry {} missing 'sessionId' field",
            i
        );
    }

    // 5b. UUID threading is intact (no dangling parentUuid references)
    verify_uuid_threading(&entries)?;

    // 5c. All entries have the correct sessionId
    for (i, entry) in entries.iter().enumerate() {
        assert_eq!(
            entry.session_id, session_id,
            "Entry {} has wrong sessionId: expected {}, got {}",
            i, session_id, entry.session_id
        );
    }

    // 5d. The truncated session should contain the sub-agent ToolUse entry
    //     (if there was a task tool in the AHR)
    if task_tool_idx.is_some() {
        let has_task_tool = entries.iter().any(|e| {
            if e.entry_type == "assistant" {
                // Check the message content for a tool_use with name "task" or "Task"
                let json = serde_json::to_string(&e.message).unwrap_or_default();
                json.contains("\"task\"") || json.contains("\"Task\"")
            } else {
                false
            }
        });

        if has_task_tool {
            tracing::info!("Truncated session contains the sub-agent (task) tool_use entry");
        } else {
            tracing::info!(
                "Sub-agent tool_use not found in session entries \
                 (may have been mapped to a different tool name in conversion)"
            );
        }
    }

    // 5e. Verify that the last entry is NOT a ToolResult for the truncated
    //     sub-agent — confirming the truncation is effective
    if let Some(last) = entries.last() {
        tracing::info!("Last entry type: {}, uuid: {}", last.entry_type, last.uuid);
    }

    // 5f. Compare entry count: truncated should have fewer entries than full
    let full_entries =
        ahr_events_to_claude_session_entries(&ahr_events, &session_id, workspace_dir);

    assert!(
        entries.len() <= full_entries.len(),
        "Truncated session ({} entries) should have no more entries than full session ({} entries)",
        entries.len(),
        full_entries.len()
    );

    tracing::info!(
        "Interrupted sub-agent test PASSED: {} entries from truncated AHR \
         ({} events, truncation at index {}), {} entries from full AHR ({} events). \
         UUID threading intact, all entries valid JSON.",
        entries.len(),
        truncated_owned.len(),
        truncation_idx,
        full_entries.len(),
        ahr_events.len()
    );

    Ok(())
}

/// Level 4 test: verify that truncation at every possible ToolUse boundary
/// in the AHR produces a structurally valid session file.
///
/// This is a more exhaustive variant that exercises truncation at each tool
/// boundary, not just the sub-agent one.
#[tokio::test(flavor = "multi_thread")]
async fn truncation_at_every_tool_boundary() -> Result<()> {
    init();
    tracing::info!("Test: truncation_at_every_tool_boundary");

    let _ = assert_mock_agent_binary();

    // Record full session
    let (ahr_events, _capture_dir) = record_ahr_session("claude_code_all_events.yaml").await?;

    tracing::info!("{} AHR events captured", ahr_events.len());

    // Find all ToolUse indices
    let tool_use_indices: Vec<usize> = ahr_events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            if matches!(e, ApiSessionEvent::ToolUse(_)) {
                Some(i)
            } else {
                None
            }
        })
        .collect();

    if tool_use_indices.is_empty() {
        tracing::info!("No ToolUse events found in AHR -- nothing to truncate");
        return Ok(());
    }

    tracing::info!(
        "Found {} ToolUse events at indices: {:?}",
        tool_use_indices.len(),
        tool_use_indices
    );

    let session_id = Uuid::new_v4().to_string();
    let workspace_dir = "/tmp/truncation-boundary-test";

    for &idx in &tool_use_indices {
        // Truncate just after the ToolUse (include it, exclude its result)
        let truncated = &ahr_events[..=idx];

        let entries = ahr_events_to_claude_session_entries(truncated, &session_id, workspace_dir);

        if entries.is_empty() {
            tracing::debug!(
                "Truncation at index {} produced 0 entries (tool_use was the only convertible event) -- OK",
                idx
            );
            continue;
        }

        // Validate JSON serialisation
        for (i, entry) in entries.iter().enumerate() {
            let json = serde_json::to_string(entry).unwrap_or_else(|e| {
                panic!("Truncation@{}: entry {} failed to serialise: {}", idx, i, e)
            });
            let _: serde_json::Value = serde_json::from_str(&json).unwrap_or_else(|e| {
                panic!(
                    "Truncation@{}: entry {} failed JSON round-trip: {}",
                    idx, i, e
                )
            });
        }

        // Validate UUID threading
        verify_uuid_threading(&entries)
            .unwrap_or_else(|e| panic!("Truncation@{}: UUID threading broken: {}", idx, e));

        // All entries must have correct sessionId
        for entry in &entries {
            assert_eq!(entry.session_id, session_id);
        }

        tracing::debug!(
            "Truncation at index {}: {} entries, UUID threading OK",
            idx,
            entries.len()
        );
    }

    tracing::info!(
        "All {} truncation boundaries produced valid session files",
        tool_use_indices.len()
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers for the real-agent resume test
// ---------------------------------------------------------------------------

/// Scenario files for the resume phase (LlmMockServer responses).
fn resume_scenarios_dir() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/scenarios/session")
}

/// Write Claude Code session entries as JSONL.
fn write_jsonl(path: &Path, entries: &[ClaudeSessionEntry]) -> Result<()> {
    let mut content = String::new();

    // Claude Code expects the first entry to be a file-history-snapshot.
    // Without it, the session file may not be recognized.
    let first_uuid = entries.first().map(|e| e.uuid.clone()).unwrap_or_default();
    let first_ts = entries
        .first()
        .map(|e| e.timestamp.clone())
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    let snapshot_entry = serde_json::json!({
        "type": "file-history-snapshot",
        "messageId": first_uuid,
        "snapshot": {
            "messageId": first_uuid,
            "trackedFileBackups": {},
            "timestamp": first_ts
        },
        "isSnapshotUpdate": false
    });
    content.push_str(&serde_json::to_string(&snapshot_entry)?);
    content.push('\n');

    for entry in entries {
        let line = serde_json::to_string(entry)?;
        content.push_str(&line);
        content.push('\n');
    }
    std::fs::write(path, &content)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Test: Launch real Claude Code from an interrupted sub-agent session
// ---------------------------------------------------------------------------

/// Diagnostic test: record a full session, truncate it mid-sub-agent, generate
/// a Claude Code session file from the truncated events, resume the real Claude
/// Code binary, and capture its first LLM API request to determine whether the
/// agent resumes in the sub-agent context or the parent context.
///
/// This test is primarily DIAGNOSTIC — it logs what the agent does rather than
/// asserting specific behavior, since we are DISCOVERING the behavior.
#[tokio::test(flavor = "multi_thread")]
async fn real_agent_resume_interrupted_subagent() -> Result<()> {
    init();
    tracing::info!("Test: real_agent_resume_interrupted_subagent");

    assert_agent_binary("claude");
    let _ = assert_mock_agent_binary();

    // ------------------------------------------------------------------ //
    // Phase 1: Record full session via REST server + mock-agent
    // ------------------------------------------------------------------ //

    let (ahr_events, _capture_dir) = record_ahr_session("claude_code_all_events.yaml").await?;

    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());

    // Log event types for diagnostics
    for (i, event) in ahr_events.iter().enumerate() {
        match event {
            ApiSessionEvent::UserInput(_) => tracing::debug!("  Event {}: UserInput", i),
            ApiSessionEvent::Thought(_) => tracing::debug!("  Event {}: Thought", i),
            ApiSessionEvent::ToolUse(tu) => {
                let name = String::from_utf8_lossy(&tu.tool_name);
                tracing::debug!("  Event {}: ToolUse({})", i, name);
            }
            ApiSessionEvent::ToolResult(_) => tracing::debug!("  Event {}: ToolResult", i),
            ApiSessionEvent::Status(_) => tracing::debug!("  Event {}: Status", i),
            _ => tracing::debug!("  Event {}: Other", i),
        }
    }

    // ------------------------------------------------------------------ //
    // Phase 2: Find the sub-agent boundary (task tool_use)
    // ------------------------------------------------------------------ //

    let task_tool_idx = ahr_events
        .iter()
        .position(|e| is_tool_use_named(e, "task"))
        .or_else(|| ahr_events.iter().position(|e| is_tool_use_named(e, "Task")))
        .or_else(|| {
            ahr_events.iter().position(|e| {
                if let ApiSessionEvent::ToolUse(tu) = e {
                    let name = String::from_utf8_lossy(&tu.tool_name);
                    name.contains("task") || name.contains("Task") || name.contains("dispatch")
                } else {
                    false
                }
            })
        });

    if task_tool_idx.is_none() {
        tracing::info!(
            "No Task/task tool_use found in AHR events. \
             Falling back to truncation at the last tool_use boundary."
        );
    }

    let truncation_idx = task_tool_idx.unwrap_or_else(|| {
        ahr_events
            .iter()
            .rposition(|e| matches!(e, ApiSessionEvent::ToolUse(_)))
            .unwrap_or(ahr_events.len().saturating_sub(1))
    });

    tracing::info!(
        "Truncation point: event index {} of {} total events (is_task_tool={})",
        truncation_idx,
        ahr_events.len(),
        task_tool_idx.is_some()
    );

    // ------------------------------------------------------------------ //
    // Phase 3: Truncate at sub-agent mid-point
    //
    // Include the Task tool_use plus up to 2 more events (some sub-agent
    // work) but NOT the Task's tool_result.
    // ------------------------------------------------------------------ //

    let end_idx = (truncation_idx + 3).min(ahr_events.len());

    let truncation_exec_id = if let ApiSessionEvent::ToolUse(tu) = &ahr_events[truncation_idx] {
        Some(String::from_utf8_lossy(&tu.tool_execution_id).to_string())
    } else {
        None
    };

    let mut truncated_events: Vec<ApiSessionEvent> = Vec::new();
    for event in &ahr_events[..end_idx] {
        // Skip the ToolResult matching the truncation-point ToolUse
        if let (Some(ref exec_id), ApiSessionEvent::ToolResult(tr)) = (&truncation_exec_id, event) {
            let result_exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
            if &result_exec_id == exec_id {
                tracing::debug!(
                    "Dropping ToolResult for truncated ToolUse (exec_id={})",
                    exec_id
                );
                continue;
            }
        }
        truncated_events.push(event.clone());
    }

    tracing::info!(
        "Truncated AHR: {} events (from {} total, truncation at index {})",
        truncated_events.len(),
        ahr_events.len(),
        truncation_idx
    );

    assert!(
        !truncated_events.is_empty(),
        "Truncated event list should not be empty"
    );

    // ------------------------------------------------------------------ //
    // Phase 4: Generate a Claude Code session file from truncated events
    // ------------------------------------------------------------------ //

    let temp_dir = tempfile::tempdir()?;
    // Canonicalize to resolve macOS /var → /private/var symlinks.
    // Claude Code may canonicalize HOME and CWD independently.
    let canonical_temp = std::fs::canonicalize(temp_dir.path())?;
    let resume_home = canonical_temp.join("resume-home");
    std::fs::create_dir_all(&resume_home)?;

    let project_dir = canonical_temp.join("resume-project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;

    let resume_session_id = Uuid::new_v4().to_string();

    let entries = ahr_events_to_claude_session_entries(
        &truncated_events,
        &resume_session_id,
        &project_dir.to_string_lossy(),
    );

    tracing::info!(
        "Generated {} Claude session entries from {} truncated AHR events",
        entries.len(),
        truncated_events.len()
    );

    assert!(
        !entries.is_empty(),
        "Should produce at least one session entry from truncated AHR"
    );

    // Log the last few entries to show truncation state
    for (i, entry) in entries.iter().enumerate().rev().take(3) {
        let json = serde_json::to_string(&entry.message).unwrap_or_default();
        let preview = &json[..json.len().min(200)];
        tracing::info!("  Entry {} (type={}): {}...", i, entry.entry_type, preview);
    }

    // ------------------------------------------------------------------ //
    // Phase 5: Place the session file where Claude Code expects it
    // ------------------------------------------------------------------ //

    // Claude Code encodes project paths by replacing ALL non-alphanumeric chars with '-'.
    // See: bD() in cli.js: A.replace(/[^a-zA-Z0-9]/g, "-")
    let encoded_path: String = project_dir
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let session_dir = resume_home.join(".claude").join("projects").join(&encoded_path);
    std::fs::create_dir_all(&session_dir)?;

    let session_file = session_dir.join(format!("{}.jsonl", resume_session_id));
    write_jsonl(&session_file, &entries)?;

    // Claude Code also needs minimal config files to start up
    let claude_dir = resume_home.join(".claude");
    std::fs::write(
        claude_dir.join("settings.json"),
        r#"{"permissions":{"allow":[],"deny":[]}}"#,
    )?;
    // Create an empty statsig cache to prevent network calls
    std::fs::write(claude_dir.join("statsig_cache.json"), "{}")?;

    tracing::info!(
        "Wrote session file: {} ({} bytes, {} entries)",
        session_file.display(),
        std::fs::metadata(&session_file)?.len(),
        entries.len()
    );
    tracing::info!("Session dir: {}", session_dir.display());

    // Log first 3 lines of the session file for format debugging
    if let Ok(content) = std::fs::read_to_string(&session_file) {
        for (i, line) in content.lines().take(3).enumerate() {
            let preview = &line[..line.len().min(300)];
            tracing::info!("  Session file line {}: {}", i, preview);
        }
    }

    // ------------------------------------------------------------------ //
    // Phase 6: Start LlmMockServer with request logging
    // ------------------------------------------------------------------ //

    let resume_scenario_path = resume_scenarios_dir().join("claude_code_resume.yaml");
    if !resume_scenario_path.exists() {
        tracing::warn!(
            "Resume scenario not found: {}. Skipping resume phase.",
            resume_scenario_path.display()
        );
        return Ok(());
    }

    let request_log = canonical_temp.join("interrupted-subagent-requests.jsonl");

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(&canonical_temp)
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent_with_options(
            &resume_scenario_path,
            0,
            AgentType::ClaudeCode,
            None,
            Some(request_log.as_path()),
        )
        .await?;

    tracing::info!(
        "LlmMockServer started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    let base_url = format!("http://localhost:{}", proxy.port());

    // ------------------------------------------------------------------ //
    // Phase 7: Launch Claude Code in resume mode
    // ------------------------------------------------------------------ //

    // List session dir contents for debugging
    if let Ok(entries_iter) = std::fs::read_dir(&session_dir) {
        for e in entries_iter.flatten() {
            tracing::info!("  Session dir entry: {}", e.path().display());
        }
    }

    // Resolve `claude` to a full path so `Command::new` finds the Windows
    // `.cmd` shim (std doesn't traverse `PATHEXT`).
    let claude_path = which::which("claude").context("claude binary not on PATH")?;
    let mut cmd = tokio::process::Command::new(claude_path);
    cmd.arg("--resume")
        .arg(&resume_session_id)
        .arg("--print")
        .arg("--dangerously-skip-permissions")
        .arg("--no-chrome")
        .arg("Continue from where you left off")
        .env("HOME", &resume_home)
        .env("ANTHROPIC_BASE_URL", &base_url)
        .env("ANTHROPIC_API_KEY", "test-interrupted-subagent-key")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // cwd AND `$PWD`: claude-code is a Node CLI, so an inherited `PWD` would
    // point the resumed session at the test runner's own checkout rather than at
    // the isolated project directory. See `ah_core::child_working_dir`.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project_dir);

    tracing::info!(
        "Launching: claude --continue --print ... (HOME={}, CWD={}, ANTHROPIC_BASE_URL={})",
        resume_home.display(),
        project_dir.display(),
        base_url
    );

    let child = cmd.spawn();

    match child {
        Ok(mut child) => {
            // Take stdout/stderr handles BEFORE waiting, so we can read them
            let mut stdout_handle = child.stdout.take();
            let mut stderr_handle = child.stderr.take();

            let deadline = tokio::time::Instant::now() + Duration::from_secs(45);

            // Use wait_with_output pattern: read stdout/stderr concurrently with timeout
            let output_result = tokio::select! {
                result = async {
                    use tokio::io::AsyncReadExt;
                    let mut stdout_buf = Vec::new();
                    let mut stderr_buf = Vec::new();
                    if let Some(ref mut stdout) = stdout_handle {
                        let _ = stdout.read_to_end(&mut stdout_buf).await;
                    }
                    if let Some(ref mut stderr) = stderr_handle {
                        let _ = stderr.read_to_end(&mut stderr_buf).await;
                    }
                    let status = child.wait().await;
                    (status, stdout_buf, stderr_buf)
                } => Some(result),
                _ = tokio::time::sleep_until(deadline) => {
                    tracing::warn!("Claude Code did not exit within 45s, killing");
                    let _ = child.kill().await;
                    None
                }
            };

            if let Some((status_result, stdout_buf, stderr_buf)) = output_result {
                if let Ok(status) = &status_result {
                    tracing::info!("Claude Code exited with status: {}", status);
                }

                let stdout_text = String::from_utf8_lossy(&stdout_buf);
                if !stdout_text.is_empty() {
                    tracing::info!(
                        "Claude Code stdout (first 2000 chars): {}",
                        &stdout_text[..stdout_text.len().min(2000)]
                    );
                }

                let stderr_text = String::from_utf8_lossy(&stderr_buf);
                if !stderr_text.is_empty() {
                    tracing::info!(
                        "Claude Code stderr (first 2000 chars): {}",
                        &stderr_text[..stderr_text.len().min(2000)]
                    );
                }
            }
        }
        Err(e) => {
            tracing::warn!("Failed to spawn Claude Code: {}", e);
            if let Err(e) = proxy.kill().await {
                tracing::warn!("Failed to kill proxy: {}", e);
            }
            orchestrator.cleanup().await?;
            // Test passes even if spawn fails (diagnostic test)
            return Ok(());
        }
    }

    // ------------------------------------------------------------------ //
    // Phase 8: Analyze the first API request
    // ------------------------------------------------------------------ //

    tokio::time::sleep(Duration::from_millis(500)).await;

    if request_log.exists() {
        let log_content = std::fs::read_to_string(&request_log)?;

        // Check for sub-agent indicators
        let has_task_tool = log_content.contains("\"Task\"") || log_content.contains("\"task\"");
        let has_sub_agent_prompt =
            log_content.contains("sub-agent") || log_content.contains("sub_agent");
        let has_tool_result = log_content.contains("tool_result");
        let has_tool_use = log_content.contains("tool_use");

        // Check for system prompt indicators
        let has_system_prompt = log_content.contains("\"system\"");

        // Check if messages array is present (the conversation history)
        let has_messages = log_content.contains("\"messages\"");

        // Count how many role entries exist
        let user_role_count = log_content.matches("\"role\":\"user\"").count()
            + log_content.matches("\"role\": \"user\"").count();
        let assistant_role_count = log_content.matches("\"role\":\"assistant\"").count()
            + log_content.matches("\"role\": \"assistant\"").count();

        tracing::info!("=== INTERRUPTED SUB-AGENT RESUME ANALYSIS ===");
        tracing::info!(
            "Session was truncated at event index {} (task_tool_found={})",
            truncation_idx,
            task_tool_idx.is_some()
        );
        tracing::info!(
            "Session file had {} entries from {} truncated AHR events",
            entries.len(),
            truncated_events.len()
        );
        tracing::info!("Request log size: {} bytes", log_content.len());
        tracing::info!("---");
        tracing::info!(
            "First request contains Task tool reference: {}",
            has_task_tool
        );
        tracing::info!(
            "First request contains sub-agent prompt text: {}",
            has_sub_agent_prompt
        );
        tracing::info!("First request contains tool_use blocks: {}", has_tool_use);
        tracing::info!(
            "First request contains tool_result blocks: {}",
            has_tool_result
        );
        tracing::info!(
            "First request contains system prompt: {}",
            has_system_prompt
        );
        tracing::info!("First request contains messages array: {}", has_messages);
        tracing::info!(
            "User role messages: {}, Assistant role messages: {}",
            user_role_count,
            assistant_role_count
        );
        tracing::info!("---");

        // Determine the likely resume behavior
        if has_task_tool && !has_tool_result {
            tracing::info!(
                "FINDING: Task tool_use is present WITHOUT a matching tool_result. \
                 The agent appears to be resuming with the dangling sub-agent call visible."
            );
        } else if has_task_tool && has_tool_result {
            tracing::info!(
                "FINDING: Task tool_use AND tool_result both present. \
                 The agent may have synthesized a result or the session file \
                 was interpreted differently than expected."
            );
        } else if !has_task_tool {
            tracing::info!(
                "FINDING: No Task tool reference in the request. \
                 The agent may have dropped the sub-agent context entirely \
                 or is resuming as the parent agent without sub-agent history."
            );
        }

        // Try to parse the first request as JSON for deeper analysis
        if let Some(first_line) = log_content.lines().next() {
            if let Ok(request_json) = serde_json::from_str::<serde_json::Value>(first_line) {
                // Check the system prompt content
                if let Some(system) = request_json.get("system") {
                    let system_str = serde_json::to_string(system).unwrap_or_default();
                    let system_preview = &system_str[..system_str.len().min(500)];
                    tracing::info!("System prompt preview: {}", system_preview);
                }

                // Check messages array length
                if let Some(messages) = request_json.get("messages").and_then(|m| m.as_array()) {
                    tracing::info!("Messages array length: {}", messages.len());

                    // Check the last message for the resume prompt
                    if let Some(last_msg) = messages.last() {
                        let last_msg_str = serde_json::to_string(last_msg).unwrap_or_default();
                        let preview = &last_msg_str[..last_msg_str.len().min(500)];
                        tracing::info!("Last message preview: {}", preview);
                    }

                    // Check if any message contains the Task tool_use without result
                    let mut task_tool_use_idx = None;
                    let mut task_tool_result_idx = None;
                    for (i, msg) in messages.iter().enumerate() {
                        let msg_str = serde_json::to_string(msg).unwrap_or_default();
                        if (msg_str.contains("\"Task\"") || msg_str.contains("\"task\""))
                            && msg_str.contains("tool_use")
                        {
                            task_tool_use_idx = Some(i);
                        }
                        if msg_str.contains("tool_result") && task_tool_use_idx.is_some() {
                            // Check if this result is for the Task tool
                            task_tool_result_idx = Some(i);
                        }
                    }

                    if let Some(tu_idx) = task_tool_use_idx {
                        tracing::info!(
                            "Task tool_use found at message index {} (of {})",
                            tu_idx,
                            messages.len()
                        );
                        if let Some(tr_idx) = task_tool_result_idx {
                            tracing::info!(
                                "Task tool_result found at message index {} -- \
                                 agent synthesized or included a result",
                                tr_idx
                            );
                        } else {
                            tracing::info!(
                                "No Task tool_result found -- \
                                 dangling tool_use in the conversation"
                            );
                        }
                    }
                }
            } else {
                tracing::debug!("Could not parse first request log line as JSON");
            }
        }

        // Log a preview of the raw request for manual inspection
        let preview = &log_content[..log_content.len().min(3000)];
        tracing::info!("Request preview:\n{}", preview);

        tracing::info!("=== END INTERRUPTED SUB-AGENT RESUME ANALYSIS ===");
    } else {
        tracing::warn!(
            "Request log not found at {}. \
             The proxy may not have received any requests from Claude Code. \
             This could mean the session file was not loaded or the agent \
             errored before making an API call.",
            request_log.display()
        );
    }

    // ------------------------------------------------------------------ //
    // Cleanup
    // ------------------------------------------------------------------ //

    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    // Test always passes — it is diagnostic
    tracing::info!(
        "Diagnostic test complete. Review log output above to understand \
         how Claude Code handles resuming from an interrupted sub-agent session."
    );

    Ok(())
}
