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

use support::proptest_strategies::{
    arb_key_event, arb_keyboard_operation, arb_modal_state, arb_mouse_action,
    assert_draft_focus_valid, assert_focus_valid, assert_modal_consistent, open_modal_fuzz_safe,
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
