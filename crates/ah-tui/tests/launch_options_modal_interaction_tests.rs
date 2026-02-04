// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for Launch Options modal interaction handling (keyboard and mouse)
//!
//! This comprehensive test suite verifies the Launch Options modal's interaction behavior:
//!
//! ## Keyboard Interactions
//! - **Enter key**: Saves changes and closes the modal, restoring focus to TaskDescription
//! - **Space key**: Toggles boolean options and opens enum selection popups
//! - **Esc key**: Discards changes and restores the original configuration before closing
//!
//! ## Mouse Interactions
//! - **Click action buttons**: Launch with selected options
//! - **Click "Esc Cancel"**: Same behavior as pressing Esc key
//!
//! ## Test Coverage
//! 1. Basic save functionality (Enter key and mouse click)
//! 2. Basic cancel functionality (Esc key and mouse click)
//! 3. Config restoration when no prior config exists
//! 4. Persistence of saved changes across modal reopenings
//! 5. State integrity with multiple ESC presses
//! 6. Focus restoration after applying changes
//! 7. Interchangeability of keyboard and mouse inputs
//! 8. Space key toggling of boolean options
//! 9. Enter key behavior in enum popups
//!
//! All tests follow the project's testing guidelines:
//! - Each test creates a unique log file for full output capture
//! - Minimal console output on success to preserve AI context windows
//! - Log path printed on completion for debugging when needed

mod common;

use ah_tui::view_model::agents_selector_model::{
    AdvancedLaunchOptions, LaunchOptionsColumn, MouseAction,
};
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{DashboardFocusState, ModalState, Msg};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::io::Write;

