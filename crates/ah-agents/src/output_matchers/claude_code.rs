// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code Output Matcher
//!
//! Implements pattern matching for Claude Code's terminal output format.
//!
//! # Claude Code Output Patterns
//!
//! Claude Code uses distinctive Unicode symbols to mark tool executions:
//!
//! ## Tool Start Patterns
//!
//! - `✦ ToolName(args)` - Tool invocation indicator (filled diamond)
//! - `⏺ Message` - Activity indicator (filled circle)
//!
//! ## Tool End/Completion Patterns
//!
//! - `✓ Result message` - Success indicator (checkmark)
//! - `✗ Error message` - Failure indicator (X mark)
//!
//! ## Example Output
//!
//! ```text
//! ⏺ I'll create the file for you.
//!
//! ✦ Write(file.txt)
//!   Creating file with content...
//!
//! ✓ Created file.txt (42 bytes)
//!
//! ⏺ The file has been created successfully.
//! ```
//!
//! # Pattern Recognition
//!
//! The matcher extracts tool names from patterns like:
//! - `✦ Write(file.txt)` -> tool_name = "Write"
//! - `✦ Read(path)` -> tool_name = "Read"
//! - `✦ Bash(command)` -> tool_name = "Bash"
//!
//! The tool name is everything between `✦ ` and the first `(`.

use ah_core::observed_events::AgentType;
use ah_recorder::{LineIndex, TerminalState};

use super::{AgentOutputMatcher, find_indicator_line_default};

/// Unicode symbols used by Claude Code in terminal output.
///
/// These constants define the patterns used to identify different
/// parts of Claude Code's output format.
pub mod symbols {
    /// Tool invocation indicator (filled diamond: ✦)
    pub const TOOL_START: char = '✦';
    /// Activity/message indicator (filled circle: ⏺)
    pub const ACTIVITY: char = '⏺';
    /// Success/completion indicator (checkmark: ✓)
    pub const SUCCESS: char = '✓';
    /// Failure/error indicator (X mark: ✗)
    pub const FAILURE: char = '✗';
}

/// Output matcher for Claude Code agent.
///
/// This matcher identifies tool executions in Claude Code's terminal output
/// by recognizing the distinctive Unicode symbol patterns it uses.
///
/// # Example
///
/// ```rust,ignore
/// use ah_agents::output_matchers::{AgentOutputMatcher, ClaudeCodeOutputMatcher};
///
/// let matcher = ClaudeCodeOutputMatcher::new();
///
/// // Detect tool start
/// assert_eq!(
///     matcher.is_tool_start("✦ Write(file.txt)"),
///     Some("Write".to_string())
/// );
///
/// // Detect tool end
/// assert!(matcher.is_tool_end("✓ Created file.txt (42 bytes)", "Write"));
/// ```
#[derive(Debug, Clone, Default)]
pub struct ClaudeCodeOutputMatcher {
    /// Maximum number of lines to search for an empty line after a snapshot
    max_search_lines: usize,
}

impl ClaudeCodeOutputMatcher {
    /// Create a new Claude Code output matcher with default settings.
    pub fn new() -> Self {
        Self {
            max_search_lines: 5,
        }
    }

    /// Create a new matcher with a custom search distance.
    ///
    /// # Arguments
    ///
    /// * `max_search_lines` - Maximum number of lines to search for empty line
    pub fn with_max_search_lines(max_search_lines: usize) -> Self {
        Self { max_search_lines }
    }

    /// Extract tool name from a tool start line.
    ///
    /// Parses lines like `✦ Write(file.txt)` to extract `Write`.
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to parse
    ///
    /// # Returns
    ///
    /// The tool name if the line matches the pattern, `None` otherwise.
    fn extract_tool_name(line: &str) -> Option<String> {
        let trimmed = line.trim();

        // Check if line starts with tool symbol
        if !trimmed.starts_with(symbols::TOOL_START) {
            return None;
        }

        // Skip the symbol and any whitespace
        let after_symbol = trimmed[symbols::TOOL_START.len_utf8()..].trim_start();

        // Find the opening parenthesis
        if let Some(paren_pos) = after_symbol.find('(') {
            let tool_name = after_symbol[..paren_pos].trim();
            if !tool_name.is_empty() {
                return Some(tool_name.to_string());
            }
        }

        None
    }

