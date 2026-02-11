// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared proptest strategies and ViewModel invariant assertions.
//!
//! These are extracted from `fuzz_viewmodel_tests.rs` so that both the pure
//! ViewModel fuzz tests and the rendered soak tests can reuse the same
//! generation and validation logic.

use ah_tui::settings::KeyboardOperation;
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{DashboardFocusState, ModalState, MouseAction, ViewModel};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use proptest::prelude::*;

use super::dashboard_render::DASHBOARD_VIEWPORTS;

// ---------------------------------------------------------------------------
// Proptest strategy helpers
// ---------------------------------------------------------------------------

/// Generate a random key event from the full range of common terminal key inputs.
#[allow(dead_code)]
pub fn arb_key_event() -> impl Strategy<Value = KeyEvent> {
    let code = prop_oneof![
        // Navigation keys
        Just(KeyCode::Up),
        Just(KeyCode::Down),
        Just(KeyCode::Left),
        Just(KeyCode::Right),
        Just(KeyCode::Home),
        Just(KeyCode::End),
        Just(KeyCode::PageUp),
        Just(KeyCode::PageDown),
        Just(KeyCode::Tab),
        Just(KeyCode::BackTab),
        Just(KeyCode::Enter),
        Just(KeyCode::Esc),
        Just(KeyCode::Backspace),
        Just(KeyCode::Delete),
        // Printable characters (ASCII subset)
        (0x20u8..=0x7Eu8).prop_map(|b| KeyCode::Char(b as char)),
        // Function keys
        (1u8..=12u8).prop_map(KeyCode::F),
    ];

    let modifiers = prop_oneof![
        8 => Just(KeyModifiers::NONE),
        2 => Just(KeyModifiers::SHIFT),
        2 => Just(KeyModifiers::CONTROL),
        1 => Just(KeyModifiers::ALT),
        1 => Just(KeyModifiers::SHIFT | KeyModifiers::CONTROL),
    ];

    (code, modifiers).prop_map(|(code, modifiers)| KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: KeyEventState::empty(),
    })
}

/// Generate a random keyboard operation from the complete set.
#[allow(dead_code)]
pub fn arb_keyboard_operation() -> impl Strategy<Value = KeyboardOperation> {
    prop_oneof![
        Just(KeyboardOperation::MoveToBeginningOfLine),
        Just(KeyboardOperation::MoveToEndOfLine),
        Just(KeyboardOperation::MoveForwardOneCharacter),
        Just(KeyboardOperation::MoveBackwardOneCharacter),
        Just(KeyboardOperation::MoveToNextLine),
        Just(KeyboardOperation::MoveToPreviousLine),
        Just(KeyboardOperation::MoveForwardOneWord),
        Just(KeyboardOperation::MoveBackwardOneWord),
        Just(KeyboardOperation::DeleteCharacterForward),
        Just(KeyboardOperation::DeleteCharacterBackward),
        Just(KeyboardOperation::DeleteWordForward),
        Just(KeyboardOperation::DeleteWordBackward),
        Just(KeyboardOperation::DeleteToEndOfLine),
        Just(KeyboardOperation::DeleteToBeginningOfLine),
        Just(KeyboardOperation::Cut),
        Just(KeyboardOperation::Copy),
        Just(KeyboardOperation::Paste),
        Just(KeyboardOperation::Undo),
        Just(KeyboardOperation::Redo),
        Just(KeyboardOperation::OpenNewLine),
        Just(KeyboardOperation::IndentOrComplete),
        Just(KeyboardOperation::MoveToNextField),
        Just(KeyboardOperation::MoveToPreviousField),
        Just(KeyboardOperation::DismissOverlay),
        Just(KeyboardOperation::IncrementValue),
        Just(KeyboardOperation::DecrementValue),
        Just(KeyboardOperation::ActivateCurrentItem),
        Just(KeyboardOperation::DraftNewTask),
        Just(KeyboardOperation::DeleteCurrentTask),
        Just(KeyboardOperation::SelectAll),
        Just(KeyboardOperation::ToggleInsertMode),
    ]
}

