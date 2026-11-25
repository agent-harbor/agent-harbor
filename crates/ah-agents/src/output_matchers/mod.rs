// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Output Pattern Matching for Terminal Line Mapping
//!
//! This module provides agent-specific pattern matchers that identify tool execution
//! boundaries and agent messages in terminal output. Different AI coding agents display
//! tool executions and messages in recognizable patterns, and these matchers help:
//!
//! 1. **Find tool execution start**: Identify the first on-screen line for a tool execution
//! 2. **Find indicator position**: Determine where to place snapshot indicators
//!    (preferring empty lines after output)
//! 3. **Detect agent messages**: Identify text the agent displays to explain its reasoning
//! 4. **Extract message content**: Get clean text from agent messages (stripping ANSI codes)
//!
//! # Agent Output Patterns
//!
//! ## Claude Code
//! ```text
//! ⏺ I'll create the file for you.
//!
//! ✦ Write(file.txt)
//!   Creating file with content...
//!
//! ✓ Created file.txt (42 bytes)
//!
//! ←── Snapshot indicator goes here
//! ```
//!
//! ## Codex
//! ```text
//! shell> cat file.txt
//! [output lines...]
//!
//! ←── Snapshot indicator goes here
//! ```
//!
//! ## Goose
//! ```text
//! developer__shell: ls -la
//! total 8
//! -rw-r--r-- 1 user staff 42 ...
//!
//! ←── Snapshot indicator goes here
//! ```
//!
//! # Architecture
//!
//! The [`AgentOutputMatcher`] trait defines the interface for agent-specific pattern matching.
//! Each agent implementation (e.g., [`ClaudeCodeOutputMatcher`]) provides patterns tailored
//! to that agent's terminal output format.
//!
//! The matchers are used by the SessionViewer to determine the line a snapshot (a moment)
//! belongs to, so the branch point it marks lines up with the tool execution that
//! triggered it.
//!
//! # Agent Message Detection
//!
//! Agent messages are the text that an agent displays to explain its reasoning
//! (e.g., "I'll create a file for you", "Let me search for that function").
//! Without capturing agent messages, the `ObservedEventTimeline` only contains
//! tool executions but misses the agent's explanations, making forked sessions
//! feel incomplete.
//!
//! Each agent has distinct patterns for messages vs tool output:
//! - **Claude Code**: Messages start with ⏺ (activity indicator) or appear without tool prefixes
//! - **Codex**: Messages appear between `shell>` prompts
//! - **Goose**: Messages appear between `developer__*` tool blocks
//! - **ZCode**: Messages are the transcript rows that are neither a `Tool <name> <state>` /
//!   `Read <path>` title nor an indented tool detail, with the sidebar cut off

pub mod agy;
pub mod claude_code;
pub mod codex;
pub mod goose;
pub mod grok;
pub mod minimax_code;
pub mod opencode;
pub mod zcode;

mod text_utils;

pub use agy::AntiGravityOutputMatcher;
pub use claude_code::ClaudeCodeOutputMatcher;
pub use codex::CodexOutputMatcher;
pub use goose::GooseOutputMatcher;
pub use grok::GrokOutputMatcher;
pub use minimax_code::MinimaxCodeOutputMatcher;
pub use opencode::OpenCodeOutputMatcher;
pub use text_utils::{MessageBuffer, strip_ansi_codes};
pub use zcode::ZcodeOutputMatcher;

use ah_core::observed_events::AgentType;
use ah_recorder::{LineIndex, TerminalState};

/// Trait for agent-specific terminal output pattern matching.
///
/// Implementations of this trait understand the unique output patterns of different
/// AI coding agents and can identify:
/// - Where tool executions begin in the terminal output
/// - Where tool executions end
/// - The optimal line for placing snapshot indicators
///
/// # Thread Safety
///
/// Implementations must be `Send + Sync` to allow use across threads, particularly
/// for async rendering operations in the TUI.
///
/// # Example
///
/// ```rust,ignore
/// use ah_agents::output_matchers::{AgentOutputMatcher, ClaudeCodeOutputMatcher};
/// use ah_recorder::{TerminalState, LineIndex};
///
/// let matcher = ClaudeCodeOutputMatcher::new();
/// let terminal = TerminalState::new(24, 80);
///
/// // Check if a line starts a tool execution
/// if let Some(tool_name) = matcher.is_tool_start("✦ Write(file.txt)") {
///     println!("Found tool: {}", tool_name);
/// }
/// ```
pub trait AgentOutputMatcher: Send + Sync {
    /// Returns the agent type this matcher handles.
    ///
    /// This is used to select the appropriate matcher based on the session's
    /// agent type.
    fn agent_type(&self) -> AgentType;

