// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for entering a filesystem path in the repository picker modal.

mod common;

use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{DashboardFocusState, ModalState};
use ah_tui::settings::KeyboardOperation;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::io::Write;

#[test]
fn repository_modal_accepts_directory_path_input() {
    let (mut log, log_path) = common::create_test_log("repository_modal_directory_path_input");

    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let tmp_path = tmp_dir.path().to_string_lossy().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::RepositorySelector;
    }

    vm.open_modal(ModalState::RepositorySearch);
    assert_eq!(
        vm.modal_state,
        ModalState::RepositorySearch,
        "{}",
        common::format_log_hint(&log_path, &mut log)
    );

    for ch in tmp_path.chars() {
        vm.handle_char_input(ch);
    }
    writeln!(log, "typed repository path: {}", tmp_path).expect("write log");
    writeln!(log, "modal_state before activate: {:?}", vm.modal_state).expect("write log");
    writeln!(log, "modal input_value: {}", vm.active_modal.as_ref().map(|m| m.input_value.as_str()).unwrap_or("<no modal>")).expect("write log");

    let enter_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled = vm.handle_keyboard_operation(KeyboardOperation::ActivateCurrentItem, &enter_event);
    writeln!(log, "activate_current_item handled: {}", handled).expect("write log");

    assert!(handled, "{}", common::format_log_hint(&log_path, &mut log));
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "{}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.draft_cards[0].repository,
        tmp_path,
        "{}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.draft_cards[0].focus_element,
        CardFocusElement::TaskDescription,
        "{}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        vm.draft_cards[0].dirty_generation > 0,
        "{}",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[test]
fn repository_modal_rejects_nonexistent_directory_path_input() {
    let (mut log, log_path) =
        common::create_test_log("repository_modal_rejects_nonexistent_path_input");

    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let missing_path = tmp_dir
        .path()
        .join("definitely-missing")
        .to_string_lossy()
        .to_string();

    let mut vm = common::build_view_model_with_repos();
    let original_repo = vm.draft_cards[0].repository.clone();
    vm.focus_element = DashboardFocusState::DraftTask(0);

    vm.open_modal(ModalState::RepositorySearch);
    for ch in missing_path.chars() {
        vm.handle_char_input(ch);
    }

    writeln!(log, "typed missing repository path: {}", missing_path).expect("write log");

    let enter_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled = vm.handle_keyboard_operation(KeyboardOperation::ActivateCurrentItem, &enter_event);
    writeln!(log, "activate_current_item handled: {}", handled).expect("write log");

    assert!(handled, "{}", common::format_log_hint(&log_path, &mut log));
    assert_eq!(
        vm.modal_state,
        ModalState::RepositorySearch,
        "{}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.draft_cards[0].repository,
        original_repo,
        "{}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        vm.status_bar
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("Directory does not exist"),
        "{}",
        common::format_log_hint(&log_path, &mut log)
    );
}
