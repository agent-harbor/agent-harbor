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
        PromptFrame::Bare => last_prompt_row(&rows, idle_prompt, false).is_some_and(|row| {
            bare_composer_end(&rows, row).is_some_and(|end| window_holds(&rows, end))
        }),
        PromptFrame::Ruled => last_prompt_row(&rows, idle_prompt, false).is_some_and(|row| {
            ruled_composer_end(&rows, row).is_some_and(|end| window_holds(&rows, end))
        }),
        PromptFrame::Boxed => last_prompt_row(&rows, idle_prompt, true).is_some_and(|row| {
            boxed_composer_end(&rows, row).is_some_and(|end| window_holds(&rows, end))
        }),
        PromptFrame::BarBlock => rows
            .iter()
            .rposition(|row| row.trim_start().starts_with("╹▀"))
            .is_some_and(|edge| {
                edge > 0
                    && rows[edge - 1].trim_start().starts_with(idle_prompt)
                    && window_holds(&rows, edge + 1)
            }),
    };
    if idle { Ui::IdlePrompt } else { Ui::Unknown }
}

/// How many non-blank rows may sit below the composer. The measured idle
/// screens have at most three (a status line and hints, or opencode's hint row
/// and working directory), and the stale echo of a submitted message
/// (`❯ say hi`) that a dialog leaves above itself has nine or more rows of dialog
/// below it (Claude Code's and codex's permission boxes,
/// `tests/fixtures/dialogs/`).
const MAX_ROWS_BELOW_PROMPT: usize = 4;

/// The tallest composer taken for one: a multi-line draft is a few rows, and the
/// agents cap what they draw. Anything taller between two edges is something
/// else (a dialog that happens to sit between rules).
const MAX_COMPOSER_ROWS: usize = 20;

/// Whether at most [`MAX_ROWS_BELOW_PROMPT`] non-blank rows follow `from`.
fn window_holds(rows: &[&str], from: usize) -> bool {
    rows.get(from..)
        .unwrap_or_default()
        .iter()
        .filter(|row| !row.trim().is_empty())
        .count()
        <= MAX_ROWS_BELOW_PROMPT
}

/// Where the composer that starts at the input row `row` ends (the first row
/// below it), when the prompt is bare. A composer between two rules (Claude
/// Code's) ends after the closing rule, however many rows its draft takes; with
/// no rule above it (codex draws none) it ends with the input row, and the rows
/// below, a multi-line draft's included, are counted against the window.
fn bare_composer_end(rows: &[&str], row: usize) -> Option<usize> {
    if row > 0 && is_rule(Some(rows[row - 1])) {
        ruled_composer_end(rows, row)
    } else {
        Some(row + 1)
    }
}

/// A composer between two full-width rules: a rule directly above the input
/// row, and the closing rule within [`MAX_COMPOSER_ROWS`] below it, with only
/// the draft's continuation rows between. The end is the row after the closing
/// rule. A draft taller than that, or a prompt with no closing rule (a dialog
/// under a stale echo), is not a composer.
fn ruled_composer_end(rows: &[&str], row: usize) -> Option<usize> {
    if !(row > 0 && is_rule(Some(rows[row - 1]))) {
        return None;
    }
    let limit = rows.len().min(row + 1 + MAX_COMPOSER_ROWS);
    (row + 1..limit)
        .find(|&below| is_rule(Some(rows[below])))
        .map(|closing| closing + 1)
}

/// A composer in a box: every row from the input row to the closing `╰` row
/// starts with the box's wall `│`. The end is the row after the `╰` row.
fn boxed_composer_end(rows: &[&str], row: usize) -> Option<usize> {
    let limit = rows.len().min(row + 1 + MAX_COMPOSER_ROWS);
    for (offset, below) in rows[row + 1..limit].iter().enumerate() {
        let text = below.trim_start();
        if text.starts_with('╰') {
            return Some(row + 1 + offset + 1);
        }
        if !text.starts_with('│') {
            return None;
        }
    }
    None
}

/// The index of the last row that is an input line: starts with the prompt
/// (inside a `│` box when `boxed`), at a word boundary (the model drops the
/// blank cells after an empty prompt, so `❯` alone is one), and is not a
/// numbered menu option that uses the glyph as its cursor (`❯ 1. Yes`).
/// `Some` only if that last candidate is itself an input line, since a later
/// pointer row (a picker) decides against an earlier composer. Whether it is the
/// composer, and not the stale echo a dialog leaves above itself, is the
/// caller's question: the composer's own edges and the rows below it.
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
    candidate(rows[index]).filter(|input| *input).map(|_| index)
}

/// Whether a row is a full-width horizontal rule (starts at the first column).
pub(crate) fn is_rule(row: Option<&str>) -> bool {
    row.is_some_and(|row| row.starts_with('─'))
}
