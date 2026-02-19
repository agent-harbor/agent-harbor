// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Settings Dialog keyboard and mouse input handling
//!
//! These tests verify that the settings dialog properly integrates with the
//! dashboard view model's input handling system.

mod common;

use ah_tui::settings::Settings;
use ah_tui::view_model::settings_dialog::{SettingsDialogState, SettingsTab};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::io::Write;

/// Helper to create a key event for testing
fn key_event(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

/// Verifies that Ctrl+Tab and Ctrl+Shift+Tab navigate between settings dialog tabs.
#[test]
fn test_settings_dialog_keyboard_tab_navigation() {
    let (mut log, log_path) = common::create_test_log("settings_keyboard_tabs");
    let log_hint = log_path.display().to_string();

    let settings = Settings::default();
    let mut state = SettingsDialogState::new(&settings, None);

    writeln!(log, "Initial tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::General,
        "Should start on General tab (log: {log_hint})"
    );

    // Press Ctrl+Tab to move to next tab
    let handled =
        state.handle_key_event(&key_event(KeyCode::Tab, KeyModifiers::CONTROL), &settings);
    writeln!(
        log,
        "After Ctrl+Tab: handled={}, tab={:?}",
        handled, state.active_tab
    )
    .expect("write log");
    assert!(handled, "Should handle Ctrl+Tab (log: {log_hint})");
    assert_eq!(
        state.active_tab,
        SettingsTab::KeyboardShortcuts,
        "Should move to Keyboard Shortcuts tab (log: {log_hint})"
    );

    // Press Ctrl+Tab again to move to next tab
    let handled =
        state.handle_key_event(&key_event(KeyCode::Tab, KeyModifiers::CONTROL), &settings);
    writeln!(
        log,
        "After 2nd Ctrl+Tab: handled={}, tab={:?}",
        handled, state.active_tab
    )
    .expect("write log");
    assert!(handled, "Should handle Ctrl+Tab (log: {log_hint})");
    assert_eq!(
        state.active_tab,
        SettingsTab::AgentSettings,
        "Should move to Agent Settings tab (log: {log_hint})"
    );

    // Press Ctrl+Shift+Tab to go back
    let handled = state.handle_key_event(
        &key_event(KeyCode::Tab, KeyModifiers::CONTROL | KeyModifiers::SHIFT),
        &settings,
    );
    writeln!(
        log,
        "After Ctrl+Shift+Tab: handled={}, tab={:?}",
        handled, state.active_tab
    )
    .expect("write log");
    assert!(handled, "Should handle Ctrl+Shift+Tab (log: {log_hint})");
    assert_eq!(
        state.active_tab,
        SettingsTab::KeyboardShortcuts,
        "Should move back to Keyboard Shortcuts tab (log: {log_hint})"
    );
}

/// Verifies that arrow keys and vim bindings (j/k) navigate between fields within a settings tab.
#[test]
fn test_settings_dialog_keyboard_field_navigation() {
    let (mut log, log_path) = common::create_test_log("settings_keyboard_fields");
    let log_hint = log_path.display().to_string();

    let settings = Settings::default();
    let mut state = SettingsDialogState::new(&settings, None);

    writeln!(log, "Initial field: {}", state.general.selected_field).expect("write log");
    let initial_field = state.general.selected_field;

    // Press Down arrow to move to next field
    let handled = state.handle_key_event(&key_event(KeyCode::Down, KeyModifiers::NONE), &settings);
    writeln!(
        log,
        "After Down: handled={}, field={}",
        handled, state.general.selected_field
    )
    .expect("write log");
    assert!(handled, "Should handle Down arrow (log: {log_hint})");
    assert_ne!(
        state.general.selected_field, initial_field,
        "Should move to next field (log: {log_hint})"
    );

    // Press 'j' (vim-style down) to move to next field
    let previous_field = state.general.selected_field;
    let handled = state.handle_key_event(
        &key_event(KeyCode::Char('j'), KeyModifiers::NONE),
        &settings,
    );
    writeln!(
        log,
        "After 'j': handled={}, field={}",
        handled, state.general.selected_field
    )
    .expect("write log");
    assert!(handled, "Should handle 'j' key (log: {log_hint})");
    assert_ne!(
        state.general.selected_field, previous_field,
        "Should move to next field with vim binding (log: {log_hint})"
    );

    // Press Up arrow to move to previous field
    let handled = state.handle_key_event(&key_event(KeyCode::Up, KeyModifiers::NONE), &settings);
    writeln!(
        log,
        "After Up: handled={}, field={}",
        handled, state.general.selected_field
    )
    .expect("write log");
    assert!(handled, "Should handle Up arrow (log: {log_hint})");
    assert_eq!(
        state.general.selected_field, previous_field,
        "Should move back to previous field (log: {log_hint})"
    );
}

/// Verifies that Tab/BackTab navigate tabs and Enter saves changes and closes the settings modal.
///
/// The Enter handler in the dashboard persists settings to disk via `save_to_scope()` before
/// closing the modal. If that I/O fails the modal stays open — which caused intermittent
/// failures when the default User scope pointed at a path with transient write issues.
/// We fix this by routing the settings dialog to a temporary Project scope so writes are
/// isolated and deterministic.
#[test]
fn test_keyboard_tab_and_enter_save_in_settings_modal() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("kbd_tab_enter_save");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();

    // Open settings via keyboard (simulate shortcut by directly opening modal)
    vm.open_modal(ModalState::Settings);

    writeln!(log, "Opened settings modal").expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::Settings,
        "Settings modal should be open (log: {log_hint})"
    );

    // Ensure we start on General tab
    assert!(
        matches!(
            vm.settings_dialog.as_ref().map(|s| s.active_tab),
            Some(SettingsTab::General)
        ),
        "Should start on General tab (log: {log_hint})"
    );

    // Route save_to_scope() to a temporary directory so the test never touches the
    // real user config and cannot fail due to concurrent writes or filesystem issues.
    let tmp_project = tempfile::tempdir().expect("create temp dir for settings save");
    if let Some(state) = vm.settings_dialog.as_mut() {
        state.project_root = Some(tmp_project.path().to_path_buf());
        state.config_scope = ah_tui::view_model::settings_dialog::ConfigurationScope::Project;
    }

    // Press plain Tab to move to next tab
    vm.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));

    let active_tab = vm.settings_dialog.as_ref().map(|s| s.active_tab);
    writeln!(log, "Active tab after Tab: {:?}", active_tab).expect("write log");

    assert_eq!(
        active_tab,
        Some(SettingsTab::KeyboardShortcuts),
        "Tab should move to next tab (log: {log_hint})"
    );

    // Move back to General with BackTab (Shift+Tab generates BackTab)
    vm.handle_key_event(KeyEvent::new(KeyCode::BackTab, KeyModifiers::empty()));

    let active_tab_back = vm.settings_dialog.as_ref().map(|s| s.active_tab);
    writeln!(log, "Active tab after BackTab: {:?}", active_tab_back).expect("write log");

    assert_eq!(
        active_tab_back,
        Some(SettingsTab::General),
        "BackTab should move to previous tab (log: {log_hint})"
    );

    // Modify a general setting (activity_lines) then press Enter to save and close
    if let Some(state) = vm.settings_dialog.as_mut() {
        state.general.activity_lines = 9;
        state.has_unsaved_changes = true;
    }

    let initial_rows = vm.settings.activity_rows();

    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));

    writeln!(log, "After Enter modal state: {:?}", vm.modal_state).expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Enter should close settings modal on save (log: {log_hint})"
    );

    assert!(
        vm.settings.activity_rows() != initial_rows,
        "Settings.activity_rows should be updated after Enter (log: {log_hint})"
    );
}
/// Verifies that the Escape key is not handled by the settings dialog itself (delegated to dashboard).
#[test]
fn test_settings_dialog_escape_not_handled_by_dialog() {
    let (mut log, log_path) = common::create_test_log("settings_escape");
    let log_hint = log_path.display().to_string();

    let settings = Settings::default();
    let mut state = SettingsDialogState::new(&settings, None);

    // Escape key should NOT be handled by the settings dialog itself
    // (it's handled by the dashboard view model to close the dialog)
    let handled = state.handle_key_event(&key_event(KeyCode::Esc, KeyModifiers::NONE), &settings);
    writeln!(log, "Escape key handled by dialog: {}", handled).expect("write log");
    assert!(
        !handled,
        "Settings dialog should not handle Escape key directly - dashboard handles it (log: {log_hint})"
    );
}

