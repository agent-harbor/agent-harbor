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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies tool start detection with Goose developer tool patterns.
    #[test]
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
    fn test_goose_output_matcher_agent_type() {
        let matcher = GooseOutputMatcher::new();
        assert_eq!(matcher.agent_type(), AgentType::Goose);
    }
}
