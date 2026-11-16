// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test harness for running ACP integration tests using scenario files.
//!
//! This crate implements a test ACP client that:
//! 1. Loads scenarios via `ScenarioLoader` from `ah-scenario-format`
//! 2. Spawns an ACP agent (like OpenCode) and connects via stdio
//! 3. Maps scenario events to expected ACP protocol messages
//! 4. Validates that the agent behaves according to the scenario
//!
//! # Architecture
//!
//! The test harness acts as an ACP client, implementing the `agent_client_protocol::Client`
//! trait to handle file system operations, terminal management, and permission requests from
//! the agent. It uses `ScenarioAcpMatcher` to validate that received ACP events match the
//! expected events defined in the scenario timeline.
//!
//! ## Key Components
//!
//! - `TestAcpClient`: Implements the ACP Client trait for testing
//! - `ScenarioAcpMatcher`: Maps scenario events to expected ACP messages
//! - Terminal/filesystem handlers: Execute operations requested by the agent
//!
//! ## Testing Flow
//!
//! 1. Load scenario file with `ScenarioLoader`
//! 2. Create `TestAcpClient` with the scenario
//! 3. Spawn ACP agent process (e.g., `opencode-local`)
//! 4. Connect via stdio using `ClientSideConnection`
//! 5. Send prompts and validate responses match scenario expectations
//! 6. Clean up agent process and temporary files
//!
//! ## Live E2E Testing (M21)
//!
//! The test orchestrator provides infrastructure for spawning real agents and the
//! LLM API Proxy together for end-to-end testing:
//!
//! - `orchestrator`: Manages proxy and agent process lifecycles
//! - `proxy_handle`: Process handle for the LLM API Proxy test server
//! - `agent_handle`: Process handle for OpenCode agent with ACP support
//! - `config_gen`: Generates OpenCode configuration pointing to the test proxy
//!
//! ## Access-Point Direct Mode Testing (M31)
//!
//! The test harness provides infrastructure for testing access-point in direct mode:
//!
//! - `access_point_handle`: Process handle for managing `ah agent access-point` lifecycle
//! - Direct UDS socket connection without `ah acp` daemon auto-spawning
//! - Predictable process management for E2E testing
//!
//! ## ACP Client Testing (M32)
//!
//! The test harness provides infrastructure for testing `ah acp` client behavior:
//!
//! - `acp_client_handle`: Process handle for managing `ah acp` client lifecycle
//! - Tests client behavior when connecting to managed daemons
//! - Uses `--daemonize never` to prevent automatic daemon spawning

pub mod access_point_handle;
pub mod acp_client_handle;
pub mod acp_harness;
pub mod agent_compaction_harness;
pub mod agent_fork_harness;
pub mod agent_handle;
pub mod agent_launcher;
pub mod agent_types;
pub mod assertions;
pub mod assertions_matrix;
/// Milestones S1 and S4: the measured Claude Code safety-prompt catalogue,
/// and the deny-form and allow-form each of its rows takes in S4's layered
/// scenario test. Shared so a row cannot be changed for one test and not the
/// other.
pub mod claude_safety_catalogue;
pub mod client;
pub mod config_gen;
/// Agent Session Supervision M2: the Cursor native-id resume arm of the
/// native resume history matrix.
pub mod cursor_native_id;
pub mod filesystem;
pub mod fs_verification;
pub mod full_stack_orchestrator;
pub mod harness_matrix;
pub mod install_version;
pub mod local_task_harness;
pub mod matcher;
pub mod matrix_runner;
pub mod mock_multiplexer;
pub mod native_tui_harness;
pub mod orchestrator;
pub mod prerequisites;
pub mod proxy_handle;
pub mod recorder_handle;
pub mod rest_multi_participant_harness;
pub mod rest_task_harness;
pub mod resume_cells;
pub mod sandbox_verification;
pub mod sandboxed_matrix_runner;
#[cfg(unix)]
pub mod scheduler_harness;
pub mod session_seeding;
pub mod terminal;
mod test_credentials;
#[doc(hidden)]
pub mod test_daemon;
pub mod test_event_matcher;
pub mod test_filesystem_detection;
pub mod test_harness;
pub mod test_template;
pub mod timing_analyzer;
pub mod version_matrix;
pub mod workspace_binaries;

