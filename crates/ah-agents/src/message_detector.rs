// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Message Detector for Real-time PTY Stream Processing
//!
//! This module provides the [`AgentMessageDetector`] struct which processes PTY output
//! in real-time to detect agent messages and emit them as events for the
//! [`ObservedEventTimeline`](ah_core::observed_events::ObservedEventTimeline).
//!
//! # Architecture
//!
//! The detector sits in the PTY recording pipeline alongside the terminal state
//! emulator. While `TerminalState` processes data for display/replay, the detector
//! identifies agent messages for event tracking:
//!
//! ```text
//! PTY Master (agent output)
//!        │
//!        ▼
//! ┌──────────────────┐
//! │  RecordingSession │
//! │  (ah-recorder)    │
//! └────────┬─────────┘
//!          │
//!     ┌────┴────┐
//!     │         │
//!     ▼         ▼
//! TerminalState   AgentMessageDetector
//! (vt100 grid)    (AgentOutputMatcher)
//!     │                   │
//!     ▼                   ▼
//! AHR file         ObservedEventTimeline
//! (replay)         (SessionEvent::AgentMessage)
//! ```
//!
//! # Message Detection Flow
//!
//! 1. PTY data arrives as raw bytes
//! 2. Data is converted to lines (respecting streaming/partial lines)
//! 3. Each line is analyzed by the appropriate `AgentOutputMatcher`
//! 4. Agent messages are accumulated in a buffer (for multi-line messages)
//! 5. When a message boundary is detected, a complete message is emitted
//!
//! # Streaming Considerations
//!
//! Terminal output arrives as a byte stream, not discrete lines. The detector
//! handles this by:
//! - Buffering partial lines until a newline is received
//! - Detecting message boundaries (empty lines, tool starts, etc.)
//! - Only emitting complete messages (never partial content)
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_agents::message_detector::{AgentMessageDetector, DetectedAgentMessage};
//! use ah_core::observed_events::AgentType;
//!
//! let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
//!
//! // Process PTY data and collect detected messages
//! let messages = detector.process_data(b"⏺ I'll help you.\n\n✦ Write(file.txt)\n");
//!
//! assert_eq!(messages.len(), 1);
//! assert_eq!(messages[0].content, "I'll help you.");
//! ```

use std::fmt;

use ah_core::observed_events::AgentType;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::output_matchers::{
    AgentOutputMatcher, AntiGravityOutputMatcher, ClaudeCodeOutputMatcher, CodexOutputMatcher,
    GooseOutputMatcher, GrokOutputMatcher, MessageBuffer, MinimaxCodeOutputMatcher,
    strip_ansi_codes,
};

/// A detected agent message with metadata.
///
/// This struct represents a complete agent message that has been detected
/// from the PTY output stream. It includes all necessary information for
/// creating an `ObservedEvent::AgentMessage` or `SessionEvent::AgentMessage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedAgentMessage {
    /// Unique identifier for this message
    pub message_id: String,
    /// The clean text content of the message (ANSI codes stripped)
    pub content: String,
    /// Whether this appears to be a "thinking" message (internal reasoning)
    pub is_thinking: bool,
    /// PTY byte offset where this message started
    pub start_byte_offset: u64,
    /// PTY byte offset where this message ended
    pub end_byte_offset: u64,
    /// Timestamp when the message was detected
    pub detected_at: DateTime<Utc>,
}

impl DetectedAgentMessage {
    /// Create a new detected message.
    pub fn new(content: String, start_byte_offset: u64, end_byte_offset: u64) -> Self {
        Self {
            message_id: Uuid::new_v4().to_string(),
            content,
            is_thinking: false,
            start_byte_offset,
            end_byte_offset,
            detected_at: Utc::now(),
        }
    }

    /// Create a new detected message with the thinking flag set.
    pub fn with_thinking(mut self, is_thinking: bool) -> Self {
        self.is_thinking = is_thinking;
        self
    }
}

/// State of the line buffer for streaming PTY data.
#[derive(Debug, Default)]
struct LineBuffer {
    /// Buffer for the current incomplete line
    current_line: String,
    /// Complete lines ready for processing
    complete_lines: Vec<String>,
}

impl LineBuffer {
    fn new() -> Self {
        Self::default()
    }

