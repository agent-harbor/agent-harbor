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

// ============================================================================
// Admin-enforced values (Plugin Framework X10, `specs/Configuration.md`
// §"Admin-enforced values")
//
// Every save path of the settings dialog -- Enter, the save-confirmation
// popup's "Yes" (in both ViewModel types) and the mouse Save -- keeps the
// dialog open on its notice when a pin kept a value out of the file, and
// closes it as before when nothing was pinned.
// ============================================================================

use ah_tui::view_model::settings_dialog::{ConfigurationScope, SaveConfirmationSelection};

/// The repository pin of `theme` (`.agents/config.toml`), which binds the
/// repo-user scope above it, so the tests write no file outside their temporary
/// project. (The save still loads the host's system and user layers, as every
/// writer does; the expected notice assumes those pin nothing covering `theme`.)
const REPOSITORY_PIN: &str = "enforced = [\"theme\"]\n\n[general]\ntheme = \"repo-enforced\"\n";

/// The notice line for the dialog's `theme`, pinned by [`REPOSITORY_PIN`].
const THEME_PIN_NOTICE: &str = "Cannot save 'theme' in repo-user scope: it is enforced by the repo \
                                scope's pin on 'theme', which a repo-user value cannot override";

/// A temporary project whose repository layer pins `theme`.
struct RepositoryPinFixture {
    project: tempfile::TempDir,
    repo_file: std::path::PathBuf,
    repo_user_file: std::path::PathBuf,
}

impl RepositoryPinFixture {
    fn new() -> Self {
        let project = tempfile::tempdir().expect("create temp project");
        let agents_dir = project.path().join(".agents");
        std::fs::create_dir_all(&agents_dir).expect("create .agents");
        let repo_file = agents_dir.join("config.toml");
        std::fs::write(&repo_file, REPOSITORY_PIN).expect("seed the repository pin");
        let repo_user_file = agents_dir.join("config.user.toml");
        Self {
            project,
            repo_file,
            repo_user_file,
        }
    }

    /// Points `state` at the project's repo-user scope with an edit of the
    /// pinned `theme` and of the unpinned `activity-lines`.
    fn edit_pinned_and_unpinned_values(&self, state: &mut SettingsDialogState) {
        state.project_root = Some(self.project.path().to_path_buf());
        state.config_scope = ConfigurationScope::RepoUser;
        state.general.theme = "mine".to_string();
        state.general.activity_lines = 9;
        state.has_unsaved_changes = true;
    }

    fn drop_the_pin(&self) {
        std::fs::write(&self.repo_file, "[general]\ntheme = \"repo-enforced\"\n")
            .expect("drop the pin");
    }

    /// The save wrote the unpinned value, left the pinned one out of the file
    /// and did not touch the pinning layer.
    fn assert_saved_all_but_the_pinned_value(&self, log: &mut std::fs::File, log_hint: &str) {
        let written: toml::Value = std::fs::read_to_string(&self.repo_user_file)
            .expect("the repo-user file was written")
            .parse()
            .expect("the repo-user file parses");
        writeln!(log, "Repo-user file: {written}").expect("write log");
        assert!(
            written["general"].get("theme").is_none(),
            "the pinned value is not written (log: {log_hint})"
        );
        assert_eq!(
            written["general"]["activity-lines"].as_integer(),
            Some(9),
            "the unpinned values are written (log: {log_hint})"
        );
        assert_eq!(
            std::fs::read_to_string(&self.repo_file).expect("read the repository file"),
            REPOSITORY_PIN,
            "the pinning layer is untouched (log: {log_hint})"
        );
    }
}

/// A fixture that can tell no save has happened yet.
trait NothingSaved {
    /// No save has written the repo-user file yet.
    fn assert_nothing_saved(&self, log_hint: &str);
}

impl NothingSaved for RepositoryPinFixture {
    fn assert_nothing_saved(&self, log_hint: &str) {
        assert!(
            !self.repo_user_file.exists(),
            "nothing is saved before the save is confirmed (log: {log_hint})"
        );
    }
}

/// The dialog is still open and shows the notice naming the key, the scope,
/// the pinning scope and the pinned path, and the other values count as saved.
fn assert_open_on_the_theme_pin_notice(
    modal_state: ModalState,
    state: Option<&SettingsDialogState>,
    log: &mut std::fs::File,
    log_hint: &str,
) {
    assert_open_on_the_pin_notice(modal_state, state, THEME_PIN_NOTICE, log, log_hint);
}

