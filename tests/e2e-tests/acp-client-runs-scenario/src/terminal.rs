// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal operation handlers for test ACP client.
//!
//! Implements terminal lifecycle management (create, output, wait_for_exit, kill, release)
//! for the test harness. This is a scenario-driven implementation that uses toolExecution
//! events from the scenario to provide expected terminal output and exit codes.

use agent_client_protocol::{TerminalExitStatus, TerminalId};
use ah_scenario_format::ToolExecution;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::debug;

/// Manager for terminal sessions in the test environment.
///
/// This implementation uses scenario data to simulate terminal behavior rather than
/// executing real commands. When a terminal is created, we look up the corresponding
/// toolExecution data from the scenario and use that to drive the terminal's behavior.
pub struct TerminalManager {
    /// Active terminal processes
    terminals: HashMap<String, TerminalProcess>,

    /// Next terminal ID counter
    next_id: u64,

    /// Scenario data for terminal execution (tool_call_id -> execution data)
    execution_data: HashMap<String, ToolExecution>,
}

/// A simulated terminal process driven by scenario data
struct TerminalProcess {
    /// Terminal ID
    #[allow(dead_code)]
    id: String,

    /// Command that was executed
    #[allow(dead_code)]
    command: String,

    /// Arguments passed to the command
    #[allow(dead_code)]
    args: Vec<String>,

    /// Working directory
    #[allow(dead_code)]
    cwd: Option<PathBuf>,

    /// Output byte limit (if specified)
    output_byte_limit: Option<u64>,

    /// Accumulated output from scenario events
    output: String,

    /// Whether output was truncated
    truncated: bool,

    /// Whether the process has exited
    exited: bool,

    /// Exit status if available
    exit_status: Option<TerminalExitStatus>,

    /// Scenario execution data (for generating output)
    execution_data: Option<ToolExecution>,

    /// Scenario tool call ID associated with this terminal, when known.
    tool_call_id: Option<String>,

    /// Current event index in execution timeline
    current_event_index: usize,
}

impl TerminalManager {
    /// Create a new terminal manager
    pub fn new() -> Self {
        Self {
            terminals: HashMap::new(),
            next_id: 0,
            execution_data: HashMap::new(),
        }
    }

    /// Register scenario execution data for a tool call
    ///
    /// This should be called when processing agentToolUse events from the scenario
    /// to provide the expected terminal behavior.
    pub fn register_execution_data(&mut self, tool_call_id: String, data: ToolExecution) {
        debug!(
            "Registering execution data for tool_call_id={}, events={}",
            tool_call_id,
            data.events.len()
        );
        self.execution_data.insert(tool_call_id, data);
    }

    /// Create a new terminal session
    ///
    /// The tool_call_id is used to look up execution data from the scenario.
    pub async fn create_terminal(
        &mut self,
        command: String,
        args: Vec<String>,
        cwd: Option<PathBuf>,
        output_byte_limit: Option<u64>,
        tool_call_id: Option<String>,
    ) -> Result<TerminalId> {
        let id = format!("term-{}", self.next_id);
        self.next_id += 1;

        debug!(
            "Creating terminal {}: {} (tool_call_id={:?})",
            id, command, tool_call_id
        );

        // Look up execution data if we have a tool_call_id
        let execution_data =
            tool_call_id.as_ref().and_then(|id| self.execution_data.get(id).cloned());

        if let Some(ref data) = execution_data {
            debug!(
                "Found execution data for terminal {}: {} events",
                id,
                data.events.len()
            );
        }

        let process = TerminalProcess {
            id: id.clone(),
            command,
            args,
            cwd,
            output_byte_limit,
            output: String::new(),
            truncated: false,
            exited: false,
            exit_status: None,
            execution_data,
            tool_call_id,
            current_event_index: 0,
        };

        self.terminals.insert(id.clone(), process);
        Ok(TerminalId(Arc::from(id)))
    }

    /// Get output from a terminal (non-blocking poll)
    ///
    /// Returns accumulated output so far, truncation flag, and exit status if completed.
    pub async fn get_output(
        &mut self,
        terminal_id: &TerminalId,
    ) -> Result<(String, bool, Option<TerminalExitStatus>)> {
        // Process any pending events from the scenario
        self.process_terminal_events(terminal_id.0.as_ref())?;

        let term = self
            .terminals
            .get(terminal_id.0.as_ref())
            .with_context(|| format!("Terminal not found: {}", terminal_id))?;

        // Apply output byte limit if specified
        let output = if let Some(limit) = term.output_byte_limit {
            Self::truncate_output(&term.output, limit as usize)
        } else {
            term.output.clone()
        };

        let truncated = term.truncated
            || (term.output_byte_limit.is_some() && output.len() < term.output.len());

        Ok((output, truncated, term.exit_status.clone()))
    }

