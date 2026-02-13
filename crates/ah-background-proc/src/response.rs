// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent response generation for background process interaction.
//!
//! This module provides types and methods for generating structured responses
//! that help AI agents understand and interact with background processes.
//! Responses include summaries of process state, instructions for interaction,
//! and available actions.
//!
//! # Response Structure
//!
//! An [`AgentResponse`] contains:
//!
//! - **Summary**: A concise description of the current process state
//! - **Instructions**: Step-by-step guidance for interacting with the process
//! - **Available Actions**: A list of valid actions the agent can take
//!
//! # Example
//!
//! ```
//! use ah_background_proc::{BackgroundProcess, ProcessStatus, PtySnapshot};
//! use std::time::Duration;
//!
//! let mut process = BackgroundProcess::new(
//!     12345,
//!     "npm login".to_string(),
//!     Duration::from_secs(300),
//! );
//! process.set_status(ProcessStatus::WaitingForInput);
//! process.set_snapshot(PtySnapshot::new(
//!     vec!["Username: ".to_string()],
//!     100,
//! ));
//!
//! let response = process.generate_agent_response();
//! println!("{}", response.summary);
//! for instruction in &response.instructions {
//!     println!("- {}", instruction);
//! }
//! ```

use serde::{Deserialize, Serialize};

use crate::keys::SpecialKey;
use crate::process::{BackgroundProcess, ProcessStatus};

/// A structured response for helping agents interact with a background process.
///
/// This type encapsulates all the information an AI agent needs to understand
/// and interact with a background process, including a summary, instructions,
/// and available actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentResponse {
    /// A concise summary of the current process state.
    ///
    /// This should be 1-2 sentences describing what the process is doing
    /// and whether it needs attention.
    pub summary: String,

    /// Step-by-step instructions for interacting with the process.
    ///
    /// These are ordered suggestions for what the agent should do next.
    pub instructions: Vec<String>,

    /// Available actions the agent can take.
    ///
    /// These are formatted as action names or descriptions that map to
    /// specific operations (e.g., "send_enter", "send_ctrl_c").
    pub available_actions: Vec<String>,
}

impl AgentResponse {
    /// Create a new agent response with the given components.
    #[must_use]
    pub fn new(summary: String, instructions: Vec<String>, available_actions: Vec<String>) -> Self {
        Self {
            summary,
            instructions,
            available_actions,
        }
    }

    /// Create a minimal response for a running process that doesn't need attention.
    #[must_use]
    pub fn running(name: &str, pid: u32) -> Self {
        Self {
            summary: format!(
                "Process '{}' (PID {}) is running normally and does not require input.",
                name, pid
            ),
            instructions: vec![
                "Continue monitoring the process output.".to_string(),
                "No immediate action required.".to_string(),
            ],
            available_actions: vec![
                "view_output - View recent process output".to_string(),
                "send_ctrl_c - Interrupt the process".to_string(),
                "send_ctrl_z - Suspend the process".to_string(),
            ],
        }
    }

    /// Create a response for a process that is waiting for input.
    #[must_use]
    pub fn waiting_for_input(name: &str, pid: u32, last_output: Option<&str>) -> Self {
        let prompt_info = match last_output {
            Some(output) => format!("The last output was: \"{}\"", output.trim()),
            None => "No output captured.".to_string(),
        };

        Self {
            summary: format!(
                "Process '{}' (PID {}) is waiting for input. {}",
                name, pid, prompt_info
            ),
            instructions: vec![
                "Review the last output to understand what input is expected.".to_string(),
                "Send appropriate input using send_keys or send_response.".to_string(),
                "If unsure, you may need to send Ctrl-C to cancel or Ctrl-D for EOF.".to_string(),
            ],
            available_actions: vec![
                "send_response(text) - Send text followed by Enter".to_string(),
                "send_keys(text) - Send raw text without Enter".to_string(),
                "send_enter - Send Enter key".to_string(),
                "send_ctrl_c - Cancel/interrupt".to_string(),
                "send_ctrl_d - Send EOF".to_string(),
                "view_output - View more output context".to_string(),
            ],
        }
    }