/// Verifies Esc discards modal changes and restores original config.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_esc_key_discards_changes_and_restores_original() {
    let (mut log, log_path) = common::create_test_log("launch_options_esc_discards");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Set initial config values
    let original_config = AdvancedLaunchOptions {
        allow_egress: true,
        allow_containers: false,
        timeout: "600s".to_string(),
        ..Default::default()
    };

    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
        card.advanced_options = Some(original_config.clone());
    }

    writeln!(
        log,
        "Original config: allow_egress={}, allow_containers={}, timeout={}",
        original_config.allow_egress, original_config.allow_containers, original_config.timeout
    )
    .expect("write log");

    // Open launch options modal
    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Modify config values (these should be discarded)
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.allow_egress = false;
            view_model.config.allow_containers = true;
            view_model.config.timeout = "999s".to_string();

            writeln!(
                log,
                "Modified config (to be discarded): allow_egress={}, allow_containers={}, timeout={}",
                view_model.config.allow_egress, view_model.config.allow_containers, view_model.config.timeout
            )
            .expect("write log");
        }
    }

    // Press ESC to discard changes
    let esc_key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    let handled = vm.handle_key_event(esc_key);

    writeln!(
        log,
        "ESC handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(handled, "ESC should be handled (log: {log_hint})");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should be closed (log: {log_hint})"
    );

    // Verify original config was restored
    let restored_config = vm.draft_cards[0]
        .advanced_options
        .as_ref()
        .expect("Advanced options should be set");

    assert!(
        restored_config.allow_egress,
        "allow_egress should be restored to original value (log: {log_hint})"
    );
    assert!(
        !restored_config.allow_containers,
        "allow_containers should be restored to original value (log: {log_hint})"
    );
    assert_eq!(
        restored_config.timeout, "600s",
        "timeout should be restored to original value (log: {log_hint})"
    );

    writeln!(
        log,
        "Verified restored config: allow_egress={}, allow_containers={}, timeout={}",
        restored_config.allow_egress, restored_config.allow_containers, restored_config.timeout
    )
    .expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies Esc restores default config when no prior config existed.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_esc_key_with_no_prior_config() {
    let (mut log, log_path) = common::create_test_log("launch_options_esc_no_prior_config");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: No initial config (advanced_options = None)
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
        card.advanced_options = None; // Explicitly set to None
    }

    writeln!(log, "Initial config: None").expect("write log");

    // Open launch options modal
    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Modify config values
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.allow_egress = true;
            view_model.config.timeout = "300s".to_string();

            writeln!(
                log,
                "Modified config: allow_egress={}, timeout={}",
                view_model.config.allow_egress, view_model.config.timeout
            )
            .expect("write log");
        }
    }

    // Press ESC to discard changes
    let esc_key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    let handled = vm.handle_key_event(esc_key);

    writeln!(
        log,
        "ESC handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(handled, "ESC should be handled (log: {log_hint})");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should be closed (log: {log_hint})"
    );

    // Verify original config (default) was restored
    let restored_config = vm.draft_cards[0]
        .advanced_options
        .as_ref()
        .expect("Advanced options should be set to original/default");

    // The original config should be the default values, not the modified ones
    assert_eq!(
        restored_config.allow_egress,
        AdvancedLaunchOptions::default().allow_egress,
        "allow_egress should be restored to default (log: {log_hint})"
    );
    assert_eq!(
        restored_config.timeout,
        AdvancedLaunchOptions::default().timeout,
        "timeout should be restored to default (log: {log_hint})"
    );

    writeln!(
        log,
        "Verified restored config matches default: allow_egress={}, timeout={}",
        restored_config.allow_egress, restored_config.timeout
    )
    .expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies Enter saves changes that persist when modal reopens.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_enter_key_followed_by_reopening_modal_shows_saved_changes() {
    let (mut log, log_path) = common::create_test_log("launch_options_enter_key_persists");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();

    // First: Open modal and make changes
    vm.open_launch_options_modal(draft_id.clone());
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.allow_egress = true;
            view_model.config.timeout = "42s".to_string();
        }
    }

    // Press Enter to save
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    vm.handle_key_event(enter_key);

    writeln!(log, "Saved changes with Enter key").expect("write log");

    // Reopen the modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }
    vm.open_launch_options_modal(draft_id);

    writeln!(log, "Reopened modal").expect("write log");

    // Verify the modal shows the saved changes
    if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            assert!(
                view_model.config.allow_egress,
                "Modal should show previously saved value (log: {log_hint})"
            );
            assert_eq!(
                view_model.config.timeout, "42s",
                "Modal should show previously saved timeout value (log: {log_hint})"
            );

            writeln!(
                log,
                "Verified modal config shows saved values: allow_egress={}, timeout={}",
                view_model.config.allow_egress, view_model.config.timeout
            )
            .expect("write log");
        }
    }

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies multiple Esc presses do not corrupt config state.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_multiple_esc_presses_dont_corrupt_state() {
    let (mut log, log_path) = common::create_test_log("launch_options_multiple_esc");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup initial config
    let original_config = AdvancedLaunchOptions {
        allow_egress: true,
        timeout: "100s".to_string(),
        ..Default::default()
    };

    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
        card.advanced_options = Some(original_config.clone());
    }

    let draft_id = vm.draft_cards[0].id.clone();

    // Open modal and modify
    vm.open_launch_options_modal(draft_id);
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.allow_egress = false;
            view_model.config.timeout = "999s".to_string();
        }
    }

    writeln!(log, "Modified config to different values").expect("write log");

    // Press ESC once
    let esc_key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    vm.handle_key_event(esc_key);

    writeln!(log, "Pressed ESC first time").expect("write log");

    // Press ESC again (should be a no-op since modal is already closed)
    let esc_key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    vm.handle_key_event(esc_key);

    writeln!(log, "Pressed ESC second time").expect("write log");

    // Verify config is still the original value
    let config = vm.draft_cards[0].advanced_options.as_ref().expect("Config should exist");

    assert!(
        config.allow_egress,
        "allow_egress should remain at original value after multiple ESC presses (log: {log_hint})"
    );
    assert_eq!(
        config.timeout, "100s",
        "timeout should remain at original value after multiple ESC presses (log: {log_hint})"
    );

    writeln!(
        log,
        "Verified config is still original: allow_egress={}, timeout={}",
        config.allow_egress, config.timeout
    )
    .expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies focus returns to TaskDescription after Enter key.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_focus_restoration_after_enter_key() {
    let (mut log, log_path) = common::create_test_log("launch_options_focus_after_enter");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();

    // Open modal
    vm.open_launch_options_modal(draft_id);

    writeln!(log, "Opened modal").expect("write log");

    // Press Enter to apply
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    vm.handle_key_event(enter_key);

    writeln!(log, "Pressed Enter key").expect("write log");

    // Verify focus is restored to TaskDescription (as per PRD)
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::DraftTask(0),
        "Global focus should remain on draft task (log: {log_hint})"
    );
    assert_eq!(
        vm.draft_cards[0].focus_element,
        CardFocusElement::TaskDescription,
        "Card focus should return to TaskDescription after Enter key (log: {log_hint})"
    );

    writeln!(
        log,
        "Verified focus: global={:?}, card={:?}",
        vm.focus_element, vm.draft_cards[0].focus_element
    )
    .expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies mouse click on Apply saves changes and closes modal.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_mouse_click_apply_saves_changes() {
    let (mut log, log_path) = common::create_test_log("launch_options_mouse_apply");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Modify some config values
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.allow_egress = true;
            view_model.config.timeout = "300s".to_string();

            writeln!(
                log,
                "Modified config: allow_egress={}, timeout={}",
                view_model.config.allow_egress, view_model.config.timeout
            )
            .expect("write log");
        }
    }

    // Simulate mouse click on "Apply" area
    vm.perform_mouse_action(MouseAction::ModalApplyChanges);

    writeln!(log, "Clicked Apply with mouse").expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should be closed (log: {log_hint})"
    );

    // Verify changes were saved to the draft card
    let saved_config = vm.draft_cards[0]
        .advanced_options
        .as_ref()
        .expect("Advanced options should be set");

    assert!(
        saved_config.allow_egress,
        "allow_egress should be saved (log: {log_hint})"
    );
    assert_eq!(
        saved_config.timeout, "300s",
        "timeout should be saved (log: {log_hint})"
    );

    writeln!(
        log,
        "Verified saved config: allow_egress={}, timeout={}",
        saved_config.allow_egress, saved_config.timeout
    )
    .expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies mouse click on Cancel discards changes and restores config.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_mouse_click_cancel_discards_changes() {
    let (mut log, log_path) = common::create_test_log("launch_options_mouse_cancel");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Set initial config values
    let original_config = AdvancedLaunchOptions {
        allow_egress: true,
        timeout: "600s".to_string(),
        ..Default::default()
    };

    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
        card.advanced_options = Some(original_config.clone());
    }

    writeln!(
        log,
        "Original config: allow_egress={}, timeout={}",
        original_config.allow_egress, original_config.timeout
    )
    .expect("write log");

    // Open launch options modal
    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Modify config values (these should be discarded)
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.allow_egress = false;
            view_model.config.timeout = "999s".to_string();

            writeln!(
                log,
                "Modified config (to be discarded): allow_egress={}, timeout={}",
                view_model.config.allow_egress, view_model.config.timeout
            )
            .expect("write log");
        }
    }

    // Simulate mouse click on "Cancel" area
    vm.perform_mouse_action(MouseAction::ModalCancelChanges);

    writeln!(log, "Clicked Cancel with mouse").expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should be closed (log: {log_hint})"
    );

    // Verify original config was restored
    let restored_config = vm.draft_cards[0]
        .advanced_options
        .as_ref()
        .expect("Advanced options should be set");

    assert!(
        restored_config.allow_egress,
        "allow_egress should be restored to original value (log: {log_hint})"
    );
    assert_eq!(
        restored_config.timeout, "600s",
        "timeout should be restored to original value (log: {log_hint})"
    );

    writeln!(
        log,
        "Verified restored config: allow_egress={}, timeout={}",
        restored_config.allow_egress, restored_config.timeout
    )
    .expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies mouse and keyboard inputs are interchangeable for modal actions.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_mouse_click_and_keyboard_interchangeable() {
    let (mut log, log_path) = common::create_test_log("launch_options_mouse_keyboard_mix");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();

    // Test 1: Use mouse to apply
    vm.open_launch_options_modal(draft_id.clone());
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.allow_egress = true;
        }
    }
    vm.perform_mouse_action(MouseAction::ModalApplyChanges);
    assert!(
        vm.draft_cards[0].advanced_options.as_ref().unwrap().allow_egress,
        "Mouse apply should work (log: {log_hint})"
    );

    writeln!(log, "Test 1: Mouse apply works").expect("write log");

    // Test 2: Use keyboard to cancel
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }
    vm.open_launch_options_modal(draft_id.clone());
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.allow_egress = false; // Try to change it back
        }
    }
    let esc_key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    vm.handle_key_event(esc_key);
    assert!(
        vm.draft_cards[0].advanced_options.as_ref().unwrap().allow_egress,
        "Keyboard cancel should restore previous value (log: {log_hint})"
    );

    writeln!(log, "Test 2: Keyboard cancel works").expect("write log");

    // Test 3: Use keyboard to apply
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }
    vm.open_launch_options_modal(draft_id.clone());
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.allow_containers = true;
        }
    }
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    vm.handle_key_event(enter_key);
    assert!(
        vm.draft_cards[0].advanced_options.as_ref().unwrap().allow_containers,
        "Keyboard apply should work (log: {log_hint})"
    );

    writeln!(log, "Test 3: Keyboard apply works").expect("write log");

    // Test 4: Use mouse to cancel
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }
    vm.open_launch_options_modal(draft_id);
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.allow_containers = false; // Try to change it back
        }
    }
    vm.perform_mouse_action(MouseAction::ModalCancelChanges);
    assert!(
        vm.draft_cards[0].advanced_options.as_ref().unwrap().allow_containers,
        "Mouse cancel should restore previous value (log: {log_hint})"
    );

    writeln!(log, "Test 4: Mouse cancel works").expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies split launch shortcuts restore focus to TaskDescription.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_split_launch_shortcut_restores_focus_to_task_description() {
    let (mut log, log_path) =
        common::create_test_log("launch_options_split_shortcut_focus_restore");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Set focus on advanced options button to open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
        // Add some description text
        card.description.insert_str("Test task description");
    }

    writeln!(
        log,
        "Initial focus: {:?}, card focus: {:?}",
        vm.focus_element, vm.draft_cards[0].focus_element
    )
    .expect("write log");

    // Open launch options modal
    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Test each split launch shortcut key
    let test_cases = vec![
        ('t', "Launch in new tab (t)"),
        ('s', "Launch in split view (s)"),
        ('h', "Launch in horizontal split (h)"),
        ('v', "Launch in vertical split (v)"),
        ('T', "Launch in new tab and focus (T)"),
        ('S', "Launch in split view and focus (S)"),
        ('H', "Launch in horizontal split and focus (H)"),
        ('V', "Launch in vertical split and focus (V)"),
    ];

    for (key_char, option_name) in test_cases {
        writeln!(
            log,
            "\nTesting shortcut key: '{}' ({})",
            key_char, option_name
        )
        .expect("write log");

        // Reset focus to advanced options button
        vm.focus_element = DashboardFocusState::DraftTask(0);
        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.focus_element = CardFocusElement::AdvancedOptionsButton;
        }

        // Reopen launch options modal
        let draft_id = vm.draft_cards[0].id.clone();
        vm.open_launch_options_modal(draft_id);
        assert_eq!(
            vm.modal_state,
            ModalState::LaunchOptions,
            "Modal should be open for key '{}' (log: {log_hint})",
            key_char
        );

        // Press the shortcut key
        let key_event = KeyEvent::new(KeyCode::Char(key_char), KeyModifiers::empty());
        let handled = vm.handle_key_event(key_event);

        writeln!(
            log,
            "Key '{}' handled: {}, modal_state: {:?}, focus: {:?}, card_focus: {:?}",
            key_char,
            handled,
            vm.modal_state,
            vm.focus_element,
            vm.draft_cards.first().map(|c| c.focus_element)
        )
        .expect("write log");

        assert!(
            handled,
            "Key '{}' should be handled (log: {log_hint})",
            key_char
        );
        assert_eq!(
            vm.modal_state,
            ModalState::None,
            "Modal should be closed after key '{}' (log: {log_hint})",
            key_char
        );

        // Verify focus is restored to TaskDescription, not advanced options button
        assert_eq!(
            vm.focus_element,
            DashboardFocusState::DraftTask(0),
            "Global focus should be on draft task 0 after key '{}' (log: {log_hint})",
            key_char
        );
        assert_eq!(
            vm.draft_cards[0].focus_element,
            CardFocusElement::TaskDescription,
            "Card focus should return to TaskDescription after key '{}', not advanced options button (log: {log_hint})",
            key_char
        );

        writeln!(
            log,
            "✓ Focus correctly restored to TaskDescription for key '{}'",
            key_char
        )
        .expect("write log");
    }

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies Space key toggles boolean options in launch modal.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_space_key_toggles_boolean_options() {
    let (mut log, log_path) = common::create_test_log("launch_options_space_toggle");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Get initial boolean value
    let initial_allow_egress = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.config.allow_egress
        } else {
            false
        }
    } else {
        false
    };

    writeln!(log, "Initial allow_egress value: {}", initial_allow_egress).expect("write log");

    // Navigate to the allow_egress option (index 5)
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 5; // allow_egress option
            view_model.active_column = LaunchOptionsColumn::Options;
        }
    }

    writeln!(log, "Navigated to allow_egress option (index 5)").expect("write log");

    // Press Space key to toggle the boolean value
    let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    let handled = vm.handle_key_event(space_key);

    writeln!(
        log,
        "Space key handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(handled, "Space key should be handled (log: {log_hint})");
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should still be open after Space (log: {log_hint})"
    );

    // Verify the boolean value was toggled
    if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            let new_value = view_model.config.allow_egress;
            writeln!(
                log,
                "After Space key - allow_egress: {} (was {})",
                new_value, initial_allow_egress
            )
            .expect("write log");

            assert_eq!(
                new_value, !initial_allow_egress,
                "allow_egress should be toggled (log: {log_hint})"
            );
        }
    }

    // Toggle it back with Space
    let space_key2 = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    let handled2 = vm.handle_key_event(space_key2);

    assert!(
        handled2,
        "Second Space key should be handled (log: {log_hint})"
    );

    // Verify it toggled back
    if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            let final_value = view_model.config.allow_egress;
            writeln!(
                log,
                "After second Space key - allow_egress: {}",
                final_value
            )
            .expect("write log");

            assert_eq!(
                final_value, initial_allow_egress,
                "allow_egress should be toggled back to original (log: {log_hint})"
            );
        }
    }

    writeln!(log, "✓ Space key successfully toggles boolean values").expect("write log");
    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies Enter key saves changes and closes modal like 'A' key.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_enter_key_saves_and_closes_like_a_key() {
    let (mut log, log_path) = common::create_test_log("launch_options_enter_saves");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Modify some config values using Space key to toggle
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 5; // allow_egress
            view_model.active_column = LaunchOptionsColumn::Options;
        }
    }

    // Press Space to toggle allow_egress to true
    let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    vm.handle_key_event(space_key);

    writeln!(log, "Toggled allow_egress with Space key").expect("write log");

    // Verify the modal is still open after Space
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should still be open after Space key (log: {log_hint})"
    );

    // Now press Enter to save and close
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled = vm.handle_key_event(enter_key);

    writeln!(
        log,
        "Enter key handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(handled, "Enter key should be handled (log: {log_hint})");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should be closed after Enter key (log: {log_hint})"
    );

    // Verify changes were saved to the draft card
    let saved_config = vm.draft_cards[0]
        .advanced_options
        .as_ref()
        .expect("Advanced options should be set");

    assert!(
        saved_config.allow_egress,
        "allow_egress should be saved as true (log: {log_hint})"
    );

    writeln!(
        log,
        "Verified saved config: allow_egress={}",
        saved_config.allow_egress
    )
    .expect("write log");

    // Verify focus restored to TaskDescription
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::DraftTask(0),
        "Focus should return to draft task (log: {log_hint})"
    );

    if let Some(card) = vm.draft_cards.first() {
        assert_eq!(
            card.focus_element,
            CardFocusElement::TaskDescription,
            "Card focus should return to TaskDescription (log: {log_hint})"
        );
    }

    writeln!(log, "✓ Enter key works like 'A' key - saves and closes").expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies Tab cycles through Options, Actions, and Settings columns.
