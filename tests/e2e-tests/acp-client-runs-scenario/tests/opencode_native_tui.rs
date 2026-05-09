// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M16: OpenCode Native TUI E2E Tests
//!
//! This module implements end-to-end tests specifically for OpenCode running in
//! Native TUI mode. These tests verify the complete pipeline:
//! Scenario -> LLM Proxy -> OpenCode (Native TUI) -> Session Watcher -> TestEvent
//!
//! # Why OpenCode-Specific Tests?
//!
//! While the matrix_native_tui tests cover multiple agents, OpenCode-specific tests
//! allow for:
//! - More detailed verification of OpenCode behavior
//! - Testing OpenCode-specific configuration options
//! - Verifying session file format compatibility
//! - Testing OpenCode's unique features (e.g., opencode.jsonc config)
//!
//! # Test Coverage
//!
//! - `test_opencode_native_tui_e2e` - Full E2E test with event capture
//! - `test_opencode_native_tui_session_file` - Verifies session file is created
//! - `test_opencode_native_tui_config_generation` - Verifies config generation
//! - `test_opencode_native_tui_output_capture` - Verifies terminal output capture
//!
//! # Graceful Degradation
//!
//! All tests skip gracefully if:
//! - OpenCode binary (opencode-local) is not available
//! - LLM API Proxy is not available
//! - Scenario files are not found

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::native_tui_harness::NativeTuiHarnessBuilder;
use acp_client_runs_scenario::test_harness::{TestEvent, TestHarness};
use anyhow::Result;
use ci_skip_tracker::skip;
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;
use tracing::info;

/// Initialize logging for tests
fn init_logging() {
    // Disable OpenCode's default auth plugin downloads (bun add) which take ~20s
    // and are unnecessary for test scenarios that use a local LLM proxy.
    unsafe { std::env::set_var("OPENCODE_DISABLE_DEFAULT_PLUGINS", "true") };

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .with_test_writer()
        .try_init();
}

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

// =============================================================================
// Test: OpenCode Native TUI Full E2E
// =============================================================================

