// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ZCode Output Matcher
//!
//! Pattern matching for ZCode's native full-screen TUI (`zcode` with no
//! arguments; Z.ai, [github.com/zai-org/ZCode](https://github.com/zai-org/ZCode)).
//! ZCode has no ACP, so Agent Harbor observes interactive sessions through this
//! matcher and the SQLite session watcher (`session_watchers/zcode.rs`).
//!
//! The patterns come from the TUI source at tag `v4.0.0` (CLI 0.18.0,
//! `apps/zcode-cli/packages/tui/src/app-tool-components.tsx` and
//! `app-tool-transcript.ts`) and from a tmux capture of a real session,
//! `tests/fixtures/zcode/tui_lines.txt` (2026-11-24).
//!
//! # Screen layout
//!
//! The transcript is a scroll box whose rows start at column 3. When the
//! terminal is at least 120 columns wide, a 42-column sidebar (status, sub-agents,
//! MCP servers, modified files, todos) shares each row on the right, so one
//! terminal line can carry transcript text and unrelated sidebar text. The
//! matcher keeps only the transcript part of a line ([`transcript_text`]).
//! Below the transcript sits the framed prompt box (`╭─ Yolo ─…`, `│ Type a
//! prompt`) and a right-aligned token counter (`6 (0%)`).
//!
//! # Transcript rows
//!
//! | Row (after the 3-column indent)            | Meaning                         |
//! |--------------------------------------------|---------------------------------|
//! | `Tool <Name> pending\|running\|completed\|failed` | a tool without a custom title |
//! | `Read <path>` / `Edit <path>`              | the titled Read and Edit tools  |
//! | `  <key>: <value>` (indent 5)              | tool input details              |
//! | `  output:` then `    <line>` (indent 7)   | restored tool output            |
//! | `     1 - old` / `     1 + new` (indent 8) | an Edit's diff                  |
//! | other text                                 | the assistant's markdown reply  |
//! | `⠙ esc to interrupt`                       | the busy indicator              |
//!
//! Tool rows are separated from the next block by one blank row
//! (`marginTop: 1`), which ends a tool block.
//!
//! # Limitations
//!
//! - The user's prompt is drawn on a lighter background and is otherwise
//!   plain text at column 3. A line that still carries its ANSI styling is
//!   recognised by that background ([`USER_PROMPT_BACKGROUND`], the default dark
//!   theme); a line stripped of styling reads as an agent message.
//! - A failed tool's error text sits at column 3 like a reply.
//! - A markdown code block indented by four or more spaces past column 3 reads
//!   as tool output, and a run of four spaces inside a reply ends the
//!   transcript part of the line (the sidebar separator).
//!
//! The session store carries the exact sequence (tool ids, inputs and
//! results); this matcher only places terminal-side markers.

use ah_core::observed_events::AgentType;
use ah_recorder::{LineIndex, TerminalState};

use super::text_utils::strip_ansi_codes;
use super::{AgentOutputMatcher, find_indicator_line_default};

/// Column where transcript rows start (scroll-box padding plus margin).
pub const TRANSCRIPT_INDENT: usize = 3;

/// Column where a tool's detail rows start (`TOOL_DETAIL_INDENT = "  "` in
/// `app-tool-components.tsx`).
pub const TOOL_DETAIL_INDENT: usize = TRANSCRIPT_INDENT + 2;

/// A row whose first character is at or past this column holds no transcript
/// text: it is a sidebar row (the sidebar starts at column 79 at the 120-column
/// breakpoint) or the right-aligned token counter.
const NO_TRANSCRIPT_COLUMN: usize = 40;

/// The gap that separates transcript text from sidebar text on the same row.
/// The content pane ends with its padding and a scrollbar column before the
/// sidebar's own one-column padding, so the gap is at least four columns.
const SIDEBAR_GAP: &str = "    ";

/// SGR background of the user's prompt block in the default dark theme
/// (measured: `\x1b[48;5;237m`).
pub const USER_PROMPT_BACKGROUND: &str = "\x1b[48;5;237m";

