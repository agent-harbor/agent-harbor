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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies tool start detection with Codex shell patterns.
    #[test]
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
    fn test_codex_output_matcher_agent_type() {
        let matcher = CodexOutputMatcher::new();
        assert_eq!(matcher.agent_type(), AgentType::Codex);
    }
}
