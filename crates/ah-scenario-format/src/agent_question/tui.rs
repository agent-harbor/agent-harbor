// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The third-party-agent **TUI question model**: a per-agent recognizer that
//! detects an on-screen question from a vt100 screen model, plus a driver that
//! computes the keystrokes to answer it.
//!
//! This is the reusable primitive that makes "automate the answer in each
//! supported agent" testable for agents that render their question in the
//! terminal UI (Codex/Claude/Gemini and the Gemini-lineage Qwen; plus the
//! TUI-driven fallback for any agent). It operates purely on a captured
//! [`vt100::Screen`] — no live agent is launched.
//!
//! Design (spec §Third-Party-Agent TUI Question Model):
//! - **Detection** recognizes the agent's question layout (prompt, option list,
//!   selection cursor, input field) from the *settled* screen.
//! - **Driving** computes the exact keystrokes for the `expectedAnswer`
//!   (arrow/enter for choice lists, typed text + enter for free-form, y/n for
//!   confirmation). The driver re-reads the screen after each keystroke batch to
//!   confirm progress rather than firing a blind sequence — see
//!   [`QuestionDriver::confirm_landed`].

use vt100::Screen;

use super::capabilities::QuestionAgent;
use crate::model::{ExpectedAnswer, QuestionKind, QuestionSpec};

/// One recognized selectable option on a question screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognizedOption {
    /// The row index (0-based) the option occupies on screen.
    pub row: usize,
    /// The option's visible label (list marker and cursor stripped).
    pub label: String,
    /// Whether the input focus cursor is currently on this option (the row the
    /// arrow keys move relative to). For single-select radio lists focus and
    /// selection coincide; for multi-select checkbox lists they are distinct.
    pub focused: bool,
    /// Whether this option is currently *chosen* (radio selected / checkbox
    /// checked). For a fresh single-select list this matches `focused`.
    pub selected: bool,
}

/// The shape of a recognized question on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecognizedKind {
    /// A choice list (single or multi select). Options carry the cursor state.
    Choice {
        /// The presented options, in screen order.
        options: Vec<RecognizedOption>,
        /// Whether the UI indicated multi-select (e.g. checkboxes).
        multi_select: bool,
    },
    /// A free-form text prompt with an input field.
    FreeForm,
    /// A yes/no confirmation prompt.
    Confirmation,
}

/// A question detected on the settled screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognizedQuestion {
    /// The agent whose recognizer matched.
    pub agent: QuestionAgent,
    /// The recognized prompt text.
    pub prompt: String,
    /// The recognized question shape.
    pub kind: RecognizedKind,
}

impl RecognizedQuestion {
    /// The index of the currently-focused option (the row the arrow keys move
    /// relative to), if this is a choice list.
    pub fn focused_index(&self) -> Option<usize> {
        match &self.kind {
            RecognizedKind::Choice { options, .. } => options.iter().position(|o| o.focused),
            _ => None,
        }
    }

    /// The indices of the currently-chosen options (radio selection / checked
    /// checkboxes), if this is a choice list.
    pub fn selected_indices(&self) -> Vec<usize> {
        match &self.kind {
            RecognizedKind::Choice { options, .. } => {
                options.iter().enumerate().filter(|(_, o)| o.selected).map(|(i, _)| i).collect()
            }
            _ => Vec::new(),
        }
    }
}

/// A single keystroke the driver injects via the recorder `inject_message`
/// channel. Rendered to the byte sequence a PTY expects by [`Keystroke::bytes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keystroke {
    /// Move the selection cursor down one option.
    Down,
    /// Move the selection cursor up one option.
    Up,
    /// Confirm / submit (Enter / carriage return).
    Enter,
    /// Toggle the current option (Space) — multi-select.
    Space,
    /// Type a literal string (free-form answers, y/n letters).
    Type(String),
}

impl Keystroke {
    /// The byte sequence a PTY expects for this keystroke.
    pub fn bytes(&self) -> Vec<u8> {
        match self {
            // ANSI cursor keys, matching what a real terminal sends.
            Keystroke::Down => b"\x1b[B".to_vec(),
            Keystroke::Up => b"\x1b[A".to_vec(),
            Keystroke::Enter => b"\r".to_vec(),
            Keystroke::Space => b" ".to_vec(),
            Keystroke::Type(text) => text.as_bytes().to_vec(),
        }
    }
}

/// Render a keystroke sequence to the single byte string the recorder's
/// `inject_message` channel injects into the agent PTY.
pub fn keystrokes_to_bytes(keystrokes: &[Keystroke]) -> Vec<u8> {
    let mut out = Vec::new();
    for k in keystrokes {
        out.extend(k.bytes());
    }
    out
}

