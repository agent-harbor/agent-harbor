// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Modal navigation and ESC dismissal behaviour tests for the ViewModel
//!
//! Changed for M13 (the picker, TPK-AREQ1): the repository dialog's state is
//! now a `PickerViewModel`, so the tests that read it use its accessors
//! (`rows()`, `highlight()`, `filter()`, `visible_items()`) where they read the
//! old selector's `filtered_repositories`, `selected_index` and `search_query`.
//! Every assertion is otherwise the same: wrap-around navigation, selection by
//! Enter, typing and Backspace.

mod common;

use ah_tui::settings::KeyboardOperation;
use ah_tui::settings::Settings;
use ah_tui::view_model::agents_selector_model::LaunchOptionsColumn;
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{DashboardFocusState, ModalState, ModalType};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::io::Write;
use tempfile::TempDir;

struct PathFixture {
    _tmp: TempDir,
    root: std::path::PathBuf,
}

impl PathFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        std::fs::create_dir(root.join("test-dir")).expect("create test-dir");
        std::fs::write(root.join("test-file"), b"").expect("create test-file");
        Self { _tmp: tmp, root }
    }

    /// Returns an absolute path prefix ending with `/<suffix>`, using forward slashes.
    fn typed_prefix(&self, suffix: &str) -> String {
        let root = self.root.display().to_string().replace('\\', "/");
        format!("{}/{}", root, suffix.trim_start_matches('/'))
    }
}

/// Verifies modal navigation wraps from last to first and vice versa.
///
/// RepositorySearch modals use the repository dialog's picker
/// (`PickerViewModel`, TPK-AREQ1) for navigation, which has its own visible
/// `rows()` and `highlight()`. The `active_modal.selected_index` is synced for
/// backwards compatibility but the selector is the authoritative source.
#[test]
fn modal_navigation_wraps_with_keyboard_operations() {
    let (mut log, log_path) = common::create_test_log("modal_navigation");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.open_modal(ModalState::RepositorySearch);

    let next_key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());

    // RepositorySearch navigation is driven by repository_selector, not
    // active_modal.filtered_options (which may include an extra "current repo"
    // entry from build_modal_options). Use the selector's count.
    let repo_selector =
        vm.repository_selector.as_ref().expect("repository_selector should be created");
    let total_options = repo_selector.rows().len();
    assert!(
        total_options >= 2,
        "need at least 2 repos for navigation test (log: {log_hint})"
    );
    writeln!(
        log,
        "total_options (from repository_selector): {}",
        total_options
    )
    .expect("write log");

    for step in 0..(total_options.saturating_sub(1)) {
        assert!(
            vm.handle_keyboard_operation(KeyboardOperation::MoveToNextLine, &next_key),
            "MoveToNextLine should be handled inside modal (log: {log_hint})"
        );
        let sel = vm.repository_selector.as_ref().expect("selector still open");
        writeln!(log, "Step {} -> selected {}", step, sel.highlight()).expect("write log");
    }

    let sel = vm.repository_selector.as_ref().expect("selector still open");
    assert_eq!(
        sel.highlight(),
        total_options.saturating_sub(1),
        "selection should reach last option before wrapping (log: {log_hint})"
    );
    // Verify active_modal.selected_index is kept in sync
    let modal = vm.active_modal.as_ref().expect("modal still open");
    assert_eq!(
        modal.selected_index,
        sel.highlight(),
        "active_modal.selected_index should be synced with selector (log: {log_hint})"
    );

    assert!(
        vm.handle_keyboard_operation(KeyboardOperation::MoveToNextLine, &next_key),
        "additional MoveToNextLine should wrap (log: {log_hint})"
    );
    let sel = vm.repository_selector.as_ref().expect("selector still open");
    assert_eq!(
        sel.highlight(),
        0,
        "selection should wrap to start (log: {log_hint})"
    );

    assert!(
        vm.handle_keyboard_operation(KeyboardOperation::MoveToPreviousField, &next_key),
        "MoveToPreviousField should wrap backwards (log: {log_hint})"
    );
    let sel = vm.repository_selector.as_ref().expect("selector still open");
    assert_eq!(
        sel.highlight(),
        total_options - 1,
        "previous field wraps to last option (log: {log_hint})"
    );
}