    /// Process raw bytes and extract complete lines.
    ///
    /// Returns the complete lines that are ready for processing.
    /// Partial lines (without a trailing newline) are buffered.
    fn process_bytes(&mut self, data: &[u8]) -> Vec<String> {
        // Convert bytes to string, handling potential invalid UTF-8
        let text = String::from_utf8_lossy(data);

        for ch in text.chars() {
            if ch == '\n' {
                // Line is complete
                self.complete_lines.push(std::mem::take(&mut self.current_line));
            } else if ch == '\r' {
                // Carriage return - typically precedes newline, ignore for now
                // (will be handled by the line processing logic)
            } else {
                self.current_line.push(ch);
            }
        }

        std::mem::take(&mut self.complete_lines)
    }

    /// Check if there's a partial line buffered.
    pub fn has_partial_line(&self) -> bool {
        !self.current_line.is_empty()
    }

    /// Get the partial line content (for debugging).
    #[allow(dead_code)]
    pub fn partial_line(&self) -> &str {
        &self.current_line
    }

    /// Clear any buffered partial line.
    #[allow(dead_code)]
    pub fn clear_partial(&mut self) {
        self.current_line.clear();
    }
}

/// Detector state for tracking message boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetectorState {
    /// Waiting for a message to start
    Idle,
    /// Currently accumulating a message
    InMessage,
    /// Just saw a potential message boundary (empty line, tool start, etc.)
    AtBoundary,
}

/// Agent message detector for real-time PTY stream processing.
///
/// This struct processes PTY output data and detects agent messages by:
/// 1. Buffering the byte stream into complete lines
/// 2. Analyzing each line with the appropriate `AgentOutputMatcher`
/// 3. Accumulating multi-line messages
/// 4. Detecting message boundaries and emitting complete messages
///
/// # Thread Safety
///
/// This struct is NOT thread-safe. It is intended to be used from a single
/// thread that processes PTY data sequentially.
pub struct AgentMessageDetector {
    /// The type of agent being detected
    agent_type: AgentType,
    /// The output matcher for this agent type
    matcher: Box<dyn AgentOutputMatcher>,
    /// Buffer for accumulating message lines
    message_buffer: MessageBuffer,
    /// Buffer for handling streaming line data
    line_buffer: LineBuffer,
    /// Current detector state
    state: DetectorState,
    /// Current PTY byte offset
    byte_offset: u64,
    /// Byte offset where the current message started
    message_start_offset: u64,
    /// Number of consecutive empty lines seen
    empty_line_count: usize,
}

impl fmt::Debug for AgentMessageDetector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentMessageDetector")
            .field("agent_type", &self.agent_type)
            .field("message_buffer", &self.message_buffer)
            .field("line_buffer", &self.line_buffer)
            .field("state", &self.state)
            .field("byte_offset", &self.byte_offset)
            .field("message_start_offset", &self.message_start_offset)
            .field("empty_line_count", &self.empty_line_count)
            .finish()
    }
}

impl AgentMessageDetector {
    /// Create a new detector for the specified agent type.
    ///
    /// # Arguments
    ///
    /// * `agent_type` - The type of agent to detect messages from
    ///
    /// # Returns
    ///
    /// A new `AgentMessageDetector` configured for the agent type.
    pub fn new(agent_type: AgentType) -> Self {
        let matcher: Box<dyn AgentOutputMatcher> = match &agent_type {
            AgentType::ClaudeCode => Box::new(ClaudeCodeOutputMatcher::new()),
            AgentType::Codex => Box::new(CodexOutputMatcher::new()),
            AgentType::Goose => Box::new(GooseOutputMatcher::new()),
            AgentType::Grok => Box::new(GrokOutputMatcher::new()),
            AgentType::MinimaxCode => Box::new(MinimaxCodeOutputMatcher::new()),
            AgentType::AntiGravity => Box::new(AntiGravityOutputMatcher::new()),
            _ => {
                // For unknown agent types, use a generic matcher that doesn't
                // detect any messages (safe fallback).
                Box::new(NullOutputMatcher)
            }
        };

        Self {
            agent_type,
            matcher,
            message_buffer: MessageBuffer::new(),
            line_buffer: LineBuffer::new(),
            state: DetectorState::Idle,
            byte_offset: 0,
            message_start_offset: 0,
            empty_line_count: 0,
        }
    }

    /// Get the agent type this detector is configured for.
    pub fn agent_type(&self) -> &AgentType {
        &self.agent_type
    }