/// Recognize a question on `screen` for `agent`, if present.
///
/// Returns `None` when no question layout for that agent is detected on the
/// settled screen (so detection is never faked — a screen without the agent's
/// question UI yields no match).
pub fn recognize(agent: QuestionAgent, screen: &Screen) -> Option<RecognizedQuestion> {
    let lines = screen_lines(screen);
    match agent {
        QuestionAgent::Codex => {
            // Reassemble terminal soft wraps before parsing, retaining physical
            // rows for cursor driving. Explicit description rows are handled
            // by the Codex block parser below.
            let mut logical: Vec<String> = Vec::new();
            let mut rows = Vec::new();
            for (row, line) in screen.rows(0, screen.size().1).enumerate() {
                if row > 0 && screen.row_wrapped((row - 1) as u16) {
                    logical.last_mut()?.push_str(&line);
                } else {
                    rows.push(row);
                    logical.push(line);
                }
            }
            let logical =
                logical.iter().map(|line| strip_border(line.trim_end())).collect::<Vec<_>>();
            let mut question = recognize_codex(&logical)?;
            if let RecognizedKind::Choice { options, .. } = &mut question.kind {
                for option in options {
                    option.row = rows[option.row];
                }
            }
            Some(question)
        }
        QuestionAgent::Claude => recognize_claude(&lines),
        QuestionAgent::Gemini => recognize_gemini(&lines),
        // Qwen Code is a fork of Gemini CLI, but its genuine question tool is
        // `ask_user_question`, which renders a BOXED, NUMBERED variant of Claude's
        // `AskUserQuestion` picker (verified from a real qwen-code 0.14.5 capture:
        // a `╭─╮` box wrapping `❯ N. Label` rows with per-option description
        // sub-lines and an auto-added "Type something…" Other, titled
        // "AskUserQuestion") — NOT Gemini's `●`/`○` radio. Its box border + number
        // prefixes defeat the plain Claude recognizer, so it has its own.
        QuestionAgent::Qwen => recognize_qwen(&lines),
        // Copilot/Cursor/Amp have NO structured multi-option question tool; their
        // genuine native consent surface is an on-screen approval / free-form
        // prompt (a tool-approval gate). We recognize that with a GENERIC prompt
        // heuristic — an honest FALLBACK (see specs/AHR-Event-Fusion.md:
        // used when the proxy's upfront signal is unavailable), NOT a
        // per-agent-verified structured recognizer. It returns None on a
        // structured choice list, so these agents remain "no structured-choice
        // surface" (M13 verdict) while still being answerable at their y/n prompt.
        // Amp's genuine native consent surface is a BOXED "Approval Required"
        // dialog with a VERTICAL option list (`‣ Allow Once` / `Reject with
        // feedback` / `Allow All …`), captured first-hand from amp-cli
        // 0.0.1782120930-g64087b driven to its permission `ask` gate under a PTY
        // (see crates/amp-poc-backend). It is a real structured choice list, so
        // recognize it as a `Choice` (answerable by option label) rather than the
        // generic y/n fallback.
        QuestionAgent::Amp => {
            recognize_amp_approval(&lines).or_else(|| recognize_approval_prompt(agent, &lines))
        }
        QuestionAgent::Copilot => recognize_approval_prompt(agent, &lines),
        // Cursor (cursor-cli, ApprovalPromptOnly) has NO structured question tool;
        // its genuine native consent surface is the on-screen tool-execution
        // approval dialog its Ink TUI renders before running a gated shell command.
        // Captured FIRST-HAND from cursor-cli 2026.04.08-a41fba1 driven to its
        // `shouldBlockShellCommand` gate inside a real terminal (tmux) against the
        // cursor_proto mock over the connect-redirected loopback MITM: a boxed
        // dialog titled "Run this command?" with a "Not in allowlist: <cmd>" detail
        // line and a VERTICAL option list (`→ Run (once) (y)` / `Add Shell(…) to
        // allowlist? (tab)` / `Auto-run everything (shift+tab)` / `Skip (esc or
        // n)`). That is a real structured choice list, so recognize it as a
        // `Choice` (answerable by option label — allow-once = "Run (once)") rather
        // than the generic y/n fallback (which never matches this layout). Falls
        // back to the generic heuristic for any other cursor prompt.
        QuestionAgent::Cursor => {
            recognize_cursor_approval(&lines).or_else(|| recognize_approval_prompt(agent, &lines))
        }
        // OpenCode's genuine agent-initiated question tool (`question`) is dropped
        // in the tested build, but — like Copilot — its NATIVE TUI renders an
        // on-screen TOOL-EXECUTION approval prompt before running a gated tool
        // (permission `ask`). Captured first-hand from opencode 1.14.31 under a PTY:
        // a boxed "△ Permission required" dialog with a horizontal button row
        // "Allow once  Allow always  Reject" (default focus on "Allow once", Enter
        // confirms). We recognize that approval gate as a Confirmation so the M12
        // recorder pipe can answer it — an honest FALLBACK approval surface (RA-
        // OpenCode consent round-trip), NOT the structured `question` tool.
        QuestionAgent::OpenCode => recognize_approval_prompt(agent, &lines),
        // Goose has NO structured question tool bridged to a native-TUI list (its
        // elicitation is a schema form, not a scrapeable choice list). But under a
        // gating `GOOSE_MODE` (`approve`/`smart_approve`) goose-cli renders an
        // on-screen TOOL-CONFIRMATION prompt before running a gated tool — its
        // genuine native consent surface. We recognize that approval gate as a
        // Confirmation (like opencode/copilot), an honest FALLBACK approval surface
        // (RA-Goose consent round-trip), NOT the structured question tool. Returns
        // None when goose is not gating (no dialog), so goose stays "no
        // structured-choice surface" for questions.
        QuestionAgent::Goose => {
            recognize_goose_tool_confirmation(&lines).map(|prompt| RecognizedQuestion {
                agent,
                prompt,
                kind: RecognizedKind::Confirmation,
            })
        }
        QuestionAgent::Grok => recognize_grok(&lines),
        QuestionAgent::AntiGravity => recognize_approval_prompt(agent, &lines),
    }
}

/// The visible screen rows, in top-to-bottom order, with any surrounding
/// box-drawing gutter stripped so a bordered dialog (e.g. Claude Code's
/// `AskUserQuestion` panel) parses the same as an unbordered one. This is the
/// redraw/partial-repaint tolerance the model requires (spec §Robustness): the
/// content is recognized regardless of the chrome around it.
fn screen_lines(screen: &Screen) -> Vec<String> {
    let (_, cols) = screen.size();
    screen.rows(0, cols).map(|row| strip_border(row.trim_end())).collect()
}

/// Strip a leading/trailing vertical box-drawing border (`│`, `|`) plus the one
/// space of padding a TUI panel adds inside it, leaving the content column.
fn strip_border(line: &str) -> String {
    let mut s = line;
    // Leading border + optional single padding space.
    if let Some(rest) = s.strip_prefix('│').or_else(|| s.strip_prefix('|')) {
        s = rest.strip_prefix(' ').unwrap_or(rest);
    }
    // Trailing border + optional single padding space.
    let mut owned = s.to_string();
    if owned.ends_with('│') || owned.ends_with('|') {
        owned.pop();
        owned = owned.trim_end().to_string();
    }
    owned
}

/// Compute the keystrokes that answer a recognized question given the source
/// question spec's `expectedAnswer`.
///
/// The recognized cursor position is honored so the arrow presses are relative
/// to where the agent's UI currently is (no blind absolute sequence).
pub fn drive(recognized: &RecognizedQuestion, question: &QuestionSpec) -> Vec<Keystroke> {
    match (&recognized.kind, question.kind) {
        (RecognizedKind::Confirmation, QuestionKind::Confirmation) => {
            let yes = question.expected_answer.confirm.unwrap_or(false);
            // Goose's tool-confirmation is a cliclack `select` (a vertical option
            // list navigated with arrows + Enter), NOT a `(y/n)` text prompt — it
            // does not accept a typed "y"/"n". Its options render in the order
            // "Allow" (first, the default focus) / "Deny" / "Cancel" / "Always
            // Allow" (captured first-hand from the goose 1.28.0 binary). So an
            // affirmative answer is a bare Enter on the default-focused "Allow"; a
            // negative answer moves Down once to "Deny" then Enter.
            if recognized.agent == QuestionAgent::Goose {
                return if yes {
                    vec![Keystroke::Enter]
                } else {
                    vec![Keystroke::Down, Keystroke::Enter]
                };
            }
            vec![
                Keystroke::Type(if yes { "y".into() } else { "n".into() }),
                Keystroke::Enter,
            ]
        }
        (RecognizedKind::FreeForm, QuestionKind::FreeForm) => {
            let text = question.expected_answer.text.clone().unwrap_or_default();
            vec![Keystroke::Type(text), Keystroke::Enter]
        }
        (
            RecognizedKind::Choice {
                options,
                multi_select,
            },
            _,
        ) => {
            // Cursor's shell-approval dialog is answered by the SINGLE-KEY shortcut
            // shown inline on each row (`Run (once)` → `y`, `Skip` → `n`), NOT by
            // arrow+Enter: its Ink prompt consumes the shortcut key directly and
            // does NOT treat Enter on the focused row as a selection (verified
            // first-hand — an injected Enter leaves the dialog open, so cursor never
            // execs the gated command). Map the target option to its shortcut key.
            if !multi_select && recognized.agent == QuestionAgent::Cursor {
                if let Some(keys) = cursor_approval_keystrokes(options, question) {
                    return keys;
                }
            }
            drive_choice(options, *multi_select, question)
        }
        // A confirmation asked as a choice list (allow/reject), or a free-form
        // asked via a choice screen — resolve against the recognized options.
        (RecognizedKind::FreeForm, QuestionKind::Confirmation) => {
            let yes = question.expected_answer.confirm.unwrap_or(false);
            vec![
                Keystroke::Type(if yes { "y".into() } else { "n".into() }),
                Keystroke::Enter,
            ]
        }
        _ => Vec::new(),
    }
}