    /// Create a response for a terminated process.
    #[must_use]
    pub fn terminated(name: &str, pid: u32, exit_code: Option<i32>) -> Self {
        let exit_info = match exit_code {
            Some(0) => "completed successfully (exit code 0)".to_string(),
            Some(code) => format!("failed with exit code {}", code),
            None => "was terminated by a signal".to_string(),
        };

        Self {
            summary: format!("Process '{}' (PID {}) has {}.", name, pid, exit_info),
            instructions: vec![
                "The process has finished execution.".to_string(),
                "Review the final output if needed.".to_string(),
                "The process entry can be removed from tracking.".to_string(),
            ],
            available_actions: vec![
                "view_output - View final process output".to_string(),
                "remove - Remove from process tracker".to_string(),
            ],
        }
    }

    /// Format the response as a human-readable message.
    ///
    /// This produces a structured text format suitable for display
    /// or inclusion in agent context.
    #[must_use]
    pub fn format_message(&self) -> String {
        let mut lines = Vec::new();

        lines.push(format!("## Process Status\n{}", self.summary));

        if !self.instructions.is_empty() {
            lines.push("\n## Instructions".to_string());
            for (i, instruction) in self.instructions.iter().enumerate() {
                lines.push(format!("{}. {}", i + 1, instruction));
            }
        }

        if !self.available_actions.is_empty() {
            lines.push("\n## Available Actions".to_string());
            for action in &self.available_actions {
                lines.push(format!("- {}", action));
            }
        }

        lines.join("\n")
    }

    /// Check if the response indicates the process needs attention.
    #[must_use]
    pub fn needs_attention(&self) -> bool {
        // A process needs attention if it's waiting for input
        // (detected by the presence of "waiting" in the summary)
        self.summary.to_lowercase().contains("waiting")
    }
}

impl BackgroundProcess {
    /// Generate an agent response describing this process's current state.
    ///
    /// The response includes:
    /// - A summary of the process state
    /// - Instructions for what to do next
    /// - Available actions the agent can take
    ///
    /// # Example
    ///
    /// ```
    /// use ah_background_proc::{BackgroundProcess, ProcessStatus};
    /// use std::time::Duration;
    ///
    /// let mut process = BackgroundProcess::new(
    ///     12345,
    ///     "npm install".to_string(),
    ///     Duration::from_secs(300),
    /// );
    ///
    /// let response = process.generate_agent_response();
    /// println!("{}", response.summary);
    /// ```
    #[must_use]
    pub fn generate_agent_response(&self) -> AgentResponse {
        match &self.status {
            ProcessStatus::Running => AgentResponse::running(&self.name, self.pid),

            ProcessStatus::WaitingForInput => {
                let last_output = self.last_snapshot.as_ref().and_then(|s| s.last_line());
                AgentResponse::waiting_for_input(&self.name, self.pid, last_output)
            }

            ProcessStatus::Terminated { exit_code } => {
                AgentResponse::terminated(&self.name, self.pid, *exit_code)
            }
        }
    }

    /// Generate a detailed response including PTY snapshot context.
    ///
    /// This provides more context than `generate_agent_response` by including
    /// the last several lines of output and additional state information.
    #[must_use]
    pub fn generate_detailed_response(&self) -> DetailedAgentResponse {
        let basic = self.generate_agent_response();

        let recent_output = self
            .last_snapshot
            .as_ref()
            .map(|s| s.last_n_lines(10).to_vec())
            .unwrap_or_default();

        let snapshot_info = self.last_snapshot.as_ref().map(|s| SnapshotInfo {
            line_count: s.line_count(),
            total_bytes: s.total_bytes,
            appears_to_need_input: s.appears_to_need_input(),
        });

        DetailedAgentResponse {
            basic,
            recent_output,
            snapshot_info,
            time_remaining_secs: self.time_remaining().as_secs(),
            age_secs: self.age().as_secs(),
        }
    }
}