// ============================================================================
// Mouse Interaction Tests
//
// These tests verify that settings modal can be opened and interacted with
// via mouse clicks on the ViewModel level (not just the SettingsDialogState)
// ============================================================================

use ah_tui::view_model::{ModalState, MouseAction, ViewModel};
use ratatui::layout::Rect;

/// Helper to create a view model for testing
fn build_test_view_model() -> ViewModel {
    common::build_view_model()
}

/// Helper to simulate a mouse click
fn click_mouse(vm: &mut ViewModel, action: MouseAction, bounds: Rect, column: u16, row: u16) {
    vm.handle_mouse_click(action, column, row, &bounds);
}

fn sample_bounds() -> Rect {
    Rect {
        x: 1,
        y: 1,
        width: 10,
        height: 2,
    }
}

/// Verifies that a mouse click on the settings action opens the settings modal.
#[test]
fn test_mouse_click_opens_settings_modal() {
    let (mut log, log_path) = common::create_test_log("mouse_click_settings");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();

    writeln!(log, "Initial modal state: {:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Should start with no modal (log: {log_hint})"
    );

    // Click to open settings
    click_mouse(&mut vm, MouseAction::OpenSettings, sample_bounds(), 2, 1);

    writeln!(log, "After click modal state: {:?}", vm.modal_state).expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::Settings,
        "Should open Settings modal (log: {log_hint})"
    );

    assert!(
        vm.settings_dialog.is_some(),
        "Settings dialog should be initialized (log: {log_hint})"
    );
}

