// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 draft capture (Live-Upgrades.md § Safe checkpoint, OD-4): the
//! half-typed input line is read from the screen at the checkpoint, kept in a
//! 0600 file outside the capture, and typed back after the resume without
//! being submitted.

use ah_agent_activity::{
    Draft, DraftSource, DraftStore, PromptFrame, bracketed_paste, declaration_for, read_draft,
    read_screen_draft,
};

#[test]
fn draft_is_read_from_the_input_line() {
    let screen = [
        "earlier output",
        "",
        "> fix the flaky test",
        "  ? for shortcuts",
    ];
    assert_eq!(
        read_screen_draft(&screen, "> ", PromptFrame::Bare),
        Draft::Text("fix the flaky test".into())
    );
}

#[test]
fn empty_input_line_is_an_empty_draft() {
    let screen = ["done", "> "];
    assert_eq!(
        read_screen_draft(&screen, "> ", PromptFrame::Bare),
        Draft::Empty
    );
}

/// The terminal model drops the blank cells after an empty prompt, so an empty
/// composer is the bare glyph. The stale echo of the last message above it must
/// not be read as the draft (it would be typed back after the resume).
#[test]
fn an_empty_composer_after_an_echo_is_empty_not_the_echo() {
    let screen = [
        "❯ say hi",
        "",
        "● Lab reply.",
        RULE_ROW,
        "❯",
        RULE_ROW,
        "  footer",
    ];
    assert_eq!(
        read_screen_draft(&screen, "❯ ", PromptFrame::Bare),
        Draft::Empty
    );
}

/// A menu's pointer row is no input line.
#[test]
fn a_numbered_menu_option_is_not_a_draft() {
    let screen = ["❯ say hi", "❯ 1. Yes", "  2. No"];
    assert_eq!(
        read_screen_draft(&screen, "❯ ", PromptFrame::Bare),
        Draft::Unreadable
    );
}

const RULE_ROW: &str = "────────────────────";

/// A collapsed paste is not the text the person typed in full, so it cannot be
/// restored whole (OD-4): it counts as not readable.
#[test]
fn collapsed_paste_is_unreadable() {
    let screen = ["> [Pasted text #1 +40 lines]"];
    assert_eq!(
        read_screen_draft(&screen, "> ", PromptFrame::Bare),
        Draft::Unreadable
    );
}

#[test]
fn no_idle_prompt_on_screen_is_unreadable() {
    let screen = ["a menu", "  1. Yes", "  2. No"];
    assert_eq!(
        read_screen_draft(&screen, "> ", PromptFrame::Bare),
        Draft::Unreadable
    );
}

const RULE: &str = "────────────────────────────────────────";

/// A draft in a composer between rules is read whole when it is one row.
#[test]
fn a_one_row_draft_between_rules_is_read() {
    for (prompt, frame) in [("❯ ", PromptFrame::Ruled), ("> ", PromptFrame::Ruled)] {
        let first = format!("{prompt}fix the flaky test");
        let screen = [RULE, first.as_str(), RULE, "  ? for shortcuts"];
        assert_eq!(
            read_screen_draft(&screen, prompt, frame),
            Draft::Text("fix the flaky test".into())
        );
    }
}

/// A draft of several rows could be typed newlines or the agent's wrapping, so
/// it is not read: the first row alone would restore a truncated draft.
#[test]
fn a_multi_row_draft_between_rules_is_unreadable_not_truncated() {
    for (prompt, frame) in [("❯ ", PromptFrame::Ruled), ("> ", PromptFrame::Ruled)] {
        let first = format!("{prompt}line one");
        let screen = [
            RULE,
            first.as_str(),
            "  line two",
            "  line three",
            RULE,
            "  footer",
        ];
        assert_eq!(read_screen_draft(&screen, prompt, frame), Draft::Unreadable);
    }
}

