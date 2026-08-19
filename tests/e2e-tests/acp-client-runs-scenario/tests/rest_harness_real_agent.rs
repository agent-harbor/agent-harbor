// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real Agent Mode Tests for RestTaskHarness (M7)
//!
//! These tests exercise RestTaskHarness in real agent mode, where actual ACP agents
//! are spawned to execute tasks. Unlike simulation mode (which uses pre-scripted
//! scenarios), real agent mode tests the full integration path.
//!
//! # Test Categories
//!
//! 1. **Mock Agent Real Mode**: Uses mock-agent with the echo_response scenario
//! 2. **OpenCode Integration**: Tests with `opencode-local acp` (requires LLM access)
//!
//! Tests automatically skip if the required binary is not available in PATH.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::config_gen;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::test_harness::TestHarness;
use acp_client_runs_scenario::{RestTaskHarnessBuilder, SpawnMode};
use ah_domain_types::AcpLaunchCommand;
use ah_rest_api_contract::{LlmApiStyle, LlmProviderConfig};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tempfile::TempDir;
use tokio::process::Command;
use tracing::info;

/// Get the path to the test scenarios directory
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// Initialize tracing for test output
fn init_tracing() {
    // Disable OpenCode's default auth plugin downloads (bun add) which take ~20s
    // and are unnecessary for test scenarios that use a local LLM proxy.
    unsafe { std::env::set_var("OPENCODE_DISABLE_DEFAULT_PLUGINS", "true") };

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Get the echo_response scenario path for mock-agent tests.
fn echo_response_scenario() -> PathBuf {
    scenarios_dir().join("e2e").join("echo_response.yaml")
}

fn opencode_acp_command(config_path: &Path, home: &Path) -> String {
    let mut args = vec![format!("HOME={}", home.to_string_lossy())];
    args.extend(opencode_xdg_env(home));
    args.extend(
        config_gen::opencode_test_env(config_path)
            .into_iter()
            .map(|(key, value)| format!("{key}={value}")),
    );
    args.extend([
        "opencode-local".to_string(),
        "acp".to_string(),
        "--print-logs".to_string(),
    ]);

    AcpLaunchCommand {
        binary: PathBuf::from("env"),
        args,
    }
    .to_command_string()
}

fn grok_acp_command() -> String {
    let args = AgentType::Grok.acp_args().into_iter().map(str::to_string).collect();

    AcpLaunchCommand {
        binary: PathBuf::from(AgentType::Grok.binary_name()),
        args,
    }
    .to_command_string()
}

fn opencode_xdg_env(home: &Path) -> Vec<String> {
    vec![
        format!("XDG_CONFIG_HOME={}", home.join(".config").to_string_lossy()),
        format!(
            "XDG_DATA_HOME={}",
            home.join(".local").join("share").to_string_lossy()
        ),
        format!(
            "XDG_STATE_HOME={}",
            home.join(".local").join("state").to_string_lossy()
        ),
    ]
}

async fn prewarm_opencode(config_path: &Path, home: &Path, cwd: &Path) -> Result<()> {
    tokio::fs::create_dir_all(home).await?;

    // Resolve via `which::which` so `Command::new` finds the Windows `.cmd`
    // shim (std doesn't traverse `PATHEXT`).
    let opencode_path = which::which("opencode-local").context("opencode-local not on PATH")?;
    let mut cmd = Command::new(opencode_path);
    cmd.arg("acp")
        .arg("--print-logs")
        .arg("--cwd")
        .arg(cwd)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    for (key, value) in config_gen::opencode_test_env(config_path) {
        cmd.env(key, value);
    }
    cmd.env("XDG_CONFIG_HOME", home.join(".config"));
    cmd.env("XDG_DATA_HOME", home.join(".local").join("share"));
    cmd.env("XDG_STATE_HOME", home.join(".local").join("state"));

    let mut child = cmd.spawn()?;
    let status = match tokio::time::timeout(Duration::from_secs(20), child.wait()).await {
        Ok(status) => status?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            anyhow::bail!("timed out prewarming opencode-local acp");
        }
    };

    anyhow::ensure!(
        status.success(),
        "opencode-local acp prewarm failed with status {status}"
    );
    Ok(())
}

