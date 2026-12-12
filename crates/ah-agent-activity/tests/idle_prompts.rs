// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5: the idle prompt of each agent, measured on the scenario mock on
//! 2026-11-08 (`specs/evidence/live-upgrades-lu-m5/idle-prompts.md`): codex
//! 0.165.0, grok 1.0.70, opencode 1.19.4 and agy 1.3.5, each in a scratch home
//! on a private tmux socket. The screens in `tests/fixtures/idle-prompts/` are
//! those captures (local paths replaced), so the classifier is tested against
//! what the agents really draw, not against what their specs say.
//!
//! No mocks: the screens are real terminal output, and the declarations are
//! the shipped ones.

use ah_agent_activity::{Ui, classify_screen, declaration_for};

fn classify(agent: &str, screen: &str) -> Ui {
    let declaration = declaration_for(agent).expect("the agent is declared");
    classify_screen(
        screen,
        declaration.idle_prompt,
        declaration.prompt_frame,
        false,
    )
}

macro_rules! screen {
    ($name:literal) => {
        include_str!(concat!("fixtures/idle-prompts/", $name, ".screen"))
    };
}

#[test]
fn idle_prompt_codex() {
    assert_eq!(classify("codex", screen!("codex-idle")), Ui::IdlePrompt);
    // The submitted message is echoed as `› say hi`; the composer is the last one.
    assert_eq!(
        classify("codex", screen!("codex-after-turn")),
        Ui::IdlePrompt
    );
    // A menu whose rows use the prompt glyph as their cursor is a dialog.
    assert_eq!(classify("codex", screen!("codex-model-menu")), Ui::Unknown);
}

#[test]
fn idle_prompt_grok() {
    assert_eq!(classify("grok", screen!("grok-idle")), Ui::IdlePrompt);
    // The history echoes `❯ say hi` indented and unboxed: not the input.
    assert_eq!(classify("grok", screen!("grok-after-turn")), Ui::IdlePrompt);
}

/// Known limit, pinned so a change is noticed: a slash-command picker leaves the
/// input box on screen (holding the command), so it reads as the idle prompt.
/// The picker is the person's own; the agent's questions come from the
/// recorder's recognizer.
#[test]
fn idle_prompt_grok_slash_picker_reads_as_idle_known_limit() {
    assert_eq!(
        classify("grok", screen!("grok-model-picker")),
        Ui::IdlePrompt
    );
}

#[test]
fn idle_prompt_opencode() {
    assert_eq!(
        classify("opencode", screen!("opencode-idle")),
        Ui::IdlePrompt
    );
    // The user message bubble has the same bar; the composer is the block that
    // ends on the bottom edge.
    assert_eq!(
        classify("opencode", screen!("opencode-after-turn")),
        Ui::IdlePrompt
    );
}

#[test]
fn idle_prompt_agy() {
    assert_eq!(classify("agy", screen!("agy-idle")), Ui::IdlePrompt);
    assert_eq!(classify("agy", screen!("agy-after-turn")), Ui::IdlePrompt);
    // The picker's pointer row is the last `> ` line and no rules flank it.
    assert_eq!(classify("agy", screen!("agy-model-picker")), Ui::Unknown);
}

/// Cursor CLI 2026.11.10-731fb78, captured by the SAC-M8 harness on
/// 2026-12-10: the composer is the `→` row between the blank padding rows of
/// its block; the slash-command menu points at its selected row with the same
/// glyph, among the menu's other rows.
#[test]
fn idle_prompt_cursor() {
    assert_eq!(
        classify("cursor-cli", screen!("cursor-after-turn")),
        Ui::IdlePrompt
    );
    assert_eq!(
        classify("cursor-cli", screen!("cursor-slash-menu")),
        Ui::Unknown
    );
}