/// The paste markers make the restored text one paste, so a newline in it is
/// not a submit.
#[test]
fn bracketed_paste_wraps_text_without_submitting_it() {
    let bytes = bracketed_paste("line one\nline two");
    assert_eq!(bytes, b"\x1b[200~line one\nline two\x1b[201~".to_vec());
    assert!(!bytes.contains(&b'\r'));
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// The text inside `bytes`, asserting that they are one paste: the start
/// marker, then exactly one end marker, at the end.
fn one_paste(bytes: &[u8]) -> &[u8] {
    let shown = String::from_utf8_lossy(bytes);
    assert!(bytes.starts_with(PASTE_START), "{shown:?}");
    let ends = bytes
        .windows(PASTE_END.len())
        .filter(|run| *run == PASTE_END.as_bytes())
        .count();
    assert_eq!(ends, 1, "the text closed the paste early: {shown:?}");
    assert!(bytes.ends_with(PASTE_END.as_bytes()), "{shown:?}");
    &bytes[PASTE_START.len()..bytes.len() - PASTE_END.len()]
}

/// An end marker in the text cannot close the paste early, nor can the one
/// that stripping a marker joins from the text around it (`ESC[20` +
/// `ESC[201~` + `1~`), at any split of the marker and at any depth: the text
/// stays one paste, and what follows such a marker is not typed as keys.
#[test]
fn a_split_or_nested_end_marker_cannot_close_the_paste_early() {
    // One pass of stripping left `ESC[201~` and then a carriage return here:
    // the line was submitted, and the rest typed into the next prompt.
    let typed = bracketed_paste("draft\x1b[20\x1b[201~1~\rtyped as keys");
    assert_eq!(one_paste(&typed), b"draft\rtyped as keys");

    for split in 1..PASTE_END.len() {
        let (head, tail) = PASTE_END.split_at(split);
        for depth in 1..=3 {
            let text = format!("a{}{PASTE_END}{}b", head.repeat(depth), tail.repeat(depth));
            assert_eq!(one_paste(&bracketed_paste(&text)), b"ab", "{text:?}");
        }
    }
}

/// The paste holds the text that stripping the end marker again and again,
/// until nothing changes, leaves: checked against that reference for every
/// text of up to four pieces, each piece the marker, a proper prefix or
/// suffix of it, or other text (a prefix, the marker and a suffix are the
/// smallest text one pass of stripping turns into a marker).
#[test]
fn the_paste_holds_the_text_stripped_to_a_fixed_point() {
    fn stripped_until_nothing_changes(text: &str) -> String {
        let mut text = text.to_string();
        while text.contains(PASTE_END) {
            text = text.replace(PASTE_END, "");
        }
        text
    }
    let mut pieces = vec![PASTE_END, "x"];
    for split in 1..PASTE_END.len() {
        let (head, tail) = PASTE_END.split_at(split);
        pieces.extend([head, tail]);
    }
    let mut texts = vec![String::new()];
    for _ in 0..4 {
        texts = texts
            .iter()
            .flat_map(|text| pieces.iter().map(move |piece| format!("{text}{piece}")))
            .collect();
        for text in &texts {
            assert_eq!(
                one_paste(&bracketed_paste(text)),
                stripped_until_nothing_changes(text).as_bytes(),
                "{text:?}"
            );
        }
    }
}

#[test]
fn draft_file_is_private_and_removed_after_restore() {
    let dir = tempfile::tempdir().unwrap();
    let store = DraftStore::new(dir.path());
    let path = store.write("session-1", "my half-typed prompt").unwrap();

    assert_eq!(store.read("session-1").unwrap(), "my half-typed prompt");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the draft is the person's own text");
    }

    store.remove("session-1").unwrap();
    assert!(!path.exists(), "deleted after a successful restore");
}

// codex keeps its composer draft only in the TUI's memory (measured on 0.165.0,
// specs/evidence/live-upgrades-lu-m5/codex-draft-store.md): no file under its
// home, no database row and no app-server method holds it, and it draws no edge
// that shows where the composer ends. A non-empty codex draft is therefore not
// readable whole, and nothing may restore a truncated one.