/// [`assert_open_on_the_theme_pin_notice`] for the notice `expected`.
fn assert_open_on_the_pin_notice(
    modal_state: ModalState,
    state: Option<&SettingsDialogState>,
    expected: &str,
    log: &mut std::fs::File,
    log_hint: &str,
) {
    writeln!(log, "Modal state after the save: {modal_state:?}").expect("write log");
    assert_eq!(
        modal_state,
        ModalState::Settings,
        "a save that left a pinned value out keeps the dialog open (log: {log_hint})"
    );
    let state = state.expect("the dialog is still open");
    let notice: Vec<String> = state.unsaved_pinned.iter().map(ToString::to_string).collect();
    writeln!(log, "Notice: {notice:?}").expect("write log");
    assert_eq!(
        notice,
        [expected],
        "the notice names the key, the scope, the pinning scope and the pinned path (log: {log_hint})"
    );
    assert!(
        !state.has_unsaved_changes,
        "the other values were saved (log: {log_hint})"
    );
}

/// Plugin Framework X10 (`specs/Configuration.md` §"Admin-enforced values"):
/// saving from the dashboard over a dialog value a pin bound below the
/// selected scope covers writes the other values, leaves the pinned one out of
/// the file, and keeps the dialog open on a visible notice naming the key, the
/// scope, the pinning scope and the pinned path. The pin is the repository
/// layer's (`.agents/config.toml`), which binds the repo-user scope above it,
/// so the test writes no file outside its temporary project. A later save with
/// nothing pinned closes the dialog as before.
#[test]
fn test_enter_save_over_a_pinned_value_keeps_the_dialog_open_on_its_notice() {
    let (mut log, log_path) = common::create_test_log("enter_save_pinned_value");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();
    vm.open_modal(ModalState::Settings);
    let fixture = RepositoryPinFixture::new();
    fixture.edit_pinned_and_unpinned_values(vm.settings_dialog.as_mut().expect("dialog open"));

    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));

    assert_open_on_the_theme_pin_notice(
        vm.modal_state,
        vm.settings_dialog.as_ref(),
        &mut log,
        &log_hint,
    );
    fixture.assert_saved_all_but_the_pinned_value(&mut log, &log_hint);

    // Without the pin the next save writes everything and closes the dialog.
    fixture.drop_the_pin();
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    writeln!(log, "After second Enter modal state: {:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "a save with nothing pinned closes the dialog (log: {log_hint})"
    );
}

/// Enter on the focused footer scope selector opens the save-confirmation
/// popup with "Yes" selected; the confirmation saves nothing by itself.
fn assert_the_save_confirmation_offers_yes(
    modal_state: ModalState,
    state: Option<&SettingsDialogState>,
    fixture: &dyn NothingSaved,
    log: &mut std::fs::File,
    log_hint: &str,
) {
    let state = state.expect("the dialog is open");
    let selection = state.save_confirmation.as_ref().map(|confirmation| confirmation.selection);
    writeln!(log, "Popup: modal {modal_state:?}, selection {selection:?}").expect("write log");
    assert_eq!(modal_state, ModalState::Settings, "(log: {log_hint})");
    assert!(
        state.is_save_confirmation_active(),
        "Enter on the scope selector opens the save confirmation (log: {log_hint})"
    );
    assert_eq!(
        selection,
        Some(SaveConfirmationSelection::Yes),
        "the confirmation offers Yes (log: {log_hint})"
    );
    fixture.assert_nothing_saved(log_hint);
}