/// Cursor's shell-approval dialog accepts single-key shortcuts (shown inline as
/// `Run (once) (y)`, `Skip (esc or n)`, etc.). Map the recognized target option
/// to its shortcut keystroke. Returns `None` when the target isn't one of the
/// shortcut-answerable options (allowlist / auto-run use `tab`/`shift+tab`, which
/// this test path doesn't drive), so the caller falls back to arrow+Enter.
fn cursor_approval_keystrokes(
    options: &[RecognizedOption],
    question: &QuestionSpec,
) -> Option<Vec<Keystroke>> {
    let target = target_labels(question).into_iter().next()?;
    // Only answer when the target is genuinely one of the recognized on-screen
    // options (never fabricate a keystroke for an option cursor isn't offering).
    if !options.iter().any(|o| labels_match(&o.label, &target)) {
        return None;
    }
    let key = match target.trim() {
        label if label.starts_with("Run (once)") => "y",
        label if label.starts_with("Skip") => "n",
        _ => return None,
    };
    Some(vec![Keystroke::Type(key.into())])
}

/// Compute the arrow/enter (and space, for multi-select) keystrokes to select
/// the expected option(s) from a recognized choice list.
fn drive_choice(
    options: &[RecognizedOption],
    multi_select: bool,
    question: &QuestionSpec,
) -> Vec<Keystroke> {
    let targets = target_labels(question);
    let cursor = options.iter().position(|o| o.focused).unwrap_or(0);

    let mut keystrokes = Vec::new();

    if multi_select {
        // Visit each target in screen order, toggling with Space, then submit.
        let mut positions: Vec<usize> =
            targets.iter().filter_map(|label| option_position(options, label)).collect();
        positions.sort_unstable();
        let mut current = cursor;
        for pos in positions {
            keystrokes.extend(move_cursor(current, pos));
            keystrokes.push(Keystroke::Space);
            current = pos;
        }
        keystrokes.push(Keystroke::Enter);
    } else {
        // Single-select: move to the (single) target and Enter.
        if let Some(label) = targets.first() {
            if let Some(pos) = option_position(options, label) {
                keystrokes.extend(move_cursor(cursor, pos));
            }
        }
        keystrokes.push(Keystroke::Enter);
    }

    keystrokes
}

/// The expected option labels for a choice question, mapping ids → labels.
fn target_labels(question: &QuestionSpec) -> Vec<String> {
    let answer: &ExpectedAnswer = &question.expected_answer;
    if let Some(labels) = &answer.option_labels {
        return labels.clone();
    }
    if let Some(ids) = &answer.option_ids {
        if let Some(options) = &question.options {
            return ids
                .iter()
                .filter_map(|id| {
                    options
                        .iter()
                        .find(|o| o.id.as_deref() == Some(id.as_str()))
                        .map(|o| o.label.clone())
                })
                .collect();
        }
    }
    Vec::new()
}

/// The screen position of the option whose recognized label matches `label`,
/// tolerating the `(Recommended)` suffix the translation may append.
fn option_position(options: &[RecognizedOption], label: &str) -> Option<usize> {
    options.iter().position(|o| labels_match(&o.label, label))
}

/// Whether a recognized on-screen label matches a target label, ignoring a
/// trailing `(Recommended)` marker and surrounding whitespace.
fn labels_match(on_screen: &str, target: &str) -> bool {
    let strip = |s: &str| s.trim().trim_end_matches("(Recommended)").trim().to_string();
    strip(on_screen) == strip(target)
}

/// The up/down arrow presses to move the selection cursor from `from` to `to`.
fn move_cursor(from: usize, to: usize) -> Vec<Keystroke> {
    let mut out = Vec::new();
    if to > from {
        for _ in 0..(to - from) {
            out.push(Keystroke::Down);
        }
    } else {
        for _ in 0..(from - to) {
            out.push(Keystroke::Up);
        }
    }
    out
}

/// A driver bound to an agent, used to re-read the screen after injecting a
/// keystroke batch and confirm the input landed (spec: no blind sequences).
pub struct QuestionDriver {
    agent: QuestionAgent,
}

impl QuestionDriver {
    /// Create a driver for `agent`.
    pub fn new(agent: QuestionAgent) -> Self {
        Self { agent }
    }

    /// Detect the question on the settled screen.
    pub fn detect(&self, screen: &Screen) -> Option<RecognizedQuestion> {
        recognize(self.agent, screen)
    }

    /// Compute the keystrokes to answer the detected question.
    pub fn keystrokes(
        &self,
        recognized: &RecognizedQuestion,
        question: &QuestionSpec,
    ) -> Vec<Keystroke> {
        drive(recognized, question)
    }

    /// Confirm, from the updated screen after one keystroke, that the focus
    /// cursor advanced to `expected_index` (choice lists). This is the re-read
    /// step the driver runs between injections instead of firing blind.
    pub fn confirm_landed(&self, screen: &Screen, expected_index: usize) -> bool {
        match self.detect(screen) {
            Some(q) => q.focused_index() == Some(expected_index),
            None => false,
        }
    }
}

// ------------------------------------------------------------------------
// Per-agent recognizers.
//
// Each recognizer describes one agent's on-screen question layout. They match
// on the *settled* screen and tolerate leading/trailing blank rows and redraws.
// ------------------------------------------------------------------------

/// Codex `request_user_input`: a prompt line followed by numbered options; the
/// selected option is prefixed with `›` (U+203A), unselected with two spaces.
/// (Faithful to `codex-rs/tui/src/selection_list.rs::selection_option_row`.)
fn recognize_codex(lines: &[String]) -> Option<RecognizedQuestion> {
    // Work upwards from the bottom pane: transcript text may itself quote an
    // older focused menu. Only the candidate block must contain one focus row.
    lines.iter().enumerate().rev().find_map(|(row, line)| {
        let trimmed = line.trim_start();
        if trimmed.starts_with('›') && parse_codex_option(trimmed).is_some() {
            recognize_codex_block(lines, row)
        } else {
            None
        }
    })
}

// Use one grammar for block boundaries and validation: a decimal/version is
// ordinary text, not an option that later invalidates the whole menu.
fn parse_codex_option(line: &str) -> Option<(usize, bool, String)> {
    let (focused, rest) = strip_cursor(line, '›');
    let (number, label) = rest.trim_start().split_once(". ")?;
    if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) || label.trim().is_empty() {
        return None;
    }
    Some((number.parse().ok()?, focused, label.trim().to_string()))
}