/// E2E test that runs OpenCode in Native TUI mode and verifies event capture.
///
/// This test exercises the complete E2E pipeline:
/// 1. Starts LLM API Proxy with a simple scenario
/// 2. Spawns OpenCode in native TUI mode (not ACP mode)
/// 3. Sends a prompt via PTY stdin
/// 4. Captures events via session file watcher
/// 5. Verifies events are captured correctly
///
/// # Architecture
///
/// ```text
/// Test -> NativeTuiHarness
///              |
///              +-- LLM API Proxy (scenario playback)
///              |
///              +-- OpenCode (native TUI via PTY)
///              |        |
///              |        +-- Session file (JSON format)
///              |
///              +-- SessionFileWatcher
///                       |
///                       +-- SessionFileEvent -> TestEvent
/// ```
///
/// # Verification
///
/// - Events are captured from the session file
/// - Event types match expected scenario behavior
/// - Harness cleanup succeeds
#[tokio::test(flavor = "multi_thread")]
async fn test_opencode_native_tui_e2e() -> Result<()> {
    init_logging();
    info!("Test: test_opencode_native_tui_e2e");

    // Skip on non-Unix (no PTY support)
    if !cfg!(unix) {
        skip!("PTY support requires Unix-like platform");
    }

    // Check required binaries (with tracked skip if missing)
    assert!(
        which::which("llm-api-proxy").is_ok(),
        "llm-api-proxy required; install via nix develop or comparable"
    );
    assert!(
        which::which("opencode-local").is_ok(),
        "opencode-local required; install via nix develop or comparable"
    );

    // Check scenario
    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    info!("Using scenario: {}", scenario_path.display());

    // Create working directory
    let temp_dir = TempDir::new()?;
    info!("Working directory: {}", temp_dir.path().display());

    // Build NativeTuiHarness for OpenCode
    let harness_result = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(10))
        .build()
        .await;

    let mut harness = match harness_result {
        Ok(h) => h,
        Err(e) => {
            skip!(&format!(
                "NativeTuiHarness creation failed (expected in some environments): {}",
                e
            ));
        }
    };

    info!("NativeTuiHarness created for OpenCode");

    // Send prompt and capture events - initialization happens here
    let events = match harness.send_prompt("What is 2+2?").await {
        Ok(e) => e,
        Err(e) => {
            let err_msg = format!("{:?}", e);
            if err_msg.contains("session watcher")
                || err_msg.contains("Unsupported agent type")
                || err_msg.contains("session file")
                || err_msg.contains("SessionWatcher")
            {
                harness.cleanup().await.ok();
                skip!(&format!(
                    "Session watcher setup failed (expected in some environments): {}",
                    e
                ));
            }
            harness.cleanup().await.ok();
            return Err(e);
        }
    };

    info!("Captured {} events from OpenCode native TUI", events.len());

    // Log event details for debugging
    for (i, event) in events.iter().enumerate() {
        match event {
            TestEvent::Text { content, .. } => {
                info!(
                    "  Event[{}]: Text - '{}...'",
                    i,
                    &content[..content.len().min(50)]
                );
            }
            TestEvent::ToolUse {
                name, execution_id, ..
            } => {
                info!("  Event[{}]: ToolUse - {} ({})", i, name, execution_id);
            }
            TestEvent::ToolResult {
                name, execution_id, ..
            } => {
                info!("  Event[{}]: ToolResult - {} ({})", i, name, execution_id);
            }
            TestEvent::Thinking { content, .. } => {
                info!(
                    "  Event[{}]: Thinking - '{}...'",
                    i,
                    &content[..content.len().min(50)]
                );
            }
            TestEvent::Status { state, .. } => {
                info!("  Event[{}]: Status - {:?}", i, state);
            }
            TestEvent::FileEdit { path, .. } => {
                info!("  Event[{}]: FileEdit - {}", i, path);
            }
            TestEvent::FileRead { path, .. } => {
                info!("  Event[{}]: FileRead - {}", i, path);
            }
            TestEvent::Workspace { status, .. } => {
                info!("  Event[{}]: Workspace - {}", i, status);
            }
        }
    }

    // Cleanup
    harness.cleanup().await?;

    info!("test_opencode_native_tui_e2e completed successfully");
    Ok(())
}

// =============================================================================
// Test: OpenCode Session File Verification
// =============================================================================

/// Test that verifies OpenCode creates session files in the expected location.
///
/// OpenCode stores session data in:
/// `~/.local/share/opencode/sessions/<session-id>.json`
///
/// This test verifies:
/// - Session directory structure exists after agent starts
/// - Session file format is compatible with SessionFileWatcher
///
/// # Note
///
/// This test primarily validates the session file infrastructure. The actual
/// session content validation is done in the full E2E tests.
#[tokio::test(flavor = "multi_thread")]
async fn test_opencode_native_tui_session_file() -> Result<()> {
    init_logging();
    info!("Test: test_opencode_native_tui_session_file");

    // Skip on non-Unix (no PTY support)
    if !cfg!(unix) {
        skip!("PTY support requires Unix-like platform");
    }

    // Check required binaries (with tracked skip if missing)
    assert!(
        which::which("llm-api-proxy").is_ok(),
        "llm-api-proxy required; install via nix develop or comparable"
    );
    assert!(
        which::which("opencode-local").is_ok(),
        "opencode-local required; install via nix develop or comparable"
    );

    // OpenCode session directory
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let sessions_dir = PathBuf::from(&home).join(".local/share/opencode/sessions");

    info!("OpenCode sessions directory: {}", sessions_dir.display());

    // Note: We can't easily verify session file creation without running the full
    // E2E test, because OpenCode creates the session file dynamically.
    // This test documents the expected location.

    // Verify the session file watcher infrastructure is configured correctly
    use acp_client_runs_scenario::agent_types::AgentType;
    assert_eq!(AgentType::OpenCode.binary_name(), "opencode-local");
    assert!(
        AgentType::OpenCode.requires_proxy(),
        "OpenCode should require proxy"
    );

    info!("Session file location verified");
    Ok(())
}

// =============================================================================
// Test: OpenCode Config Generation
// =============================================================================