use std::path::{Path, PathBuf};
use tracing::{debug, info};

// Re-export SpawnMode from rest_task_harness for convenient access
pub use rest_task_harness::{RestTaskHarness, RestTaskHarnessBuilder, SpawnMode};

/// Test harness error types
#[derive(Debug, thiserror::Error)]
pub enum TestError {
    #[error("Scenario loading failed: {0}")]
    ScenarioLoad(String),

    #[error("ACP protocol error: {0}")]
    Protocol(String),

    #[error("Event mismatch: expected {expected}, got {actual}")]
    EventMismatch { expected: String, actual: String },

    #[error("Timeout waiting for event: {0}")]
    Timeout(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

/// Configuration for running an ACP test scenario
#[derive(Debug, Clone)]
pub struct TestConfig {
    /// Path to the scenario file
    pub scenario_path: PathBuf,

    /// Command to launch the ACP agent (e.g., "opencode-local")
    pub agent_command: String,

    /// Arguments to pass to the agent
    pub agent_args: Vec<String>,

    /// Working directory for the test session
    pub working_directory: PathBuf,

    /// Timeout for operations in seconds
    pub timeout_secs: u64,

    /// Whether to enable verbose logging
    pub verbose: bool,
}

impl Default for TestConfig {
    fn default() -> Self {
        Self {
            scenario_path: PathBuf::new(),
            agent_command: "opencode-local".to_string(),
            agent_args: vec![],
            working_directory: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            timeout_secs: 30,
            verbose: false,
        }
    }
}

impl TestConfig {
    /// Create a new test configuration
    pub fn new(scenario_path: impl AsRef<Path>) -> Self {
        Self {
            scenario_path: scenario_path.as_ref().to_path_buf(),
            ..Default::default()
        }
    }

    /// Set the agent command
    pub fn with_agent_command(mut self, command: impl Into<String>) -> Self {
        self.agent_command = command.into();
        self
    }

    /// Add an argument for the agent
    pub fn with_agent_arg(mut self, arg: impl Into<String>) -> Self {
        self.agent_args.push(arg.into());
        self
    }

    /// Set the working directory
    pub fn with_working_directory(mut self, dir: impl AsRef<Path>) -> Self {
        self.working_directory = dir.as_ref().to_path_buf();
        self
    }

    /// Set the timeout in seconds
    pub fn with_timeout(mut self, secs: u64) -> Self {
        self.timeout_secs = secs;
        self
    }

    /// Enable verbose logging
    pub fn verbose(mut self) -> Self {
        self.verbose = true;
        self
    }
}

/// Create a temporary directory suitable for holding Unix domain sockets.
///
/// On macOS the default `$TMPDIR` lives under `/var/folders/…/T/` which is
/// long enough that socket paths easily exceed the `sun_path` limit (104 bytes).
/// This helper uses `/tmp` as the base on macOS so that socket filenames stay
/// short. On Linux `TempDir::new()` is fine because `sun_path` is 108 bytes
/// and the default temp dir (`/tmp`) is already short.
pub fn short_tmpdir() -> std::io::Result<tempfile::TempDir> {
    #[cfg(target_os = "macos")]
    {
        // Use /tmp explicitly. We go through tempfile::Builder to create a
        // short prefix ("ah") to keep the overall path well under the
        // sun_path limit of 104 bytes.
        tempfile::Builder::new().prefix("ah").tempdir_in("/tmp")
    }
    #[cfg(not(target_os = "macos"))]
    {
        tempfile::TempDir::new()
    }
}

/// Generate a short unique suffix for socket filenames.
///
/// Full UUIDs are 36 characters which, combined with macOS temporary directory
/// paths under `/var/folders/…/T/`, can exceed the Unix domain socket path
/// limit (`sun_path` is 104 bytes on macOS). This helper returns an 8-character
/// hex string derived from a UUID, which is sufficient for test uniqueness.
pub fn short_socket_id() -> String {
    let uuid = uuid::Uuid::new_v4();
    // Use the first 8 hex characters of the UUID simple format
    uuid.as_simple().to_string()[..8].to_string()
}

/// Test execution context that tracks state across the test
pub struct TestContext {
    /// The loaded scenario
    pub scenario: ah_scenario_format::Scenario,

    /// Test configuration
    pub config: TestConfig,

    /// Current position in the scenario timeline
    pub timeline_position: usize,

    /// Accumulated test results and diagnostics
    pub diagnostics: Vec<String>,

    /// Terminal manager for handling terminal operations
    pub terminal_manager: terminal::TerminalManager,

    /// Filesystem manager for handling file read/write operations
    pub filesystem_manager: filesystem::FilesystemManager,

    /// Files that have been read/written during the test
    pub file_operations: Vec<FileOperation>,

    /// Permission requests received from the agent during the test
    pub permission_requests: Vec<PermissionRequest>,

    /// Agent-Question-Automation M10: genuine `request_user_input` questions
    /// recognized as inbound ACP tool calls, parked + released through the park
    /// seam, with the tool RESULT the answer produced. Populated by
    /// `TestAcpClient::session_notification` when a park-and-hold delegate is
    /// installed.
    pub request_user_input_answers: Vec<RequestUserInputAnswer>,

    /// Mode changes tracked during the test (both client-initiated and session updates)
    pub mode_changes: Vec<ModeChange>,

    /// Thought chunks received from the agent during the test
    /// These represent the agent's internal reasoning process streamed via AgentThoughtChunk
    pub thought_chunks: Vec<ThoughtChunk>,

    /// Agent message chunks received from the agent during the test
    /// These represent the agent's assistant response being streamed via AgentMessageChunk
    pub agent_message_chunks: Vec<AgentMessageChunk>,

    /// User message chunks received from the agent during the test
    /// These represent user input being echoed back via UserMessageChunk
    pub user_message_chunks: Vec<UserMessageChunk>,

    /// Tool call updates received from the agent during the test
    /// These track the lifecycle of tool executions (status transitions, content updates)
    pub tool_call_updates: Vec<ToolCallUpdateRecord>,

    /// Available commands updates received from the agent during the test
    /// These track when the agent reports its available slash commands
    pub available_commands_updates: Vec<AvailableCommandsUpdateRecord>,

    /// Agent-Question-Automation **M8**: an optional delegate that PARKS a
    /// blocking permission request (instead of answering it synchronously in the
    /// handler) and holds the ACP `request_permission` RPC until an answer is
    /// delivered through the production `Session::deliver` → `answer_question`
    /// bridge. When present, `TestAcpClient::request_permission` hands the
    /// request to this delegate and returns whatever outcome the delivered answer
    /// resolves it to. This is what lets the M8 E2E prove the connected pipe:
    /// the real agent parks, the Manager's / human's answer flows through
    /// `Session::deliver`, and the SAME real agent is released.
    pub blocking_question_delegate: Option<std::sync::Arc<dyn BlockingQuestionDelegate>>,
}

/// The M8 park-and-hold delegate for a blocking `request_permission` (see
/// [`TestContext::blocking_question_delegate`]).
///
/// The delegate parks the session on the blocking question (recording the
/// `request_id` and the concrete ACP options the real agent presented) and
/// *awaits* the answer that a `Session::deliver` (Manager or human) will
/// resolve through the production `answer_question` sink. It returns the final
/// `RequestPermissionOutcome` — the selection that releases the real agent.
// `?Send`: the delegate is invoked from `TestAcpClient::request_permission`,
// which runs inside the ACP client's `LocalSet` (the `acp::Client` trait is
// itself `?Send`), and it awaits the production `RestAcpClient::request_permission`
// future which is `?Send`. The trait object is still `Send + Sync` so it can be
// stored in the shared `TestContext`.
#[async_trait::async_trait(?Send)]
pub trait BlockingQuestionDelegate: Send + Sync {
    /// Park the permission request and hold until an answer is delivered,
    /// returning the resolved outcome that releases the real agent.
    async fn park_and_await(
        &self,
        session_id: &str,
        tool_call_id: &str,
        options: Vec<agent_client_protocol::PermissionOption>,
    ) -> anyhow::Result<agent_client_protocol::RequestPermissionOutcome>;

    /// Agent-Question-Automation **M10**: park a GENUINE agent-initiated
    /// `request_user_input` question (recognized from an inbound ACP tool call,
    /// NOT a `request_permission`) into the SAME park seam, and hold until an
    /// answer is delivered through `Session::deliver` → `answer_question`.
    /// Returns the tool RESULT the agent expects (the `RequestUserInputResponse`
    /// shape, keyed by question id).
    ///
    /// Defaulted so existing delegates that only cover the approval gate need not
    /// change; a genuine-question delegate overrides it.
    async fn park_question_and_await(
        &self,
        _session_id: &str,
        _tool_call_id: &str,
        _raw_input: &serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        anyhow::bail!("this delegate does not support genuine request_user_input questions")
    }
}

impl std::fmt::Debug for TestContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestContext")
            .field("scenario", &self.scenario.name)
            .field("config", &self.config)
            .field("timeline_position", &self.timeline_position)
            .field("diagnostics", &self.diagnostics)
            .field("file_operations", &self.file_operations)
            .finish_non_exhaustive()
    }
}