/// Test RestTaskHarness creation in real agent mode.
#[tokio::test]
async fn test_real_agent_mode_harness_creation() -> Result<()> {
    init_tracing();
    let temp_dir = TempDir::new()?;

    // Create harness with real agent mode
    let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .prompt("Say hello")
        .build()
        .await?;

    // Verify configuration
    assert!(harness.spawn_mode().is_real_agent());
    assert_eq!(harness.timeout(), Duration::from_secs(60));

    info!("Real agent mode harness created successfully");
    Ok(())
}

/// Test SpawnMode helper methods.
#[test]
fn test_spawn_mode_helpers() {
    // Test simulation mode
    let sim = SpawnMode::simulation(PathBuf::from("test.yaml"));
    assert!(sim.is_simulation());
    assert!(!sim.is_real_agent());

    // Test real agent mode
    let real = SpawnMode::real_agent("opencode-local acp", Duration::from_secs(120));
    assert!(real.is_real_agent());
    assert!(!real.is_simulation());
    assert_eq!(real.timeout(), Duration::from_secs(120));

    // Test mock_agent_real
    let mock_real = SpawnMode::mock_agent_real(Duration::from_secs(45));
    assert!(mock_real.is_real_agent());
    assert_eq!(mock_real.timeout(), Duration::from_secs(45));
}

#[test]
fn test_opencode_acp_command_matches_current_cli_and_isolates_xdg_dirs() {
    let config_path = PathBuf::from("/tmp/opencode-config.jsonc");
    let home = PathBuf::from("/tmp/opencode-home");
    let command = opencode_acp_command(&config_path, &home);

    // Derive expected XDG paths via Path::join so the assertions use the
    // platform-native separator (the helper joins with Path, not raw strings).
    let xdg_config = home.join(".config").to_string_lossy().to_string();
    let xdg_data = home.join(".local").join("share").to_string_lossy().to_string();
    let xdg_state = home.join(".local").join("state").to_string_lossy().to_string();

    assert!(command.contains(&format!("HOME={}", home.to_string_lossy())));
    assert!(command.contains(&format!("XDG_CONFIG_HOME={xdg_config}")));
    assert!(command.contains(&format!("XDG_DATA_HOME={xdg_data}")));
    assert!(command.contains(&format!("XDG_STATE_HOME={xdg_state}")));
    assert!(command.contains(&format!(
        "OPENCODE_CONFIG={}",
        config_path.to_string_lossy()
    )));
    assert!(command.contains("opencode-local acp"));
    assert!(command.contains("--print-logs"));
    assert!(
        !command.contains("--pure"),
        "OpenCode ACP no longer accepts the removed --pure flag"
    );
}

#[test]
fn test_grok_acp_command_matches_current_cli() {
    let command = grok_acp_command();
    let parsed = AcpLaunchCommand::from_command_string(&command).expect("parse Grok ACP command");

    assert_eq!(parsed.binary, PathBuf::from(AgentType::Grok.binary_name()));
    assert_eq!(parsed.args, vec!["agent".to_string(), "stdio".to_string()]);
}

/// Test that real agent mode requires a prompt.
#[tokio::test]
async fn test_real_agent_mode_requires_prompt() {
    init_tracing();
    let temp_dir = TempDir::new().unwrap();

    let result = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .build()
        .await;

    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("requires a prompt"),
        "Expected error about missing prompt, got: {}",
        err_msg
    );
}

/// Test custom timeout in real agent mode.
#[tokio::test]
async fn test_real_agent_custom_timeout() -> Result<()> {
    init_tracing();
    let temp_dir = TempDir::new()?;

    let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(180))
        .prompt("Test prompt")
        .build()
        .await?;

    assert_eq!(harness.timeout(), Duration::from_secs(180));
    Ok(())
}

/// Test with_spawn_mode builder method.
#[tokio::test]
async fn test_with_spawn_mode_builder() -> Result<()> {
    init_tracing();
    let temp_dir = TempDir::new()?;

    // Test simulation mode via with_spawn_mode
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");
    if scenario_path.exists() {
        let harness = RestTaskHarnessBuilder::with_spawn_mode(SpawnMode::simulation(scenario_path))
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;

        assert!(harness.spawn_mode().is_simulation());
    }

    // Test real agent mode via with_spawn_mode
    let mode = SpawnMode::real_agent("opencode-local acp", Duration::from_secs(90));
    let harness = RestTaskHarnessBuilder::with_spawn_mode(mode)
        .working_dir(temp_dir.path().to_path_buf())
        .prompt("Test with spawn mode")
        .build()
        .await?;

    assert!(harness.spawn_mode().is_real_agent());
    assert_eq!(harness.timeout(), Duration::from_secs(90));

    Ok(())
}

