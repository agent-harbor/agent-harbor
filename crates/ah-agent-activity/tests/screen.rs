// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5: the PTY screen as a generic signal (Live-Upgrades.md § Generic
//! signals): the agent's idle-prompt pattern tells the idle prompt from
//! anything else, and a question the recorder's recognizer sees is a question.

use ah_agent_activity::{PromptFrame, Ui, classify_screen as classify_with_frame};

/// The claude-code shape: a prompt at the start of the line.
fn classify_screen(screen: &str, idle_prompt: &str, question_on_screen: bool) -> Ui {
    classify_with_frame(screen, idle_prompt, PromptFrame::Bare, question_on_screen)
}

const CLAUDE_PROMPT: &str = "❯ ";

#[test]
fn screen_with_the_idle_prompt_is_idle() {
    let screen = "● Done.\n\n❯ \n  ? for shortcuts";
    assert_eq!(
        classify_screen(screen, CLAUDE_PROMPT, false),
        Ui::IdlePrompt
    );
}

#[test]
fn screen_without_the_prompt_is_unknown_not_idle() {
    // A dialog over the prompt, or an agent still starting: nothing says idle.
    let screen = "Do you trust the files in this folder?\n 1. Yes\n 2. No";
    assert_eq!(classify_screen(screen, CLAUDE_PROMPT, false), Ui::Unknown);
}

#[test]
fn a_recognised_question_wins_over_the_prompt() {
    let screen = "Allow this command?\n❯ 1. Yes\n  2. No";
    assert_eq!(classify_screen(screen, CLAUDE_PROMPT, true), Ui::Question);
}

#[test]
fn an_agent_with_no_measured_prompt_is_unknown() {
    assert_eq!(classify_screen("> \n", "", false), Ui::Unknown);
    // ... but a question is still a question.
    assert_eq!(classify_screen("> \n", "", true), Ui::Question);
}

#[test]
fn the_prompt_must_start_the_line() {
    // Output that merely mentions the glyph is not the input line.
    assert_eq!(
        classify_screen("the prompt is ❯ here", CLAUDE_PROMPT, false),
        Ui::Unknown
    );
}

#[test]
fn a_numbered_option_under_the_prompt_glyph_is_a_dialog() {
    let screen = "Do you trust the files in this folder?\n❯ 1. Yes\n  2. No";
    assert_eq!(classify_screen(screen, CLAUDE_PROMPT, false), Ui::Unknown);
}

#[test]
fn numbered_options_are_dialogs_in_every_common_form() {
    for option in ["❯ 1. Yes", "❯ 2) No", "❯  3. Maybe"] {
        let screen = format!("Pick one\n{option}");
        assert_eq!(
            classify_screen(&screen, CLAUDE_PROMPT, false),
            Ui::Unknown,
            "{option}"
        );
    }
}

#[test]
fn the_last_prompt_line_is_the_input_line() {
    // An earlier line that echoes a submitted prompt is not the input line; a
    // numbered option below it (a dialog drawn over the prompt) decides.
    let screen = "❯ run the tests\n● Running\n\nTrust this folder?\n❯ 1. Yes";
    assert_eq!(classify_screen(screen, CLAUDE_PROMPT, false), Ui::Unknown);
}