    /// Check if a line marks the start of a tool execution.
    ///
    /// Returns `Some(tool_name)` if this line starts a tool execution,
    /// where `tool_name` is the name of the tool being invoked.
    /// Returns `None` if this line does not start a tool execution.
    ///
    /// # Arguments
    ///
    /// * `line_content` - The text content of the terminal line (without ANSI codes)
    ///
    /// # Returns
    ///
    /// * `Some(String)` - The tool name if this line starts a tool execution
    /// * `None` - If this line does not start a tool execution
    fn is_tool_start(&self, line_content: &str) -> Option<String>;

    /// Check if a line marks the end of a tool execution's output.
    ///
    /// This is used to determine when a tool's output has completed, which
    /// helps in finding the optimal position for snapshot indicators.
    ///
    /// # Arguments
    ///
    /// * `line_content` - The text content of the terminal line (without ANSI codes)
    /// * `tool_name` - The name of the tool that started the execution
    ///
    /// # Returns
    ///
    /// * `true` - If this line marks the end of the tool's output
    /// * `false` - If the tool's output may continue on subsequent lines
    fn is_tool_end(&self, line_content: &str, tool_name: &str) -> bool;

    /// Find the best line for placing a snapshot indicator after a tool execution.
    ///
    /// Given the tool start line and current terminal state, this method returns
    /// the line index where the snapshot indicator should appear. The preference
    /// is to place indicators on empty lines after the tool output, but if no
    /// empty line is found, the last output line is used as a fallback.
    ///
    /// # Arguments
    ///
    /// * `terminal` - The terminal state containing line content
    /// * `tool_start_line` - The line index where the tool execution started
    /// * `snapshot_line` - The line index where the snapshot was recorded
    ///
    /// # Returns
    ///
    /// The [`LineIndex`] where the snapshot indicator should be placed.
    ///
    /// # Algorithm
    ///
    /// 1. Start from the snapshot line (where the cursor was when snapshot was taken)
    /// 2. Look for an empty line within a reasonable range after the snapshot
    /// 3. If found, place indicator there (visual separation from output)
    /// 4. If not found, use the snapshot line itself (cursor position at snapshot time)
    fn find_indicator_line(
        &self,
        terminal: &TerminalState,
        tool_start_line: LineIndex,
        snapshot_line: LineIndex,
    ) -> LineIndex;

    /// Check if a line is an agent message (not tool output or tool invocation).
    ///
    /// Agent messages are the text the agent displays to explain its reasoning,
    /// such as "I'll create a file for you" or "Let me search for that function".
    /// This method distinguishes agent messages from:
    /// - Tool invocation lines (detected by `is_tool_start`)
    /// - Tool output lines (indented content, command results)
    /// - Tool completion lines (detected by `is_tool_end`)
    /// - Empty lines
    ///
    /// # Arguments
    ///
    /// * `line_content` - The text content of the terminal line (may contain ANSI codes)
    ///
    /// # Returns
    ///
    /// * `true` - If this line is an agent message
    /// * `false` - If this line is tool-related content or empty
    ///
    /// # Implementation Notes
    ///
    /// Each agent has distinct patterns:
    /// - **Claude Code**: Messages start with ⏺ or appear without tool prefixes (✦/✓/✗)
    /// - **Codex**: Messages appear as text without `shell>` or `python>` prefixes
    /// - **Goose**: Messages appear without `developer__*:` prefixes
    fn is_agent_message(&self, line_content: &str) -> bool;

    /// Extract clean message content from an agent message line.
    ///
    /// This method removes:
    /// - ANSI escape codes (colors, cursor movement, etc.)
    /// - Agent-specific prefixes (like ⏺ for Claude Code)
    /// - Leading/trailing whitespace
    ///
    /// # Arguments
    ///
    /// * `line_content` - The raw text content of the terminal line
    ///
    /// # Returns
    ///
    /// * `Some(String)` - The clean message text if this is an agent message
    /// * `None` - If this is not an agent message
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let matcher = ClaudeCodeOutputMatcher::new();
    /// assert_eq!(
    ///     matcher.extract_message_content("⏺ I'll create the file."),
    ///     Some("I'll create the file.".to_string())
    /// );
    /// ```
    fn extract_message_content(&self, line_content: &str) -> Option<String>;

