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
    /// The prompt starts the row and nothing frames the composer (`› ` Codex).
    Bare,
    /// The prompt starts a row between two full-width rules (`❯ ` Claude Code,
    /// `> ` agy); a draft's continuation rows sit between them. A menu's
    /// pointer row uses the same glyph but is not between rules.
    Ruled,
    /// The prompt is inside a box: `│ ❯ …│`, closed by a `╰…╯` row directly
    /// below (Grok). The history echoes its messages indented and unboxed.
    Boxed,
    /// The input is a block of `┃` rows whose last row sits on a `╹▀▀▀` edge
    /// (OpenCode); the prompt text is the bar, since the agent draws no glyph.
    BarBlock,
    /// The composer is a block the agent draws in a background colour alone,
    /// with no glyph for its edges (Cursor CLI 2026.11.10-731fb78, measured in
    /// SAC-M8 on 2026-12-10): in the screen's text the input row is the prompt
    /// after the row's indentation (`  → …`), with the block's blank padding
    /// row directly above and directly below it, and only the agent's model
    /// and workspace rows under the block. A slash-command menu points at its
    /// selected row with the same glyph, between other rows of the menu.
    Padded,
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
    let glyph = idle_prompt.trim_end();
    let idle = match frame {
        // No edge to follow (codex): the window counts from the input row.
        PromptFrame::Bare => last_prompt_row(&rows, idle_prompt, false)
            .is_some_and(|row| window_holds(&rows, row + 1, MAX_ROWS_BELOW_PROMPT)),
        PromptFrame::Ruled => last_prompt_row(&rows, idle_prompt, false).is_some_and(|row| {
            ruled_composer_end(&rows, row, glyph)
                .is_some_and(|end| window_holds(&rows, end, MAX_ROWS_BELOW_EDGE))
        }),
        PromptFrame::Boxed => last_prompt_row(&rows, idle_prompt, true).is_some_and(|row| {
            boxed_composer_end(&rows, row, glyph)
                .is_some_and(|end| window_holds(&rows, end, MAX_ROWS_BELOW_EDGE))
        }),
        PromptFrame::Padded => padded_composer_row(&rows, glyph).is_some(),
        PromptFrame::BarBlock => rows
            .iter()
            .rposition(|row| row.trim_start().starts_with("╹▀"))
            .is_some_and(|edge| {
                edge > 0
                    && rows[edge - 1].trim_start().starts_with(idle_prompt)
                    && window_holds(&rows, edge + 1, MAX_ROWS_BELOW_PROMPT)
            }),
    };
    if idle { Ui::IdlePrompt } else { Ui::Unknown }
}

/// How many non-blank rows may sit below an input row that has no edge to
/// follow (codex), below opencode's edge, or below Cursor CLI's padded block:
/// the measured idle screens have at most three (a status line and hints,
/// opencode's hint row and working directory, or Cursor CLI's model and
/// workspace rows), and the stale echo of a submitted message (`❯ say hi`) that a
/// dialog leaves above itself has nine or more rows of dialog below it (Claude
/// Code's and codex's permission boxes, `tests/fixtures/dialogs/`).
const MAX_ROWS_BELOW_PROMPT: usize = 4;

/// How many non-blank rows may sit below the closing edge of a composer that
/// has one. The measured idle screens have one or two (a footer, or a footer and
/// a hint), so the window is tighter than [`MAX_ROWS_BELOW_PROMPT`]: a dialog of
/// four rows under a stale echo that happens to have rules around it is not an
/// idle footer.
const MAX_ROWS_BELOW_EDGE: usize = 3;

/// The tallest composer taken for one: a multi-line draft is a few rows, and the
/// agents cap what they draw. Anything taller between two edges is something
/// else (a dialog that happens to sit between rules).
const MAX_COMPOSER_ROWS: usize = 20;

/// Whether at most `limit` non-blank rows follow `from`.
fn window_holds(rows: &[&str], from: usize, limit: usize) -> bool {
    rows.get(from..)
        .unwrap_or_default()
        .iter()
        .filter(|row| !row.trim().is_empty())
        .count()
        <= limit
}

