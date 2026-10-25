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

use super::text_utils::strip_ansi_codes;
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

    /// Check if a line is an agent message (starts with activity indicator ⏺).
    ///
    /// In Claude Code, agent messages are preceded by the activity indicator (⏺).
    /// This distinguishes them from:
    /// - Tool invocations (✦)
    /// - Success indicators (✓)
    /// - Failure indicators (✗)
    /// - Tool output (indented text)
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to check
    ///
    /// # Returns
    ///
    /// `true` if this is an agent message, `false` otherwise.
    pub fn is_activity_message(line: &str) -> bool {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();
        trimmed.starts_with(symbols::ACTIVITY)
    }

    /// Extract message content from an activity line.
    ///
    /// Removes the activity indicator (⏺) and any ANSI codes to get clean text.
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to parse
    ///
    /// # Returns
    ///
    /// The message content without the activity indicator, or `None` if not an activity line.
    pub fn extract_activity_content(line: &str) -> Option<String> {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();

        if !trimmed.starts_with(symbols::ACTIVITY) {
            return None;
        }

        // Skip the activity symbol and any following whitespace
        let after_symbol = trimmed[symbols::ACTIVITY.len_utf8()..].trim_start();
        if after_symbol.is_empty() {
            // Activity indicator with no content (just a visual marker)
            return None;
        }

        Some(after_symbol.to_string())
    }

    /// Check if a line appears to be tool output (indented content).
    ///
    /// Claude Code typically indents tool output with 2+ spaces. This helps
    /// distinguish tool output from agent messages.
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to check
    ///
    /// # Returns
    ///
    /// `true` if this appears to be tool output, `false` otherwise.
    pub fn is_indented_output(line: &str) -> bool {
        let clean = strip_ansi_codes(line);

        // Empty lines are not tool output
        if clean.trim().is_empty() {
            return false;
        }

        // Check if line starts with at least 2 spaces
        let leading_spaces = clean.chars().take_while(|c| *c == ' ').count();
        leading_spaces >= 2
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

    fn is_agent_message(&self, line_content: &str) -> bool {
        // Strip ANSI codes for clean analysis
        let clean = strip_ansi_codes(line_content);
        let trimmed = clean.trim();

        // Empty lines are not messages
        if trimmed.is_empty() {
            return false;
        }

        // Activity indicator (⏺) marks agent messages
        if trimmed.starts_with(symbols::ACTIVITY) {
            // Make sure there's actual content after the indicator
            let after_symbol = trimmed[symbols::ACTIVITY.len_utf8()..].trim();
            return !after_symbol.is_empty();
        }

        // Tool-related lines are NOT agent messages
        if trimmed.starts_with(symbols::TOOL_START) {
            return false;
        }
        if trimmed.starts_with(symbols::SUCCESS) {
            return false;
        }
        if trimmed.starts_with(symbols::FAILURE) {
            return false;
        }

        // Indented lines (tool output) are NOT agent messages
        if Self::is_indented_output(line_content) {
            return false;
        }

        // Plain text without any prefix could be a continuation of an agent message
        // but we're conservative here - only ⏺ prefixed lines are definite messages
        false
    }

    fn extract_message_content(&self, line_content: &str) -> Option<String> {
        if !self.is_agent_message(line_content) {
            return None;
        }

        Self::extract_activity_content(line_content)
    }

    fn is_tool_output(&self, line_content: &str) -> bool {
        let clean = strip_ansi_codes(line_content);
        let trimmed = clean.trim();

        // Empty lines are not tool output
        if trimmed.is_empty() {
            return false;
        }

        // Success/failure indicators are tool completion, not output
        if trimmed.starts_with(symbols::SUCCESS) || trimmed.starts_with(symbols::FAILURE) {
            return false;
        }

        // Tool start is not output
        if trimmed.starts_with(symbols::TOOL_START) {
            return false;
        }

        // Activity messages are not tool output
        if trimmed.starts_with(symbols::ACTIVITY) {
            return false;
        }

        // Indented content is typically tool output
        Self::is_indented_output(line_content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies tool start detection with various Claude Code patterns.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_claude_code_output_matcher_agent_type() {
        let matcher = ClaudeCodeOutputMatcher::new();
        assert_eq!(matcher.agent_type(), AgentType::ClaudeCode);
    }

    // ========================================================================
    // Agent Message Detection Tests
    // ========================================================================

    /// Verifies agent message detection with activity indicator.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_code_is_agent_message() {
        let matcher = ClaudeCodeOutputMatcher::new();

        // Activity messages should be detected
        assert!(matcher.is_agent_message("⏺ I'll create the file for you."));
        assert!(matcher.is_agent_message("⏺ Let me search for that function."));
        assert!(matcher.is_agent_message("  ⏺ With leading whitespace"));

        // Tool lines should NOT be detected as messages
        assert!(!matcher.is_agent_message("✦ Write(file.txt)"));
        assert!(!matcher.is_agent_message("✓ Created file.txt"));
        assert!(!matcher.is_agent_message("✗ Error occurred"));

        // Empty and whitespace lines should NOT be messages
        assert!(!matcher.is_agent_message(""));
        assert!(!matcher.is_agent_message("   "));

        // Indented tool output should NOT be messages
        assert!(!matcher.is_agent_message("  Creating file..."));
        assert!(!matcher.is_agent_message("    File content here"));

        // Activity indicator with no content is NOT a message
        assert!(!matcher.is_agent_message("⏺ "));
        assert!(!matcher.is_agent_message("⏺"));
    }

    /// Verifies agent message detection with ANSI codes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_code_is_agent_message_with_ansi() {
        let matcher = ClaudeCodeOutputMatcher::new();

        // Activity message with color codes
        assert!(matcher.is_agent_message("\x1b[34m⏺\x1b[0m I'll help you"));

        // Tool line with color codes should NOT be a message
        assert!(!matcher.is_agent_message("\x1b[33m✦\x1b[0m Write(file.txt)"));
    }

    /// Verifies message content extraction.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_code_extract_message_content() {
        let matcher = ClaudeCodeOutputMatcher::new();

        // Basic extraction
        assert_eq!(
            matcher.extract_message_content("⏺ I'll create the file for you."),
            Some("I'll create the file for you.".to_string())
        );

        // With ANSI codes
        assert_eq!(
            matcher.extract_message_content("\x1b[34m⏺\x1b[0m Hello world"),
            Some("Hello world".to_string())
        );

        // Non-message lines should return None
        assert_eq!(matcher.extract_message_content("✦ Write(file.txt)"), None);
        assert_eq!(matcher.extract_message_content("  Tool output"), None);
        assert_eq!(matcher.extract_message_content(""), None);
    }

    /// Verifies tool output detection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_code_is_tool_output() {
        let matcher = ClaudeCodeOutputMatcher::new();

        // Indented lines are tool output
        assert!(matcher.is_tool_output("  Creating file..."));
        assert!(matcher.is_tool_output("    File content here"));
        assert!(matcher.is_tool_output("   Output with 3 spaces"));

        // Non-indented lines are NOT tool output
        assert!(!matcher.is_tool_output("⏺ Agent message"));
        assert!(!matcher.is_tool_output("✦ Tool invocation"));
        assert!(!matcher.is_tool_output("✓ Success"));
        assert!(!matcher.is_tool_output("✗ Failure"));

        // Empty lines are NOT tool output
        assert!(!matcher.is_tool_output(""));
        assert!(!matcher.is_tool_output("   ")); // whitespace-only is not tool output
    }

    /// Verifies activity message detection helper.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_code_is_activity_message() {
        assert!(ClaudeCodeOutputMatcher::is_activity_message("⏺ Processing"));
        assert!(ClaudeCodeOutputMatcher::is_activity_message(
            "  ⏺ With indent"
        ));

        // With ANSI
        assert!(ClaudeCodeOutputMatcher::is_activity_message(
            "\x1b[34m⏺\x1b[0m Colored"
        ));

        // Not activity messages
        assert!(!ClaudeCodeOutputMatcher::is_activity_message("✦ Tool"));
        assert!(!ClaudeCodeOutputMatcher::is_activity_message("Plain text"));
    }

    /// Verifies activity content extraction helper.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_code_extract_activity_content() {
        assert_eq!(
            ClaudeCodeOutputMatcher::extract_activity_content("⏺ Hello world"),
            Some("Hello world".to_string())
        );

        // With leading whitespace
        assert_eq!(
            ClaudeCodeOutputMatcher::extract_activity_content("  ⏺ Indented"),
            Some("Indented".to_string())
        );

        // Empty content
        assert_eq!(
            ClaudeCodeOutputMatcher::extract_activity_content("⏺ "),
            None
        );
        assert_eq!(ClaudeCodeOutputMatcher::extract_activity_content("⏺"), None);

        // Not an activity line
        assert_eq!(
            ClaudeCodeOutputMatcher::extract_activity_content("Not activity"),
            None
        );
    }

    /// Verifies indented output detection helper.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_code_is_indented_output() {
        // 2+ spaces counts as indented
        assert!(ClaudeCodeOutputMatcher::is_indented_output("  Two spaces"));
        assert!(ClaudeCodeOutputMatcher::is_indented_output(
            "    Four spaces"
        ));

        // Less than 2 spaces is NOT indented
        assert!(!ClaudeCodeOutputMatcher::is_indented_output(" One space"));
        assert!(!ClaudeCodeOutputMatcher::is_indented_output("No spaces"));

        // Empty or whitespace-only is NOT indented output
        assert!(!ClaudeCodeOutputMatcher::is_indented_output(""));
        assert!(!ClaudeCodeOutputMatcher::is_indented_output("  "));
    }

    /// Test message detection with unicode content.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_code_message_detection_unicode() {
        let matcher = ClaudeCodeOutputMatcher::new();

        // Unicode in message content
        assert!(matcher.is_agent_message("⏺ Creating file: \u{4e2d}\u{6587}.txt"));
        assert_eq!(
            matcher.extract_message_content("⏺ Creating file: \u{4e2d}\u{6587}.txt"),
            Some("Creating file: \u{4e2d}\u{6587}.txt".to_string())
        );

        // Emoji in message
        assert!(matcher.is_agent_message("⏺ Done! \u{2728}"));
        assert_eq!(
            matcher.extract_message_content("⏺ Done! \u{2728}"),
            Some("Done! \u{2728}".to_string())
        );
    }
}
