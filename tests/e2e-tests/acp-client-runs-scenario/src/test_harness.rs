// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test harness trait abstraction for unified multi-channel testing.
//!
//! This module defines the core TestHarness trait that enables running the same scenarios
//! through multiple delivery mechanisms: ACP Client, LocalTaskManager, and RestTaskManager.
//! The trait provides a unified interface for sending prompts, handling tool results, and
//! collecting events, abstracting away the underlying communication protocol.
//!
//! # Architecture
//!
//! The TestHarness trait serves as a unified interface that can be implemented by:
//! - **AcpClientHarness**: Direct ACP JSON-RPC communication over stdio (M1)
//! - **LocalTaskHarness**: Events via recording socket + Unix domain socket (M2)
//! - **RestTaskHarness**: Events via REST API + SSE streams (M3)
//!
//! # Event Abstraction
//!
//! The TestEvent enum provides a protocol-agnostic representation of events that can
//! be mapped from both ACP protocol messages and TaskManager events. This enables:
//! - Event parity verification across different channels
//! - Unified assertions in test scenarios
//! - Protocol-independent test logic
//!
//! # Configuration
//!
//! The HarnessConfig struct provides common configuration parameters that all harness
//! implementations need, such as scenario path, timeout, and working directory.
//!
//! # Example Usage
//!
//! ```no_run
//! use acp_client_runs_scenario::test_harness::{TestHarness, HarnessConfig, TestEvent};
//! use std::time::Duration;
//! use std::path::PathBuf;
//!
//! # async fn example() -> anyhow::Result<()> {
//! // Configure the harness
//! let config = HarnessConfig {
//!     scenario_path: PathBuf::from("tests/scenarios/e2e/simple_text.yaml"),
//!     timeout: Duration::from_secs(30),
//!     working_dir: PathBuf::from("/tmp/test"),
//! };
//!
//! // Create a harness implementation (e.g., AcpClientHarness)
//! // let mut harness = AcpClientHarness::new(config).await?;
//!
//! // Send a prompt and collect events
//! // let events = harness.send_prompt("Say hello").await?;
//!
//! // Validate events
//! // for event in events {
//! //     match event {
//! //         TestEvent::Text { content, .. } => println!("Got text: {}", content),
//! //         TestEvent::ToolUse { name, .. } => println!("Tool used: {}", name),
//! //         _ => {}
//! //     }
//! // }
//!
//! // Cleanup
//! // harness.cleanup().await?;
//! # Ok(())
//! # }
//! ```

use agent_client_protocol::StopReason;
use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// Core trait for test harness implementations.
///
/// This trait defines the interface that all harness implementations must provide,
/// enabling test scenarios to run through different delivery mechanisms (ACP Client,
/// LocalTaskManager, RestTaskManager) with a unified interface.
///
/// # Lifecycle
///
/// 1. Create harness with configuration
/// 2. Send prompts via `send_prompt()` to initiate agent interactions
/// 3. Inject tool results via `inject_tool_result()` if tools are called
/// 4. Check final state via `last_stop_reason()`
/// 5. Cleanup resources via `cleanup()`
///
/// # Event Collection
///
/// All events generated during the harness lifetime are collected and returned as
/// `TestEvent` instances. Events are timestamped and ordered for comparison across
/// different harness implementations.
///
/// # Thread Safety
///
/// The TestHarness trait uses `?Send` to accommodate implementations that require
/// single-threaded execution (like ACP clients that use LocalSet). Harness implementations
/// should document their thread-safety guarantees.
#[async_trait(?Send)]
pub trait TestHarness: Send + Sync {
    /// Send a prompt to the agent and collect all resulting events.
    ///
    /// This method initiates an agent interaction by sending a user prompt and
    /// collects all events that occur as a result (text responses, tool calls,
    /// thinking blocks, status changes, etc.).
    ///
    /// # Arguments
    ///
    /// * `prompt` - The user prompt text to send to the agent
    ///
    /// # Returns
    ///
    /// A vector of `TestEvent` instances representing all events that occurred
    /// during the interaction, in chronological order.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The prompt cannot be sent (connection failure, protocol error)
    /// - Event collection times out
    /// - The underlying agent process crashes
    async fn send_prompt(&mut self, prompt: &str) -> Result<Vec<TestEvent>>;

