// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MiniMax Code (`mcode`) output matcher.
//!
//! Pattern matching for MiniMax Code's native TUI (`mcode [prompt]`). The
//! patterns come from a 0.7.6 PTY capture (120×40, regular TUI mode) of a
//! turn that ran one `bash` call; see
//! `tests/fixtures/minimax-code/0.7.6/tui_lines.txt` (MiniMax Code campaign
//! M9).
//!
//! # TUI output characteristics
//!
//! | Line (after the indent)                         | Meaning                         |
//! |-------------------------------------------------|---------------------------------|
//! | `› <text>`                                      | the user's prompt               |
//! | `└ • Running  <description>`                    | a tool call has started         |
//! | `└ • Ran  <description> · N output line(s)`     | the tool call finished          |
//! | `● <text>`                                      | assistant text                  |
//! | `└ Completed in <duration> · …`                 | the turn ended                  |
//! | `⠋ Loading · … Esc stop`, `⠙ Running · …`       | braille spinner status line     |
//! | `╭─ v0.7.6 ─ … ─ ● Ready ─╮`, `│ … │`, `╰…╯`     | the welcome card (box drawing)  |
//! | `<cwd> │ Full access │ ✦ <model> · …`           | the status bar                  |
//! | `Message · Enter send · Ctrl+J newline …`       | the input hint: ready for input |
//!
//! A tool is named in the TUI by the description the model gave it (`bash`'s
//! `description`), not by the tool name, so `is_tool_start` returns that
//! description.

use ah_core::observed_events::AgentType;
use ah_recorder::{LineIndex, TerminalState};

use super::text_utils::strip_ansi_codes;
use super::{AgentOutputMatcher, find_indicator_line_default};

/// Markers observed in the 0.7.6 TUI.
pub mod symbols {
    /// Assistant text marker (`●`). The same glyph appears in `● Ready`
    /// inside the welcome card's top border, which is box drawing.
    pub const MESSAGE_MARKER: char = '●';
    /// Tool-call line prefix (`└ •`).
    pub const TOOL_PREFIX: &str = "└ •";
    /// The verb of a running tool call.
    pub const TOOL_RUNNING: &str = "Running";
    /// The verb of a finished tool call.
    pub const TOOL_RAN: &str = "Ran";
    /// The end-of-turn line prefix (`└ Completed in`).
    pub const TURN_COMPLETED: &str = "└ Completed in";
    /// The prompt marker (`›`).
    pub const PROMPT_MARKER: char = '›';
    /// The input hint shown while the TUI waits for a message.
    pub const READY_HINT: &str = "Message · Enter send";
}

/// Output matcher for MiniMax Code's native TUI.
#[derive(Debug, Clone)]
pub struct MinimaxCodeOutputMatcher {
    max_search_lines: usize,
}

impl Default for MinimaxCodeOutputMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl MinimaxCodeOutputMatcher {
    /// A matcher with the default empty-line search distance.
    pub fn new() -> Self {
        Self {
            max_search_lines: 5,
        }
    }

    /// The trimmed text of a line with its ANSI codes removed.
    fn clean(line: &str) -> String {
        strip_ansi_codes(line).trim().to_string()
    }

    /// A braille-pattern spinner frame (U+2800–U+28FF).
    fn is_braille_spinner(ch: char) -> bool {
        ('\u{2800}'..='\u{28ff}').contains(&ch)
    }

    /// A spinner status line (`⠋ Loading · … Esc stop`).
    pub fn is_status_line(line: &str) -> bool {
        Self::clean(line).chars().next().is_some_and(Self::is_braille_spinner)
    }

    /// A line of the welcome card or another frame: it starts or ends with a
    /// box-drawing character.
    fn is_box_line(clean: &str) -> bool {
        let is_box = |ch: char| ('\u{2500}'..='\u{257f}').contains(&ch);
        clean.chars().next().is_some_and(is_box) || clean.chars().last().is_some_and(is_box)
    }

    /// The status bar (`<cwd> │ <permissions> │ ✦ <model> …`).
    fn is_status_bar(clean: &str) -> bool {
        clean.contains(" │ ") && clean.contains('✦')
    }

    /// The input hint shown when the TUI is ready for the next message.
    pub fn is_ready_hint(line: &str) -> bool {
        Self::clean(line).starts_with(symbols::READY_HINT)
    }

    /// A user prompt line (`› <text>`), returning the text. The input
    /// placeholder (`›  Ask Mcode to do anything`) is not a prompt.
    pub fn extract_prompt(line: &str) -> Option<String> {
        let clean = Self::clean(line);
        let text = clean.strip_prefix(symbols::PROMPT_MARKER)?.trim();
        (!text.is_empty() && text != "Ask Mcode to do anything").then(|| text.to_string())
    }

    /// The description of the tool call a `└ • <verb>  <description>` line
    /// shows, with its verb.
    fn tool_line(line: &str) -> Option<(&'static str, String)> {
        let clean = Self::clean(line);
        let rest = clean.strip_prefix(symbols::TOOL_PREFIX)?.trim_start();
        for verb in [symbols::TOOL_RUNNING, symbols::TOOL_RAN] {
            if let Some(after) = rest.strip_prefix(verb) {
                if !(after.is_empty() || after.starts_with(' ')) {
                    continue;
                }
                // `Ran  <description> · 1 output line`: drop the summary.
                let description = after.split(" · ").next().unwrap_or("").trim();
                let description = if description.is_empty() {
                    "tool"
                } else {
                    description
                };
                return Some((verb, description.to_string()));
            }
        }
        None
    }

