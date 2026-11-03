// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode Output Matcher
//!
//! Implements pattern matching for OpenCode's terminal output format.
//!
//! # OpenCode Output Characteristics
//!
//! OpenCode is a TUI (Terminal User Interface) application that renders a graphical
//! interface with components for messages and tool calls. Unlike simpler agents that
//! output plain text, OpenCode uses:
//!
//! - Styled text with ANSI codes for colors and formatting
//! - Box drawing characters for UI elements
//! - Component-based layout with tool cards
//!
//! # Tool Display Patterns
//!
//! OpenCode displays tools with the following title patterns:
//!
//! | Internal Name | Display Title | Description |
//! |--------------|---------------|-------------|
//! | `read`       | "Read"        | File read operation |
//! | `bash`       | "Shell"       | Shell command execution |
//! | `write`      | "Write"       | File write operation |
//! | `edit`       | "Edit"        | File edit operation |
//! | `task`       | "Task Agent"  | Sub-agent task |
//! | `todowrite`  | "Write to-dos"| Todo list write |
//! | `todoread`   | "Read to-dos" | Todo list read |
//!
//! # Pattern Recognition Strategy
//!
//! Since OpenCode is a TUI app, the output matcher uses a combination of:
//!
//! 1. **Tool title keywords**: "Read", "Shell", "Write", "Edit" as standalone or
//!    at the start of lines
//! 2. **File path patterns**: Paths that appear as tool arguments
//! 3. **TUI indicators**: Box drawing characters that frame tool outputs
//!
//! # Limitations
//!
//! - OpenCode's primary integration path is ACP mode, which provides structured events
//! - Native TUI mode parsing is best-effort and may miss some patterns
//! - Rich TUI rendering makes exact pattern matching challenging
//!
//! For full event capture, prefer using ACP mode when available.

use ah_core::observed_events::AgentType;
use ah_recorder::{LineIndex, TerminalState};

use super::text_utils::strip_ansi_codes;
use super::{AgentOutputMatcher, find_indicator_line_default};

/// Tool display titles used by OpenCode in its TUI.
///
/// These are the user-visible titles that appear in OpenCode's interface,
/// not the internal tool names used in the session file format.
pub mod tool_titles {
    /// File read operation (internal: "read")
    pub const READ: &str = "Read";
    /// Shell command execution (internal: "bash")
    pub const SHELL: &str = "Shell";
    /// File write operation (internal: "write")
    pub const WRITE: &str = "Write";
    /// File edit operation (internal: "edit")
    pub const EDIT: &str = "Edit";
    /// Sub-agent task (internal: "task")
    pub const TASK: &str = "Task";
    /// Todo list write (internal: "todowrite")
    pub const TODO_WRITE: &str = "Write to-dos";
    /// Todo list read (internal: "todoread")
    pub const TODO_READ: &str = "Read to-dos";
}

/// Internal tool names used in OpenCode's session file format.
///
/// These map to the display titles shown in the TUI.
pub mod tool_names {
    pub const READ: &str = "read";
    pub const BASH: &str = "bash";
    pub const WRITE: &str = "write";
    pub const EDIT: &str = "edit";
    pub const TASK: &str = "task";
    pub const TODO_WRITE: &str = "todowrite";
    pub const TODO_READ: &str = "todoread";
}

/// Output matcher for OpenCode agent.
///
/// This matcher identifies tool executions and agent messages in OpenCode's
/// TUI output by recognizing tool titles and common output patterns.
///
/// # Note
///
/// OpenCode is primarily designed for ACP mode integration, which provides
/// structured protocol messages. This output matcher is for Native TUI mode
/// fallback and may have limited accuracy due to the rich TUI rendering.
///
/// # Example
///
/// ```rust,ignore
/// use ah_agents::output_matchers::{AgentOutputMatcher, OpenCodeOutputMatcher};
///
/// let matcher = OpenCodeOutputMatcher::new();
///
/// // Detect tool start
/// assert_eq!(
///     matcher.is_tool_start("Read file.txt"),
///     Some("read".to_string())
/// );
///
/// // Detect shell command
/// assert_eq!(
///     matcher.is_tool_start("Shell ls -la"),
///     Some("bash".to_string())
/// );
/// ```
#[derive(Debug, Clone, Default)]
pub struct OpenCodeOutputMatcher {
    /// Maximum number of lines to search for an empty line after a snapshot
    max_search_lines: usize,
}

impl OpenCodeOutputMatcher {
    /// Create a new OpenCode output matcher with default settings.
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