/// Tool states printed by an untitled tool row (`Tool <name> <status>`;
/// `ToolTranscriptPart.status` in `app-model.ts`).
const TOOL_STATES: [&str; 4] = ["pending", "running", "completed", "failed"];

/// Tools whose row is titled `<Tool> <path>` (`readDetails` and `editDetails`
/// in `app-tool-transcript.ts`).
const TITLED_TOOLS: [&str; 2] = ["Read", "Edit"];

/// The busy indicator's hint (`activeStatusHint` in `@zcode/i18n`).
const BUSY_HINT: &str = "esc to interrupt";

/// Thought rows (`thought` / `thinking` labels in `@zcode/i18n` en-US).
const THOUGHT_LABELS: [&str; 2] = ["Thought", "Thinking..."];

/// The transcript part of a terminal line: ANSI styling removed, the sidebar
/// cut off, and the leading indent kept. Returns `None` for a row that holds
/// no transcript text.
pub fn transcript_text(line: &str) -> Option<String> {
    let clean = strip_ansi_codes(line);
    let indent = leading_spaces(&clean);
    if indent >= NO_TRANSCRIPT_COLUMN {
        return None;
    }
    let body = &clean[indent..];
    let body = body.find(SIDEBAR_GAP).map_or(body, |end| &body[..end]).trim_end();
    if body.is_empty() {
        return None;
    }
    Some(format!("{}{body}", " ".repeat(indent)))
}

fn leading_spaces(text: &str) -> usize {
    text.len() - text.trim_start_matches(' ').len()
}

/// Output matcher for ZCode's native TUI mode.
#[derive(Debug, Clone)]
pub struct ZcodeOutputMatcher {
    max_search_lines: usize,
}

impl Default for ZcodeOutputMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl ZcodeOutputMatcher {
    /// Create a matcher with the default empty-line search distance.
    pub fn new() -> Self {
        Self {
            max_search_lines: 5,
        }
    }

    /// Create a matcher with a custom empty-line search distance.
    pub fn with_max_search_lines(max_search_lines: usize) -> Self {
        Self { max_search_lines }
    }

    /// The tool a row starts, from either title form.
    fn tool_from_row(row: &str) -> Option<String> {
        if leading_spaces(row) >= TOOL_DETAIL_INDENT {
            return None;
        }
        let row = row.trim();
        if let Some(rest) = row.strip_prefix("Tool ") {
            let (name, state) = rest.rsplit_once(' ')?;
            let name_is_word = !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'));
            if name_is_word && TOOL_STATES.contains(&state) {
                return Some(name.to_string());
            }
            return None;
        }
        // `Read <path>` / `Edit <path>`: the path is one token, which tells
        // the row apart from a reply sentence that starts with the verb.
        let (verb, path) = row.split_once(' ')?;
        let path_like = !path.is_empty()
            && !path.contains(char::is_whitespace)
            && !path.ends_with(['.', ',', ':', ';', '!', '?'])
            && (path.contains('.') || path.contains('/') || path.contains('\\'));
        (TITLED_TOOLS.contains(&verb) && path_like).then(|| verb.to_string())
    }

    /// True for TUI chrome: the prompt frame, the busy indicator, thought
    /// labels and the sidebar-free header rows.
    fn is_chrome(row: &str) -> bool {
        let row = row.trim();
        let Some(first) = row.chars().next() else {
            return false;
        };
        matches!(first, '╭' | '│' | '╰' | '┌' | '└' | '─')
            || ('\u{2800}'..='\u{28ff}').contains(&first)
            || row.ends_with(BUSY_HINT)
            || THOUGHT_LABELS.iter().any(|label| row.starts_with(label))
    }

    /// True for a tool detail, output or diff row.
    fn is_detail_row(row: &str) -> bool {
        leading_spaces(row) >= TOOL_DETAIL_INDENT || row.trim_start().starts_with("[truncated ")
    }

    /// True when the line is an assistant reply row.
    pub fn is_message_line(line: &str) -> bool {
        if line.contains(USER_PROMPT_BACKGROUND) {
            return false;
        }
        let Some(row) = transcript_text(line) else {
            return false;
        };
        Self::tool_from_row(&row).is_none() && !Self::is_chrome(&row) && !Self::is_detail_row(&row)
    }

