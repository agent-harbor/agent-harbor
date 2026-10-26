// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Goose Output Matcher
//!
//! Implements pattern matching for Block's Goose agent's terminal output format.
//!
//! # Goose Output Patterns
//!
//! Goose uses a distinctive `developer__*` prefix pattern for tool invocations:
//!
//! ## Tool Start Patterns
//!
//! - `developer__shell: command` - Shell command execution
//! - `developer__read_file: path` - File read operation
//! - `developer__write_file: path` - File write operation
//! - `developer__*: args` - Generic developer tool pattern
//!
//! ## Example Output
//!
//! ```text
//! developer__shell: ls -la
//! total 8
//! -rw-r--r-- 1 user staff 42 Jan 15 10:00 file.txt
//! -rw-r--r-- 1 user staff 24 Jan 15 10:01 other.txt
//!
//! developer__read_file: file.txt
//! Hello, World!
//! This is the content.
//!
//! ←── Snapshot indicator goes here
//! ```
//!
//! # Pattern Recognition
//!
//! The matcher identifies patterns like:
//! - `developer__shell: ls -la` -> tool_name = "developer__shell"
//! - `developer__read_file: path` -> tool_name = "developer__read_file"
//!
//! The tool name is extracted from the `developer__*:` prefix pattern.

use ah_core::observed_events::AgentType;
use ah_recorder::{LineIndex, TerminalState};

use super::text_utils::strip_ansi_codes;
use super::{AgentOutputMatcher, find_indicator_line_default};

/// Goose tool prefix constant.
///
/// All Goose developer tools use this prefix pattern.
pub const DEVELOPER_PREFIX: &str = "developer__";

/// Output matcher for Goose agent.
///
/// This matcher identifies tool executions in Goose's terminal output
/// by recognizing the distinctive `developer__*:` prefix patterns.
///
/// # Example
///
/// ```rust,ignore
/// use ah_agents::output_matchers::{AgentOutputMatcher, GooseOutputMatcher};
///
/// let matcher = GooseOutputMatcher::new();
///
/// // Detect shell command
/// assert_eq!(
///     matcher.is_tool_start("developer__shell: ls -la"),
///     Some("developer__shell".to_string())
/// );
/// ```
#[derive(Debug, Clone, Default)]
pub struct GooseOutputMatcher {
    /// Maximum number of lines to search for an empty line after a snapshot
    max_search_lines: usize,
}

impl GooseOutputMatcher {
    /// Create a new Goose output matcher with default settings.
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

    /// Extract tool name from a Goose developer tool line.
    ///
    /// Parses lines like `developer__shell: ls -la` to extract `developer__shell`.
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

        // Check if line starts with developer__ prefix
        if !trimmed.starts_with(DEVELOPER_PREFIX) {
            return None;
        }