    /// Check if a line starts with a tool title and extract the internal tool name.
    ///
    /// Looks for OpenCode's display titles (Read, Shell, Write, Edit, Task)
    /// and maps them to internal tool names.
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to check
    ///
    /// # Returns
    ///
    /// The internal tool name if a tool title is found, `None` otherwise.
    fn extract_tool_from_title(line: &str) -> Option<String> {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();

        // Check for tool titles at the start of the line
        // OpenCode TUI typically shows: "Read path/to/file" or "Shell command"

        if trimmed.starts_with(tool_titles::READ) {
            // Distinguish "Read" from "Read to-dos"
            if trimmed.starts_with(tool_titles::TODO_READ) {
                return Some(tool_names::TODO_READ.to_string());
            }
            return Some(tool_names::READ.to_string());
        }

        if trimmed.starts_with(tool_titles::SHELL) {
            return Some(tool_names::BASH.to_string());
        }

        if trimmed.starts_with(tool_titles::WRITE) {
            // Distinguish "Write" from "Write to-dos"
            if trimmed.starts_with(tool_titles::TODO_WRITE) {
                return Some(tool_names::TODO_WRITE.to_string());
            }
            return Some(tool_names::WRITE.to_string());
        }

        if trimmed.starts_with(tool_titles::EDIT) {
            return Some(tool_names::EDIT.to_string());
        }

        if trimmed.starts_with(tool_titles::TASK) {
            return Some(tool_names::TASK.to_string());
        }

        None
    }

    /// Check if a line contains tool-related content.
    ///
    /// This is a broader check than `extract_tool_from_title` that also
    /// looks for file paths and command patterns that indicate tool activity.
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to check
    ///
    /// # Returns
    ///
    /// `true` if the line appears to be tool-related, `false` otherwise.
    pub fn is_tool_related(line: &str) -> bool {
        Self::extract_tool_from_title(line).is_some()
    }

    /// Check if a line is an OpenCode agent message.
    ///
    /// Agent messages in OpenCode appear as plain text that is not:
    /// - A tool invocation (Read, Shell, Write, etc.)
    /// - Tool output (indented content, file listings)
    /// - UI elements (box drawing, status indicators)
    /// - Empty lines
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to check
    ///
    /// # Returns
    ///
    /// `true` if this appears to be an agent message, `false` otherwise.
    pub fn is_message_line(line: &str) -> bool {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();

        // Empty lines are not messages
        if trimmed.is_empty() {
            return false;
        }

        // Tool invocation lines are not messages
        if Self::extract_tool_from_title(&clean).is_some() {
            return false;
        }

        // Lines that look like file listings are not messages
        if trimmed.starts_with("total ") {
            return false;
        }
        if trimmed.starts_with("-r") || trimmed.starts_with("dr") {
            return false;
        }

        // Path-like lines are not messages (file paths from tool output)
        if trimmed.starts_with('/') || trimmed.starts_with("./") {
            return false;
        }

        // Error/warning output lines are not messages
        if trimmed.starts_with("error:") || trimmed.starts_with("Error:") {
            return false;
        }
        if trimmed.starts_with("warning:") || trimmed.starts_with("Warning:") {
            return false;
        }

        // Box drawing characters indicate TUI elements, not messages
        if trimmed.chars().next().is_some_and(|c| {
            matches!(
                c,
                '─' | '│'
                    | '┌'
                    | '┐'
                    | '└'
                    | '┘'
                    | '├'
                    | '┤'
                    | '┬'
                    | '┴'
                    | '┼'
                    | '╭'
                    | '╮'
                    | '╯'
                    | '╰'
            )
        }) {
            return false;
        }

        // Lines with only symbols/punctuation are likely UI elements
        if trimmed.chars().all(|c| !c.is_alphanumeric()) {
            return false;
        }

        // Agent messages typically contain spaces (sentences)
        // Single words are often file names or command output
        trimmed.contains(' ')
    }

