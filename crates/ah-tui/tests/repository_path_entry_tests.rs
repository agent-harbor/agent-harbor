// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for entering a filesystem path in the repository picker modal.

mod common;

use ah_tui::settings::KeyboardOperation;
use ah_tui::view_model::agents_selector_model::{FilteredOption, ModalType, Msg};
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{DashboardFocusState, ModalState, MouseAction};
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
fn repository_modal_accepts_bare_relative_directory_path_input() {
    let (mut log, log_path) =
        common::create_test_log("repository_modal_accepts_bare_relative_directory_path_input");

    let relative_dir = tempfile::Builder::new()
        .prefix("repo-selector-relative-path-")
        .tempdir_in(".")
        .expect("tempdir in cwd");
    let relative_name = relative_dir
        .path()
        .file_name()
        .expect("directory name")
        .to_string_lossy()
        .to_string();
    let expected_path = relative_dir
        .path()
        .canonicalize()
        .expect("canonical path")
        .to_string_lossy()
        .to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::RepositorySelector;
    }

    vm.open_modal(ModalState::RepositorySearch);
    for ch in relative_name.chars() {
        vm.handle_char_input(ch);
    }

    writeln!(log, "typed relative path: {}", relative_name).expect("write log");

    let enter_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled =
        vm.handle_keyboard_operation(KeyboardOperation::ActivateCurrentItem, &enter_event);
    writeln!(log, "activate_current_item handled: {}", handled).expect("write log");

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(handled, "expected Enter to be handled (log: {})", log_hint);
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "expected modal to close after accepting relative path (log: {})",
        log_hint
    );
    assert_eq!(
        vm.draft_cards[0].repository, expected_path,
        "expected selected repo to resolve to canonical path (log: {})",
        log_hint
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
fn repository_modal_does_not_accept_unrelated_highlighted_suggestion_for_missing_path() {
    let (mut log, log_path) = common::create_test_log(
        "repository_modal_does_not_accept_unrelated_highlighted_suggestion_for_missing_path",
    );

    let root = tempfile::tempdir().expect("tempdir");
    let existing_parent = root.path().join("existing-parent");
    std::fs::create_dir_all(&existing_parent).expect("create existing parent");
    let missing_path = root.path().join("definitely-missing-child").to_string_lossy().to_string();

    let mut vm = common::build_view_model_with_repos();
    let original_repo = vm.draft_cards[0].repository.clone();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::RepositorySearch);

    for ch in missing_path.chars() {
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
    writeln!(log, "missing_path={missing_path}").expect("write log");
    writeln!(log, "option_texts={option_texts:?}").expect("write log");

    let enter_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled =
        vm.handle_keyboard_operation(KeyboardOperation::ActivateCurrentItem, &enter_event);
    writeln!(log, "activate_current_item handled: {}", handled).expect("write log");

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(handled, "expected Enter to be handled (log: {})", log_hint);
    assert_eq!(
        vm.modal_state,
        ModalState::RepositorySearch,
        "expected missing path to keep the repository modal open even when suggestions exist (log: {})",
        log_hint
    );
    assert_eq!(
        vm.draft_cards[0].repository, original_repo,
        "expected repository to remain unchanged for an unrelated missing path (log: {})",
        log_hint
    );
    assert!(
        vm.status_bar
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("Directory does not exist"),
        "expected missing-path error when highlighted suggestions do not match the typed prefix (log: {})",
        log_hint
    );
}

#[test]
fn repository_modal_keeps_missing_path_list_empty_while_showing_error_feedback() {
    let (mut log, log_path) = common::create_test_log(
        "repository_modal_keeps_missing_path_list_empty_while_showing_error_feedback",
    );

    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let missing_path = tmp_dir.path().join("definitely-missing").to_string_lossy().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::RepositorySearch);

    for ch in missing_path.chars() {
        vm.handle_char_input(ch);
    }

    let enter_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled =
        vm.handle_keyboard_operation(KeyboardOperation::ActivateCurrentItem, &enter_event);

    let modal = vm.active_modal.as_ref().expect("repository modal should remain open");
    let option_texts = modal
        .filtered_options
        .iter()
        .filter_map(|option| match option {
            FilteredOption::Option { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();

    writeln!(log, "missing_path={missing_path}").expect("write log");
    writeln!(log, "handled={handled}").expect("write log");
    writeln!(log, "option_texts={option_texts:?}").expect("write log");

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(handled, "expected Enter to be handled (log: {})", log_hint);
    assert!(
        option_texts.is_empty(),
        "expected missing-path repository modal to keep the suggestion list empty instead of re-inserting the typed missing path (log: {})",
        log_hint
    );
    assert!(
        vm.status_bar
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("Directory does not exist"),
        "expected missing-path error feedback to remain visible when the list is empty (log: {})",
        log_hint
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
fn repository_modal_suggests_directories_for_bare_relative_prefix() {
    let (mut log, log_path) =
        common::create_test_log("repository_modal_bare_relative_prefix_suggest");

    let relative_dir = tempfile::Builder::new()
        .prefix("repo-selector-relative-suggest-")
        .tempdir_in(".")
        .expect("tempdir in cwd");
    let relative_name = relative_dir
        .path()
        .file_name()
        .expect("directory name")
        .to_string_lossy()
        .to_string();
    let typed_prefix: String = relative_name
        .chars()
        .take(relative_name.chars().count().saturating_sub(1))
        .collect();
    assert!(!typed_prefix.is_empty(), "typed prefix should not be empty");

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

    let expected_path = relative_dir
        .path()
        .canonicalize()
        .expect("canonical path")
        .to_string_lossy()
        .to_string();

    writeln!(log, "typed_prefix={typed_prefix}").expect("write log");
    writeln!(log, "option_texts={option_texts:?}").expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        option_texts.contains(&expected_path.as_str()),
        "expected canonical directory suggestion for bare relative prefix (log: {})",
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

#[test]
fn control_draft_replace_updates_repository_modal_search_query() {
    let (mut log, log_path) =
        common::create_test_log("control_draft_replace_updates_repository_modal_search_query");

    let root = tempfile::tempdir().expect("tempdir");
    let alpha = root.path().join("alpha");
    let bravo = root.path().join("bravo");
    std::fs::create_dir_all(&alpha).expect("create alpha");
    std::fs::create_dir_all(&bravo).expect("create bravo");

    let typed_root = format!("{}/", root.path().display());
    let normalized_root = root.path().to_string_lossy().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::RepositorySelector;
    }
    vm.open_modal(ModalState::RepositorySearch);

    let (reply_tx, _reply_rx) = crossbeam_channel::bounded(1);
    vm.update(Msg::ControlSetDraftText {
        draft_index: 0,
        text: typed_root.clone(),
        reply: reply_tx,
    })
    .expect("control replacement should update modal search query");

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
    writeln!(log, "modal_input={}", modal.input_value).expect("write log");
    writeln!(log, "option_texts={option_texts:?}").expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        modal.input_value, typed_root,
        "expected control replacement to update repository modal input value (log: {})",
        log_hint
    );
    assert_eq!(
        vm.repository_selector
            .as_ref()
            .expect("repository selector state should exist")
            .search_query,
        typed_root,
        "expected repository selector search query to stay in sync with modal input value (log: {})",
        log_hint
    );
    assert!(
        option_texts.iter().any(|text| {
            *text == normalized_root || text.trim_end_matches('/') == normalized_root
        }),
        "expected typed directory level to stay selectable after control replacement (log: {})",
        log_hint
    );
    assert!(
        option_texts.contains(&alpha.to_string_lossy().as_ref()),
        "expected alpha directory suggestion after control replacement (log: {})",
        log_hint
    );
    assert!(
        option_texts.contains(&bravo.to_string_lossy().as_ref()),
        "expected bravo directory suggestion after control replacement (log: {})",
        log_hint
    );
}

/// DS-157 regression: Arrow keys navigate the suggestion list and Enter accepts
/// the highlighted suggestion. Previously `build_repository_search_options` returned
/// `selected_index = None` when the user was typing, so no suggestion was marked
/// selected and arrow-key / Enter selection appeared broken.
#[test]
fn repository_modal_arrow_key_selects_suggestion() {
    let (mut log, log_path) =
        common::create_test_log("repository_modal_arrow_key_selects_suggestion");

    let root = tempfile::tempdir().expect("tempdir");
    let alpha = root.path().join("alpha");
    let bravo = root.path().join("bravo");
    let charlie = root.path().join("charlie");
    std::fs::create_dir_all(&alpha).expect("create alpha");
    std::fs::create_dir_all(&bravo).expect("create bravo");
    std::fs::create_dir_all(&charlie).expect("create charlie");

    let typed_root = format!("{}/", root.path().display());

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::RepositorySearch);
    for ch in typed_root.chars() {
        vm.handle_char_input(ch);
    }

    // After typing, the first suggestion should be auto-selected.
    let modal = vm.active_modal.as_ref().expect("modal should be open");
    let first_selected = modal
        .filtered_options
        .iter()
        .find(|opt| matches!(opt, FilteredOption::Option { selected: true, .. }));
    assert!(
        first_selected.is_some(),
        "expected first suggestion to be auto-selected after typing (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    writeln!(log, "first selected: {:?}", first_selected).expect("write log");

    // Press Down twice to navigate to the third suggestion.
    let down_event = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
    vm.handle_keyboard_operation(KeyboardOperation::MoveToNextLine, &down_event);
    vm.handle_keyboard_operation(KeyboardOperation::MoveToNextLine, &down_event);

    // The selected option should now be the third one (index 2 relative to suggestions,
    // but the root dir itself is suggestion 0, so Down→Down lands on suggestion 2).
    let modal = vm.active_modal.as_ref().expect("modal should still be open");
    let selected_idx = modal.selected_index;
    writeln!(log, "selected_index after 2 Downs: {}", selected_idx).expect("write log");

    // Press Enter to accept the highlighted suggestion.
    let enter_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled =
        vm.handle_keyboard_operation(KeyboardOperation::ActivateCurrentItem, &enter_event);

    writeln!(log, "activate handled: {}", handled).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        handled,
        "Enter should accept the selected suggestion (log: {})",
        log_hint
    );
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "modal should close after accepting suggestion (log: {})",
        log_hint
    );

    // The selected repository should be one of the child directories.
    let selected_repo = &vm.draft_cards[0].repository;
    let valid_paths = [
        root.path().to_string_lossy().to_string(),
        alpha.to_string_lossy().to_string(),
        bravo.to_string_lossy().to_string(),
        charlie.to_string_lossy().to_string(),
    ];
    assert!(
        valid_paths.contains(selected_repo),
        "expected selected repo to be one of the suggestions, got: {} (log: {})",
        selected_repo,
        log_hint
    );
}

#[test]
fn repository_modal_accepts_arrow_selected_directory_suggestion() {
    let (mut log, log_path) =
        common::create_test_log("repository_modal_accepts_arrow_selected_suggestion");

    let root = tempfile::tempdir().expect("tempdir");
    let alpha = root.path().join("alpha");
    let amber = root.path().join("amber");
    std::fs::create_dir_all(&alpha).expect("create alpha");
    std::fs::create_dir_all(&amber).expect("create amber");

    // Deliberately type a non-existent suffix so Enter must honor the
    // highlighted suggestion instead of validating the raw input.
    let typed_prefix = format!("{}/a", root.path().display());
    let target_suggestion = amber.to_string_lossy().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::RepositorySearch);
    for ch in typed_prefix.chars() {
        vm.handle_char_input(ch);
    }

    let selected_option_text = |vm: &ah_tui::view_model::ViewModel| -> Option<String> {
        vm.active_modal
            .as_ref()
            .and_then(|modal| modal.filtered_options.get(modal.selected_index))
            .and_then(|option| match option {
                FilteredOption::Option { text, .. } => Some(text.clone()),
                _ => None,
            })
    };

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
        option_texts.contains(&alpha.to_string_lossy().as_ref()),
        "expected alpha suggestion (log: {})",
        log_hint
    );
    assert!(
        option_texts.contains(&target_suggestion.as_str()),
        "expected amber suggestion (log: {})",
        log_hint
    );

    let selected_before = selected_option_text(&vm);
    writeln!(log, "selected_before={selected_before:?}").expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_ne!(
        selected_before.as_deref(),
        Some(target_suggestion.as_str()),
        "test setup expected target suggestion to require arrow navigation (log: {})",
        log_hint
    );

    let moved = vm.handle_keyboard_operation(
        KeyboardOperation::MoveToNextLine,
        &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    );
    let selected_after = selected_option_text(&vm);
    writeln!(log, "moved={moved}").expect("write log");
    writeln!(log, "selected_after={selected_after:?}").expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        moved,
        "expected arrow navigation to be handled by repository modal (log: {})",
        log_hint
    );
    assert_eq!(
        selected_after.as_deref(),
        Some(target_suggestion.as_str()),
        "expected Down arrow to highlight amber suggestion (log: {})",
        log_hint
    );

    let handled = vm.handle_keyboard_operation(
        KeyboardOperation::ActivateCurrentItem,
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );
    writeln!(log, "activate_handled={handled}").expect("write log");
    writeln!(log, "selected_repository={}", vm.draft_cards[0].repository).expect("write log");
    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    writeln!(log, "error={:?}", vm.status_bar.error_message).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        handled,
        "expected Enter handling in repository modal (log: {})",
        log_hint
    );
    assert_eq!(
        vm.draft_cards[0].repository, target_suggestion,
        "expected highlighted suggestion to be applied (log: {})",
        log_hint
    );
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "expected modal to close after accepting suggestion (log: {})",
        log_hint
    );
    assert!(
        vm.active_modal.is_none(),
        "expected active_modal to clear after accepting suggestion (log: {})",
        log_hint
    );
    assert!(
        vm.status_bar.error_message.is_none(),
        "expected no error after accepting suggestion (log: {})",
        log_hint
    );
}

