// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event matching logic for mapping scenario events to ACP protocol messages.
//!
//! The `ScenarioAcpMatcher` maintains the universal mapping from scenario format
//! entries to expected ACP events, as documented in the specification:
//!
//! | Scenario Format Entry          | Expected ACP Event(s)                                    |
//! |--------------------------------|----------------------------------------------------------|
//! | llmResponse.assistant          | SessionUpdate::AgentMessageChunk                         |
//! | llmResponse.think              | SessionUpdate::AgentThoughtChunk                         |
//! | llmResponse.agentToolUse       | SessionUpdate::ToolCall → SessionUpdate::ToolCallUpdate  |
//! | agentToolUse (standalone)      | SessionUpdate::ToolCall → ToolCallUpdate (status flow)   |
//! | agentEdits                     | SessionUpdate::ToolCallUpdate with ToolCallContent::Diff |
//! | agentPlan                      | SessionUpdate::Plan                                      |
//! | agentPermissionRequest         | Client receives session/request_permission               |
//! | agentFileReads                 | Client receives fs/read_text_file request(s)             |
//! | agentToolUse.tool_execution    | Client receives terminal/* requests                      |
//! | setMode                        | SessionUpdate::CurrentModeUpdate                         |
//! | userCancelSession              | Client sends session/cancel → StopReason::Cancelled      |
//! | initialize                     | initialize request/response with capabilities            |
//! | sessionStart                   | session/new or session/load                              |

use crate::TestError;
use agent_client_protocol as acp;
use ah_scenario_format::{Scenario, TimelineEvent};
use anyhow::Result;
use tracing::{debug, warn};

/// Matcher that maps scenario events to expected ACP messages
pub struct ScenarioAcpMatcher {
    /// The scenario being matched
    scenario: Scenario,

    /// Current position in the timeline
    position: usize,

    /// Expected events queue (for events that may arrive out of order)
    expected_queue: Vec<ExpectedEvent>,
}

/// An expected ACP event based on scenario timeline
#[derive(Debug, Clone)]
pub enum ExpectedEvent {
    /// Initialize handshake
    Initialize {
        protocol_version: u32,
        // Note: Using the ACP SDK ClientCapabilities type from agent-client-protocol
        // The scenario format has its own ClientCapabilities which will need conversion
        _client_capabilities: String, // Placeholder for now
    },

    /// Session start (new or load)
    SessionStart {
        is_load: bool,
        session_id: Option<String>,
    },

    /// Agent message chunk
    AgentMessage { content: String },

    /// Agent thought chunk
    AgentThought { content: String },

    /// Tool call initiated
    ToolCall {
        tool_name: String,
        tool_id: Option<String>,
    },

    /// Tool call status update
    ToolCallUpdate { tool_id: String, status: String },

    /// Plan update
    Plan { entries: Vec<String> },

    /// Mode change
    ModeUpdate { mode_id: String },

    /// Permission request from agent
    PermissionRequest { tool_id: String },

    /// File read request from agent
    FileRead { path: String },

    /// Terminal operation request
    TerminalRequest { command: String },

    /// Session completion
    Complete,
}

impl ScenarioAcpMatcher {
    /// Create a new matcher for the given scenario
    pub fn new(scenario: Scenario) -> Self {
        Self {
            scenario,
            position: 0,
            expected_queue: Vec::new(),
        }
    }

    /// Get the current scenario
    pub fn scenario(&self) -> &Scenario {
        &self.scenario
    }

    /// Get the current timeline position
    pub fn position(&self) -> usize {
        self.position
    }

    /// Check if we've reached the end of the timeline
    pub fn is_complete(&self) -> bool {
        self.position >= self.scenario.timeline.len()
    }

