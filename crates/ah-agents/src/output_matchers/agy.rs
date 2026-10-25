// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity Output Matcher
//!
//! Implements pattern matching for AntiGravity CLI (`agy`) terminal output.

use ah_core::observed_events::AgentType;
use ah_recorder::{LineIndex, TerminalState};

use super::text_utils::strip_ansi_codes;
use super::{AgentOutputMatcher, find_indicator_line_default};

/// Output matcher for AntiGravity agent.
///
/// This matcher identifies tool executions and agent messages in AntiGravity's
// terminal output by recognizing patterns and formatting keywords.
#[derive(Debug, Clone, Default)]
pub struct AntiGravityOutputMatcher {
    /// Maximum number of lines to search for an empty line after a snapshot
    max_search_lines: usize,
}

impl AntiGravityOutputMatcher {
    /// Create a new AntiGravity output matcher with default settings.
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

    /// Extract tool name from a tool execution line.
    ///
    /// Matches patterns like:
    /// - `[Tool: edit_file]` -> "edit_file"
    /// - `Executing tool: run_command` -> "run_command"
    /// - `Calling tool: web_search` -> "web_search"
    /// - `✦ Tool: write_to_file` -> "write_to_file"
    /// - `✦ edit_file` -> "edit_file"
    fn extract_tool_name(line: &str) -> Option<String> {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();

        if let Some(rest) = trimmed.strip_prefix("Executing tool:") {
            let name = rest.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }

        if let Some(rest) = trimmed.strip_prefix("Calling tool:") {
            let name = rest.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }

        if let Some(rest) = trimmed.strip_prefix("✦ Tool:") {
            let name = rest.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }

        if let Some(rest) = trimmed.strip_prefix("✦") {
            let name = rest.trim();
            // Ensure the tool name is clean (alphanumeric/underscore)
            if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return Some(name.to_string());
            }
        }

        // Bracketed format [Tool: name]
        if trimmed.starts_with("[Tool:") && trimmed.ends_with(']') {
            let name = trimmed["[Tool:".len()..trimmed.len() - 1].trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }

        None
    }

    /// Check if a line is an agent message (not tool output or tool invocation).
    pub fn is_message_line(line: &str) -> bool {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();

        // Empty lines are not messages
        if trimmed.is_empty() {
            return false;
        }

        // Tool starts are not messages
        if Self::extract_tool_name(&clean).is_some() {
            return false;
        }

        // Common TUI / prompt lines are not messages
        if trimmed.starts_with("total ") || trimmed.starts_with("-r") || trimmed.starts_with("dr") {
            return false;
        }

        if trimmed.starts_with("error:") || trimmed.starts_with("Error:") {
            return false;
        }

        if trimmed.starts_with("warning:") || trimmed.starts_with("Warning:") {
            return false;
        }

        if trimmed.starts_with('/') || trimmed.starts_with("./") {
            return false;
        }

        // Check if there is some text (contains spaces)
        trimmed.contains(' ')
    }

    /// Extract message content.
    pub fn extract_message(line: &str) -> Option<String> {
        if !Self::is_message_line(line) {
            return None;
        }

        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();

        // Strip any leading bullet markers if present, but keep the text
        let content = if let Some(rest) = trimmed.strip_prefix("⏺") {
            rest.trim()
        } else if let Some(rest) = trimmed.strip_prefix("●") {
            rest.trim()
        } else if let Some(rest) = trimmed.strip_prefix("-") {
            rest.trim()
        } else {
            trimmed
        };

        if content.is_empty() {
            None
        } else {
            Some(content.to_string())
        }
    }
}

impl AgentOutputMatcher for AntiGravityOutputMatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::AntiGravity
    }

    fn is_tool_start(&self, line_content: &str) -> Option<String> {
        Self::extract_tool_name(line_content)
    }

    fn is_tool_end(&self, line_content: &str, _tool_name: &str) -> bool {
        let clean = strip_ansi_codes(line_content);
        let trimmed = clean.trim();

        // In AntiGravity, a tool ends when we see an empty line or a new tool.
        trimmed.is_empty() || Self::extract_tool_name(&clean).is_some()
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

        if trimmed.is_empty() {
            return false;
        }

        if Self::extract_tool_name(&clean).is_some() {
            return false;
        }

        if Self::is_message_line(line_content) {
            return false;
        }

        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// M9: agent prose must be distinguishable from shell and tool output, or
    /// the native-TUI harness records command echoes as assistant messages.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agy_is_agent_message() {
        // agy marks assistant turns with a leading bullet.
        assert!(AntiGravityOutputMatcher::is_message_line(
            "⏺ I will now create the greeting file."
        ));

        // Tool invocations and their output are not agent messages.
        assert!(!AntiGravityOutputMatcher::is_message_line(
            "Executing tool: write_to_file"
        ));
        assert!(!AntiGravityOutputMatcher::is_message_line(""));

        // The bullet is stripped from the extracted content.
        assert_eq!(
            AntiGravityOutputMatcher::extract_message("⏺ Hello there").as_deref(),
            Some("Hello there")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_antigravity_output_matcher_tool_starts() {
        let matcher = AntiGravityOutputMatcher::new();

        assert_eq!(
            matcher.is_tool_start("Executing tool: edit_file"),
            Some("edit_file".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("Calling tool: run_command"),
            Some("run_command".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("✦ Tool: web_search"),
            Some("web_search".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("✦ edit_file"),
            Some("edit_file".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("[Tool: edit_file]"),
            Some("edit_file".to_string())
        );

        assert_eq!(matcher.is_tool_start("Some other output line"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_antigravity_output_matcher_messages() {
        let matcher = AntiGravityOutputMatcher::new();

        assert!(matcher.is_agent_message("I will now read the file to verify its contents."));
        assert!(matcher.is_agent_message("⏺ I will now edit the file."));
        assert!(matcher.is_agent_message("● Let's run the tests."));

        assert_eq!(
            matcher.extract_message_content("⏺ I will now edit the file."),
            Some("I will now edit the file.".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_antigravity_output_matcher_tool_end() {
        let matcher = AntiGravityOutputMatcher::new();

        assert!(matcher.is_tool_end("", "edit_file"));
        assert!(matcher.is_tool_end("Executing tool: run_command", "edit_file"));
        assert!(!matcher.is_tool_end("I will now read the file.", "edit_file"));
    }
}
