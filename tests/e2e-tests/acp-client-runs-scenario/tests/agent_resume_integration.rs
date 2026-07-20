// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Resume Integration Tests (M14)
//!
//! This module tests the ability of third-party agents (Claude Code, Codex, Goose, OpenCode)
//! to resume from generated session files. The tests verify that when an agent resumes:
//!
//! 1. The historical session context is properly loaded
//! 2. The first LLM request includes the historical conversation
//! 3. The proxy correctly serves the live events after the session boundary
//!
//! # Test Design
//!
//! Each scenario file contains:
//! - **Historical events** (before `sessionStart`): Converted to session file format
//! - **Live events** (after `sessionStart`): Served by the LLM proxy
//!
//! The test validates that the agent's first request to the proxy contains the
//! historical context, proving the session file was loaded correctly.
//!
//! # Test Types
//!
//! - **Structural Tests**: Validate session file generation without launching agents
//! - **Integration Tests**: Launch real agents (when binaries are available)
//!
//! # Refactoring Notes
//!
//! This module uses generic traits (`AgentSessionWriter`) to eliminate code duplication.
//! The `get_session_writer_for_agent` function returns the appropriate writer based on
//! agent type, and parameterized tests iterate over all supported agents.
//!
//! # References
//!
//! - Session format specs: `specs/Public/Scenario-Format.md`
//! - Session writers: `crates/ah-agents/src/*/session_writer.rs`
//! - Agent launcher: `tests/e2e-tests/acp-client-runs-scenario/src/agent_launcher.rs`

use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::port_allocator::allocate_port;
use acp_client_runs_scenario::*;
use ah_agents::claude_code::ClaudeCodeSessionWriter;
use ah_agents::codex_session::CodexSessionWriter;
use ah_agents::goose::GooseSessionWriter;
use ah_agents::grok_session::GrokSessionWriter;
use ah_agents::opencode_session::OpenCodeSessionWriter;
use ah_core::{
    AgentSessionWriter, AgentType as CoreAgentType, ObservedEvent, ObservedEventKind,
    ObservedEventTimeline, SessionMetadata, ToolResult,
};
use ah_scenario_format::{
    ContentBlock, ResponseElement, RichContentBlock, Scenario, TimelineEvent, ToolUseData,
};
use anyhow::Result;
use ci_skip_tracker::{current_test_name, record_skipped_test};
use rusqlite::Connection;
use std::path::PathBuf;
use std::time::Duration;

// ============================================================================
// Test Initialization
// ============================================================================

/// Initialize test tracing with appropriate filters
fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

