// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TestEvent Matcher for validating protocol-agnostic events against scenarios.
//!
//! This module provides the `TestEventMatcher` which maps scenario timeline events
//! to expected `TestEvent` instances, enabling unified validation across different
//! harness implementations (ACP Client, LocalTaskManager, REST API).
//!
//! # Architecture
//!
//! The TestEventMatcher bridges two abstraction layers:
//! - **Scenario Format**: Defines expected behavior via timeline events (YAML)
//! - **TestEvent**: Protocol-agnostic event representation from harnesses
//!
//! This enables the same scenario validation logic to work with:
//! - Direct ACP protocol events (converted to TestEvent)
//! - TaskManager events (already TestEvent via LocalTaskHarness)
//! - REST/SSE events (converted to TestEvent via RestTaskHarness)
//!
//! # Event Mapping
//!
//! | Scenario Format Entry          | Expected TestEvent                    |
//! |--------------------------------|---------------------------------------|
//! | llmResponse.assistant          | TestEvent::Text                       |
//! | llmResponse.think              | TestEvent::Thinking                   |
//! | agentToolUse                   | TestEvent::ToolUse                    |
//! | agentEdits                     | TestEvent::FileEdit                   |
//! | complete                       | TestEvent::Status(Completed)          |
//!
//! # Usage
//!
//! ```ignore
//! use acp_client_runs_scenario::test_event_matcher::TestEventMatcher;
//! use ah_scenario_format::Scenario;
//!
//! let scenario = Scenario::from_file("scenario.yaml")?;
//! let mut matcher = TestEventMatcher::new(scenario);
//!
//! // Process scenario to build expected events
//! matcher.process_all_events()?;
//!
//! // Match received events
//! for event in received_events {
//!     matcher.match_test_event(&event)?;
//! }
//!
//! // Validate final state
//! matcher.validate_final_state()?;
//! ```

use crate::TestError;
use crate::test_harness::{TestEvent, TestState};
use ah_scenario_format::{AgentEditsData, FileEditSpec, Scenario, TimelineEvent};
use anyhow::Result;
use std::collections::HashMap;
use tracing::{debug, warn};

/// Expected event derived from scenario timeline
#[derive(Debug, Clone)]
pub enum ExpectedTestEvent {
    /// Expected text content from agent
    Text { content: String },

    /// Expected thinking/reasoning content
    Thinking { content: String },

    /// Expected tool call
    ToolUse {
        tool_name: String,
        /// Expected status (ok/error)
        expected_status: String,
    },

    /// Expected tool result
    ToolResult { tool_name: String },

    /// Expected file edit
    FileEdit {
        path: String,
        lines_added: u32,
        lines_removed: u32,
    },

    /// Expected file read
    FileRead { path: String },

    /// Expected status transition
    Status { state: TestState },

    /// Expected workspace lifecycle event
    Workspace {
        /// Expected status: "provisioning", "ready", or "error"
        status: String,
    },

    /// Scenario completion
    Complete,
}

/// State tracking for tool calls
#[derive(Debug, Clone)]
pub struct ToolCallTracker {
    /// Tool call execution ID
    pub execution_id: String,
    /// Tool name
    pub tool_name: String,
    /// Whether the tool call has completed
    pub completed: bool,
    /// Whether a result was received
    pub has_result: bool,
}

/// Matcher that validates TestEvent objects against scenario expectations
pub struct TestEventMatcher {
    /// The scenario being matched
    scenario: Scenario,

    /// Current position in the timeline
    position: usize,

    /// Expected events queue
    expected_queue: Vec<ExpectedTestEvent>,

    /// Accumulated text from Text events
    accumulated_text: String,

    /// Expected complete text (from scenario)
    expected_complete_text: Option<String>,

    /// Accumulated thinking content
    accumulated_thinking: String,

    /// Expected complete thinking (from scenario)
    expected_complete_thinking: Option<String>,

    /// Active tool calls being tracked
    active_tool_calls: HashMap<String, ToolCallTracker>,

    /// Whether completion was received
    completion_received: bool,