/// The save-confirmation popup's "Yes" in the `agents_selector_model.rs`
/// ViewModel keeps the dialog open on the pin notice like the direct Enter
/// save, and closes it once nothing is pinned.
#[test]
fn test_confirmed_save_over_a_pinned_value_keeps_the_dialog_open_on_its_notice() {
    let (mut log, log_path) = common::create_test_log("confirmed_save_pinned_value");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();
    vm.open_modal(ModalState::Settings);
    let fixture = RepositoryPinFixture::new();
    let state = vm.settings_dialog.as_mut().expect("dialog open");
    fixture.edit_pinned_and_unpinned_values(state);
    state.scope_selector_focused = true;

    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    assert_the_save_confirmation_offers_yes(
        vm.modal_state,
        vm.settings_dialog.as_ref(),
        &fixture,
        &mut log,
        &log_hint,
    );

    // Yes.
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    assert_open_on_the_theme_pin_notice(
        vm.modal_state,
        vm.settings_dialog.as_ref(),
        &mut log,
        &log_hint,
    );
    assert!(
        !vm.settings_dialog.as_ref().expect("dialog open").is_save_confirmation_active(),
        "the confirmation is answered (log: {log_hint})"
    );
    fixture.assert_saved_all_but_the_pinned_value(&mut log, &log_hint);

    // Without the pin the next confirmed save closes the dialog.
    fixture.drop_the_pin();
    vm.settings_dialog.as_mut().expect("dialog open").scope_selector_focused = true;
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    writeln!(log, "After the second Yes: {:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "a confirmed save with nothing pinned closes the dialog (log: {log_hint})"
    );
}

/// The `dashboard_model.rs` ViewModel, built like `build_test_view_model`
/// without background loading.
fn build_dashboard_model_view_model() -> ah_tui::view_model::dashboard_model::ViewModel {
    use std::sync::Arc;
    let workspace_files: Arc<dyn ah_core::WorkspaceFilesEnumerator> =
        Arc::new(common::TestWorkspaceFilesEnumerator::new(vec![
            "src/main.rs".to_string(),
        ]));
    let workspace_workflows: Arc<dyn ah_workflows::WorkspaceWorkflowsEnumerator> =
        Arc::new(common::TestWorkspaceWorkflowsEnumerator::new(vec![
            "test-workflow".to_string(),
        ]));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let mock_client = ah_rest_mock_client::MockRestClient::new();
    let repositories_enumerator: Arc<dyn ah_core::RepositoriesEnumerator> = Arc::new(
        ah_core::RemoteRepositoriesEnumerator::new(mock_client.clone(), "http://test".to_string()),
    );
    let branches_enumerator: Arc<dyn ah_core::BranchesEnumerator> = Arc::new(
        ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
    );
    let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> =
        Arc::new(ah_core::agent_catalog::MockAgentsEnumerator::new(
            ah_core::agent_catalog::RemoteAgentCatalog::default_catalog(),
        ));
    let (ui_tx, _ui_rx) = crossbeam_channel::unbounded();
    ah_tui::view_model::dashboard_model::ViewModel::new(
        workspace_files,
        workspace_workflows,
        workspace_terms,
        Arc::new(ah_rest_mock_client::MockRestClient::new()),
        repositories_enumerator,
        branches_enumerator,
        agents_enumerator,
        Settings::default(),
        ah_tui::tui_config::TuiConfig::default(),
        ui_tx,
    )
}

/// The save-confirmation popup's "Yes" in the `dashboard_model.rs` ViewModel
/// keeps the dialog open on the pin notice too, and closes it once nothing is
/// pinned.
#[test]
fn test_dashboard_model_confirmed_save_over_a_pinned_value_keeps_the_dialog_open() {
    let (mut log, log_path) = common::create_test_log("dashboard_model_confirmed_save_pinned");
    let log_hint = log_path.display().to_string();

    let mut vm = build_dashboard_model_view_model();
    vm.open_modal(ModalState::Settings);
    let fixture = RepositoryPinFixture::new();
    let state = vm.settings_dialog.as_mut().expect("dialog open");
    fixture.edit_pinned_and_unpinned_values(state);
    state.scope_selector_focused = true;

    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    assert_the_save_confirmation_offers_yes(
        vm.modal_state,
        vm.settings_dialog.as_ref(),
        &fixture,
        &mut log,
        &log_hint,
    );

    // Yes.
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    assert_open_on_the_theme_pin_notice(
        vm.modal_state,
        vm.settings_dialog.as_ref(),
        &mut log,
        &log_hint,
    );
    fixture.assert_saved_all_but_the_pinned_value(&mut log, &log_hint);

    // Without the pin the next confirmed save closes the dialog.
    fixture.drop_the_pin();
    vm.settings_dialog.as_mut().expect("dialog open").scope_selector_focused = true;
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    writeln!(log, "After the second Yes: {:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "a confirmed save with nothing pinned closes the dialog (log: {log_hint})"
    );
}