/// Verifies that clicking on a settings tab switches to that tab.
#[test]
fn test_mouse_select_settings_tab() {
    let (mut log, log_path) = common::create_test_log("mouse_select_tab");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();

    // Open settings first
    click_mouse(&mut vm, MouseAction::OpenSettings, sample_bounds(), 2, 1);

    let initial_tab = vm.settings_dialog.as_ref().map(|s| s.active_tab);
    writeln!(log, "Initial tab: {:?}", initial_tab).expect("write log");

    // Click on tab index 2 (Agent Settings)
    click_mouse(
        &mut vm,
        MouseAction::SettingsSelectTab(2),
        sample_bounds(),
        2,
        1,
    );

    let after_tab = vm.settings_dialog.as_ref().map(|s| s.active_tab);
    writeln!(log, "After clicking tab 2: {:?}", after_tab).expect("write log");

    assert_eq!(
        after_tab,
        Some(SettingsTab::AgentSettings),
        "Tab should change to AgentSettings (log: {log_hint})"
    );
}

/// Verifies that clicking on a settings field selects that field.
#[test]
fn test_mouse_select_settings_field() {
    let (mut log, log_path) = common::create_test_log("mouse_select_field");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();

    // Open settings
    click_mouse(&mut vm, MouseAction::OpenSettings, sample_bounds(), 2, 1);

    let initial_field = vm.settings_dialog.as_ref().map(|s| s.general.selected_field);
    writeln!(log, "Initial field: {:?}", initial_field).expect("write log");

    // Click on field index 3
    click_mouse(
        &mut vm,
        MouseAction::SettingsSelectField(3),
        sample_bounds(),
        2,
        1,
    );

    let after_field = vm.settings_dialog.as_ref().map(|s| s.general.selected_field);
    writeln!(log, "After clicking field 3: {:?}", after_field).expect("write log");

    assert_eq!(
        after_field,
        Some(3),
        "Field should change to 3 (log: {log_hint})"
    );
}

/// Verifies that clicking the cancel button closes the settings modal without saving.
#[test]
fn test_mouse_cancel_closes_settings_modal() {
    let (mut log, log_path) = common::create_test_log("mouse_cancel_settings");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();

    // Open settings
    click_mouse(&mut vm, MouseAction::OpenSettings, sample_bounds(), 2, 1);

    writeln!(log, "Opened settings modal").expect("write log");
    assert_eq!(vm.modal_state, ModalState::Settings);

    // Click cancel
    click_mouse(&mut vm, MouseAction::SettingsCancel, sample_bounds(), 2, 1);

    writeln!(log, "After cancel modal state: {:?}", vm.modal_state).expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should close after cancel (log: {log_hint})"
    );
}

/// Verifies that clicking "Open Settings" from the launch options modal opens the settings modal.
#[test]
fn test_mouse_open_settings_from_launch_options() {
    let (mut log, log_path) = common::create_test_log("mouse_settings_from_launch");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();

    // Set up a draft card
    if let Some(card) = vm.draft_cards.first_mut() {
        card.description.insert_str("Test task");
        card.repository = std::env::current_dir().expect("cwd").to_string_lossy().into_owned();
    }

    writeln!(log, "Set up draft card").expect("write log");

    // Open launch options modal directly for this integration flow.
    let draft_id = vm.draft_cards.first().map(|card| card.id.clone()).expect("expected draft card");
    vm.open_launch_options_modal(draft_id);

    writeln!(log, "Opened launch options modal").expect("write log");
    assert!(matches!(vm.modal_state, ModalState::LaunchOptions));

    // Click "Open Settings" action (index 10)
    click_mouse(
        &mut vm,
        MouseAction::LaunchOptionsSelectAction(10),
        sample_bounds(),
        2,
        1,
    );

    writeln!(log, "Clicked Open Settings action").expect("write log");
    writeln!(log, "Modal state: {:?}", vm.modal_state).expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::Settings,
        "Should transition to Settings modal (log: {log_hint})"
    );

    assert!(
        vm.settings_dialog.is_some(),
        "Settings dialog should be initialized (log: {log_hint})"
    );
}
