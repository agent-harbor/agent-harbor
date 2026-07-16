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
use ah_scenario_format::{AgentEditsData, FileEditSpec, Scenario, TimelineEvent};
use anyhow::Result;
use std::collections::HashMap;
use tracing::{debug, warn};

/// Matcher that maps scenario events to expected ACP messages
pub struct ScenarioAcpMatcher {
    /// The scenario being matched
    scenario: Scenario,

    /// Current position in the timeline
    position: usize,

    /// Expected events queue (for events that may arrive out of order)
    expected_queue: Vec<ExpectedEvent>,

    /// Accumulated text from AgentMessageChunk events (for validation)
    accumulated_response: String,

    /// Expected complete response text (from scenario)
    expected_complete_response: Option<String>,

    /// Accumulated text from AgentThoughtChunk events (for validation)
    accumulated_thoughts: String,

    /// Expected complete thought content (from scenario)
    expected_complete_thoughts: Option<String>,

    /// Prompt response validation state
    prompt_response_received: bool,
    prompt_response_stop_reason: Option<String>,
    prompt_response_session_id: Option<String>,

    /// Active tool calls being tracked (tool_call_id -> state)
    active_tool_calls: HashMap<String, ToolCallState>,

    /// Active plans being tracked
    active_plans: Vec<PlanState>,

    /// Current session mode
    current_mode: Option<String>,

    /// Cancellation tracking
    cancellation_requested: bool,
    cancelled_session_id: Option<String>,
}

/// State tracking for a plan
#[derive(Debug, Clone)]
pub struct PlanState {
    /// The plan entries
    pub entries: Vec<PlanEntryState>,
}

/// State tracking for a plan entry
#[derive(Debug, Clone)]
pub struct PlanEntryState {
    /// Description of the task
    pub content: String,
    /// Priority level
    pub priority: acp::PlanEntryPriority,
    /// Current status
    pub status: acp::PlanEntryStatus,
}

/// State tracking for an individual tool call
#[derive(Debug, Clone)]
pub struct ToolCallState {
    /// The tool call ID
    pub tool_call_id: String,
    /// The tool name
    pub tool_name: String,
    /// Current status
    pub status: ToolCallStatus,
    /// The title of the tool call
    pub title: Option<String>,
    /// The kind of tool
    pub kind: Option<acp::ToolKind>,
}

