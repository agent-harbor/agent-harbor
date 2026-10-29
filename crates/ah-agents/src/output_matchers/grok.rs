// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Grok Build CLI Output Matcher
//!
//! Implements pattern matching for Grok's interactive inline TUI output
//! (`grok --no-alt-screen`). Patterns were derived from PTY captures against
//! grok v0.2.73 (2026-06-29); see `tests/fixtures/grok/tui_lines.txt`.
//!
//! # Grok TUI Output Characteristics
//!
//! Grok's inline TUI uses ANSI styling, box-drawing frames, braille spinners,
//! and Unicode markers to distinguish message kinds:
//!
//! | Marker / prefix | Meaning |
//! |-----------------|---------|
//! | `#N `           | User prompt for turn N |
//! | `◆`             | Tool invocation or thinking block |
//! | `┃`             | Tool output / detail lines |
//! | `❙`             | Block/list indicator (often precedes `◆`) |
//! | `⠋` `⠧` …       | Braille spinner status lines |
//!
//! # Tool Display Patterns
//!
//! ACP / session-file tool titles map to TUI display as follows:
//!
//! | Session name | TUI display | Example |
//! |--------------|-------------|---------|
//! | `Shell`      | `Run` / `Execute` / `Shell` | `◆ Run ls -la` |
//! | `Read`       | `Read`      | `◆ Read path/to/file` |
//! | `Glob`       | `Glob`      | `◆ Glob **/*.rs` |
//! | `Grep`       | `Grep`      | `◆ Grep pattern` |
//! | `Write`      | `Write`     | `◆ Write out.txt` |
//! | `Edit`       | `Edit`      | `◆ Edit src/main.rs` |
//!
//! Agent explanatory text appears as plain sentences without `#`, `◆`, or `┃`
//! prefixes — similar to OpenCode's conversational lines.

use ah_core::observed_events::AgentType;
use ah_recorder::{LineIndex, TerminalState};

use super::text_utils::strip_ansi_codes;
use super::{AgentOutputMatcher, find_indicator_line_default};

/// Unicode markers observed in Grok inline TUI output (v0.2.73).
pub mod symbols {
    /// Tool / thinking card marker (filled diamond: ◆)
    pub const TOOL_MARKER: char = '◆';
    /// Tool output / detail line prefix (┃)
    pub const TOOL_OUTPUT: char = '┃';
    /// Block/list indicator (❙)
    pub const BLOCK_MARKER: char = '❙';
}

/// Tool display titles shown in Grok's TUI (match ACP `title` field).
pub mod tool_titles {
    pub const READ: &str = "Read";
    pub const SHELL: &str = "Shell";
    pub const RUN: &str = "Run";
    pub const EXECUTE: &str = "Execute";
    pub const GLOB: &str = "Glob";
    pub const GREP: &str = "Grep";
    pub const WRITE: &str = "Write";
    pub const EDIT: &str = "Edit";
}

/// Internal tool names aligned with `chat_history.jsonl` `tool_calls[].name`.
pub mod tool_names {
    pub const READ: &str = "Read";
    pub const SHELL: &str = "Shell";
    pub const GLOB: &str = "Glob";
    pub const GREP: &str = "Grep";
    pub const WRITE: &str = "Write";
    pub const EDIT: &str = "Edit";
}

/// Output matcher for Grok Build CLI native TUI mode.
#[derive(Debug, Clone, Default)]
pub struct GrokOutputMatcher {
    max_search_lines: usize,
}

impl GrokOutputMatcher {
    /// Create a new Grok output matcher with default settings.
    pub fn new() -> Self {
        Self {
            max_search_lines: 5,
        }
    }

    /// Create a matcher with a custom empty-line search distance.
    pub fn with_max_search_lines(max_search_lines: usize) -> Self {
        Self { max_search_lines }
    }

    /// Returns true when `ch` is a braille-pattern spinner frame (U+2800–U+28FF).
    fn is_braille_spinner(ch: char) -> bool {
        ('\u{2800}'..='\u{28ff}').contains(&ch)
    }

    /// Strip Grok block markers (`❙`, `◆`) from the start of a line.
    fn strip_leading_markers(line: &str) -> String {
        let mut trimmed = strip_ansi_codes(line).trim().to_string();
        loop {
            let next = trimmed.trim_start();
            if next.starts_with(symbols::BLOCK_MARKER) {
                trimmed = next[symbols::BLOCK_MARKER.len_utf8()..].trim_start().to_string();
                continue;
            }
            if next.starts_with(symbols::TOOL_MARKER) {
                trimmed = next[symbols::TOOL_MARKER.len_utf8()..].trim_start().to_string();
                continue;
            }
            break;
        }
        trimmed
    }

    /// True when the line is a numbered user prompt (`#1 ...`, `#12 ...`).
    fn is_user_prompt_line(line: &str) -> bool {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();
        let Some(rest) = trimmed.strip_prefix('#') else {
            return false;
        };
        let digit_len = rest.chars().take_while(|c| c.is_ascii_digit()).count();
        if digit_len == 0 {
            return false;
        }
        let after_digits = rest[digit_len..].trim_start();
        !after_digits.is_empty()
    }