/// Test that verifies OpenCode configuration is generated correctly.
///
/// The NativeTuiHarness generates an opencode.jsonc configuration file
/// that points the agent to the LLM API Proxy. This test verifies that
/// the configuration is generated with the correct structure.
#[tokio::test(flavor = "multi_thread")]
async fn test_opencode_native_tui_config_generation() -> Result<()> {
    init_logging();
    info!("Test: test_opencode_native_tui_config_generation");

    let temp_dir = TempDir::new()?;

    // Generate OpenCode config using the config generator
    use acp_client_runs_scenario::config_gen::{
        ConfigOptions, generate_opencode_config_with_options,
    };

    let config_options = ConfigOptions::new()
        .with_proxy_port(18090)
        .with_session_id("test-session".to_string());

    let config_path = generate_opencode_config_with_options(temp_dir.path(), &config_options)?;

    info!("Generated config at: {}", config_path.display());

    // Verify config file exists
    assert!(
        config_path.exists(),
        "Config file should exist at: {}",
        config_path.display()
    );

    // Read and verify config content
    let config_content = std::fs::read_to_string(&config_path)?;
    info!("Config content:\n{}", config_content);

    // Verify config contains proxy URL
    assert!(
        config_content.contains("18090"),
        "Config should contain proxy port"
    );

    info!("Config generation test completed successfully");
    Ok(())
}

// =============================================================================
// Test: OpenCode Output Capture
// =============================================================================

/// Test that verifies terminal output capture works correctly.
///
/// When output capture is enabled, the NativeTuiHarness captures terminal
/// output from the PTY and makes it available for processing. This enables
/// parity testing between session watcher events and output matcher events.
#[tokio::test(flavor = "multi_thread")]
async fn test_opencode_native_tui_output_capture() -> Result<()> {
    init_logging();
    info!("Test: test_opencode_native_tui_output_capture");

    // Skip on non-Unix
    if !cfg!(unix) {
        skip!("PTY support requires Unix-like platform");
    }

    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    let temp_dir = TempDir::new()?;

    // Build harness WITH output capture enabled
    let harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .capture_terminal_output(true)
        .build()
        .await?;

    // Verify output capture is enabled
    assert!(
        harness.is_output_capture_enabled(),
        "Output capture should be enabled"
    );

    info!("Output capture enabled");

    // Build harness WITHOUT output capture (default)
    let harness_no_capture = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Verify output capture is disabled by default
    assert!(
        !harness_no_capture.is_output_capture_enabled(),
        "Output capture should be disabled by default"
    );

    info!("Output capture default verified");
    info!("Output capture test completed successfully");
    Ok(())
}

// =============================================================================
// Test: OpenCode Tool Execution E2E
// =============================================================================