#[test]
#[allow(clippy::disallowed_methods)]
fn mouse_scroll_does_not_move_dashboard_focus_with_launch_options_open() {
    let (mut log, log_path) =
        common::create_test_log("launch_options_mouse_scroll_no_background_focus_change");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: focus the first draft card and its AdvancedOptions button,
    // then open the LaunchOptions modal from that card.
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Launch options modal should be open (log: {log_hint})",
    );

    let initial_focus = vm.focus_element;
    writeln!(
        log,
        "Initial focus before scroll: {:?} (modal_state: {:?})",
        initial_focus, vm.modal_state
    )
    .expect("write log");

    // Scroll while the modal is open. Previously this would also change the
    // dashboard focus via hierarchical navigation; now it should be confined
    // to the modal only and not move the background task selection.
    vm.update(Msg::MouseScrollDown { column: 0, row: 0 }).unwrap();
    vm.update(Msg::MouseScrollUp { column: 0, row: 0 }).unwrap();

    writeln!(
        log,
        "Focus after scroll: {:?} (modal_state: {:?})",
        vm.focus_element, vm.modal_state
    )
    .expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should remain open after scroll (log: {log_hint})",
    );
    assert_eq!(
        vm.focus_element, initial_focus,
        "Dashboard focus should not change when scrolling with LaunchOptions modal open (log: {log_hint})",
    );

    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