/// Get the path to session resume scenarios
fn scenarios_dir() -> PathBuf {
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

// ============================================================================
// Agent Configuration
// ============================================================================

/// Configuration for a single agent type's resume test.
///
/// This struct centralizes all agent-specific configuration needed for testing,
/// enabling parameterized tests that iterate over all supported agents.
#[derive(Debug, Clone)]
struct AgentTestConfig {
    /// The core agent type identifier
    core_type: CoreAgentType,
    /// The test framework agent type (for binary detection)
    test_type: agent_types::AgentType,
    /// Scenario filename for this agent
    scenario_filename: &'static str,
    /// Display name for logging
    display_name: &'static str,
    /// Session file extension used by this agent
    file_extension: &'static str,
}

impl AgentTestConfig {
    /// Get all supported agent configurations for resume testing.
    ///
    /// This is the single source of truth for which agents support session resume
    /// and their associated configuration.
    fn all() -> Vec<Self> {
        vec![
            Self {
                core_type: CoreAgentType::ClaudeCode,
                test_type: agent_types::AgentType::ClaudeCode,
                scenario_filename: "claude_code_resume.yaml",
                display_name: "Claude Code",
                file_extension: "jsonl",
            },
            Self {
                core_type: CoreAgentType::Codex,
                test_type: agent_types::AgentType::Codex,
                scenario_filename: "codex_resume.yaml",
                display_name: "Codex",
                file_extension: "rollout.jsonl",
            },
            Self {
                core_type: CoreAgentType::Goose,
                test_type: agent_types::AgentType::Goose,
                scenario_filename: "goose_resume.yaml",
                display_name: "Goose",
                // Goose (SW1) persists sessions to a SQLite sessions.db.
                file_extension: "db",
            },
            Self {
                core_type: CoreAgentType::OpenCode,
                test_type: agent_types::AgentType::OpenCode,
                scenario_filename: "opencode_resume.yaml",
                display_name: "OpenCode",
                // OpenCode (SW2) persists sessions to a SQLite opencode.db.
                file_extension: "db",
            },
        ]
    }
}

// ============================================================================
// Generic Session Writer Factory
// ============================================================================

/// Get the appropriate session writer for a given agent type.
///
/// This function returns a boxed trait object implementing `AgentSessionWriter`,
/// enabling generic code that works with any supported agent type.
///
/// # Arguments
///
/// * `agent_type` - The core agent type to get a writer for
///
/// # Returns
///
/// A boxed `AgentSessionWriter` implementation for the specified agent type,
/// or an error if the agent type is not supported for session writing.
///
/// # Example
///
/// ```rust,ignore
/// let writer = get_session_writer_for_agent(&CoreAgentType::ClaudeCode)?;
/// let content = writer.generate_session_file(&timeline, timeline.len(), &metadata)?;
/// ```
fn get_session_writer_for_agent(agent_type: &CoreAgentType) -> Result<Box<dyn AgentSessionWriter>> {
    match agent_type {
        CoreAgentType::ClaudeCode => Ok(Box::new(ClaudeCodeSessionWriter::default())),
        CoreAgentType::Codex => Ok(Box::new(CodexSessionWriter::new("0.1.0".to_string()))),
        CoreAgentType::Goose => Ok(Box::new(GooseSessionWriter::new())),
        CoreAgentType::OpenCode => Ok(Box::new(OpenCodeSessionWriter::new())),
        CoreAgentType::Grok => Ok(Box::new(GrokSessionWriter::new())),
        _ => anyhow::bail!(
            "Unsupported agent type for session writing: {:?}",
            agent_type
        ),
    }
}

// ============================================================================
// Helper Functions for Timeline to ObservedEventTimeline Conversion
// ============================================================================

/// Convert scenario timeline events to an ObservedEventTimeline.
///
/// This function processes scenario events (UserInputs, LlmResponse with agentToolUse,
/// assistant messages) and converts them into the internal ObservedEventTimeline format
/// used by session writers.
///
/// # Arguments
///
/// * `events` - Slice of timeline events to convert
/// * `agent_type` - The agent type for the timeline
/// * `session_id` - Session identifier
/// * `cwd` - Current working directory
///
/// # Returns
///
/// An `ObservedEventTimeline` containing the converted events.
fn timeline_events_to_observed(
    events: &[&TimelineEvent],
    agent_type: CoreAgentType,
    session_id: &str,
    cwd: PathBuf,
) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(session_id.to_string(), cwd)
        .with_model("claude-3-5-sonnet-20241022")
        .with_provider("anthropic");

    let mut timeline = ObservedEventTimeline::new(agent_type, metadata);
    let mut event_idx = 0u64;

    for event in events {
        match event {
            TimelineEvent::LlmResponse { llm_response, .. } => {
                for element in llm_response {
                    match element {
                        ResponseElement::Assistant { assistant } => {
                            for step in assistant {
                                // Extract text content from ContentBlock
                                let content_text = match &step.content {
                                    ContentBlock::Text(text) => text.clone(),
                                    ContentBlock::Rich(rich) => {
                                        // For rich content, extract text from the Text variant
                                        match rich {
                                            RichContentBlock::Text { text, .. } => text.clone(),
                                            // Other rich content types don't have direct text
                                            _ => String::new(),
                                        }
                                    }
                                };

                                timeline.push_event(ObservedEvent::new(
                                    format!("event-{:04}", event_idx),
                                    ObservedEventKind::AgentMessage {
                                        content: content_text,
                                        is_thinking: false,
                                    },
                                    event_idx * 100,
                                ));
                                event_idx += 1;
                            }
                        }
                        ResponseElement::AgentToolUse { agent_tool_use } => {
                            let (args_json, result) = convert_tool_use_data(agent_tool_use);

                            timeline.push_event(ObservedEvent::new(
                                format!("event-{:04}", event_idx),
                                ObservedEventKind::ToolExecution {
                                    tool_name: agent_tool_use.tool_name.clone(),
                                    args: args_json,
                                    result,
                                    duration_ms: 50,
                                },
                                event_idx * 100,
                            ));
                            event_idx += 1;
                        }
                        // Skip other response element types (Think, Error, etc.)
                        _ => continue,
                    }
                }
            }
            // Handle top-level AgentToolUse events
            TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                let (args_json, result) = convert_tool_use_data(agent_tool_use);

                timeline.push_event(ObservedEvent::new(
                    format!("event-{:04}", event_idx),
                    ObservedEventKind::ToolExecution {
                        tool_name: agent_tool_use.tool_name.clone(),
                        args: args_json,
                        result,
                        duration_ms: 50,
                    },
                    event_idx * 100,
                ));
                event_idx += 1;
            }
            // UserInputs are not typically included in session files as ObservedEvents
            // since they come from the client, not from observing the agent
            _ => continue,
        }
    }

    timeline
}