fn rows(screen: &str) -> Vec<&str> {
    screen.lines().collect()
}

#[test]
fn only_codex_declares_that_its_draft_is_readable_when_empty_only() {
    for declaration in ah_agent_activity::DECLARATIONS {
        let expected = match declaration.agent {
            "codex" => DraftSource::EmptyOnly {
                placeholder: "Ask Codex to do anything",
            },
            // Claude Code may draw a dim suggestion in its empty composer.
            "claude-code" => DraftSource::ScreenDimSuggestion,
            // Cursor CLI draws a placeholder in its empty composer.
            "cursor-cli" => DraftSource::ScreenPlaceholder {
                placeholder: "Add a follow-up",
            },
            _ => DraftSource::Screen,
        };
        assert_eq!(declaration.draft, expected, "{}", declaration.agent);
    }
}

/// The real four-row draft of codex 0.165.0 (the fixture of the composer tests).
#[test]
fn a_codex_multi_row_draft_is_unreadable_not_truncated() {
    let codex = declaration_for("codex").unwrap();
    let screen = include_str!("fixtures/drafts/codex-draft4.screen");
    assert_eq!(read_draft(codex, &rows(screen)), Draft::Unreadable);
}

/// A one-row draft is unreadable too: the screen cannot tell it from the first
/// row of a longer one whose footer is indented like a continuation.
#[test]
fn a_codex_one_row_draft_is_unreadable() {
    let codex = declaration_for("codex").unwrap();
    let screen = ["› fix the flaky test", "", "  mock-model default · /work"];
    assert_eq!(read_draft(codex, &screen), Draft::Unreadable);
}

/// The idle codex shows its placeholder in the composer (both real fixtures),
/// and the terminal model gives its text like a typed draft's. Reading it as a
/// draft would report an unsent input at every restart of an idle codex.
#[test]
fn the_codex_placeholder_and_the_bare_glyph_are_an_empty_draft() {
    let codex = declaration_for("codex").unwrap();
    for fixture in [
        include_str!("fixtures/idle-prompts/codex-idle.screen"),
        include_str!("fixtures/idle-prompts/codex-after-turn.screen"),
    ] {
        assert_eq!(read_draft(codex, &rows(fixture)), Draft::Empty);
    }
    let bare = ["›", "", "  mock-model default · /work"];
    assert_eq!(read_draft(codex, &bare), Draft::Empty);
}

/// A draft that merely starts with the placeholder's words is a draft.
#[test]
fn text_that_only_begins_like_the_placeholder_is_an_unreadable_draft() {
    let codex = declaration_for("codex").unwrap();
    let screen = [
        "› Ask Codex to do anything else",
        "",
        "  mock-model default · /work",
    ];
    assert_eq!(read_draft(codex, &screen), Draft::Unreadable);
}

#[test]
fn a_codex_screen_with_no_prompt_is_unreadable() {
    let codex = declaration_for("codex").unwrap();
    assert_eq!(
        read_draft(codex, &["a dialog", "  1. Yes"]),
        Draft::Unreadable
    );
}

/// The other agents keep reading a one-row draft from the screen.
#[test]
fn a_one_row_draft_of_a_screen_agent_is_still_read() {
    let claude = declaration_for("claude-code").unwrap();
    let screen = [RULE, "❯ fix the flaky test", RULE, "  ? for shortcuts"];
    assert_eq!(
        read_draft(claude, &screen),
        Draft::Text("fix the flaky test".into())
    );
}

// The composer can hold a draft whose first row is empty (Ctrl-J, or a paste
// that starts with a newline). The input row is then the bare glyph, so it must
// not read as an empty draft while rows of text follow it. Screens measured on
// codex 0.165.0 (2026-11-09, lab; `codex-draft-store.md`): the idle composer is
// the placeholder, a blank row and two footer rows; a draft's text is followed
// by a blank row and one footer row.