/// Record of a file operation for diagnostics
#[derive(Debug, Clone)]
pub struct FileOperation {
    /// Type of operation (read, write)
    pub operation: String,

    /// File path
    pub path: PathBuf,

    /// Timestamp
    pub timestamp: std::time::Instant,
}

/// Record of a permission request for validation
#[derive(Debug, Clone)]
pub struct PermissionRequest {
    /// Session ID
    pub session_id: String,

    /// Tool call ID
    pub tool_call_id: String,

    /// Tool call title
    pub title: String,

    /// Number of options presented
    pub num_options: usize,

    /// The outcome returned to the agent
    pub outcome: PermissionOutcome,

    /// Timestamp
    pub timestamp: std::time::Instant,
}

/// Outcome of a permission request
#[derive(Debug, Clone)]
pub enum PermissionOutcome {
    /// User selected an option
    Selected { option_id: String },
    /// User cancelled the request
    Cancelled,
}

/// Agent-Question-Automation M10: a genuine `request_user_input` question that
/// was recognized as an inbound ACP tool call, parked through the seam, and
/// released with an answer that was mapped back to the agent's tool RESULT.
#[derive(Debug, Clone)]
pub struct RequestUserInputAnswer {
    /// Session id the question was parked under.
    pub session_id: String,
    /// The ACP tool-call id of the `request_user_input` call.
    pub tool_call_id: String,
    /// The tool RESULT JSON returned to the agent (the
    /// `RequestUserInputResponse` shape, keyed by question id).
    pub tool_result: serde_json::Value,
    /// Timestamp.
    pub timestamp: std::time::Instant,
}

