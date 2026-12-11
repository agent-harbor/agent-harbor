// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5: the input row of an idle screen is the whole composer, not one row.
//! A multi-line draft grows the composer downward, so counting the rows below
//! the first line (the window `tests/dialogs.rs` pins) read it as a dialog under
//! a stale echo, and the session could not reach a checkpoint while its person
//! held a draft: Live-Upgrades.md § Safe checkpoint says a draft does not block
//! one.
//!
//! The screens in `tests/fixtures/drafts/` are real captures (2026-11-09, the
//! declared versions) of a four-line draft in each agent, driven in the lab
//! (`specs/evidence/live-upgrades-lu-m5/lab/idle-prompt-lab.sh`) with only the
//! model mocked. The generated screens use the same shapes, only taller.
//!
//! What the classifier cannot tell: codex draws its composer with no frame, and
//! its footer is indented like the draft's continuation rows, so a draft of
//! more than three extra rows still reads as unknown (it blocks, the safe
//! side). The other four agents' composers have an edge the classifier follows.

use ah_agent_activity::{Ui, classify_screen, declaration_for};

macro_rules! screen {
    ($dir:literal, $name:literal) => {
        include_str!(concat!("fixtures/", $dir, "/", $name, ".screen"))
    };
}

fn classify(agent: &str, screen: &str) -> Ui {
    let declaration = declaration_for(agent).expect("the agent is declared");
    classify_screen(
        screen,
        declaration.idle_prompt,
        declaration.prompt_frame,
        false,
    )
}

const RULE: &str =
    "────────────────────────────────────────────────────────────────────────────────";

/// The lines of a draft: `first`, then `rows - 1` more.
fn draft_lines(rows: usize) -> Vec<String> {
    (1..=rows).map(|n| format!("draft line {n}")).collect()
}

fn claude_draft(rows: usize) -> String {
    let lines = draft_lines(rows);
    format!(
        "● Lab reply.\n\n{RULE}\n❯ {}\n{}{RULE}\n  ⏵⏵ auto mode on (shift+tab to cycle)\n",
        lines[0],
        lines[1..].iter().map(|l| format!("  {l}\n")).collect::<String>(),
    )
}

fn agy_draft(rows: usize) -> String {
    let lines = draft_lines(rows);
    format!(
        "  Antigravity CLI 1.3.5\n{RULE}\n> {}\n{}{RULE}\n? for shortcuts      gpt-6-astra\n",
        lines[0],
        lines[1..].iter().map(|l| format!("  {l}\n")).collect::<String>(),
    )
}

fn grok_draft(rows: usize) -> String {
    let lines = draft_lines(rows);
    let boxed = |text: &str| format!("  │ {text:<60}│\n");
    format!(
        "  /lab/grok/work\n  ╭{}╮\n{}{}  ╰{} grok-4.7 · always-approve ─╯\n  Enter:send  │  Alt+Enter:newline\n",
        "─".repeat(62),
        boxed(&format!("❯ {}", lines[0])),
        lines[1..].iter().map(|l| boxed(&format!("  {l}"))).collect::<String>(),
        "─".repeat(30),
    )
}

#[test]
fn a_four_line_draft_is_the_idle_prompt_in_every_agent() {
    let captures = [
        ("claude-code", screen!("drafts", "claude-draft4")),
        ("codex", screen!("drafts", "codex-draft4")),
        ("grok", screen!("drafts", "grok-draft4")),
        ("opencode", screen!("drafts", "opencode-draft4")),
        ("agy", screen!("drafts", "agy-draft4")),
    ];
    let wrong: Vec<&str> = captures
        .iter()
        .filter(|(agent, screen)| classify(agent, screen) != Ui::IdlePrompt)
        .map(|(agent, _)| *agent)
        .collect();
    assert!(wrong.is_empty(), "a draft read as not idle: {wrong:?}");
}

#[test]
fn a_draft_of_any_height_the_composer_holds_is_idle_where_the_frame_shows_its_edge() {
    for rows in 1..=12 {
        for (agent, screen) in [
            ("claude-code", claude_draft(rows)),
            ("agy", agy_draft(rows)),
            ("grok", grok_draft(rows)),
        ] {
            assert_eq!(
                classify(agent, &screen),
                Ui::IdlePrompt,
                "{agent}, {rows} rows:\n{screen}"
            );
        }
    }
}