/// Verifies Esc dismisses overlays in priority order before arming exit.
#[tokio::test]
async fn dismiss_overlay_behaviour_follows_priority_and_exit_rules() {
    let (mut log, log_path) = common::create_test_log("dismiss_overlay");
    let log_hint = log_path.display().to_string();

    let settings = Settings {
        workspace_suggestions: Some(true),
        ..Default::default()
    };
    let mut vm = common::build_view_model_with_terms_and_settings(vec![], settings);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::Settings);

    let esc_key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    assert!(
        vm.handle_key_event(esc_key),
        "ESC should dismiss settings modal (log: {log_hint})"
    );
    writeln!(
        log,
        "Modal after dismiss: {:?}, exit armed: {}",
        vm.modal_state, vm.exit_confirmation_armed
    )
    .expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "modal should close (log: {log_hint})"
    );
    assert!(
        !vm.exit_confirmation_armed,
        "closing modal should not arm exit (log: {log_hint})"
    );

    // Set up autocomplete using a real temp directory so entries are guaranteed to exist.
    let fixture = PathFixture::new();
    let typed = fixture.typed_prefix("t");
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;
    let card = vm.draft_cards.get_mut(0).expect("draft card");
    card.description = tui_textarea::TextArea::default();

    // Input the path characters to trigger autocomplete
    for ch in typed.chars() {
        let key_event = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty());
        vm.autocomplete.notify_text_input();
        card.description.input(key_event);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }

    assert!(
        vm.autocomplete.is_open(),
        "menu should be open before ESC (log: {log_hint})"
    );
    assert!(
        vm.handle_key_event(esc_key),
        "ESC should close autocomplete first (log: {log_hint})"
    );
    assert!(
        !vm.autocomplete.is_open(),
        "autocomplete should close on ESC (log: {log_hint})"
    );
    assert!(
        !vm.exit_confirmation_armed,
        "closing autocomplete should not arm exit (log: {log_hint})"
    );

    // First ESC should arm exit state
    assert!(
        vm.handle_key_event(esc_key),
        "ESC should arm exit when nothing else is open (log: {log_hint})"
    );
    assert!(
        vm.exit_confirmation_armed,
        "exit should be armed after first ESC (log: {log_hint})"
    );
    assert!(
        !vm.exit_requested,
        "no exit yet after first ESC (log: {log_hint})"
    );

    // Any other key should discharge the confirmation
    assert!(
        vm.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())),
        "Tab should still be handled (log: {log_hint})"
    );
    assert!(
        !vm.exit_confirmation_armed,
        "non-ESC key should clear exit confirmation (log: {log_hint})"
    );

    // Arm again and confirm second ESC requests exit
    vm.handle_key_event(esc_key);
    assert!(
        vm.exit_confirmation_armed,
        "exit re-armed (log: {log_hint})"
    );
    vm.handle_key_event(esc_key);
    writeln!(
        log,
        "After second ESC -> armed {} requested {}",
        vm.exit_confirmation_armed, vm.exit_requested
    )
    .expect("write log");
    assert!(
        vm.exit_requested,
        "second ESC should request exit (log: {log_hint})"
    );

    // Isolate tmux operations to a test-only socket so that take_exit_request()
    // (which calls best_effort_kill_all_ah_tmux_sessions()) never kills
    // production agent panes when this test runs inside a dashboard tmux session.
    // See: DS-160 — tests killing production tmux sessions.
    std::env::set_var("TMUX_TEST_SOCKET", "ah-test-overlay");

    assert!(
        vm.take_exit_request(),
        "take_exit_request returns true (log: {log_hint})"
    );
    assert!(
        !vm.exit_requested,
        "exit flag cleared after take_exit_request (log: {log_hint})"
    );
}