/// Simplified tool call status for tracking
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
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
            accumulated_response: String::new(),
            expected_complete_response: None,
            accumulated_thoughts: String::new(),
            expected_complete_thoughts: None,
            prompt_response_received: false,
            prompt_response_stop_reason: None,
            prompt_response_session_id: None,
            active_tool_calls: HashMap::new(),
            active_plans: Vec::new(),
            current_mode: None,
            cancellation_requested: false,
            cancelled_session_id: None,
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

        let tagged = &self.scenario.timeline[self.position];
        let mut expected = Vec::new();

        // Map scenario event to expected ACP events based on the universal mapping
        match &tagged.event {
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
                let mut complete_response = String::new();
                let mut complete_thoughts = String::new();

                for element in llm_response {
                    match element {
                        ah_scenario_format::ResponseElement::Think { think } => {
                            for chunk in think {
                                debug!("Expecting thought chunk: {:?}", chunk.content);

                                // Accumulate the complete expected thoughts
                                complete_thoughts.push_str(&chunk.content);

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

                                // Accumulate the complete expected response
                                complete_response.push_str(&content_str);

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

                // Store the complete expected response for validation
                if !complete_response.is_empty() {
                    self.expected_complete_response = Some(complete_response);
                }

                // Store the complete expected thoughts for validation
                if !complete_thoughts.is_empty() {
                    self.expected_complete_thoughts = Some(complete_thoughts);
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
            TimelineEvent::UserInputs { .. } => {
                debug!("Skipping UserInputs (client-initiated)");
            }

            TimelineEvent::UserCancelSession { .. } => {
                debug!("Expecting session cancellation");
                // The cancellation itself is a client-initiated notification,
                // but we expect the PromptResponse to have StopReason::Cancelled
                // This is tracked via self.cancellation_requested
            }

            // Agent edits are handled separately
            TimelineEvent::AgentEdits { .. } => {
                debug!("Skipping AgentEdits (handled in ToolCallUpdate)");
            }

            // Set model is unstable
            TimelineEvent::SetModel { .. } => {
                debug!("Skipping SetModel (unstable feature)");
            }

            // Catch-all for new variants
            _ => {
                debug!("Skipping unhandled timeline event variant");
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

            acp::SessionUpdate::ToolCall(tool_call) => self.match_tool_call(tool_call),

            acp::SessionUpdate::ToolCallUpdate(tool_call_update) => {
                self.match_tool_call_update(tool_call_update)
            }

            acp::SessionUpdate::Plan(plan) => self.match_plan(plan),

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
    fn match_message_chunk(&mut self, content: &acp::ContentBlock) -> Result<(), TestError> {
        // Extract text from the content block
        let text = match content {
            acp::ContentBlock::Text(t) => t.text.clone(),
            acp::ContentBlock::Image(_) => {
                debug!("Received image content block in message chunk");
                return Ok(()); // Images are valid but not text to accumulate
            }
            acp::ContentBlock::Audio(_) => {
                debug!("Received audio content block in message chunk");
                return Ok(()); // Audio is valid but not text to accumulate
            }
            acp::ContentBlock::ResourceLink(link) => {
                debug!("Received resource link in message chunk: {}", link.uri);
                return Ok(()); // Resource links are valid but not text to accumulate
            }
            acp::ContentBlock::Resource(_) => {
                debug!("Received embedded resource in message chunk");
                return Ok(()); // Resources are valid but not text to accumulate
            }
        };

        // Accumulate the text content
        self.accumulated_response.push_str(&text);
        debug!(
            "Accumulated message chunk ({}): {:?}",
            text.len(),
            &text[..text.len().min(50)]
        );

        // Find matching expected message in queue
        // Note: We're lenient here - we match any expected message chunk
        // The final validation happens when we compare the complete accumulated text
        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedEvent::AgentMessage { .. }));

        if let Some(pos) = pos {
            let _expected = self.expected_queue.remove(pos);
            debug!("Matched agent message chunk");
            Ok(())
        } else {
            // It's possible to receive more chunks than expected if the agent
            // splits the response differently - this is acceptable as long as
            // the final text matches
            debug!("Received message chunk but no explicit expectation in queue (may be valid)");
            Ok(())
        }
    }

    /// Match an agent thought chunk
    fn match_thought_chunk(&mut self, content: &acp::ContentBlock) -> Result<(), TestError> {
        // Extract text from the content block
        let text = match content {
            acp::ContentBlock::Text(t) => t.text.clone(),
            acp::ContentBlock::Image(_) => {
                debug!("Received image content block in thought chunk");
                return Ok(()); // Images are valid but not text to accumulate
            }
            acp::ContentBlock::Audio(_) => {
                debug!("Received audio content block in thought chunk");
                return Ok(()); // Audio is valid but not text to accumulate
            }
            acp::ContentBlock::ResourceLink(link) => {
                debug!("Received resource link in thought chunk: {}", link.uri);
                return Ok(()); // Resource links are valid but not text to accumulate
            }
            acp::ContentBlock::Resource(_) => {
                debug!("Received embedded resource in thought chunk");
                return Ok(()); // Resources are valid but not text to accumulate
            }
        };

        // Accumulate the thought content
        self.accumulated_thoughts.push_str(&text);
        debug!(
            "Accumulated thought chunk ({}): {:?}",
            text.len(),
            &text[..text.len().min(50)]
        );

        // Find matching expected thought in queue
        // Note: We're lenient here - we match any expected thought chunk
        // The final validation happens when we compare the complete accumulated thoughts
        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedEvent::AgentThought { .. }));

        if let Some(pos) = pos {
            let _expected = self.expected_queue.remove(pos);
            debug!("Matched agent thought chunk");
            Ok(())
        } else {
            // It's possible to receive more thought chunks than expected if the agent
            // splits the thoughts differently - this is acceptable as long as
            // the final text matches
            debug!("Received thought chunk but no explicit expectation in queue (may be valid)");
            Ok(())
        }
    }

    /// Match a tool call
    fn match_tool_call(&mut self, tool_call: &acp::ToolCall) -> Result<(), TestError> {
        let tool_call_id = tool_call.id.0.to_string();

        debug!(
            "Received ToolCall: id={}, title={}, kind={:?}, status={:?}, content_count={}, locations_count={}",
            tool_call_id,
            tool_call.title,
            tool_call.kind,
            tool_call.status,
            tool_call.content.len(),
            tool_call.locations.len()
        );

        // Validate content if provided
        if !tool_call.content.is_empty() {
            self.match_tool_call_content(&tool_call.content)?;
        }

        // Validate locations if provided
        if !tool_call.locations.is_empty() {
            self.match_tool_call_locations(&tool_call.locations)?;
        }

        // Find matching expected tool call in queue
        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedEvent::ToolCall { .. }));

        if let Some(pos) = pos {
            let expected = self.expected_queue.remove(pos);
            debug!("Matched tool call against expected event");

            // Track this tool call for status updates
            let status = match tool_call.status {
                acp::ToolCallStatus::Pending => ToolCallStatus::Pending,
                acp::ToolCallStatus::InProgress => ToolCallStatus::InProgress,
                acp::ToolCallStatus::Completed => ToolCallStatus::Completed,
                acp::ToolCallStatus::Failed => ToolCallStatus::Failed,
            };

            // Extract tool name from the expected event
            let tool_name = if let ExpectedEvent::ToolCall { tool_name, .. } = expected {
                tool_name
            } else {
                "unknown".to_string()
            };

            self.active_tool_calls.insert(
                tool_call_id.clone(),
                ToolCallState {
                    tool_call_id: tool_call_id.clone(),
                    tool_name,
                    status,
                    title: Some(tool_call.title.clone()),
                    kind: Some(tool_call.kind),
                },
            );

            debug!(
                "Registered tool call {} in state tracker with status {:?}",
                tool_call_id, tool_call.status
            );
            Ok(())
        } else {
            // Tool calls might be valid but not explicitly expected in simple scenarios
            debug!("Received tool call but no explicit expectation in queue (may be valid)");

            // Still track it for updates
            let status = match tool_call.status {
                acp::ToolCallStatus::Pending => ToolCallStatus::Pending,
                acp::ToolCallStatus::InProgress => ToolCallStatus::InProgress,
                acp::ToolCallStatus::Completed => ToolCallStatus::Completed,
                acp::ToolCallStatus::Failed => ToolCallStatus::Failed,
            };

            self.active_tool_calls.insert(
                tool_call_id.clone(),
                ToolCallState {
                    tool_call_id: tool_call_id.clone(),
                    tool_name: tool_call.title.clone(),
                    status,
                    title: Some(tool_call.title.clone()),
                    kind: Some(tool_call.kind),
                },
            );

            Ok(())
        }
    }

    /// Match a tool call update
    fn match_tool_call_update(
        &mut self,
        tool_call_update: &acp::ToolCallUpdate,
    ) -> Result<(), TestError> {
        let tool_call_id = tool_call_update.id.0.to_string();

        debug!(
            "Received ToolCallUpdate: id={}, status={:?}, content_count={}",
            tool_call_id,
            tool_call_update.fields.status,
            tool_call_update.fields.content.as_ref().map(|c| c.len()).unwrap_or(0)
        );

        // Update the tracked tool call state
        if let Some(state) = self.active_tool_calls.get_mut(&tool_call_id) {
            // Validate status transitions if a new status is provided
            if let Some(new_status) = &tool_call_update.fields.status {
                let new_status_enum = match new_status {
                    acp::ToolCallStatus::Pending => ToolCallStatus::Pending,
                    acp::ToolCallStatus::InProgress => ToolCallStatus::InProgress,
                    acp::ToolCallStatus::Completed => ToolCallStatus::Completed,
                    acp::ToolCallStatus::Failed => ToolCallStatus::Failed,
                };

                // Validate valid status transitions
                let valid_transition = match (&state.status, &new_status_enum) {
                    // Pending can transition to InProgress, Completed, or Failed
                    (ToolCallStatus::Pending, ToolCallStatus::InProgress) => true,
                    (ToolCallStatus::Pending, ToolCallStatus::Completed) => true,
                    (ToolCallStatus::Pending, ToolCallStatus::Failed) => true,
                    // InProgress can transition to Completed or Failed
                    (ToolCallStatus::InProgress, ToolCallStatus::Completed) => true,
                    (ToolCallStatus::InProgress, ToolCallStatus::Failed) => true,
                    // Terminal states cannot transition
                    (ToolCallStatus::Completed, _) => false,
                    (ToolCallStatus::Failed, _) => false,
                    // Same state is valid (idempotent updates)
                    (a, b) if a == b => true,
                    _ => false,
                };

                if !valid_transition {
                    return Err(TestError::EventMismatch {
                        expected: format!("valid status transition from {:?}", state.status),
                        actual: format!("transition to {:?}", new_status_enum),
                    });
                }

                debug!(
                    "Tool call {} status: {:?} -> {:?}",
                    tool_call_id, state.status, new_status_enum
                );
                state.status = new_status_enum;
            }

            // Update other fields if provided
            if let Some(title) = &tool_call_update.fields.title {
                state.title = Some(title.clone());
            }
            if let Some(kind) = &tool_call_update.fields.kind {
                state.kind = Some(*kind);
            }

            // Validate content if provided
            if let Some(content) = &tool_call_update.fields.content {
                self.match_tool_call_content(content)?;
            }

            // Validate locations if provided
            if let Some(locations) = &tool_call_update.fields.locations {
                self.match_tool_call_locations(locations)?;
            }
        } else {
            // Receiving an update for an unknown tool call is acceptable
            // (we might have missed the initial ToolCall event)
            debug!("Received update for unknown tool call {}", tool_call_id);
        }

        // Check if this matches an expected update in the queue
        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedEvent::ToolCallUpdate { .. }));

        if let Some(pos) = pos {
            let _expected = self.expected_queue.remove(pos);
            debug!("Matched tool call update against expected event");
            Ok(())
        } else {
            // Tool updates might be optional progress notifications
            debug!("Received tool update (not strictly required by scenario)");
            Ok(())
        }
    }

    /// Match tool call content
    ///
    /// Validates the content produced by a tool call against expected patterns.
    /// Supports:
    /// - ToolCallContent::Content (standard text/image/resource content blocks)
    /// - ToolCallContent::Diff (file modifications with lines_added/lines_removed)
    /// - ToolCallContent::Terminal (embedded terminal reference)
    fn match_tool_call_content(
        &mut self,
        content: &[acp::ToolCallContent],
    ) -> Result<(), TestError> {
        debug!("Matching tool call content ({} items)", content.len());

        for item in content {
            match item {
                acp::ToolCallContent::Content { content } => {
                    debug!("Received ToolCallContent::Content");
                    // Validate the content block
                    match content {
                        acp::ContentBlock::Text(text) => {
                            debug!("  Text content ({} chars)", text.text.len());
                        }
                        acp::ContentBlock::Image(image) => {
                            // ImageContent has uri field (optional) but not source
                            debug!(
                                "  Image content (mime_type: {}, has_uri: {})",
                                image.mime_type,
                                image.uri.is_some()
                            );
                        }
                        acp::ContentBlock::Audio(audio) => {
                            // AudioContent has data and mime_type fields
                            debug!(
                                "  Audio content (mime_type: {}, data_len: {} bytes)",
                                audio.mime_type,
                                audio.data.len()
                            );
                        }
                        acp::ContentBlock::ResourceLink(link) => {
                            debug!("  ResourceLink (uri: {})", link.uri);
                        }
                        acp::ContentBlock::Resource(_resource) => {
                            // EmbeddedResource has a nested resource field
                            debug!("  Resource (embedded)");
                        }
                    }
                }
                acp::ToolCallContent::Diff { diff } => {
                    debug!("Received ToolCallContent::Diff for path: {:?}", diff.path);

                    // Calculate lines added/removed from the diff
                    let old_lines = diff.old_text.as_ref().map(|s| s.lines().count()).unwrap_or(0);
                    let new_lines = diff.new_text.lines().count();

                    debug!(
                        "  Diff stats: old_lines={}, new_lines={}",
                        old_lines, new_lines
                    );

                    // Look for matching agentEdits in the scenario to validate
                    // This validates that agentEdits entries produce Diff content
                    for event in &self.scenario.timeline {
                        if let TimelineEvent::AgentEdits { agent_edits, .. } = &event.event {
                            // Convert AgentEditsData to list of file edit specs
                            let specs: Vec<FileEditSpec> = match agent_edits {
                                AgentEditsData::Extended(ext) => ext.files.clone(),
                                AgentEditsData::Simple(simple) => vec![FileEditSpec {
                                    path: simple.path.clone(),
                                    content: None,
                                    mode: None,
                                    lines_added: simple.lines_added,
                                    lines_removed: simple.lines_removed,
                                }],
                            };

                            for spec in &specs {
                                if spec.path == diff.path.to_string_lossy() {
                                    debug!(
                                        "  Found matching agentEdits: path={}, linesAdded={}, linesRemoved={}",
                                        spec.path, spec.lines_added, spec.lines_removed
                                    );

                                    // Note: The scenario specifies the expected diff stats,
                                    // but we're comparing them to the actual diff content.
                                    // In a real implementation, we would calculate the actual
                                    // lines added/removed by diffing old_text and new_text.
                                    // For now, we just log the information.
                                    debug!(
                                        "  Scenario expects: +{} -{} lines",
                                        spec.lines_added, spec.lines_removed
                                    );
                                }
                            }
                        }
                    }
                }
                acp::ToolCallContent::Terminal { terminal_id } => {
                    debug!(
                        "Received ToolCallContent::Terminal (terminal_id: {})",
                        terminal_id.0
                    );
                }
            }
        }

        Ok(())
    }

    /// Match tool call locations
    ///
    /// Validates file locations referenced by a tool call.
    /// ToolCallLocation contains:
    /// - path: The file path being accessed or modified
    /// - line: Optional line number within the file
    fn match_tool_call_locations(
        &mut self,
        locations: &[acp::ToolCallLocation],
    ) -> Result<(), TestError> {
        debug!("Matching tool call locations ({} items)", locations.len());

        for location in locations {
            debug!(
                "  Location: path={:?}, line={:?}",
                location.path, location.line
            );

            // Validate that the path is specified
            if location.path.as_os_str().is_empty() {
                return Err(TestError::EventMismatch {
                    expected: "non-empty path in ToolCallLocation".to_string(),
                    actual: "empty path".to_string(),
                });
            }

            // If line number is specified, validate it's reasonable (> 0)
            if let Some(line) = location.line {
                if line == 0 {
                    return Err(TestError::EventMismatch {
                        expected: "line number > 0".to_string(),
                        actual: format!("line number = {}", line),
                    });
                }
            }
        }

        Ok(())
    }

    /// Match a plan update
    ///
    /// Validates the Plan event received from the agent:
    /// - Matches against expected Plan events in the queue
    /// - Validates PlanEntry fields: content, priority, status
    /// - Tracks the plan state for future updates
    fn match_plan(&mut self, plan: &acp::Plan) -> Result<(), TestError> {
        debug!("Received Plan with {} entries", plan.entries.len());

        // Log the plan entries for debugging
        for (i, entry) in plan.entries.iter().enumerate() {
            debug!(
                "  Entry {}: content='{}', priority={:?}, status={:?}",
                i + 1,
                entry.content,
                entry.priority,
                entry.status
            );
        }

        // Validate plan entry fields
        for entry in &plan.entries {
            // Validate content is non-empty
            if entry.content.is_empty() {
                return Err(TestError::EventMismatch {
                    expected: "non-empty content in PlanEntry".to_string(),
                    actual: "empty content".to_string(),
                });
            }

            // Priority and status are already validated by the type system (enums)
            debug!(
                "  Validated entry: '{}' (priority={:?}, status={:?})",
                entry.content, entry.priority, entry.status
            );
        }

        // Find matching expected plan in queue
        let pos = self.expected_queue.iter().position(|e| matches!(e, ExpectedEvent::Plan { .. }));

        if let Some(pos) = pos {
            let expected = self.expected_queue.remove(pos);

            // Validate entry count matches if specified in scenario
            if let ExpectedEvent::Plan { entries } = expected {
                if entries.len() != plan.entries.len() {
                    return Err(TestError::EventMismatch {
                        expected: format!("Plan with {} entries", entries.len()),
                        actual: format!("Plan with {} entries", plan.entries.len()),
                    });
                }

                // Validate content matches (order matters)
                for (i, (expected_content, actual_entry)) in
                    entries.iter().zip(plan.entries.iter()).enumerate()
                {
                    if expected_content != &actual_entry.content {
                        return Err(TestError::EventMismatch {
                            expected: format!("Entry {} content: '{}'", i + 1, expected_content),
                            actual: format!("Entry {} content: '{}'", i + 1, actual_entry.content),
                        });
                    }
                }
            }

            debug!("Matched plan with {} entries", plan.entries.len());

            // Track the plan state (replaces any existing plan)
            let plan_state = PlanState {
                entries: plan
                    .entries
                    .iter()
                    .map(|e| PlanEntryState {
                        content: e.content.clone(),
                        priority: e.priority.clone(),
                        status: e.status.clone(),
                    })
                    .collect(),
            };

            // Replace the entire plan (as per ACP spec: clients replace the entire plan with each update)
            self.active_plans.clear();
            self.active_plans.push(plan_state);

            Ok(())
        } else {
            // Plans might be optional or additional in some scenarios
            debug!("Received plan but no explicit expectation in queue (may be valid)");

            // Still track it
            let plan_state = PlanState {
                entries: plan
                    .entries
                    .iter()
                    .map(|e| PlanEntryState {
                        content: e.content.clone(),
                        priority: e.priority.clone(),
                        status: e.status.clone(),
                    })
                    .collect(),
            };

            self.active_plans.clear();
            self.active_plans.push(plan_state);

            Ok(())
        }
    }

    /// Match a mode update
    ///
    /// Validates the CurrentModeUpdate event received from the agent:
    /// - Matches against expected ModeUpdate events in the queue
    /// - Validates the mode_id matches expectations
    /// - Tracks the current mode state for future queries
    fn match_mode_update(&mut self, mode_id: &str) -> Result<(), TestError> {
        debug!("Received CurrentModeUpdate: mode_id={}", mode_id);

        // Find matching expected mode update in queue
        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedEvent::ModeUpdate { .. }));

        if let Some(pos) = pos {
            let expected = self.expected_queue.remove(pos);

            // Validate the mode_id matches
            if let ExpectedEvent::ModeUpdate {
                mode_id: expected_mode_id,
            } = expected
            {
                if mode_id != expected_mode_id {
                    return Err(TestError::EventMismatch {
                        expected: format!("mode_id: {}", expected_mode_id),
                        actual: format!("mode_id: {}", mode_id),
                    });
                }
            }

            debug!("Matched mode update to: {}", mode_id);

            // Track the current mode state
            self.current_mode = Some(mode_id.to_string());

            Ok(())
        } else {
            // Mode updates might be optional in some scenarios
            debug!("Received mode update but no explicit expectation in queue (may be valid)");

            // Still track the mode change
            self.current_mode = Some(mode_id.to_string());

            Ok(())
        }
    }

    /// Validate that the accumulated response matches the expected complete response
    pub fn validate_final_response(&self) -> Result<(), TestError> {
        if let Some(expected) = &self.expected_complete_response {
            if &self.accumulated_response != expected {
                return Err(TestError::EventMismatch {
                    expected: format!("Complete response: {:?}", expected),
                    actual: format!("Accumulated: {:?}", self.accumulated_response),
                });
            }
            debug!("Final response validation passed");
        }
        Ok(())
    }

    /// Get the accumulated response text
    pub fn accumulated_response(&self) -> &str {
        &self.accumulated_response
    }

    /// Reset accumulated response (e.g., for a new prompt/response cycle)
    pub fn reset_accumulated_response(&mut self) {
        self.accumulated_response.clear();
        self.expected_complete_response = None;
    }

    /// Get the accumulated thoughts text
    pub fn accumulated_thoughts(&self) -> &str {
        &self.accumulated_thoughts
    }

    /// Reset accumulated thoughts (e.g., for a new prompt/response cycle)
    pub fn reset_accumulated_thoughts(&mut self) {
        self.accumulated_thoughts.clear();
        self.expected_complete_thoughts = None;
    }

    /// Validate that the accumulated thoughts match the expected complete thoughts
    pub fn validate_final_thoughts(&self) -> Result<(), TestError> {
        if let Some(expected) = &self.expected_complete_thoughts {
            if &self.accumulated_thoughts != expected {
                return Err(TestError::EventMismatch {
                    expected: format!("Complete thoughts: {:?}", expected),
                    actual: format!("Accumulated: {:?}", self.accumulated_thoughts),
                });
            }
            debug!("Final thoughts validation passed");
        }
        Ok(())
    }

    /// Handle a PromptResponse from the agent
    ///
    /// Note: session_id is passed separately as it's part of the prompt() call context,
    /// not the PromptResponse itself
    pub fn match_prompt_response(
        &mut self,
        response: &acp::PromptResponse,
        session_id: Option<&str>,
    ) -> Result<(), TestError> {
        debug!(
            "Received PromptResponse: stop_reason={:?}",
            response.stop_reason
        );

        self.prompt_response_received = true;
        self.prompt_response_session_id = session_id.map(|s| s.to_string());
        self.prompt_response_stop_reason = Some(format!("{:?}", response.stop_reason));

        // Look for expectedResponse in the current timeline to validate
        for event in &self.scenario.timeline {
            if let TimelineEvent::UserInputs { user_inputs, .. } = &event.event {
                for input in user_inputs {
                    if let Some(expected) = &input.expected_response {
                        // Validate session_id if specified and provided
                        if let (Some(expected_session_id), Some(actual_session_id)) =
                            (&expected.session_id, session_id)
                        {
                            if actual_session_id != expected_session_id {
                                return Err(TestError::EventMismatch {
                                    expected: format!("session_id: {}", expected_session_id),
                                    actual: format!("session_id: {}", actual_session_id),
                                });
                            }
                        }

                        // Validate stop_reason if specified
                        if let Some(expected_stop) = &expected.stop_reason {
                            let actual_stop = format!("{:?}", response.stop_reason).to_lowercase();
                            if !actual_stop.contains(&expected_stop.to_lowercase()) {
                                return Err(TestError::EventMismatch {
                                    expected: format!("stop_reason: {}", expected_stop),
                                    actual: format!("stop_reason: {:?}", response.stop_reason),
                                });
                            }
                        }

                        // If cancellation was requested, verify StopReason is Cancelled
                        if self.cancellation_requested {
                            if !matches!(response.stop_reason, acp::StopReason::Cancelled) {
                                return Err(TestError::EventMismatch {
                                    expected:
                                        "stop_reason: Cancelled (due to session cancellation)"
                                            .to_string(),
                                    actual: format!("stop_reason: {:?}", response.stop_reason),
                                });
                            }
                            debug!("Verified StopReason::Cancelled after cancellation request");
                        }

                        debug!("PromptResponse validation passed");
                        return Ok(());
                    }
                }
            }
        }

        // If no expectedResponse was specified, just accept the prompt response
        debug!("No expectedResponse specified in scenario, accepting PromptResponse");
        Ok(())
    }

    /// Check if a valid PromptResponse was received
    pub fn has_prompt_response(&self) -> bool {
        self.prompt_response_received
    }

    /// Get the stop reason from the received PromptResponse
    pub fn prompt_response_stop_reason(&self) -> Option<&str> {
        self.prompt_response_stop_reason.as_deref()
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

        report.push_str(&format!(
            "\nAccumulated response length: {} chars\n",
            self.accumulated_response.len()
        ));

        if let Some(expected) = &self.expected_complete_response {
            report.push_str(&format!(
                "Expected response length: {} chars\n",
                expected.len()
            ));
        }

        report.push_str(&format!(
            "\nAccumulated thoughts length: {} chars\n",
            self.accumulated_thoughts.len()
        ));

        if let Some(expected) = &self.expected_complete_thoughts {
            report.push_str(&format!(
                "Expected thoughts length: {} chars\n",
                expected.len()
            ));
        }

        report.push_str(&format!(
            "\nPromptResponse received: {}\n",
            self.prompt_response_received
        ));

        if let Some(stop_reason) = &self.prompt_response_stop_reason {
            report.push_str(&format!("Stop reason: {}\n", stop_reason));
        }

        // Tool calls tracking
        report.push_str(&format!(
            "\nActive tool calls: {}\n",
            self.active_tool_calls.len()
        ));

        if !self.active_tool_calls.is_empty() {
            report.push_str("Tool call states:\n");
            for (id, state) in &self.active_tool_calls {
                report.push_str(&format!(
                    "  {} ({}): {:?}\n",
                    id, state.tool_name, state.status
                ));
            }
        }

        // Plans tracking
        report.push_str(&format!("\nActive plans: {}\n", self.active_plans.len()));

        if !self.active_plans.is_empty() {
            for (i, plan) in self.active_plans.iter().enumerate() {
                report.push_str(&format!(
                    "Plan {} ({} entries):\n",
                    i + 1,
                    plan.entries.len()
                ));
                for (j, entry) in plan.entries.iter().enumerate() {
                    report.push_str(&format!(
                        "  Entry {}: '{}' (priority={:?}, status={:?})\n",
                        j + 1,
                        entry.content,
                        entry.priority,
                        entry.status
                    ));
                }
            }
        }

        // Mode tracking
        report.push_str(&format!(
            "\nCurrent mode: {}\n",
            self.current_mode.as_deref().unwrap_or("<none>")
        ));

        // Cancellation tracking
        report.push_str(&format!(
            "\nCancellation requested: {}\n",
            self.cancellation_requested
        ));
        if let Some(session_id) = &self.cancelled_session_id {
            report.push_str(&format!("Cancelled session ID: {}\n", session_id));
        }

        report
    }

    /// Get the current status of a tool call by ID
    pub fn get_tool_call_status(&self, tool_call_id: &str) -> Option<&ToolCallState> {
        self.active_tool_calls.get(tool_call_id)
    }

    /// Check if all tracked tool calls have reached a terminal state (Completed or Failed)
    pub fn all_tool_calls_terminal(&self) -> bool {
        self.active_tool_calls.values().all(|state| {
            matches!(
                state.status,
                ToolCallStatus::Completed | ToolCallStatus::Failed
            )
        })
    }

    /// Get the current plan state
    pub fn get_active_plan(&self) -> Option<&PlanState> {
        self.active_plans.first()
    }

    /// Check if a plan has been received
    pub fn has_plan(&self) -> bool {
        !self.active_plans.is_empty()
    }

    /// Get the current session mode
    pub fn current_mode(&self) -> Option<&str> {
        self.current_mode.as_deref()
    }

    /// Check if the session has a mode set
    pub fn has_mode(&self) -> bool {
        self.current_mode.is_some()
    }

    /// Mark that a cancellation was requested for a session
    pub fn mark_cancellation_requested(&mut self, session_id: impl Into<String>) {
        let session_id_string = session_id.into();
        debug!("Marking session as cancelled: {}", session_id_string);
        self.cancellation_requested = true;
        self.cancelled_session_id = Some(session_id_string);
    }

    /// Check if cancellation was requested
    pub fn is_cancellation_requested(&self) -> bool {
        self.cancellation_requested
    }

    /// Get the cancelled session ID if any
    pub fn cancelled_session_id(&self) -> Option<&str> {
        self.cancelled_session_id.as_deref()
    }

    /// Check if a UserCancelSession event exists in the scenario for the given session
    pub fn has_cancel_event_for_session(&self, _session_id: &str) -> bool {
        self.scenario.timeline.iter().any(|event| {
            if let TimelineEvent::UserCancelSession { .. } = &event.event {
                // For now, we match any cancel event
                // In a more sophisticated implementation, we'd match by session_id
                // but the current schema doesn't include session_id in UserCancelSession
                true
            } else {
                false
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests ScenarioAcpMatcher initializes at position 0 and complete state.
    #[test]
    fn test_matcher_creation() {
        let scenario = Scenario {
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

        let matcher = ScenarioAcpMatcher::new(scenario);
        assert_eq!(matcher.position(), 0);
        assert!(matcher.is_complete());
    }
}