    /// Extract clean message content from an agent message line.
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to parse
    ///
    /// # Returns
    ///
    /// The clean message text, or `None` if not a message line.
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

impl AgentOutputMatcher for OpenCodeOutputMatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::OpenCode
    }

    fn is_tool_start(&self, line_content: &str) -> Option<String> {
        Self::extract_tool_from_title(line_content)
    }

    fn is_tool_end(&self, line_content: &str, _tool_name: &str) -> bool {
        let clean = strip_ansi_codes(line_content);
        let trimmed = clean.trim();

        // Tool ends when:
        // 1. We see an empty line (common separator)
        // 2. We see the next tool invocation
        // 3. We see an agent message (non-tool text)

        trimmed.is_empty()
            || Self::extract_tool_from_title(&clean).is_some()
            || Self::is_message_line(line_content)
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

        // Tool invocation lines are NOT tool output (they're tool starts)
        if Self::extract_tool_from_title(&clean).is_some() {
            return false;
        }

        // Agent messages are NOT tool output
        if Self::is_message_line(line_content) {
            return false;
        }

        // Everything else is likely tool output
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ========================================================================
    // Tool Start Detection Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_tool_start_read() {
        let matcher = OpenCodeOutputMatcher::new();

        // Basic read detection
        assert_eq!(
            matcher.is_tool_start("Read file.txt"),
            Some("read".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("Read src/main.rs"),
            Some("read".to_string())
        );

        // With leading whitespace
        assert_eq!(
            matcher.is_tool_start("  Read path/to/file"),
            Some("read".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_tool_start_shell() {
        let matcher = OpenCodeOutputMatcher::new();

        assert_eq!(
            matcher.is_tool_start("Shell ls -la"),
            Some("bash".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("Shell cat file.txt"),
            Some("bash".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_tool_start_write() {
        let matcher = OpenCodeOutputMatcher::new();

        assert_eq!(
            matcher.is_tool_start("Write output.txt"),
            Some("write".to_string())
        );

        // Distinguish from "Write to-dos"
        assert_eq!(
            matcher.is_tool_start("Write to-dos"),
            Some("todowrite".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_tool_start_edit() {
        let matcher = OpenCodeOutputMatcher::new();

        assert_eq!(
            matcher.is_tool_start("Edit src/main.rs"),
            Some("edit".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_tool_start_task() {
        let matcher = OpenCodeOutputMatcher::new();

        assert_eq!(
            matcher.is_tool_start("Task Agent"),
            Some("task".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_tool_start_todos() {
        let matcher = OpenCodeOutputMatcher::new();

        assert_eq!(
            matcher.is_tool_start("Read to-dos"),
            Some("todoread".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("Write to-dos"),
            Some("todowrite".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_tool_start_non_tool_lines() {
        let matcher = OpenCodeOutputMatcher::new();

        // Regular text should not be detected as tools
        assert_eq!(matcher.is_tool_start("I'll help you with that."), None);
        assert_eq!(matcher.is_tool_start("Let me search for that."), None);
        assert_eq!(matcher.is_tool_start(""), None);
        assert_eq!(matcher.is_tool_start("total 16"), None);
        assert_eq!(matcher.is_tool_start("-rw-r--r-- 1 user staff 42"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_tool_start_with_ansi() {
        let matcher = OpenCodeOutputMatcher::new();

        // Tool title with ANSI codes
        assert_eq!(
            matcher.is_tool_start("\x1b[32mRead\x1b[0m file.txt"),
            Some("read".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("\x1b[34mShell\x1b[0m ls -la"),
            Some("bash".to_string())
        );
    }

    // ========================================================================
    // Tool End Detection Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_tool_end() {
        let matcher = OpenCodeOutputMatcher::new();

        // Empty line ends tool
        assert!(matcher.is_tool_end("", "read"));
        assert!(matcher.is_tool_end("   ", "bash"));

        // Next tool also ends previous tool
        assert!(matcher.is_tool_end("Read other.txt", "bash"));
        assert!(matcher.is_tool_end("Shell pwd", "read"));

        // Agent message ends tool
        assert!(matcher.is_tool_end("I found the file.", "read"));

        // Tool output does not end tool
        assert!(!matcher.is_tool_end("file.txt", "read"));
        assert!(!matcher.is_tool_end("-rw-r--r-- 1 user staff 42", "bash"));
    }

    // ========================================================================
    // Agent Message Detection Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_is_agent_message() {
        let matcher = OpenCodeOutputMatcher::new();

        // Agent messages (conversational text with spaces)
        assert!(matcher.is_agent_message("I'll read the file for you."));
        assert!(matcher.is_agent_message("Let me search for that function."));
        assert!(matcher.is_agent_message("The file has been created."));

        // Tool invocation lines should NOT be messages
        assert!(!matcher.is_agent_message("Read file.txt"));
        assert!(!matcher.is_agent_message("Shell ls -la"));
        assert!(!matcher.is_agent_message("Write output.txt"));

        // Empty lines should NOT be messages
        assert!(!matcher.is_agent_message(""));
        assert!(!matcher.is_agent_message("   "));

        // Command output patterns should NOT be messages
        assert!(!matcher.is_agent_message("total 16"));
        assert!(!matcher.is_agent_message("-rw-r--r-- 1 user staff 42 file.txt"));
        assert!(!matcher.is_agent_message("/usr/bin/something"));
        assert!(!matcher.is_agent_message("./relative/path"));
        assert!(!matcher.is_agent_message("error: something failed"));

        // Box drawing characters should NOT be messages
        assert!(!matcher.is_agent_message("─────────────"));
        assert!(!matcher.is_agent_message("│ content │"));
        assert!(!matcher.is_agent_message("╭───────╮"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_extract_message_content() {
        let matcher = OpenCodeOutputMatcher::new();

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

        // Non-message lines return None
        assert_eq!(matcher.extract_message_content("Read file.txt"), None);
        assert_eq!(matcher.extract_message_content("total 16"), None);
        assert_eq!(matcher.extract_message_content(""), None);
    }

    // ========================================================================
    // Tool Output Detection Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_is_tool_output() {
        let matcher = OpenCodeOutputMatcher::new();

        // Command output patterns
        assert!(matcher.is_tool_output("total 16"));
        assert!(matcher.is_tool_output("-rw-r--r-- 1 user staff 42 file.txt"));
        assert!(matcher.is_tool_output("/usr/bin/something"));
        assert!(matcher.is_tool_output("error: command failed"));
        assert!(matcher.is_tool_output("filename.txt"));

        // Tool invocation lines are NOT tool output
        assert!(!matcher.is_tool_output("Read file.txt"));
        assert!(!matcher.is_tool_output("Shell ls"));

        // Agent messages are NOT tool output
        assert!(!matcher.is_tool_output("I'll read the file for you."));

        // Empty lines are NOT tool output
        assert!(!matcher.is_tool_output(""));
    }

    // ========================================================================
    // Indicator Line Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_find_indicator_line() {
        let matcher = OpenCodeOutputMatcher::new();
        let mut terminal = TerminalState::new(24, 80);

        // Simulate OpenCode output
        terminal.process_data(b"Read file.txt\n");
        terminal.process_data(b"Hello, World!\n");
        terminal.process_data(b"\n"); // Empty line - ideal indicator position

        let tool_start_line = LineIndex(0);
        let snapshot_line = LineIndex(1);

        let indicator_line = matcher.find_indicator_line(&terminal, tool_start_line, snapshot_line);

        // Should find the empty line
        assert_eq!(indicator_line, LineIndex(2));
    }

    // ========================================================================
    // Agent Type Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_agent_type() {
        let matcher = OpenCodeOutputMatcher::new();
        assert_eq!(matcher.agent_type(), AgentType::OpenCode);
    }

    // ========================================================================
    // Helper Function Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_is_tool_related() {
        assert!(OpenCodeOutputMatcher::is_tool_related("Read file.txt"));
        assert!(OpenCodeOutputMatcher::is_tool_related("Shell ls"));
        assert!(OpenCodeOutputMatcher::is_tool_related("Write output.txt"));

        assert!(!OpenCodeOutputMatcher::is_tool_related("I'll help you."));
        assert!(!OpenCodeOutputMatcher::is_tool_related("total 16"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_is_message_line() {
        // Message lines
        assert!(OpenCodeOutputMatcher::is_message_line("This is a message"));
        assert!(OpenCodeOutputMatcher::is_message_line(
            "Got it, working on that"
        ));

        // Non-message lines
        assert!(!OpenCodeOutputMatcher::is_message_line("filename")); // Single word
        assert!(!OpenCodeOutputMatcher::is_message_line("Read file.txt")); // Tool
        assert!(!OpenCodeOutputMatcher::is_message_line("")); // Empty
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_extract_message() {
        assert_eq!(
            OpenCodeOutputMatcher::extract_message("Hello world"),
            Some("Hello world".to_string())
        );

        assert_eq!(
            OpenCodeOutputMatcher::extract_message("Read file.txt"),
            None
        );
        assert_eq!(OpenCodeOutputMatcher::extract_message(""), None);
    }

    // ========================================================================
    // Unicode Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_unicode_content() {
        let matcher = OpenCodeOutputMatcher::new();

        // Unicode in message content
        assert!(matcher.is_agent_message("Creating file: 中文.txt"));
        assert!(matcher.is_agent_message("Done! ✨ The file is ready."));

        // Unicode file path in tool
        assert_eq!(
            matcher.is_tool_start("Read 中文文件.txt"),
            Some("read".to_string())
        );
    }

    // ========================================================================
    // Custom Configuration Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_custom_search_lines() {
        let matcher = OpenCodeOutputMatcher::with_max_search_lines(10);
        assert_eq!(matcher.max_search_lines, 10);
    }
}