/// Whether `row`, inside a composer, is a row of a menu rather than of a draft:
/// it starts with the prompt's glyph (a pointer) or is a numbered option. A
/// draft can start a row the same way, which then reads as unknown and blocks the
/// checkpoint, the safe side of the two mistakes.
fn is_menu_row(row: &str, glyph: &str) -> bool {
    let text = row.trim_start();
    let text = text.strip_prefix('│').map_or(text, str::trim_start);
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    text.starts_with(glyph)
        || (digits > 0 && (text[digits..].starts_with('.') || text[digits..].starts_with(')')))
}

/// A composer between two full-width rules: a rule directly above the input
/// row, and the closing rule within [`MAX_COMPOSER_ROWS`] below it, with only
/// the draft's continuation rows between (rows of a menu are not). The end is the
/// row after the closing rule. A draft taller than that, or a prompt with no
/// closing rule (a dialog under a stale echo), is not a composer.
fn ruled_composer_end(rows: &[&str], row: usize, glyph: &str) -> Option<usize> {
    if !(row > 0 && is_rule(Some(rows[row - 1]))) {
        return None;
    }
    let limit = rows.len().min(row + 1 + MAX_COMPOSER_ROWS);
    let closing = (row + 1..limit).find(|&below| is_rule(Some(rows[below])))?;
    rows[row + 1..closing]
        .iter()
        .all(|continuation| !is_menu_row(continuation, glyph))
        .then_some(closing + 1)
}

/// A composer in a box: every row from the input row to the closing `╰` row
/// starts with the box's wall `│` and is no menu row, above it as below. The end
/// is the row after the `╰` row.
pub(crate) fn boxed_composer_end(rows: &[&str], row: usize, glyph: &str) -> Option<usize> {
    // The input row is the last pointer row of the box, so a menu's earlier
    // options are above it: the rows over it inside the box must be none either.
    for above in rows[..row].iter().rev().take_while(|r| r.trim_start().starts_with('│')) {
        if is_menu_row(above, glyph) {
            return None;
        }
    }
    let limit = rows.len().min(row + 1 + MAX_COMPOSER_ROWS);
    for (offset, below) in rows[row + 1..limit].iter().enumerate() {
        let text = below.trim_start();
        if text.starts_with('╰') {
            return Some(row + 1 + offset + 1);
        }
        if !text.starts_with('│') || is_menu_row(below, glyph) {
            return None;
        }
    }
    None
}

/// The input row of a [`PromptFrame::Padded`] composer: the last row that
/// starts with `glyph` after its indentation, at a word boundary, when it is
/// the composer's. It is when the rows directly above and below it are blank
/// (the block's padding, which the screen's text gives as blank rows) and at
/// most [`MAX_ROWS_BELOW_PROMPT`] non-blank rows follow (the agent's model and
/// workspace rows). A later row with the glyph (a menu's pointer) decides
/// against an earlier composer, as in [`last_prompt_row`]; a pointer row has
/// rows of its menu beside it, and a draft of several rows has text directly
/// below its first, so neither is read as the input row.
pub(crate) fn padded_composer_row(rows: &[&str], glyph: &str) -> Option<usize> {
    let blank = |row: Option<&&str>| row.is_some_and(|row| row.trim().is_empty());
    let index = rows.iter().rposition(|row| {
        row.trim_start()
            .strip_prefix(glyph)
            .is_some_and(|rest| rest.chars().next().is_none_or(char::is_whitespace))
    })?;
    (index > 0
        && blank(rows.get(index - 1))
        && blank(rows.get(index + 1))
        && window_holds(rows, index + 2, MAX_ROWS_BELOW_PROMPT))
    .then_some(index)
}

/// The index of the last row that is an input line: starts with the prompt
/// (inside a `│` box when `boxed`), at a word boundary (the model drops the
/// blank cells after an empty prompt, so `❯` alone is one), and is not a
/// numbered menu option that uses the glyph as its cursor (`❯ 1. Yes`).
/// `Some` only if that last candidate is itself an input line, since a later
/// pointer row (a picker) decides against an earlier composer. Whether it is the
/// composer, and not the stale echo a dialog leaves above itself, is the
/// caller's question: the composer's own edges and the rows below it.
pub(crate) fn last_prompt_row(rows: &[&str], prompt: &str, boxed: bool) -> Option<usize> {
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