    /// Inject a tool result for a pending tool call.
    ///
    /// When the agent makes a tool call, the harness may need to provide the
    /// result back to the agent. This method injects a tool result for a
    /// specific tool execution.
    ///
    /// # Arguments
    ///
    /// * `tool_id` - The execution ID of the tool call to respond to
    /// * `result` - The result data to provide (format depends on tool)
    ///
    /// # Returns
    ///
    /// Ok(()) if the result was successfully injected.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The tool_id is not recognized (no pending call with that ID)
    /// - The result format is invalid
    /// - The agent is not waiting for tool results
    async fn inject_tool_result(&mut self, tool_id: &str, result: &str) -> Result<()>;

    /// Get the last stop reason reported by the agent.
    ///
    /// After an agent interaction completes, this method returns the final
    /// stop reason (e.g., EndTurn, ToolUse, Cancelled). This is used to verify
    /// that the agent completed the interaction as expected.
    ///
    /// # Returns
    ///
    /// - `Some(StopReason)` if an interaction has completed
    /// - `None` if no interaction has completed yet
    fn last_stop_reason(&self) -> Option<StopReason>;

    /// Cleanup all resources associated with this harness.
    ///
    /// This method should:
    /// - Terminate any spawned processes (agents, proxies, servers)
    /// - Close connections and sockets
    /// - Clean up temporary files if appropriate
    ///
    /// # Returns
    ///
    /// Ok(()) if cleanup was successful.
    ///
    /// # Errors
    ///
    /// Returns an error if cleanup operations fail (e.g., process won't terminate).
    /// Implementations should make a best effort to clean up even if some
    /// operations fail.
    async fn cleanup(&mut self) -> Result<()>;
}

/// Protocol-agnostic event abstraction.
///
/// TestEvent provides a unified representation of events that can occur during
/// agent interactions, abstracting over the differences between ACP protocol
/// messages and TaskManager events. This enables:
///
/// - Event parity testing across different channels
/// - Unified assertion logic in test scenarios
/// - Protocol-independent test implementation
///
/// # Event Types
///
/// - **Text**: Agent's text response to the user
/// - **ToolUse**: Agent initiating a tool call
/// - **ToolResult**: Result of a tool execution
/// - **Thinking**: Agent's internal reasoning (Anthropic thinking blocks)
/// - **Status**: Agent/task state transitions
/// - **FileEdit**: File modifications performed by the agent
///
/// # Conversion
///
/// Harness implementations must convert protocol-specific events to TestEvent:
///
/// - **ACP Client**: SessionNotification variants → TestEvent
/// - **LocalTaskManager**: SessionEvent variants → TestEvent
/// - **RestTaskManager**: SessionEvent variants → TestEvent (via REST/SSE)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TestEvent {
    /// Text content from the agent's response.
    ///
    /// This represents text streamed via AgentMessageChunk or accumulated
    /// text from the agent's assistant response.
    Text {
        /// The text content
        content: String,
        /// Timestamp when this event occurred
        #[serde(with = "chrono::serde::ts_seconds")]
        ts: DateTime<Utc>,
    },

    /// Agent initiated a tool call.
    ///
    /// This event occurs when the agent decides to use a tool (e.g., read_file,
    /// bash, edit_file). The harness may need to provide a result via
    /// `inject_tool_result()`.
    ToolUse {
        /// Name of the tool being called
        name: String,
        /// Arguments passed to the tool (JSON-encoded)
        args: serde_json::Value,
        /// Unique execution ID for this tool call
        execution_id: String,
        /// Timestamp when this event occurred
        #[serde(with = "chrono::serde::ts_seconds")]
        ts: DateTime<Utc>,
    },

    /// Result of a tool execution.
    ///
    /// This event occurs when a tool call completes (either successfully or
    /// with an error). The result is provided back to the agent to inform its
    /// next action.
    ToolResult {
        /// Name of the tool that was executed
        name: String,
        /// Output/result from the tool execution
        output: String,
        /// Execution ID matching the original ToolUse event
        execution_id: String,
        /// Timestamp when this event occurred
        #[serde(with = "chrono::serde::ts_seconds")]
        ts: DateTime<Utc>,
    },

    /// Agent's internal thinking/reasoning.
    ///
    /// This represents thinking blocks streamed via AgentThoughtChunk
    /// (Anthropic-style extended thinking). Not all agents support this.
    Thinking {
        /// The thinking content
        content: String,
        /// Timestamp when this event occurred
        #[serde(with = "chrono::serde::ts_seconds")]
        ts: DateTime<Utc>,
    },

    /// Status/state transition.
    ///
    /// This represents changes in agent or task state (e.g., pending, running,
    /// completed, failed, cancelled).
    Status {
        /// The new state
        state: TestState,
        /// Timestamp when this event occurred
        #[serde(with = "chrono::serde::ts_seconds")]
        ts: DateTime<Utc>,
    },

    /// File edit operation.
    ///
    /// This represents a file modification performed by the agent (e.g., via
    /// edit_file tool or similar mechanisms).
    FileEdit {
        /// Path to the file being edited
        path: String,
        /// Description of the edit operation
        description: String,
        /// Timestamp when this event occurred
        #[serde(with = "chrono::serde::ts_seconds")]
        ts: DateTime<Utc>,
    },

    /// File read operation.
    ///
    /// This represents a file read operation performed by the agent.
    FileRead {
        /// Path to the file that was read
        path: String,
        /// Timestamp when this event occurred
        #[serde(with = "chrono::serde::ts_seconds")]
        ts: DateTime<Utc>,
    },

    /// Workspace lifecycle event.
    ///
    /// This represents workspace provisioning status changes (provisioning,
    /// ready, error). Used to track async workspace setup for overlay,
    /// snapshot, and git_worktree modes.
    Workspace {
        /// Status: "provisioning", "ready", or "error"
        status: String,
        /// Mount path (set when status is "ready")
        #[serde(skip_serializing_if = "Option::is_none")]
        mount_path: Option<String>,
        /// Working copy mode (e.g., "overlay", "snapshot", "git_worktree")
        #[serde(skip_serializing_if = "Option::is_none")]
        working_copy_mode: Option<String>,
        /// Provider (e.g., "agentfs", "zfs", "git")
        #[serde(skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// Error message (set when status is "error")
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// Timestamp when this event occurred
        #[serde(with = "chrono::serde::ts_seconds")]
        ts: DateTime<Utc>,
    },
}