const CODEX_FOOTER: &str = "  mock-model default · /work";

/// A draft that starts with a newline is a draft, not an empty composer.
#[test]
fn a_codex_draft_with_an_empty_first_row_is_unreadable() {
    let codex = declaration_for("codex").unwrap();
    for screen in [
        vec!["›", "  hello", "", CODEX_FOOTER],
        vec!["›", "", "  hello", "", CODEX_FOOTER],
        vec!["›", "  hello", "  world", "", CODEX_FOOTER],
    ] {
        assert_eq!(read_draft(codex, &screen), Draft::Unreadable, "{screen:?}");
    }
}

/// Newlines or spaces alone are no draft, and the idle composer with its two
/// footer rows is empty.
#[test]
fn a_blank_codex_composer_is_an_empty_draft() {
    let codex = declaration_for("codex").unwrap();
    for screen in [
        vec!["›", "", CODEX_FOOTER],
        vec!["›", "", "", "", CODEX_FOOTER],
        vec![
            "› Ask Codex to do anything",
            "",
            CODEX_FOOTER,
            "  ← for agents · ? for shortcuts",
        ],
        vec!["›"],
    ] {
        assert_eq!(read_draft(codex, &screen), Draft::Empty, "{screen:?}");
    }
}

/// The same hole in a composer between rules: a bare glyph row with text below
/// it, before the closing rule, is a draft.
#[test]
fn an_empty_first_row_with_rows_below_between_rules_is_an_unreadable_draft() {
    for prompt in ["❯ ", "> "] {
        let glyph = prompt.trim_end();
        let screen = [RULE, glyph, "  hello", RULE, "  footer"];
        assert_eq!(
            read_screen_draft(&screen, prompt, PromptFrame::Ruled),
            Draft::Unreadable
        );
        let empty = [RULE, glyph, RULE, "  footer"];
        assert_eq!(
            read_screen_draft(&empty, prompt, PromptFrame::Ruled),
            Draft::Empty
        );
    }
}

/// Grok draws its composer in a box, `│ ❯ …│`, closed by a `╰…╯` row
/// (`PromptFrame::Boxed`), and echoes the messages it was sent unboxed and
/// indented above it (`❯ say hi`). The draft is read inside the box, as
/// Live-Upgrades.md § Safe checkpoint ("Capture") locates it by the composer's
/// own edges: an empty box is an empty draft however long the echo above it,
/// one row of text is that text without the box's right wall, and a box of
/// several rows is not readable. Before the reader followed the box, every
/// Grok composer read as not readable, so the TUI-injection gate could never
/// see it empty (`specs/Agent-Notification-Channel.md` § TUI injection, "The
/// operator is not composing").
#[test]
fn grok_reads_its_draft_inside_the_box() {
    let grok = declaration_for("grok").unwrap();
    for fixture in [
        include_str!("fixtures/idle-prompts/grok-idle.screen"),
        include_str!("fixtures/idle-prompts/grok-after-turn.screen"),
    ] {
        assert_eq!(read_draft(grok, &rows(fixture)), Draft::Empty);
    }
    let wall = "─".repeat(60);
    let top = format!("  ╭{wall}╮");
    let bottom = format!("  ╰{wall}╯");
    let boxed = |text: &str| format!("  │ {text:<59}│");
    let empty = boxed("❯");
    // The launch's preamble echoed above an empty box (SAC-M8 Grok run of
    // 2026-12-10): the echo starts with the glyph but is no input row.
    let screen = [
        "     ❯ # Agent Harbor Environment System Instructions (Lite)",
        "     Ready.",
        "",
        top.as_str(),
        empty.as_str(),
        bottom.as_str(),
        "  Shift+Tab:mode  │  Ctrl+x:shortcuts",
    ];
    assert_eq!(read_draft(grok, &screen), Draft::Empty);
    let typed = boxed("❯ fix the flaky test");
    let screen = [top.as_str(), typed.as_str(), bottom.as_str(), "  footer"];
    assert_eq!(
        read_draft(grok, &screen),
        Draft::Text("fix the flaky test".into())
    );
    assert_eq!(
        read_draft(
            grok,
            &rows(include_str!("fixtures/drafts/grok-draft4.screen"))
        ),
        Draft::Unreadable,
        "a draft of several rows is not read truncated"
    );
    let second = boxed("  line two");
    let screen = [
        top.as_str(),
        empty.as_str(),
        second.as_str(),
        bottom.as_str(),
    ];
    assert_eq!(
        read_draft(grok, &screen),
        Draft::Unreadable,
        "an empty first row over text is a draft that starts with a newline"
    );
    // No box (a dialog on screen, the box not drawn yet): nothing to read.
    assert_eq!(
        read_draft(
            grok,
            &["  Do you trust the contents of this directory?", "  ❯ Yes"]
        ),
        Draft::Unreadable
    );
}