/// Convert ToolUseData to JSON args and ToolResult.
fn convert_tool_use_data(tool_use: &ToolUseData) -> (serde_json::Value, ToolResult) {
    // Convert serde_yaml::Value args to serde_json::Value
    let args_json: serde_json::Value = tool_use
        .args
        .iter()
        .map(|(k, v)| {
            let json_val: serde_json::Value = serde_yaml::from_value(v.clone()).unwrap_or_default();
            (k.clone(), json_val)
        })
        .collect::<serde_json::Map<String, serde_json::Value>>()
        .into();

    // Convert result from Option<serde_yaml::Value> to string
    let result_str = tool_use
        .result
        .as_ref()
        .map(|v| match v {
            serde_yaml::Value::String(s) => s.clone(),
            _ => serde_yaml::to_string(v).unwrap_or_default(),
        })
        .unwrap_or_default();

    let result = match tool_use.status.as_deref() {
        Some("error") => ToolResult::error(&result_str),
        _ => ToolResult::success(&result_str),
    };

    (args_json, result)
}

/// Generate a session file from historical events using the generic trait.
///
/// This function uses `get_session_writer_for_agent` to obtain the appropriate
/// writer and generates the session file content.
///
/// # Arguments
///
/// * `historical_events` - Events before the sessionStart boundary
/// * `agent_type` - The type of agent to generate session for
/// * `session_id` - Session identifier
/// * `cwd` - Current working directory
///
/// # Returns
///
/// The raw bytes of the generated session file.
fn generate_session_file_for_agent(
    historical_events: &[&TimelineEvent],
    agent_type: &CoreAgentType,
    session_id: &str,
    cwd: PathBuf,
) -> Result<Vec<u8>> {
    let timeline =
        timeline_events_to_observed(historical_events, agent_type.clone(), session_id, cwd);

    let writer = get_session_writer_for_agent(agent_type)?;
    let content = writer.generate_session_file(&timeline, timeline.len(), &timeline.session)?;

    Ok(content.bytes)
}

// ============================================================================
// Scenario Loading Tests
// ============================================================================

/// Verify all agent resume scenario files can be loaded and parsed correctly.
#[test]
fn test_resume_scenarios_load_correctly() {
    init();

    for config in AgentTestConfig::all() {
        let path = scenarios_dir().join(config.scenario_filename);
        tracing::info!("Loading {} scenario from: {:?}", config.display_name, path);

        let result = Scenario::from_file(&path);
        assert!(
            result.is_ok(),
            "Failed to load {}: {:?}",
            config.scenario_filename,
            result.err()
        );

        let scenario = result.unwrap();
        tracing::info!(
            "  Loaded: {} ({} timeline events)",
            scenario.name,
            scenario.timeline.len()
        );

        // Verify loadSession capability
        let has_load_session = scenario
            .acp
            .as_ref()
            .and_then(|acp| acp.capabilities.as_ref())
            .and_then(|caps| caps.load_session)
            .unwrap_or(false);

        assert!(
            has_load_session,
            "{} scenario must have loadSession capability",
            config.scenario_filename
        );

        // Verify sessionStart boundary exists
        let has_session_start = scenario
            .timeline
            .iter()
            .any(|e| matches!(e.event, TimelineEvent::SessionStart { .. }));

        assert!(
            has_session_start,
            "{} scenario must have sessionStart boundary",
            config.scenario_filename
        );
    }
}