impl TestEvent {
    /// Get the timestamp of this event.
    ///
    /// All events have timestamps for ordering and comparison.
    pub fn timestamp(&self) -> DateTime<Utc> {
        match self {
            TestEvent::Text { ts, .. }
            | TestEvent::ToolUse { ts, .. }
            | TestEvent::ToolResult { ts, .. }
            | TestEvent::Thinking { ts, .. }
            | TestEvent::Status { ts, .. }
            | TestEvent::FileEdit { ts, .. }
            | TestEvent::FileRead { ts, .. }
            | TestEvent::Workspace { ts, .. } => *ts,
        }
    }

    /// Get a human-readable description of this event type.
    pub fn event_type(&self) -> &'static str {
        match self {
            TestEvent::Text { .. } => "text",
            TestEvent::ToolUse { .. } => "tool_use",
            TestEvent::ToolResult { .. } => "tool_result",
            TestEvent::Thinking { .. } => "thinking",
            TestEvent::Status { .. } => "status",
            TestEvent::FileEdit { .. } => "file_edit",
            TestEvent::FileRead { .. } => "file_read",
            TestEvent::Workspace { .. } => "workspace",
        }
    }
}

/// Test state enumeration for status events.
///
/// This represents the lifecycle states that an agent or task can be in
/// during execution. These states are mapped from both ACP StopReason
/// values and TaskManager state transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestState {
    /// Task is waiting to start
    Pending,
    /// Task is currently executing
    Running,
    /// Task completed successfully
    Completed,
    /// Task failed with an error
    Failed,
    /// Task was cancelled by user or system
    Cancelled,
}

impl TestState {
    /// Check if this is a terminal state (no further transitions).
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            TestState::Completed | TestState::Failed | TestState::Cancelled
        )
    }
}

