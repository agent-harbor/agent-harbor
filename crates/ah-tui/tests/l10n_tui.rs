// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The TUI's `tui` namespace (specs/Localization.md § TUI; L10N.F1): keyboard
//! operation descriptions are `tui` messages, English output is unchanged,
//! and a test can render another locale on its own thread.

use ah_tui::l10n;
use ah_tui::settings::KeyboardOperation;

#[test]
fn tui_l10n_keyboard_descriptions_are_messages() {
    let op = KeyboardOperation::MoveToBeginningOfLine;
    // English, byte for byte what the stub returned before.
    assert_eq!(op.english_description(), "Move cursor to beginning of line");
    assert_eq!(
        KeyboardOperation::ToggleAgentActivityUi.english_description(),
        "Switch between the agent's TUI and the AH TUI"
    );
    let msg = op.description();
    assert_eq!(msg.namespace(), Some("tui"));
    assert_eq!(
        msg.catalog_id(),
        Some("tui-keyboard-move-to-beginning-of-line")
    );
    // The test runner pins AH_LOCALE=en, so the process localizer is English.
    assert_eq!(l10n::tr(&msg), "Move cursor to beginning of line");
}

#[test]
fn tui_l10n_thread_override_renders_pseudo_locales() {
    let msg = KeyboardOperation::MoveToBeginningOfLine.description();
    let expanded = l10n::with_localizer(l10n::for_locale("en-XA"), || l10n::tr(&msg));
    let accented: String = "Move".chars().map(ah_l10n::pseudo::accent).collect();
    assert!(expanded.starts_with(&format!("[{accented} ")), "{expanded}");
    assert!(expanded.len() > "Move cursor to beginning of line".len());
    let mirrored = l10n::with_localizer(l10n::for_locale("ar-XB"), || {
        assert_eq!(
            l10n::localizer().direction(),
            ah_l10n::Direction::RightToLeft
        );
        l10n::tr(&msg)
    });
    assert_eq!(mirrored, "\u{202E}Move cursor to beginning of line\u{202C}");
    // The override is gone after the closure, and never leaked to English.
    assert_eq!(l10n::tr(&msg), "Move cursor to beginning of line");
    assert_eq!(
        KeyboardOperation::MoveToBeginningOfLine.english_description(),
        "Move cursor to beginning of line"
    );
}

/// The English text of all 131 keyboard-operation descriptions stays byte for
/// byte what the TUI showed before L10N.F1 (tests/goldens/
/// keyboard-descriptions-en.txt), so moving them into the catalog changed no
/// English (fleet-review-2's follow-up on l10n-ah/launcher).
#[test]
fn tui_l10n_keyboard_descriptions_unchanged() {
    let read = |path: &str| {
        let text =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/").to_owned() + path)
                .unwrap_or_else(|error| panic!("{path}: {error}"));
        text.lines()
            .filter(|line| line.starts_with("tui-keyboard-"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let golden = read("tests/goldens/keyboard-descriptions-en.txt");
    let catalog = read("l10n/en/tui.ftl");
    // Vacuity guard: the golden list holds every operation.
    assert_eq!(golden.len(), 131);
    assert_eq!(catalog, golden, "the English keyboard descriptions changed");
}