    /// Process the next timeline event and generate expected ACP events
    ///
    /// This analyzes the scenario timeline event and populates the expected events
    /// queue based on the universal mapping from scenario format to ACP protocol.
    pub fn process_next_event(&mut self) -> Result<Vec<ExpectedEvent>> {
        if self.is_complete() {
            return Ok(Vec::new());
        }

        let event = &self.scenario.timeline[self.position];
        let mut expected = Vec::new();

        // Map scenario event to expected ACP events based on the universal mapping
        match event {
            TimelineEvent::Initialize { initialize } => {
                debug!("Expecting initialize handshake");
                expected.push(ExpectedEvent::Initialize {
                    protocol_version: initialize.protocol_version,
                    _client_capabilities: format!("{:?}", initialize.client_capabilities),
                });
            }

            TimelineEvent::SessionStart { session_start, .. } => {
                let is_load = self
                    .scenario
                    .acp
                    .as_ref()
                    .and_then(|acp| acp.capabilities.as_ref())
                    .and_then(|caps| caps.load_session)
                    .unwrap_or(false);

                debug!("Expecting session start (load={})", is_load);
                expected.push(ExpectedEvent::SessionStart {
                    is_load,
                    session_id: session_start.session_id.clone(),
                });
            }

            TimelineEvent::LlmResponse { llm_response, .. } => {
                // Process response elements
                for element in llm_response {
                    match element {
                        ah_scenario_format::ResponseElement::Think { think } => {
                            for chunk in think {
                                debug!("Expecting thought chunk: {:?}", chunk.content);
                                expected.push(ExpectedEvent::AgentThought {
                                    content: chunk.content.clone(),
                                });
                            }
                        }
                        ah_scenario_format::ResponseElement::Assistant { assistant } => {
                            for chunk in assistant {
                                debug!("Expecting message chunk: {:?}", chunk.content);
                                let content_str =
                                    ah_scenario_format::extract_text_from_content_block(
                                        &chunk.content,
                                    )
                                    .unwrap_or_default();
                                expected.push(ExpectedEvent::AgentMessage {
                                    content: content_str,
                                });
                            }
                        }
                        _ => {
                            // Handle other response elements if needed
                        }
                    }
                }
            }

            TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                debug!("Expecting tool call: {}", agent_tool_use.tool_name);
                expected.push(ExpectedEvent::ToolCall {
                    tool_name: agent_tool_use.tool_name.clone(),
                    tool_id: None, // Will be assigned by agent
                });

                // Expect tool execution flow (Pending → InProgress → Completed/Failed)
                let status = agent_tool_use.status.as_deref().unwrap_or("ok");
                let final_status = if status == "ok" {
                    "completed"
                } else {
                    "failed"
                };

                expected.push(ExpectedEvent::ToolCallUpdate {
                    tool_id: "__dynamic__".to_string(), // Will match any ID
                    status: final_status.to_string(),
                });
            }

            TimelineEvent::AgentPlan { agent_plan, .. } => {
                debug!("Expecting plan with {} entries", agent_plan.entries.len());
                let entries = agent_plan.entries.iter().map(|e| e.content.clone()).collect();

                expected.push(ExpectedEvent::Plan { entries });
            }

            TimelineEvent::SetMode { set_mode, .. } => {
                debug!("Expecting mode change to: {}", set_mode.mode_id);
                expected.push(ExpectedEvent::ModeUpdate {
                    mode_id: set_mode.mode_id.clone(),
                });
            }

            TimelineEvent::AgentPermissionRequest {
                agent_permission_request,
                ..
            } => {
                debug!("Expecting permission request");
                // The tool_call field is optional in the schema, so handle it safely
                let tool_id = agent_permission_request
                    .tool_call
                    .as_ref()
                    .and_then(|tc| {
                        // The tool_call is a serde_yaml::Value, try to extract toolCallId
                        tc.get("toolCallId").and_then(|v| v.as_str()).map(|s| s.to_string())
                    })
                    .unwrap_or_else(|| "__unknown__".to_string());

                expected.push(ExpectedEvent::PermissionRequest { tool_id });
            }

            TimelineEvent::AgentFileReads {
                agent_file_reads, ..
            } => {
                for file in &agent_file_reads.files {
                    debug!("Expecting file read: {}", file.path);
                    expected.push(ExpectedEvent::FileRead {
                        path: file.path.clone(),
                    });
                }
            }

            TimelineEvent::Complete { .. } => {
                debug!("Expecting scenario completion");
                expected.push(ExpectedEvent::Complete);
            }

            // Control events don't map to ACP messages
            TimelineEvent::AdvanceMs { .. }
            | TimelineEvent::Screenshot { .. }
            | TimelineEvent::Assert { .. }
            | TimelineEvent::Log { .. }
            | TimelineEvent::Status { .. }
            | TimelineEvent::Merge { .. } => {
                debug!("Skipping control event (not ACP-visible)");
            }

            // User events are client-initiated, not matched from agent
            TimelineEvent::UserInputs { .. } | TimelineEvent::UserCancelSession { .. } => {
                debug!("Skipping user event (client-initiated)");
            }

            // Agent edits are handled separately
            TimelineEvent::AgentEdits { .. } => {
                debug!("Skipping AgentEdits (handled in ToolCallUpdate)");
            }

            // Set model is unstable
            TimelineEvent::SetModel { .. } => {
                debug!("Skipping SetModel (unstable feature)");
            }
        }

        self.position += 1;
        self.expected_queue.extend(expected.clone());