fn recognize_codex_block(lines: &[String], focus: usize) -> Option<RecognizedQuestion> {
    let is_option = |line: &String| parse_codex_option(line.trim_start()).is_some();
    let is_continuation = |line: &String| {
        line.starts_with("    ")
            && !line.trim().is_empty()
            && !is_chrome(line)
            && !is_horizontal_rule(line)
            && !is_option(line)
    };
    let start = lines[..focus]
        .iter()
        .rposition(|line| !is_option(line) && !is_continuation(line))
        .map_or(0, |row| row + 1);
    let end = lines
        .iter()
        .enumerate()
        .skip(focus + 1)
        .find_map(|(row, line)| (!is_option(line) && !is_continuation(line)).then_some(row))
        .unwrap_or(lines.len());
    let mut options: Vec<RecognizedOption> = Vec::new();
    let mut previous = None;
    for (offset, line) in lines[start..end].iter().enumerate() {
        let trimmed = line.trim_start();
        if is_continuation(line) {
            let option = options.last_mut()?;
            option.label.push(' ');
            option.label.push_str(trimmed);
            continue;
        }
        let (number, focused, label) = parse_codex_option(trimmed)?;
        // A scrolled window may start after 1, but visible rows must remain
        // consecutive. Parenthesized diagnostics are never Codex options.
        if number == 0 || previous.is_some_and(|prev| number != prev + 1) {
            return None;
        }
        previous = Some(number);
        options.push(RecognizedOption {
            row: start + offset,
            label,
            focused,
            selected: focused,
        });
    }
    if options.len() < 2 || options.iter().filter(|option| option.focused).count() != 1 {
        return None;
    }
    let prompt = nearest_question_prompt(&lines[..start]);
    Some(RecognizedQuestion {
        agent: QuestionAgent::Codex,
        prompt: prompt.unwrap_or_default(),
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
    })
}

/// Claude Code `AskUserQuestion`: a header chip + prompt, an arrow-cursor option
/// list (`❯` on the selected option), and a `multiSelect` hint line. Free-form
/// via the auto-"Other" row. Faithful to the documented on-screen format.
fn recognize_claude(lines: &[String]) -> Option<RecognizedQuestion> {
    let multi_select =
        lines.iter().any(|l| l.contains("Space to select") || l.contains("multiple"));

    // Claude 2.1.220 leaves the submitted composer (`❯ <user prompt>`) above its
    // numbered AskUserQuestion picker. Evaluate every cursor row from the bottom
    // up instead of accepting the first `❯`; a composer candidate fails the
    // genuine-question invariants and scanning continues to the active picker.
    let cursor_rows = lines
        .iter()
        .enumerate()
        .filter_map(|(row, line)| line.trim_start().starts_with('❯').then_some(row))
        .collect::<Vec<_>>();

    for cursor_row in cursor_rows.into_iter().rev() {
        // Current Claude renders `❯ 1. Label` plus indented description rows.
        // Parse only numbered rows so descriptions do not become phantom
        // options and corrupt the arrow-count used by the answer driver.
        if parse_numbered_option(lines[cursor_row].trim_start(), '❯').is_some() {
            let start = lines[..cursor_row]
                .iter()
                .rposition(|line| {
                    let trimmed = line.trim();
                    is_chrome(trimmed) || is_horizontal_rule(trimmed)
                })
                .map_or(0, |row| row + 1);
            let end = lines
                .iter()
                .enumerate()
                .skip(cursor_row + 1)
                .find_map(|(row, line)| {
                    let trimmed = line.trim();
                    (is_chrome(trimmed) || is_horizontal_rule(trimmed)).then_some(row)
                })
                .unwrap_or(lines.len());
            let options = lines[start..end]
                .iter()
                .enumerate()
                .filter_map(|(offset, line)| {
                    parse_numbered_option(line.trim_start(), '❯').map(|(focused, label)| {
                        RecognizedOption {
                            row: start + offset,
                            label,
                            focused,
                            selected: focused,
                        }
                    })
                })
                .collect::<Vec<_>>();
            let first_option_row = options.first().map(|option| option.row);
            let prompt =
                first_option_row.and_then(|row| nearest_question_prompt(&lines[start..row]));
            if options.len() < 2 || !options.iter().any(|option| option.focused) {
                continue;
            }
            let Some(prompt) = prompt else {
                continue;
            };
            return Some(RecognizedQuestion {
                agent: QuestionAgent::Claude,
                prompt,
                kind: RecognizedKind::Choice {
                    options,
                    multi_select,
                },
            });
        }

        // Older Claude layouts use an unnumbered contiguous run of indented /
        // cursor-marked option rows. Extend around this candidate while
        // tolerating surrounding chrome and blank rows.
        let is_option_row = |l: &str| {
            let stripped = l.trim_start();
            stripped.starts_with('❯')
                || (l.starts_with("  ")
                    && !stripped.is_empty()
                    && !stripped.ends_with('?')
                    && !is_chrome(stripped))
        };

        let mut start = cursor_row;
        while start > 0 && is_option_row(&lines[start - 1]) {
            start -= 1;
        }
        let mut end = cursor_row;
        while end + 1 < lines.len() && is_option_row(&lines[end + 1]) {
            end += 1;
        }

        let mut options = Vec::new();
        for (row, line) in lines.iter().enumerate().take(end + 1).skip(start) {
            let (focused, rest) = strip_cursor(line.trim_start(), '❯');
            let label = rest.trim().to_string();
            if label.is_empty() {
                continue;
            }
            options.push(RecognizedOption {
                row,
                label,
                focused,
                selected: focused,
            });
        }
        // A genuine Claude `AskUserQuestion` always presents at least two
        // options (the scripted choices plus the client's auto-added "Other").
        // This rejects a composer as a one-option question.
        if options.len() < 2 {
            continue;
        }

        let prompt = nearest_question_prompt(&lines[..start]).unwrap_or_default();

        return Some(RecognizedQuestion {
            agent: QuestionAgent::Claude,
            prompt,
            kind: RecognizedKind::Choice {
                options,
                multi_select,
            },
        });
    }

    None
}

/// Gemini CLI `ask_user`: a prompt line and a `●`/`○` (selected/unselected)
/// radio option list, or a `[x]`/`[ ]` checkbox list for multi-select.
fn recognize_gemini(lines: &[String]) -> Option<RecognizedQuestion> {
    let mut options = Vec::new();
    let mut prompt = None;
    let mut multi_select = false;
    for (row, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some((focused, checked, label)) = parse_checkbox_option(trimmed) {
            multi_select = true;
            options.push(RecognizedOption {
                row,
                label,
                focused,
                selected: checked,
            });
        } else if let Some((selected, label)) = parse_radio_option(trimmed) {
            options.push(RecognizedOption {
                row,
                label,
                focused: selected,
                selected,
            });
        } else if trimmed.ends_with('?') && prompt.is_none() {
            prompt = Some(trimmed.to_string());
        }
    }
    if options.is_empty() {
        return None;
    }
    Some(RecognizedQuestion {
        agent: QuestionAgent::Gemini,
        prompt: prompt.unwrap_or_default(),
        kind: RecognizedKind::Choice {
            options,
            multi_select,
        },
    })
}