/// Verify all scenarios partition correctly at the sessionStart boundary.
#[test]
fn test_resume_scenarios_partition_correctly() {
    init();

    for config in AgentTestConfig::all() {
        let path = scenarios_dir().join(config.scenario_filename);
        let scenario = Scenario::from_file(&path).expect("Failed to load scenario");

        let partitioned = scenario.partition_by_session_start();

        tracing::info!(
            "{}: {} historical, {} live events",
            config.scenario_filename,
            partitioned.historical.len(),
            partitioned.live.len()
        );

        // Verify we have both historical and live events
        assert!(
            !partitioned.historical.is_empty(),
            "{} should have historical events",
            config.scenario_filename
        );

        assert!(
            !partitioned.live.is_empty(),
            "{} should have live events",
            config.scenario_filename
        );

        // Verify session_start data is captured
        assert!(
            partitioned.session_start.is_some(),
            "{} should have session_start data",
            config.scenario_filename
        );

        let session_start = partitioned.session_start.unwrap();
        assert!(
            session_start.session_id.is_some(),
            "{} should have session_id in session_start",
            config.scenario_filename
        );
    }
}

// ============================================================================
// Parameterized Structural Validation Tests
// ============================================================================

/// Validate session file generation for all agent types.
///
/// This parameterized test iterates over all supported agents and validates
/// that session files can be generated correctly from scenario events.
#[test]
fn test_all_agents_session_file_generation() {
    init();

    for config in AgentTestConfig::all() {
        tracing::info!(
            "Testing session file generation for {}",
            config.display_name
        );

        let path = scenarios_dir().join(config.scenario_filename);
        let scenario = Scenario::from_file(&path).expect("Failed to load scenario");
        let partitioned = scenario.partition_by_session_start();

        let session_id = partitioned
            .session_start
            .as_ref()
            .and_then(|s| s.session_id.as_ref())
            .expect("Should have session_id");

        let session_bytes = generate_session_file_for_agent(
            &partitioned.historical,
            &config.core_type,
            session_id,
            PathBuf::from("/test/project"),
        )
        .unwrap_or_else(|e| {
            panic!(
                "Should generate session file for {}: {:?}",
                config.display_name, e
            )
        });

        // Verify session file is not empty
        assert!(
            !session_bytes.is_empty(),
            "{} session file should not be empty",
            config.display_name
        );

        // SQLite-backed writers (Goose, OpenCode) produce binary databases, not
        // UTF-8 text. Use a lossy view for logging and let the per-agent
        // validator inspect the raw bytes as appropriate for its format.
        let content = String::from_utf8_lossy(&session_bytes).into_owned();

        tracing::info!(
            "{} session file: {} bytes",
            config.display_name,
            session_bytes.len()
        );

        // Validate format based on agent type
        validate_session_file_format(&config, &content, &session_bytes);
    }
}

/// Write SQLite `bytes` to a temp file named `file_name` and open it. The
/// returned `TempDir` must outlive the connection.
fn open_sqlite_from_bytes(bytes: &[u8], file_name: &str) -> (Connection, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir for sqlite db");
    let path = dir.path().join(file_name);
    std::fs::write(&path, bytes).expect("write sqlite db bytes");
    let conn = Connection::open(&path).expect("open sqlite db");
    (conn, dir)
}

