// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The PTY screen as a signal for the activity record's `ui` (Live-Upgrades.md
//! § Generic signals). The recorder reads the terminal model's visible text
//! and asks its question recognizer; this decides what the record shows.
//!
//! Each agent draws its input line differently (measured on the scenario mock,
//! `specs/evidence/live-upgrades-lu-m5/idle-prompts.md`), so a declaration names
//! the prompt text and the [`PromptFrame`] it sits in.

use crate::record::Ui;

/// How an agent frames its idle input line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptFrame {
    /// The prompt starts the row (`❯ ` Claude Code, `› ` Codex).
    Bare,
    /// The prompt starts a row between two full-width rules (`> ` agy). A
    /// menu's pointer row uses the same glyph but is not between rules.
    Ruled,
    /// The prompt is inside a box: `│ ❯ …│`, closed by a `╰…╯` row directly
    /// below (Grok). The history echoes its messages indented and unboxed.
    Boxed,
    /// The input is a block of `┃` rows whose last row sits on a `╹▀▀▀` edge
    /// (OpenCode); the prompt text is the bar, since the agent draws no glyph.
    BarBlock,
}

/// What the visible `screen` text shows.
///
/// - `question_on_screen`: the recorder's recognizer sees a question or
///   permission prompt. It is the agent waiting on an answer (OD-19 (a)).
/// - `idle_prompt` and `frame`: the declaration's input-line shape. An agent
///   whose prompt no test has measured has an empty pattern, so its screen is
///   [`Ui::Unknown`]: it can not be read, and an unreadable field blocks the
///   checkpoint (OD-19 (c)).
///
/// The last row that looks like the input line decides, because a submitted
/// message is echoed with the same glyph above it. Anything else is
/// [`Ui::Unknown`] and never [`Ui::IdlePrompt`]: a dialog that replaced the
/// prompt must not pass for the idle prompt.
pub fn classify_screen(
    screen: &str,
    idle_prompt: &str,
    frame: PromptFrame,
    question_on_screen: bool,
) -> Ui {
    if question_on_screen {
        return Ui::Question;
    }
    if idle_prompt.is_empty() {
        return Ui::Unknown;
    }
    let rows: Vec<&str> = screen.lines().collect();
    let idle = match frame {
        PromptFrame::Bare => last_prompt_row(&rows, idle_prompt, false).is_some(),
        PromptFrame::Ruled => last_prompt_row(&rows, idle_prompt, false).is_some_and(|row| {
            is_rule(row.checked_sub(1).map(|r| rows[r])) && is_rule(rows.get(row + 1).copied())
        }),
        PromptFrame::Boxed => last_prompt_row(&rows, idle_prompt, true).is_some_and(|row| {
            rows.get(row + 1).is_some_and(|below| below.trim_start().starts_with('╰'))
        }),
        PromptFrame::BarBlock => rows
            .iter()
            .rposition(|row| row.trim_start().starts_with("╹▀"))
            .is_some_and(|edge| edge > 0 && rows[edge - 1].trim_start().starts_with(idle_prompt)),
    };
    if idle { Ui::IdlePrompt } else { Ui::Unknown }
}

/// How many non-blank rows may sit below the input line. The measured idle
/// screens have two (a rule and a status line, or the footer), and the stale
/// echo of a submitted message (`❯ say hi`) that a dialog leaves above itself
/// has nine or more rows of dialog below it (Claude Code's and codex's
/// permission boxes, `tests/fixtures/dialogs/`). A multi-line draft pushes the
/// real prompt past this too, which reads as unknown: the safe side.
const MAX_ROWS_BELOW_PROMPT: usize = 4;

/// The index of the last row that is an input line: starts with the prompt
/// (inside a `│` box when `boxed`), at a word boundary (the model drops the
/// blank cells after an empty prompt, so `❯` alone is one), and is not a
/// numbered menu option that uses the glyph as its cursor (`❯ 1. Yes`).
/// `Some` only if that last candidate is itself an input line, since a later
/// pointer row (a picker) decides against an earlier composer, and only if it
/// is near the bottom of the screen ([`MAX_ROWS_BELOW_PROMPT`]): a dialog that
/// hides the composer leaves the old echo as the last matching row.
fn last_prompt_row(rows: &[&str], prompt: &str, boxed: bool) -> Option<usize> {
    let bare = prompt.trim_end();
    let candidate = |row: &str| -> Option<bool> {
        let row = if boxed {
            row.trim_start().strip_prefix('│')?.trim_start()
        } else {
            row
        };
        let rest = row.strip_prefix(bare)?;
        // Not the glyph inside a word.
        if rest.chars().next().is_some_and(|c| !c.is_whitespace() && !c.is_ascii_digit()) {
            return Some(false);
        }
        let rest = rest.trim_start();
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        Some(!(digits > 0 && (rest[digits..].starts_with('.') || rest[digits..].starts_with(')'))))
    };
    let index = rows.iter().rposition(|row| candidate(row).is_some())?;
    let below = rows[index + 1..].iter().filter(|row| !row.trim().is_empty()).count();
    candidate(rows[index])
        .filter(|input| *input && below <= MAX_ROWS_BELOW_PROMPT)
        .map(|_| index)
}

/// Whether a row is a full-width horizontal rule (starts at the first column).
fn is_rule(row: Option<&str>) -> bool {
    row.is_some_and(|row| row.starts_with('─'))
}