        Ok(expected)
    }

    /// Match a received ACP session update against expected events
    pub fn match_session_update(&mut self, update: &acp::SessionUpdate) -> Result<(), TestError> {
        debug!("Matching session update: {:?}", update);

        match update {
            acp::SessionUpdate::AgentMessageChunk { content } => self.match_message_chunk(content),

            acp::SessionUpdate::AgentThoughtChunk { content } => self.match_thought_chunk(content),

            acp::SessionUpdate::ToolCall { .. } => self.match_tool_call(),

            acp::SessionUpdate::ToolCallUpdate { .. } => self.match_tool_call_update(),

            acp::SessionUpdate::Plan(plan) => self.match_plan(plan.entries.len()),

            acp::SessionUpdate::CurrentModeUpdate { current_mode_id } => {
                self.match_mode_update(current_mode_id.0.as_ref())
            }

            _ => {
                warn!("Unhandled session update type: {:?}", update);
                Ok(())
            }
        }
    }

    /// Match an agent message chunk
    fn match_message_chunk(&mut self, _content: &acp::ContentBlock) -> Result<(), TestError> {
        // Find matching expected message in queue
        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedEvent::AgentMessage { .. }));

        if let Some(pos) = pos {
            let _expected = self.expected_queue.remove(pos);
            debug!("Matched agent message chunk");
            Ok(())
        } else {
            Err(TestError::EventMismatch {
                expected: "AgentMessage".to_string(),
                actual: "no matching event in queue".to_string(),
            })
        }
    }

    /// Match an agent thought chunk
    fn match_thought_chunk(&mut self, _content: &acp::ContentBlock) -> Result<(), TestError> {
        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedEvent::AgentThought { .. }));

        if let Some(pos) = pos {
            let _expected = self.expected_queue.remove(pos);
            debug!("Matched agent thought chunk");
            Ok(())
        } else {
            Err(TestError::EventMismatch {
                expected: "AgentThought".to_string(),
                actual: "no matching event in queue".to_string(),
            })
        }
    }

    /// Match a tool call
    fn match_tool_call(&mut self) -> Result<(), TestError> {
        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedEvent::ToolCall { .. }));

        if let Some(pos) = pos {
            let _expected = self.expected_queue.remove(pos);
            debug!("Matched tool call");
            Ok(())
        } else {
            Err(TestError::EventMismatch {
                expected: "ToolCall".to_string(),
                actual: "unexpected tool call".to_string(),
            })
        }
    }

    /// Match a tool call update
    fn match_tool_call_update(&mut self) -> Result<(), TestError> {
        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedEvent::ToolCallUpdate { .. }));

        if let Some(pos) = pos {
            let _expected = self.expected_queue.remove(pos);
            debug!("Matched tool call update");
            Ok(())
        } else {
            // Tool updates might be optional progress notifications
            debug!("Received tool update (not strictly required by scenario)");
            Ok(())
        }
    }

    /// Match a plan update
    fn match_plan(&mut self, entry_count: usize) -> Result<(), TestError> {
        let pos = self.expected_queue.iter().position(|e| matches!(e, ExpectedEvent::Plan { .. }));

        if let Some(pos) = pos {
            let _expected = self.expected_queue.remove(pos);
            debug!("Matched plan with {} entries", entry_count);
            Ok(())
        } else {
            Err(TestError::EventMismatch {
                expected: "Plan".to_string(),
                actual: "no matching event in queue".to_string(),
            })
        }
    }

    /// Match a mode update
    fn match_mode_update(&mut self, mode_id: &str) -> Result<(), TestError> {
        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedEvent::ModeUpdate { .. }));

        if let Some(pos) = pos {
            let _expected = self.expected_queue.remove(pos);
            debug!("Matched mode update to: {}", mode_id);
            Ok(())
        } else {
            Err(TestError::EventMismatch {
                expected: "ModeUpdate".to_string(),
                actual: format!("unexpected mode: {}", mode_id),
            })
        }
    }

    /// Generate diagnostic report of matching status
    pub fn diagnostic_report(&self) -> String {
        let mut report = String::new();
        report.push_str(&format!(
            "Timeline position: {}/{}\n",
            self.position,
            self.scenario.timeline.len()
        ));
        report.push_str(&format!(
            "Expected events in queue: {}\n",
            self.expected_queue.len()
        ));

        if !self.expected_queue.is_empty() {
            report.push_str("\nUnmatched expected events:\n");
            for (i, event) in self.expected_queue.iter().enumerate() {
                report.push_str(&format!("  {}: {:?}\n", i + 1, event));
            }
        }

        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_matcher_creation() {
        let scenario = Scenario {
            name: "test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            timeline: vec![],
            expect: None,
        };

        let matcher = ScenarioAcpMatcher::new(scenario);
        assert_eq!(matcher.position(), 0);
        assert!(matcher.is_complete());
    }
}