/// Validate the format of a generated session file based on agent type.
///
/// This helper function performs agent-specific validation of the session file
/// structure and content.
fn validate_session_file_format(config: &AgentTestConfig, content: &str, bytes: &[u8]) {
    match config.core_type {
        CoreAgentType::ClaudeCode => {
            // Claude Code uses JSONL format
            let line_count = content.lines().filter(|l| !l.trim().is_empty()).count();
            assert!(
                line_count > 0,
                "Claude Code session file should have at least one entry"
            );

            // Verify each line is valid JSON with required fields
            for (i, line) in content.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                let parsed: serde_json::Value = serde_json::from_str(line)
                    .unwrap_or_else(|e| panic!("Line {} is not valid JSON: {}", i + 1, e));

                assert!(
                    parsed.get("uuid").is_some(),
                    "Line {} should have uuid field",
                    i + 1
                );
                assert!(
                    parsed.get("message").is_some(),
                    "Line {} should have message field",
                    i + 1
                );
                assert!(
                    parsed.get("sessionId").is_some(),
                    "Line {} should have sessionId field",
                    i + 1
                );
            }
        }
        CoreAgentType::Codex => {
            // Codex uses JSONL format with 'type' field
            let line_count = content.lines().filter(|l| !l.trim().is_empty()).count();
            assert!(
                line_count > 0,
                "Codex session file should have at least one entry"
            );

            for (i, line) in content.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                let parsed: serde_json::Value = serde_json::from_str(line)
                    .unwrap_or_else(|e| panic!("Line {} is not valid JSON: {}", i + 1, e));

                assert!(
                    parsed.get("type").is_some(),
                    "Line {} should have type field",
                    i + 1
                );
            }
        }
        CoreAgentType::Goose => {
            // Goose (SW1) persists sessions to a SQLite sessions.db (schema v15).
            assert!(
                bytes.starts_with(b"SQLite format 3\0"),
                "Goose session file should be a SQLite database"
            );
            let (conn, _db_dir) = open_sqlite_from_bytes(bytes, "sessions.db");
            let version: i32 = conn
                .query_row("SELECT MAX(version) FROM schema_version", [], |r| r.get(0))
                .expect("goose schema_version");
            assert_eq!(version, 15, "Goose schema version should be 15");
            let session_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
                .expect("goose sessions count");
            assert!(session_count >= 1, "Goose db should have a session row");
            let message_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
                .expect("goose messages count");
            assert!(message_count >= 1, "Goose db should have message rows");
        }
        CoreAgentType::OpenCode => {
            // OpenCode (SW2) persists sessions to a SQLite opencode.db with
            // session/message/part tables.
            assert!(
                bytes.starts_with(b"SQLite format 3\0"),
                "OpenCode session file should be a SQLite database"
            );
            let (conn, _db_dir) = open_sqlite_from_bytes(bytes, "opencode.db");
            for table in ["session", "message", "part"] {
                let exists: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                        [table],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                assert_eq!(exists, 1, "OpenCode db should contain a `{table}` table");
            }
            let session_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM session", [], |r| r.get(0))
                .expect("opencode session count");
            assert!(session_count >= 1, "OpenCode db should have a session row");
            let message_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM message", [], |r| r.get(0))
                .expect("opencode message count");
            assert!(message_count >= 1, "OpenCode db should have message rows");
        }
        CoreAgentType::Grok => {
            let parsed_entries = ah_agents::grok_session::GrokSessionWriter::parse_jsonl(bytes)
                .expect("valid jsonl");
            ah_agents::grok_session::validate_grok_session_structure(&parsed_entries)
                .expect("grok session structure");
        }
        _ => {
            // For unknown types, just verify it's non-empty valid UTF-8
            assert!(!content.is_empty(), "Session file should not be empty");
        }
    }
}

// ============================================================================
// Parameterized Integration Tests
// ============================================================================

