// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex Output Matcher
//!
//! Implements pattern matching for OpenAI Codex CLI's terminal output format.
//!
//! # Codex Output Patterns
//!
//! Codex CLI uses a shell-style prompt format for command execution:
//!
//! ## Tool Start Patterns
//!
//! - `shell> command args` - Shell command execution
//! - `python> code` - Python execution (interactive mode)
//!
//! ## Example Output
//!
//! ```text
//! shell> cat file.txt
//! Hello, World!
//! This is the file content.
//!
//! shell> ls -la
//! total 16
//! drwxr-xr-x  4 user  staff   128 Jan 15 10:00 .
//! drwxr-xr-x  5 user  staff   160 Jan 15 09:00 ..
//! -rw-r--r--  1 user  staff    42 Jan 15 10:00 file.txt
//!
//! ←── Snapshot indicator goes here
//! ```
//!
//! # Pattern Recognition
//!
//! The matcher identifies patterns like:
//! - `shell> cat file.txt` -> tool_name = "shell"
//! - `python> print("hello")` -> tool_name = "python"
//!
//! The tool name is the word before the `>` prompt character.

use ah_core::observed_events::AgentType;
use ah_recorder::{LineIndex, TerminalState};

use super::text_utils::strip_ansi_codes;
use super::{AgentOutputMatcher, find_indicator_line_default};

/// Codex CLI prompt patterns.
///
/// These patterns define how Codex presents different execution contexts.
pub mod patterns {
    /// Shell execution prompt
    pub const SHELL_PROMPT: &str = "shell>";
    /// Python execution prompt
    pub const PYTHON_PROMPT: &str = "python>";
}

/// Output matcher for Codex CLI agent.
///
/// This matcher identifies tool executions in Codex CLI's terminal output
/// by recognizing the distinctive prompt patterns it uses.
///
/// # Example
///
/// ```rust,ignore
/// use ah_agents::output_matchers::{AgentOutputMatcher, CodexOutputMatcher};
///
/// let matcher = CodexOutputMatcher::new();
///
/// // Detect shell command
/// assert_eq!(
///     matcher.is_tool_start("shell> cat file.txt"),
///     Some("shell".to_string())
/// );
/// ```
#[derive(Debug, Clone, Default)]
pub struct CodexOutputMatcher {
    /// Maximum number of lines to search for an empty line after a snapshot
    max_search_lines: usize,
}

impl CodexOutputMatcher {
    /// Create a new Codex output matcher with default settings.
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

    /// Extract tool name from a Codex prompt line.
    ///
    /// Parses lines like `shell> cat file.txt` to extract `shell`.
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

        // Look for the `>` prompt character
        if let Some(prompt_pos) = trimmed.find('>') {
            // The tool name is everything before `>`
            let tool_name = trimmed[..prompt_pos].trim();

            // Validate that it's a known Codex prompt pattern
            // The tool name should be alphanumeric (like "shell" or "python")
            if !tool_name.is_empty() && tool_name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                // Check if there's content after the prompt (actual command)
                let after_prompt = trimmed[prompt_pos + 1..].trim();
                if !after_prompt.is_empty() {
                    return Some(tool_name.to_string());
                }
            }
        }

        None
    }

    /// Check if a line is a Codex prompt (tool start).
    ///
    /// # Arguments
    ///
    /// * `line` - The line content to check
    ///
    /// # Returns
    ///
    /// `true` if the line is a Codex prompt, `false` otherwise.
    pub fn is_prompt_line(line: &str) -> bool {
        Self::extract_tool_name(line).is_some()
    }

    /// Check if a line is an agent message (not a prompt or command output).
    ///
    /// In Codex, agent messages appear as plain text between prompts.
    /// They are NOT:
    /// - Lines starting with `shell>` or `python>` (prompts/tool starts)
    /// - Lines that look like command output (often indented or contain paths/errors)
    /// - Empty lines
    ///
    /// Codex typically structures output as:
    /// ```text
    /// [Agent message explaining what it will do]
    /// shell> command
    /// [command output]
    /// [Agent message explaining result]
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

        // Prompt lines are NOT messages
        if Self::is_prompt_line(&clean) {
            return false;
        }

        // Lines that look like file paths or error messages are typically command output
        // This is a heuristic - command output often contains:
        // - Paths starting with / or ./
        // - Lines starting with numbers (like `total 16` from ls)
        // - Lines with permission strings (-rw-r--r--)
        // - Lines starting with common error prefixes

        // File listing patterns
        if trimmed.starts_with("total ") {
            return false;
        }
        if trimmed.starts_with("-r") || trimmed.starts_with("dr") {
            return false;
        }

        // Error patterns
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

        // Lines that are very short single words are often command output
        // But sentences with spaces are likely agent messages
        // Agent messages typically have at least a subject and verb
        trimmed.contains(' ')
    }

    /// Extract message content from a Codex message line.
    ///
    /// For Codex, messages don't have a special prefix, so we just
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

