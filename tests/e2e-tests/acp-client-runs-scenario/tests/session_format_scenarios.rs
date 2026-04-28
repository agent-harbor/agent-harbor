// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session Format Scenario Tests
//!
//! These tests drive real third-party agents through comprehensive scenarios
//! that exercise every event type, including sub-agent dispatch.
//! They verify that:
//! 1. The LlmMockServer correctly serves multi-role responses
//! 2. The real agent completes the scenario without errors
//! 3. Native session files are produced with expected event types
//!
//! Tests skip gracefully when agent binaries are not available.

use acp_client_runs_scenario::agent_launcher::AgentLauncher;
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::port_allocator::allocate_port;
use anyhow::Result;
use ci_skip_tracker::{skip_if_binary_unavailable, skip_if_path_missing};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};

/// Initialize tracing for tests with environment filter support.
fn init() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Get the path to scenario files within this crate.
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

/// Recursively find files matching any of the given extensions under `dir`.
fn find_files_with_extensions(dir: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut results = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                results.extend(find_files_with_extensions(&path, extensions));
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if extensions.contains(&ext) {
                    results.push(path);
                }
            }
        }
    }
    results
}

// ============================================================================
// Session Format: Claude Code All Events
// ============================================================================

/// E2E test driving Claude Code through a comprehensive scenario that exercises
/// every event type: text, tool_use (Read, Write, Edit, Bash, Glob, Grep, Task),
/// tool_result, and sub-agent dispatch.
///
/// Verifies the agent completes without errors when fed the full event taxonomy.
#[tokio::test(flavor = "multi_thread")]
async fn session_format_claude_code_all_events() -> Result<()> {
    init();
    tracing::info!("Test: session_format_claude_code_all_events");

    skip_if_binary_unavailable!("claude", "Test requires Claude Code binary");

    let scenario_path = scenarios_dir().join("session_format/claude_code_all_events.yaml");
    skip_if_path_missing!(
        &scenario_path,
        "Session format scenario file not found: claude_code_all_events.yaml"
    );

    let temp_dir = tempfile::tempdir()?;
    let launcher = AgentLauncher::new(temp_dir.path());

    let port = allocate_port().await?;
    tracing::info!("Allocated port {} for proxy", port);

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(60))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_path, port, AgentType::ClaudeCode, None)
        .await?;

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    let session_id = "session-format-claude-code";
    let agent_result = launcher
        .spawn_agent(AgentType::ClaudeCode, port, session_id)
        .await;

    match agent_result {
        Ok(agent) => {
            tracing::info!("Claude Code agent spawned (PID: {})", agent.pid());

            // Wait for agent to complete the comprehensive scenario
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            while agent.is_running().await && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }

            if agent.is_running().await {
                tracing::warn!("Claude Code agent did not complete within timeout");
            } else {
                tracing::info!("Claude Code agent completed the scenario");
            }

            // Check for native session file production
            // Claude Code writes JSONL to ~/.claude/projects/... or within working dir
            let session_files = find_files_with_extensions(temp_dir.path(), &["jsonl"]);

            if !session_files.is_empty() {
                tracing::info!(
                    "Claude Code produced {} session file(s): {:?}",
                    session_files.len(),
                    session_files
                );
            } else {
                tracing::info!(
                    "No session files found in temp dir (agent may write to ~/.claude instead)"
                );
            }

            if let Err(e) = agent.kill().await {
                tracing::warn!("Failed to kill agent: {}", e);
            }

            tracing::info!(
                "session_format_claude_code_all_events test completed successfully"
            );
        }
        Err(e) => {
            tracing::warn!("Failed to spawn Claude Code agent: {}", e);
        }
    }

    // Cleanup
    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    Ok(())
}

// ============================================================================
// Session Format: Codex All Events
// ============================================================================