    /// Get the current PTY byte offset.
    pub fn byte_offset(&self) -> u64 {
        self.byte_offset
    }

    /// Set the current PTY byte offset.
    ///
    /// This should be called before processing data to synchronize with the
    /// recording session's byte offset tracking.
    pub fn set_byte_offset(&mut self, offset: u64) {
        self.byte_offset = offset;
    }

    /// Process PTY data and detect agent messages.
    ///
    /// This is the main entry point for the detector. It processes the raw
    /// PTY data, extracts lines, analyzes them for agent messages, and
    /// returns any complete messages that were detected.
    ///
    /// # Arguments
    ///
    /// * `data` - Raw PTY output data
    ///
    /// # Returns
    ///
    /// A vector of detected agent messages. May be empty if no complete
    /// messages were detected in this data chunk.
    pub fn process_data(&mut self, data: &[u8]) -> Vec<DetectedAgentMessage> {
        let data_len = data.len() as u64;
        let lines = self.line_buffer.process_bytes(data);
        let mut detected_messages = Vec::new();

        for line in lines {
            if let Some(msg) = self.process_line(&line) {
                detected_messages.push(msg);
            }
        }

        // Update byte offset after processing
        self.byte_offset += data_len;

        detected_messages
    }

    /// Process a single complete line.
    fn process_line(&mut self, line: &str) -> Option<DetectedAgentMessage> {
        let clean_line = strip_ansi_codes(line);
        let trimmed = clean_line.trim();

        // Check if this is an empty line
        if trimmed.is_empty() {
            self.empty_line_count += 1;
            return self.handle_empty_line();
        }

        self.empty_line_count = 0;

        // Check if this line starts a tool execution (message boundary)
        if self.matcher.is_tool_start(line).is_some() {
            return self.handle_tool_start();
        }

        // Check if this is a tool end (also a boundary)
        if self.matcher.is_tool_end(line, "") {
            return self.handle_tool_end();
        }

        // Check if this is tool output (not a message)
        if self.matcher.is_tool_output(line) {
            return self.handle_tool_output();
        }

        // Check if this is an agent message
        if self.matcher.is_agent_message(line) {
            if let Some(content) = self.matcher.extract_message_content(line) {
                return self.handle_agent_message(&content);
            }
        }

        // Not a message, not tool output - could be continuation or other content
        // If we're in a message, this might be a boundary
        if self.state == DetectorState::InMessage {
            // Unrecognized content while in message - complete the message
            return self.complete_current_message();
        }

        None
    }

    /// Handle an empty line in the stream.
    fn handle_empty_line(&mut self) -> Option<DetectedAgentMessage> {
        match self.state {
            DetectorState::InMessage => {
                // Empty line after message content - potential boundary
                // Wait for more context (might be paragraph break within message)
                if self.empty_line_count >= 2 {
                    // Two or more empty lines is definitely a boundary
                    return self.complete_current_message();
                }
                self.state = DetectorState::AtBoundary;
                None
            }
            DetectorState::AtBoundary => {
                // Another empty line while at boundary - complete the message
                self.complete_current_message()
            }
            DetectorState::Idle => None,
        }
    }

    /// Handle a tool start line.
    fn handle_tool_start(&mut self) -> Option<DetectedAgentMessage> {
        // Tool start is always a message boundary
        match self.state {
            DetectorState::InMessage | DetectorState::AtBoundary => {
                let msg = self.complete_current_message();
                self.state = DetectorState::Idle;
                msg
            }
            DetectorState::Idle => None,
        }
    }

    /// Handle a tool end line.
    fn handle_tool_end(&mut self) -> Option<DetectedAgentMessage> {
        // Tool end is also a message boundary
        self.handle_tool_start()
    }

    /// Handle tool output (not a message).
    fn handle_tool_output(&mut self) -> Option<DetectedAgentMessage> {
        // Tool output interrupts any ongoing message
        match self.state {
            DetectorState::InMessage | DetectorState::AtBoundary => self.complete_current_message(),
            DetectorState::Idle => None,
        }
    }