/// agy's own dialogs use the same `> ` pointer at the start of a row; none of
/// them is flanked by rules.
#[test]
fn idle_prompt_agy_dialogs_are_not_the_prompt() {
    let settings_error = "⚠ Settings Error\n  /lab/home/.gemini/antigravity-cli/settings.json\n  └ settings file is malformed\nNothing has been written to your file yet.\n> Exit and fix manually\n  Continue with defaults this session\n  Overwrite the file with defaults\n  enter Confirm · esc Exit\n";
    assert_eq!(classify("agy", settings_error), Ui::Unknown);
    let terms = "Terms of Service & Data Use\n------------------------------------------------\n  > [ ] Yes, I agree to help improve Antigravity CLI\n    [Previous]      [Done]\n  ↑/↓ Navigate · enter Toggle\n";
    assert_eq!(classify("agy", terms), Ui::Unknown);
}

/// The terminal model drops the blank cells after the prompt, so an empty input
/// line is the bare glyph: `❯`, `>`, `›`.
#[test]
fn an_empty_input_line_has_no_trailing_space() {
    assert_eq!(
        classify(
            "claude-code",
            "● Done.\n\n──────\n❯\n──────\n  ? for shortcuts"
        ),
        Ui::IdlePrompt
    );
    assert_eq!(classify("codex", "• Lab reply.\n\n›\n"), Ui::IdlePrompt);
    // ... but the glyph inside a word is not a prompt.
    assert_eq!(classify("codex", "›text"), Ui::Unknown);
}

/// An agent whose idle prompt nobody measured stays unobservable (OD-19 (c)).
#[test]
fn an_agent_without_a_measured_prompt_stays_unknown() {
    let amp = declaration_for("amp").expect("amp is declared");
    assert!(amp.idle_prompt.is_empty());
    assert_eq!(classify("amp", "> \n"), Ui::Unknown);
}

/// A question the recorder's recognizer sees wins over any prompt.
#[test]
fn a_recognised_question_wins_for_every_agent() {
    for (agent, screen) in [
        ("codex", screen!("codex-idle")),
        ("grok", screen!("grok-idle")),
        ("opencode", screen!("opencode-idle")),
        ("agy", screen!("agy-idle")),
    ] {
        let declaration = declaration_for(agent).unwrap();
        assert_eq!(
            classify_screen(
                screen,
                declaration.idle_prompt,
                declaration.prompt_frame,
                true
            ),
            Ui::Question,
            "{agent}"
        );
    }
}

/// Grok's input box is closed by a `╰…╯` row directly below; a `│ ❯ …` row with
/// nothing closing it under it is some other boxed content.
#[test]
fn a_boxed_prompt_needs_the_box_edge_below_it() {
    let open_box = "  ╭────────────╮\n  │ ❯ one\n  │ two\n";
    assert_eq!(classify("grok", open_box), Ui::Unknown);
    let closed = "  ╭────────────╮\n  │ ❯\n  ╰────────────╯\n";
    assert_eq!(classify("grok", closed), Ui::IdlePrompt);
}

/// OpenCode's composer is the bar block that ends on the bottom edge; bars with
/// no edge below them (the message bubbles) are not it.
#[test]
fn a_bar_block_needs_the_bottom_edge() {
    let bubbles = "  ┃\n  ┃  say hi\n  ┃\n     Lab reply.\n";
    assert_eq!(classify("opencode", bubbles), Ui::Unknown);
}

/// A rule above alone does not make a `> ` row the input line: agy's input sits
/// between two rules, and a pointer row under one rule with more rows below it
/// is a list.
#[test]
fn a_prompt_needs_a_rule_on_both_sides_for_agy() {
    let list = "────────────────────\n> first choice\n  second choice\n";
    assert_eq!(classify("agy", list), Ui::Unknown);
    let input = "────────────────────\n>\n────────────────────\n? for shortcuts\n";
    assert_eq!(classify("agy", input), Ui::IdlePrompt);
}

/// Claude Code 2.1.312, measured in the lab on 2026-11-09 with the model mocked:
/// the composer sits between two rules, above one status line. The stale echo
/// `❯ run it` above it is not the input.
#[test]
fn idle_prompt_claude_code() {
    assert_eq!(
        classify("claude-code", screen!("claude-after-turn")),
        Ui::IdlePrompt
    );
}