#[test]
#[allow(clippy::disallowed_methods)]
fn arrow_keys_do_not_move_dashboard_focus_with_launch_options_open() {
    let (mut log, log_path) =
        common::create_test_log("launch_options_arrow_keys_no_background_focus_change");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Focus the first draft card and its AdvancedOptions button, then open the
    // LaunchOptions modal from that card.
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Launch options modal should be open (log: {log_hint})",
    );

    let initial_focus = vm.focus_element;
    writeln!(
        log,
        "Initial focus before arrow keys: {:?} (modal_state: {:?})",
        initial_focus, vm.modal_state
    )
    .expect("write log");

    // Send Up/Down arrow keys while the modal is open. These keys should be
    // handled entirely by the modal's navigation logic and must not change the
    // underlying dashboard focus.
    let down_key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
    let up_key = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());

    let _ = vm.handle_key_event(down_key);
    let _ = vm.handle_key_event(up_key);

    writeln!(
        log,
        "Focus after arrow keys: {:?} (modal_state: {:?})",
        vm.focus_element, vm.modal_state
    )
    .expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should remain open after arrow keys (log: {log_hint})",
    );
    assert_eq!(
        vm.focus_element, initial_focus,
        "Dashboard focus should not change when using Up/Down arrows with LaunchOptions modal open (log: {log_hint})",
    );

    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

#[test]
#[allow(clippy::disallowed_methods)]
fn test_tab_navigation_includes_settings_button() {
    let (mut log, log_path) = common::create_test_log("launch_options_tab_navigation");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Set initial config values
    let original_config = AdvancedLaunchOptions {
        allow_egress: true,
        allow_containers: false,
        ..Default::default()
    };

    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
        card.advanced_options = Some(original_config.clone());
    }

    // Open launch options modal
    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Get the modal view model
    let modal = vm.active_modal.as_ref().unwrap();
    let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type else {
        panic!("Expected LaunchOptions modal");
    };

    // Initially should be on Options column
    assert_eq!(
        view_model.active_column,
        LaunchOptionsColumn::Options,
        "Should start on Options column (log: {log_hint})"
    );

    // Press Tab - should move to Actions column
    vm.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));
    let modal = vm.active_modal.as_ref().unwrap();
    let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type else {
        panic!("Expected LaunchOptions modal");
    };
    assert_eq!(
        view_model.active_column,
        LaunchOptionsColumn::Actions,
        "Tab should move to Actions column (log: {log_hint})"
    );

    // Press Tab again - should move to Settings column
    vm.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));
    let modal = vm.active_modal.as_ref().unwrap();
    let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type else {
        panic!("Expected LaunchOptions modal");
    };
    assert_eq!(
        view_model.active_column,
        LaunchOptionsColumn::Settings,
        "Tab should move to Settings column (log: {log_hint})"
    );

    // Press Tab again - should cycle back to Options column
    vm.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));
    let modal = vm.active_modal.as_ref().unwrap();
    let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type else {
        panic!("Expected LaunchOptions modal");
    };
    assert_eq!(
        view_model.active_column,
        LaunchOptionsColumn::Options,
        "Tab should cycle back to Options column (log: {log_hint})"
    );

    // Test Shift+Tab (BackTab) - should move from Options to Settings
    vm.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT));
    let modal = vm.active_modal.as_ref().unwrap();
    let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type else {
        panic!("Expected LaunchOptions modal");
    };
    assert_eq!(
        view_model.active_column,
        LaunchOptionsColumn::Settings,
        "BackTab should move to Settings column from Options (log: {log_hint})"
    );

    // Test Enter key activates settings button when on Settings column
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));

    // Should now have settings modal open
    assert_eq!(
        vm.modal_state,
        ModalState::Settings,
        "Enter on Settings column should open Settings modal (log: {log_hint})"
    );
}

/// Verifies Enter on Settings column opens Settings modal.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_enter_on_settings_column_opens_settings_modal() {
    let (_log, log_path) = common::create_test_log("enter_on_settings_opens_modal");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Set initial config values
    let original_config = AdvancedLaunchOptions {
        allow_egress: true,
        allow_containers: false,
        ..Default::default()
    };

    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
        card.advanced_options = Some(original_config.clone());
    }

    // Open launch options modal
    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    // Navigate to Settings column using Tab
    vm.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())); // Options -> Actions
    vm.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())); // Actions -> Settings

    // Verify we're on Settings column
    let modal = vm.active_modal.as_ref().unwrap();
    let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type else {
        panic!("Expected LaunchOptions modal");
    };
    assert_eq!(
        view_model.active_column,
        LaunchOptionsColumn::Settings,
        "Should be on Settings column (log: {log_hint})"
    );

    // Press Enter - should open Settings modal
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));

    // Verify Settings modal is now open
    assert_eq!(
        vm.modal_state,
        ModalState::Settings,
        "Settings modal should be open after Enter on Settings column (log: {log_hint})"
    );

    // Verify Settings dialog is initialized
    assert!(
        vm.settings_dialog.is_some(),
        "Settings dialog should be initialized (log: {log_hint})"
    );

    // Press Escape to close Settings modal
    vm.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));

    // Verify Settings modal is closed
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Settings modal should be closed after Escape (log: {log_hint})"
    );

    // Verify focus is restored to task description
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::DraftTask(0),
        "Global focus should be on draft task after closing settings (log: {log_hint})"
    );
    if let Some(card) = vm.draft_cards.first() {
        assert_eq!(
            card.focus_element,
            CardFocusElement::TaskDescription,
            "Card focus should be on TaskDescription after closing settings (log: {log_hint})"
        );
    }
}