/// Common configuration for all harness implementations.
///
/// This struct captures the configuration parameters that all harness types
/// need, providing a consistent way to configure test runs across different
/// delivery mechanisms.
///
/// # Usage
///
/// ```no_run
/// use acp_client_runs_scenario::test_harness::HarnessConfig;
/// use std::path::PathBuf;
/// use std::time::Duration;
///
/// let config = HarnessConfig {
///     scenario_path: PathBuf::from("tests/scenarios/e2e/simple_text.yaml"),
///     timeout: Duration::from_secs(30),
///     working_dir: PathBuf::from("/tmp/test-123"),
/// };
/// ```
#[derive(Debug, Clone)]
pub struct HarnessConfig {
    /// Path to the scenario file to execute.
    ///
    /// This should be a path to a YAML scenario file that defines the expected
    /// interaction timeline. The scenario format is defined in the
    /// `ah-scenario-format` crate.
    pub scenario_path: PathBuf,

    /// Maximum time to wait for operations to complete.
    ///
    /// This timeout applies to:
    /// - Agent spawning and initialization
    /// - Prompt sending and response collection
    /// - Tool result injection
    /// - Cleanup operations
    pub timeout: Duration,

    /// Working directory for the test session.
    ///
    /// This is the directory where the agent will run and where any file
    /// operations will be performed. Typically this is a temporary directory
    /// created for the test.
    pub working_dir: PathBuf,
}

impl HarnessConfig {
    /// Create a new harness configuration with default timeout.
    ///
    /// # Arguments
    ///
    /// * `scenario_path` - Path to the scenario file
    /// * `working_dir` - Working directory for the test
    ///
    /// # Example
    ///
    /// ```no_run
    /// use acp_client_runs_scenario::test_harness::HarnessConfig;
    /// use std::path::PathBuf;
    ///
    /// let config = HarnessConfig::new(
    ///     PathBuf::from("tests/scenarios/e2e/simple_text.yaml"),
    ///     PathBuf::from("/tmp/test-dir"),
    /// );
    /// ```
    pub fn new(scenario_path: PathBuf, working_dir: PathBuf) -> Self {
        Self {
            scenario_path,
            timeout: Duration::from_secs(30),
            working_dir,
        }
    }

    /// Set the timeout duration.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use acp_client_runs_scenario::test_harness::HarnessConfig;
    /// use std::path::PathBuf;
    /// use std::time::Duration;
    ///
    /// let config = HarnessConfig::new(
    ///     PathBuf::from("scenario.yaml"),
    ///     PathBuf::from("/tmp/test"),
    /// ).with_timeout(Duration::from_secs(60));
    /// ```
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests timestamp() extracts correct timestamp from all event variants.
    #[test]
    fn test_event_timestamp_extraction() {
        let now = Utc::now();

        let text_event = TestEvent::Text {
            content: "Hello".to_string(),
            ts: now,
        };
        assert_eq!(text_event.timestamp(), now);

        let tool_event = TestEvent::ToolUse {
            name: "read_file".to_string(),
            args: serde_json::json!({"path": "test.txt"}),
            execution_id: "exec-123".to_string(),
            ts: now,
        };
        assert_eq!(tool_event.timestamp(), now);
    }

    /// Tests event_type() returns correct string for each variant.
    #[test]
    fn test_event_type_identification() {
        let text_event = TestEvent::Text {
            content: "Hello".to_string(),
            ts: Utc::now(),
        };
        assert_eq!(text_event.event_type(), "text");

        let tool_use_event = TestEvent::ToolUse {
            name: "bash".to_string(),
            args: serde_json::json!({"command": "ls"}),
            execution_id: "exec-456".to_string(),
            ts: Utc::now(),
        };
        assert_eq!(tool_use_event.event_type(), "tool_use");

        let thinking_event = TestEvent::Thinking {
            content: "Let me think...".to_string(),
            ts: Utc::now(),
        };
        assert_eq!(thinking_event.event_type(), "thinking");
    }

    /// Tests is_terminal() returns true only for Completed/Failed/Cancelled.
    #[test]
    fn test_state_terminality() {
        assert!(TestState::Completed.is_terminal());
        assert!(TestState::Failed.is_terminal());
        assert!(TestState::Cancelled.is_terminal());

        assert!(!TestState::Pending.is_terminal());
        assert!(!TestState::Running.is_terminal());
    }

    /// Tests HarnessConfig builder sets scenario, working dir, and timeout.
    #[test]
    fn test_harness_config_builder() {
        let config = HarnessConfig::new(PathBuf::from("scenario.yaml"), PathBuf::from("/tmp/test"))
            .with_timeout(Duration::from_secs(60));

        assert_eq!(config.scenario_path, PathBuf::from("scenario.yaml"));
        assert_eq!(config.working_dir, PathBuf::from("/tmp/test"));
        assert_eq!(config.timeout, Duration::from_secs(60));
    }