/// The mouse Save (`MouseAction::SettingsSave`) keeps the dialog open on the
/// pin notice like the keyboard saves, and closes it once nothing is pinned.
#[test]
fn test_mouse_save_over_a_pinned_value_keeps_the_dialog_open_on_its_notice() {
    let (mut log, log_path) = common::create_test_log("mouse_save_pinned_value");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();
    click_mouse(&mut vm, MouseAction::OpenSettings, sample_bounds(), 2, 1);
    let fixture = RepositoryPinFixture::new();
    fixture.edit_pinned_and_unpinned_values(vm.settings_dialog.as_mut().expect("dialog open"));

    click_mouse(&mut vm, MouseAction::SettingsSave, sample_bounds(), 2, 1);

    // The mouse Save persists without clearing the unsaved-changes marker,
    // so only the modal state and the notice are checked here.
    let state = vm.settings_dialog.as_ref().expect("dialog open");
    let notice: Vec<String> = state.unsaved_pinned.iter().map(ToString::to_string).collect();
    writeln!(
        log,
        "Mouse Save: modal {:?}, notice {notice:?}",
        vm.modal_state
    )
    .expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::Settings,
        "a save that left a pinned value out keeps the dialog open (log: {log_hint})"
    );
    assert_eq!(
        notice,
        [THEME_PIN_NOTICE],
        "the notice names the key, the scope, the pinning scope and the pinned path (log: {log_hint})"
    );
    fixture.assert_saved_all_but_the_pinned_value(&mut log, &log_hint);

    // Without the pin the next mouse Save closes the dialog.
    fixture.drop_the_pin();
    click_mouse(&mut vm, MouseAction::SettingsSave, sample_bounds(), 2, 1);
    writeln!(log, "After the second mouse Save: {:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "a mouse Save with nothing pinned closes the dialog (log: {log_hint})"
    );
}

// ----------------------------------------------------------------------------
// A cleared value under a pin (removal only): the save deletes nothing a pin
// covers, and every save path keeps the dialog open on the same notice.
// ----------------------------------------------------------------------------

/// The repository pin of `agent.mcp-config-path` (`.agents/config.toml`),
/// which binds the repo-user scope above it. (As for [`REPOSITORY_PIN`], the
/// expected notice assumes the host's system and user layers pin nothing
/// covering the key.)
const REPOSITORY_MCP_PIN: &str =
    "enforced = [\"agent.mcp-config-path\"]\n\n[agent]\nmcp-config-path = \"/repo/mcp.json\"\n";

/// The repo-user file before the save: the value the user then clears.
const REPO_USER_MCP: &str = "[agent]\nmcp-config-path = \"/mine/mcp.json\"\n";

/// The notice line for the cleared `agent.mcp-config-path`, pinned by
/// [`REPOSITORY_MCP_PIN`]: the removal is refused (`delete`).
const MCP_PIN_NOTICE: &str = "Cannot delete 'agent.mcp-config-path' in repo-user scope: it is \
                              enforced by the repo scope's pin on 'agent.mcp-config-path', \
                              which a repo-user value cannot override";

/// A temporary project whose repository layer pins `agent.mcp-config-path`
/// and whose repo-user file sets it.
struct RemovalPinFixture {
    project: tempfile::TempDir,
    repo_file: std::path::PathBuf,
    repo_user_file: std::path::PathBuf,
}

impl RemovalPinFixture {
    fn new() -> Self {
        let project = tempfile::tempdir().expect("create temp project");
        let agents_dir = project.path().join(".agents");
        std::fs::create_dir_all(&agents_dir).expect("create .agents");
        let repo_file = agents_dir.join("config.toml");
        std::fs::write(&repo_file, REPOSITORY_MCP_PIN).expect("seed the repository pin");
        let repo_user_file = agents_dir.join("config.user.toml");
        std::fs::write(&repo_user_file, REPO_USER_MCP).expect("seed the repo-user file");
        Self {
            project,
            repo_file,
            repo_user_file,
        }
    }