    /// Wait for terminal to exit and return exit status
    ///
    /// This processes all remaining events from the scenario and returns the final exit status.
    pub async fn wait_for_exit(&mut self, terminal_id: &TerminalId) -> Result<TerminalExitStatus> {
        // Process all remaining events to completion
        loop {
            let term = self
                .terminals
                .get(terminal_id.0.as_ref())
                .with_context(|| format!("Terminal not found: {}", terminal_id))?;

            if term.exited {
                break;
            }

            let has_more_events = self.process_terminal_events(terminal_id.0.as_ref())?;
            if !has_more_events {
                // No more events, mark as exited with default success
                let term = self.terminals.get_mut(terminal_id.0.as_ref()).unwrap();
                term.exited = true;
                if term.exit_status.is_none() {
                    term.exit_status = Some(TerminalExitStatus {
                        exit_code: Some(0),
                        signal: None,
                        meta: None,
                    });
                }
                break;
            }
        }

        let term = self.terminals.get(terminal_id.0.as_ref()).unwrap();
        term.exit_status
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Terminal exited without exit status"))
    }

    /// Return the scenario tool call ID associated with a terminal, if known.
    pub fn tool_call_id_for_terminal(&self, terminal_id: &TerminalId) -> Option<String> {
        self.terminals
            .get(terminal_id.0.as_ref())
            .and_then(|terminal| terminal.tool_call_id.clone())
    }

    /// Kill a running terminal
    ///
    /// Marks the terminal as exited with a signal termination.
    pub async fn kill_terminal(&mut self, terminal_id: &TerminalId) -> Result<()> {
        let term = self
            .terminals
            .get_mut(terminal_id.0.as_ref())
            .with_context(|| format!("Terminal not found: {}", terminal_id))?;

        if !term.exited {
            debug!("Killing terminal: {}", terminal_id);
            term.exited = true;
            term.exit_status = Some(TerminalExitStatus {
                exit_code: None,
                signal: Some("SIGTERM".to_string()),
                meta: None,
            });
        }

        Ok(())
    }

    /// Release terminal resources
    ///
    /// Removes the terminal from the active set. If the terminal hasn't exited,
    /// it is killed first.
    pub async fn release_terminal(&mut self, terminal_id: &TerminalId) -> Result<()> {
        // Kill if still running
        if let Some(term) = self.terminals.get(terminal_id.0.as_ref()) {
            if !term.exited {
                self.kill_terminal(terminal_id).await?;
            }
        }

        if self.terminals.remove(terminal_id.0.as_ref()).is_some() {
            debug!("Released terminal: {}", terminal_id);
            Ok(())
        } else {
            Err(anyhow::anyhow!("Terminal not found: {}", terminal_id))
        }
    }

    /// Process terminal events from scenario data
    ///
    /// Returns true if events were processed, false if no more events available.
    fn process_terminal_events(&mut self, terminal_id: &str) -> Result<bool> {
        let term = self
            .terminals
            .get_mut(terminal_id)
            .with_context(|| format!("Terminal not found: {}", terminal_id))?;

        let Some(ref exec_data) = term.execution_data else {
            // No execution data, terminal completes immediately with success
            if !term.exited {
                term.exited = true;
                term.exit_status = Some(TerminalExitStatus {
                    exit_code: Some(0),
                    signal: None,
                    meta: None,
                });
            }
            return Ok(false);
        };

        let mut events_processed = false;

        // Process events up to current simulation time
        while term.current_event_index < exec_data.events.len() {
            let event = &exec_data.events[term.current_event_index];
            term.current_event_index += 1;
            events_processed = true;

            match event.kind.as_str() {
                "stdout" => {
                    if let Some(ref content) = event.content {
                        debug!("Terminal {} stdout: {:?}", terminal_id, content);
                        term.output.push_str(content);
                    }
                }
                "stderr" => {
                    if let Some(ref content) = event.content {
                        debug!("Terminal {} stderr: {:?}", terminal_id, content);
                        term.output.push_str(content);
                    }
                }
                "completion" => {
                    let exit_code = event.exit_code.unwrap_or(0);
                    debug!(
                        "Terminal {} completed with exit_code={}",
                        terminal_id, exit_code
                    );
                    term.exited = true;
                    term.exit_status = Some(TerminalExitStatus {
                        exit_code: Some(exit_code as u32),
                        signal: None,
                        meta: None,
                    });
                }
                _ => {
                    debug!(
                        "Terminal {} unknown event type: {}",
                        terminal_id, event.kind
                    );
                }
            }

            // If we hit completion, stop processing
            if term.exited {
                break;
            }
        }

        Ok(events_processed)
    }