    /// Check if a line is a Claude Code status message (activity, success, failure).
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to check
    ///
    /// # Returns
    ///
    /// `true` if the line is a status message, `false` otherwise.
    pub fn is_status_line(line: &str) -> bool {
        let trimmed = line.trim();
        trimmed.starts_with(symbols::ACTIVITY)
            || trimmed.starts_with(symbols::SUCCESS)
            || trimmed.starts_with(symbols::FAILURE)
    }
}

impl AgentOutputMatcher for ClaudeCodeOutputMatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::ClaudeCode
    }

    fn is_tool_start(&self, line_content: &str) -> Option<String> {
        Self::extract_tool_name(line_content)
    }

    fn is_tool_end(&self, line_content: &str, _tool_name: &str) -> bool {
        let trimmed = line_content.trim();

        // A tool execution ends when we see a success or failure indicator
        trimmed.starts_with(symbols::SUCCESS) || trimmed.starts_with(symbols::FAILURE)
    }

    fn find_indicator_line(
        &self,
        terminal: &TerminalState,
        _tool_start_line: LineIndex,
        snapshot_line: LineIndex,
    ) -> LineIndex {
        find_indicator_line_default(terminal, snapshot_line, self.max_search_lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies tool start detection with various Claude Code patterns.
    #[test]
    fn test_claude_code_output_matcher_tool_start() {
        let matcher = ClaudeCodeOutputMatcher::new();

        // Standard tool invocations
        assert_eq!(
            matcher.is_tool_start("✦ Write(file.txt)"),
            Some("Write".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("✦ Read(src/main.rs)"),
            Some("Read".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("✦ Bash(ls -la)"),
            Some("Bash".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("✦ Edit(file.txt)"),
            Some("Edit".to_string())
        );

        // With leading whitespace
        assert_eq!(
            matcher.is_tool_start("  ✦ Write(file.txt)"),
            Some("Write".to_string())
        );

        // Multi-word tool names
        assert_eq!(
            matcher.is_tool_start("✦ WebSearch(query)"),
            Some("WebSearch".to_string())
        );

        // Non-tool lines should return None
        assert_eq!(matcher.is_tool_start("⏺ I'll help you"), None);
        assert_eq!(matcher.is_tool_start("✓ Created file"), None);
        assert_eq!(matcher.is_tool_start("✗ Error occurred"), None);
        assert_eq!(matcher.is_tool_start("Just some text"), None);
        assert_eq!(matcher.is_tool_start(""), None);

        // Tool symbol without parentheses
        assert_eq!(matcher.is_tool_start("✦ NoParens"), None);
    }

    /// Verifies tool end detection with Claude Code patterns.
    #[test]
    fn test_claude_code_output_matcher_tool_end() {
        let matcher = ClaudeCodeOutputMatcher::new();

        // Success indicators should end tool execution
        assert!(matcher.is_tool_end("✓ Created file.txt (42 bytes)", "Write"));
        assert!(matcher.is_tool_end("✓ Read 100 bytes", "Read"));
        assert!(matcher.is_tool_end("  ✓ Done", "Bash"));

        // Failure indicators should also end tool execution
        assert!(matcher.is_tool_end("✗ Error: file not found", "Read"));
        assert!(matcher.is_tool_end("✗ Command failed with exit code 1", "Bash"));

        // Non-ending lines
        assert!(!matcher.is_tool_end("⏺ Processing...", "Write"));
        assert!(!matcher.is_tool_end("Output from command", "Bash"));
        assert!(!matcher.is_tool_end("  ", "Read"));
        assert!(!matcher.is_tool_end("", "Write"));
    }

    /// Verifies indicator position finding with terminal state.
    #[test]
    fn test_claude_code_output_matcher_indicator_position() {
        let matcher = ClaudeCodeOutputMatcher::new();
        let mut terminal = TerminalState::new(24, 80);

        // Simulate Claude Code output
        // Line 0: Status message
        terminal.process_data(b"* I'll create the file for you.\n");
        // Line 1: Empty line
        terminal.process_data(b"\n");
        // Line 2: Tool start
        terminal.process_data(b"T Write(file.txt)\n");
        // Line 3: Tool output
        terminal.process_data(b"  Creating file with content...\n");
        // Line 4: Empty line
        terminal.process_data(b"\n");
        // Line 5: Success indicator
        terminal.process_data(b"V Created file.txt (42 bytes)\n");
        // Line 6: Empty line - ideal indicator position
        terminal.process_data(b"\n");

        // Snapshot at the success line (line 5)
        let tool_start_line = LineIndex(2);
        let snapshot_line = LineIndex(5);

        let indicator_line = matcher.find_indicator_line(&terminal, tool_start_line, snapshot_line);

        // Should find the next empty line after the snapshot line
        // The line indices depend on how TerminalState counts lines with newlines
        // The actual indicator line should be within range [snapshot_line, snapshot_line + max_search_lines]
        assert!(
            indicator_line.as_usize() >= snapshot_line.as_usize(),
            "Indicator line should be at or after snapshot line"
        );
        assert!(
            indicator_line.as_usize() <= snapshot_line.as_usize() + matcher.max_search_lines,
            "Indicator line should be within search range"
        );

        // Verify the content at the indicator line is empty
        if let Some(content) = terminal.line_content_by_line_index(indicator_line) {
            assert!(
                content.trim().is_empty(),
                "Indicator line should have empty content, got: '{}'",
                content
            );
        }
    }

    /// Verifies indicator falls back when no empty line is found.
    #[test]
    fn test_claude_code_output_matcher_indicator_fallback() {
        let matcher = ClaudeCodeOutputMatcher::with_max_search_lines(2);
        let mut terminal = TerminalState::new(24, 80);

        // Output without empty lines within search range (using .as_bytes() for Unicode)
        terminal.process_data("\u{2726} Write(file.txt)\n".as_bytes());
        terminal.process_data(b"  Line 1 of content\n");
        terminal.process_data(b"  Line 2 of content\n");
        terminal.process_data(b"  Line 3 of content\n");
        terminal.process_data(b"  Line 4 of content\n");

        let tool_start_line = LineIndex(0);
        let snapshot_line = LineIndex(1);

        let indicator_line = matcher.find_indicator_line(&terminal, tool_start_line, snapshot_line);

        // Should fall back to snapshot line since no empty line within 2 lines
        assert_eq!(indicator_line, LineIndex(1));
    }

    /// Verifies status line detection.
    #[test]
    fn test_claude_code_is_status_line() {
        assert!(ClaudeCodeOutputMatcher::is_status_line("⏺ Processing"));
        assert!(ClaudeCodeOutputMatcher::is_status_line("✓ Done"));
        assert!(ClaudeCodeOutputMatcher::is_status_line("✗ Error"));
        assert!(ClaudeCodeOutputMatcher::is_status_line("  ⏺ With indent"));

        assert!(!ClaudeCodeOutputMatcher::is_status_line("✦ Tool(args)"));
        assert!(!ClaudeCodeOutputMatcher::is_status_line("Regular text"));
        assert!(!ClaudeCodeOutputMatcher::is_status_line(""));
    }

    /// Verifies agent type is correctly returned.
    #[test]
    fn test_claude_code_output_matcher_agent_type() {
        let matcher = ClaudeCodeOutputMatcher::new();
        assert_eq!(matcher.agent_type(), AgentType::ClaudeCode);
    }
}