/// Record of a mode change for validation
#[derive(Debug, Clone)]
pub struct ModeChange {
    /// Session ID
    pub session_id: String,

    /// Mode ID that was set
    pub mode_id: String,

    /// Whether this was from a client request or session update
    pub source: ModeChangeSource,

    /// Timestamp
    pub timestamp: std::time::Instant,
}

/// Source of a mode change event
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModeChangeSource {
    /// Client called set_session_mode
    ClientRequest,
    /// Agent sent CurrentModeUpdate notification
    SessionUpdate,
}

/// Record of a thought chunk for validation
///
/// Thinking blocks are streamed via SessionUpdate::AgentThoughtChunk
/// and represent the agent's internal reasoning process before generating
/// the final assistant response.
#[derive(Debug, Clone)]
pub struct ThoughtChunk {
    /// Session ID
    pub session_id: String,

    /// The content of the thought chunk
    pub content: String,

    /// Timestamp when the chunk was received
    pub timestamp: std::time::Instant,
}

/// Record of an agent message chunk for validation
///
/// Agent message chunks are streamed via SessionUpdate::AgentMessageChunk
/// and represent the agent's assistant response being sent to the client.
/// These chunks are accumulated to form the complete assistant message.
#[derive(Debug, Clone)]
pub struct AgentMessageChunk {
    /// Session ID
    pub session_id: String,