    /// Points `state` at the project's repo-user scope with the pinned MCP
    /// config path cleared and an edit of the unpinned `activity-lines`; the
    /// only refusal is the removal's.
    fn clear_the_pinned_value(&self, state: &mut SettingsDialogState) {
        state.project_root = Some(self.project.path().to_path_buf());
        state.config_scope = ConfigurationScope::RepoUser;
        state.agent.mcp_config_path = None;
        state.general.activity_lines = 9;
        state.has_unsaved_changes = true;
    }

    fn drop_the_pin(&self) {
        std::fs::write(
            &self.repo_file,
            "[agent]\nmcp-config-path = \"/repo/mcp.json\"\n",
        )
        .expect("drop the pin");
    }

    fn repo_user_document(&self, log: &mut std::fs::File) -> toml::Value {
        let text = std::fs::read_to_string(&self.repo_user_file).expect("read the repo-user file");
        writeln!(log, "Repo-user file: {text}").expect("write log");
        text.parse().expect("the repo-user file parses")
    }

    /// The save kept the pinned key's value in the file (not deleted), wrote
    /// the unpinned value and did not touch the pinning layer.
    fn assert_kept_the_pinned_value(&self, log: &mut std::fs::File, log_hint: &str) {
        let written = self.repo_user_document(log);
        assert_eq!(
            written["agent"].get("mcp-config-path").and_then(toml::Value::as_str),
            Some("/mine/mcp.json"),
            "the pinned key is not deleted (log: {log_hint})"
        );
        assert_eq!(
            written["general"]["activity-lines"].as_integer(),
            Some(9),
            "the unpinned values are written (log: {log_hint})"
        );
        assert_eq!(
            std::fs::read_to_string(&self.repo_file).expect("read the repository file"),
            REPOSITORY_MCP_PIN,
            "the pinning layer is untouched (log: {log_hint})"
        );
    }

    /// Without the pin the save removed the cleared key.
    fn assert_removed_the_cleared_value(&self, log: &mut std::fs::File, log_hint: &str) {
        let written = self.repo_user_document(log);
        assert!(
            written.get("agent").and_then(|agent| agent.get("mcp-config-path")).is_none(),
            "an unpinned cleared value is removed (log: {log_hint})"
        );
    }
}

impl NothingSaved for RemovalPinFixture {
    fn assert_nothing_saved(&self, log_hint: &str) {
        assert_eq!(
            std::fs::read_to_string(&self.repo_user_file).expect("read the repo-user file"),
            REPO_USER_MCP,
            "nothing is saved before the save is confirmed (log: {log_hint})"
        );
    }
}

/// Plugin Framework X10 (`specs/Configuration.md` §"Admin-enforced values"):
/// saving with Enter after clearing a dialog value a pin bound below the
/// selected scope covers does not delete the key from the file, writes the
/// other values, and keeps the dialog open on the notice naming the key, the
/// scope, the pinning scope and the pinned path — the removal is the only
/// refusal. A later save with nothing pinned removes the key and closes the
/// dialog.
#[test]
fn test_enter_save_clearing_a_pinned_value_keeps_it_and_the_dialog_open() {
    let (mut log, log_path) = common::create_test_log("enter_save_clearing_pinned_value");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();
    vm.open_modal(ModalState::Settings);
    let fixture = RemovalPinFixture::new();
    fixture.clear_the_pinned_value(vm.settings_dialog.as_mut().expect("dialog open"));

    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));

    assert_open_on_the_pin_notice(
        vm.modal_state,
        vm.settings_dialog.as_ref(),
        MCP_PIN_NOTICE,
        &mut log,
        &log_hint,
    );
    fixture.assert_kept_the_pinned_value(&mut log, &log_hint);

    fixture.drop_the_pin();
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    writeln!(log, "After second Enter modal state: {:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "a save with nothing pinned closes the dialog (log: {log_hint})"
    );
    fixture.assert_removed_the_cleared_value(&mut log, &log_hint);
}