    /// The reply text of a message row.
    pub fn extract_message(line: &str) -> Option<String> {
        if !Self::is_message_line(line) {
            return None;
        }
        transcript_text(line).map(|row| row.trim().to_string())
    }
}

impl AgentOutputMatcher for ZcodeOutputMatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Zcode
    }

    fn is_tool_start(&self, line_content: &str) -> Option<String> {
        transcript_text(line_content).and_then(|row| Self::tool_from_row(&row))
    }

    fn is_tool_end(&self, line_content: &str, _tool_name: &str) -> bool {
        // A tool block runs from its title over its detail rows and ends at the
        // blank row before the next block.
        match transcript_text(line_content) {
            None => true,
            Some(row) => Self::tool_from_row(&row).is_some() || Self::is_message_line(line_content),
        }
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
        transcript_text(line_content).is_some_and(|row| {
            Self::tool_from_row(&row).is_none()
                && !Self::is_chrome(&row)
                && Self::is_detail_row(&row)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TUI_FIXTURE: &str = include_str!("../../tests/fixtures/zcode/tui_lines.txt");

    /// The captured screen's rows, without the fixture's comment header.
    fn fixture_rows() -> Vec<&'static str> {
        TUI_FIXTURE.lines().filter(|line| !line.starts_with('#')).collect()
    }

    /// The fixture row whose transcript part is `text`.
    fn row(text: &str) -> &'static str {
        fixture_rows()
            .into_iter()
            .find(|line| transcript_text(line).is_some_and(|row| row.trim() == text))
            .unwrap_or_else(|| panic!("fixture has no row {text:?}"))
    }

    /// The fixture line that contains `text` anywhere (sidebar included).
    fn line_with(text: &str) -> &'static str {
        fixture_rows()
            .into_iter()
            .find(|line| line.contains(text))
            .unwrap_or_else(|| panic!("fixture has no line with {text:?}"))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_zcode_is_agent_message() {
        let matcher = ZcodeOutputMatcher::new();

        // Every reply row of the capture, including those sharing a line with
        // sidebar text, and only those, is a message.
        let replies = [
            "tidy notes.txt", // the prompt, styling stripped (see Limitations)
            "File does not exist. Note: your current working directory is /workspace.",
            "I listed the workspace, read notes.txt and changed its code word.",
            "- The word was marigold.",
            "- It is now tulip.",
            "The second file does not exist.",
        ];
        let detected: Vec<String> = fixture_rows()
            .into_iter()
            .filter_map(ZcodeOutputMatcher::extract_message)
            .collect();
        assert_eq!(
            detected.iter().map(String::as_str).collect::<Vec<_>>(),
            replies,
            "messages detected in the fixture"
        );

        for line in [
            row("Tool Bash completed"),
            row("command: ls -la"),
            row("Read notes.txt"),
            row("Edit notes.txt"),
            row("1 - The code word is marigold."),
            row("│ Type a prompt"),
            "   Tool Bash running",
            "  ⠙ esc to interrupt                                                                              1",
            "                                                                                                              6 (0%)",
            "",
        ] {
            assert!(!matcher.is_agent_message(line), "not a message: {line:?}");
        }

        // A sentence that starts with a tool verb is still a reply.
        assert!(matcher.is_agent_message("   Read the file first, then edit it."));
        assert!(matcher.is_agent_message("   Edit notes.txt."));
        // The prompt keeps its background when the line is styled.
        assert!(!matcher.is_agent_message(
            "\x1b[48;5;233m  \x1b[48;5;237m \x1b[38;5;254mtidy notes.txt\x1b[38;5;15m"
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_zcode_extract_message_content() {
        let matcher = ZcodeOutputMatcher::new();
        assert_eq!(
            matcher.extract_message_content(row(
                "I listed the workspace, read notes.txt and changed its code word."
            )),
            Some("I listed the workspace, read notes.txt and changed its code word.".to_string())
        );
        assert_eq!(
            matcher.extract_message_content(
                "\x1b[48;5;233m   \x1b[38;5;254mok\x1b[38;5;15m          \x1b[48;5;235m ▼ Todos"
            ),
            Some("ok".to_string())
        );
        assert_eq!(matcher.extract_message_content(row("Read notes.txt")), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_zcode_tool_start() {
        let matcher = ZcodeOutputMatcher::new();
        let starts: Vec<String> = fixture_rows()
            .into_iter()
            .filter_map(|line| matcher.is_tool_start(line))
            .collect();
        assert_eq!(starts, ["Bash", "Read", "Edit", "Read"]);

        for (line, tool) in [
            ("   Tool Bash running", "Bash"),
            ("   Tool Write pending", "Write"),
            ("   Tool mcp:node_repl.run failed", "mcp:node_repl.run"),
            ("   Read src/main.rs", "Read"),
            ("\x1b[38;5;109m   Edit /etc/hosts\x1b[0m", "Edit"),
        ] {
            assert_eq!(
                matcher.is_tool_start(line),
                Some(tool.to_string()),
                "{line:?}"
            );
        }
        for line in [
            "   Tool Bash finished",
            "   Tool use is enabled",
            "   Read the file.",
            "   Read README",
            "     Read notes.txt",
            "   Edit notes.txt.",
            row("command: ls -la"),
        ] {
            assert_eq!(matcher.is_tool_start(line), None, "{line:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_zcode_tool_end() {
        let matcher = ZcodeOutputMatcher::new();
        assert!(!matcher.is_tool_end(row("command: ls -la"), "Bash"));
        assert!(!matcher.is_tool_end(row("1 + The code word is tulip."), "Edit"));
        // The blank row after a block, even when the sidebar fills it.
        assert!(matcher.is_tool_end(line_with("No subagents yet."), "Bash"));
        assert!(matcher.is_tool_end("", "Bash"));
        assert!(matcher.is_tool_end(row("Read notes.txt"), "Bash"));
        assert!(matcher.is_tool_end(row("The second file does not exist."), "Read"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_zcode_is_tool_output() {
        let matcher = ZcodeOutputMatcher::new();
        let outputs: Vec<String> = fixture_rows()
            .into_iter()
            .filter(|line| matcher.is_tool_output(line))
            .filter_map(|line| transcript_text(line).map(|row| row.trim().to_string()))
            .collect();
        assert_eq!(
            outputs,
            [
                "command: ls -la",
                "1 - The code word is marigold.",
                "1 + The code word is tulip.",
            ]
        );
        assert!(matcher.is_tool_output("     output:"));
        assert!(matcher.is_tool_output("       total 8"));
        assert!(matcher.is_tool_output("       [truncated 3 lines]"));
        assert!(!matcher.is_tool_output(row("Tool Bash completed")));
        assert!(!matcher.is_tool_output(row("- It is now tulip.")));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_zcode_transcript_text_drops_the_sidebar() {
        assert_eq!(
            transcript_text(row("Edit notes.txt")).as_deref(),
            Some("   Edit notes.txt")
        );
        assert_eq!(
            transcript_text(line_with("▼ MCP")).as_deref(),
            Some("   Read notes.txt")
        );
        assert_eq!(transcript_text(line_with("No subagents yet.")), None);
        assert_eq!(transcript_text(line_with("ZCode 0.18.0")), None);
        assert_eq!(transcript_text(line_with("6 (0%)")), None);
        assert_eq!(transcript_text("   "), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_zcode_agent_type_and_registry() {
        assert_eq!(ZcodeOutputMatcher::new().agent_type(), AgentType::Zcode);
        let matcher = super::super::get_matcher_for_agent(&AgentType::Zcode)
            .expect("ZCode has an output matcher");
        assert_eq!(matcher.agent_type(), AgentType::Zcode);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_zcode_find_indicator_line() {
        let matcher = ZcodeOutputMatcher::new();
        let mut terminal = TerminalState::new(24, 80);
        terminal.process_data("   Tool Bash completed\r\n".as_bytes());
        terminal.process_data("     command: ls -la\r\n".as_bytes());
        terminal.process_data(b"\r\n");
        let indicator = matcher.find_indicator_line(&terminal, LineIndex(0), LineIndex(1));
        assert_eq!(indicator, LineIndex(2));
    }
}