/// Verifies Enter on Options column saves config and closes modal.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_enter_on_options_column_saves_and_closes_modal() {
    let (_log, log_path) = common::create_test_log("enter_on_options_saves_closes");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Set initial config values
    let original_config = AdvancedLaunchOptions {
        allow_egress: true,
        allow_containers: false,
        ..Default::default()
    };

    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
        card.advanced_options = Some(original_config.clone());
    }

    // Open launch options modal
    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    // Modify a setting
    if let Some(modal) = vm.active_modal.as_mut() {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.allow_egress = false; // Change from true to false
        }
    }

    // Press Enter while on Options column (default position)
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));

    // Verify modal is closed
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Launch options modal should be closed after Enter on Options column (log: {log_hint})"
    );

    // Verify changes were saved to draft card
    if let Some(card) = vm.draft_cards.first() {
        if let Some(saved_config) = &card.advanced_options {
            assert!(
                !saved_config.allow_egress,
                "Modified config should be saved to draft card (log: {log_hint})"
            );
        } else {
            panic!("Advanced options should be saved to draft card");
        }
    }
}

/// Verifies Enter on Actions column saves config and closes modal.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_enter_on_actions_column_saves_and_closes_modal() {
    let (_log, log_path) = common::create_test_log("enter_on_actions_saves_closes");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Set initial config values
    let original_config = AdvancedLaunchOptions {
        allow_egress: true,
        allow_containers: false,
        ..Default::default()
    };

    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
        card.advanced_options = Some(original_config.clone());
    }

    // Open launch options modal
    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    // Navigate to Actions column
    vm.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())); // Options -> Actions

    // Verify we're on Actions column
    let modal = vm.active_modal.as_ref().unwrap();
    let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type else {
        panic!("Expected LaunchOptions modal");
    };
    assert_eq!(
        view_model.active_column,
        LaunchOptionsColumn::Actions,
        "Should be on Actions column (log: {log_hint})"
    );

    // Press Enter - should save and close modal (not open Settings)
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));

    // Verify modal is closed
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Launch options modal should be closed after Enter on Actions column (log: {log_hint})"
    );

    // Verify Settings modal is NOT open
    assert_ne!(
        vm.modal_state,
        ModalState::Settings,
        "Settings modal should NOT be open after Enter on Actions column (log: {log_hint})"
    );
}

/// Verifies Settings button can be navigated to for visual highlighting.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_settings_button_visual_highlighting() {
    let (_log, log_path) = common::create_test_log("settings_button_highlighting");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Set initial config values
    let original_config = AdvancedLaunchOptions::default();

    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
        card.advanced_options = Some(original_config);
    }

    // Open launch options modal
    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);

    // Navigate to Settings column
    vm.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())); // Options -> Actions
    vm.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())); // Actions -> Settings

    // Verify we're on Settings column (this implicitly tests that the button can be navigated to)
    let modal = vm.active_modal.as_ref().unwrap();
    let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type else {
        panic!("Expected LaunchOptions modal");
    };
    assert_eq!(
        view_model.active_column,
        LaunchOptionsColumn::Settings,
        "Should be able to navigate to Settings column for highlighting (log: {log_hint})"
    );
}