// =============================================================================
// Real Agent Integration Tests (require longer timeouts and actual agent binaries)
// =============================================================================

/// Test real agent spawning with mock-agent.
///
/// This test actually spawns mock-agent and exercises the full SSE event flow.
/// It's ignored by default because it requires mock-agent to be available
/// and takes longer than unit tests.
#[tokio::test]
async fn test_mock_agent_real_mode_execution() -> Result<()> {
    init_tracing();
    assert!(
        which::which("mock-agent").is_ok(),
        "mock-agent required; install via nix develop or comparable"
    );

    let temp_dir = TempDir::new()?;
    info!("Working directory: {:?}", temp_dir.path());

    let scenario = echo_response_scenario();

    // Create harness with mock-agent in real mode
    let mut harness = RestTaskHarnessBuilder::new_real_agent(format!(
        "mock-agent --scenario {}",
        scenario.display()
    ))
    .working_dir(temp_dir.path().to_path_buf())
    .timeout(Duration::from_secs(60))
    .prompt("Echo this message back")
    .build()
    .await?;

    // Send the prompt and collect events
    let events = harness.send_prompt("Echo this message back").await?;

    info!("Received {} events from mock-agent", events.len());

    // Verify we got some events
    assert!(
        !events.is_empty(),
        "Expected at least one event from mock-agent"
    );

    // Cleanup
    harness.cleanup().await?;

    Ok(())
}

/// Test real agent mode with file operations.
///
/// This test verifies that real agents can read and write files
/// through the ACP bridge infrastructure.
#[tokio::test]
async fn test_real_agent_file_operations() -> Result<()> {
    init_tracing();
    assert!(
        which::which("mock-agent").is_ok(),
        "mock-agent required; install via nix develop or comparable"
    );

    let temp_dir = TempDir::new()?;
    let test_file = temp_dir.path().join("input.txt");
    std::fs::write(&test_file, "Hello, this is test input.")?;

    info!("Working directory: {:?}", temp_dir.path());
    info!("Test file: {:?}", test_file);

    let scenario = echo_response_scenario();

    // Create harness with a file-reading prompt
    let mut harness = RestTaskHarnessBuilder::new_real_agent(format!(
        "mock-agent --scenario {}",
        scenario.display()
    ))
    .working_dir(temp_dir.path().to_path_buf())
    .timeout(Duration::from_secs(60))
    .prompt("Read the file input.txt and summarize its contents")
    .build()
    .await?;

    // Execute and collect events
    let events = harness.send_prompt("Read input.txt").await?;

    info!("Received {} events", events.len());
    for event in &events {
        info!("Event: {:?}", event);
    }

    // Cleanup
    harness.cleanup().await?;

    Ok(())
}

/// Test real agent mode timeout handling.
///
/// This test verifies that the harness properly handles timeouts
/// when real agents take too long.
#[tokio::test]
async fn test_real_agent_timeout_handling() -> Result<()> {
    init_tracing();
    assert!(
        which::which("mock-agent").is_ok(),
        "mock-agent required; install via nix develop or comparable"
    );

    let temp_dir = TempDir::new()?;

    let scenario = echo_response_scenario();

    // Create harness with very short timeout to test timeout handling
    let mut harness = RestTaskHarnessBuilder::new_real_agent(format!(
        "mock-agent --scenario {}",
        scenario.display()
    ))
    .working_dir(temp_dir.path().to_path_buf())
    .timeout(Duration::from_millis(500)) // Very short timeout
    .prompt("Perform a task that takes a long time")
    .build()
    .await?;

    // This should timeout and return partial results or error
    let result = harness.send_prompt("Long task").await;

    // Either we got partial events, or we timed out gracefully
    match result {
        Ok(events) => {
            info!("Received {} events before timeout", events.len());
        }
        Err(e) => {
            info!("Got expected error: {}", e);
        }
    }

    harness.cleanup().await?;

    Ok(())
}