        // Find the colon separator
        if let Some(colon_pos) = trimmed.find(':') {
            let tool_name = trimmed[..colon_pos].trim();

            // Validate the tool name format (developer__something)
            if tool_name.len() > DEVELOPER_PREFIX.len() {
                // Check that everything after the prefix is alphanumeric or underscore
                let suffix = &tool_name[DEVELOPER_PREFIX.len()..];
                if suffix.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    return Some(tool_name.to_string());
                }
            }
        }

        None
    }

    /// Check if a line is a Goose developer tool invocation.
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to check
    ///
    /// # Returns
    ///
    /// `true` if the line is a developer tool invocation, `false` otherwise.
    pub fn is_developer_tool_line(line: &str) -> bool {
        Self::extract_tool_name(line).is_some()
    }

    /// Get the tool suffix (the part after `developer__`).
    ///
    /// # Arguments
    ///
    /// * `tool_name` - The full tool name (e.g., "developer__shell")
    ///
    /// # Returns
    ///
    /// The suffix if the tool name has the developer prefix, `None` otherwise.
    pub fn get_tool_suffix(tool_name: &str) -> Option<&str> {
        tool_name.strip_prefix(DEVELOPER_PREFIX)
    }

    /// Check if a line is an agent message (not a tool invocation or tool output).
    ///
    /// In Goose, agent messages appear as plain text between `developer__*:` blocks.
    /// They are NOT:
    /// - Lines starting with `developer__*:` (tool invocations)
    /// - Lines that look like command output (file listings, errors, etc.)
    /// - Empty lines
    ///
    /// Goose typically structures output as:
    /// ```text
    /// [Agent reasoning/explanation]
    /// developer__shell: command
    /// [command output]
    /// [Agent explanation of result]
    /// ```
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to check
    ///
    /// # Returns
    ///
    /// `true` if this is an agent message, `false` otherwise.
    pub fn is_message_line(line: &str) -> bool {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();

        // Empty lines are not messages
        if trimmed.is_empty() {
            return false;
        }

        // Developer tool lines are NOT messages
        if Self::is_developer_tool_line(&clean) {
            return false;
        }

        // Lines that look like command output are NOT messages
        // Similar heuristics to Codex

        // File listing patterns
        if trimmed.starts_with("total ") {
            return false;
        }
        if trimmed.starts_with("-r") || trimmed.starts_with("dr") {
            return false;
        }

        // Error/warning patterns
        if trimmed.starts_with("error:") || trimmed.starts_with("Error:") {
            return false;
        }
        if trimmed.starts_with("warning:") || trimmed.starts_with("Warning:") {
            return false;
        }

        // Path-like patterns at start
        if trimmed.starts_with('/') || trimmed.starts_with("./") {
            return false;
        }

        // Agent messages typically have spaces (sentences)
        // Single words are often command output or file names
        trimmed.contains(' ')
    }

    /// Extract message content from a Goose message line.
    ///
    /// For Goose, messages don't have a special prefix, so we just
    /// strip ANSI codes and return the trimmed text.
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to parse
    ///
    /// # Returns
    ///
    /// The clean message content, or `None` if not a message line.
    pub fn extract_message(line: &str) -> Option<String> {
        if !Self::is_message_line(line) {
            return None;
        }

        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

impl AgentOutputMatcher for GooseOutputMatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Goose
    }

    fn is_tool_start(&self, line_content: &str) -> Option<String> {
        Self::extract_tool_name(line_content)
    }

    fn is_tool_end(&self, line_content: &str, _tool_name: &str) -> bool {
        let trimmed = line_content.trim();

        // In Goose, a tool ends when:
        // 1. We see the next developer__ tool invocation
        // 2. We see an empty line (common separator)
        //
        // The primary indicator is either an empty line or another tool starting
        trimmed.is_empty() || Self::is_developer_tool_line(line_content)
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
        Self::is_message_line(line_content)
    }

    fn extract_message_content(&self, line_content: &str) -> Option<String> {
        Self::extract_message(line_content)
    }

    fn is_tool_output(&self, line_content: &str) -> bool {
        let clean = strip_ansi_codes(line_content);
        let trimmed = clean.trim();

        // Empty lines are not tool output
        if trimmed.is_empty() {
            return false;
        }

        // Developer tool lines are NOT tool output (they're tool starts)
        if Self::is_developer_tool_line(&clean) {
            return false;
        }

        // Agent messages are NOT tool output
        if Self::is_message_line(line_content) {
            return false;
        }

        // Everything else in Goose between tool invocations is typically tool output
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies tool start detection with Goose developer tool patterns.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_output_matcher_developer_tools() {
        let matcher = GooseOutputMatcher::new();

        // Shell commands
        assert_eq!(
            matcher.is_tool_start("developer__shell: ls -la"),
            Some("developer__shell".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("developer__shell: cat file.txt"),
            Some("developer__shell".to_string())
        );

        // File operations
        assert_eq!(
            matcher.is_tool_start("developer__read_file: src/main.rs"),
            Some("developer__read_file".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("developer__write_file: output.txt"),
            Some("developer__write_file".to_string())
        );

        // Other developer tools
        assert_eq!(
            matcher.is_tool_start("developer__list_dir: ./"),
            Some("developer__list_dir".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("developer__search: pattern"),
            Some("developer__search".to_string())
        );

        // With leading whitespace
        assert_eq!(
            matcher.is_tool_start("  developer__shell: echo hello"),
            Some("developer__shell".to_string())
        );

        // Non-developer tool lines should return None
        assert_eq!(matcher.is_tool_start("total 8"), None);
        assert_eq!(matcher.is_tool_start("-rw-r--r-- 1 user staff 42"), None);
        assert_eq!(matcher.is_tool_start("Hello, World!"), None);
        assert_eq!(matcher.is_tool_start(""), None);

        // Invalid patterns
        assert_eq!(matcher.is_tool_start("developer__"), None); // No tool name
        assert_eq!(matcher.is_tool_start("developer__:"), None); // No tool name after prefix
        assert_eq!(matcher.is_tool_start("developer"), None); // No double underscore
    }

    /// Verifies tool end detection with Goose patterns.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_output_matcher_tool_end() {
        let matcher = GooseOutputMatcher::new();

        // Empty line ends tool execution
        assert!(matcher.is_tool_end("", "developer__shell"));
        assert!(matcher.is_tool_end("   ", "developer__shell"));

        // New developer tool also ends previous tool
        assert!(matcher.is_tool_end("developer__read_file: other.txt", "developer__shell"));
        assert!(matcher.is_tool_end("developer__shell: pwd", "developer__read_file"));

        // Command output does not end tool
        assert!(!matcher.is_tool_end("total 8", "developer__shell"));
        assert!(!matcher.is_tool_end("-rw-r--r-- 1 user staff 42", "developer__shell"));
        assert!(!matcher.is_tool_end("Hello, World!", "developer__read_file"));
    }

    /// Verifies indicator position finding with terminal state.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_output_matcher_indicator_position() {
        let matcher = GooseOutputMatcher::new();
        let mut terminal = TerminalState::new(24, 80);

        // Simulate Goose output
        terminal.process_data(b"developer__shell: ls -la\n");
        terminal.process_data(b"total 8\n");
        terminal.process_data(b"-rw-r--r-- 1 user staff 42 file.txt\n");
        terminal.process_data(b"\n"); // Empty line - ideal indicator position

        // Snapshot at the last content line (line 2)
        let tool_start_line = LineIndex(0);
        let snapshot_line = LineIndex(2);

        let indicator_line = matcher.find_indicator_line(&terminal, tool_start_line, snapshot_line);

        // Should find the empty line (line 3)
        assert_eq!(indicator_line, LineIndex(3));
    }

    /// Verifies is_developer_tool_line helper.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_is_developer_tool_line() {
        assert!(GooseOutputMatcher::is_developer_tool_line(
            "developer__shell: ls"
        ));
        assert!(GooseOutputMatcher::is_developer_tool_line(
            "developer__read_file: test.txt"
        ));
        assert!(GooseOutputMatcher::is_developer_tool_line(
            "  developer__write_file: out.txt"
        ));

        assert!(!GooseOutputMatcher::is_developer_tool_line("output text"));
        assert!(!GooseOutputMatcher::is_developer_tool_line("developer__")); // No suffix
        assert!(!GooseOutputMatcher::is_developer_tool_line(""));
    }

    /// Verifies get_tool_suffix helper.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_get_tool_suffix() {
        assert_eq!(
            GooseOutputMatcher::get_tool_suffix("developer__shell"),
            Some("shell")
        );
        assert_eq!(
            GooseOutputMatcher::get_tool_suffix("developer__read_file"),
            Some("read_file")
        );
        assert_eq!(GooseOutputMatcher::get_tool_suffix("shell"), None);
        assert_eq!(GooseOutputMatcher::get_tool_suffix(""), None);
    }

    /// Verifies agent type is correctly returned.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_output_matcher_agent_type() {
        let matcher = GooseOutputMatcher::new();
        assert_eq!(matcher.agent_type(), AgentType::Goose);
    }

    // ========================================================================
    // Agent Message Detection Tests
    // ========================================================================

    /// Verifies agent message detection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_is_agent_message() {
        let matcher = GooseOutputMatcher::new();

        // Agent messages (conversational text with spaces)
        assert!(matcher.is_agent_message("I'll read the file for you."));
        assert!(matcher.is_agent_message("Let me list the directory contents."));
        assert!(matcher.is_agent_message("The file has been created successfully."));

        // Developer tool lines should NOT be messages
        assert!(!matcher.is_agent_message("developer__shell: ls -la"));
        assert!(!matcher.is_agent_message("developer__read_file: test.txt"));

        // Empty lines should NOT be messages
        assert!(!matcher.is_agent_message(""));
        assert!(!matcher.is_agent_message("   "));

        // Command output patterns should NOT be messages
        assert!(!matcher.is_agent_message("total 16"));
        assert!(!matcher.is_agent_message("-rw-r--r-- 1 user staff 42 file.txt"));
        assert!(!matcher.is_agent_message("/usr/bin/something"));
        assert!(!matcher.is_agent_message("./relative/path"));
        assert!(!matcher.is_agent_message("error: something failed"));
        assert!(!matcher.is_agent_message("warning: deprecation notice"));
    }

    /// Verifies message content extraction.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_extract_message_content() {
        let matcher = GooseOutputMatcher::new();

        // Basic extraction
        assert_eq!(
            matcher.extract_message_content("I'll help you with that."),
            Some("I'll help you with that.".to_string())
        );

        // With ANSI codes
        assert_eq!(
            matcher.extract_message_content("\x1b[32mHere's the result.\x1b[0m"),
            Some("Here's the result.".to_string())
        );

        // Non-message lines should return None
        assert_eq!(
            matcher.extract_message_content("developer__shell: cat file"),
            None
        );
        assert_eq!(matcher.extract_message_content("total 16"), None);
        assert_eq!(matcher.extract_message_content(""), None);
    }

    /// Verifies tool output detection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_is_tool_output() {
        let matcher = GooseOutputMatcher::new();

        // Command output patterns
        assert!(matcher.is_tool_output("total 16"));
        assert!(matcher.is_tool_output("-rw-r--r-- 1 user staff 42 file.txt"));
        assert!(matcher.is_tool_output("/usr/bin/something"));
        assert!(matcher.is_tool_output("error: command failed"));

        // Single words (often file names or simple output)
        assert!(matcher.is_tool_output("filename.txt"));

        // Developer tool lines are NOT tool output
        assert!(!matcher.is_tool_output("developer__shell: ls"));
        assert!(!matcher.is_tool_output("developer__read_file: test.txt"));

        // Agent messages are NOT tool output
        assert!(!matcher.is_tool_output("I'll read the file for you."));

        // Empty lines are NOT tool output
        assert!(!matcher.is_tool_output(""));
    }

    /// Verifies message detection with ANSI codes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_message_detection_with_ansi() {
        let matcher = GooseOutputMatcher::new();

        // Message with color codes
        assert!(matcher.is_agent_message("\x1b[32mI'll help you.\x1b[0m"));

        // Developer tool line with color codes should NOT be a message
        assert!(!matcher.is_agent_message("\x1b[34mdeveloper__shell:\x1b[0m ls -la"));
    }

    /// Test message detection with unicode.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_message_detection_unicode() {
        let matcher = GooseOutputMatcher::new();

        // Unicode in message content
        assert!(matcher.is_agent_message("Creating file: \u{4e2d}\u{6587}.txt"));

        // Emoji in message
        assert!(matcher.is_agent_message("Done! \u{2728} The file is ready."));
    }

    /// Test the is_message_line helper.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_is_message_line() {
        // Text with spaces is a message
        assert!(GooseOutputMatcher::is_message_line("This is a message"));

        // Single words without spaces are typically not messages
        assert!(!GooseOutputMatcher::is_message_line("filename"));

        // But short phrases with spaces are messages
        assert!(GooseOutputMatcher::is_message_line("Got it"));
    }

    /// Test extract_message helper.
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_extract_message() {
        assert_eq!(
            GooseOutputMatcher::extract_message("Hello world"),
            Some("Hello world".to_string())
        );

        assert_eq!(
            GooseOutputMatcher::extract_message("developer__shell: ls"),
            None
        );

        assert_eq!(GooseOutputMatcher::extract_message(""), None);
    }
}