/// A detailed response including PTY output context.
///
/// This extends [`AgentResponse`] with additional information about the
/// process's recent output and timing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetailedAgentResponse {
    /// The basic agent response.
    pub basic: AgentResponse,

    /// Recent lines of output from the process.
    pub recent_output: Vec<String>,

    /// Information about the PTY snapshot, if available.
    pub snapshot_info: Option<SnapshotInfo>,

    /// Seconds remaining before the process times out.
    pub time_remaining_secs: u64,

    /// Seconds since the process was registered.
    pub age_secs: u64,
}

/// Summary information about a PTY snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotInfo {
    /// Number of lines in the snapshot.
    pub line_count: usize,

    /// Total bytes captured.
    pub total_bytes: u64,

    /// Whether the output appears to be waiting for input.
    pub appears_to_need_input: bool,
}

impl DetailedAgentResponse {
    /// Format the detailed response as a human-readable message.
    #[must_use]
    pub fn format_message(&self) -> String {
        let mut lines = vec![self.basic.format_message()];

        if !self.recent_output.is_empty() {
            lines.push("\n## Recent Output".to_string());
            lines.push("```".to_string());
            for line in &self.recent_output {
                lines.push(line.clone());
            }
            lines.push("```".to_string());
        }

        if let Some(ref info) = self.snapshot_info {
            lines.push(format!(
                "\n## Snapshot Info\n- Lines captured: {}\n- Total bytes: {}\n- Needs input: {}",
                info.line_count, info.total_bytes, info.appears_to_need_input
            ));
        }

        lines.push(format!(
            "\n## Timing\n- Age: {} seconds\n- Time remaining: {} seconds",
            self.age_secs, self.time_remaining_secs
        ));

        lines.join("\n")
    }
}