/// Verifies Enter in enum popup selects value and closes popup only.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_enter_in_enum_popup_selects_value() {
    let (mut log, log_path) = common::create_test_log("launch_options_enter_in_popup");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Navigate to sandbox_profile (enum option at index 1)
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 1; // sandbox_profile
            view_model.active_column = LaunchOptionsColumn::Options;
        }
    }

    // Press Space to open the enum popup
    let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    vm.handle_key_event(space_key);

    writeln!(log, "Opened enum popup with Space key").expect("write log");

    // Verify popup is open
    let popup_open = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.inline_enum_popup.is_some()
        } else {
            false
        }
    } else {
        false
    };

    assert!(
        popup_open,
        "Enum popup should be open after Space (log: {log_hint})"
    );

    // Press Enter to select the current value in the popup
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled = vm.handle_key_event(enter_key);

    writeln!(
        log,
        "Enter key in popup handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(
        handled,
        "Enter key in popup should be handled (log: {log_hint})"
    );

    // Verify popup is closed but modal is still open
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should still be open after Enter in popup (log: {log_hint})"
    );

    let popup_still_open = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.inline_enum_popup.is_some()
        } else {
            false
        }
    } else {
        false
    };

    assert!(
        !popup_still_open,
        "Enum popup should be closed after Enter (log: {log_hint})"
    );

    writeln!(
        log,
        "✓ Enter in enum popup selects value and closes popup only"
    )
    .expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies Space on Agent UI Style opens enum popup, not boolean toggle.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_space_on_agent_ui_style_opens_enum_popup() {
    let (mut log, log_path) = common::create_test_log("launch_options_agent_ui_style_popup");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Navigate to "Agent UI Style" option (index 12)
    // Option indices in the modal (including headers):
    // 0: "Sandbox & Environment" header
    // 1: "Sandbox Profile"
    // 2: "Working Copy Mode"
    // 3: "FS Snapshots"
    // 4: "Devcontainer Path/Tag"
    // 5: "Allow Egress"
    // 6: "Allow Containers"
    // 7: "Allow VMs"
    // 8: "Allow Web Search"
    // 9: "Agent Configuration" header
    // 10: "Interactive Mode"
    // 11: "Output Format"
    // 12: "Agent UI Style" <- Target
    // 13: "Record Session"
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 12; // Agent UI Style
            view_model.active_column = LaunchOptionsColumn::Options;

            writeln!(
                log,
                "Set selected_option_index to 12 (Agent UI Style), current agent_ui_style={}",
                view_model.config.agent_ui_style
            )
            .expect("write log");
        }
    }

    // Press Space key to activate the option
    let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    let handled = vm.handle_key_event(space_key);

    writeln!(
        log,
        "Space key handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(handled, "Space key should be handled (log: {log_hint})");
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should still be open after Space (log: {log_hint})"
    );

    // Verify that an enum popup was opened (not a boolean toggle)
    let popup_info = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model
                .inline_enum_popup
                .as_ref()
                .map(|popup| (popup.options.clone(), popup.option_index))
        } else {
            None
        }
    } else {
        None
    };

    assert!(
        popup_info.is_some(),
        "Enum popup should be opened for Agent UI Style (log: {log_hint})"
    );

    let (popup_options, popup_option_index) = popup_info.unwrap();
    assert_eq!(
        popup_option_index, 12,
        "Popup should be associated with option index 12 (log: {log_hint})"
    );
    assert!(
        popup_options.contains(&"Native".to_string()),
        "Popup should contain 'Native' option (log: {log_hint})"
    );
    assert!(
        popup_options.contains(&"Agent Harbor".to_string()),
        "Popup should contain 'Agent Harbor' option (log: {log_hint})"
    );

    writeln!(log, "✓ Enum popup opened with options: {:?}", popup_options).expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies Space on Record Session toggles the boolean value.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_space_on_record_session_toggles_boolean() {
    let (mut log, log_path) = common::create_test_log("launch_options_record_session_toggle");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Get initial value for record_output
    let initial_record_output = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.config.record_output
        } else {
            false
        }
    } else {
        false
    };

    writeln!(
        log,
        "Initial record_output value: {}",
        initial_record_output
    )
    .expect("write log");

    // Navigate to "Record Session" option (index 15)
    // Note: After adding Task Executor (13) and Node.js Interpreter (14),
    // Record Session moved from index 13 to 15
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 15; // Record Session
            view_model.active_column = LaunchOptionsColumn::Options;
        }
    }

    writeln!(log, "Navigated to Record Session option (index 15)").expect("write log");

    // Press Space key to toggle the boolean value
    let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    let handled = vm.handle_key_event(space_key);

    writeln!(
        log,
        "Space key handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(handled, "Space key should be handled (log: {log_hint})");
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should still be open after Space (log: {log_hint})"
    );

    // Verify the boolean value was toggled
    let new_record_output = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.config.record_output
        } else {
            false
        }
    } else {
        false
    };

    assert_eq!(
        new_record_output, !initial_record_output,
        "record_output should be toggled from {} to {} (log: {log_hint})",
        initial_record_output, !initial_record_output
    );

    // Verify no enum popup was opened
    let popup_is_none = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.inline_enum_popup.is_none()
        } else {
            true
        }
    } else {
        true
    };

    assert!(
        popup_is_none,
        "No enum popup should be opened for boolean toggle (log: {log_hint})"
    );

    writeln!(
        log,
        "✓ Record Session toggled from {} to {}",
        initial_record_output, new_record_output
    )
    .expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies selecting Agent UI Style from enum popup updates config.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_agent_ui_style_enum_selection_updates_config() {
    let (mut log, log_path) = common::create_test_log("launch_options_agent_ui_style_selection");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Navigate to "Agent UI Style" option (index 12) and open popup
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 12;
            view_model.active_column = LaunchOptionsColumn::Options;
        }
    }

    // Press Space to open popup
    let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    vm.handle_key_event(space_key);

    writeln!(log, "Opened Agent UI Style enum popup").expect("write log");

    // Navigate to "ah" option (second option, index 1)
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            if let Some(popup) = &mut view_model.inline_enum_popup {
                popup.selected_index = 1; // "ah" is at index 1
            }
        }
    }

    writeln!(log, "Selected 'ah' option in popup").expect("write log");

    // Press Enter to confirm selection
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled = vm.handle_key_event(enter_key);

    writeln!(
        log,
        "Enter key handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(
        handled,
        "Enter key should be handled in popup (log: {log_hint})"
    );
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should still be open after selecting popup value (log: {log_hint})"
    );

    // Verify the config was updated
    let updated_ui_style = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.config.agent_ui_style.clone()
        } else {
            "unknown".to_string()
        }
    } else {
        "unknown".to_string()
    };

    assert_eq!(
        updated_ui_style, "ah",
        "agent_ui_style should be updated to 'ah' (log: {log_hint})"
    );

    // Verify popup is closed
    let popup_closed = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.inline_enum_popup.is_none()
        } else {
            true
        }
    } else {
        true
    };

    assert!(
        popup_closed,
        "Enum popup should be closed after selection (log: {log_hint})"
    );

    writeln!(
        log,
        "✓ Agent UI Style updated to '{}' and popup closed",
        updated_ui_style
    )
    .expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies all option indices map to correct config fields.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_option_index_to_config_field_mapping() {
    let (mut log, log_path) = common::create_test_log("launch_options_index_mapping");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Define test cases: (index, field_name, expected_behavior)
    // Behavior: "toggle" for boolean, "popup" for enum, "skip" for headers/non-editable
    // Note: Indices updated after adding Task Executor (13) and Node.js Interpreter (14)
    let test_cases = vec![
        (0, "Sandbox & Environment header", "skip"),
        (1, "sandbox_profile", "popup"),
        (2, "working_copy_mode", "popup"),
        (3, "fs_snapshots", "popup"),
        (4, "devcontainer_path", "skip"), // Text field, not toggle/popup
        (5, "allow_egress", "toggle"),
        (6, "allow_containers", "toggle"),
        (7, "allow_vms", "toggle"),
        (8, "allow_web_search", "toggle"),
        (9, "Agent Configuration header", "skip"),
        (10, "interactive_mode", "toggle"),
        (11, "output_format", "popup"),
        (12, "agent_ui_style", "popup"),
        (13, "task_executor", "popup"), // NEW: Task Executor engine selection
        (14, "nodejs_interpreter", "popup"), // NEW: Node.js interpreter selection
        (15, "record_output", "toggle"), // Was index 13, now 15
    ];

    for (index, field_name, expected_behavior) in test_cases {
        writeln!(
            log,
            "\nTesting index {} ({}): expected {}",
            index, field_name, expected_behavior
        )
        .expect("write log");

        // Reset popup state
        if let Some(modal) = &mut vm.active_modal {
            if let ah_tui::view_model::ModalType::LaunchOptions { view_model } =
                &mut modal.modal_type
            {
                view_model.inline_enum_popup = None;
            }
        }

        // Get initial toggle state for toggle fields
        let initial_state = if expected_behavior == "toggle" {
            if let Some(modal) = &vm.active_modal {
                if let ah_tui::view_model::ModalType::LaunchOptions { view_model } =
                    &modal.modal_type
                {
                    match index {
                        5 => Some(view_model.config.allow_egress),
                        6 => Some(view_model.config.allow_containers),
                        7 => Some(view_model.config.allow_vms),
                        8 => Some(view_model.config.allow_web_search),
                        10 => Some(view_model.config.interactive_mode),
                        15 => Some(view_model.config.record_output), // Was 13, now 15
                        _ => None,
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        // Navigate to the option
        if let Some(modal) = &mut vm.active_modal {
            if let ah_tui::view_model::ModalType::LaunchOptions { view_model } =
                &mut modal.modal_type
            {
                view_model.selected_option_index = index;
                view_model.active_column = LaunchOptionsColumn::Options;
            }
        }

        // Press Space
        let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
        vm.handle_key_event(space_key);

        // Check the result
        if let Some(modal) = &vm.active_modal {
            if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
                match expected_behavior {
                    "toggle" => {
                        // Verify boolean was toggled
                        let new_state = match index {
                            5 => view_model.config.allow_egress,
                            6 => view_model.config.allow_containers,
                            7 => view_model.config.allow_vms,
                            8 => view_model.config.allow_web_search,
                            10 => view_model.config.interactive_mode,
                            15 => view_model.config.record_output, // Was 13, now 15
                            _ => false,
                        };
                        if let Some(initial) = initial_state {
                            assert_eq!(
                                new_state, !initial,
                                "Index {} ({}) should toggle from {} to {} (log: {log_hint})",
                                index, field_name, initial, !initial
                            );
                            writeln!(log, "  ✓ Toggled from {} to {}", initial, new_state)
                                .expect("write log");
                        }
                        assert!(
                            view_model.inline_enum_popup.is_none(),
                            "Index {} ({}) should NOT open popup (log: {log_hint})",
                            index,
                            field_name
                        );
                    }
                    "popup" => {
                        // Verify popup was opened
                        assert!(
                            view_model.inline_enum_popup.is_some(),
                            "Index {} ({}) should open popup (log: {log_hint})",
                            index,
                            field_name
                        );
                        if let Some(popup) = &view_model.inline_enum_popup {
                            assert_eq!(
                                popup.option_index, index,
                                "Popup option_index should match {} (log: {log_hint})",
                                index
                            );
                            writeln!(log, "  ✓ Popup opened with options: {:?}", popup.options)
                                .expect("write log");
                        }
                    }
                    "skip" => {
                        // No action expected - just verify no crash
                        writeln!(log, "  ✓ Skipped (no action expected)").expect("write log");
                    }
                    _ => {}
                }
            }
        }
    }

    writeln!(log, "\n✓ All option index mappings verified").expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies Space on Task Executor opens enum popup with correct options.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_space_on_task_executor_opens_enum_popup() {
    let (mut log, log_path) = common::create_test_log("launch_options_task_executor_popup");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Navigate to "Task Executor" option (index 13)
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 13; // Task Executor
            view_model.active_column = LaunchOptionsColumn::Options;

            writeln!(
                log,
                "Set selected_option_index to 13 (Task Executor), current task_executor={:?}",
                view_model.config.task_executor
            )
            .expect("write log");
        }
    }

    // Press Space key to activate the option
    let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    let handled = vm.handle_key_event(space_key);

    writeln!(
        log,
        "Space key handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(handled, "Space key should be handled (log: {log_hint})");
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should still be open after Space (log: {log_hint})"
    );

    // Verify that an enum popup was opened
    let popup_info = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model
                .inline_enum_popup
                .as_ref()
                .map(|popup| (popup.options.clone(), popup.option_index))
        } else {
            None
        }
    } else {
        None
    };

    assert!(
        popup_info.is_some(),
        "Enum popup should be opened for Task Executor (log: {log_hint})"
    );

    let (popup_options, popup_option_index) = popup_info.unwrap();
    assert_eq!(
        popup_option_index, 13,
        "Popup should be associated with option index 13 (log: {log_hint})"
    );
    assert!(
        popup_options.contains(&"Native".to_string()),
        "Popup should contain 'Native' option (log: {log_hint})"
    );
    assert!(
        popup_options.contains(&"Agent Harbor".to_string()),
        "Popup should contain 'Agent Harbor' option (log: {log_hint})"
    );

    writeln!(log, "✓ Enum popup opened with options: {:?}", popup_options).expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies selecting Task Executor from enum popup updates config.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_task_executor_enum_selection_updates_config() {
    let (mut log, log_path) = common::create_test_log("launch_options_task_executor_selection");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Verify initial state is Native (default for TUI)
    let initial_task_executor = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.config.task_executor
        } else {
            ah_domain_types::TaskExecutorEngine::Native
        }
    } else {
        ah_domain_types::TaskExecutorEngine::Native
    };

    assert_eq!(
        initial_task_executor,
        ah_domain_types::TaskExecutorEngine::Native,
        "Default task executor should be Native for TUI (log: {log_hint})"
    );

    writeln!(log, "Initial task_executor: {:?}", initial_task_executor).expect("write log");

    // Navigate to "Task Executor" option (index 13) and open popup
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 13;
            view_model.active_column = LaunchOptionsColumn::Options;
        }
    }

    // Press Space to open popup
    let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    vm.handle_key_event(space_key);

    writeln!(log, "Opened Task Executor enum popup").expect("write log");

    // Navigate to "Agent Harbor" option (second option, index 1)
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            if let Some(popup) = &mut view_model.inline_enum_popup {
                popup.selected_index = 1; // "Agent Harbor" is at index 1
            }
        }
    }

    writeln!(log, "Selected 'Agent Harbor' option in popup").expect("write log");

    // Press Enter to confirm selection
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled = vm.handle_key_event(enter_key);

    writeln!(
        log,
        "Enter key handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(
        handled,
        "Enter key should be handled in popup (log: {log_hint})"
    );
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should still be open after selecting popup value (log: {log_hint})"
    );

    // Verify the config was updated
    let updated_task_executor = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.config.task_executor
        } else {
            ah_domain_types::TaskExecutorEngine::Native
        }
    } else {
        ah_domain_types::TaskExecutorEngine::Native
    };

    assert_eq!(
        updated_task_executor,
        ah_domain_types::TaskExecutorEngine::AgentHarbor,
        "task_executor should be updated to AgentHarbor (log: {log_hint})"
    );

    // Verify popup is closed
    let popup_closed = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.inline_enum_popup.is_none()
        } else {
            true
        }
    } else {
        true
    };

    assert!(
        popup_closed,
        "Enum popup should be closed after selection (log: {log_hint})"
    );

    writeln!(
        log,
        "✓ Task Executor updated to '{:?}' and popup closed",
        updated_task_executor
    )
    .expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies Space on Node.js Interpreter opens enum popup with correct options.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_space_on_nodejs_interpreter_opens_enum_popup() {
    let (mut log, log_path) = common::create_test_log("launch_options_nodejs_interpreter_popup");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Navigate to "Node.js Interpreter" option (index 14)
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 14; // Node.js Interpreter
            view_model.active_column = LaunchOptionsColumn::Options;

            writeln!(
                log,
                "Set selected_option_index to 14 (Node.js Interpreter), current nodejs_interpreter={:?}",
                view_model.config.nodejs_interpreter
            )
            .expect("write log");
        }
    }

    // Press Space key to activate the option
    let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    let handled = vm.handle_key_event(space_key);

    writeln!(
        log,
        "Space key handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(handled, "Space key should be handled (log: {log_hint})");
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should still be open after Space (log: {log_hint})"
    );

    // Verify that an enum popup was opened
    let popup_info = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model
                .inline_enum_popup
                .as_ref()
                .map(|popup| (popup.options.clone(), popup.option_index))
        } else {
            None
        }
    } else {
        None
    };

    assert!(
        popup_info.is_some(),
        "Enum popup should be opened for Node.js Interpreter (log: {log_hint})"
    );

    let (popup_options, popup_option_index) = popup_info.unwrap();
    assert_eq!(
        popup_option_index, 14,
        "Popup should be associated with option index 14 (log: {log_hint})"
    );
    assert!(
        popup_options.contains(&"Auto".to_string()),
        "Popup should contain 'Auto' option (log: {log_hint})"
    );
    assert!(
        popup_options.contains(&"Electron".to_string()),
        "Popup should contain 'Electron' option (log: {log_hint})"
    );

    writeln!(log, "✓ Enum popup opened with options: {:?}", popup_options).expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies selecting Node.js Interpreter from enum popup updates config.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_nodejs_interpreter_enum_selection_updates_config() {
    let (mut log, log_path) =
        common::create_test_log("launch_options_nodejs_interpreter_selection");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);

    writeln!(log, "Opened launch options modal").expect("write log");

    // Verify initial state is Auto (default)
    let initial_nodejs_interpreter = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.config.nodejs_interpreter.clone()
        } else {
            ah_domain_types::NodejsInterpreter::Auto
        }
    } else {
        ah_domain_types::NodejsInterpreter::Auto
    };

    assert_eq!(
        initial_nodejs_interpreter,
        ah_domain_types::NodejsInterpreter::Auto,
        "Default Node.js interpreter should be Auto (log: {log_hint})"
    );

    writeln!(
        log,
        "Initial nodejs_interpreter: {:?}",
        initial_nodejs_interpreter
    )
    .expect("write log");

    // Navigate to "Node.js Interpreter" option (index 14) and open popup
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 14;
            view_model.active_column = LaunchOptionsColumn::Options;
        }
    }

    // Press Space to open popup
    let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    vm.handle_key_event(space_key);

    writeln!(log, "Opened Node.js Interpreter enum popup").expect("write log");

    // Navigate to "Electron" option (second option, index 1)
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            if let Some(popup) = &mut view_model.inline_enum_popup {
                popup.selected_index = 1; // "Electron" is at index 1
            }
        }
    }

    writeln!(log, "Selected 'Electron' option in popup").expect("write log");

    // Press Enter to confirm selection
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled = vm.handle_key_event(enter_key);

    writeln!(
        log,
        "Enter key handled: {}, modal_state: {:?}",
        handled, vm.modal_state
    )
    .expect("write log");

    assert!(
        handled,
        "Enter key should be handled in popup (log: {log_hint})"
    );
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should still be open after selecting popup value (log: {log_hint})"
    );

    // Verify the config was updated
    let updated_nodejs_interpreter = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.config.nodejs_interpreter.clone()
        } else {
            ah_domain_types::NodejsInterpreter::Auto
        }
    } else {
        ah_domain_types::NodejsInterpreter::Auto
    };

    assert_eq!(
        updated_nodejs_interpreter,
        ah_domain_types::NodejsInterpreter::Electron,
        "nodejs_interpreter should be updated to Electron (log: {log_hint})"
    );

    // Verify popup is closed
    let popup_closed = if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.inline_enum_popup.is_none()
        } else {
            true
        }
    } else {
        true
    };

    assert!(
        popup_closed,
        "Enum popup should be closed after selection (log: {log_hint})"
    );

    writeln!(
        log,
        "✓ Node.js Interpreter updated to '{:?}' and popup closed",
        updated_nodejs_interpreter
    )
    .expect("write log");

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies Task Executor and Node.js Interpreter persist across modal reopen.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_task_executor_settings_persist_across_modal_reopen() {
    let (mut log, log_path) = common::create_test_log("launch_options_task_executor_persistence");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    let draft_id = vm.draft_cards[0].id.clone();

    // First: Open modal and change both settings
    vm.open_launch_options_modal(draft_id.clone());
    if let Some(modal) = &mut vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.config.task_executor = ah_domain_types::TaskExecutorEngine::AgentHarbor;
            view_model.config.nodejs_interpreter = ah_domain_types::NodejsInterpreter::Electron;
        }
    }

    // Press Enter to save
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    vm.handle_key_event(enter_key);

    writeln!(log, "Saved changes with Enter key").expect("write log");

    // Reopen the modal
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }
    vm.open_launch_options_modal(draft_id);

    writeln!(log, "Reopened modal").expect("write log");

    // Verify the modal shows the saved changes
    if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            assert_eq!(
                view_model.config.task_executor,
                ah_domain_types::TaskExecutorEngine::AgentHarbor,
                "Modal should show previously saved task_executor value (log: {log_hint})"
            );
            assert_eq!(
                view_model.config.nodejs_interpreter,
                ah_domain_types::NodejsInterpreter::Electron,
                "Modal should show previously saved nodejs_interpreter value (log: {log_hint})"
            );

            writeln!(
                log,
                "Verified modal config shows saved values: task_executor={:?}, nodejs_interpreter={:?}",
                view_model.config.task_executor, view_model.config.nodejs_interpreter
            )
            .expect("write log");
        }
    }

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}