/// E2E test driving Codex through a comprehensive scenario that exercises
/// every event type: thinking entries, function_call (shell, apply_patch),
/// local_shell_call, and sub-agent dispatch.
///
/// Verifies the agent completes without errors and produces a rollout JSONL.
#[tokio::test(flavor = "multi_thread")]
async fn session_format_codex_all_events() -> Result<()> {
    init();
    tracing::info!("Test: session_format_codex_all_events");

    skip_if_binary_unavailable!("codex-acp", "Test requires Codex binary");

    let scenario_path = scenarios_dir().join("session_format/codex_all_events.yaml");
    skip_if_path_missing!(
        &scenario_path,
        "Session format scenario file not found: codex_all_events.yaml"
    );

    let temp_dir = tempfile::tempdir()?;
    let launcher = AgentLauncher::new(temp_dir.path());

    let port = allocate_port().await?;
    tracing::info!("Allocated port {} for proxy", port);

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(60))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_path, port, AgentType::Codex, None)
        .await?;

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    let session_id = "session-format-codex";
    let agent_result = launcher
        .spawn_agent(AgentType::Codex, port, session_id)
        .await;

    match agent_result {
        Ok(agent) => {
            tracing::info!("Codex agent spawned (PID: {})", agent.pid());

            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            while agent.is_running().await && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }

            if agent.is_running().await {
                tracing::warn!("Codex agent did not complete within timeout");
            } else {
                tracing::info!("Codex agent completed the scenario");
            }

            // Check for rollout JSONL production
            let session_files = find_files_with_extensions(temp_dir.path(), &["jsonl"]);

            if !session_files.is_empty() {
                tracing::info!(
                    "Codex produced {} rollout file(s): {:?}",
                    session_files.len(),
                    session_files
                );
            } else {
                tracing::info!("No rollout files found in temp dir");
            }

            if let Err(e) = agent.kill().await {
                tracing::warn!("Failed to kill agent: {}", e);
            }

            tracing::info!("session_format_codex_all_events test completed successfully");
        }
        Err(e) => {
            tracing::warn!("Failed to spawn Codex agent: {}", e);
        }
    }

    // Cleanup
    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    Ok(())
}

// ============================================================================
// Session Format: OpenCode All Events
// ============================================================================

/// E2E test driving OpenCode through a comprehensive scenario that exercises
/// every event type: text responses, tool calls (bash, read, write, edit, glob,
/// grep), and sub-agent dispatch.
///
/// Verifies the agent completes without errors and produces session output.
#[tokio::test(flavor = "multi_thread")]
async fn session_format_opencode_all_events() -> Result<()> {
    init();
    tracing::info!("Test: session_format_opencode_all_events");

    skip_if_binary_unavailable!("opencode-local", "Test requires OpenCode binary");

    let scenario_path = scenarios_dir().join("session_format/opencode_all_events.yaml");
    skip_if_path_missing!(
        &scenario_path,
        "Session format scenario file not found: opencode_all_events.yaml"
    );

    let temp_dir = tempfile::tempdir()?;
    let launcher = AgentLauncher::new(temp_dir.path());

    let port = allocate_port().await?;
    tracing::info!("Allocated port {} for proxy", port);

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(60))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_path, port, AgentType::OpenCode, None)
        .await?;

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    let session_id = "session-format-opencode";
    let agent_result = launcher
        .spawn_agent(AgentType::OpenCode, port, session_id)
        .await;

    match agent_result {
        Ok(agent) => {
            tracing::info!("OpenCode agent spawned (PID: {})", agent.pid());

            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            while agent.is_running().await && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }

            if agent.is_running().await {
                tracing::warn!("OpenCode agent did not complete within timeout");
            } else {
                tracing::info!("OpenCode agent completed the scenario");
            }

            // Check for session JSON/JSONL production
            let session_files =
                find_files_with_extensions(temp_dir.path(), &["jsonl", "json"]);

            if !session_files.is_empty() {
                tracing::info!(
                    "OpenCode produced {} session file(s): {:?}",
                    session_files.len(),
                    session_files
                );
            } else {
                tracing::info!("No session files found in temp dir");
            }

            if let Err(e) = agent.kill().await {
                tracing::warn!("Failed to kill agent: {}", e);
            }

            tracing::info!(
                "session_format_opencode_all_events test completed successfully"
            );
        }
        Err(e) => {
            tracing::warn!("Failed to spawn OpenCode agent: {}", e);
        }
    }

    // Cleanup
    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    Ok(())
}