/// Verifies that Esc dismissal priority works correctly for the LaunchOptions
/// modal when an inline enum popup is open:
/// 1. First Esc closes the inline popup only (modal remains open)
/// 2. Second Esc closes the modal itself
/// 3. No exit confirmation is armed after either Esc
#[test]
#[allow(clippy::disallowed_methods)]
fn launch_options_esc_dismissal_priority() {
    let (mut log, log_path) = common::create_test_log("launch_options_esc_dismissal_priority");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    // Open LaunchOptions modal
    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should be LaunchOptions (log: {log_hint})"
    );
    writeln!(log, "Opened LaunchOptions modal").expect("write log");

    // Navigate to "Agent UI Style" (index 13, an enum field) and open the
    // inline popup via Space.
    if let Some(modal) = &mut vm.active_modal {
        if let ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 13; // Agent UI Style
            view_model.active_column = LaunchOptionsColumn::Options;
        }
    }

    let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    let _ = vm.handle_key_event(space);

    // Verify inline popup is open
    let popup_open = if let Some(modal) = &vm.active_modal {
        if let ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.inline_enum_popup.is_some()
        } else {
            false
        }
    } else {
        false
    };
    assert!(
        popup_open,
        "Inline enum popup should be open after Space on Agent UI Style (log: {log_hint})"
    );
    writeln!(log, "Inline enum popup opened").expect("write log");

    // First Esc: should close inline popup only, modal stays open
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    let handled = vm.handle_key_event(esc);
    assert!(handled, "First Esc should be handled (log: {log_hint})");
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should remain open after first Esc (inline popup dismissed) (log: {log_hint})"
    );
    assert!(
        vm.active_modal.is_some(),
        "active_modal should still exist after first Esc (log: {log_hint})"
    );

    // Verify inline popup is now closed
    let popup_still_open = if let Some(modal) = &vm.active_modal {
        if let ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.inline_enum_popup.is_some()
        } else {
            false
        }
    } else {
        false
    };
    assert!(
        !popup_still_open,
        "Inline popup should be closed after first Esc (log: {log_hint})"
    );
    assert!(
        !vm.exit_confirmation_armed,
        "Exit should not be armed after first Esc (log: {log_hint})"
    );
    writeln!(log, "First Esc: inline popup closed, modal still open").expect("write log");

    // Second Esc: should close the modal
    let handled = vm.handle_key_event(esc);
    assert!(handled, "Second Esc should be handled (log: {log_hint})");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should be closed after second Esc (log: {log_hint})"
    );
    assert!(
        vm.active_modal.is_none(),
        "active_modal should be cleared after second Esc (log: {log_hint})"
    );
    assert!(
        !vm.exit_confirmation_armed,
        "Exit should not be armed after closing modal (log: {log_hint})"
    );
    writeln!(log, "Second Esc: modal closed, no exit armed").expect("write log");

    tracing::info!("OK. Log: {log_hint}");
}

/// Verifies that the BranchSearch modal opens and closes cleanly with Esc
/// without arming exit confirmation.
#[test]
fn branch_modal_esc_dismissal() {
    let (mut log, log_path) = common::create_test_log("branch_modal_esc_dismissal");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model();
    vm.change_focus(DashboardFocusState::DraftTask(0));

    // Open the BranchSearch modal
    vm.open_modal(ModalState::BranchSearch);

    writeln!(log, "After open: modal_state={:?}", vm.modal_state).expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::BranchSearch,
        "Modal should be BranchSearch (log: {log_hint})"
    );
    assert!(
        vm.active_modal.is_some(),
        "active_modal should be set for BranchSearch (log: {log_hint})"
    );

    // Press Esc to dismiss
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    let handled = vm.handle_key_event(esc);

    writeln!(log, "After Esc: modal_state={:?}", vm.modal_state).expect("write log");
    writeln!(log, "After Esc: exit_armed={}", vm.exit_confirmation_armed).expect("write log");

    assert!(handled, "Esc should be handled (log: {log_hint})");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should be closed after Esc (log: {log_hint})"
    );
    assert!(
        vm.active_modal.is_none(),
        "active_modal should be cleared after Esc (log: {log_hint})"
    );
    assert!(
        !vm.exit_confirmation_armed,
        "Exit confirmation should not be armed after closing branch modal (log: {log_hint})"
    );

    tracing::info!("OK. Log: {log_hint}");
}