/// The save-confirmation popup's "Yes" in the `agents_selector_model.rs`
/// ViewModel keeps the dialog open on a removal-only refusal too.
#[test]
fn test_confirmed_save_clearing_a_pinned_value_keeps_it_and_the_dialog_open() {
    let (mut log, log_path) = common::create_test_log("confirmed_save_clearing_pinned_value");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();
    vm.open_modal(ModalState::Settings);
    let fixture = RemovalPinFixture::new();
    let state = vm.settings_dialog.as_mut().expect("dialog open");
    fixture.clear_the_pinned_value(state);
    state.scope_selector_focused = true;

    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    assert_the_save_confirmation_offers_yes(
        vm.modal_state,
        vm.settings_dialog.as_ref(),
        &fixture,
        &mut log,
        &log_hint,
    );

    // Yes.
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    assert_open_on_the_pin_notice(
        vm.modal_state,
        vm.settings_dialog.as_ref(),
        MCP_PIN_NOTICE,
        &mut log,
        &log_hint,
    );
    fixture.assert_kept_the_pinned_value(&mut log, &log_hint);

    fixture.drop_the_pin();
    vm.settings_dialog.as_mut().expect("dialog open").scope_selector_focused = true;
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    writeln!(log, "After the second Yes: {:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "a confirmed save with nothing pinned closes the dialog (log: {log_hint})"
    );
    fixture.assert_removed_the_cleared_value(&mut log, &log_hint);
}

/// The save-confirmation popup's "Yes" in the `dashboard_model.rs` ViewModel
/// keeps the dialog open on a removal-only refusal too.
#[test]
fn test_dashboard_model_confirmed_save_clearing_a_pinned_value_keeps_the_dialog_open() {
    let (mut log, log_path) =
        common::create_test_log("dashboard_model_confirmed_save_clearing_pinned");
    let log_hint = log_path.display().to_string();

    let mut vm = build_dashboard_model_view_model();
    vm.open_modal(ModalState::Settings);
    let fixture = RemovalPinFixture::new();
    let state = vm.settings_dialog.as_mut().expect("dialog open");
    fixture.clear_the_pinned_value(state);
    state.scope_selector_focused = true;

    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    assert_the_save_confirmation_offers_yes(
        vm.modal_state,
        vm.settings_dialog.as_ref(),
        &fixture,
        &mut log,
        &log_hint,
    );

    // Yes.
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    assert_open_on_the_pin_notice(
        vm.modal_state,
        vm.settings_dialog.as_ref(),
        MCP_PIN_NOTICE,
        &mut log,
        &log_hint,
    );
    fixture.assert_kept_the_pinned_value(&mut log, &log_hint);

    fixture.drop_the_pin();
    vm.settings_dialog.as_mut().expect("dialog open").scope_selector_focused = true;
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    writeln!(log, "After the second Yes: {:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "a confirmed save with nothing pinned closes the dialog (log: {log_hint})"
    );
    fixture.assert_removed_the_cleared_value(&mut log, &log_hint);
}

/// The mouse Save keeps the dialog open on a removal-only refusal too.
#[test]
fn test_mouse_save_clearing_a_pinned_value_keeps_it_and_the_dialog_open() {
    let (mut log, log_path) = common::create_test_log("mouse_save_clearing_pinned_value");
    let log_hint = log_path.display().to_string();

    let mut vm = build_test_view_model();
    click_mouse(&mut vm, MouseAction::OpenSettings, sample_bounds(), 2, 1);
    let fixture = RemovalPinFixture::new();
    fixture.clear_the_pinned_value(vm.settings_dialog.as_mut().expect("dialog open"));

    click_mouse(&mut vm, MouseAction::SettingsSave, sample_bounds(), 2, 1);

    // The mouse Save persists without clearing the unsaved-changes marker,
    // so only the modal state and the notice are checked here.
    let state = vm.settings_dialog.as_ref().expect("dialog open");
    let notice: Vec<String> = state.unsaved_pinned.iter().map(ToString::to_string).collect();
    writeln!(
        log,
        "Mouse Save: modal {:?}, notice {notice:?}",
        vm.modal_state
    )
    .expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::Settings,
        "a save that left a pinned value in the file keeps the dialog open (log: {log_hint})"
    );
    assert_eq!(
        notice,
        [MCP_PIN_NOTICE],
        "the notice names the key, the scope, the pinning scope and the pinned path (log: {log_hint})"
    );
    fixture.assert_kept_the_pinned_value(&mut log, &log_hint);

    fixture.drop_the_pin();
    click_mouse(&mut vm, MouseAction::SettingsSave, sample_bounds(), 2, 1);
    writeln!(log, "After the second mouse Save: {:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "a mouse Save with nothing pinned closes the dialog (log: {log_hint})"
    );
    fixture.assert_removed_the_cleared_value(&mut log, &log_hint);
}
