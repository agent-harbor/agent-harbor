// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5: a dialog an agent raises itself must never read as the idle prompt,
//! or a checkpoint would be taken (and the agent restarted) with the dialog
//! open. The screens in `tests/fixtures/dialogs/` are real captures (2026-11-09,
//! the declared versions: Claude Code 2.1.312, codex 0.165.0, grok 1.0.70,
//! opencode 1.19.4, agy 1.3.5), driven in the lab with the agent set to ask
//! (`specs/evidence/live-upgrades-lu-m5/lab/idle-prompt-lab.sh`, `LAB_ASK=1`,
//! `LAB_TOOL=1`, `LAB_DIALOG`). Only the model is mocked; the agent, its
//! terminal drawing and its dialogs are real.
//!
//! The classifier is checked on its own, with the question recognizer assumed
//! blind (`question_on_screen == false`): the recognizer covers only the
//! layouts it knows, so the screen rules are the second line of defence.

use ah_agent_activity::{Ui, classify_screen, declaration_for};

macro_rules! dialog {
    ($name:literal) => {
        include_str!(concat!("fixtures/dialogs/", $name, ".screen"))
    };
}

/// Every captured dialog, with the agent that drew it.
const DIALOGS: &[(&str, &str, &str)] = &[
    (
        "claude-code",
        "claude-permission",
        dialog!("claude-permission"),
    ),
    ("claude-code", "claude-question", dialog!("claude-question")),
    ("claude-code", "claude-trust", dialog!("claude-trust")),
    ("claude-code", "claude-apikey", dialog!("claude-apikey")),
    ("codex", "codex-permission", dialog!("codex-permission")),
    ("grok", "grok-permission", dialog!("grok-permission")),
    ("grok", "grok-question", dialog!("grok-question")),
    (
        "opencode",
        "opencode-permission",
        dialog!("opencode-permission"),
    ),
    ("agy", "agy-permission", dialog!("agy-permission")),
    ("agy", "agy-trust", dialog!("agy-trust")),
    // Cursor CLI 2026.11.10-731fb78's workspace-trust dialog, captured by the
    // SAC-M8 harness on 2026-12-10.
    ("cursor-cli", "cursor-trust", dialog!("cursor-trust")),
];

fn classify(agent: &str, screen: &str) -> Ui {
    let declaration = declaration_for(agent).expect("the agent is declared");
    classify_screen(
        screen,
        declaration.idle_prompt,
        declaration.prompt_frame,
        false,
    )
}

#[test]
fn an_agent_raised_dialog_never_reads_as_idle() {
    let wrong: Vec<&str> = DIALOGS
        .iter()
        .filter(|(agent, _, screen)| classify(agent, screen) == Ui::IdlePrompt)
        .map(|(_, name, _)| *name)
        .collect();
    assert!(wrong.is_empty(), "read as the idle prompt: {wrong:?}");
}

/// The window below the input line is what separates the composer from the stale
/// echo a dialog leaves above itself: the same `› say hi` row reads as the prompt
/// with the footer under it and not with a dialog under it.
#[test]
fn the_input_row_must_be_near_the_bottom() {
    let footer = "› say hi\n──────\n  ? for shortcuts\n";
    assert_eq!(classify("codex", footer), Ui::IdlePrompt);
    let dialog = "› say hi\n\n Do you want to proceed?\n   Yes\n   Yes, and don't ask again\n   No, and tell me what to do differently\n Esc to cancel\n";
    assert_eq!(classify("codex", dialog), Ui::Unknown);
    // Blank rows (the terminal's empty lines) do not count against the window.
    let padded = format!("› say hi\n──────\n  ? for shortcuts\n{}", "\n".repeat(30));
    assert_eq!(classify("codex", &padded), Ui::IdlePrompt);
}

/// The window is exactly four non-blank rows: the rows the measured idle screens
/// use (two) with margin, and one fewer than the shortest captured dialog under
/// an echo. Pins the constant so a change to it is a decision.
#[test]
fn the_window_below_the_input_row_is_four_rows() {
    let rows = |n: usize| format!("› say hi\n{}", "  row\n".repeat(n));
    assert_eq!(classify("codex", &rows(4)), Ui::IdlePrompt);
    assert_eq!(classify("codex", &rows(5)), Ui::Unknown);
}