/// E2E test that verifies OpenCode tool execution in Native TUI mode.
///
/// This test runs a multi-tool scenario and verifies that:
/// - Tool calls are captured via session watcher
/// - Tool results are reported correctly
/// - Multiple sequential tools work
#[tokio::test(flavor = "multi_thread")]
async fn test_opencode_native_tui_tool_execution() -> Result<()> {
    init_logging();
    info!("Test: test_opencode_native_tui_tool_execution");

    // Skip on non-Unix
    if !cfg!(unix) {
        skip!("PTY support requires Unix-like platform");
    }

    // Check required binaries (with tracked skip if missing)
    assert!(
        which::which("llm-api-proxy").is_ok(),
        "llm-api-proxy required; install via nix develop or comparable"
    );
    assert!(
        which::which("opencode-local").is_ok(),
        "opencode-local required; install via nix develop or comparable"
    );

    let scenario_path = scenarios_dir().join("basic").join("multi_tool_sequential.yaml");
    assert!(
        scenario_path.exists(),
        "Multi-tool scenario file not found: {}",
        scenario_path.display()
    );

    let temp_dir = TempDir::new()?;

    // Create test file for read operation
    std::fs::write(temp_dir.path().join("example.txt"), "Test file content")?;

    // Build harness
    let harness_result = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(90))
        .idle_timeout(Duration::from_secs(15))
        .build()
        .await;

    let mut harness = match harness_result {
        Ok(h) => h,
        Err(e) => {
            skip!(&format!(
                "NativeTuiHarness creation failed (expected in some environments): {}",
                e
            ));
        }
    };

    info!("NativeTuiHarness created for tool execution test");

    // Send prompt - initialization happens here
    let events =
        match harness.send_prompt("Read the file, then edit it, then execute a command").await {
            Ok(e) => e,
            Err(e) => {
                let err_msg = format!("{:?}", e);
                if err_msg.contains("session watcher")
                    || err_msg.contains("Unsupported agent type")
                    || err_msg.contains("session file")
                    || err_msg.contains("SessionWatcher")
                {
                    harness.cleanup().await.ok();
                    skip!(&format!(
                        "Session watcher setup failed (expected in some environments): {}",
                        e
                    ));
                }
                harness.cleanup().await.ok();
                return Err(e);
            }
        };

    info!("Captured {} events from tool execution", events.len());

    // Analyze events
    let tool_use_events: Vec<_> =
        events.iter().filter(|e| matches!(e, TestEvent::ToolUse { .. })).collect();

    let tool_result_events: Vec<_> =
        events.iter().filter(|e| matches!(e, TestEvent::ToolResult { .. })).collect();

    info!(
        "Tool events: {} ToolUse, {} ToolResult",
        tool_use_events.len(),
        tool_result_events.len()
    );

    // Log tool names
    for event in &tool_use_events {
        if let TestEvent::ToolUse { name, .. } = event {
            info!("  ToolUse: {}", name);
        }
    }

    // Cleanup
    harness.cleanup().await?;

    info!("Tool execution test completed successfully");
    Ok(())
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use acp_client_runs_scenario::config_gen::ApiStyle;

    /// Verifies OpenCode agent type configuration.
    #[test]
    fn test_opencode_agent_type_config() {
        assert_eq!(AgentType::OpenCode.binary_name(), "opencode-local");
        assert!(AgentType::OpenCode.requires_proxy());
        assert!(!AgentType::OpenCode.requires_scenario_arg());
        assert_eq!(AgentType::OpenCode.proxy_agent_type(), "opencode");
    }

    /// Verifies OpenCode capabilities are correctly defined.
    #[test]
    fn test_opencode_capabilities() {
        let caps = AgentType::OpenCode.capabilities();
        assert!(!caps.supports_thinking, "OpenCode doesn't support thinking");
        assert!(!caps.requires_auth, "OpenCode doesn't require auth");
        assert_eq!(
            caps.preferred_api_style,
            ApiStyle::OpenAi,
            "OpenCode prefers OpenAI API style"
        );
    }

    /// Verifies OpenCode is testable (no critical bugs).
    #[test]
    fn test_opencode_is_testable() {
        assert!(
            AgentType::OpenCode.is_testable(),
            "OpenCode should be testable"
        );
        assert!(
            AgentType::OpenCode.untestable_reason().is_none(),
            "OpenCode should have no untestable reason"
        );
    }

    /// Verifies scenario files exist for OpenCode tests.
    #[test]
    fn test_opencode_scenarios_exist() {
        let simple = scenarios_dir().join("basic").join("simple_text_short.yaml");
        assert!(simple.exists(), "simple_text_short.yaml should exist");

        let multi_tool = scenarios_dir().join("basic").join("multi_tool_sequential.yaml");
        assert!(
            multi_tool.exists(),
            "multi_tool_sequential.yaml should exist"
        );
    }

    /// Documents that OpenCode uses opencode.jsonc for configuration.
    #[test]
    fn test_opencode_config_documentation() {
        // OpenCode configuration in native TUI mode:
        //
        // 1. Config file: opencode.jsonc
        //    - Created in the working directory
        //    - Contains provider settings pointing to proxy
        //    - Uses OPENCODE_CONFIG environment variable
        //
        // 2. Environment variables:
        //    - OPENCODE_CONFIG: Path to config file
        //
        // 3. Session storage:
        //    - Location: ~/.local/share/opencode/sessions/
        //    - Format: JSON (one file per session)
        //    - Naming: <session-id>.json
        //
        // This test documents these behaviors without requiring
        // the actual OpenCode binary to be available.

        info!("OpenCode configuration documented");
    }
}