/// Verifies default values for Task Executor and Node.js Interpreter.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_task_executor_default_values() {
    let (mut log, log_path) = common::create_test_log("launch_options_task_executor_defaults");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Setup: Open launch options modal with no prior config
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
        card.advanced_options = None; // No prior config
    }

    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);

    writeln!(log, "Opened launch options modal with no prior config").expect("write log");

    // Verify default values
    if let Some(modal) = &vm.active_modal {
        if let ah_tui::view_model::ModalType::LaunchOptions { view_model } = &modal.modal_type {
            // Default for TUI should be Native (direct agent execution)
            assert_eq!(
                view_model.config.task_executor,
                ah_domain_types::TaskExecutorEngine::Native,
                "Default task_executor for TUI should be Native (log: {log_hint})"
            );

            // Default for Node.js interpreter should be Auto
            assert_eq!(
                view_model.config.nodejs_interpreter,
                ah_domain_types::NodejsInterpreter::Auto,
                "Default nodejs_interpreter should be Auto (log: {log_hint})"
            );

            writeln!(
                log,
                "✓ Default values correct: task_executor={:?}, nodejs_interpreter={:?}",
                view_model.config.task_executor, view_model.config.nodejs_interpreter
            )
            .expect("write log");
        }
    }

    // Success message
    println!("✓ Test passed. See log for details (if needed): {log_hint}");
}