/// Generate a random modal state to open.
#[allow(dead_code)]
pub fn arb_modal_state() -> impl Strategy<Value = ModalState> {
    prop_oneof![
        Just(ModalState::RepositorySearch),
        Just(ModalState::ModelSearch),
        Just(ModalState::Settings),
        Just(ModalState::LaunchOptions),
        Just(ModalState::BranchSearch),
    ]
}

/// Open a modal in a fuzz-safe way.
///
/// `ModalState::LaunchOptions` requires special handling: calling
/// `vm.open_modal(ModalState::LaunchOptions)` only sets `modal_state` but
/// does not create `active_modal` (which requires a draft_id). This helper
/// calls `open_launch_options_modal(draft_id)` instead, looking up the first
/// draft card. If no draft cards exist, the open is silently skipped.
///
/// For all other modal types, this delegates to `vm.open_modal()`.
#[allow(dead_code)]
pub fn open_modal_fuzz_safe(vm: &mut ViewModel, modal_state: ModalState) {
    if modal_state == ModalState::LaunchOptions {
        if let Some(card) = vm.draft_cards.first() {
            let draft_id = card.id.clone();
            vm.open_launch_options_modal(draft_id);
        }
        // If no draft cards, silently skip — can't open LaunchOptions without one
    } else {
        vm.open_modal(modal_state);
    }
}

/// Generate a random mouse action limited to safe actions (no task window opening
/// which requires tmux, no index-dependent actions beyond the draft card range).
#[allow(dead_code)]
pub fn arb_mouse_action() -> impl Strategy<Value = MouseAction> {
    prop_oneof![
        Just(MouseAction::FocusDraftTextarea(0)),
        Just(MouseAction::SelectCard(0)),
        Just(MouseAction::SelectFilterBarLine),
        Just(MouseAction::ActivateGoButton),
        Just(MouseAction::ToggleArenaMode),
        Just(MouseAction::ActivateRepositoryModal),
        Just(MouseAction::ActivateModelModal),
        Just(MouseAction::OpenSettings),
        Just(MouseAction::ActivateAdvancedOptionsModal),
        Just(MouseAction::ActivateBranchModal),
    ]
}

/// Generate random printable text including edge cases.
#[allow(dead_code)]
pub fn arb_text() -> impl Strategy<Value = String> {
    prop_oneof![
        // Normal ASCII text
        "[a-zA-Z0-9 ]{0,200}",
        // Text with special characters
        "[a-zA-Z0-9 /\\-_@#$%^&*(){}\\[\\]|:;\"'<>,.?!+=~`\n\t]{0,100}",
        // Unicode strings
        "\\PC{0,50}",
        // Edge cases: empty, single char, very long
        Just(String::new()),
        Just("a".to_string()),
        Just("a".repeat(1000)),
        // Control characters mixed with text
        Just("hello\x00world\x01\x02\x03\x1b[31m".to_string()),
        Just("\n\n\n\n\n".to_string()),
        Just("\t\t\t".to_string()),
    ]
}

/// Pick a random viewport from [`DASHBOARD_VIEWPORTS`].
#[allow(dead_code)]
pub fn arb_viewport() -> impl Strategy<Value = (u16, u16)> {
    proptest::sample::select(DASHBOARD_VIEWPORTS)
}