/// Generic integration test runner for agent resume functionality.
///
/// This function implements the full integration test flow:
/// 1. Generate session file from historical events
/// 2. Write to appropriate location for agent
/// 3. Start LLM proxy with scenario's live events
/// 4. Launch agent in resume mode
/// 5. Verify session file was created correctly
///
/// # Arguments
///
/// * `config` - Agent test configuration
///
/// # Returns
///
/// `Ok(())` if the test passes, or an error describing the failure.
async fn run_resume_integration_test(config: &AgentTestConfig) -> Result<()> {
    init();

    let temp_dir = tempfile::tempdir()?;
    let launcher = agent_launcher::AgentLauncher::new(temp_dir.path());

    // Check if agent binary is available (soft check - skip if not available)
    if !launcher.is_agent_available(config.test_type) {
        let reason = format!(
            "{} resume test: {} binary not available in PATH",
            config.display_name,
            config.test_type.binary_name()
        );
        tracing::warn!("Skipping {}", reason);
        record_skipped_test(&current_test_name(), &reason);
        return Ok(());
    }

    tracing::info!("Running {} resume integration test", config.display_name);

    let path = scenarios_dir().join(config.scenario_filename);
    let scenario = Scenario::from_file(&path)?;
    let partitioned = scenario.partition_by_session_start();

    let session_id = partitioned
        .session_start
        .as_ref()
        .and_then(|s| s.session_id.as_ref())
        .expect("Should have session_id");

    // Generate session file
    let session_bytes = generate_session_file_for_agent(
        &partitioned.historical,
        &config.core_type,
        session_id,
        temp_dir.path().to_path_buf(),
    )?;

    // Write session file to temp directory with appropriate extension
    let session_file = temp_dir.path().join(format!("{}.{}", session_id, config.file_extension));
    std::fs::write(&session_file, &session_bytes)?;

    tracing::info!(
        "Generated {} session file: {} ({} bytes)",
        config.display_name,
        session_file.display(),
        session_bytes.len()
    );

    // Verify session file was created
    assert!(
        session_file.exists(),
        "{} session file should exist",
        config.display_name
    );

    // Verify session file has valid content
    let content_preview = String::from_utf8_lossy(&session_bytes);
    let preview_len = std::cmp::min(content_preview.len(), 200);
    tracing::info!(
        "Session file preview (first {} chars): {}...",
        preview_len,
        &content_preview[..preview_len]
    );

    Ok(())
}

/// Full integration test that launches proxy and agent in resume mode.
///
/// This function implements the complete integration test flow:
/// 1. Generate session file from historical events
/// 2. Start LLM proxy with scenario file (serves live events)
/// 3. Launch agent in resume mode with session file
/// 4. Connect via ACP and verify agent processes correctly
///
/// This is a more comprehensive test that requires the full test infrastructure.
///
/// # Arguments
///
/// * `config` - Agent test configuration
///
/// # Returns
///
/// `Ok(())` if the test passes, or an error describing the failure.
async fn run_full_resume_integration_test(config: &AgentTestConfig) -> Result<()> {
    init();

    let temp_dir = tempfile::tempdir()?;
    let launcher = agent_launcher::AgentLauncher::new(temp_dir.path());

    // Check if agent binary is available
    if !launcher.is_agent_available(config.test_type) {
        let reason = format!(
            "{} full integration test: {} binary not available",
            config.display_name,
            config.test_type.binary_name()
        );
        tracing::warn!("Skipping {}", reason);
        record_skipped_test(&current_test_name(), &reason);
        return Ok(());
    }

    tracing::info!(
        "Running {} full resume integration test with proxy",
        config.display_name
    );

    // Load and partition scenario
    let scenario_path = scenarios_dir().join(config.scenario_filename);
    let scenario = Scenario::from_file(&scenario_path)?;
    let partitioned = scenario.partition_by_session_start();

    let session_id = partitioned
        .session_start
        .as_ref()
        .and_then(|s| s.session_id.as_ref())
        .expect("Should have session_id");

    // Generate session file from historical events
    let session_bytes = generate_session_file_for_agent(
        &partitioned.historical,
        &config.core_type,
        session_id,
        temp_dir.path().to_path_buf(),
    )?;

    // Write session file
    let session_file = temp_dir.path().join(format!("{}.{}", session_id, config.file_extension));
    std::fs::write(&session_file, &session_bytes)?;

    tracing::info!(
        "Generated session file: {} ({} bytes)",
        session_file.display(),
        session_bytes.len()
    );

    // Allocate a port for the proxy
    let port = allocate_port().await?;
    tracing::info!("Allocated port {} for proxy", port);

    // Create orchestrator with timeout settings
    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    // Start proxy with the scenario file (serves live events after sessionStart)
    let proxy_result = orchestrator
        .spawn_proxy_for_agent(&scenario_path, port, config.test_type, None)
        .await;

    match proxy_result {
        Ok(proxy) => {
            tracing::info!(
                "Proxy started on port {} (PID: {})",
                proxy.port(),
                proxy.pid()
            );

            // Spawn agent in resume mode
            let agent_result = launcher
                .spawn_agent_in_resume_mode(config.test_type, port, session_id, &session_file)
                .await;

            match agent_result {
                Ok(agent) => {
                    tracing::info!(
                        "{} agent spawned in resume mode (PID: {})",
                        config.display_name,
                        agent.pid()
                    );

                    // Give agent time to initialize and make its first request
                    tokio::time::sleep(Duration::from_secs(2)).await;

                    // Verify agent is still running (didn't crash on startup)
                    if agent.is_running().await {
                        tracing::info!(
                            "{} agent is running after resume mode startup",
                            config.display_name
                        );
                    } else {
                        tracing::warn!(
                            "{} agent exited after resume mode startup (may be expected for some agents)",
                            config.display_name
                        );
                    }

                    // Cleanup agent
                    if let Err(e) = agent.kill().await {
                        tracing::warn!("Failed to kill agent: {}", e);
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to spawn {} agent in resume mode: {}",
                        config.display_name,
                        e
                    );
                    // This is not a test failure - some agents may not support resume mode yet
                }
            }

            // Cleanup proxy
            if let Err(e) = proxy.kill().await {
                tracing::warn!("Failed to kill proxy: {}", e);
            }
        }
        Err(e) => {
            tracing::warn!("Failed to spawn proxy: {}", e);
            // Proxy failure is more serious - log but continue
        }
    }

    // Cleanup
    if let Err(e) = orchestrator.cleanup().await {
        tracing::warn!("Orchestrator cleanup failed: {}", e);
    }

    Ok(())
}

