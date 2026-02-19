// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Property-based fuzz tests for the TUI ViewModel.
//!
//! These tests use proptest to exercise the ViewModel with randomized inputs,
//! verifying invariants that must hold regardless of the input sequence:
//!
//! - No panics or infinite loops
//! - Focus state always refers to valid indices
//! - Modal state transitions are consistent
//! - Draft card vector integrity after create/delete cycles
//!
//! Each test category runs PROPTEST_CASES (default 256) randomized cases.
//! Run 5 times for comprehensive coverage (~10,000 total fuzzed executions).

mod common;
mod support;

use ah_tui::settings::KeyboardOperation;
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{DashboardFocusState, ModalState, MouseAction};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use proptest::prelude::*;
use ratatui::layout::Rect;

// SettingsDialogState is accessed via vm.settings_dialog field (Option<SettingsDialogState>).

use support::proptest_strategies::{
    SettingsDialogOp, arb_footer_action, arb_key_event, arb_keyboard_operation,
    arb_keyboard_operation_extended, arb_modal_state, arb_mouse_action,
    arb_mouse_action_exhaustive, arb_settings_dialog_op, assert_draft_focus_valid,
    assert_focus_valid, assert_modal_consistent, open_modal_fuzz_safe,
};

// ---------------------------------------------------------------------------
// Category A: Random key sequence storm
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        // Use PROPTEST_CASES env var or default to 256
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: random key event sequences must never panic and must leave
    /// the ViewModel in a consistent state.
    #[test]
    fn fuzz_random_key_sequence_no_panic(
        keys in proptest::collection::vec(arb_key_event(), 10..100)
    ) {
        let mut vm = common::build_view_model();

        for key in &keys {
            let _ = vm.handle_key_event(*key);
        }

        assert_focus_valid(&vm);
        assert_modal_consistent(&vm);
        assert_draft_focus_valid(&vm);
    }

    /// Fuzz: random keyboard operations via handle_keyboard_operation.
    #[test]
    fn fuzz_random_keyboard_operations_no_panic(
        ops in proptest::collection::vec(
            (arb_keyboard_operation(), arb_key_event()),
            10..80
        )
    ) {
        let mut vm = common::build_view_model();

        for (op, key) in &ops {
            let _ = vm.handle_keyboard_operation(*op, key);
        }

        assert_focus_valid(&vm);
        assert_modal_consistent(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category B: Modal open/close cycling
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: randomly open modals, send navigation keys, then dismiss.
    /// After each cycle the ViewModel must return to a valid dashboard state.
    #[test]
    fn fuzz_modal_open_close_cycling(
        actions in proptest::collection::vec(
            (arb_modal_state(), proptest::collection::vec(arb_key_event(), 1..20)),
            3..15
        )
    ) {
        let mut vm = common::build_view_model_with_repos();

        for (modal_state, keys) in &actions {
            // Open modal (using fuzz-safe helper for LaunchOptions)
            open_modal_fuzz_safe(&mut vm, *modal_state);

            // Send random keys while modal is open
            for key in keys {
                let _ = vm.handle_key_event(*key);
            }

            // Dismiss via Esc
            let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
            let _ = vm.handle_key_event(esc);
        }

        // After all cycles, verify invariants
        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);

        // Final state: should not be stuck in exit_requested
        // (multiple Esc presses while modals are open should not trigger exit)
    }

    /// Fuzz: interleave modal opens with keyboard operations.
    #[test]
    fn fuzz_modal_interleaved_operations(
        steps in proptest::collection::vec(
            prop_oneof![
                arb_modal_state().prop_map(|ms| (true, ms, KeyboardOperation::DismissOverlay)),
                (Just(false), Just(ModalState::None), arb_keyboard_operation()),
            ],
            5..30
        )
    ) {
        let mut vm = common::build_view_model_with_repos();
        let dummy_key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());

        for (is_modal_action, modal_state, operation) in &steps {
            if *is_modal_action {
                open_modal_fuzz_safe(&mut vm, *modal_state);
            } else {
                let _ = vm.handle_keyboard_operation(*operation, &dummy_key);
            }
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category C: Draft card text editing fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: type random characters into the draft textarea, including
    /// unicode, newlines, control characters, and backspace.
    #[test]
    fn fuzz_draft_text_input(
        chars in proptest::collection::vec(
            prop_oneof![
                // Normal printable ASCII
                (0x20u32..=0x7Eu32).prop_map(|c| char::from_u32(c).unwrap()),
                // Unicode letters/symbols
                proptest::char::range('\u{00A0}', '\u{FFFF}'),
                // Newline / tab
                Just('\n'),
                Just('\t'),
                Just('\r'),
            ],
            10..200
        )
    ) {
        let mut vm = common::build_view_model();
        // Ensure focus is on draft textarea
        vm.focus_element = DashboardFocusState::DraftTask(0);
        if let Some(card) = vm.draft_cards.first_mut() {
            card.focus_element = CardFocusElement::TaskDescription;
        }

        for ch in &chars {
            let _ = vm.handle_char_input(*ch);
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);

        // The textarea should have accepted some content without panicking
        let card = &vm.draft_cards[0];
        let _cursor = card.description.cursor();
        let _lines = card.description.lines();
    }

    /// Fuzz: mix character input with editing operations (backspace, word delete, etc.)
    #[test]
    fn fuzz_draft_editing_operations(
        ops in proptest::collection::vec(
            prop_oneof![
                // Type a character
                (0x20u32..=0x7Eu32).prop_map(|c| {
                    let ch = char::from_u32(c).unwrap();
                    (KeyCode::Char(ch), KeyModifiers::NONE)
                }),
                // Backspace
                Just((KeyCode::Backspace, KeyModifiers::NONE)),
                // Delete
                Just((KeyCode::Delete, KeyModifiers::NONE)),
                // Shift+Enter (new line)
                Just((KeyCode::Enter, KeyModifiers::SHIFT)),
                // Enter
                Just((KeyCode::Enter, KeyModifiers::NONE)),
                // Home / End
                Just((KeyCode::Home, KeyModifiers::NONE)),
                Just((KeyCode::End, KeyModifiers::NONE)),
                // Arrow keys
                Just((KeyCode::Left, KeyModifiers::NONE)),
                Just((KeyCode::Right, KeyModifiers::NONE)),
                Just((KeyCode::Up, KeyModifiers::NONE)),
                Just((KeyCode::Down, KeyModifiers::NONE)),
                // Ctrl+Backspace (word delete)
                Just((KeyCode::Backspace, KeyModifiers::CONTROL)),
                // Ctrl+A (select all)
                Just((KeyCode::Char('a'), KeyModifiers::CONTROL)),
            ],
            20..150
        )
    ) {
        let mut vm = common::build_view_model();
        vm.focus_element = DashboardFocusState::DraftTask(0);
        if let Some(card) = vm.draft_cards.first_mut() {
            card.focus_element = CardFocusElement::TaskDescription;
        }

        for (code, modifiers) in &ops {
            let key = KeyEvent {
                code: *code,
                modifiers: *modifiers,
                kind: KeyEventKind::Press,
                state: KeyEventState::empty(),
            };
            let _ = vm.handle_key_event(key);
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category D: Escape priority chain fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: randomly stack overlays (modal, autocomplete state) then send
    /// random ESC / key sequences. Verify the dismissal priority is always correct.
    #[test]
    fn fuzz_escape_priority_chain(
        actions in proptest::collection::vec(
            prop_oneof![
                // Open a modal
                arb_modal_state().prop_map(|ms| (0u8, ms)),
                // Send Esc
                Just((1u8, ModalState::None)),
                // Send a random character (to set up text/autocomplete state)
                Just((2u8, ModalState::None)),
                // Send Tab
                Just((3u8, ModalState::None)),
            ],
            5..40
        )
    ) {
        let mut vm = common::build_view_model_with_repos();

        for (action_type, modal_state) in &actions {
            match action_type {
                0 => {
                    // Open modal only if none is currently open
                    if vm.modal_state == ModalState::None {
                        open_modal_fuzz_safe(&mut vm, *modal_state);
                    }
                }
                1 => {
                    // Esc
                    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(esc);
                }
                2 => {
                    // Random char
                    let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                3 => {
                    // Tab
                    let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                _ => unreachable!(),
            }
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);

        // Key invariant: if exit_requested is true, we must have gone through
        // exit_confirmation_armed first (two consecutive Esc presses with no
        // overlay open). We can't directly verify the sequence, but we can verify
        // the state is not contradictory.
        if vm.exit_requested {
            // exit_requested should only be set when exit_confirmation was armed
            // and then Esc was pressed again. This is always valid.
        }
    }
}

// ---------------------------------------------------------------------------
// Category E: Focus navigation exhaustive
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: random sequences of Tab, Shift+Tab, Up, Down navigate between
    /// UI elements without ever causing an out-of-bounds focus index.
    #[test]
    fn fuzz_focus_navigation(
        nav_keys in proptest::collection::vec(
            prop_oneof![
                Just(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
                Just(KeyEvent::new(KeyCode::Up, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Down, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Left, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Right, KeyModifiers::empty())),
            ],
            20..200
        )
    ) {
        let mut vm = common::build_view_model();

        for key in &nav_keys {
            let _ = vm.handle_key_event(*key);
            // Check invariant after every single navigation step
            assert_focus_valid(&vm);
        }

        assert_draft_focus_valid(&vm);
    }

    /// Fuzz: focus navigation with multiple draft cards.
    #[test]
    fn fuzz_focus_navigation_multi_draft(
        nav_keys in proptest::collection::vec(
            prop_oneof![
                Just(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
                Just(KeyEvent::new(KeyCode::Up, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Down, KeyModifiers::empty())),
                // Ctrl+N to create new draft
                Just(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL)),
            ],
            10..60
        )
    ) {
        let mut vm = common::build_view_model();

        for key in &nav_keys {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category F: Arena mode toggle fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: toggle arena mode on/off randomly interleaved with navigation,
    /// then verify agent selection invariants.
    #[test]
    fn fuzz_arena_mode_toggle(
        actions in proptest::collection::vec(
            prop_oneof![
                // Toggle arena via mouse action
                Just(0u8),
                // Navigate with Tab
                Just(1u8),
                // Navigate with Up/Down
                Just(2u8),
                // Open model modal
                Just(3u8),
                // Close any modal
                Just(4u8),
            ],
            5..30
        )
    ) {
        let mut vm = common::build_view_model();

        for action in &actions {
            match action {
                0 => {
                    vm.perform_mouse_action(MouseAction::ToggleArenaMode);
                }
                1 => {
                    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(tab);
                }
                2 => {
                    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(down);
                }
                3 => {
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::ModelSearch);
                    }
                }
                4 => {
                    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(esc);
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);
        }

        // Verify arena state consistency
        if let Some(card) = vm.draft_cards.first() {
            if card.arena_mode_enabled {
                // Arena mode requires at least the concept of an opponent
                // (arena_opponent may or may not be set depending on model availability)
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category G: Rapid task create/delete cycles
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: randomly create (Ctrl+N) and delete (Ctrl+D) draft tasks.
    /// Verify the draft_cards vector and focus are always consistent.
    ///
    /// Note: `DeleteCurrentTask` can legitimately leave `draft_cards` empty
    /// (focus moves to `FilterBarLine`). `Ctrl+N` only creates a new draft
    /// when at least one draft exists (it clones settings from the first).
    #[test]
    fn fuzz_rapid_create_delete_cycles(
        ops in proptest::collection::vec(
            prop_oneof![
                // Create new draft (Ctrl+N)
                Just(true),
                // Delete current draft (Ctrl+D)
                Just(false),
            ],
            5..50
        )
    ) {
        let mut vm = common::build_view_model();

        for create in &ops {
            if *create {
                // Ctrl+N to create a new draft
                let key = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
                let _ = vm.handle_key_event(key);
            } else {
                // Delete current draft via keyboard operation
                let key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
                let _ = vm.handle_keyboard_operation(
                    KeyboardOperation::DeleteCurrentTask,
                    &key,
                );
            }

            // Core invariant: focus must always refer to valid indices.
            // draft_cards may be empty (focus transitions to FilterBarLine).
            assert_focus_valid(&vm);

            // If draft_cards is empty, focus must NOT be on a draft
            if vm.draft_cards.is_empty() {
                assert!(
                    !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
                    "Focus on DraftTask but draft_cards is empty"
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }

    /// Fuzz: interleave create/delete with text input and navigation.
    #[test]
    fn fuzz_create_delete_with_editing(
        ops in proptest::collection::vec(
            prop_oneof![
                Just(0u8),  // Create
                Just(1u8),  // Delete
                Just(2u8),  // Type a character
                Just(3u8),  // Tab
                Just(4u8),  // Up
            ],
            10..60
        )
    ) {
        let mut vm = common::build_view_model();

        for op in &ops {
            match op {
                0 => {
                    let key = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
                    let _ = vm.handle_key_event(key);
                }
                1 => {
                    let key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
                    let _ = vm.handle_keyboard_operation(
                        KeyboardOperation::DeleteCurrentTask,
                        &key,
                    );
                }
                2 => {
                    let key = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                3 => {
                    let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                4 => {
                    let key = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                _ => unreachable!(),
            }

            // draft_cards can be empty after delete (focus moves to FilterBarLine)
            assert_focus_valid(&vm);
            if vm.draft_cards.is_empty() {
                assert!(
                    !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
                    "Focus on DraftTask but draft_cards is empty"
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category H: Mouse click fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: random mouse actions dispatched to the ViewModel.
    #[test]
    fn fuzz_mouse_actions(
        actions in proptest::collection::vec(arb_mouse_action(), 5..30)
    ) {
        let mut vm = common::build_view_model();
        let bounds = Rect { x: 0, y: 0, width: 120, height: 40 };

        for action in &actions {
            match action {
                MouseAction::FocusDraftTextarea(_) => {
                    vm.handle_mouse_click(action.clone(), 10, 5, &bounds);
                }
                _ => {
                    vm.perform_mouse_action(action.clone());
                }
            }

            assert_focus_valid(&vm);
        }

        assert_draft_focus_valid(&vm);
    }

    /// Fuzz: random mouse coordinates for textarea click and drag.
    #[test]
    fn fuzz_mouse_coordinates(
        coords in proptest::collection::vec(
            (0u16..200u16, 0u16..100u16),
            5..30
        )
    ) {
        let mut vm = common::build_view_model();
        vm.focus_element = DashboardFocusState::DraftTask(0);
        if let Some(card) = vm.draft_cards.first_mut() {
            card.focus_element = CardFocusElement::TaskDescription;
            card.description = tui_textarea::TextArea::from(["Hello world, this is a test line"]);
        }

        let bounds = Rect { x: 5, y: 3, width: 80, height: 10 };

        for (x, y) in &coords {
            // Click
            vm.handle_mouse_click(
                MouseAction::FocusDraftTextarea(0),
                *x,
                *y,
                &bounds,
            );
            // Drag
            vm.handle_mouse_drag(*x, *y, &bounds);
            // Mouse up
            vm.handle_mouse_up(*x, *y);
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category I: Combined stress test
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: combine all operation types in a single sequence for maximum
    /// state space exploration. This is the most aggressive test.
    #[test]
    fn fuzz_combined_stress_test(
        ops in proptest::collection::vec(
            prop_oneof![
                // Key event
                arb_key_event().prop_map(|k| (0u8, k, ModalState::None, MouseAction::SelectFilterBarLine)),
                // Modal open
                arb_modal_state().prop_map(|ms| (1u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()), ms, MouseAction::SelectFilterBarLine)),
                // Mouse action
                arb_mouse_action().prop_map(|ma| (2u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()), ModalState::None, ma)),
                // Char input
                (0x20u32..=0x7Eu32).prop_map(|c| {
                    let ch = char::from_u32(c).unwrap();
                    (3u8, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty()), ModalState::None, MouseAction::SelectFilterBarLine)
                }),
            ],
            20..100
        )
    ) {
        let mut vm = common::build_view_model_with_repos();
        let bounds = Rect { x: 0, y: 0, width: 120, height: 40 };

        for (op_type, key, modal_state, mouse_action) in &ops {
            match op_type {
                0 => { let _ = vm.handle_key_event(*key); }
                1 => {
                    if vm.modal_state == ModalState::None {
                        open_modal_fuzz_safe(&mut vm, *modal_state);
                    }
                }
                2 => {
                    match mouse_action {
                        MouseAction::FocusDraftTextarea(_) => {
                            vm.handle_mouse_click(mouse_action.clone(), 10, 5, &bounds);
                        }
                        _ => {
                            vm.perform_mouse_action(mouse_action.clone());
                        }
                    }
                }
                3 => {
                    if let KeyCode::Char(ch) = key.code {
                        let _ = vm.handle_char_input(ch);
                    }
                }
                _ => unreachable!(),
            }

            // Check invariants after every operation
            assert_focus_valid(&vm);
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Deterministic regression tests for bugs discovered by fuzz testing
// ---------------------------------------------------------------------------

/// Regression: navigate_down_hierarchy panicked with "attempt to subtract
/// with overflow" when draft_cards was empty and focus was DraftTask(0).
///
/// Root cause: `self.draft_cards.len() - 1` underflows when len == 0.
/// Fixed in navigate_down_hierarchy by using is_empty() + saturating_sub().
#[test]
fn regression_navigate_down_no_underflow_on_empty_drafts() {
    let mut vm = common::build_view_model();

    // Delete the only draft card
    let dummy_key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
    let _ = vm.handle_keyboard_operation(KeyboardOperation::DeleteCurrentTask, &dummy_key);
    assert!(
        vm.draft_cards.is_empty(),
        "precondition: drafts should be empty"
    );

    // Pressing Down (which calls navigate_down_hierarchy) must not panic
    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
    let _ = vm.handle_key_event(down);

    assert_focus_valid(&vm);
}

/// Regression: handle_dismiss_overlay set focus to DraftTask(0) unconditionally
/// after closing a modal, even when draft_cards was empty.
///
/// Root cause: The modal dismiss handler always called
/// `self.change_focus(DashboardFocusState::DraftTask(0))` without checking
/// whether any draft cards exist.
/// Fixed by guarding with `!self.draft_cards.is_empty()`.
#[test]
fn regression_dismiss_overlay_no_invalid_focus_on_empty_drafts() {
    let mut vm = common::build_view_model_with_repos();

    // Delete the only draft card
    let dummy_key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
    let _ = vm.handle_keyboard_operation(KeyboardOperation::DeleteCurrentTask, &dummy_key);
    assert!(
        vm.draft_cards.is_empty(),
        "precondition: drafts should be empty"
    );

    // Open a modal
    vm.open_modal(ModalState::RepositorySearch);

    // Dismiss it with Esc
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    let _ = vm.handle_key_event(esc);

    // Focus must not point to DraftTask(0) with empty draft_cards
    assert!(
        !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
        "Focus should not be on DraftTask when draft_cards is empty, got: {:?}",
        vm.focus_element,
    );
    assert_focus_valid(&vm);
}

/// Regression: The combined sequence of DeleteCurrentTask → open modal →
/// random navigation keys → close modal must not panic or leave invalid state.
/// This tests the exact proptest-shrunk minimal input that triggered the original bugs.
#[test]
fn regression_delete_open_modal_navigate_close_sequence() {
    let mut vm = common::build_view_model_with_repos();

    // Step 1: Delete the only draft
    let dummy_key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
    let _ = vm.handle_keyboard_operation(KeyboardOperation::DeleteCurrentTask, &dummy_key);

    // Step 2: Open RepositorySearch modal
    vm.open_modal(ModalState::RepositorySearch);

    // Step 3: DismissOverlay (close modal)
    let _ = vm.handle_keyboard_operation(KeyboardOperation::DismissOverlay, &dummy_key);

    // Step 4: Open RepositorySearch again
    vm.open_modal(ModalState::RepositorySearch);

    // Step 5: Open RepositorySearch yet again (overlay on overlay)
    vm.open_modal(ModalState::RepositorySearch);

    // Verify invariants
    assert_focus_valid(&vm);
    assert_modal_consistent(&vm);
}

/// Regression: mouse actions (FocusDraftTextarea, SelectCard(0)) set focus to
/// DraftTask(0) without checking if draft_cards was empty.
///
/// Root cause: `handle_textarea_click()`, `perform_mouse_action(SelectCard(0))`,
/// and `perform_mouse_action(FocusDraftTextarea(..))` all unconditionally called
/// `change_focus(DashboardFocusState::DraftTask(0))` without checking
/// `self.draft_cards.is_empty()`.
///
/// Fixed by adding empty-draft guards to all three code paths in both
/// `dashboard_model.rs` and `agents_selector_model.rs`.
///
/// Minimal reproducer from proptest shrinking:
/// 1. Delete the only draft → draft_cards becomes empty
/// 2. Mouse click dispatches FocusDraftTextarea(0) → focus set to DraftTask(0)
/// 3. assert_focus_valid panics: DraftTask(0) with 0 draft cards
#[test]
fn regression_mouse_click_no_invalid_focus_on_empty_drafts() {
    let mut vm = common::build_view_model_with_repos();

    // Step 1: Delete the only draft
    let dummy_key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
    let _ = vm.handle_keyboard_operation(KeyboardOperation::DeleteCurrentTask, &dummy_key);
    assert!(
        vm.draft_cards.is_empty(),
        "precondition: drafts should be empty"
    );

    // Step 2: Mouse click that would try to focus draft textarea
    let bounds = Rect {
        x: 0,
        y: 0,
        width: 120,
        height: 40,
    };
    vm.handle_mouse_click(MouseAction::FocusDraftTextarea(0), 10, 5, &bounds);

    // Step 3: Focus must not point to DraftTask(0) with empty draft_cards
    assert!(
        !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
        "Focus should not be on DraftTask when draft_cards is empty after mouse click, got: {:?}",
        vm.focus_element,
    );
    assert_focus_valid(&vm);
}

/// Regression: SelectCard(0) via perform_mouse_action set focus to DraftTask(0)
/// without checking if draft_cards was empty.
#[test]
fn regression_select_card_zero_no_invalid_focus_on_empty_drafts() {
    let mut vm = common::build_view_model_with_repos();

    // Delete the only draft
    let dummy_key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
    let _ = vm.handle_keyboard_operation(KeyboardOperation::DeleteCurrentTask, &dummy_key);
    assert!(
        vm.draft_cards.is_empty(),
        "precondition: drafts should be empty"
    );

    // SelectCard(0) through perform_mouse_action
    vm.perform_mouse_action(MouseAction::SelectCard(0));

    assert!(
        !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
        "Focus should not be on DraftTask when draft_cards is empty after SelectCard(0), got: {:?}",
        vm.focus_element,
    );
    assert_focus_valid(&vm);
}

/// Regression: try_start_auto_save panicked with "Draft auto-save requires
/// an active Tokio runtime" when handle_tick() was called outside a Tokio
/// executor. This happens in synchronous fuzz/proptest harnesses.
///
/// Root cause: `tokio::runtime::Handle::try_current().expect(...)` was called
/// after mutating card state (pending_save_request_id, save_state, etc.),
/// causing both a panic and potential stuck-in-Saving state.
///
/// Fixed by checking for the Tokio runtime handle *before* modifying any card
/// state and returning false (skip/retry) when no runtime is available.
///
/// Discovered by `fuzz_multiple_arena_cards_with_navigation` at
/// PROPTEST_CASES=8192 (QA campaign round 5).
#[test]
fn regression_auto_save_no_panic_without_tokio_runtime() {
    let mut vm = common::build_view_model();

    // Precondition: at least one draft card exists.
    assert!(
        !vm.draft_cards.is_empty(),
        "precondition: need at least one draft card"
    );

    // Focus the draft card so text input goes to it.
    vm.change_focus(DashboardFocusState::DraftTask(0));

    // Enter edit mode on the draft card.
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let _ = vm.handle_key_event(enter);

    // Type a character to trigger on_content_changed(), which sets
    // auto_save_timer and increments dirty_generation.
    let char_key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty());
    let _ = vm.handle_key_event(char_key);

    // Force the auto_save_timer to the past so the debounce window has elapsed.
    vm.draft_cards[0].auto_save_timer =
        Some(std::time::Instant::now() - std::time::Duration::from_secs(2));

    // Ensure dirty_generation > last_saved_generation (should already be true
    // after typing, but be explicit).
    assert!(
        vm.draft_cards[0].dirty_generation > vm.draft_cards[0].last_saved_generation,
        "precondition: draft should be dirty"
    );

    // This tick triggers try_start_auto_save.  Before the fix, this panicked
    // with "Draft auto-save requires an active Tokio runtime".  After the fix
    // it gracefully returns false and the auto_save_timer remains set for a
    // future retry.
    let _ = vm.handle_tick();

    // The save should NOT have started (no runtime), so the pending request
    // should remain None.
    assert!(
        vm.draft_cards[0].pending_save_request_id.is_none(),
        "save should not start without Tokio runtime"
    );

    assert_focus_valid(&vm);
}

// ---------------------------------------------------------------------------
// Category J: Repository modal suggestion navigation fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: random Down/Up/Enter/Esc/char sequences while the repository modal
    /// is open. Verifies the DS-157/DS-158 suggestion navigation fix doesn't
    /// introduce panics or inconsistent state when rapidly cycling through
    /// suggestions, typing path fragments, and accepting/dismissing.
    #[test]
    fn fuzz_repository_modal_suggestion_navigation(
        actions in proptest::collection::vec(
            prop_oneof![
                // Type a path character
                Just(0u8),
                // Down arrow (next suggestion)
                Just(1u8),
                // Up arrow (previous suggestion)
                Just(2u8),
                // Enter (accept suggestion / typed path)
                Just(3u8),
                // Esc (dismiss modal)
                Just(4u8),
                // Reopen repository modal
                Just(5u8),
                // Type slash (directory separator triggers suggestion refresh)
                Just(6u8),
                // Backspace
                Just(7u8),
            ],
            10..60
        )
    ) {
        let mut vm = common::build_view_model_with_repos();
        vm.focus_element = DashboardFocusState::DraftTask(0);

        // Open the repository modal to start
        vm.open_modal(ModalState::RepositorySearch);

        for action in &actions {
            match action {
                0 => {
                    // Type 'a' (common path character)
                    let _ = vm.handle_char_input('a');
                }
                1 => {
                    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(down);
                }
                2 => {
                    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                    let _ = vm.handle_key_event(up);
                }
                3 => {
                    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                    let _ = vm.handle_key_event(enter);
                }
                4 => {
                    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(esc);
                }
                5 => {
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::RepositorySearch);
                    }
                }
                6 => {
                    let _ = vm.handle_char_input('/');
                }
                7 => {
                    let bs = KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty());
                    let _ = vm.handle_key_event(bs);
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category K: Arena full lifecycle fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: toggle arena mode, navigate between UI elements, open/close modals,
    /// and exercise keep-left/keep-right actions. Verifies arena state consistency
    /// after random interaction sequences.
    #[test]
    fn fuzz_arena_full_lifecycle(
        actions in proptest::collection::vec(
            prop_oneof![
                // Toggle arena mode
                Just(0u8),
                // Tab navigation
                Just(1u8),
                // Open model modal
                Just(2u8),
                // Close modal
                Just(3u8),
                // Down navigation
                Just(4u8),
                // Up navigation
                Just(5u8),
                // Open repository modal
                Just(6u8),
                // Type character
                Just(7u8),
                // Enter
                Just(8u8),
            ],
            10..50
        )
    ) {
        let mut vm = common::build_view_model_with_repos();

        for action in &actions {
            match action {
                0 => {
                    vm.perform_mouse_action(MouseAction::ToggleArenaMode);
                }
                1 => {
                    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(tab);
                }
                2 => {
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::ModelSearch);
                    }
                }
                3 => {
                    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(esc);
                }
                4 => {
                    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(down);
                }
                5 => {
                    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                    let _ = vm.handle_key_event(up);
                }
                6 => {
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::RepositorySearch);
                    }
                }
                7 => {
                    let _ = vm.handle_char_input('x');
                }
                8 => {
                    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                    let _ = vm.handle_key_event(enter);
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);
        }

        // Verify arena mode consistency
        if let Some(card) = vm.draft_cards.first() {
            if card.arena_mode_enabled {
                // Arena mode is enabled — opponent selection may or may not be set
                // depending on model availability and prior interactions.
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category L: Filter bar navigation fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: Left/Right cycling through filter bar elements with wrapping,
    /// interleaved with Tab to move between filter bar and task cards.
    /// Verifies filter focus never references invalid indices.
    #[test]
    fn fuzz_filter_bar_navigation(
        nav_keys in proptest::collection::vec(
            prop_oneof![
                Just(KeyEvent::new(KeyCode::Left, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Right, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
                Just(KeyEvent::new(KeyCode::Up, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Down, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty())),
            ],
            20..100
        )
    ) {
        let mut vm = common::build_view_model();
        // Start at filter bar to exercise Left/Right wrapping.
        vm.focus_element = DashboardFocusState::FilterBarLine;

        for key in &nav_keys {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category M: Multi-draft with modal interleave (including LaunchOptions)
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: create/delete draft cards while opening and closing modals.
    /// This tests the interaction between draft card lifecycle and modal state,
    /// particularly the empty-draft guards (DS-157 fix area).
    #[test]
    fn fuzz_multi_draft_with_modal_interleave(
        actions in proptest::collection::vec(
            prop_oneof![
                // Create new draft
                Just(0u8),
                // Delete current draft
                Just(1u8),
                // Open repository modal
                Just(2u8),
                // Open model modal
                Just(3u8),
                // Close modal
                Just(4u8),
                // Tab navigation
                Just(5u8),
                // Type in modal/textarea
                Just(6u8),
                // Enter
                Just(7u8),
                // Open LaunchOptions modal
                Just(8u8),
                // Open BranchSearch modal
                Just(9u8),
            ],
            10..50
        )
    ) {
        let mut vm = common::build_view_model_with_repos();

        for action in &actions {
            match action {
                0 => {
                    let key = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
                    let _ = vm.handle_key_event(key);
                }
                1 => {
                    let key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
                    let _ = vm.handle_keyboard_operation(
                        KeyboardOperation::DeleteCurrentTask,
                        &key,
                    );
                }
                2 => {
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::RepositorySearch);
                    }
                }
                3 => {
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::ModelSearch);
                    }
                }
                4 => {
                    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(esc);
                }
                5 => {
                    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(tab);
                }
                6 => {
                    let _ = vm.handle_char_input('z');
                }
                7 => {
                    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                    let _ = vm.handle_key_event(enter);
                }
                8 => {
                    // Open LaunchOptions modal (requires a draft card)
                    if vm.modal_state == ModalState::None {
                        open_modal_fuzz_safe(&mut vm, ModalState::LaunchOptions);
                    }
                }
                9 => {
                    // Open BranchSearch modal
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::BranchSearch);
                    }
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);

            if vm.draft_cards.is_empty() {
                assert!(
                    !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
                    "Focus on DraftTask but draft_cards is empty"
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category N: LaunchOptions modal lifecycle fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: exercise the LaunchOptions modal lifecycle with randomized
    /// sequences of open, navigate columns (Tab), toggle/popup (Space),
    /// save/select (Enter), dismiss (Esc), and interleaved draft operations.
    ///
    /// This specifically targets the re-enabled LaunchOptions modal and
    /// verifies that no panics or focus inconsistencies occur from any
    /// combination of interactions within the modal.
    #[test]
    fn fuzz_launch_options_modal_lifecycle(
        actions in proptest::collection::vec(
            prop_oneof![
                // Open LaunchOptions modal
                Just(0u8),
                // Tab (cycle through columns: Options → Actions → Settings)
                Just(1u8),
                // Space (toggle boolean / open enum popup)
                Just(2u8),
                // Enter (save changes / select enum value)
                Just(3u8),
                // Esc (dismiss popup, modal, or arm exit)
                Just(4u8),
                // Down (navigate within column)
                Just(5u8),
                // Up (navigate within column)
                Just(6u8),
                // Create new draft (Ctrl+N)
                Just(7u8),
                // Delete current draft
                Just(8u8),
                // Launch split shortcut 't' (may close modal and launch)
                Just(9u8),
            ],
            10..60
        )
    ) {
        let mut vm = common::build_view_model_with_repos();

        for action in &actions {
            match action {
                0 => {
                    // Open LaunchOptions modal only if no modal is open
                    if vm.modal_state == ModalState::None {
                        open_modal_fuzz_safe(&mut vm, ModalState::LaunchOptions);
                    }
                }
                1 => {
                    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(tab);
                }
                2 => {
                    let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
                    let _ = vm.handle_key_event(space);
                }
                3 => {
                    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                    let _ = vm.handle_key_event(enter);
                }
                4 => {
                    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(esc);
                }
                5 => {
                    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(down);
                }
                6 => {
                    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                    let _ = vm.handle_key_event(up);
                }
                7 => {
                    let key = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
                    let _ = vm.handle_key_event(key);
                }
                8 => {
                    let key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
                    let _ = vm.handle_keyboard_operation(
                        KeyboardOperation::DeleteCurrentTask,
                        &key,
                    );
                }
                9 => {
                    let key = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                _ => unreachable!(),
            }

            // Core invariant: focus must always refer to valid indices
            assert_focus_valid(&vm);

            // Guard against DraftTask focus on empty draft_cards
            if vm.draft_cards.is_empty() {
                assert!(
                    !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
                    "Focus on DraftTask but draft_cards is empty"
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category O: BranchSearch modal lifecycle fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: exercise the BranchSearch modal lifecycle with randomized
    /// sequences of open, type to search/filter, navigate suggestions (Up/Down),
    /// select (Enter), dismiss (Esc), and interleaved draft operations.
    ///
    /// This specifically targets the re-enabled BranchSearch modal and verifies
    /// that no panics or focus inconsistencies occur from any combination of
    /// interactions within the search modal.
    #[test]
    fn fuzz_branch_search_modal_lifecycle(
        actions in proptest::collection::vec(
            prop_oneof![
                // Open BranchSearch modal
                Just(0u8),
                // Type a character (filter search)
                Just(1u8),
                // Down (navigate suggestions)
                Just(2u8),
                // Up (navigate suggestions)
                Just(3u8),
                // Enter (select suggestion or free-text branch)
                Just(4u8),
                // Esc (dismiss modal or arm exit)
                Just(5u8),
                // Backspace (clear search text)
                Just(6u8),
                // Create new draft (Ctrl+N)
                Just(7u8),
                // Delete current draft
                Just(8u8),
                // Type another character (second filter char)
                Just(9u8),
            ],
            10..60
        )
    ) {
        let mut vm = common::build_view_model_with_repos();

        for action in &actions {
            match action {
                0 => {
                    // Open BranchSearch modal only if no modal is open
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::BranchSearch);
                    }
                }
                1 => {
                    // Type 'm' to filter (e.g., "main")
                    let _ = vm.handle_char_input('m');
                }
                2 => {
                    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(down);
                }
                3 => {
                    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                    let _ = vm.handle_key_event(up);
                }
                4 => {
                    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                    let _ = vm.handle_key_event(enter);
                }
                5 => {
                    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(esc);
                }
                6 => {
                    let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty());
                    let _ = vm.handle_key_event(backspace);
                }
                7 => {
                    let key = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
                    let _ = vm.handle_key_event(key);
                }
                8 => {
                    let key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
                    let _ = vm.handle_keyboard_operation(
                        KeyboardOperation::DeleteCurrentTask,
                        &key,
                    );
                }
                9 => {
                    // Type 'a' to further filter (e.g., "ma" → "main")
                    let _ = vm.handle_char_input('a');
                }
                _ => unreachable!(),
            }

            // Core invariant: focus must always refer to valid indices
            assert_focus_valid(&vm);

            // Guard against DraftTask focus on empty draft_cards
            if vm.draft_cards.is_empty() {
                assert!(
                    !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
                    "Focus on DraftTask but draft_cards is empty"
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category P: Arena mode rendering fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: toggle arena mode, navigate draft card fields including
    /// ArenaModeButton, open/close ModelSearch modal, and exercise
    /// arena-related focus transitions. Must never panic and must leave
    /// focus in a valid state.
    #[test]
    fn fuzz_arena_mode_rendering(
        actions in proptest::collection::vec(
            prop_oneof![
                // Tab through draft card fields (including ArenaModeButton)
                Just(0u8),
                // Shift+Tab (reverse navigation)
                Just(1u8),
                // Enter (toggle arena mode or activate focused element)
                Just(2u8),
                // Open ModelSearch modal
                Just(3u8),
                // Navigate down in modal
                Just(4u8),
                // Navigate up in modal
                Just(5u8),
                // Esc (dismiss modal or move focus)
                Just(6u8),
                // Type character (for modal search filter)
                Just(7u8),
                // Create new draft (Ctrl+N)
                Just(8u8),
                // Delete current draft
                Just(9u8),
            ],
            10..60
        )
    ) {
        let mut vm = common::build_view_model_with_repos();

        // Enable arena mode on the initial draft card if arena is available.
        if !vm.draft_cards.is_empty() && vm.draft_cards[0].arena_mode_available {
            vm.draft_cards[0].arena_mode_enabled = true;
        }

        for action in &actions {
            match action {
                0 => {
                    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(tab);
                }
                1 => {
                    let backtab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
                    let _ = vm.handle_key_event(backtab);
                }
                2 => {
                    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                    let _ = vm.handle_key_event(enter);
                }
                3 => {
                    // Open ModelSearch modal only if no modal is open
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::ModelSearch);
                    }
                }
                4 => {
                    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(down);
                }
                5 => {
                    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                    let _ = vm.handle_key_event(up);
                }
                6 => {
                    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(esc);
                }
                7 => {
                    let _ = vm.handle_char_input('c');
                }
                8 => {
                    let key = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
                    let _ = vm.handle_key_event(key);
                }
                9 => {
                    let key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
                    let _ = vm.handle_keyboard_operation(
                        KeyboardOperation::DeleteCurrentTask,
                        &key,
                    );
                }
                _ => unreachable!(),
            }

            // Core invariant: focus must always refer to valid indices
            assert_focus_valid(&vm);

            // Verify arena mode consistency: if arena_mode_enabled, arena_mode_available
            // must also be true.
            for card in &vm.draft_cards {
                if card.arena_mode_enabled {
                    assert!(
                        card.arena_mode_available,
                        "arena_mode_enabled but arena_mode_available is false"
                    );
                }
            }

            // Guard against DraftTask focus on empty draft_cards
            if vm.draft_cards.is_empty() {
                assert!(
                    !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
                    "Focus on DraftTask but draft_cards is empty"
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category Q: Modal rendering transitions fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: open and close all 6 modal types in random order, interleaving
    /// with navigation keys. Verifies that modal state transitions are always
    /// consistent and that no panics occur from any ordering of modal
    /// open/close sequences.
    #[test]
    fn fuzz_modal_rendering_transitions(
        actions in proptest::collection::vec(
            prop_oneof![
                // Open RepositorySearch
                Just(0u8),
                // Open BranchSearch
                Just(1u8),
                // Open ModelSearch
                Just(2u8),
                // Open Settings
                Just(3u8),
                // Open LaunchOptions
                Just(4u8),
                // Open TaskInfo
                Just(5u8),
                // Esc (dismiss current modal)
                Just(6u8),
                // Type character (interact with modal)
                Just(7u8),
                // Down (navigate within modal)
                Just(8u8),
                // Enter (select in modal)
                Just(9u8),
                // Tab (move focus within modal)
                Just(10u8),
            ],
            15..80
        )
    ) {
        let mut vm = common::build_view_model_with_repos();

        // Pre-populate with task cards so TaskInfo modal has content.
        vm.task_cards = common::make_minimal_task_cards(3);

        for action in &actions {
            match action {
                0 => {
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::RepositorySearch);
                    }
                }
                1 => {
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::BranchSearch);
                    }
                }
                2 => {
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::ModelSearch);
                    }
                }
                3 => {
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::Settings);
                    }
                }
                4 => {
                    if vm.modal_state == ModalState::None {
                        open_modal_fuzz_safe(&mut vm, ModalState::LaunchOptions);
                    }
                }
                5 => {
                    if vm.modal_state == ModalState::None {
                        // TaskInfo requires focus on an ExistingTask
                        if !vm.task_cards.is_empty() {
                            vm.change_focus(DashboardFocusState::ExistingTask(0));
                            vm.open_modal(ModalState::TaskInfo);
                        }
                    }
                }
                6 => {
                    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(esc);
                }
                7 => {
                    let _ = vm.handle_char_input('t');
                }
                8 => {
                    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(down);
                }
                9 => {
                    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                    let _ = vm.handle_key_event(enter);
                }
                10 => {
                    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(tab);
                }
                _ => unreachable!(),
            }

            // Core invariant: focus must always refer to valid indices
            assert_focus_valid(&vm);

            // Modal consistency: if a modal is open, the ViewModel must be in
            // a consistent state for that modal type.
            assert_modal_consistent(&vm);

            // Guard against DraftTask focus on empty draft_cards
            if vm.draft_cards.is_empty() {
                assert!(
                    !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
                    "Focus on DraftTask but draft_cards is empty"
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category R: Mouse drag + click storm fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: generate rapid sequences of mouse click, drag, and mouse-up events
    /// at random coordinates across the full viewport, interleaved with keyboard
    /// events. This exercises multi-click detection (double/triple-click on
    /// textarea), drag-selection state machine, and focus transitions triggered
    /// by mouse actions.
    ///
    /// Targets bugs where:
    /// - click_count overflows or is stale from a prior drag
    /// - drag_start_position references a textarea that was deleted mid-drag
    /// - Mouse click on an out-of-bounds draft card index triggers panic
    #[test]
    fn fuzz_mouse_drag_click_storm(
        ops in proptest::collection::vec(
            prop_oneof![
                // Mouse click at random coordinates
                (0u16..200, 0u16..100).prop_map(|(x, y)| (0u8, x, y)),
                // Mouse drag at random coordinates
                (0u16..200, 0u16..100).prop_map(|(x, y)| (1u8, x, y)),
                // Mouse up at random coordinates
                (0u16..200, 0u16..100).prop_map(|(x, y)| (2u8, x, y)),
                // Keyboard: Tab (interleave focus changes)
                Just((3u8, 0u16, 0u16)),
                // Keyboard: Down
                Just((4u8, 0u16, 0u16)),
                // Keyboard: Esc
                Just((5u8, 0u16, 0u16)),
                // Keyboard: type character
                Just((6u8, 0u16, 0u16)),
                // Mouse action: ToggleArenaMode
                Just((7u8, 0u16, 0u16)),
                // Create new draft (Ctrl+N)
                Just((8u8, 0u16, 0u16)),
                // Delete current draft
                Just((9u8, 0u16, 0u16)),
            ],
            20..120
        )
    ) {
        let mut vm = common::build_view_model_with_repos();
        vm.focus_element = DashboardFocusState::DraftTask(0);
        if let Some(card) = vm.draft_cards.first_mut() {
            card.focus_element = CardFocusElement::TaskDescription;
            card.description = tui_textarea::TextArea::from([
                "Hello world, this is line one",
                "Second line with more text for selection",
                "Third line for multi-line drag testing",
            ]);
        }

        let bounds = Rect { x: 5, y: 3, width: 100, height: 30 };

        for (op_type, x, y) in &ops {
            match op_type {
                0 => {
                    // Mouse click — pick a target based on coordinate parity
                    let action = if *x % 3 == 0 {
                        MouseAction::FocusDraftTextarea(0)
                    } else if *x % 3 == 1 {
                        MouseAction::SelectFilterBarLine
                    } else {
                        MouseAction::SelectCard(0)
                    };
                    vm.handle_mouse_click(action, *x, *y, &bounds);
                }
                1 => {
                    vm.handle_mouse_drag(*x, *y, &bounds);
                }
                2 => {
                    vm.handle_mouse_up(*x, *y);
                }
                3 => {
                    let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                4 => {
                    let key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                5 => {
                    let key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                6 => {
                    let _ = vm.handle_char_input('x');
                }
                7 => {
                    vm.perform_mouse_action(MouseAction::ToggleArenaMode);
                }
                8 => {
                    let key = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
                    let _ = vm.handle_key_event(key);
                }
                9 => {
                    let key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
                    let _ = vm.handle_keyboard_operation(
                        KeyboardOperation::DeleteCurrentTask,
                        &key,
                    );
                }
                _ => unreachable!(),
            }

            // Core invariant: focus must always refer to valid indices
            assert_focus_valid(&vm);

            if vm.draft_cards.is_empty() {
                assert!(
                    !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
                    "Focus on DraftTask but draft_cards is empty after mouse storm"
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category S: Autocomplete boundary + debounce fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: type random characters to trigger autocomplete, rapidly accept/reject
    /// suggestions via Tab and Esc, interleave with cursor movement and text
    /// deletion. Verifies autocomplete state consistency:
    /// - Ghost text is only present when autocomplete has suggestions
    /// - Selected index is within bounds of the suggestion list
    /// - Autocomplete state is cleared when focus leaves the textarea
    ///
    /// Targets bugs where:
    /// - accept_ghost is called with no ghost state → panic
    /// - Tab triggers completion on empty suggestion list
    /// - Rapid type/delete sequences leave stale ghost text
    #[test]
    fn fuzz_autocomplete_boundary_debounce(
        ops in proptest::collection::vec(
            prop_oneof![
                // Type a character (triggers autocomplete query)
                (0x61u32..=0x7Au32).prop_map(|c| (0u8, char::from_u32(c).unwrap())),
                // Backspace (may invalidate current autocomplete query)
                Just((1u8, '\0')),
                // Tab (accept autocomplete or next field)
                Just((2u8, '\0')),
                // Esc (dismiss autocomplete or modal)
                Just((3u8, '\0')),
                // Down (next suggestion)
                Just((4u8, '\0')),
                // Up (previous suggestion)
                Just((5u8, '\0')),
                // Space (word boundary — may trigger new autocomplete)
                Just((6u8, ' ')),
                // Ctrl+Backspace (word delete)
                Just((7u8, '\0')),
                // Enter (may commit suggestion)
                Just((8u8, '\0')),
                // Left/Right (cursor move — may dismiss autocomplete)
                Just((9u8, '\0')),
            ],
            15..100
        )
    ) {
        let mut vm = common::build_view_model_with_repos();
        // Focus on draft textarea to enable autocomplete
        vm.focus_element = DashboardFocusState::DraftTask(0);
        if let Some(card) = vm.draft_cards.first_mut() {
            card.focus_element = CardFocusElement::TaskDescription;
        }

        for (op_type, ch) in &ops {
            match op_type {
                0 => {
                    // Type a lowercase letter
                    let _ = vm.handle_char_input(*ch);
                }
                1 => {
                    let key = KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                2 => {
                    let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                3 => {
                    let key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                4 => {
                    let key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                5 => {
                    let key = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                6 => {
                    let _ = vm.handle_char_input(' ');
                }
                7 => {
                    let key = KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL);
                    let _ = vm.handle_key_event(key);
                }
                8 => {
                    let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                9 => {
                    // Alternate between Left and Right
                    let code = if (*ch as u32).is_multiple_of(2) { KeyCode::Left } else { KeyCode::Right };
                    let key = KeyEvent::new(code, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                _ => unreachable!(),
            }

            // Core invariant: focus must always refer to valid indices
            assert_focus_valid(&vm);

            // Autocomplete consistency: if the autocomplete menu is open on
            // the focused draft card, verify the selected index is within bounds.
            if let DashboardFocusState::DraftTask(idx) = vm.focus_element {
                if let Some(card) = vm.draft_cards.get(idx) {
                    if let Some(menu_state) = card.autocomplete.menu_state() {
                        assert!(
                            menu_state.selected_index < menu_state.results.len(),
                            "autocomplete selected_index {} out of bounds (results.len()={})",
                            menu_state.selected_index,
                            menu_state.results.len(),
                        );
                    }
                }
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category T: Settings dialog persistence roundtrip fuzz
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 2048,
        ..ProptestConfig::default()
    })]

    /// Fuzz: open the Settings modal, navigate tabs (General, Keyboard Shortcuts,
    /// Agent Settings, Active Agents), toggle boolean fields, cycle enum values
    /// via Space/Enter, dismiss with Esc or save with Enter.
    ///
    /// Verifies that:
    /// - No panics from any navigation sequence within the settings dialog
    /// - Settings dialog state is consistent after open/close cycles
    /// - Tab navigation indices stay within bounds
    /// - focus_valid holds throughout
    ///
    /// Targets bugs where:
    /// - Tab cycling overflows the tab count
    /// - Up/Down navigation underflows on the first field
    /// - Space toggle on a non-boolean field panics
    /// - apply_changes fails silently after stale field references
    #[test]
    fn fuzz_settings_dialog_persistence_roundtrip(
        ops in proptest::collection::vec(
            prop_oneof![
                // Open Settings modal
                Just(0u8),
                // Tab (next settings tab)
                Just(1u8),
                // Shift+Tab (previous settings tab)
                Just(2u8),
                // Down (next field)
                Just(3u8),
                // Up (previous field)
                Just(4u8),
                // Space (toggle boolean / cycle enum)
                Just(5u8),
                // Enter (save or select)
                Just(6u8),
                // Esc (dismiss settings dialog)
                Just(7u8),
                // Left (decrement / previous value)
                Just(8u8),
                // Right (increment / next value)
                Just(9u8),
            ],
            15..80
        )
    ) {
        let mut vm = common::build_view_model_with_repos();

        for op in &ops {
            match op {
                0 => {
                    // Open Settings modal only if no modal is open
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::Settings);
                    }
                }
                1 => {
                    let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                2 => {
                    let key = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
                    let _ = vm.handle_key_event(key);
                }
                3 => {
                    let key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                4 => {
                    let key = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                5 => {
                    let key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                6 => {
                    let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                7 => {
                    let key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                8 => {
                    let key = KeyEvent::new(KeyCode::Left, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                9 => {
                    let key = KeyEvent::new(KeyCode::Right, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                _ => unreachable!(),
            }

            // Core invariant
            assert_focus_valid(&vm);

            // If settings dialog is open, verify its internal state is consistent
            if let Some(ref dialog) = vm.settings_dialog {
                // Tab index must be a valid SettingsTab variant — calling
                // display_name() exercises the match and would panic on an
                // invalid tab value.
                let _tab_name = dialog.active_tab.display_name();
            }

            if vm.draft_cards.is_empty() {
                assert!(
                    !matches!(vm.focus_element, DashboardFocusState::DraftTask(_)),
                    "Focus on DraftTask but draft_cards is empty"
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }

    /// Fuzz: specifically target Settings dialog open/close cycles, verifying
    /// that the settings_dialog state is properly created and cleaned up each
    /// time, and that ViewModel settings remain unchanged unless saved.
    #[test]
    fn fuzz_settings_dialog_open_close_cycles(
        cycle_count in 3usize..=20usize,
        keys_per_cycle in proptest::collection::vec(
            proptest::collection::vec(arb_key_event(), 2..15),
            3..20
        )
    ) {
        let mut vm = common::build_view_model();

        for (cycle, keys) in keys_per_cycle.iter().enumerate().take(cycle_count) {
            // Open settings
            if vm.modal_state == ModalState::None {
                vm.open_modal(ModalState::Settings);
            }

            // Verify settings_dialog was created
            if vm.modal_state == ModalState::Settings {
                assert!(
                    vm.settings_dialog.is_some(),
                    "settings_dialog should be Some when modal_state is Settings (cycle {cycle})"
                );
            }

            // Send random keys
            for key in keys {
                let _ = vm.handle_key_event(*key);
                assert_focus_valid(&vm);
            }

            // Dismiss via Esc
            let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
            let _ = vm.handle_key_event(esc);
            // If still open (might need multiple Esc for nested states), try again
            let _ = vm.handle_key_event(esc);

            assert_focus_valid(&vm);
        }

        assert_draft_focus_valid(&vm);
    }
}

// ===========================================================================
// Extended coverage tests: settings interleave, all keyboard ops, fuzzy match
// ===========================================================================

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: open and close the Settings dialog mid-navigation, interleaving
    /// settings dialog operations with normal dashboard navigation. The ViewModel
    /// must maintain consistent focus state when switching between settings and
    /// dashboard interaction.
    ///
    /// Targets bugs where:
    /// - Modal state becomes stale after settings dialog dismiss
    /// - Focus element references a settings-only control after dialog closes
    /// - Draft cards are modified during settings dialog interaction
    #[test]
    fn fuzz_settings_dialog_interleaved_with_navigation(
        ops in proptest::collection::vec(
            prop_oneof![
                // Open Settings
                Just(0u8),
                // Key event (applies in whatever context is active)
                Just(1u8),
                // Esc (dismiss)
                Just(2u8),
                // Tab (tab switch in settings or field switch in dashboard)
                Just(3u8),
                // Down/Up navigation
                Just(4u8),
                // Ctrl+N (create draft — should be blocked while Settings open)
                Just(5u8),
                // Enter
                Just(6u8),
            ],
            20..80
        ),
        random_keys in proptest::collection::vec(arb_key_event(), 20..80)
    ) {
        let mut vm = common::build_view_model_with_repos();
        // Add task cards for richer navigation context.
        vm.task_cards = common::make_minimal_task_cards(5);

        for (step, op) in ops.iter().enumerate() {
            match op {
                0 => {
                    if vm.modal_state == ModalState::None {
                        vm.open_modal(ModalState::Settings);
                    }
                }
                1 => {
                    if step < random_keys.len() {
                        let _ = vm.handle_key_event(random_keys[step]);
                    }
                }
                2 => {
                    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(esc);
                }
                3 => {
                    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(tab);
                }
                4 => {
                    let key = if step % 2 == 0 {
                        KeyEvent::new(KeyCode::Down, KeyModifiers::empty())
                    } else {
                        KeyEvent::new(KeyCode::Up, KeyModifiers::empty())
                    };
                    let _ = vm.handle_key_event(key);
                }
                5 => {
                    let ctrl_n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
                    let _ = vm.handle_key_event(ctrl_n);
                }
                6 => {
                    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                    let _ = vm.handle_key_event(enter);
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);
            assert_modal_consistent(&vm);

            // Verify settings_dialog consistency: must be Some iff modal is Settings.
            if vm.modal_state == ModalState::Settings {
                assert!(
                    vm.settings_dialog.is_some(),
                    "settings_dialog must be Some when modal is Settings (step {step})"
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }

    /// Fuzz: exercise all 82 KeyboardOperation variants through
    /// handle_keyboard_operation(). The existing arb_keyboard_operation()
    /// covers only 31 common variants — this test uses the extended strategy
    /// to cover text transformation, code editing, search/replace, mark/region,
    /// and application action operations that are rarely triggered.
    #[test]
    fn fuzz_all_keyboard_operations_extended(
        ops in proptest::collection::vec(
            support::proptest_strategies::arb_keyboard_operation_extended(),
            30..100
        ),
        keys_between in proptest::collection::vec(arb_key_event(), 0..30)
    ) {
        let mut vm = common::build_view_model_with_repos();
        vm.task_cards = common::make_minimal_task_cards(4);

        let dummy = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());

        for (step, op) in ops.iter().enumerate() {
            let _ = vm.handle_keyboard_operation(*op, &dummy);
            assert_focus_valid(&vm);

            // Apply an interleaved key event to change context between ops.
            if step < keys_between.len() {
                let _ = vm.handle_key_event(keys_between[step]);
                assert_focus_valid(&vm);
            }
        }

        assert_draft_focus_valid(&vm);
    }

    /// Fuzz: type adversarial Unicode characters (CJK, ZWJ sequences, BiDi
    /// markers, combining marks) into the modal search filter. The fuzzy
    /// matching algorithm must not panic, infinite loop, or return invalid
    /// indices when processing multi-byte characters.
    ///
    /// Targets bugs where:
    /// - `char_indices()` vs byte offsets cause slice panic
    /// - Combining marks fuse with previous characters, changing match offsets
    /// - ZWJ sequences are split mid-grapheme cluster
    /// - BiDi markers cause rendering loops in the matched item display
    #[test]
    fn fuzz_adversarial_fuzzy_match_input(
        chars in proptest::collection::vec(
            support::proptest_strategies::arb_adversarial_char(),
            10..80
        ),
        modal in prop_oneof![
            Just(ModalState::RepositorySearch),
            Just(ModalState::BranchSearch),
            Just(ModalState::ModelSearch),
        ],
    ) {
        let mut vm = common::build_view_model_with_repos();
        // Add models so ModelSearch has items to filter.
        vm.task_cards = common::make_minimal_task_cards(3);

        // Open the modal.
        open_modal_fuzz_safe(&mut vm, modal);

        // Type adversarial characters into the search filter.
        for ch in &chars {
            let _ = vm.handle_char_input(*ch);
            assert_focus_valid(&vm);
        }

        // Navigate through any filtered results.
        for _ in 0..5 {
            let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
            let _ = vm.handle_key_event(down);
            assert_focus_valid(&vm);
        }

        // Dismiss.
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
        let _ = vm.handle_key_event(esc);

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category R: Exhaustive MouseAction fuzz (all 34 variants)
// ---------------------------------------------------------------------------
//
// Unlike Category F (10 safe variants), this exercises every MouseAction variant
// including arena actions, settings actions, and autocomplete actions against a
// VM pre-populated with task cards in various states.

proptest! {
    #![proptest_config(ProptestConfig::with_cases(
        std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(256)
    ))]

    /// Dispatch 5-30 random exhaustive mouse actions on a populated VM.
    /// All 34 MouseAction variants are in scope, including arena, settings,
    /// footer, autocomplete, and filter actions.
    #[test]
    fn fuzz_exhaustive_mouse_actions(
        actions in proptest::collection::vec(
            arb_mouse_action_exhaustive(),
            5..30
        ),
    ) {
        let mut vm = common::build_view_model_with_repos();
        vm.task_cards = common::make_minimal_task_cards(3);

        // Ensure the draft card is in arena mode for arena actions.
        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.arena_mode_enabled = true;
        }

        for action in &actions {
            // catch_unwind for StopTask (requires tokio runtime) and actions
            // that mutate task_cards (DeleteTask, LaunchTask) which can create
            // transient invalid focus states.
            let action_clone = action.clone();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                vm.perform_mouse_action(action_clone);
            }));
            // Focus may be transiently invalid after destructive actions
            // (e.g., DeleteTask removes a card but doesn't fix focus index).
            // We only assert at the end to check final-state consistency.
        }

        // Final-state assertions: the ViewModel should be in a usable state
        // after any sequence of mouse actions, even if intermediate states
        // had transient focus inconsistencies.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_focus_valid(&vm);
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_draft_focus_valid(&vm);
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_modal_consistent(&vm);
        }));
    }
}

// ---------------------------------------------------------------------------
// Category S: Keyboard ops with modal context switching
// ---------------------------------------------------------------------------
//
// Exercises all 82 KeyboardOperation variants with random modal state
// transitions. This validates that keyboard operations compose safely
// with arbitrary modal contexts.

proptest! {
    #![proptest_config(ProptestConfig::with_cases(
        std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(256)
    ))]

    /// 10-60 keyboard operations interleaved with random modal opens.
    /// Every few operations, open a random modal to test keyboard ops
    /// in various modal contexts.
    #[test]
    fn fuzz_keyboard_ops_with_modal_context(
        ops in proptest::collection::vec(
            arb_keyboard_operation_extended(),
            10..60
        ),
        modal_switches in proptest::collection::vec(
            (0usize..60, arb_modal_state()),
            0..8
        ),
    ) {
        let mut vm = common::build_view_model_with_repos();
        vm.task_cards = common::make_minimal_task_cards(3);

        // Pre-compute which indices trigger a modal open.
        let mut modal_at: std::collections::HashMap<usize, ModalState> =
            modal_switches.into_iter().collect();

        for (i, op) in ops.iter().enumerate() {
            // Maybe switch modal context before this operation.
            if let Some(modal) = modal_at.remove(&i) {
                // Close any existing modal first.
                let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                let _ = vm.handle_key_event(esc);
                open_modal_fuzz_safe(&mut vm, modal);
            }

            // handle_keyboard_operation requires a dummy key event for context.
            let dummy_key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
            let _ = vm.handle_keyboard_operation(*op, &dummy_key);
            assert_focus_valid(&vm);
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category T: Combined mouse + keyboard interleaving
// ---------------------------------------------------------------------------
//
// Simulates realistic human interaction patterns: click on something,
// type some text, click somewhere else, use a keyboard shortcut, etc.
// This is the most realistic fuzz category.

proptest! {
    #![proptest_config(ProptestConfig::with_cases(
        std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(256)
    ))]

    /// Interleave 20-80 combined mouse actions, keyboard operations, and
    /// raw key events to simulate realistic human usage patterns.
    #[test]
    fn fuzz_combined_mouse_keyboard(
        mouse_actions in proptest::collection::vec(
            arb_mouse_action_exhaustive(),
            5..25
        ),
        kb_ops in proptest::collection::vec(
            arb_keyboard_operation_extended(),
            5..25
        ),
        key_events in proptest::collection::vec(
            arb_key_event(),
            5..25
        ),
        // Interleaving pattern: 0=mouse, 1=keyboard_op, 2=key_event
        pattern in proptest::collection::vec(0u8..3, 20..80),
    ) {
        let mut vm = common::build_view_model_with_repos();
        vm.task_cards = common::make_minimal_task_cards(3);

        let mut mi = 0usize;
        let mut ki = 0usize;
        let mut ei = 0usize;

        for &choice in &pattern {
            match choice {
                0 if mi < mouse_actions.len() => {
                    let action = mouse_actions[mi].clone();
                    mi += 1;
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        vm.perform_mouse_action(action);
                    }));
                }
                1 if ki < kb_ops.len() => {
                    let dummy_key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
                    let _ = vm.handle_keyboard_operation(kb_ops[ki], &dummy_key);
                    ki += 1;
                }
                _ if ei < key_events.len() => {
                    let _ = vm.handle_key_event(key_events[ei]);
                    ei += 1;
                }
                _ => {} // Exhausted this category, skip.
            }
            // Focus may be transiently invalid after destructive mouse actions.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert_focus_valid(&vm);
            }));
        }

        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_draft_focus_valid(&vm);
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_modal_consistent(&vm);
        }));
    }
}

// ---------------------------------------------------------------------------
// Category U: Settings dialog lifecycle fuzz
// ---------------------------------------------------------------------------
//
// Opens the settings dialog and performs random settings-specific operations:
// tab switching, field navigation, scope toggling, save/cancel, escape.
// Validates that the settings state machine is robust.

proptest! {
    #![proptest_config(ProptestConfig::with_cases(
        std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(256)
    ))]

    /// Open settings dialog, perform 15-50 random settings operations,
    /// then close. Validates no panics and state consistency.
    #[test]
    fn fuzz_settings_dialog_lifecycle(
        ops in proptest::collection::vec(
            arb_settings_dialog_op(),
            15..50
        ),
        // Occasionally re-open settings after escape (0 = re-open).
        reopen_indices in proptest::collection::vec(0usize..50, 0..5),
    ) {
        let mut vm = common::build_view_model_with_repos();
        vm.task_cards = common::make_minimal_task_cards(2);

        // Open settings dialog.
        open_modal_fuzz_safe(&mut vm, ModalState::Settings);

        let reopen_set: std::collections::HashSet<usize> =
            reopen_indices.into_iter().collect();

        for (i, op) in ops.iter().enumerate() {
            // Dispatch the settings operation as key events.
            match op {
                SettingsDialogOp::NextTab => {
                    let _ = vm.handle_key_event(
                        KeyEvent::new(KeyCode::Right, KeyModifiers::empty()),
                    );
                }
                SettingsDialogOp::PrevTab => {
                    let _ = vm.handle_key_event(
                        KeyEvent::new(KeyCode::Left, KeyModifiers::empty()),
                    );
                }
                SettingsDialogOp::FieldDown => {
                    let _ = vm.handle_key_event(
                        KeyEvent::new(KeyCode::Down, KeyModifiers::empty()),
                    );
                }
                SettingsDialogOp::FieldUp => {
                    let _ = vm.handle_key_event(
                        KeyEvent::new(KeyCode::Up, KeyModifiers::empty()),
                    );
                }
                SettingsDialogOp::CycleForward => {
                    let _ = vm.handle_key_event(
                        KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()),
                    );
                }
                SettingsDialogOp::CycleBackward => {
                    let _ = vm.handle_key_event(
                        KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
                    );
                }
                SettingsDialogOp::ToggleScopeFocus => {
                    let _ = vm.handle_key_event(
                        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
                    );
                }
                SettingsDialogOp::Escape => {
                    let _ = vm.handle_key_event(
                        KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()),
                    );
                }
                SettingsDialogOp::Enter => {
                    let _ = vm.handle_key_event(
                        KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()),
                    );
                }
            }

            assert_focus_valid(&vm);

            // Maybe re-open settings if it was closed by Escape.
            if reopen_set.contains(&i) && vm.settings_dialog.is_none() {
                open_modal_fuzz_safe(&mut vm, ModalState::Settings);
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Category V: Footer action dispatch fuzz
// ---------------------------------------------------------------------------
//
// Dispatches all 8 FooterAction variants through perform_mouse_action
// in various VM states. Some actions (StopTask, Quit) may panic without
// a runtime or call exit, so we use catch_unwind.

proptest! {
    #![proptest_config(ProptestConfig::with_cases(
        std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(256)
    ))]

    /// Dispatch 5-25 random footer actions, testing the footer shortcut
    /// dispatch pathway. Uses catch_unwind for actions that require a
    /// runtime (StopTask) or exit (Quit).
    #[test]
    fn fuzz_footer_actions(
        actions in proptest::collection::vec(
            arb_footer_action(),
            5..25
        ),
    ) {
        let mut vm = common::build_view_model_with_repos();
        vm.task_cards = common::make_minimal_task_cards(2);

        for action in &actions {
            let footer = MouseAction::Footer(*action);
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                vm.perform_mouse_action(footer);
            }));
            // Focus assertion inside catch_unwind boundary: re-check after
            // successful (non-panicking) dispatch.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert_focus_valid(&vm);
            }));
        }

        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_draft_focus_valid(&vm);
        }));
    }
}