    /// The content of the agent message chunk
    pub content: String,

    /// Timestamp when the chunk was received
    pub timestamp: std::time::Instant,
}

/// Record of a user message chunk for validation
///
/// User message chunks are streamed via SessionUpdate::UserMessageChunk
/// and represent the user's input being echoed back to the client.
/// This is particularly useful for multi-turn conversations where the
/// client needs to track what the user actually said.
#[derive(Debug, Clone)]
pub struct UserMessageChunk {
    /// Session ID
    pub session_id: String,

    /// The content of the user message chunk
    pub content: String,

    /// Timestamp when the chunk was received
    pub timestamp: std::time::Instant,
}

/// Record of a tool call update for validation
///
/// Tool call updates track the lifecycle of tool executions via
/// SessionUpdate::ToolCallUpdate. These updates show status transitions
/// (Pending → InProgress → Completed/Failed) and intermediate content.
#[derive(Debug, Clone)]
pub struct ToolCallUpdateRecord {
    /// Session ID
    pub session_id: String,

    /// Tool call ID being updated
    pub tool_call_id: String,

    /// Updated status (if provided)
    pub status: Option<agent_client_protocol_schema::ToolCallStatus>,

    /// Updated title (if provided)
    pub title: Option<String>,

    /// Updated kind (if provided)
    pub kind: Option<agent_client_protocol_schema::ToolKind>,

    /// Whether content was provided in this update
    pub has_content: bool,

    /// Whether locations were provided in this update
    pub has_locations: bool,

    /// Whether raw_input was provided in this update
    pub has_raw_input: bool,

    /// Whether raw_output was provided in this update
    pub has_raw_output: bool,

    /// Raw input payload, retained for validating agent-specific execution evidence
    pub raw_input: Option<serde_json::Value>,

    /// Raw output payload, retained for validating agent-specific execution evidence
    pub raw_output: Option<serde_json::Value>,

    /// Text extracted from tool-call content, if any
    pub content_text: Option<String>,

    /// Timestamp when the update was received
    pub timestamp: std::time::Instant,
}

/// Record of an available commands update for validation
///
/// Available commands updates are sent by the agent via
/// SessionUpdate::AvailableCommandsUpdate to inform the client
/// about slash commands that can be executed.
#[derive(Debug, Clone)]
pub struct AvailableCommandsUpdateRecord {
    /// Session ID
    pub session_id: String,

    /// List of available command names
    pub commands: Vec<String>,

    /// Timestamp when the update was received
    pub timestamp: std::time::Instant,
}