/// Verifies that selecting a non-first repository in the modal applies the correct repo to the draft card.
#[test]
fn repository_selection_applies_correct_repo() {
    let (mut log, log_path) = common::create_test_log("repo_selection");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Focus on the first draft card
    vm.focus_element = DashboardFocusState::DraftTask(0);

    // Open the repository search modal
    vm.open_modal(ModalState::RepositorySearch);

    // Check that repository_selector was created
    let repo_selector =
        vm.repository_selector.as_ref().expect("repository_selector should be created");
    let initial_repos_count = repo_selector.rows().len();
    writeln!(log, "Repository selector has {} repos", initial_repos_count).expect("write log");
    assert!(
        initial_repos_count >= 2,
        "Need at least 2 repos for this test (log: {log_hint})"
    );

    // Log initial state
    writeln!(log, "Initial selected_index: {}", repo_selector.highlight()).expect("write log");
    for (i, item) in repo_selector.visible_items().enumerate() {
        writeln!(
            log,
            "Repo[{}]: id={}, match_fields={:?}, highlighted={}",
            i,
            item.id,
            item.match_fields,
            i == repo_selector.highlight()
        )
        .expect("write log");
    }

    // Log the repository_display_to_info mapping
    writeln!(log, "repository_display_to_info:").expect("write log");
    for (display, (path, id)) in &vm.repository_display_to_info {
        writeln!(log, "  '{}' -> (path={}, id={})", display, path, id).expect("write log");
    }

    // Get the second repository's info before navigating
    let second_repo_id = repo_selector.row_item(1).expect("second row").id.clone();
    let second_repo_path = vm
        .raw_repositories
        .iter()
        .find(|repo| repo.id == second_repo_id)
        .expect("the second row's repository is in the catalog")
        .path
        .clone();
    writeln!(
        log,
        "Second repo: id={}, path={}",
        second_repo_id, second_repo_path
    )
    .expect("write log");

    // Navigate down once to select the second item
    let down_key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
    assert!(
        vm.handle_keyboard_operation(KeyboardOperation::MoveToNextLine, &down_key),
        "Down key should be handled (log: {log_hint})"
    );

    // Check that selected_index changed
    let repo_selector = vm.repository_selector.as_ref().expect("repository_selector still exists");
    writeln!(
        log,
        "After Down: selected_index={}",
        repo_selector.highlight()
    )
    .expect("write log");
    assert_eq!(
        repo_selector.highlight(),
        1,
        "selected_index should be 1 after pressing Down (log: {log_hint})"
    );

    // Press Enter to select the repository
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    assert!(
        vm.handle_keyboard_operation(KeyboardOperation::ActivateCurrentItem, &enter_key),
        "Enter key should be handled (log: {log_hint})"
    );

    // Check that the modal was closed
    assert!(
        vm.repository_selector.is_none(),
        "repository_selector should be cleared after selection (log: {log_hint})"
    );

    // Check that the correct repository was applied to the draft card
    let draft_card = &vm.draft_cards[0];
    writeln!(
        log,
        "Draft card after selection: repository={}, repository_id={:?}",
        draft_card.repository, draft_card.repository_id
    )
    .expect("write log");

    assert_eq!(
        draft_card.repository_id.as_deref(),
        Some(second_repo_id.as_str()),
        "Draft card should have the second repo's ID, not the first (log: {log_hint})"
    );
    assert_eq!(
        draft_card.repository, second_repo_path,
        "Draft card should have the second repo's path (log: {log_hint})"
    );
}