    /// An assistant text line (`● <text>`), not the `● Ready` of the card.
    pub fn is_message_line(line: &str) -> bool {
        Self::extract_message(line).is_some()
    }

    /// The text of an assistant line.
    pub fn extract_message(line: &str) -> Option<String> {
        let clean = Self::clean(line);
        if Self::is_box_line(&clean) {
            return None;
        }
        let text = clean.strip_prefix(symbols::MESSAGE_MARKER)?.trim();
        (!text.is_empty()).then(|| text.to_string())
    }

    /// The end-of-turn line (`└ Completed in 0s · …`).
    pub fn is_turn_completed(line: &str) -> bool {
        Self::clean(line).starts_with(symbols::TURN_COMPLETED)
    }
}

impl AgentOutputMatcher for MinimaxCodeOutputMatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::MinimaxCode
    }

    /// A `└ • Running  <description>` line starts a tool call.
    fn is_tool_start(&self, line_content: &str) -> Option<String> {
        match Self::tool_line(line_content) {
            Some((symbols::TOOL_RUNNING, description)) => Some(description),
            _ => None,
        }
    }

    /// The call ends at its `└ • Ran` line, at the next message or tool
    /// call, or when the turn completes.
    fn is_tool_end(&self, line_content: &str, _tool_name: &str) -> bool {
        matches!(Self::tool_line(line_content), Some((symbols::TOOL_RAN, _)))
            || Self::is_message_line(line_content)
            || Self::is_turn_completed(line_content)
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

    /// Anything that is not chrome, a prompt, a tool line or a message is the
    /// output a tool prints (shown under its call with Ctrl+O details).
    fn is_tool_output(&self, line_content: &str) -> bool {
        let clean = Self::clean(line_content);
        !(clean.is_empty()
            || Self::is_status_line(line_content)
            || Self::is_box_line(&clean)
            || Self::is_status_bar(&clean)
            || Self::is_ready_hint(line_content)
            || Self::extract_prompt(line_content).is_some()
            || clean.starts_with(symbols::PROMPT_MARKER)
            || Self::tool_line(line_content).is_some()
            || Self::is_message_line(line_content)
            || Self::is_turn_completed(line_content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TUI: &str = include_str!("../../tests/fixtures/minimax-code/0.7.6/tui_lines.txt");

    fn lines() -> impl Iterator<Item = &'static str> {
        TUI.lines().filter(|line| !line.starts_with('#'))
    }

    #[test]
    fn test_minimax_code_matcher_reads_the_captured_turn() {
        let matcher = MinimaxCodeOutputMatcher::new();
        let starts: Vec<String> = lines().filter_map(|l| matcher.is_tool_start(l)).collect();
        assert!(
            !starts.is_empty() && starts.iter().all(|s| s == "print a marker" || s == "tool"),
            "tool starts: {starts:?}"
        );
        assert!(starts.iter().any(|s| s == "print a marker"));
        let ends = lines().filter(|l| l.contains("└ • Ran")).count();
        assert_eq!(ends, 1, "one finished call");
        assert!(
            lines()
                .filter(|l| l.contains("└ • Ran"))
                .all(|l| matcher.is_tool_end(l, "print a marker"))
        );
        let messages: Vec<String> =
            lines().filter_map(|l| matcher.extract_message_content(l)).collect();
        assert_eq!(messages, vec!["done after tool".to_string()]);
        let prompts: Vec<String> =
            lines().filter_map(MinimaxCodeOutputMatcher::extract_prompt).collect();
        assert!(
            prompts.iter().all(|p| p == "run the marker command"),
            "{prompts:?}"
        );
        assert!(lines().any(MinimaxCodeOutputMatcher::is_ready_hint));
        assert!(lines().any(MinimaxCodeOutputMatcher::is_turn_completed));
        assert_eq!(matcher.agent_type(), AgentType::MinimaxCode);
    }

    #[test]
    fn minimax_code_chrome_is_neither_message_nor_tool_output() {
        let matcher = MinimaxCodeOutputMatcher::new();
        for chrome in [
            "  ╭─ v0.7.6 ──────────────────────────── ● Ready ─╮",
            "  │ › Use /context to check the current Session context budget. │",
            "    ⠋ Loading · Alt+Enter queue · Enter steer · Ctrl+O details · Esc stop",
            "  …/home/user/work │ Full access │ ✦ poc-model · Thinking Off",
            "    Message · Enter send · Ctrl+J newline       Tip: /goal keeps work focused",
            "  ›  Ask Mcode to do anything",
            "    └ Completed in 0s · ⚡ 242 tok/s",
        ] {
            assert!(!matcher.is_agent_message(chrome), "{chrome}");
            assert!(!matcher.is_tool_output(chrome), "{chrome}");
            assert!(matcher.is_tool_start(chrome).is_none(), "{chrome}");
        }
        assert!(matcher.is_tool_output("poc-tool-output"));
        assert_eq!(
            matcher.is_tool_start("\x1b[2m  └ • Running  print a marker\x1b[0m").as_deref(),
            Some("print a marker"),
            "ANSI styling is ignored"
        );
        assert!(matcher.is_tool_start("  └ • Runningfoo").is_none());
        assert!(matcher.is_tool_end("  └ • Ran  print a marker · 1 output line", "x"));
        assert!(!matcher.is_tool_end("  └ • Running  print a marker", "x"));
    }
}