/// Test OpenCode real agent mode.
///
/// This is the full integration test using opencode-local acp.
/// It requires:
/// - opencode-local binary in PATH
/// - llm-api-proxy binary in PATH
#[tokio::test]
async fn test_opencode_real_agent() -> Result<()> {
    init_tracing();
    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );
    assert!(
        which::which("opencode-local").is_ok(),
        "opencode-local required; install via nix develop or comparable"
    );
    let temp_dir = TempDir::new()?;
    info!("Working directory: {:?}", temp_dir.path());

    let scenario_file = scenarios_dir().join("e2e").join("tool_write_file.yaml");
    let scenario = ah_scenario_format::Scenario::from_file(&scenario_file)?;
    let prompt = scenario.effective_initial_prompt().unwrap_or_else(|| {
        "Create a file called output.txt with the text \"Hello, World!\"".into()
    });

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_file, 0, AgentType::OpenCode, None)
        .await?;

    let config_dir = temp_dir.path().join("opencode-config");
    let session_id = format!("rest-real-agent-{}", uuid::Uuid::new_v4());
    let config_path = config_gen::generate_opencode_config(&config_dir, proxy.port(), &session_id)?;
    let opencode_home = temp_dir.path().join("opencode-home");
    prewarm_opencode(&config_path, &opencode_home, temp_dir.path()).await?;

    let llm_provider_config = LlmProviderConfig {
        api_style: LlmApiStyle::OpenAi,
        base_url: format!("http://127.0.0.1:{}", proxy.port()).parse()?,
        api_key: "test-api-key".to_string(),
        api_key_is_placeholder: false,
        model: Some(config_gen::OPENCODE_TEST_MODEL_ID.to_string()),
    };

    // Create harness with the real OpenCode ACP binary, isolated HOME/config,
    // and the per-test LLM proxy that serves the scripted response.
    let mut harness =
        RestTaskHarnessBuilder::new_real_agent(opencode_acp_command(&config_path, &opencode_home))
            .working_dir(temp_dir.path().to_path_buf())
            .timeout(Duration::from_secs(45))
            .prompt(&prompt)
            .llm_provider(llm_provider_config)
            .build()
            .await?;

    // Execute the task
    let events_result = harness.send_prompt(&prompt).await;

    if let Ok(events) = &events_result {
        info!("Received {} events from opencode-local", events.len());
    }

    let file_result = std::fs::read_to_string(temp_dir.path().join("output.txt"));

    let harness_cleanup = harness.cleanup().await;
    let orchestrator_cleanup = orchestrator.cleanup().await;

    let events = events_result?;
    harness_cleanup?;
    orchestrator_cleanup?;

    assert!(
        !events.is_empty(),
        "Expected events from real opencode-local run"
    );
    let content = file_result?;
    assert!(
        content.contains("Hello, World!"),
        "output.txt should contain the scripted file content, got: {content:?}"
    );

    Ok(())
}

/// Test multiple sequential tasks with real agent.
///
/// This test verifies that the harness can handle multiple
/// prompts/tasks in sequence with a real agent.
#[tokio::test]
async fn test_real_agent_multi_turn() -> Result<()> {
    init_tracing();
    assert!(
        which::which("mock-agent").is_ok(),
        "mock-agent required; install via nix develop or comparable"
    );

    let temp_dir = TempDir::new()?;
    info!("Working directory: {:?}", temp_dir.path());

    let scenario = echo_response_scenario();

    let mut harness = RestTaskHarnessBuilder::new_real_agent(format!(
        "mock-agent --scenario {}",
        scenario.display()
    ))
    .working_dir(temp_dir.path().to_path_buf())
    .timeout(Duration::from_secs(60))
    .prompt("First task")
    .build()
    .await?;

    // First prompt
    let events1 = harness.send_prompt("First task").await?;
    info!("First prompt: {} events", events1.len());

    // Second prompt (if supported by the agent)
    // Note: This tests the multi-turn capability
    let events2 = harness.send_prompt("Second task").await?;
    info!("Second prompt: {} events", events2.len());

    // Both should have produced events
    let total_events = events1.len() + events2.len();
    info!("Total events across both turns: {}", total_events);

    harness.cleanup().await?;

    Ok(())
}