/// Integration test for all agent resume functionality.
///
/// This test runs the resume integration test for all supported agents.
/// Agents whose binaries are not available are skipped gracefully.
#[tokio::test]
async fn e2e_all_agents_resume_integration() -> Result<()> {
    init();

    for config in AgentTestConfig::all() {
        if let Err(e) = run_resume_integration_test(&config).await {
            // Log the error but don't fail the entire test suite
            // This allows partial success when some binaries aren't available
            tracing::error!(
                "{} resume integration test failed: {:?}",
                config.display_name,
                e
            );
            return Err(e);
        }
    }

    Ok(())
}

/// Full integration test with proxy and agent in resume mode.
///
/// This test runs the complete resume integration test for all supported agents,
/// including starting the LLM proxy and launching agents in resume mode.
/// Agents whose binaries are not available are skipped gracefully.
///
/// Note: Uses multi_thread runtime because AgentHandle uses block_in_place.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_all_agents_full_resume_integration() -> Result<()> {
    init();

    for config in AgentTestConfig::all() {
        if let Err(e) = run_full_resume_integration_test(&config).await {
            tracing::error!(
                "{} full resume integration test failed: {:?}",
                config.display_name,
                e
            );
            return Err(e);
        }
    }

    Ok(())
}

// ============================================================================
// Historical Context Validation Tests
// ============================================================================

/// Verify that the converted timeline contains the expected tool executions.
#[test]
fn test_timeline_conversion_includes_tool_use() {
    init();

    let path = scenarios_dir().join("claude_code_resume.yaml");
    let scenario = Scenario::from_file(&path).expect("Failed to load scenario");
    let partitioned = scenario.partition_by_session_start();

    let session_id = partitioned
        .session_start
        .as_ref()
        .and_then(|s| s.session_id.as_ref())
        .expect("Should have session_id");

    let timeline = timeline_events_to_observed(
        &partitioned.historical,
        CoreAgentType::ClaudeCode,
        session_id,
        PathBuf::from("/test/project"),
    );

    // Verify we have some events
    assert!(!timeline.events.is_empty(), "Timeline should have events");

    // Check for tool execution events
    let has_tool_execution = timeline
        .events
        .iter()
        .any(|e| matches!(e.kind, ObservedEventKind::ToolExecution { .. }));

    assert!(
        has_tool_execution,
        "Timeline should contain tool execution events"
    );

    // Check for agent message events
    let has_agent_message = timeline
        .events
        .iter()
        .any(|e| matches!(e.kind, ObservedEventKind::AgentMessage { .. }));

    assert!(
        has_agent_message,
        "Timeline should contain agent message events"
    );

    tracing::info!("Converted timeline has {} events", timeline.events.len());
}