    /// Handle a detected agent message line.
    fn handle_agent_message(&mut self, content: &str) -> Option<DetectedAgentMessage> {
        match self.state {
            DetectorState::Idle => {
                // Start a new message
                self.message_start_offset = self.byte_offset;
                self.message_buffer.push_line(content);
                self.state = DetectorState::InMessage;
                None
            }
            DetectorState::InMessage => {
                // Continue the current message
                self.message_buffer.push_line(content);
                None
            }
            DetectorState::AtBoundary => {
                // We were at a boundary, but now we have more message content
                // This means the empty line was a paragraph break, not a boundary
                self.message_buffer.push_line("");
                self.message_buffer.push_line(content);
                self.state = DetectorState::InMessage;
                None
            }
        }
    }

    /// Complete the current message and return it.
    fn complete_current_message(&mut self) -> Option<DetectedAgentMessage> {
        if self.message_buffer.is_empty() {
            self.state = DetectorState::Idle;
            return None;
        }

        let content = self.message_buffer.take();
        let msg = DetectedAgentMessage::new(content, self.message_start_offset, self.byte_offset);

        self.state = DetectorState::Idle;
        self.message_start_offset = self.byte_offset;

        Some(msg)
    }

    /// Flush any pending message.
    ///
    /// Call this when the PTY stream ends to ensure any buffered message
    /// content is emitted.
    ///
    /// A stream that ends without a trailing newline leaves its last line in
    /// the line buffer. That line is terminated here and goes through the
    /// same per-line analysis as every other line, so it extends the message
    /// in progress, starts one, or ends one (a final tool start) instead of
    /// being dropped. Analysing one line either completes the message in
    /// progress or adds to it, never both, so at most one message comes out.
    pub fn flush(&mut self) -> Option<DetectedAgentMessage> {
        let mut completed = None;
        if self.line_buffer.has_partial_line() {
            for line in self.line_buffer.process_bytes(b"\n") {
                if let Some(message) = self.process_line(&line) {
                    completed = Some(message);
                }
            }
        }

        completed.or_else(|| self.complete_current_message())
    }
}

/// A null output matcher that doesn't detect any messages.
///
/// Used as a fallback for unknown agent types.
#[derive(Debug, Clone, Default)]
struct NullOutputMatcher;