/// Generate a list of available special keys with descriptions.
///
/// This is useful for showing agents what keyboard controls are available.
#[must_use]
pub fn available_special_keys() -> Vec<(String, String)> {
    SpecialKey::all()
        .iter()
        .map(|key| {
            (
                key.display_name().to_string(),
                key.description().to_string(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::PtySnapshot;
    use std::time::Duration;

    /// Test generating response for running process
    #[test]
    fn test_agent_response_running() {
        let process =
            BackgroundProcess::new(12345, "npm install".to_string(), Duration::from_secs(300));

        let response = process.generate_agent_response();

        assert!(response.summary.contains("npm install"));
        assert!(response.summary.contains("12345"));
        assert!(response.summary.contains("running"));
        assert!(!response.instructions.is_empty());
        assert!(!response.available_actions.is_empty());
        assert!(!response.needs_attention());
    }

    /// Test generating response for waiting process
    #[test]
    fn test_agent_response_waiting() {
        let mut process =
            BackgroundProcess::new(12345, "npm login".to_string(), Duration::from_secs(300));
        process.set_status(ProcessStatus::WaitingForInput);
        process.set_snapshot(PtySnapshot::new(vec!["Username: ".to_string()], 10));

        let response = process.generate_agent_response();

        assert!(response.summary.contains("waiting"));
        assert!(response.summary.contains("Username:"));
        assert!(response.needs_attention());

        // Check that send_response is in available actions
        let has_send_response =
            response.available_actions.iter().any(|a| a.contains("send_response"));
        assert!(has_send_response);
    }

    /// Test generating response for terminated process
    #[test]
    fn test_agent_response_terminated() {
        let mut process =
            BackgroundProcess::new(12345, "npm build".to_string(), Duration::from_secs(300));
        process.set_status(ProcessStatus::Terminated { exit_code: Some(0) });

        let response = process.generate_agent_response();

        assert!(response.summary.contains("completed successfully"));
        assert!(response.summary.contains("exit code 0"));
        assert!(!response.needs_attention());
    }

    /// Test terminated with error code
    #[test]
    fn test_agent_response_terminated_error() {
        let mut process = BackgroundProcess::new(
            12345,
            "failing command".to_string(),
            Duration::from_secs(300),
        );
        process.set_status(ProcessStatus::Terminated { exit_code: Some(1) });

        let response = process.generate_agent_response();

        assert!(response.summary.contains("failed"));
        assert!(response.summary.contains("exit code 1"));
    }

    /// Test terminated by signal
    #[test]
    fn test_agent_response_terminated_signal() {
        let mut process = BackgroundProcess::new(
            12345,
            "killed process".to_string(),
            Duration::from_secs(300),
        );
        process.set_status(ProcessStatus::Terminated { exit_code: None });

        let response = process.generate_agent_response();

        assert!(response.summary.contains("terminated by a signal"));
    }

    /// Test detailed response generation
    #[test]
    fn test_detailed_response() {
        let mut process = BackgroundProcess::new(
            12345,
            "interactive command".to_string(),
            Duration::from_secs(300),
        );
        process.set_status(ProcessStatus::WaitingForInput);
        process.set_snapshot(PtySnapshot::new(
            vec![
                "Line 1".to_string(),
                "Line 2".to_string(),
                "Enter password: ".to_string(),
            ],
            100,
        ));

        let detailed = process.generate_detailed_response();

        assert!(detailed.basic.needs_attention());
        assert_eq!(detailed.recent_output.len(), 3);
        assert!(detailed.snapshot_info.is_some());

        if let Some(ref info) = detailed.snapshot_info {
            assert_eq!(info.line_count, 3);
            assert!(info.appears_to_need_input);
        }
    }

    /// Test response formatting
    #[test]
    fn test_format_message() {
        let response = AgentResponse::running("test", 123);
        let message = response.format_message();

        assert!(message.contains("## Process Status"));
        assert!(message.contains("## Instructions"));
        assert!(message.contains("## Available Actions"));
    }

    /// Test detailed response formatting
    #[test]
    fn test_detailed_format_message() {
        let mut process =
            BackgroundProcess::new(12345, "test command".to_string(), Duration::from_secs(300));
        process.set_snapshot(PtySnapshot::new(vec!["output line".to_string()], 50));

        let detailed = process.generate_detailed_response();
        let message = detailed.format_message();

        assert!(message.contains("## Recent Output"));
        assert!(message.contains("## Timing"));
        assert!(message.contains("output line"));
    }

    /// Test available_special_keys helper
    #[test]
    fn test_available_special_keys() {
        let keys = available_special_keys();

        assert!(!keys.is_empty());
        assert!(keys.iter().any(|(name, _)| name == "Enter"));
        assert!(keys.iter().any(|(name, _)| name == "Ctrl-C"));
    }

    /// Test AgentResponse serialization
    #[test]
    fn test_response_serialization() {
        let response = AgentResponse::running("test", 123);

        let json = serde_json::to_string(&response);
        assert!(json.is_ok(), "Failed to serialize AgentResponse");

        let json_str = match &json {
            Ok(s) => s.as_str(),
            Err(_) => "",
        };
        let restored: Result<AgentResponse, _> = serde_json::from_str(json_str);
        assert!(restored.is_ok(), "Failed to deserialize AgentResponse");

        if let Ok(r) = restored {
            assert_eq!(r, response);
        }
    }

    /// Test DetailedAgentResponse serialization
    #[test]
    fn test_detailed_response_serialization() {
        let process = BackgroundProcess::new(12345, "test".to_string(), Duration::from_secs(60));
        let detailed = process.generate_detailed_response();

        let json = serde_json::to_string(&detailed);
        assert!(json.is_ok(), "Failed to serialize DetailedAgentResponse");

        let json_str = match &json {
            Ok(s) => s.as_str(),
            Err(_) => "",
        };
        let restored: Result<DetailedAgentResponse, _> = serde_json::from_str(json_str);
        assert!(
            restored.is_ok(),
            "Failed to deserialize DetailedAgentResponse"
        );
    }
}