/// Qwen Code `ask_user_question`: the Claude `AskUserQuestion` picker rendered
/// inside a `╭─╮` box, with NUMBERED options (`❯ 1. Label`) and per-option
/// description sub-lines (verified against real qwen-code 0.14.5). We strip the
/// box border from each row, parse `❯`-cursor numbered options, and take the
/// last `?`-terminated line as the prompt. Description sub-lines (indented text
/// with no `N.` prefix) and the box chrome are ignored. Requires ≥2 options (the
/// scripted choices plus the auto-added "Type something…" Other) so the composer
/// and other single-line surfaces never false-match.
fn recognize_qwen(lines: &[String]) -> Option<RecognizedQuestion> {
    // Strip the surrounding box border (`│ … │`) so the inner content is exposed.
    let unboxed: Vec<String> =
        lines.iter().map(|l| l.trim().trim_matches('│').trim().to_string()).collect();

    let multi_select =
        unboxed.iter().any(|l| l.contains("Space to select") || l.contains("multiple"));

    let mut options = Vec::new();
    let mut prompt = None;
    for (row, line) in unboxed.iter().enumerate() {
        if let Some((focused, label)) = parse_numbered_option(line, '\u{276f}') {
            options.push(RecognizedOption {
                row,
                label,
                focused,
                selected: focused,
            });
        } else if line.ends_with('?') && !is_chrome(line) {
            prompt = Some(line.clone());
        }
    }
    if options.len() < 2 {
        return None;
    }
    Some(RecognizedQuestion {
        agent: QuestionAgent::Qwen,
        prompt: prompt.unwrap_or_default(),
        kind: RecognizedKind::Choice {
            options,
            multi_select,
        },
    })
}

/// Grok Build TUI `ask_user_question`: captured FIRST-HAND from grok 0.2.82
/// driven to its `ask_user_question` gate under a PTY (mock LLM scripted the
/// question). Grok DOES render an on-screen structured picker (contrary to the
/// earlier `NoNativeTuiSurface` verdict, which was unverified). The layout, in a
/// `┃`-gutter (U+2503 heavy vertical) side-bar box, is:
///
/// ```text
/// ┃  Which authentication method should I implement?
/// ┃
/// ┃  1 (○) JWT (Recommended)
/// ┃  2 (○) Sessions
/// ┃  z (○) Type your answer here
/// ┃  ↑/↓ navigate · y copy                         Enter:submit
/// ```
///
/// Each option is `<key> (<radio>) <label>`, where `<key>` is a single
/// navigation key (a digit for the scripted choices, `z` for the auto-added
/// free-form "Type your answer here"), `<radio>` is `○` (unselected) / `●`
/// (selected), and `<label>` is the visible option text (a "(Recommended)"
/// suffix stays part of the label). Focus is shown by BOLD SGR on the label
/// rather than a glyph change, and grok's default cursor is on the FIRST option;
/// the `↑/↓ navigate … Enter:submit` footer confirms arrow-key driving works, so
/// the generic arrow+Enter driver answers it. The prompt is the `?`-terminated
/// line at the top of the box.
///
/// We require ≥2 options (the scripted choices plus the free-form row) so the
/// composer / single-line surfaces never false-match. This is a genuine
/// structured choice list — recognized as a `Choice`, mirroring qwen/gemini.
fn recognize_grok(lines: &[String]) -> Option<RecognizedQuestion> {
    // Strip grok's `┃` (U+2503) side-bar gutter plus surrounding whitespace so the
    // inner content column is exposed (grok's gutter is a heavy vertical the
    // shared `strip_border` does not handle; it also renders as a separate column
    // with padding rather than an inline `│ … │` box border).
    let unboxed: Vec<String> = lines
        .iter()
        .map(|l| l.trim().trim_start_matches('\u{2503}').trim().to_string())
        .collect();

    let mut options = Vec::new();
    let mut prompt = None;
    for (row, line) in unboxed.iter().enumerate() {
        if let Some(label) = parse_grok_option(line) {
            let focused = options.is_empty();
            options.push(RecognizedOption {
                row,
                label,
                focused,
                selected: false,
            });
        } else if line.ends_with('?') && !is_chrome(line) {
            // The prompt renders both as an "Ask …" status line and inside the
            // picker box; keep the LAST `?`-line above the options as the prompt.
            prompt = Some(line.clone());
        }
    }

    if options.len() < 2 {
        return None;
    }

    Some(RecognizedQuestion {
        agent: QuestionAgent::Grok,
        prompt: prompt.unwrap_or_default(),
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
    })
}

/// Parse a grok picker option row `<key> (<radio>) <label>`, e.g.
/// `1 (○) JWT (Recommended)` or `z (○) Type your answer here`. Returns the label
/// (with the leading key + radio marker stripped). The radio glyph is `○`
/// (unselected) or `●` (selected); the key is a single alphanumeric navigation
/// character followed by a space and a parenthesised radio.
fn parse_grok_option(line: &str) -> Option<String> {
    let mut chars = line.char_indices();
    let (_, key) = chars.next()?;
    if !key.is_alphanumeric() {
        return None;
    }
    let rest = line[key.len_utf8()..].trim_start();
    // `(○)` or `(●)` immediately follows the key.
    let rest = rest.strip_prefix("(\u{25cb})").or_else(|| rest.strip_prefix("(\u{25cf})"))?;
    // Grok paints a scrollbar block (`█` U+2588, and the light shades `░▒▓`) in the
    // last column of the picker box; strip any trailing scrollbar glyphs +
    // whitespace so the label matches the scenario option label exactly.
    let label = rest
        .trim()
        .trim_end_matches(['\u{2588}', '\u{2591}', '\u{2592}', '\u{2593}', ' '])
        .trim()
        .to_string();
    if label.is_empty() {
        return None;
    }
    Some(label)
}