    /// Last state observed
    last_state: Option<TestState>,

    /// Matched events count (for diagnostics)
    matched_count: usize,

    /// Whether workspace is ready (for provisioned modes)
    workspace_ready: bool,

    /// Unmatched events (received but not expected)
    /// Reserved for future use when strict validation mode is implemented
    #[allow(dead_code)]
    unmatched_events: Vec<TestEvent>,
}

/// Normalize text for comparison by removing extra whitespace and lowercasing.
///
/// This helps match text across different event sources where whitespace
/// and capitalization may vary.
fn normalize_text_for_comparison(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Truncate text for display in error messages.
fn truncate_for_display(text: &str, max_len: usize) -> String {
    if text.len() <= max_len {
        text.to_string()
    } else {
        format!("{}...", &text[..max_len])
    }
}

impl TestEventMatcher {
    /// Create a new matcher for the given scenario
    pub fn new(scenario: Scenario) -> Self {
        Self {
            scenario,
            position: 0,
            expected_queue: Vec::new(),
            accumulated_text: String::new(),
            expected_complete_text: None,
            accumulated_thinking: String::new(),
            expected_complete_thinking: None,
            active_tool_calls: HashMap::new(),
            completion_received: false,
            last_state: None,
            matched_count: 0,
            workspace_ready: false,
            unmatched_events: Vec::new(),
        }
    }

    /// Get the scenario being matched
    pub fn scenario(&self) -> &Scenario {
        &self.scenario
    }

    /// Get the current timeline position
    pub fn position(&self) -> usize {
        self.position
    }

    /// Check if we've processed all timeline events
    pub fn is_processing_complete(&self) -> bool {
        self.position >= self.scenario.timeline.len()
    }

    /// Process the next timeline event and generate expected TestEvents
    pub fn process_next_event(&mut self) -> Result<Vec<ExpectedTestEvent>> {
        if self.is_processing_complete() {
            return Ok(Vec::new());
        }

        let tagged = &self.scenario.timeline[self.position];
        let mut expected = Vec::new();

        match &tagged.event {
            TimelineEvent::LlmResponse { llm_response, .. } => {
                let mut complete_text = String::new();
                let mut complete_thinking = String::new();

                for element in llm_response {
                    match element {
                        ah_scenario_format::ResponseElement::Think { think } => {
                            for chunk in think {
                                complete_thinking.push_str(&chunk.content);
                                expected.push(ExpectedTestEvent::Thinking {
                                    content: chunk.content.clone(),
                                });
                            }
                        }
                        ah_scenario_format::ResponseElement::Assistant { assistant } => {
                            for chunk in assistant {
                                let content_str =
                                    ah_scenario_format::extract_text_from_content_block(
                                        &chunk.content,
                                    )
                                    .unwrap_or_default();
                                complete_text.push_str(&content_str);
                                expected.push(ExpectedTestEvent::Text {
                                    content: content_str,
                                });
                            }
                        }
                        _ => {
                            // Handle other response elements
                        }
                    }
                }

                if !complete_text.is_empty() {
                    self.expected_complete_text = Some(complete_text);
                }
                if !complete_thinking.is_empty() {
                    self.expected_complete_thinking = Some(complete_thinking);
                }
            }

            TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                let status = agent_tool_use.status.as_deref().unwrap_or("ok");
                debug!(
                    "Expecting tool call: {} (status: {})",
                    agent_tool_use.tool_name, status
                );

                expected.push(ExpectedTestEvent::ToolUse {
                    tool_name: agent_tool_use.tool_name.clone(),
                    expected_status: status.to_string(),
                });

                // Also expect a result
                expected.push(ExpectedTestEvent::ToolResult {
                    tool_name: agent_tool_use.tool_name.clone(),
                });
            }

            TimelineEvent::AgentEdits { agent_edits, .. } => {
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

                for spec in specs {
                    debug!(
                        "Expecting file edit: {} (+{} -{})",
                        spec.path, spec.lines_added, spec.lines_removed
                    );

                    expected.push(ExpectedTestEvent::FileEdit {
                        path: spec.path.clone(),
                        lines_added: spec.lines_added,
                        lines_removed: spec.lines_removed,
                    });
                }
            }

            TimelineEvent::AgentFileReads {
                agent_file_reads, ..
            } => {
                for file_read in &agent_file_reads.files {
                    debug!("Expecting file read: {}", file_read.path);
                    expected.push(ExpectedTestEvent::FileRead {
                        path: file_read.path.clone(),
                    });
                }
            }

            TimelineEvent::Complete { .. } => {
                debug!("Expecting scenario completion");
                expected.push(ExpectedTestEvent::Status {
                    state: TestState::Completed,
                });
                expected.push(ExpectedTestEvent::Complete);
            }

            // Events that don't map to TestEvent
            TimelineEvent::Initialize { .. }
            | TimelineEvent::SessionStart { .. }
            | TimelineEvent::UserInputs { .. }
            | TimelineEvent::UserCancelSession { .. }
            | TimelineEvent::AdvanceMs { .. }
            | TimelineEvent::Screenshot { .. }
            | TimelineEvent::Assert { .. }
            | TimelineEvent::Log { .. }
            | TimelineEvent::Status { .. }
            | TimelineEvent::Merge { .. }
            | TimelineEvent::AgentPlan { .. }
            | TimelineEvent::SetMode { .. }
            | TimelineEvent::SetModel { .. }
            | TimelineEvent::AgentPermissionRequest { .. } => {
                debug!(
                    "Skipping timeline event (no TestEvent mapping): {:?}",
                    tagged.event
                );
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

    /// Process all timeline events and build the complete expected events queue
    pub fn process_all_events(&mut self) -> Result<()> {
        while !self.is_processing_complete() {
            self.process_next_event()?;
        }
        Ok(())
    }

    /// Match a received TestEvent against expectations
    pub fn match_test_event(&mut self, event: &TestEvent) -> Result<(), TestError> {
        debug!("Matching TestEvent: {:?}", event);

        match event {
            TestEvent::Text { content, .. } => self.match_text(content),
            TestEvent::Thinking { content, .. } => self.match_thinking(content),
            TestEvent::ToolUse {
                name, execution_id, ..
            } => self.match_tool_use(name, execution_id),
            TestEvent::ToolResult {
                name, execution_id, ..
            } => self.match_tool_result(name, execution_id),
            TestEvent::FileEdit { path, .. } => self.match_file_edit(path),
            TestEvent::FileRead { path, .. } => self.match_file_read(path),
            TestEvent::Status { state, .. } => self.match_status(state),
            TestEvent::Workspace { status, .. } => self.match_workspace(status),
        }
    }

    /// Match a text event
    fn match_text(&mut self, content: &str) -> Result<(), TestError> {
        self.accumulated_text.push_str(content);
        debug!(
            "Accumulated text ({} chars total): {:?}",
            self.accumulated_text.len(),
            &content[..content.len().min(50)]
        );

        // Find matching expected text event
        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedTestEvent::Text { .. }));

        if let Some(pos) = pos {
            self.expected_queue.remove(pos);
            self.matched_count += 1;
            debug!("Matched text event");
        } else {
            // Extra text chunks are acceptable (streaming granularity may differ)
            debug!("Received text chunk but no explicit expectation (acceptable)");
        }

        Ok(())
    }

    /// Match a thinking event
    fn match_thinking(&mut self, content: &str) -> Result<(), TestError> {
        self.accumulated_thinking.push_str(content);
        debug!(
            "Accumulated thinking ({} chars total): {:?}",
            self.accumulated_thinking.len(),
            &content[..content.len().min(50)]
        );

        let pos = self
            .expected_queue
            .iter()
            .position(|e| matches!(e, ExpectedTestEvent::Thinking { .. }));

        if let Some(pos) = pos {
            self.expected_queue.remove(pos);
            self.matched_count += 1;
            debug!("Matched thinking event");
        } else {
            debug!("Received thinking chunk but no explicit expectation (acceptable)");
        }

        Ok(())
    }

    /// Match a tool use event
    fn match_tool_use(&mut self, name: &str, execution_id: &str) -> Result<(), TestError> {
        debug!("Received ToolUse: {} (id: {})", name, execution_id);

        // Track this tool call
        self.active_tool_calls.insert(
            execution_id.to_string(),
            ToolCallTracker {
                execution_id: execution_id.to_string(),
                tool_name: name.to_string(),
                completed: false,
                has_result: false,
            },
        );

        // Find matching expected tool use
        let pos = self.expected_queue.iter().position(|e| {
            if let ExpectedTestEvent::ToolUse { tool_name, .. } = e {
                tool_name == name
            } else {
                false
            }
        });

        if let Some(pos) = pos {
            self.expected_queue.remove(pos);
            self.matched_count += 1;
            debug!("Matched tool use: {}", name);
            Ok(())
        } else {
            // Unexpected tool calls might still be valid in some scenarios
            warn!("Received tool use '{}' but no expectation found", name);
            Ok(())
        }
    }

    /// Match a tool result event
    fn match_tool_result(&mut self, name: &str, execution_id: &str) -> Result<(), TestError> {
        debug!("Received ToolResult: {} (id: {})", name, execution_id);

        // Update tracked tool call
        if let Some(tracker) = self.active_tool_calls.get_mut(execution_id) {
            tracker.completed = true;
            tracker.has_result = true;
        }

        // Find matching expected tool result
        let pos = self.expected_queue.iter().position(|e| {
            if let ExpectedTestEvent::ToolResult { tool_name, .. } = e {
                tool_name == name
            } else {
                false
            }
        });

        if let Some(pos) = pos {
            self.expected_queue.remove(pos);
            self.matched_count += 1;
            debug!("Matched tool result: {}", name);
        } else {
            debug!("Received tool result but no explicit expectation (acceptable)");
        }

        Ok(())
    }

    /// Match a file edit event
    fn match_file_edit(&mut self, path: &str) -> Result<(), TestError> {
        debug!("Received FileEdit: {}", path);

        let pos = self.expected_queue.iter().position(|e| {
            if let ExpectedTestEvent::FileEdit {
                path: expected_path,
                ..
            } = e
            {
                // Match by path (could be absolute or relative)
                path.ends_with(expected_path) || expected_path.ends_with(path)
            } else {
                false
            }
        });

        if let Some(pos) = pos {
            self.expected_queue.remove(pos);
            self.matched_count += 1;
            debug!("Matched file edit: {}", path);
            Ok(())
        } else {
            warn!("Received file edit '{}' but no expectation found", path);
            Ok(())
        }
    }

    /// Match a file read event
    fn match_file_read(&mut self, path: &str) -> Result<(), TestError> {
        debug!("Received FileRead: {}", path);

        let pos = self.expected_queue.iter().position(|e| {
            if let ExpectedTestEvent::FileRead {
                path: expected_path,
            } = e
            {
                // Match by path (could be absolute or relative)
                path.ends_with(expected_path) || expected_path.ends_with(path)
            } else {
                false
            }
        });

        if let Some(pos) = pos {
            self.expected_queue.remove(pos);
            self.matched_count += 1;
            debug!("Matched file read: {}", path);
            Ok(())
        } else {
            warn!("Received file read '{}' but no expectation found", path);
            Ok(())
        }
    }

    /// Match a status event
    fn match_status(&mut self, state: &TestState) -> Result<(), TestError> {
        debug!("Received Status: {:?}", state);
        self.last_state = Some(*state);

        if state.is_terminal() {
            self.completion_received = true;
        }

        // Find matching expected status
        let pos = self.expected_queue.iter().position(|e| {
            if let ExpectedTestEvent::Status {
                state: expected_state,
            } = e
            {
                expected_state == state
            } else {
                false
            }
        });

        if let Some(pos) = pos {
            self.expected_queue.remove(pos);
            self.matched_count += 1;
            debug!("Matched status: {:?}", state);
        } else {
            debug!("Received status {:?} (tracking)", state);
        }

        // Also check for Complete event
        if *state == TestState::Completed {
            let complete_pos = self
                .expected_queue
                .iter()
                .position(|e| matches!(e, ExpectedTestEvent::Complete));
            if let Some(pos) = complete_pos {
                self.expected_queue.remove(pos);
                self.matched_count += 1;
                debug!("Matched completion event");
            }
        }

        Ok(())
    }

    /// Match a workspace lifecycle event
    fn match_workspace(&mut self, status: &str) -> Result<(), TestError> {
        debug!("Received Workspace: {}", status);

        // Track workspace ready state
        if status == "ready" {
            self.workspace_ready = true;
        }

        // Find matching expected workspace event
        let pos = self.expected_queue.iter().position(|e| {
            if let ExpectedTestEvent::Workspace {
                status: expected_status,
            } = e
            {
                expected_status == status
            } else {
                false
            }
        });

        if let Some(pos) = pos {
            self.expected_queue.remove(pos);
            self.matched_count += 1;
            debug!("Matched workspace event: {}", status);
        } else {
            debug!("Received workspace event '{}' (tracking)", status);
        }

        Ok(())
    }

    /// Validate the final accumulated text matches the expected complete text.
    ///
    /// Uses substring matching instead of exact equality because:
    /// - SSE events may arrive in different chunks
    /// - Extra content (status updates, log messages) may be present
    /// - Different harnesses produce slightly different event patterns
    ///
    /// The validation passes if the expected text is contained within the
    /// accumulated text (with whitespace normalized for comparison).
    pub fn validate_final_text(&self) -> Result<(), TestError> {
        if let Some(expected) = &self.expected_complete_text {
            // Normalize whitespace for comparison
            let normalized_expected = normalize_text_for_comparison(expected);
            let normalized_accumulated = normalize_text_for_comparison(&self.accumulated_text);

            // Check if expected content is contained within accumulated text
            if !normalized_accumulated.contains(&normalized_expected) {
                // Also try checking individual expected chunks (in case text was split)
                // Split by sentences/phrases and check if all appear
                let expected_chunks: Vec<&str> = expected
                    .split(['.', '\n'])
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty() && s.len() > 10) // Only meaningful chunks
                    .collect();

                let all_chunks_present = expected_chunks.iter().all(|chunk| {
                    let normalized_chunk = normalize_text_for_comparison(chunk);
                    normalized_accumulated.contains(&normalized_chunk)
                });

                if !all_chunks_present {
                    return Err(TestError::EventMismatch {
                        expected: format!("Text containing: {:?}", expected),
                        actual: format!(
                            "Accumulated ({} chars): {:?}",
                            self.accumulated_text.len(),
                            truncate_for_display(&self.accumulated_text, 200)
                        ),
                    });
                }
            }
            debug!("Final text validation passed (substring match)");
        }
        Ok(())
    }

    /// Validate the final accumulated thinking matches the expected.
    ///
    /// Thinking validation is lenient because:
    /// - Different harnesses may not expose thinking content
    /// - SSE streams may not include thinking events
    /// - Thinking is internal agent reasoning, not user-facing output
    ///
    /// The validation:
    /// - Passes if no thinking was expected
    /// - Passes if thinking was expected but we received none (harness may not expose it)
    /// - If both expected and accumulated exist, uses substring matching
    pub fn validate_final_thinking(&self) -> Result<(), TestError> {
        if let Some(expected) = &self.expected_complete_thinking {
            // If we received no thinking events, that's OK - harness may not expose thinking
            if self.accumulated_thinking.is_empty() {
                debug!(
                    "Thinking validation skipped (no thinking received, expected {} chars)",
                    expected.len()
                );
                return Ok(());
            }

            // If we have both, use substring matching
            let normalized_expected = normalize_text_for_comparison(expected);
            let normalized_accumulated = normalize_text_for_comparison(&self.accumulated_thinking);

            if !normalized_accumulated.contains(&normalized_expected) {
                // Check individual chunks
                let expected_chunks: Vec<&str> = expected
                    .split(['.', '\n'])
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty() && s.len() > 10)
                    .collect();

                let all_chunks_present = expected_chunks.iter().all(|chunk| {
                    let normalized_chunk = normalize_text_for_comparison(chunk);
                    normalized_accumulated.contains(&normalized_chunk)
                });

                if !all_chunks_present {
                    return Err(TestError::EventMismatch {
                        expected: format!("Thinking containing: {:?}", expected),
                        actual: format!(
                            "Accumulated ({} chars): {:?}",
                            self.accumulated_thinking.len(),
                            truncate_for_display(&self.accumulated_thinking, 200)
                        ),
                    });
                }
            }
            debug!("Final thinking validation passed (substring match)");
        }
        Ok(())
    }

    /// Validate the final state (all expectations met)
    pub fn validate_final_state(&self) -> Result<(), TestError> {
        // Check for unmatched expected events
        let critical_unmatched: Vec<_> = self
            .expected_queue
            .iter()
            .filter(|e| {
                // Some events are critical (must be matched), others are optional
                matches!(
                    e,
                    ExpectedTestEvent::ToolUse { .. }
                        | ExpectedTestEvent::FileEdit { .. }
                        | ExpectedTestEvent::FileRead { .. }
                )
            })
            .collect();

        if !critical_unmatched.is_empty() {
            return Err(TestError::EventMismatch {
                expected: format!("{} required events", critical_unmatched.len()),
                actual: format!(
                    "Unmatched: {:?}",
                    critical_unmatched.iter().map(|e| format!("{:?}", e)).collect::<Vec<_>>()
                ),
            });
        }

        // Validate accumulated content
        self.validate_final_text()?;
        self.validate_final_thinking()?;

        debug!(
            "Final state validation passed (matched {} events)",
            self.matched_count
        );
        Ok(())
    }

    /// Get the accumulated text
    pub fn accumulated_text(&self) -> &str {
        &self.accumulated_text
    }

    /// Get the accumulated thinking
    pub fn accumulated_thinking(&self) -> &str {
        &self.accumulated_thinking
    }

    /// Get the number of matched events
    pub fn matched_count(&self) -> usize {
        self.matched_count
    }

    /// Get the number of remaining expected events
    pub fn remaining_expected(&self) -> usize {
        self.expected_queue.len()
    }

    /// Check if completion was received
    pub fn is_completion_received(&self) -> bool {
        self.completion_received
    }

    /// Get the last observed state
    pub fn last_state(&self) -> Option<TestState> {
        self.last_state
    }

    /// Generate a diagnostic report
    pub fn diagnostic_report(&self) -> String {
        let mut report = String::new();

        report.push_str(&format!(
            "Timeline position: {}/{}\n",
            self.position,
            self.scenario.timeline.len()
        ));
        report.push_str(&format!("Matched events: {}\n", self.matched_count));
        report.push_str(&format!(
            "Remaining expected: {}\n",
            self.expected_queue.len()
        ));

        if !self.expected_queue.is_empty() {
            report.push_str("\nUnmatched expected events:\n");
            for (i, event) in self.expected_queue.iter().enumerate() {
                report.push_str(&format!("  {}: {:?}\n", i + 1, event));
            }
        }

        report.push_str(&format!(
            "\nAccumulated text: {} chars\n",
            self.accumulated_text.len()
        ));
        if let Some(expected) = &self.expected_complete_text {
            report.push_str(&format!("Expected text: {} chars\n", expected.len()));
        }

        report.push_str(&format!(
            "\nAccumulated thinking: {} chars\n",
            self.accumulated_thinking.len()
        ));
        if let Some(expected) = &self.expected_complete_thinking {
            report.push_str(&format!("Expected thinking: {} chars\n", expected.len()));
        }

        report.push_str(&format!(
            "\nActive tool calls: {}\n",
            self.active_tool_calls.len()
        ));
        for (id, tracker) in &self.active_tool_calls {
            report.push_str(&format!(
                "  {} ({}): completed={}, has_result={}\n",
                id, tracker.tool_name, tracker.completed, tracker.has_result
            ));
        }

        report.push_str(&format!(
            "\nCompletion received: {}\n",
            self.completion_received
        ));
        report.push_str(&format!("Last state: {:?}\n", self.last_state));

        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn create_test_scenario() -> Scenario {
        Scenario {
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
        }
    }

    /// Tests TestEventMatcher initializes at position 0 with empty text.
    #[test]
    fn test_matcher_creation() {
        let scenario = create_test_scenario();
        let matcher = TestEventMatcher::new(scenario);

        assert_eq!(matcher.position(), 0);
        assert!(matcher.is_processing_complete());
        assert_eq!(matcher.accumulated_text(), "");
    }

    /// Tests matching Text events accumulates content correctly.
    #[test]
    fn test_text_accumulation() {
        let scenario = create_test_scenario();
        let mut matcher = TestEventMatcher::new(scenario);

        // Match text events
        let event1 = TestEvent::Text {
            content: "Hello ".to_string(),
            ts: Utc::now(),
        };
        let event2 = TestEvent::Text {
            content: "World!".to_string(),
            ts: Utc::now(),
        };

        matcher.match_test_event(&event1).unwrap();
        matcher.match_test_event(&event2).unwrap();

        assert_eq!(matcher.accumulated_text(), "Hello World!");
    }

    /// Tests matching Thinking events accumulates content separately.
    #[test]
    fn test_thinking_accumulation() {
        let scenario = create_test_scenario();
        let mut matcher = TestEventMatcher::new(scenario);

        let event = TestEvent::Thinking {
            content: "Let me think about this...".to_string(),
            ts: Utc::now(),
        };

        matcher.match_test_event(&event).unwrap();

        assert_eq!(matcher.accumulated_thinking(), "Let me think about this...");
    }

    /// Tests tool use/result events track active calls and completion.
    #[test]
    fn test_tool_call_tracking() {
        let scenario = create_test_scenario();
        let mut matcher = TestEventMatcher::new(scenario);

        let tool_use = TestEvent::ToolUse {
            name: "read_file".to_string(),
            args: serde_json::json!({"path": "test.txt"}),
            execution_id: "exec-123".to_string(),
            ts: Utc::now(),
        };

        matcher.match_test_event(&tool_use).unwrap();

        assert_eq!(matcher.active_tool_calls.len(), 1);
        assert!(matcher.active_tool_calls.contains_key("exec-123"));

        let tool_result = TestEvent::ToolResult {
            name: "read_file".to_string(),
            output: "file contents".to_string(),
            execution_id: "exec-123".to_string(),
            ts: Utc::now(),
        };

        matcher.match_test_event(&tool_result).unwrap();

        let tracker = matcher.active_tool_calls.get("exec-123").unwrap();
        assert!(tracker.completed);
        assert!(tracker.has_result);
    }

    /// Tests Status events update last_state and completion flag.
    #[test]
    fn test_status_tracking() {
        let scenario = create_test_scenario();
        let mut matcher = TestEventMatcher::new(scenario);

        let running = TestEvent::Status {
            state: TestState::Running,
            ts: Utc::now(),
        };
        matcher.match_test_event(&running).unwrap();

        assert_eq!(matcher.last_state(), Some(TestState::Running));
        assert!(!matcher.is_completion_received());

        let completed = TestEvent::Status {
            state: TestState::Completed,
            ts: Utc::now(),
        };
        matcher.match_test_event(&completed).unwrap();

        assert_eq!(matcher.last_state(), Some(TestState::Completed));
        assert!(matcher.is_completion_received());
    }

    /// Tests diagnostic_report includes position and accumulated text info.
    #[test]
    fn test_diagnostic_report() {
        let scenario = create_test_scenario();
        let matcher = TestEventMatcher::new(scenario);

        let report = matcher.diagnostic_report();

        assert!(report.contains("Timeline position"));
        assert!(report.contains("Matched events"));
        assert!(report.contains("Accumulated text"));
    }
}