    /// Truncate output to respect byte limit
    ///
    /// Truncates from the beginning to stay within limit, ensuring valid UTF-8.
    fn truncate_output(output: &str, limit: usize) -> String {
        if output.len() <= limit {
            return output.to_string();
        }

        // Truncate from the beginning, ensuring we cut at a character boundary
        let bytes = output.as_bytes();
        let start_offset = bytes.len().saturating_sub(limit);

        // Find the next valid UTF-8 character boundary
        let mut offset = start_offset;
        while offset < bytes.len() && (bytes[offset] & 0b1100_0000) == 0b1000_0000 {
            offset += 1;
        }

        // Safety: we've found a valid UTF-8 boundary
        std::str::from_utf8(&bytes[offset..]).unwrap_or("").to_string()
    }
}

impl Default for TerminalManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests truncate_output handles max size and UTF-8 boundaries.
    #[test]
    fn test_truncate_output() {
        // Test basic truncation
        let output = "Hello, World!";
        assert_eq!(TerminalManager::truncate_output(output, 100), output);
        assert_eq!(TerminalManager::truncate_output(output, 5), "orld!");

        // Test UTF-8 boundary handling
        let output = "Hello 🌍 World!";
        let truncated = TerminalManager::truncate_output(output, 10);
        assert!(truncated.is_ascii() || truncated.chars().all(|c| !c.is_ascii()));
    }

    /// Tests terminal create, get_output, and release lifecycle.
    #[tokio::test]
    async fn test_terminal_lifecycle() {
        let mut manager = TerminalManager::new();

        // Create terminal
        let id = manager
            .create_terminal(
                "echo".to_string(),
                vec!["hello".to_string()],
                None,
                None,
                None,
            )
            .await
            .unwrap();

        // Get initial output (should be empty)
        let (output, truncated, exit_status) = manager.get_output(&id).await.unwrap();
        assert_eq!(output, "");
        assert!(!truncated);
        assert!(exit_status.is_some()); // Should auto-complete with no execution data

        // Release
        manager.release_terminal(&id).await.unwrap();

        // Should be gone
        assert!(manager.get_output(&id).await.is_err());
    }

    /// Tests terminal processes registered execution data events correctly.
    #[tokio::test]
    async fn test_terminal_with_execution_data() {
        let mut manager = TerminalManager::new();

        // Register execution data
        let tool_call_id = "test-tool-call".to_string();
        let exec_data = ToolExecution {
            start_time_ms: Some(0),
            events: vec![
                ah_scenario_format::ToolExecutionEvent {
                    kind: "stdout".to_string(),
                    time_ms: Some(100),
                    content: Some("Line 1\n".to_string()),
                    exit_code: None,
                },
                ah_scenario_format::ToolExecutionEvent {
                    kind: "stdout".to_string(),
                    time_ms: Some(200),
                    content: Some("Line 2\n".to_string()),
                    exit_code: None,
                },
                ah_scenario_format::ToolExecutionEvent {
                    kind: "completion".to_string(),
                    time_ms: Some(300),
                    content: None,
                    exit_code: Some(0),
                },
            ],
        };

        manager.register_execution_data(tool_call_id.clone(), exec_data);

        // Create terminal with execution data
        let id = manager
            .create_terminal("test".to_string(), vec![], None, None, Some(tool_call_id))
            .await
            .unwrap();

        // Get output should process events
        let (output, truncated, exit_status) = manager.get_output(&id).await.unwrap();
        assert_eq!(output, "Line 1\nLine 2\n");
        assert!(!truncated);
        assert!(exit_status.is_some());
        assert_eq!(exit_status.unwrap().exit_code, Some(0));

        manager.release_terminal(&id).await.unwrap();
    }

    /// Tests get_output truncates large output and sets truncated flag.
    #[tokio::test]
    async fn test_output_truncation() {
        let mut manager = TerminalManager::new();

        // Register execution data with large output
        let tool_call_id = "test-truncation".to_string();
        let exec_data = ToolExecution {
            start_time_ms: Some(0),
            events: vec![
                ah_scenario_format::ToolExecutionEvent {
                    kind: "stdout".to_string(),
                    time_ms: Some(100),
                    content: Some("A".repeat(1000)),
                    exit_code: None,
                },
                ah_scenario_format::ToolExecutionEvent {
                    kind: "completion".to_string(),
                    time_ms: Some(200),
                    content: None,
                    exit_code: Some(0),
                },
            ],
        };

        manager.register_execution_data(tool_call_id.clone(), exec_data);

        // Create terminal with byte limit
        let id = manager
            .create_terminal(
                "test".to_string(),
                vec![],
                None,
                Some(100), // Limit to 100 bytes
                Some(tool_call_id),
            )
            .await
            .unwrap();

        // Get output should be truncated
        let (output, truncated, _) = manager.get_output(&id).await.unwrap();
        assert!(output.len() <= 100);
        assert!(truncated);

        manager.release_terminal(&id).await.unwrap();
    }
}
