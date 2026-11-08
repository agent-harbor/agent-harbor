// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The PTY screen as a signal for the activity record's `ui` (Live-Upgrades.md
//! § Generic signals). The recorder reads the terminal model's visible text
//! and asks its question recognizer; this decides what the record shows.

use crate::record::Ui;

/// What the visible `screen` text shows.
///
/// - `question_on_screen`: the recorder's recognizer sees a question or
///   permission prompt. It is the agent waiting on an answer (OD-19 (a)).
/// - `idle_prompt`: the declaration's input-prompt pattern. A screen with a
///   line that starts with it shows the idle prompt. An agent whose prompt no
///   test has measured has an empty pattern, so its screen is [`Ui::Unknown`]:
///   it can not be read, and an unreadable field blocks the checkpoint (OD-19
///   (c)).
///
/// Anything else is [`Ui::Unknown`] and never [`Ui::IdlePrompt`]: a dialog that
/// replaced the prompt must not pass for the idle prompt.
pub fn classify_screen(screen: &str, idle_prompt: &str, question_on_screen: bool) -> Ui {
    if question_on_screen {
        return Ui::Question;
    }
    if !idle_prompt.is_empty() && screen.lines().any(|line| is_input_line(line, idle_prompt)) {
        Ui::IdlePrompt
    } else {
        Ui::Unknown
    }
}

/// Whether `line` is the input line: it starts with the prompt pattern and is
/// not a numbered menu option that uses the same glyph as its cursor
/// (`❯ 1. Yes`), which is a dialog.
fn is_input_line(line: &str, idle_prompt: &str) -> bool {
    let Some(rest) = line.strip_prefix(idle_prompt) else {
        return false;
    };
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    !(digits > 0 && rest[digits..].starts_with('.'))
}