impl TestContext {
    /// Create a new test context from a scenario and config
    pub fn new(scenario: ah_scenario_format::Scenario, config: TestConfig) -> Self {
        // Initialize filesystem manager and register expected files from scenario
        let mut filesystem_manager = filesystem::FilesystemManager::new(&config.working_directory);
        if let Some(files) = scenario.repo.as_ref().and_then(|repo| repo.files.as_deref()) {
            filesystem_manager.register_repo_files(files);
        }
        let plain_events: Vec<ah_scenario_format::TimelineEvent> =
            scenario.timeline.iter().map(|t| t.event.clone()).collect();
        filesystem_manager.register_expected_files(&plain_events);

        let mut terminal_manager = terminal::TerminalManager::new();
        register_terminal_execution_data(&mut terminal_manager, &plain_events);

        Self {
            scenario,
            config,
            timeline_position: 0,
            diagnostics: Vec::new(),
            terminal_manager,
            filesystem_manager,
            file_operations: Vec::new(),
            permission_requests: Vec::new(),
            request_user_input_answers: Vec::new(),
            mode_changes: Vec::new(),
            thought_chunks: Vec::new(),
            agent_message_chunks: Vec::new(),
            user_message_chunks: Vec::new(),
            tool_call_updates: Vec::new(),
            available_commands_updates: Vec::new(),
            blocking_question_delegate: None,
        }
    }

    /// Create a new test context and write scenario file-read fixtures into the workspace.
    ///
    /// ACP clients may either satisfy file reads through this test client or by
    /// executing their own real filesystem tools. Materializing `agentFileReads`
    /// fixtures during setup keeps both paths consistent.
    pub async fn new_with_materialized_files(
        scenario: ah_scenario_format::Scenario,
        config: TestConfig,
    ) -> anyhow::Result<Self> {
        let context = Self::new(scenario, config);
        context.materialize_expected_files().await?;
        Ok(context)
    }

    /// Write registered expected file-read fixtures into the configured workspace.
    pub async fn materialize_expected_files(&self) -> anyhow::Result<()> {
        self.filesystem_manager.materialize_expected_files().await
    }

    /// Add a diagnostic message
    pub fn add_diagnostic(&mut self, message: impl Into<String>) {
        let msg = message.into();
        if self.config.verbose {
            info!("DIAGNOSTIC: {}", msg);
        }
        self.diagnostics.push(msg);
    }

    /// Record a file operation
    pub fn record_file_operation(&mut self, operation: impl Into<String>, path: impl AsRef<Path>) {
        self.file_operations.push(FileOperation {
            operation: operation.into(),
            path: path.as_ref().to_path_buf(),
            timestamp: std::time::Instant::now(),
        });
    }

    /// Get the current timeline event
    pub fn current_event(&self) -> Option<&ah_scenario_format::TimelineEvent> {
        self.scenario.timeline.get(self.timeline_position).map(|t| &t.event)
    }

    /// Advance to the next timeline event
    pub fn advance(&mut self) {
        self.timeline_position += 1;
        debug!("Advanced to timeline position {}", self.timeline_position);
    }

    /// Check if we've reached the end of the timeline
    pub fn is_complete(&self) -> bool {
        self.timeline_position >= self.scenario.timeline.len()
    }

    /// Get all tool call updates for a specific tool call ID
    pub fn tool_call_updates_for(&self, tool_call_id: &str) -> Vec<&ToolCallUpdateRecord> {
        self.tool_call_updates
            .iter()
            .filter(|u| u.tool_call_id == tool_call_id)
            .collect()
    }

    /// Get all tool call updates with a specific status
    pub fn tool_call_updates_with_status(
        &self,
        status: agent_client_protocol_schema::ToolCallStatus,
    ) -> Vec<&ToolCallUpdateRecord> {
        self.tool_call_updates.iter().filter(|u| u.status == Some(status)).collect()
    }

    /// Get all unique tool call IDs that have been updated
    pub fn tool_call_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> =
            self.tool_call_updates.iter().map(|u| u.tool_call_id.clone()).collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// Get all available commands updates for a specific session
    pub fn available_commands_for_session(
        &self,
        session_id: &str,
    ) -> Vec<&AvailableCommandsUpdateRecord> {
        self.available_commands_updates
            .iter()
            .filter(|u| u.session_id == session_id)
            .collect()
    }