/// DS-157 regression: Up arrow wraps to last suggestion in repository modal.
#[test]
fn repository_modal_up_arrow_wraps_to_last_suggestion() {
    let (mut log, log_path) = common::create_test_log("repository_modal_up_arrow_wraps_to_last");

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

    // First suggestion (index 0) should be auto-selected.
    let modal = vm.active_modal.as_ref().expect("modal");
    let initial_index = modal.selected_index;
    writeln!(log, "initial selected_index: {}", initial_index).expect("write log");
    assert_eq!(
        initial_index, 0,
        "expected first suggestion selected initially"
    );

    // Press Up — should wrap to the last suggestion.
    let up_event = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
    vm.handle_keyboard_operation(KeyboardOperation::MoveToPreviousLine, &up_event);

    let modal = vm.active_modal.as_ref().expect("modal");
    let wrapped_index = modal.selected_index;
    let num_options = modal.filtered_options.len();
    writeln!(
        log,
        "wrapped_index: {}, num_options: {}",
        wrapped_index, num_options
    )
    .expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        wrapped_index,
        num_options - 1,
        "Up from first suggestion should wrap to last (log: {})",
        log_hint
    );
}

/// DS-158 regression: Mouse click on a suggestion accepts it and closes the modal.
/// Verifies that `MouseAction::ModalSelectOption(index)` for repository search modals
/// correctly applies the selection via `apply_modal_selection`.
#[test]
fn repository_modal_mouse_click_selects_suggestion() {
    let (mut log, log_path) =
        common::create_test_log("repository_modal_mouse_click_selects_suggestion");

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

    // Find the index of "bravo" in the suggestions.
    let modal = vm.active_modal.as_ref().expect("modal");
    let bravo_str = bravo.to_string_lossy().to_string();
    let bravo_index = modal
        .filtered_options
        .iter()
        .position(|opt| matches!(opt, FilteredOption::Option { text, .. } if text == &bravo_str));
    writeln!(log, "bravo index in filtered_options: {:?}", bravo_index).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    let bravo_index =
        bravo_index.unwrap_or_else(|| panic!("bravo should be in suggestions (log: {})", log_hint));

    // Simulate mouse click on the bravo suggestion via ModalSelectOption.
    vm.perform_mouse_action(MouseAction::ModalSelectOption(bravo_index));

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "modal should close after mouse click on suggestion (log: {})",
        log_hint
    );
    assert_eq!(
        vm.draft_cards[0].repository, bravo_str,
        "selected repository should be the clicked suggestion (log: {})",
        log_hint
    );
}