impl AgentOutputMatcher for NullOutputMatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Unknown("null".to_string())
    }

    fn is_tool_start(&self, _line_content: &str) -> Option<String> {
        None
    }

    fn is_tool_end(&self, _line_content: &str, _tool_name: &str) -> bool {
        false
    }

    fn find_indicator_line(
        &self,
        _terminal: &ah_recorder::TerminalState,
        _tool_start_line: ah_recorder::LineIndex,
        snapshot_line: ah_recorder::LineIndex,
    ) -> ah_recorder::LineIndex {
        snapshot_line
    }

    fn is_agent_message(&self, _line_content: &str) -> bool {
        false
    }

    fn extract_message_content(&self, _line_content: &str) -> Option<String> {
        None
    }

    fn is_tool_output(&self, _line_content: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ========================================================================
    // Basic Detection Tests
    // ========================================================================

    /// Test that the detector is created with correct agent type.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detector_creation() {
        let detector = AgentMessageDetector::new(AgentType::ClaudeCode);
        assert_eq!(detector.agent_type(), &AgentType::ClaudeCode);
        assert_eq!(detector.byte_offset(), 0);

        let detector = AgentMessageDetector::new(AgentType::Codex);
        assert_eq!(detector.agent_type(), &AgentType::Codex);

        let detector = AgentMessageDetector::new(AgentType::Goose);
        assert_eq!(detector.agent_type(), &AgentType::Goose);
    }

    /// Test detection of a simple Claude Code message.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_simple_claude_message() {
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);

        // Activity indicator message followed by empty line (boundary)
        let data = b"\xe2\x8f\xba I'll help you with that.\n\n";
        let messages = detector.process_data(data);

        // Message might be detected on the empty line
        assert!(messages.len() <= 1);

        // Flush to get any remaining message
        let final_msg = detector.flush();

        // We should have detected one message total
        let total = messages.len() + if final_msg.is_some() { 1 } else { 0 };
        assert_eq!(total, 1, "Should detect exactly one message");

        let msg = messages.into_iter().next().or(final_msg).unwrap();
        assert_eq!(msg.content, "I'll help you with that.");
        assert!(!msg.is_thinking);
    }

    /// Test detection with tool boundary.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_message_with_tool_boundary() {
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);

        // Message followed by tool start (clear boundary)
        let data = b"\xe2\x8f\xba I'll create the file.\n\xe2\x9c\xa6 Write(test.txt)\n";
        let messages = detector.process_data(data);

        assert_eq!(messages.len(), 1, "Should detect one message before tool");
        assert_eq!(messages[0].content, "I'll create the file.");
    }

    /// Test that tool output is not detected as a message.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tool_output_not_detected() {
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);

        // Tool start, indented output, tool end
        let data =
            b"\xe2\x9c\xa6 Write(test.txt)\n  Creating file...\n\xe2\x9c\x93 Created test.txt\n";
        let messages = detector.process_data(data);
        let final_msg = detector.flush();

        assert!(
            messages.is_empty(),
            "Tool output should not be detected as messages"
        );
        assert!(final_msg.is_none(), "No trailing message expected");
    }

    /// Test multi-line message detection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_multiline_message() {
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);

        // Multi-line message (consecutive activity lines)
        let data = b"\xe2\x8f\xba First line of message.\n\xe2\x8f\xba Second line continues.\n\n";
        let messages = detector.process_data(data);
        let final_msg = detector.flush();

        let total = messages.len() + if final_msg.is_some() { 1 } else { 0 };
        assert_eq!(total, 1, "Multi-line message should be one message");

        let msg = messages.into_iter().next().or(final_msg).unwrap();
        assert!(msg.content.contains("First line"));
        assert!(msg.content.contains("Second line"));
    }

    // ========================================================================
    // Streaming/Partial Line Tests
    // ========================================================================

    /// Test that partial lines are buffered correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_partial_line_buffering() {
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);

        // Send data in chunks (simulating streaming)
        let chunk1 = b"\xe2\x8f\xba I'll he";
        let chunk2 = b"lp you with that.\n\n";

        let messages1 = detector.process_data(chunk1);
        assert!(messages1.is_empty(), "No complete line yet");

        let messages2 = detector.process_data(chunk2);
        let final_msg = detector.flush();

        let total = messages2.len() + if final_msg.is_some() { 1 } else { 0 };
        assert_eq!(total, 1, "Should detect complete message after streaming");
    }

    /// Test byte offset tracking.
    #[test]
    #[serial_test::parallel(env)]
    fn test_byte_offset_tracking() {
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
        detector.set_byte_offset(1000);

        let data = b"\xe2\x8f\xba Test message.\n\n";
        let _ = detector.process_data(data);

        // Byte offset should advance by the data length
        assert_eq!(detector.byte_offset(), 1000 + data.len() as u64);
    }

    // ========================================================================
    // Line Buffer Tests
    // ========================================================================

    /// Test the line buffer correctly splits lines.
    #[test]
    #[serial_test::parallel(env)]
    fn test_line_buffer_splits_lines() {
        let mut buffer = LineBuffer::new();

        let lines = buffer.process_bytes(b"Line 1\nLine 2\nLine 3\n");
        assert_eq!(lines, vec!["Line 1", "Line 2", "Line 3"]);
        assert!(!buffer.has_partial_line());
    }

    /// Test the line buffer handles partial lines.
    #[test]
    #[serial_test::parallel(env)]
    fn test_line_buffer_partial() {
        let mut buffer = LineBuffer::new();

        let lines1 = buffer.process_bytes(b"Partial li");
        assert!(lines1.is_empty());
        assert!(buffer.has_partial_line());

        let lines2 = buffer.process_bytes(b"ne complete\n");
        assert_eq!(lines2, vec!["Partial line complete"]);
        assert!(!buffer.has_partial_line());
    }

    /// Test line buffer with CRLF line endings.
    #[test]
    #[serial_test::parallel(env)]
    fn test_line_buffer_crlf() {
        let mut buffer = LineBuffer::new();

        let lines = buffer.process_bytes(b"Line 1\r\nLine 2\r\n");
        assert_eq!(lines, vec!["Line 1", "Line 2"]);
    }

    // ========================================================================
    // Edge Cases
    // ========================================================================

    /// Test detection with unknown agent type (should not detect anything).
    #[test]
    #[serial_test::parallel(env)]
    fn test_unknown_agent_type() {
        let mut detector = AgentMessageDetector::new(AgentType::Unknown("custom".to_string()));

        let data = b"Some text that looks like a message.\n\n";
        let messages = detector.process_data(data);
        let final_msg = detector.flush();

        assert!(
            messages.is_empty(),
            "Unknown agent should not detect messages"
        );
        assert!(final_msg.is_none());
    }

    /// Test flush with no pending data.
    #[test]
    #[serial_test::parallel(env)]
    fn test_flush_empty() {
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
        let msg = detector.flush();
        assert!(msg.is_none());
    }

    /// Test flush with pending message.
    #[test]
    #[serial_test::parallel(env)]
    fn test_flush_pending() {
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);

        // Send message without trailing boundary
        let data = b"\xe2\x8f\xba Pending message.\n";
        let messages = detector.process_data(data);
        assert!(messages.is_empty(), "Message should be buffered");

        let final_msg = detector.flush();
        assert!(final_msg.is_some(), "Flush should emit pending message");
        assert_eq!(final_msg.unwrap().content, "Pending message.");
    }

    /// A stream that ends without a trailing newline: `flush` emits its
    /// final line, as a message of its own or as the end of the message in
    /// progress, and a final line that is a tool start still only ends the
    /// message before it.
    #[test]
    #[serial_test::parallel(env)]
    fn test_flush_emits_final_line_without_newline() {
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
        let data = "\u{23fa} Done, the parser is fixed.".as_bytes();
        assert!(
            detector.process_data(data).is_empty(),
            "no complete line yet"
        );
        let msg = detector.flush().expect("flush emits the final unterminated line");
        assert_eq!(msg.content, "Done, the parser is fixed.");
        assert_eq!(msg.end_byte_offset, data.len() as u64);
        assert!(
            detector.flush().is_none(),
            "a second flush has nothing left"
        );

        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
        let data = "\u{23fa} First line of message.\n\u{23fa} Second line, unterminated".as_bytes();
        assert!(
            detector.process_data(data).is_empty(),
            "the message is still open"
        );
        let msg = detector.flush().expect("flush emits the message in progress");
        assert!(
            msg.content.contains("First line of message.")
                && msg.content.contains("Second line, unterminated"),
            "the final line ends the message in progress: {:?}",
            msg.content
        );

        // The final line arrives split across chunks.
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
        assert!(detector.process_data("\u{23fa} Split acr".as_bytes()).is_empty());
        assert!(detector.process_data("oss chunks".as_bytes()).is_empty());
        assert_eq!(
            detector.flush().map(|msg| msg.content),
            Some("Split across chunks".to_string())
        );

        // A final tool start is a boundary, not message content.
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
        let data = "\u{23fa} I'll create the file.\n\u{2726} Write(test.txt)".as_bytes();
        assert!(detector.process_data(data).is_empty());
        assert_eq!(
            detector.flush().map(|msg| msg.content),
            Some("I'll create the file.".to_string())
        );
        assert!(detector.flush().is_none());
    }

    // ========================================================================
    // Codex Detection Tests
    // ========================================================================

    /// Test detection of Codex messages.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_codex_message() {
        let mut detector = AgentMessageDetector::new(AgentType::Codex);

        // Codex-style conversational message followed by prompt
        let data = b"I'll list the files for you.\nshell> ls -la\n";
        let messages = detector.process_data(data);

        // The shell> prompt should act as a boundary
        assert!(!messages.is_empty(), "Should detect message before prompt");
        assert_eq!(messages[0].content, "I'll list the files for you.");
    }

    // ========================================================================
    // Goose Detection Tests
    // ========================================================================

    /// Test detection of Goose messages.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_goose_message() {
        let mut detector = AgentMessageDetector::new(AgentType::Goose);

        // Goose-style conversational message followed by developer tool
        let data = b"I'll read the file for you.\ndeveloper__read_file: test.txt\n";
        let messages = detector.process_data(data);

        // The developer__ prefix should act as a boundary
        assert!(!messages.is_empty(), "Should detect message before tool");
        assert_eq!(messages[0].content, "I'll read the file for you.");
    }

    /// Test detection of AntiGravity messages.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_antigravity_message() {
        let mut detector = AgentMessageDetector::new(AgentType::AntiGravity);

        // AntiGravity-style conversational message followed by tool
        let data = b"I'll read the file for you.\nExecuting tool: read_file\n";
        let messages = detector.process_data(data);

        // The tool start should act as a boundary
        assert!(!messages.is_empty(), "Should detect message before tool");
        assert_eq!(messages[0].content, "I'll read the file for you.");
    }
}