    /// Get all unique command names reported across all sessions
    pub fn all_available_commands(&self) -> Vec<String> {
        let mut commands: Vec<String> = self
            .available_commands_updates
            .iter()
            .flat_map(|u| u.commands.iter().cloned())
            .collect();
        commands.sort();
        commands.dedup();
        commands
    }
}

fn register_terminal_execution_data(
    terminal_manager: &mut terminal::TerminalManager,
    events: &[ah_scenario_format::TimelineEvent],
) {
    for event in events {
        match event {
            ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                if let (Some(tool_call_id), Some(tool_execution)) = (
                    agent_tool_use.tool_call_id.as_ref(),
                    agent_tool_use.tool_execution.as_ref(),
                ) {
                    terminal_manager
                        .register_execution_data(tool_call_id.clone(), tool_execution.clone());
                }
            }
            ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } => {
                for element in llm_response {
                    let ah_scenario_format::ResponseElement::AgentToolUse { agent_tool_use } =
                        element
                    else {
                        continue;
                    };
                    if let (Some(tool_call_id), Some(tool_execution)) = (
                        agent_tool_use.tool_call_id.as_ref(),
                        agent_tool_use.tool_execution.as_ref(),
                    ) {
                        terminal_manager
                            .register_execution_data(tool_call_id.clone(), tool_execution.clone());
                    }
                }
            }
            _ => {}
        }
    }
}

/// Initialize tracing for tests
pub fn init_test_tracing() {
    use tracing_subscriber::{EnvFilter, FmtSubscriber};

    let subscriber = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("debug")),
        )
        .with_test_writer()
        .finish();

    let _ = tracing::subscriber::set_global_default(subscriber);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests TestConfig builder sets command, args, timeout, and verbose.
    #[test]
    fn test_config_builder() {
        let config = TestConfig::new("test.yaml")
            .with_agent_command("test-agent")
            .with_agent_arg("--verbose")
            .with_timeout(60)
            .verbose();

        assert_eq!(config.agent_command, "test-agent");
        assert_eq!(config.agent_args, vec!["--verbose"]);
        assert_eq!(config.timeout_secs, 60);
        assert!(config.verbose);
    }

    /// Tests TestContext tracks available commands updates across sessions.
    #[test]
    fn test_available_commands_tracking() {
        // Create a minimal test context
        let scenario = ah_scenario_format::Scenario {
            name: "test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            participants: vec![],
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            timeline: vec![],
            expect: None,
            fleet: None,
        };
        let config = TestConfig::new("test.yaml");
        let mut ctx = TestContext::new(scenario, config);

        // Add some available commands updates
        ctx.available_commands_updates.push(AvailableCommandsUpdateRecord {
            session_id: "session1".to_string(),
            commands: vec!["help".to_string(), "run".to_string()],
            timestamp: std::time::Instant::now(),
        });

        ctx.available_commands_updates.push(AvailableCommandsUpdateRecord {
            session_id: "session1".to_string(),
            commands: vec!["help".to_string(), "test".to_string()],
            timestamp: std::time::Instant::now(),
        });

        ctx.available_commands_updates.push(AvailableCommandsUpdateRecord {
            session_id: "session2".to_string(),
            commands: vec!["deploy".to_string()],
            timestamp: std::time::Instant::now(),
        });

        // Test session filtering
        let session1_updates = ctx.available_commands_for_session("session1");
        assert_eq!(session1_updates.len(), 2);

        let session2_updates = ctx.available_commands_for_session("session2");
        assert_eq!(session2_updates.len(), 1);

        // Test all_available_commands (should deduplicate)
        let all_commands = ctx.all_available_commands();
        assert_eq!(all_commands, vec!["deploy", "help", "run", "test"]);
    }
}