#[test]
fn repository_modal_accepts_mouse_selected_directory_suggestion() {
    let (mut log, log_path) =
        common::create_test_log("repository_modal_accepts_mouse_selected_suggestion");

    let root = tempfile::tempdir().expect("tempdir");
    let alpha = root.path().join("alpha");
    let amber = root.path().join("amber");
    std::fs::create_dir_all(&alpha).expect("create alpha");
    std::fs::create_dir_all(&amber).expect("create amber");

    let typed_prefix = format!("{}/a", root.path().display());
    let target_suggestion = alpha.to_string_lossy().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::RepositorySearch);
    for ch in typed_prefix.chars() {
        vm.handle_char_input(ch);
    }

    let modal = vm.active_modal.as_ref().expect("repository modal should remain open");
    let option_index = modal
        .filtered_options
        .iter()
        .position(|option| {
            matches!(
                option,
                FilteredOption::Option { text, .. } if text == &target_suggestion
            )
        })
        .expect("target suggestion should be present");

    writeln!(log, "typed_prefix={typed_prefix}").expect("write log");
    writeln!(log, "target_suggestion={target_suggestion}").expect("write log");
    writeln!(log, "option_index={option_index}").expect("write log");

    vm.perform_mouse_action(MouseAction::ModalSelectOption(option_index));
    writeln!(log, "selected_repository={}", vm.draft_cards[0].repository).expect("write log");
    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    writeln!(log, "error={:?}", vm.status_bar.error_message).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        vm.draft_cards[0].repository, target_suggestion,
        "expected clicked suggestion to be applied (log: {})",
        log_hint
    );
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "expected modal to close after mouse selection (log: {})",
        log_hint
    );
    assert!(
        vm.active_modal.is_none(),
        "expected active_modal to clear after mouse selection (log: {})",
        log_hint
    );
    assert!(
        vm.status_bar.error_message.is_none(),
        "expected no error after mouse selection (log: {})",
        log_hint
    );
}