impl AgentOutputMatcher for CodexOutputMatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Codex
    }

    fn is_tool_start(&self, line_content: &str) -> Option<String> {
        Self::extract_tool_name(line_content)
    }

    fn is_tool_end(&self, line_content: &str, _tool_name: &str) -> bool {
        let trimmed = line_content.trim();

        // In Codex, a tool ends when:
        // 1. We see the next prompt (another tool starting)
        // 2. We see an empty line followed by content
        //
        // For simplicity, we consider an empty line as the end marker
        // since Codex typically outputs command results then moves on
        trimmed.is_empty() || Self::is_prompt_line(line_content)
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

        // Prompt lines are NOT tool output (they're tool starts)
        if Self::is_prompt_line(&clean) {
            return false;
        }

        // Agent messages are NOT tool output
        if Self::is_message_line(line_content) {
            return false;
        }

        // Everything else in Codex between prompts is typically tool output
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies tool start detection with Codex shell patterns.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_output_matcher_shell_patterns() {
        let matcher = CodexOutputMatcher::new();

        // Standard shell commands
        assert_eq!(
            matcher.is_tool_start("shell> cat file.txt"),
            Some("shell".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("shell> ls -la"),
            Some("shell".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("shell> git status"),
            Some("shell".to_string())
        );

        // Python execution
        assert_eq!(
            matcher.is_tool_start("python> print('hello')"),
            Some("python".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("python> import os"),
            Some("python".to_string())
        );

        // With leading whitespace
        assert_eq!(
            matcher.is_tool_start("  shell> echo hello"),
            Some("shell".to_string())
        );

        // Non-prompt lines should return None
        assert_eq!(matcher.is_tool_start("Hello, World!"), None);
        assert_eq!(matcher.is_tool_start("total 16"), None);
        assert_eq!(matcher.is_tool_start("-rw-r--r-- 1 user staff 42"), None);
        assert_eq!(matcher.is_tool_start(""), None);

        // Prompt without command
        assert_eq!(matcher.is_tool_start("shell>"), None);
        assert_eq!(matcher.is_tool_start("shell>   "), None);
    }

    /// Verifies tool end detection with Codex patterns.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_output_matcher_tool_end() {
        let matcher = CodexOutputMatcher::new();

        // Empty line ends tool execution
        assert!(matcher.is_tool_end("", "shell"));
        assert!(matcher.is_tool_end("   ", "shell"));

        // New prompt also ends previous tool
        assert!(matcher.is_tool_end("shell> ls", "shell"));
        assert!(matcher.is_tool_end("python> x = 1", "shell"));

        // Command output does not end tool
        assert!(!matcher.is_tool_end("Hello, World!", "shell"));
        assert!(!matcher.is_tool_end("total 16", "shell"));
        assert!(!matcher.is_tool_end("-rw-r--r-- 1 user staff 42", "shell"));
    }

    /// Verifies indicator position finding with terminal state.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_output_matcher_indicator_position() {
        let matcher = CodexOutputMatcher::new();
        let mut terminal = TerminalState::new(24, 80);

        // Simulate Codex output
        terminal.process_data(b"shell> cat file.txt\n");
        terminal.process_data(b"Hello, World!\n");
        terminal.process_data(b"This is the content.\n");
        terminal.process_data(b"\n"); // Empty line - ideal indicator position

        // Snapshot at the last content line (line 2)
        let tool_start_line = LineIndex(0);
        let snapshot_line = LineIndex(2);

        let indicator_line = matcher.find_indicator_line(&terminal, tool_start_line, snapshot_line);

        // Should find the empty line (line 3)
        assert_eq!(indicator_line, LineIndex(3));
    }

    /// Verifies is_prompt_line helper.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_is_prompt_line() {
        assert!(CodexOutputMatcher::is_prompt_line("shell> ls"));
        assert!(CodexOutputMatcher::is_prompt_line("python> x = 1"));
        assert!(CodexOutputMatcher::is_prompt_line("  shell> echo test"));

        assert!(!CodexOutputMatcher::is_prompt_line("output text"));
        assert!(!CodexOutputMatcher::is_prompt_line("shell>")); // No command
        assert!(!CodexOutputMatcher::is_prompt_line(""));
    }

    /// Verifies agent type is correctly returned.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_output_matcher_agent_type() {
        let matcher = CodexOutputMatcher::new();
        assert_eq!(matcher.agent_type(), AgentType::Codex);
    }

    // ========================================================================
    // Agent Message Detection Tests
    // ========================================================================

    /// Verifies agent message detection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_is_agent_message() {
        let matcher = CodexOutputMatcher::new();

        // Agent messages (conversational text with spaces)
        assert!(matcher.is_agent_message("I'll read the file for you."));
        assert!(matcher.is_agent_message("Let me list the directory contents."));
        assert!(matcher.is_agent_message("The file has been created successfully."));

        // Prompt lines should NOT be messages
        assert!(!matcher.is_agent_message("shell> ls -la"));
        assert!(!matcher.is_agent_message("python> print('hello')"));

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
    fn test_codex_extract_message_content() {
        let matcher = CodexOutputMatcher::new();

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
        assert_eq!(matcher.extract_message_content("shell> cat file"), None);
        assert_eq!(matcher.extract_message_content("total 16"), None);
        assert_eq!(matcher.extract_message_content(""), None);
    }

    /// Verifies tool output detection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_is_tool_output() {
        let matcher = CodexOutputMatcher::new();

        // Command output patterns
        assert!(matcher.is_tool_output("total 16"));
        assert!(matcher.is_tool_output("-rw-r--r-- 1 user staff 42 file.txt"));
        assert!(matcher.is_tool_output("/usr/bin/something"));
        assert!(matcher.is_tool_output("error: command failed"));

        // Single words (often file names or simple output)
        assert!(matcher.is_tool_output("filename.txt"));

        // Prompts are NOT tool output
        assert!(!matcher.is_tool_output("shell> ls"));
        assert!(!matcher.is_tool_output("python> x = 1"));

        // Agent messages are NOT tool output
        assert!(!matcher.is_tool_output("I'll read the file for you."));

        // Empty lines are NOT tool output
        assert!(!matcher.is_tool_output(""));
    }

    /// Verifies message detection with ANSI codes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_message_detection_with_ansi() {
        let matcher = CodexOutputMatcher::new();

        // Message with color codes
        assert!(matcher.is_agent_message("\x1b[32mI'll help you.\x1b[0m"));

        // Prompt with color codes should NOT be a message
        assert!(!matcher.is_agent_message("\x1b[34mshell>\x1b[0m ls -la"));
    }

    /// Test message detection with unicode.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_message_detection_unicode() {
        let matcher = CodexOutputMatcher::new();

        // Unicode in message content
        assert!(matcher.is_agent_message("Creating file: \u{4e2d}\u{6587}.txt"));

        // Emoji in message
        assert!(matcher.is_agent_message("Done! \u{2728} The file is ready."));
    }

    /// Test the is_message_line helper.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_is_message_line() {
        // Text with spaces is a message
        assert!(CodexOutputMatcher::is_message_line("This is a message"));

        // Single words without spaces are typically not messages
        assert!(!CodexOutputMatcher::is_message_line("filename"));

        // But short phrases with spaces are messages
        assert!(CodexOutputMatcher::is_message_line("Got it"));
    }
}