/// Generic on-screen approval / free-form prompt heuristic for the
/// tool-approval-gate agents (Copilot / Cursor / Amp), which have no structured
/// multi-option question tool. A confirmation prompt carries a `(Y)es/(N)o`
/// (or `[y/n]`) marker; a free-form input line ends with a bare `:`. This is a
/// deliberately conservative FALLBACK heuristic — a per-agent real golden
/// capture is tracked/pending — so it never claims a structured choice list
/// (returns `None` for those), and it is only consulted when the proxy's upfront
/// question signal (AHR-Event-Fusion) is unavailable.
fn recognize_approval_prompt(agent: QuestionAgent, lines: &[String]) -> Option<RecognizedQuestion> {
    // First, try Copilot's genuine tool-approval layout (captured first-hand from
    // github-copilot-cli 1.0.40 under a PTY): a boxed dialog whose title asks to
    // allow/run a tool and whose options are a NUMBERED list with a focus cursor,
    // e.g.
    //   ❯ 1. Yes
    //     2. Yes, and approve <tool> for the rest of the running session
    //     3. No, and tell Copilot what to do differently (Esc)
    // (the folder-trust variant uses the same numbered "1. Yes / 3. No (Esc)"
    // shape). The generic last-line y/N heuristic below never matches this, so
    // recognize the numbered-Yes approval explicitly. Only Copilot uses this shape.
    if agent == QuestionAgent::Copilot {
        if let Some(prompt) = recognize_copilot_numbered_approval(lines) {
            return Some(RecognizedQuestion {
                agent,
                prompt,
                kind: RecognizedKind::Confirmation,
            });
        }
    }

    // OpenCode's genuine tool-approval layout (captured first-hand from opencode
    // 1.14.31 under a PTY): a boxed dialog titled "△ Permission required" with a
    // section label (e.g. "# Shell command") and a HORIZONTAL button row
    //   Allow once   Allow always   Reject      ⇆ select  enter confirm
    // (default focus on "Allow once", Enter confirms). This is not a numbered list
    // and carries no y/N marker, so the generic heuristics below never match it;
    // recognize the "Permission required" + "Allow …/Reject" button row explicitly.
    if agent == QuestionAgent::OpenCode {
        if let Some(prompt) = recognize_opencode_permission_prompt(lines) {
            return Some(RecognizedQuestion {
                agent,
                prompt,
                kind: RecognizedKind::Confirmation,
            });
        }
    }

    // Generic fallback: the prompt is the last non-empty line (these agents print
    // inline at cursor). A confirmation prompt carries a `(Y)es/(N)o` (or `[y/n]`)
    // marker; a free-form input line ends with a bare `:`.
    let line = lines.iter().rev().find(|l| !l.trim().is_empty())?;
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains("(Y)es/(N)o") || lower.contains("[y/n]") || lower.contains("(y/n)") {
        Some(RecognizedQuestion {
            agent,
            prompt: trimmed.to_string(),
            kind: RecognizedKind::Confirmation,
        })
    } else if trimmed.ends_with(':') {
        Some(RecognizedQuestion {
            agent,
            prompt: trimmed.to_string(),
            kind: RecognizedKind::FreeForm,
        })
    } else {
        None
    }
}

/// Recognize GitHub Copilot CLI's numbered tool-approval dialog.
///
/// Copilot renders approvals as a numbered option list where the FIRST (focused)
/// option is an affirmative "Yes"/"Allow" and a later option is a "No" (often
/// tagged `(Esc)`). We accept the layout when we find a numbered `1.`/`❯ 1.`
/// affirmative option AND (a numbered "No"/"don't" option OR an approval-intent
/// prompt line above the options). Returns the prompt line (the dialog title /
/// the pending action) so the caller can carry it as evidence.
fn recognize_copilot_numbered_approval(lines: &[String]) -> Option<String> {
    let numbered = |line: &str| -> Option<(u32, String)> {
        let t = line.trim_start_matches('❯').trim();
        let mut chars = t.char_indices();
        let (_, first) = chars.next()?;
        if !first.is_ascii_digit() {
            return None;
        }
        let mut idx = 1;
        for (i, c) in t.char_indices().skip(1) {
            if c.is_ascii_digit() {
                idx = i + 1;
            } else {
                break;
            }
        }
        let n: u32 = t[..idx].parse().ok()?;
        let rest = t[idx..].strip_prefix('.').or_else(|| t[idx..].strip_prefix(')'))?;
        let label = rest.trim().to_string();
        if label.is_empty() {
            return None;
        }
        Some((n, label))
    };

    let mut has_affirmative = false;
    let mut has_negative = false;
    let mut first_option_line: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        if let Some((_, label)) = numbered(line) {
            let ll = label.to_ascii_lowercase();
            if ll.starts_with("yes") || ll.starts_with("allow") || ll.starts_with("approve") {
                has_affirmative = true;
                first_option_line.get_or_insert(i);
            }
            if ll.starts_with("no") || ll.contains("don't") || ll.contains("do not") {
                has_negative = true;
            }
        }
    }
    if !has_affirmative {
        return None;
    }

    // Find the prompt among the lines ABOVE the first option (the dialog title /
    // pending action). PREFER a line carrying approval-intent ("Allow …?", "run",
    // "permission", "trust") — the boxed title — over an incidental line such as
    // the raw command being run (which also sits directly above the option list).
    // Fall back to the nearest non-chrome line, then to a generic approval label if
    // a negative option confirms it is a yes/no approval (not a mid-list selection).
    if let Some(opt_idx) = first_option_line {
        let candidates: Vec<String> = lines[..opt_idx]
            .iter()
            .rev()
            .filter_map(|line| {
                let t = line.trim();
                if t.is_empty() || is_chrome(t) || numbered(t).is_some() {
                    return None;
                }
                if t.chars().all(|c| "╭╮╰╯│─ ".contains(c)) {
                    return None;
                }
                let cleaned = t.trim_matches(|c| "│╭╮╰╯─ ".contains(c)).trim();
                if cleaned.is_empty() {
                    return None;
                }
                Some(cleaned.to_string())
            })
            .collect();
        // First choice: a line expressing approval intent (the dialog title).
        if let Some(intent) = candidates.iter().find(|c| {
            let l = c.to_ascii_lowercase();
            l.contains("allow")
                || l.contains("permission")
                || l.contains("run ")
                || l.contains("trust")
                || l.ends_with('?')
        }) {
            return Some(intent.clone());
        }
        // Fall back to the nearest such line.
        if let Some(first) = candidates.into_iter().next() {
            return Some(first);
        }
    }
    if has_negative {
        return Some("Copilot tool-approval prompt".to_string());
    }
    None
}