/// Cursor CLI 2026.11.10-731fb78's composer, as the SAC-M8 harness captured it
/// on 2026-12-10 (the run that answered its workspace-trust dialog with `a`;
/// the screens in `tests/fixtures/` are those captures, the session's paths
/// replaced and the recorder's own status row left out). The composer is a
/// block of background colour with no glyph for its edges: after a turn it
/// shows `  → Add a follow-up` (a dim placeholder) between blank padding rows,
/// and a typed line replaces the placeholder. Before this declaration Cursor
/// CLI had none, so the TUI-injection gate could never read its composer and
/// held a launch prompt behind the dialog's `a` for the whole session
/// (`specs/Agent-Notification-Channel.md` § TUI injection, "The operator is
/// not composing").
#[test]
fn cursor_reads_its_padded_composer() {
    let cursor = declaration_for("cursor-cli").unwrap();
    assert_eq!(
        read_draft(
            cursor,
            &rows(include_str!(
                "fixtures/idle-prompts/cursor-after-turn.screen"
            ))
        ),
        Draft::Empty,
        "the placeholder after a turn is an empty composer"
    );
    assert_eq!(
        read_draft(
            cursor,
            &rows(include_str!("fixtures/drafts/cursor-draft1.screen"))
        ),
        Draft::Text("hello there world".into()),
        "a typed line is read whole"
    );
    assert_eq!(
        read_draft(
            cursor,
            &rows(include_str!(
                "fixtures/idle-prompts/cursor-slash-menu.screen"
            ))
        ),
        Draft::Unreadable,
        "the slash-command menu's pointer row is not the input row"
    );
    assert_eq!(
        read_draft(
            cursor,
            &rows(include_str!("fixtures/dialogs/cursor-trust.screen"))
        ),
        Draft::Unreadable,
        "the workspace-trust dialog shows no composer"
    );
    // A draft of two rows: its second row sits directly under the first,
    // where the empty composer has its padding row.
    let screen = [
        "  Ready.",
        "",
        "  → fix the flaky test in the",
        "    scheduler module",
        "",
        "",
        "  gpt-6-astra",
        "  /work/ws · main",
    ];
    assert_eq!(
        read_draft(cursor, &screen),
        Draft::Unreadable,
        "a draft of several rows is not read truncated"
    );
    let screen = [
        "  Ready.",
        "",
        "  → Add a follow-up",
        "",
        "",
        "  gpt-6-astra",
    ];
    assert_eq!(read_draft(cursor, &screen), Draft::Empty);
    let screen = ["  Ready.", "", "  → Add a follow", "", "", "  gpt-6-astra"];
    assert_eq!(
        read_draft(cursor, &screen),
        Draft::Text("Add a follow".into()),
        "only the whole placeholder is the empty composer"
    );
}
