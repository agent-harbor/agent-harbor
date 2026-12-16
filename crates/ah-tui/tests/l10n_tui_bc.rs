// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dashboard and dialog strings of L10N.F1 (lanes tui-b and tui-c) are
//! `tui` messages (specs/Localization.md § TUI, L10N-AREQ2):
//!
//! - in English they render byte for byte as before, except that a count of
//!   one now takes the singular (`tn!`);
//! - they follow the interface language: under the `ar-XB` pseudo-locale each
//!   label is the English text mirrored (`U+202E … U+202C`), which a label
//!   still hard-coded in English would not be (the falsifying mutation:
//!   replace any `tr(&t!("…"))` below with its English literal and the
//!   `ar-XB` assertion for it fails).

mod common;

use std::io::Write as _;

use ah_tui::l10n;
use ah_tui::l10n::msg::tui;
use ah_tui::view::card_rendering::format_user_input_title;
use ah_tui::view::status_bar::{help_label, new_label, next_label};
use ah_tui::view_model::phase_to_status_text;
use ah_tui::view_model::plan_modal::PlanIterationPicker;
use ah_tui::view_model::settings_dialog::{ConfigurationScope, SettingsTab};
use ah_tui::view_model::share_modal::ShareTtl;
use ah_tui::view_model::task_execution::InputType;

/// Every label this test checks, as `(name, render)`: rendered in the calling
/// thread's interface language.
fn labels() -> Vec<(&'static str, String)> {
    vec![
        ("status bar next", next_label()),
        ("status bar new", new_label()),
        ("status bar help", help_label()),
        ("scope", ConfigurationScope::System.display_name()),
        ("tab", SettingsTab::KeyboardShortcuts.display_name()),
        (
            "tab compact",
            SettingsTab::KeyboardShortcuts.display_name_for_width(11),
        ),
        ("share ttl", ShareTtl::SevenDays.label()),
        ("phase", phase_to_status_text("FinalReview", None)),
        ("you wrote", format_user_input_title(InputType::Text, "you")),
        ("iterations", PlanIterationPicker::Single.as_display_label()),
        ("typed id", l10n::tr(&tui::label_arena_mode())),
        ("typed plural", l10n::tr(&tui::label_item_count(1))),
    ]
}

/// The English the TUI showed before the strings became messages.
const ENGLISH: &[(&str, &str)] = &[
    ("status bar next", "Next in inbox"),
    ("status bar new", "New conversation"),
    ("status bar help", "All shortcuts"),
    ("scope", "System (Read-Only)"),
    ("tab", "Keyboard Shortcuts"),
    ("tab compact", "Shortcuts"),
    ("share ttl", "7 days"),
    ("phase", "Final Review"),
    ("you wrote", "YOU WROTE"),
    ("iterations", "1 (single-pass)"),
    ("typed id", "Arena Mode"),
    ("typed plural", "1 item"),
];

#[test]
fn tui_l10n_bc_english_is_unchanged() {
    let (mut log, log_path) = common::create_test_log("tui_l10n_bc_english_is_unchanged");
    // The test runner pins AH_LOCALE=en; name the locale anyway so the test
    // does not depend on the environment.
    let rendered = l10n::with_localizer(l10n::for_locale("en"), labels);
    for ((name, got), (expected_name, expected)) in rendered.iter().zip(ENGLISH) {
        writeln!(log, "{name}: {got:?}").expect("write log");
        assert_eq!(name, expected_name);
        assert_eq!(got, expected, "{name}; log: {}", log_path.display());
    }
    // Messages with arguments keep their English shape.
    let (scoped, author, phase) = l10n::with_localizer(l10n::for_locale("en"), || {
        (
            format_user_input_title(InputType::Audio, "jane"),
            format_user_input_title(InputType::Text, "YOU"),
            phase_to_status_text("Review", Some(2)),
        )
    });
    writeln!(log, "args: {scoped:?} {author:?} {phase:?}").expect("write log");
    assert_eq!(scoped, "JANE SAID");
    assert_eq!(author, "YOU WROTE");
    assert_eq!(phase, "Review 2");
}

#[test]
fn tui_l10n_bc_counts_of_one_take_the_singular() {
    let (mut log, log_path) = common::create_test_log("tui_l10n_bc_counts_of_one");
    // (singular, plural) renderings at counts 1 and 2: the iteration picker's
    // `tn!` and the launch options' typed item count.
    let pairs = l10n::with_localizer(l10n::for_locale("en"), || {
        [
            (
                PlanIterationPicker::Fixed(1).as_display_label(),
                PlanIterationPicker::Fixed(2).as_display_label(),
                ("1 iteration", "2 iterations"),
            ),
            (
                l10n::tr(&tui::label_item_count(1)),
                l10n::tr(&tui::label_item_count(2)),
                ("1 item", "2 items"),
            ),
        ]
    });
    for (one, two, (want_one, want_two)) in pairs {
        writeln!(log, "one={one:?} two={two:?}").expect("write log");
        assert_eq!(one, want_one, "log: {}", log_path.display());
        assert_eq!(two, want_two, "log: {}", log_path.display());
    }
}

#[test]
fn tui_l10n_bc_labels_follow_the_interface_language() {
    let (mut log, log_path) = common::create_test_log("tui_l10n_bc_follow_language");
    let mirrored = l10n::with_localizer(l10n::for_locale("ar-XB"), labels);
    for ((name, got), (_, english)) in mirrored.iter().zip(ENGLISH) {
        writeln!(log, "{name}: {got:?}").expect("write log");
        if *name == "typed plural" {
            // In a right-to-left locale the argument is bidi-isolated
            // (FSI … PDI) and the pseudo-locale mirrors the text after it.
            assert_eq!(
                got,
                "\u{2068}1\u{2069}\u{202E} item\u{202C}",
                "{name} did not follow ar-XB; log: {}",
                log_path.display()
            );
            continue;
        }
        // The compact tab label is chosen to fit 9 columns; the mirroring
        // marks have no display width, so it is the same choice.
        assert_eq!(
            got,
            &format!("\u{202E}{english}\u{202C}"),
            "{name} did not follow ar-XB; log: {}",
            log_path.display()
        );
    }
    // The override ends with the closure: back to English.
    assert_eq!(next_label(), "Next in inbox");
}