/// Recognize OpenCode's tool-execution permission dialog.
///
/// Captured first-hand from opencode 1.14.31 driven under a PTY pointed at a mock
/// OpenAI-compatible provider (the model called `bash`, which the config gated via
/// `permission: { bash: "ask" }`). OpenCode renders the approval as a boxed dialog
/// with a title line "△ Permission required", a section label naming the pending
/// action (e.g. "# Shell command"), and a HORIZONTAL button row of choices:
///   Allow once   Allow always   Reject                 ⇆ select  enter confirm
/// The default focus is on "Allow once" and a bare Enter confirms it (verified by
/// answering the live dialog: the SAME opencode continued to run the gated bash).
///
/// Unlike Copilot's numbered list this carries no `N.` prefixes and no y/N marker,
/// so it is recognized by the "Permission required" title together with an
/// affirmative "Allow …" button and a "Reject"/"Deny" button on the same screen.
/// Returns the pending-action label (the section title, else a generic label) so
/// the caller can carry it as evidence. The recognizer is width-agnostic: the
/// button row and title can wrap or be truncated by the emulated geometry, so we
/// scan for the marker substrings across the whole screen (not a single line).
fn recognize_opencode_permission_prompt(lines: &[String]) -> Option<String> {
    let joined = lines.join("\n");
    let lower = joined.to_ascii_lowercase();

    // The dialog title. OpenCode uses "Permission required" (with a "△" glyph).
    let has_title = lower.contains("permission required")
        || lower.contains("permission requested")
        || lower.contains("requires permission");
    // The affirmative button ("Allow once" / "Allow always" / "Allow").
    let has_allow = lower.contains("allow once")
        || lower.contains("allow always")
        || lower.contains("allow all")
        || lower.contains("allow");
    // A negative button confirms this is an approval gate, not incidental text.
    let has_reject = lower.contains("reject") || lower.contains("deny");

    // Require the title AND the allow/reject button pair. The title alone is not
    // enough (it could appear in help text); the button pair alone is not enough
    // (avoid matching a settings screen). Together they are the approval gate.
    if !(has_title && has_allow && has_reject) {
        return None;
    }

    // Prefer the section label naming the pending action (e.g. "# Shell command",
    // "# Edit file"), which opencode prints between the title and the buttons.
    for line in lines {
        let cleaned = line.trim().trim_matches(|c| "│╭╮╰╯─┃┏┓┗┛━ ".contains(c)).trim();
        if let Some(rest) = cleaned.strip_prefix('#') {
            let label = rest.trim();
            if !label.is_empty() {
                return Some(label.to_string());
            }
        }
    }
    Some("Permission required".to_string())
}

/// Recognize goose-cli's interactive tool-confirmation (approval) dialog.
///
/// Under a gating `GOOSE_MODE` (`approve` / `smart_approve`), goose-cli renders a
/// cliclack `select` prompt before running a tool it does not auto-approve. The
/// on-screen strings (captured first-hand from the goose 1.28.0 binary —
/// goose-cli's tool-confirmation UI) are:
///   - the question line "Goose would like to call the above tool, do you allow?"
///     (or the shorter "Do you allow this tool call?"), and
///   - a vertical option list "Allow" / "Deny" / "Cancel" / "Always Allow"
///     (labels "Allow the tool call once" / "Deny the tool call" / "Cancel the AI
///     response and tool call" / "Always allow the tool call").
///
/// Unlike opencode's boxed "Permission required" or copilot's numbered list, this
/// is a cliclack select with an affirmative "Allow" and a negative "Deny". We
/// require the goose question line together with the Allow+Deny option pair so an
/// incidental "Allow" in help text never matches. Returns the question line (the
/// pending-approval prompt) as evidence. Width-agnostic: we scan for the marker
/// substrings across the whole screen, tolerating wrap/truncation.
fn recognize_goose_tool_confirmation(lines: &[String]) -> Option<String> {
    let joined = lines.join("\n");
    let lower = joined.to_ascii_lowercase();

    // Goose's tool-confirmation question line (either phrasing).
    let has_question = lower.contains("would like to call the above tool")
        || lower.contains("do you allow this tool call");
    // The affirmative option ("Allow" / "Allow the tool call once").
    let has_allow = lower.contains("allow");
    // A negative option confirms this is an approval gate, not incidental text.
    let has_deny = lower.contains("deny");

    if !(has_question && has_allow && has_deny) {
        return None;
    }

    // Prefer the explicit question line as the carried prompt.
    for line in lines {
        let cleaned = line.trim();
        let cl = cleaned.to_ascii_lowercase();
        if cl.contains("would like to call the above tool")
            || cl.contains("do you allow this tool call")
        {
            let stripped = cleaned.trim_matches(|c| "│╭╮╰╯─┃┏┓┗┛━◇◆●○◍◐> ".contains(c)).trim();
            if !stripped.is_empty() {
                return Some(stripped.to_string());
            }
        }
    }
    Some("Goose would like to call the above tool, do you allow?".to_string())
}

/// Recognize Amp's native "Approval Required" tool-permission dialog.
///
/// Captured first-hand from amp-cli 0.0.1782120930-g64087b driven to its
/// permission `ask` gate (crates/amp-poc-backend). Amp renders a `╭─ Approval
/// Required ─╮` box containing the tool + command, an optional "Matches …" rule
/// line, then a VERTICAL option list whose focused row is prefixed with the
/// triangular-bullet focus marker `‣` (U+2023):
///
/// ```text
/// ╭─ Approval Required ──────────────────────────────╮
/// │ Bash:                                            │
/// │   touch /tmp/amp-poc/marker                      │
/// │ Matches user permissions rule 0: ask Bash        │
/// │ ‣ Allow Once                                     │
/// │   Reject with feedback                           │
/// │   Allow All for This Session                     │
/// │   Allow All for Every Session                    │
/// ╰──────────────────────────────────────────────────╯
/// ```
///
/// We require the box title AND at least an "Allow …" option to avoid matching
/// incidental text, then return the options as a single-select `Choice` (focus
/// on the `‣` row) so the answer can select "Allow Once" by label.
fn recognize_amp_approval(lines: &[String]) -> Option<RecognizedQuestion> {
    // De-chrome each line: strip the box border glyphs / padding so the option
    // text and the `‣` focus marker are at the front.
    let cleaned: Vec<String> = lines
        .iter()
        .map(|l| l.trim().trim_matches(|c| "│╭╮╰╯─┃┏┓┗┛━".contains(c)).trim().to_string())
        .collect();

    let has_title = cleaned.iter().any(|l| l.eq_ignore_ascii_case("Approval Required"));
    if !has_title {
        return None;
    }

    // Amp's fixed option labels for a tool-approval gate. The focused row carries
    // the `‣` (U+2023) marker; unfocused rows are indented plain text.
    const KNOWN: [&str; 4] = [
        "Allow Once",
        "Reject with feedback",
        "Allow All for This Session",
        "Allow All for Every Session",
    ];
    let is_option = |label: &str| KNOWN.iter().any(|k| label.eq_ignore_ascii_case(k));

    let mut options = Vec::new();
    for (row, line) in cleaned.iter().enumerate() {
        let (focused, rest) = strip_cursor(line, '‣');
        let label = rest.trim().to_string();
        if is_option(&label) {
            options.push(RecognizedOption {
                row,
                label,
                focused,
                selected: focused,
            });
        }
    }
    // A genuine approval gate presents at least the affirmative + a reject option.
    if options.len() < 2 || !options.iter().any(|o| o.label.eq_ignore_ascii_case("Allow Once")) {
        return None;
    }

    Some(RecognizedQuestion {
        agent: QuestionAgent::Amp,
        prompt: "Approval Required".to_string(),
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
    })
}