    /// Verifies HarnessConfig defaults to 30 second timeout.
    #[test]
    fn test_harness_config_default_timeout() {
        let config = HarnessConfig::new(PathBuf::from("scenario.yaml"), PathBuf::from("/tmp/test"));

        assert_eq!(config.timeout, Duration::from_secs(30));
    }

    /// Tests TestEvent serializes and deserializes via JSON correctly.
    #[test]
    fn test_test_event_serialization() {
        // Use a timestamp without subsecond precision since we serialize as ts_seconds
        let ts = DateTime::parse_from_rfc3339("2025-01-16T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let event = TestEvent::Text {
            content: "Hello, world!".to_string(),
            ts,
        };

        // Test that serialization/deserialization works
        let json = serde_json::to_string(&event).expect("Failed to serialize");
        let deserialized: TestEvent = serde_json::from_str(&json).expect("Failed to deserialize");

        assert_eq!(event, deserialized);
    }

    /// Verifies JSON format includes type, name, args, and ts fields.
    #[test]
    fn test_test_event_json_format() {
        let ts = DateTime::parse_from_rfc3339("2025-01-16T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let event = TestEvent::ToolUse {
            name: "read_file".to_string(),
            args: serde_json::json!({"path": "config.json"}),
            execution_id: "exec-789".to_string(),
            ts,
        };

        let json = serde_json::to_value(&event).expect("Failed to serialize");

        // Verify the JSON structure matches our expectations
        assert_eq!(json["type"], "tool_use");
        assert_eq!(json["name"], "read_file");
        assert_eq!(json["args"]["path"], "config.json");
        assert_eq!(json["execution_id"], "exec-789");
        assert!(json["ts"].is_number());
    }

    /// Tests all TestState variants serialize/deserialize correctly.
    #[test]
    fn test_test_state_serialization() {
        // Test all states can be serialized/deserialized
        let states = vec![
            TestState::Pending,
            TestState::Running,
            TestState::Completed,
            TestState::Failed,
            TestState::Cancelled,
        ];

        for state in states {
            let json = serde_json::to_string(&state).expect("Failed to serialize");
            let deserialized: TestState =
                serde_json::from_str(&json).expect("Failed to deserialize");
            assert_eq!(state, deserialized);
        }
    }

    /// Tests TestEvent equality compares content and timestamp.
    #[test]
    fn test_test_event_equality() {
        let ts = Utc::now();

        let event1 = TestEvent::Text {
            content: "Hello".to_string(),
            ts,
        };

        let event2 = TestEvent::Text {
            content: "Hello".to_string(),
            ts,
        };

        let event3 = TestEvent::Text {
            content: "Goodbye".to_string(),
            ts,
        };

        assert_eq!(event1, event2);
        assert_ne!(event1, event3);
    }

    /// Tests creating Thinking event and extracting content field.
    #[test]
    fn test_thinking_event_creation() {
        let event = TestEvent::Thinking {
            content: "I should read the file first".to_string(),
            ts: Utc::now(),
        };

        match event {
            TestEvent::Thinking { content, .. } => {
                assert_eq!(content, "I should read the file first");
            }
            _ => panic!("Expected Thinking event"),
        }
    }

    /// Tests Status event creation and state terminality check.
    #[test]
    fn test_status_event_with_terminal_state() {
        let event = TestEvent::Status {
            state: TestState::Completed,
            ts: Utc::now(),
        };

        match event {
            TestEvent::Status { state, .. } => {
                assert_eq!(state, TestState::Completed);
                assert!(state.is_terminal());
            }
            _ => panic!("Expected Status event"),
        }
    }

    /// Tests FileEdit event has correct type and path/description fields.
    #[test]
    fn test_file_edit_event() {
        let event = TestEvent::FileEdit {
            path: "/tmp/test.txt".to_string(),
            description: "Added hello world message".to_string(),
            ts: Utc::now(),
        };

        assert_eq!(event.event_type(), "file_edit");

        match event {
            TestEvent::FileEdit {
                path, description, ..
            } => {
                assert_eq!(path, "/tmp/test.txt");
                assert_eq!(description, "Added hello world message");
            }
            _ => panic!("Expected FileEdit event"),
        }
    }
}