/// Verifies that typing and backspace work correctly in the repository search modal.
/// The search query should filter the repository list using fuzzy matching.
#[test]
fn repository_search_filters_with_typing_and_backspace() {
    let (mut log, log_path) = common::create_test_log("repo_search_filter");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();

    // Focus on the first draft card
    vm.focus_element = DashboardFocusState::DraftTask(0);

    // Open the repository search modal
    vm.open_modal(ModalState::RepositorySearch);

    // Check initial state
    let repo_selector =
        vm.repository_selector.as_ref().expect("repository_selector should be created");
    let initial_repos_count = repo_selector.rows().len();
    writeln!(log, "Initial repos count: {}", initial_repos_count).expect("write log");
    assert!(
        initial_repos_count >= 2,
        "Need at least 2 repos for this test (log: {log_hint})"
    );
    assert_eq!(
        repo_selector.filter(),
        "",
        "Search query should start empty (log: {log_hint})"
    );

    // Type a character that should match some repos
    let char_key = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::empty());
    assert!(
        vm.handle_key_event(char_key),
        "Character input should be handled (log: {log_hint})"
    );

    // Check that search_query was updated
    let repo_selector = vm.repository_selector.as_ref().expect("repository_selector still exists");
    writeln!(
        log,
        "After typing 's': search_query='{}'",
        repo_selector.filter()
    )
    .expect("write log");
    writeln!(log, "Filtered repos count: {}", repo_selector.rows().len()).expect("write log");
    assert_eq!(
        repo_selector.filter(),
        "s",
        "Search query should be 's' after typing (log: {log_hint})"
    );

    // Type another character
    let char_key2 = KeyEvent::new(KeyCode::Char('e'), KeyModifiers::empty());
    assert!(
        vm.handle_key_event(char_key2),
        "Second character input should be handled (log: {log_hint})"
    );

    let repo_selector = vm.repository_selector.as_ref().expect("repository_selector still exists");
    writeln!(
        log,
        "After typing 'e': search_query='{}'",
        repo_selector.filter()
    )
    .expect("write log");
    assert_eq!(
        repo_selector.filter(),
        "se",
        "Search query should be 'se' after typing (log: {log_hint})"
    );

    // Use backspace to delete a character
    let backspace_key = KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty());
    assert!(
        vm.handle_key_event(backspace_key),
        "Backspace should be handled (log: {log_hint})"
    );

    let repo_selector = vm.repository_selector.as_ref().expect("repository_selector still exists");
    writeln!(
        log,
        "After backspace: search_query='{}'",
        repo_selector.filter()
    )
    .expect("write log");
    assert_eq!(
        repo_selector.filter(),
        "s",
        "Search query should be 's' after backspace (log: {log_hint})"
    );

    // Backspace again to clear the search
    assert!(
        vm.handle_key_event(backspace_key),
        "Second backspace should be handled (log: {log_hint})"
    );

    let repo_selector = vm.repository_selector.as_ref().expect("repository_selector still exists");
    writeln!(
        log,
        "After second backspace: search_query='{}'",
        repo_selector.filter()
    )
    .expect("write log");
    writeln!(
        log,
        "Final filtered repos count: {}",
        repo_selector.rows().len()
    )
    .expect("write log");
    assert_eq!(
        repo_selector.filter(),
        "",
        "Search query should be empty after clearing (log: {log_hint})"
    );
    assert_eq!(
        repo_selector.rows().len(),
        initial_repos_count,
        "All repos should be visible when search is cleared (log: {log_hint})"
    );
}