/// Recognize Cursor CLI's native shell-command approval dialog.
///
/// Captured FIRST-HAND from cursor-cli 2026.04.08-a41fba1 driven to its
/// `permissionsService.shouldBlockShellCommand` gate inside a real terminal
/// (tmux) against the cursor_proto mock over the connect-redirected loopback
/// MITM. When cursor is launched WITHOUT `approvalMode: unrestricted` / a
/// `Shell(*)` allowlist and the scenario emits the shell tool with
/// `skip_approval: false`, cursor's Ink TUI renders a boxed dialog:
///
/// ```text
/// ┌──────────────────────────────────────────────────────────┐
/// │ Run this command?                                        │
/// │ Not in allowlist: printf '…' > 'm12_marker.txt'; …       │
/// │  → Run (once) (y)                                        │
/// │    Add Shell(printf '…') to allowlist? (tab)             │
/// │    Auto-run everything (shift+tab)                       │
/// │    Skip (esc or n)                                       │
/// └──────────────────────────────────────────────────────────┘
/// ```
///
/// We require the title line `Run this command?` AND the affirmative `Run (once)`
/// option AND the negative `Skip` option (so incidental text never matches), then
/// return the options as a single-select `Choice` (focus on the `→` row) so the
/// answer can select "Run (once)" (allow-once) by label. The focused first option
/// is also directly answerable by the `(y)` hotkey, but modelling it as a Choice
/// keeps it uniform with the other structured-approval agents (amp/grok).
fn recognize_cursor_approval(lines: &[String]) -> Option<RecognizedQuestion> {
    // De-chrome each line: strip the box border glyphs / padding so the option
    // text and the `→` focus marker are at the front.
    let cleaned: Vec<String> = lines
        .iter()
        .map(|l| l.trim().trim_matches(|c| "│╭╮╰╯─┃┏┓┗┛━┌┐└┘".contains(c)).trim().to_string())
        .collect();

    let has_title = cleaned.iter().any(|l| l.eq_ignore_ascii_case("Run this command?"));
    if !has_title {
        return None;
    }

    // Cursor's option label prefixes for a shell-approval gate. The focused row
    // carries the `→` (U+2192) marker; unfocused rows are indented plain text.
    // The affirmative/allow-always labels embed the (long) command, so match by
    // PREFIX rather than exact-equality.
    let classify = |label: &str| -> Option<&'static str> {
        let l = label.trim();
        if l.starts_with("Run (once)") {
            Some("Run (once)")
        } else if l.starts_with("Add Shell(") || l.contains("to allowlist?") {
            Some("Add to allowlist")
        } else if l.starts_with("Auto-run everything") {
            Some("Auto-run everything")
        } else if l.starts_with("Skip") {
            Some("Skip")
        } else {
            None
        }
    };

    let mut options: Vec<RecognizedOption> = Vec::new();
    for (row, line) in cleaned.iter().enumerate() {
        let (focused, rest) = strip_cursor(line, '→');
        if let Some(canonical) = classify(rest.trim()) {
            // The "Add Shell(<long cmd>) to allowlist?" label wraps across several
            // terminal rows, so its canonical form ("Add to allowlist") repeats on
            // each continuation line. Collapse consecutive rows that map to the same
            // canonical option so the option list mirrors the four logical choices
            // cursor actually offers (any focus on a continuation row is folded up).
            if let Some(last) = options.last_mut() {
                if last.label == canonical {
                    last.focused = last.focused || focused;
                    last.selected = last.selected || focused;
                    continue;
                }
            }
            options.push(RecognizedOption {
                row,
                label: canonical.to_string(),
                focused,
                selected: focused,
            });
        }
    }

    // A genuine approval gate presents at least the affirmative + a reject option.
    let has_run = options.iter().any(|o| o.label == "Run (once)");
    let has_skip = options.iter().any(|o| o.label == "Skip");
    if !has_run || !has_skip {
        return None;
    }

    Some(RecognizedQuestion {
        agent: QuestionAgent::Cursor,
        prompt: "Run this command?".to_string(),
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
    })
}

// ------------------------------------------------------------------------
// Line-parsing helpers shared by the recognizers.
// ------------------------------------------------------------------------

/// Parse a numbered option line of the form `<cursor> N. Label` or `  N. Label`,
/// where `cursor` is the agent's selection marker. Returns `(selected, label)`.
fn parse_numbered_option(line: &str, cursor: char) -> Option<(bool, String)> {
    let (selected, rest) = strip_cursor(line, cursor);
    let rest = rest.trim_start();
    // Require `N.` or `N)` at the start.
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if !first.is_ascii_digit() {
        return None;
    }
    // consume remaining digits
    let mut idx = 1;
    for (i, c) in rest.char_indices().skip(1) {
        if c.is_ascii_digit() {
            idx = i + 1;
        } else {
            break;
        }
    }
    let after = &rest[idx..];
    let after = after.strip_prefix('.').or_else(|| after.strip_prefix(')'))?;
    let label = after.trim().to_string();
    if label.is_empty() {
        return None;
    }
    Some((selected, label))
}

/// Parse a radio option `● Label` (selected) / `○ Label` (unselected).
fn parse_radio_option(line: &str) -> Option<(bool, String)> {
    if let Some(rest) = line.strip_prefix('●') {
        return Some((true, rest.trim().to_string())).filter(|(_, l)| !l.is_empty());
    }
    if let Some(rest) = line.strip_prefix('○') {
        return Some((false, rest.trim().to_string())).filter(|(_, l)| !l.is_empty());
    }
    None
}

/// Parse a checkbox option `[x] Label` (checked) / `[ ] Label` (unchecked),
/// optionally with a leading `❯` focus cursor. Returns `(focused, checked, label)`.
fn parse_checkbox_option(line: &str) -> Option<(bool, bool, String)> {
    let focused = line.starts_with('❯');
    let line = line.trim_start_matches('❯').trim_start();
    if let Some(rest) = line.strip_prefix("[x]").or_else(|| line.strip_prefix("[X]")) {
        let label = rest.trim().to_string();
        return if label.is_empty() {
            None
        } else {
            Some((focused, true, label))
        };
    }
    if let Some(rest) = line.strip_prefix("[ ]") {
        let label = rest.trim().to_string();
        return if label.is_empty() {
            None
        } else {
            Some((focused, false, label))
        };
    }
    None
}

/// Strip a leading selection cursor `<cursor>` (with optional following space),
/// returning `(was_present, remainder)`.
fn strip_cursor(line: &str, cursor: char) -> (bool, &str) {
    if let Some(rest) = line.strip_prefix(cursor) {
        (true, rest.strip_prefix(' ').unwrap_or(rest))
    } else {
        (false, line)
    }
}

/// Whether a line is UI chrome (hint/footer text) rather than a prompt/option.
fn is_chrome(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("↑")
        || l.contains("↓")
        || l.contains("enter to")
        || l.contains("esc to")
        || l.contains("space to select")
        || l.contains("to submit")
        || l.contains("use arrow")
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.chars().count() >= 4
        && trimmed.chars().all(|c| matches!(c, '-' | '─' | '━' | '═' | '┄' | '┅'))
}

fn nearest_question_prompt(lines: &[String]) -> Option<String> {
    lines
        .iter()
        .rev()
        .map(|line| line.trim())
        .find(|line| {
            !line.is_empty()
                && !is_chrome(line)
                && !is_horizontal_rule(line)
                && !line.starts_with('☐')
                && !line.starts_with('☑')
        })
        .map(str::to_string)
}