    /// True when the line is a TUI status/spinner line.
    fn is_status_line(line: &str) -> bool {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            return false;
        }

        if trimmed.chars().next().is_some_and(Self::is_braille_spinner) {
            return true;
        }

        let lower = trimmed.to_ascii_lowercase();
        for needle in [
            "starting session",
            "waiting",
            "retrying",
            "thinking…",
            "thinking...",
            "shift+tab:",
            "ctrl+",
            "always-approve",
            "grok build",
            "tier:",
            "subscribe",
            "logout",
            "quitctrl",
            "new worktree",
            "resume session",
        ] {
            if lower.contains(needle) {
                return true;
            }
        }

        false
    }

    /// True when the line is a thinking/reasoning card (not a tool invocation).
    fn is_thinking_line(line: &str) -> bool {
        let payload = Self::strip_leading_markers(line);
        let lower = payload.to_ascii_lowercase();
        lower.starts_with("thought for")
            || lower.starts_with("thoughtfor")
            || lower.starts_with("thinking")
    }

    /// True when the line uses box-drawing TUI chrome.
    fn is_box_drawing_line(line: &str) -> bool {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();
        trimmed.chars().next().is_some_and(|c| {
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
        })
    }

    /// Extract tool name from a tool invocation line.
    fn extract_tool_from_line(line: &str) -> Option<String> {
        let payload = Self::strip_leading_markers(line);
        if payload.is_empty() || Self::is_thinking_line(line) {
            return None;
        }

        // Direct title at line start (with or without ◆ prefix stripped above).
        if let Some(name) = Self::match_tool_title(&payload) {
            return Some(name);
        }

        None
    }

    fn match_tool_title(payload: &str) -> Option<String> {
        let checks: [(&str, &str); 8] = [
            (tool_titles::RUN, tool_names::SHELL),
            (tool_titles::EXECUTE, tool_names::SHELL),
            (tool_titles::SHELL, tool_names::SHELL),
            (tool_titles::READ, tool_names::READ),
            (tool_titles::GLOB, tool_names::GLOB),
            (tool_titles::GREP, tool_names::GREP),
            (tool_titles::WRITE, tool_names::WRITE),
            (tool_titles::EDIT, tool_names::EDIT),
        ];

        for (title, name) in checks {
            if let Some(rest) = payload.strip_prefix(title) {
                if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('`') {
                    return Some(name.to_string());
                }
            }
        }

        None
    }

    /// True when the line is tool output (┃ prefix or command listing patterns).
    fn is_tool_output_line(line: &str) -> bool {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();

        if trimmed.is_empty() {
            return false;
        }

        if trimmed.starts_with(symbols::TOOL_OUTPUT) {
            return true;
        }

        if trimmed.starts_with("total ") {
            return true;
        }
        if trimmed.starts_with("-r") || trimmed.starts_with("dr") {
            return true;
        }
        if trimmed.starts_with("error:") || trimmed.starts_with("Error:") {
            return true;
        }
        if trimmed.starts_with("warning:") || trimmed.starts_with("Warning:") {
            return true;
        }
        if trimmed.starts_with('/') || trimmed.starts_with("./") {
            return true;
        }

        false
    }

    /// True when the line is an agent explanatory message.
    pub fn is_message_line(line: &str) -> bool {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();

        if trimmed.is_empty() {
            return false;
        }

        if Self::is_user_prompt_line(line) {
            return false;
        }
        if Self::extract_tool_from_line(line).is_some() {
            return false;
        }
        if Self::is_thinking_line(line) {
            return false;
        }
        if Self::is_tool_output_line(line) {
            return false;
        }
        if Self::is_status_line(line) {
            return false;
        }
        if Self::is_box_drawing_line(line) {
            return false;
        }
        if trimmed.starts_with(symbols::BLOCK_MARKER) || trimmed.starts_with(symbols::TOOL_MARKER) {
            return false;
        }

        if trimmed.chars().all(|c| !c.is_alphanumeric()) {
            return false;
        }

        trimmed.contains(' ')
    }

    /// Extract clean agent message text.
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