#[test]
fn repository_selector_specialized_model_shows_directory_suggestions_for_path_prefix() {
    let (mut log, log_path) =
        common::create_test_log("repository_selector_specialized_model_path_prefix");

    let root = tempfile::tempdir().expect("tempdir");
    let alpha = root.path().join("alpha");
    let amber = root.path().join("amber");
    std::fs::create_dir_all(&alpha).expect("create alpha");
    std::fs::create_dir_all(&amber).expect("create amber");

    let typed_prefix = format!("{}/a", root.path().display());

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::RepositorySearch);

    for ch in typed_prefix.chars() {
        vm.handle_key_event(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }

    let repo_selector = vm.repository_selector.as_ref().expect("repository selector");
    let visible_paths = repo_selector
        .filtered_repositories
        .iter()
        .map(|item| item.full_path.clone())
        .collect::<Vec<_>>();

    writeln!(log, "typed_prefix={typed_prefix}").expect("write log");
    writeln!(log, "visible_paths={visible_paths:?}").expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        visible_paths.contains(&alpha.to_string_lossy().to_string()),
        "expected alpha path suggestion in specialized selector (log: {})",
        log_hint
    );
    assert!(
        visible_paths.contains(&amber.to_string_lossy().to_string()),
        "expected amber path suggestion in specialized selector (log: {})",
        log_hint
    );
}