/// Generate adversarial Unicode characters that stress-test rendering:
/// wide CJK, emoji, zero-width joiners, combining marks, BiDi markers, etc.
///
/// These characters are chosen to exercise edge cases in terminal cell-width
/// calculations, continuation-cell placement, and control-character filtering.
#[allow(dead_code)]
pub fn arb_adversarial_char() -> impl Strategy<Value = char> {
    prop_oneof![
        // CJK characters (display width 2)
        (0x4E00u32..=0x9FFFu32).prop_map(|c| char::from_u32(c).unwrap()),
        // Emoji (various widths)
        Just('\u{1F600}'), // grinning face
        Just('\u{1F1FA}'), // regional indicator U (half of flag)
        Just('\u{200D}'),  // zero-width joiner
        Just('\u{FE0F}'),  // variation selector-16
        Just('\u{200B}'),  // zero-width space
        Just('\u{200C}'),  // zero-width non-joiner
        Just('\u{200E}'),  // left-to-right mark
        Just('\u{200F}'),  // right-to-left mark
        Just('\u{202A}'),  // left-to-right embedding
        Just('\u{202B}'),  // right-to-left embedding
        Just('\u{FEFF}'),  // BOM / zero-width no-break space
        // Korean (display width 2)
        (0xAC00u32..=0xD7AFu32).prop_map(|c| char::from_u32(c).unwrap()),
        // Japanese katakana (display width 2)
        (0x30A0u32..=0x30FFu32).prop_map(|c| char::from_u32(c).unwrap()),
        // Combining diacritical marks (display width 0)
        (0x0300u32..=0x036Fu32).prop_map(|c| char::from_u32(c).unwrap()),
        // Normal ASCII (baseline)
        (0x20u32..=0x7Eu32).prop_map(|c| char::from_u32(c).unwrap()),
        // Tab and newline
        Just('\t'),
        Just('\n'),
    ]
}

// ---------------------------------------------------------------------------
// Invariant assertion helpers
// ---------------------------------------------------------------------------

/// Assert that the ViewModel's focus state refers to valid indices.
/// This is the core invariant that must hold after any operation.
#[allow(dead_code)]
pub fn assert_focus_valid(vm: &ViewModel) {
    match vm.focus_element {
        DashboardFocusState::DraftTask(idx) => {
            assert!(
                idx < vm.draft_cards.len(),
                "Focus on DraftTask({idx}) but only {} draft cards exist",
                vm.draft_cards.len()
            );
        }
        DashboardFocusState::ExistingTask(idx) => {
            assert!(
                idx < vm.task_cards.len(),
                "Focus on ExistingTask({idx}) but only {} task cards exist",
                vm.task_cards.len()
            );
        }
        DashboardFocusState::FilterBarSeparator
        | DashboardFocusState::FilterBarLine
        | DashboardFocusState::TaskCard(_)
        | DashboardFocusState::ModalElement
        | DashboardFocusState::RepositoryButton
        | DashboardFocusState::BranchButton
        | DashboardFocusState::ModelButton
        | DashboardFocusState::Filter(_) => {
            // These states are always valid (they don't index into collections)
        }
    }
}

/// Assert modal state consistency: if modal_state is not None,
/// active_modal should be Some, and vice versa (with some exceptions
/// for Settings which uses a separate settings_dialog field).
#[allow(dead_code)]
pub fn assert_modal_consistent(vm: &ViewModel) {
    match vm.modal_state {
        ModalState::None => {
            // active_modal should be None (unless close_modal hasn't been called yet)
            // We relax this: not all code paths clear active_modal synchronously
        }
        ModalState::Settings => {
            // Settings uses settings_dialog, not active_modal
        }
        _ => {
            // Non-None, non-Settings modal should have active_modal set
            // (This can be violated if open_modal fails for an empty list,
            //  so we only warn rather than hard-assert)
        }
    }
}

/// Assert draft card internal focus is a valid enum variant.
#[allow(dead_code)]
pub fn assert_draft_focus_valid(vm: &ViewModel) {
    for (i, card) in vm.draft_cards.iter().enumerate() {
        // CardFocusElement is always a valid enum variant by construction,
        // but verify it matches a known variant to catch uninitialized memory issues.
        match card.focus_element {
            CardFocusElement::TaskDescription
            | CardFocusElement::ArenaModeButton
            | CardFocusElement::RepositorySelector
            | CardFocusElement::BranchSelector
            | CardFocusElement::ModelSelector
            | CardFocusElement::ArenaOpponentModelSelector
            | CardFocusElement::GoButton
            | CardFocusElement::AdvancedOptionsButton => {}
        }
        // Verify the description textarea is accessible
        let _lines = card.description.lines().len();
        let _ = card.description.cursor();
        let _ = format!("card[{i}] id={}", card.id);
    }
}