impl AgentOutputMatcher for GrokOutputMatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Grok
    }

    fn is_tool_start(&self, line_content: &str) -> Option<String> {
        Self::extract_tool_from_line(line_content)
    }

    fn is_tool_end(&self, line_content: &str, _tool_name: &str) -> bool {
        let clean = strip_ansi_codes(line_content);
        let trimmed = clean.trim();

        trimmed.is_empty()
            || Self::extract_tool_from_line(line_content).is_some()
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

        if trimmed.is_empty() {
            return false;
        }

        if Self::extract_tool_from_line(line_content).is_some() {
            return false;
        }

        if Self::is_message_line(line_content) {
            return false;
        }

        Self::is_tool_output_line(line_content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const _TUI_FIXTURE: &str = include_str!("../../tests/fixtures/grok/tui_lines.txt");

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_is_agent_message() {
        let matcher = GrokOutputMatcher::new();

        assert!(matcher.is_agent_message("I'll start by exploring the workspace."));
        assert!(matcher.is_agent_message(
            "The directory contains only the expected temporary workspace entries."
        ));
        assert!(matcher.is_agent_message("Here is a summary of what I found in the listing."));

        assert!(!matcher.is_agent_message("#1 Run ls -la and tell me what you see."));
        assert!(!matcher.is_agent_message("◆ Run ls -la"));
        assert!(!matcher.is_agent_message("◆ Read specs/Grok-Build.md"));
        assert!(!matcher.is_agent_message("❙ ◆ Thought for 0.0s"));
        assert!(!matcher.is_agent_message("◆ Thinking…"));
        assert!(!matcher.is_agent_message("⠋ Starting session… 0.0s"));
        assert!(!matcher.is_agent_message("┃ total 0"));
        assert!(!matcher.is_agent_message("┃ drwx------ 2 zahary users 40 Jun 29 18:50 ."));
        assert!(!matcher.is_agent_message("╭────────────────────────────────────────────────╮"));
        assert!(!matcher.is_agent_message("Shift+Tab:mode  │  Ctrl+;:queue  │  Ctrl+x:shortcuts"));
        assert!(!matcher.is_agent_message(""));

        let agent_fixture_lines = [
            "I'll start by exploring the workspace and listing files.",
            "The directory contains only the expected temporary workspace entries.",
            "Here is a summary of what I found in the listing.",
        ];
        for line in agent_fixture_lines {
            assert!(
                matcher.is_agent_message(line),
                "fixture agent line should be detected: {line:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_extract_message_content() {
        let matcher = GrokOutputMatcher::new();

        assert_eq!(
            matcher.extract_message_content("I'll start by exploring the workspace."),
            Some("I'll start by exploring the workspace.".to_string())
        );

        assert_eq!(
            matcher.extract_message_content("\x1b[32mHere is a summary of what I found.\x1b[0m"),
            Some("Here is a summary of what I found.".to_string())
        );

        assert_eq!(matcher.extract_message_content("◆ Run ls -la"), None);
        assert_eq!(matcher.extract_message_content("#1 Run ls -la"), None);
        assert_eq!(matcher.extract_message_content("┃ total 0"), None);
        assert_eq!(matcher.extract_message_content(""), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_tool_start() {
        let matcher = GrokOutputMatcher::new();

        assert_eq!(
            matcher.is_tool_start("◆ Run ls -la"),
            Some("Shell".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("◆ Read specs/Grok-Build.md"),
            Some("Read".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("◆ Glob **/*Grok*"),
            Some("Glob".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("◆ Shell cat file.txt"),
            Some("Shell".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("◆ Execute pwd"),
            Some("Shell".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("◆ Grep pattern workspace"),
            Some("Grep".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("◆ Write output.txt"),
            Some("Write".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("◆ Edit src/main.rs"),
            Some("Edit".to_string())
        );
        assert_eq!(
            matcher.is_tool_start("❙ ◆ Run ls -la"),
            Some("Shell".to_string())
        );

        assert_eq!(matcher.is_tool_start("◆ Thought for 0.0s"), None);
        assert_eq!(matcher.is_tool_start("◆ Thinking…"), None);
        assert_eq!(matcher.is_tool_start("I'll read the file for you."), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_tool_end() {
        let matcher = GrokOutputMatcher::new();

        assert!(matcher.is_tool_end("", "Shell"));
        assert!(matcher.is_tool_end("◆ Read other.txt", "Shell"));
        assert!(matcher.is_tool_end("I found the file.", "Read"));
        assert!(!matcher.is_tool_end("┃ total 0", "Shell"));
        assert!(!matcher.is_tool_end("drwx------ 2 zahary users 40", "Shell"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_is_tool_output() {
        let matcher = GrokOutputMatcher::new();

        assert!(matcher.is_tool_output("┃ total 0"));
        assert!(matcher.is_tool_output("┃ drwx------ 2 zahary users 40 Jun 29 18:50 ."));
        assert!(matcher.is_tool_output("total 16"));
        assert!(matcher.is_tool_output("-rw-r--r-- 1 zahary users 42 file.txt"));

        assert!(!matcher.is_tool_output("◆ Run ls -la"));
        assert!(!matcher.is_tool_output("I'll summarize the directory listing."));
        assert!(!matcher.is_tool_output(""));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_agent_type() {
        let matcher = GrokOutputMatcher::new();
        assert_eq!(matcher.agent_type(), AgentType::Grok);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_find_indicator_line() {
        let matcher = GrokOutputMatcher::new();
        let mut terminal = TerminalState::new(24, 80);

        terminal.process_data("\x1b[32m◆ Run ls -la\x1b[0m\n".as_bytes());
        terminal.process_data("┃ total 0\n".as_bytes());
        terminal.process_data(b"\n");

        let indicator = matcher.find_indicator_line(&terminal, LineIndex(0), LineIndex(1));
        assert_eq!(indicator, LineIndex(2));
    }
}