#[test]
fn repository_selector_specialized_enter_accepts_directory_suggestion() {
    let (mut log, log_path) =
        common::create_test_log("repository_selector_specialized_enter_accepts_directory");

    let root = tempfile::tempdir().expect("tempdir");
    let alpha = root.path().join("alpha");
    let amber = root.path().join("amber");
    std::fs::create_dir_all(&alpha).expect("create alpha");
    std::fs::create_dir_all(&amber).expect("create amber");

    let typed_prefix = format!("{}/a", root.path().display());
    let target = amber.to_string_lossy().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::RepositorySearch);

    for ch in typed_prefix.chars() {
        vm.handle_key_event(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }

    let moved = vm.handle_keyboard_operation(
        KeyboardOperation::MoveToNextLine,
        &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    );
    let handled = vm.handle_keyboard_operation(
        KeyboardOperation::ActivateCurrentItem,
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );

    writeln!(log, "typed_prefix={typed_prefix}").expect("write log");
    writeln!(log, "moved={moved} handled={handled}").expect("write log");
    writeln!(log, "selected_repo={}", vm.draft_cards[0].repository).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        moved,
        "expected Down to move specialized selection (log: {})",
        log_hint
    );
    assert!(handled, "expected Enter to be handled (log: {})", log_hint);
    assert_eq!(
        vm.draft_cards[0].repository, target,
        "expected Enter to accept specialized directory suggestion (log: {})",
        log_hint
    );
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "expected repository modal to close after specialized Enter (log: {})",
        log_hint
    );
}