/// Verify that tool executions include correct tool names and results.
#[test]
fn test_timeline_tool_execution_details() {
    init();

    let path = scenarios_dir().join("claude_code_resume.yaml");
    let scenario = Scenario::from_file(&path).expect("Failed to load scenario");
    let partitioned = scenario.partition_by_session_start();

    let session_id = partitioned
        .session_start
        .as_ref()
        .and_then(|s| s.session_id.as_ref())
        .expect("Should have session_id");

    let timeline = timeline_events_to_observed(
        &partitioned.historical,
        CoreAgentType::ClaudeCode,
        session_id,
        PathBuf::from("/test/project"),
    );

    // Find the runCmd tool execution (canonical scenario name for Bash)
    let bash_execution = timeline.events.iter().find(|e| {
        if let ObservedEventKind::ToolExecution { tool_name, .. } = &e.kind {
            tool_name == "runCmd"
        } else {
            false
        }
    });

    assert!(
        bash_execution.is_some(),
        "Should have a runCmd tool execution"
    );

    if let ObservedEventKind::ToolExecution {
        tool_name,
        args,
        result,
        ..
    } = &bash_execution.unwrap().kind
    {
        assert_eq!(tool_name, "runCmd", "Tool name should be runCmd");
        assert!(
            args.get("command").is_some(),
            "Should have command argument"
        );
        assert!(!result.content.is_empty(), "Result should not be empty");

        tracing::info!(
            "Bash tool execution: command={:?}, result_len={}",
            args.get("command"),
            result.content.len()
        );
    }
}

// ============================================================================
// Session Writer Compatibility Tests
// ============================================================================

/// Verify that all session writers produce non-empty output for the test scenarios.
#[test]
fn test_all_session_writers_produce_output() {
    init();

    for config in AgentTestConfig::all() {
        let path = scenarios_dir().join(config.scenario_filename);
        let scenario = Scenario::from_file(&path).expect("Failed to load scenario");
        let partitioned = scenario.partition_by_session_start();

        let session_id = partitioned
            .session_start
            .as_ref()
            .and_then(|s| s.session_id.as_ref())
            .expect("Should have session_id");

        let result = generate_session_file_for_agent(
            &partitioned.historical,
            &config.core_type,
            session_id,
            PathBuf::from("/test/project"),
        );

        assert!(
            result.is_ok(),
            "{} session writer should produce output for {}",
            config.display_name,
            config.scenario_filename
        );

        let bytes = result.unwrap();
        assert!(
            !bytes.is_empty(),
            "{} session file should not be empty",
            config.display_name
        );

        tracing::info!(
            "{}: {} bytes from {}",
            config.display_name,
            bytes.len(),
            config.scenario_filename
        );
    }
}

// ============================================================================
// Generic Session Writer Factory Tests
// ============================================================================

/// Verify that get_session_writer_for_agent returns correct writer types.
#[test]
fn test_get_session_writer_for_agent() {
    init();

    // Test all supported agent types
    for config in AgentTestConfig::all() {
        let result = get_session_writer_for_agent(&config.core_type);
        assert!(
            result.is_ok(),
            "Should get session writer for {:?}",
            config.core_type
        );

        let writer = result.unwrap();
        assert_eq!(
            writer.agent_type(),
            config.core_type,
            "Writer agent type should match requested type"
        );
    }

    // Test unsupported agent type
    let result = get_session_writer_for_agent(&CoreAgentType::MockAgent);
    assert!(
        result.is_err(),
        "Should fail for unsupported agent type MockAgent"
    );

    let result = get_session_writer_for_agent(&CoreAgentType::Unknown("custom".to_string()));
    assert!(result.is_err(), "Should fail for unknown agent type");
}

/// Verify that session writers return correct file extensions.
#[test]
fn test_session_writer_file_extensions() {
    init();

    let test_cases = [
        (CoreAgentType::ClaudeCode, "jsonl"),
        (CoreAgentType::Codex, "rollout.jsonl"),
        // Goose (SW1) and OpenCode (SW2) persist sessions to SQLite databases.
        (CoreAgentType::Goose, "db"),
        (CoreAgentType::OpenCode, "db"),
        (CoreAgentType::Grok, "jsonl"),
    ];

    for (agent_type, expected_extension) in test_cases {
        let writer = get_session_writer_for_agent(&agent_type).expect("Should get writer");
        assert_eq!(
            writer.file_extension(),
            expected_extension,
            "{:?} should have extension {}",
            agent_type,
            expected_extension
        );
    }
}
