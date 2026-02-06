// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for entering a filesystem path in the repository picker modal.

mod common;

use ah_tui::settings::KeyboardOperation;
use ah_tui::view_model::agents_selector_model::{FilteredOption, ModalType};
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{DashboardFocusState, ModalState};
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
    writeln!(
        log,
        "modal input_value: {}",
        vm.active_modal.as_ref().map(|m| m.input_value.as_str()).unwrap_or("<no modal>")
    )
    .expect("write log");

    let enter_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled =
        vm.handle_keyboard_operation(KeyboardOperation::ActivateCurrentItem, &enter_event);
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
    let missing_path = tmp_dir.path().join("definitely-missing").to_string_lossy().to_string();

    let mut vm = common::build_view_model_with_repos();
    let original_repo = vm.draft_cards[0].repository.clone();
    vm.focus_element = DashboardFocusState::DraftTask(0);

    vm.open_modal(ModalState::RepositorySearch);
    for ch in missing_path.chars() {
        vm.handle_char_input(ch);
    }

    writeln!(log, "typed missing repository path: {}", missing_path).expect("write log");

    let enter_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled =
        vm.handle_keyboard_operation(KeyboardOperation::ActivateCurrentItem, &enter_event);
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

#[test]
fn repository_modal_shows_manual_path_hint_and_selected_value_when_list_is_empty() {
    let (mut log, log_path) = common::create_test_log("repository_modal_shows_manual_path_hint");

    let mut vm = common::build_view_model_with_repos();
    let selected_repo = std::env::current_dir().expect("cwd").display().to_string();
    vm.available_repositories.clear();
    vm.draft_cards[0].repository = selected_repo.clone();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::RepositorySelector;
    }

    vm.open_modal(ModalState::RepositorySearch);

    writeln!(
        log,
        "status_message={:?}",
        vm.status_bar.status_message.as_deref()
    )
    .expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        vm.status_bar
            .status_message
            .as_deref()
            .unwrap_or_default()
            .contains("type any directory path"),
        "expected repository hint message after opening modal (log: {})",
        log_hint
    );

    let modal = vm
        .active_modal
        .as_ref()
        .unwrap_or_else(|| panic!("expected repository modal open (log: {})", log_hint));
    match &modal.modal_type {
        ModalType::Search { placeholder } => {
            assert!(
                placeholder.contains("press Enter"),
                "expected placeholder to mention manual path entry (log: {})",
                log_hint
            );
        }
        other => panic!(
            "expected search modal for repository selection, got {:?} (log: {})",
            other, log_hint
        ),
    }

    let option_texts = modal
        .filtered_options
        .iter()
        .filter_map(|option| match option {
            FilteredOption::Option { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        option_texts.contains(&selected_repo.as_str()),
        "expected current repository value to stay selectable when options are empty (log: {})",
        log_hint
    );
}

#[test]
fn repository_loader_filters_tmp_missing_and_duplicate_entries() {
    let (mut log, log_path) =
        common::create_test_log("repository_loader_filters_tmp_missing_duplicates");

    let mut vm = common::build_view_model_with_repos();

    let temp_root = std::env::temp_dir();
    let mut stable_dir = std::env::current_dir().expect("cwd");
    if stable_dir.starts_with(&temp_root) {
        stable_dir = std::path::PathBuf::from("/");
    }
    assert!(
        stable_dir.is_dir(),
        "expected stable test directory to exist and be a directory"
    );

    let temp_repo = tempfile::tempdir().expect("tempdir");
    let tmp_path = temp_repo.path().display().to_string();
    let missing_path = temp_repo.path().join("missing").display().to_string();
    let stable_path = stable_dir.display().to_string();

    vm.handle_repositories_loaded(vec![
        "".to_string(),
        stable_path.clone(),
        stable_path.clone(),
        tmp_path.clone(),
        missing_path,
    ]);

    writeln!(
        log,
        "available_repositories={:?}",
        vm.available_repositories
    )
    .expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        vm.available_repositories,
        vec![stable_path],
        "expected tmp/missing/duplicate repository entries to be removed (log: {})",
        log_hint
    );
}

#[test]
fn repository_modal_suggests_directories_for_typed_path_prefix() {
    let (mut log, log_path) = common::create_test_log("repository_modal_directory_prefix_suggest");

    let root = tempfile::tempdir().expect("tempdir");
    let beta = root.path().join("beta");
    let beta_tools = root.path().join("beta-tools");
    std::fs::create_dir_all(&beta).expect("create beta");
    std::fs::create_dir_all(&beta_tools).expect("create beta-tools");
    std::fs::write(root.path().join("beta.txt"), "file").expect("create file");

    let typed_prefix = format!("{}/b", root.path().display());

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::RepositorySearch);
    for ch in typed_prefix.chars() {
        vm.handle_char_input(ch);
    }

    let modal = vm.active_modal.as_ref().expect("repository modal should remain open");
    let option_texts = modal
        .filtered_options
        .iter()
        .filter_map(|option| match option {
            FilteredOption::Option { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();

    writeln!(log, "typed_prefix={typed_prefix}").expect("write log");
    writeln!(log, "option_texts={option_texts:?}").expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        option_texts.contains(&beta.to_string_lossy().as_ref()),
        "expected beta directory suggestion (log: {})",
        log_hint
    );
    assert!(
        option_texts.contains(&beta_tools.to_string_lossy().as_ref()),
        "expected beta-tools directory suggestion (log: {})",
        log_hint
    );
    assert!(
        !option_texts.iter().any(|text| text.ends_with("beta.txt")),
        "files must not be shown in directory suggestions (log: {})",
        log_hint
    );
}

#[test]
fn repository_modal_lists_child_directories_when_typing_directory_level() {
    let (mut log, log_path) = common::create_test_log("repository_modal_directory_level_listing");

    let root = tempfile::tempdir().expect("tempdir");
    let alpha = root.path().join("alpha");
    let bravo = root.path().join("bravo");
    std::fs::create_dir_all(&alpha).expect("create alpha");
    std::fs::create_dir_all(&bravo).expect("create bravo");

    let typed_root = format!("{}/", root.path().display());

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::RepositorySearch);
    for ch in typed_root.chars() {
        vm.handle_char_input(ch);
    }

    let modal = vm.active_modal.as_ref().expect("repository modal should remain open");
    let option_texts = modal
        .filtered_options
        .iter()
        .filter_map(|option| match option {
            FilteredOption::Option { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();

    writeln!(log, "typed_root={typed_root}").expect("write log");
    writeln!(log, "option_texts={option_texts:?}").expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    let normalized_root = root.path().to_string_lossy().to_string();
    assert!(
        option_texts.iter().any(|text| {
            text == &normalized_root || text.trim_end_matches('/') == normalized_root
        }),
        "expected current directory level to stay selectable (log: {})",
        log_hint
    );
    assert!(
        option_texts.contains(&alpha.to_string_lossy().as_ref()),
        "expected alpha directory suggestion (log: {})",
        log_hint
    );
    assert!(
        option_texts.contains(&bravo.to_string_lossy().as_ref()),
        "expected bravo directory suggestion (log: {})",
        log_hint
    );
}