#[test]
fn repository_selector_specialized_mouse_accepts_directory_suggestion() {
    let (mut log, log_path) =
        common::create_test_log("repository_selector_specialized_mouse_accepts_directory");

    let root = tempfile::tempdir().expect("tempdir");
    let alpha = root.path().join("alpha");
    let amber = root.path().join("amber");
    std::fs::create_dir_all(&alpha).expect("create alpha");
    std::fs::create_dir_all(&amber).expect("create amber");

    let typed_prefix = format!("{}/a", root.path().display());
    let target = amber.to_string_lossy().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::RepositorySearch);

    for ch in typed_prefix.chars() {
        vm.handle_key_event(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }

    let option_index = vm
        .repository_selector
        .as_ref()
        .expect("repository selector")
        .filtered_repositories
        .iter()
        .position(|item| item.full_path == target)
        .expect("target path should be present");

    vm.perform_mouse_action(MouseAction::ModalSelectOption(option_index));

    writeln!(log, "typed_prefix={typed_prefix}").expect("write log");
    writeln!(log, "option_index={option_index}").expect("write log");
    writeln!(log, "selected_repo={}", vm.draft_cards[0].repository).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        vm.draft_cards[0].repository, target,
        "expected specialized modal click to accept directory suggestion (log: {})",
        log_hint
    );
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "expected repository modal to close after specialized click (log: {})",
        log_hint
    );
}

#[test]
fn repository_selector_specialized_missing_path_shows_error() {
    let (mut log, log_path) =
        common::create_test_log("repository_selector_specialized_missing_path_error");

    let root = tempfile::tempdir().expect("tempdir");
    let missing = root.path().join("definitely-missing");
    let missing_path = missing.to_string_lossy().to_string();

    let mut vm = common::build_view_model_with_repos();
    let original_repo = vm.draft_cards[0].repository.clone();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.open_modal(ModalState::RepositorySearch);

    for ch in missing_path.chars() {
        vm.handle_key_event(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }

    let handled = vm.handle_keyboard_operation(
        KeyboardOperation::ActivateCurrentItem,
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );

    writeln!(log, "missing_path={missing_path}").expect("write log");
    writeln!(log, "handled={handled}").expect("write log");
    writeln!(log, "status_error={:?}", vm.status_bar.error_message).expect("write log");
    writeln!(
        log,
        "selector_error={:?}",
        vm.repository_selector
            .as_ref()
            .and_then(|selector| selector.error_message.clone())
    )
    .expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(handled, "expected Enter to be handled (log: {})", log_hint);
    assert_eq!(
        vm.modal_state,
        ModalState::RepositorySearch,
        "expected modal to remain open on missing path (log: {})",
        log_hint
    );
    assert_eq!(
        vm.draft_cards[0].repository, original_repo,
        "expected repository to remain unchanged on missing path (log: {})",
        log_hint
    );
    assert!(
        vm.status_bar
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("Directory does not exist"),
        "expected missing-path error message (log: {})",
        log_hint
    );
}