    /// Check if a line is tool output (indented content, command results, etc.).
    ///
    /// This helps distinguish between:
    /// - Agent messages (the agent's explanatory text)
    /// - Tool output (results from tool execution)
    ///
    /// Tool output typically appears:
    /// - Indented under tool invocations
    /// - After command prompts
    /// - Between tool start and tool end markers
    ///
    /// # Arguments
    ///
    /// * `line_content` - The text content of the terminal line
    ///
    /// # Returns
    ///
    /// * `true` - If this line appears to be tool output
    /// * `false` - If this line is not tool output
    fn is_tool_output(&self, line_content: &str) -> bool;
}

/// Get an output matcher for the given agent type.
///
/// Returns the appropriate matcher implementation for the specified agent type,
/// or `None` if no matcher is available for that agent.
///
/// # Arguments
///
/// * `agent_type` - The type of agent to get a matcher for
///
/// # Returns
///
/// * `Some(Box<dyn AgentOutputMatcher>)` - A boxed matcher for the agent type
/// * `None` - If no matcher is available for the agent type
///
/// # Example
///
/// ```rust,ignore
/// use ah_agents::output_matchers::get_matcher_for_agent;
/// use ah_core::observed_events::AgentType;
///
/// if let Some(matcher) = get_matcher_for_agent(&AgentType::ClaudeCode) {
///     // Use the matcher...
/// }
/// ```
pub fn get_matcher_for_agent(agent_type: &AgentType) -> Option<Box<dyn AgentOutputMatcher>> {
    match agent_type {
        AgentType::ClaudeCode => Some(Box::new(ClaudeCodeOutputMatcher::new())),
        AgentType::Codex => Some(Box::new(CodexOutputMatcher::new())),
        AgentType::Goose => Some(Box::new(GooseOutputMatcher::new())),
        AgentType::OpenCode => Some(Box::new(OpenCodeOutputMatcher::new())),
        AgentType::Grok => Some(Box::new(GrokOutputMatcher::new())),
        AgentType::MinimaxCode => Some(Box::new(MinimaxCodeOutputMatcher::new())),
        AgentType::AntiGravity => Some(Box::new(AntiGravityOutputMatcher::new())),
        AgentType::Zcode => Some(Box::new(ZcodeOutputMatcher::new())),
        _ => None,
    }
}