/// A composer taller than any the agents draw is something else (a dialog that
/// happens to sit between two rules), so the edge search is bounded.
#[test]
fn an_unbounded_run_between_rules_is_not_a_composer() {
    assert_eq!(classify("claude-code", &claude_draft(40)), Ui::Unknown);
    assert_eq!(classify("agy", &agy_draft(40)), Ui::Unknown);
}

/// The window below the composer still applies: whatever sits under the closing
/// edge is counted, so a dialog drawn there is not the footer.
#[test]
fn rows_under_the_closing_edge_are_still_counted() {
    for (agent, mut screen) in [
        ("claude-code", claude_draft(3)),
        ("agy", agy_draft(3)),
        ("grok", grok_draft(3)),
    ] {
        screen.push_str(&"  a dialog row\n".repeat(5));
        assert_eq!(classify(agent, &screen), Ui::Unknown, "{agent}:\n{screen}");
    }
}

/// A prompt with no closing edge is not a composer: the long dialog under a
/// stale echo that happens to have a rule above it.
#[test]
fn a_prompt_row_without_its_closing_edge_is_not_the_composer() {
    let no_closing_rule = format!(
        "{RULE}\n❯ say hi\n\n● Running touch x\n  ⎿  $ touch x\n Do you want to proceed?\n   Yes\n   No\n   Esc to cancel\n  more\n"
    );
    assert_eq!(classify("claude-code", &no_closing_rule), Ui::Unknown);
    let no_closing_edge =
        "  ╭────╮\n  │ ❯ say hi │\n  │   still going │\n  Enter:send\n  one\n  two\n  three\n";
    assert_eq!(classify("grok", no_closing_edge), Ui::Unknown);
    let agy = format!("{RULE}\n> say hi\n  row\n  row\n  row\n  row\n  row\n");
    assert_eq!(classify("agy", &agy), Ui::Unknown);
}

/// Inside a box every row of the composer starts with the box's wall.
#[test]
fn a_row_without_the_boxs_wall_ends_the_composer() {
    let broken = grok_draft(3).replace("│   draft line 2", "    draft line 2");
    assert_ne!(broken, grok_draft(3), "the wall was removed");
    assert_eq!(classify("grok", &broken), Ui::Unknown);
}

/// The Claude permission box's stale echo has a blank row above it, not a rule,
/// so the composer rules never apply to it (the fixture test covers the rest).
#[test]
fn a_stale_echo_under_a_rule_with_a_dialog_below_stays_unknown() {
    let screen = format!(
        "{RULE}\n❯ run it\n{RULE}\n Bash command\n touch x\n Do you want to proceed?\n   Yes\n   No\n"
    );
    assert_eq!(classify("claude-code", &screen), Ui::Unknown);
}

/// A menu drawn between two rules (or in a box) has the shape of a multi-line
/// draft except that its rows are options: a pointer row, or numbered rows. Such
/// a screen is not the idle prompt.
#[test]
fn a_menu_between_the_composers_edges_is_not_a_composer() {
    let claude = format!("{RULE}\n❯ Option A\n❯ Option B\n  Option C\n{RULE}\n  esc to cancel\n");
    assert_eq!(classify("claude-code", &claude), Ui::Unknown);
    let numbered = format!("{RULE}\n❯ say hi\n  1. Yes\n  2. No\n{RULE}\n  esc\n");
    assert_eq!(classify("claude-code", &numbered), Ui::Unknown);
    let agy = format!("{RULE}\n> gpt-a (current)\n> gpt-b\n  gpt-c\n{RULE}\nKeyboard: esc\n");
    assert_eq!(classify("agy", &agy), Ui::Unknown);
    let grok = "  ╭────╮\n  │ ❯ Yes │\n  │ ❯ No │\n  ╰────╯\n  Enter\n";
    assert_eq!(classify("grok", grok), Ui::Unknown);
    let grok_numbered = "  ╭────╮\n  │ ❯ ask │\n  │   1. Yes │\n  ╰────╯\n  Enter\n";
    assert_eq!(classify("grok", grok_numbered), Ui::Unknown);
}

/// A stale echo with rules around it and a short dialog under the closing rule:
/// the window under a closing edge is three rows, the footers measured are one
/// or two. (A dialog of three rows or fewer there still reads idle; none was
/// captured, and the question recognizer is the first line of defence.)
#[test]
fn four_dialog_rows_under_a_closing_rule_are_not_a_footer() {
    let screen = format!(
        "{RULE}\n❯ run it\n{RULE}\n Do you want to proceed?\n   Yes\n   No\n Esc to cancel\n"
    );
    assert_eq!(classify("claude-code", &screen), Ui::Unknown);
    let footer = format!("{RULE}\n❯ run it\n{RULE}\n  ⏵⏵ auto mode on\n  tip\n  more\n");
    assert_eq!(classify("claude-code", &footer), Ui::IdlePrompt);
}

/// opencode: the command palette leaves the composer and its edge on screen with
/// the palette's rows below, which is no idle prompt.
#[test]
fn opencode_command_palette_over_the_composer_is_not_idle() {
    let palette = screen!("idle-prompts", "opencode-command-palette");
    assert_eq!(classify("opencode", palette), Ui::Unknown);
    // The measured idle screens are idle: the hint row and the working
    // directory are all that sit under the edge.
    for idle in [
        screen!("idle-prompts", "opencode-idle"),
        screen!("idle-prompts", "opencode-after-turn"),
    ] {
        assert_eq!(classify("opencode", idle), Ui::IdlePrompt);
    }
}

#[test]
fn opencode_edge_window_is_four_rows() {
    let screen = |below: usize| {
        format!(
            "┃\n┃  Ask anything…\n┃\n┃  Build · mock-model mock\n╹▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀\n{}",
            "  a row under the edge\n".repeat(below)
        )
    };
    assert_eq!(classify("opencode", &screen(4)), Ui::IdlePrompt);
    assert_eq!(classify("opencode", &screen(5)), Ui::Unknown);
}

/// A draft's continuation rows are the person's text, whatever they start
/// with: a row that opens with punctuation or a number that is not a numbered
/// option (`1.` or `1)`) is no menu row, so a composer holding it is still the
/// idle prompt (a draft never blocks the checkpoint of an agent whose composer
/// has edges, Live-Upgrades.md § Safe checkpoint).
#[test]
fn a_continuation_row_that_opens_with_punctuation_or_a_number_is_draft_text() {
    for continuation in [
        "...and then the rest",
        ") closes the call",
        ". a full stop first",
        "42 is the answer",
        "2026-12-10 is the date",
    ] {
        let screen = format!(
            "● Lab reply.\n\n{RULE}\n❯ first line of the draft\n  {continuation}\n{RULE}\n  ⏵⏵ auto mode on (shift+tab to cycle)\n"
        );
        assert_eq!(
            classify("claude-code", &screen),
            Ui::IdlePrompt,
            "{continuation:?}"
        );
    }
    // A numbered option between the rules is a menu, not a draft.
    let menu = format!(
        "● Lab reply.\n\n{RULE}\n❯ first line of the draft\n  2. No, keep it\n{RULE}\n  ⏵⏵ auto mode on (shift+tab to cycle)\n"
    );
    assert_eq!(classify("claude-code", &menu), Ui::Unknown);
}

/// Cursor CLI's input row is its composer's only between the block's blank
/// padding rows. A prompt row at the very top of the screen has no padding row
/// above it to show it is the composer, so the screen is not read as the idle
/// prompt (unknown blocks the checkpoint, the safe side).
#[test]
fn a_cursor_prompt_on_the_screens_first_row_is_not_its_composer() {
    let screen = "  → \n\n  GPT-5 · 10% used\n  ~/project\n";
    assert_eq!(classify("cursor-cli", screen), Ui::Unknown);
    let below_padding = format!("  Cursor Agent\n{screen}");
    assert_eq!(classify("cursor-cli", &below_padding), Ui::Unknown);
    let padded = format!("  Cursor Agent\n\n{screen}");
    assert_eq!(classify("cursor-cli", &padded), Ui::IdlePrompt);
}