/// Default implementation for finding the indicator line.
///
/// This provides common logic that can be reused by matcher implementations.
/// It searches for an empty line after the snapshot position, with a configurable
/// maximum search distance.
///
/// # Arguments
///
/// * `terminal` - The terminal state containing line content
/// * `snapshot_line` - The line index where the snapshot was recorded
/// * `max_search_lines` - Maximum number of lines to search for an empty line
///
/// # Returns
///
/// The [`LineIndex`] where the indicator should be placed.
pub fn find_indicator_line_default(
    terminal: &TerminalState,
    snapshot_line: LineIndex,
    max_search_lines: usize,
) -> LineIndex {
    // `snapshot_line` is absolute, so the search ends at the newest absolute
    // line: the count of lines held stops growing once the scrollback passes
    // its cap (specs/ah-agent-record.md section 7.7).
    let total_lines = terminal.total_output_lines();

    // Start from the snapshot line and look for an empty line
    for offset in 0..=max_search_lines {
        let check_line = LineIndex(snapshot_line.as_usize() + offset);

        if check_line.as_usize() >= total_lines {
            break;
        }

        if let Some(content) = terminal.line_content_by_line_index(check_line) {
            // Check if this line is empty or contains only whitespace
            if content.trim().is_empty() {
                return check_line;
            }
        }
    }

    // No empty line found, use the snapshot line itself
    snapshot_line
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies get_matcher_for_agent returns correct matcher types.
    #[test]
    #[serial_test::parallel(env)]
    fn test_get_matcher_for_agent() {
        // Test Claude Code matcher
        let matcher = get_matcher_for_agent(&AgentType::ClaudeCode);
        assert!(matcher.is_some());
        assert_eq!(matcher.unwrap().agent_type(), AgentType::ClaudeCode);

        // Test Codex matcher
        let matcher = get_matcher_for_agent(&AgentType::Codex);
        assert!(matcher.is_some());
        assert_eq!(matcher.unwrap().agent_type(), AgentType::Codex);

        // Test Goose matcher
        let matcher = get_matcher_for_agent(&AgentType::Goose);
        assert!(matcher.is_some());
        assert_eq!(matcher.unwrap().agent_type(), AgentType::Goose);

        // Test OpenCode matcher
        let matcher = get_matcher_for_agent(&AgentType::OpenCode);
        assert!(matcher.is_some());
        assert_eq!(matcher.unwrap().agent_type(), AgentType::OpenCode);

        // Test Grok matcher (M9 inline TUI patterns)
        let matcher = get_matcher_for_agent(&AgentType::Grok);
        assert!(matcher.is_some());
        assert_eq!(matcher.unwrap().agent_type(), AgentType::Grok);

        // Test AntiGravity matcher
        let matcher = get_matcher_for_agent(&AgentType::AntiGravity);
        assert!(matcher.is_some());
        assert_eq!(matcher.unwrap().agent_type(), AgentType::AntiGravity);

        // Test unknown agent type
        let matcher = get_matcher_for_agent(&AgentType::MockAgent);
        assert!(matcher.is_none());
    }

    /// Verifies find_indicator_line_default finds empty lines correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_find_indicator_line_default_finds_empty_line() {
        let mut terminal = TerminalState::new(24, 80);

        // Add some lines with content
        terminal.process_data(b"Line 1: Some content\n");
        terminal.process_data(b"Line 2: More content\n");
        terminal.process_data(b"\n"); // Empty line at index 2
        terminal.process_data(b"Line 4: Final content\n");

        // Snapshot at line 1, should find empty line at index 2
        let indicator_line = find_indicator_line_default(&terminal, LineIndex(1), 3);
        assert_eq!(indicator_line, LineIndex(2));
    }

    /// Verifies find_indicator_line_default falls back to snapshot line.
    #[test]
    #[serial_test::parallel(env)]
    fn test_find_indicator_line_default_falls_back_to_snapshot_line() {
        let mut terminal = TerminalState::new(24, 80);

        // Add lines with no empty lines nearby
        terminal.process_data(b"Line 0: Content A\n");
        terminal.process_data(b"Line 1: Content B\n");
        terminal.process_data(b"Line 2: Content C\n");
        terminal.process_data(b"Line 3: Content D\n");
        terminal.process_data(b"Line 4: Content E\n");

        // Snapshot at line 1, no empty line within search range
        let indicator_line = find_indicator_line_default(&terminal, LineIndex(1), 2);
        assert_eq!(indicator_line, LineIndex(1));
    }

    /// Verifies find_indicator_line_default searches in absolute line numbers
    /// once the scrollback has passed its cap and lines have dropped off the
    /// top, instead of stopping at the count of lines still held.
    #[test]
    #[serial_test::parallel(env)]
    fn test_find_indicator_line_default_past_the_scrollback_cap() {
        let mut terminal = TerminalState::new_with_scrollback(5, 40, 10);
        for n in 1..=30 {
            terminal.process_data(format!("line {n}\r\n").as_bytes());
        }
        terminal.process_data(b"tool output\r\n\r\nafter\r\n");
        assert!(terminal.total_output_lines() > terminal.total_output_lines_in_memory());

        // Absolute lines: `line n` is n - 1, `tool output` 30, the blank 31.
        assert_eq!(
            terminal.line_content_by_line_index(LineIndex(30)).as_deref(),
            Some("tool output")
        );
        let indicator_line = find_indicator_line_default(&terminal, LineIndex(30), 3);
        assert_eq!(indicator_line, LineIndex(31));
    }

    /// Verifies find_indicator_line_default handles whitespace-only lines.
    #[test]
    #[serial_test::parallel(env)]
    fn test_find_indicator_line_default_handles_whitespace() {
        let mut terminal = TerminalState::new(24, 80);

        // Add lines with a whitespace-only line
        terminal.process_data(b"Line 0: Content\n");
        terminal.process_data(b"Line 1: More content\n");
        terminal.process_data(b"   \n"); // Whitespace-only line at index 2
        terminal.process_data(b"Line 3: Final\n");

        // Snapshot at line 1, should find whitespace line at index 2
        let indicator_line = find_indicator_line_default(&terminal, LineIndex(1), 3);
        assert_eq!(indicator_line, LineIndex(2));
    }
}
