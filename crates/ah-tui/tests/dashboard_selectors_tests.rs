// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for dashboard selector workflows (repository path + branch modal).

mod common;

use std::io::Write;
use std::sync::Arc;

use ah_core::{BranchesEnumerator, RepositoriesEnumerator};
use ah_domain_types::{Branch, Repository};
use ah_tui::settings::KeyboardOperation;
use ah_tui::view_model::agents_selector_model::FilteredOption;
use ah_tui::view_model::{DashboardFocusState, ModalState};
use async_trait::async_trait;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

struct FixedBranchesEnumerator {
    branches: Vec<Branch>,
}

impl FixedBranchesEnumerator {
    fn new(branches: Vec<Branch>) -> Self {
        Self { branches }
    }
}

#[async_trait]
impl BranchesEnumerator for FixedBranchesEnumerator {
    async fn list_branches(&self, _repository_id: &str) -> Vec<Branch> {
        self.branches.clone()
    }

    fn description(&self) -> &str {
        "FixedBranchesEnumerator"
    }
}

struct FixedRepositoriesEnumerator {
    repositories: Vec<Repository>,
}

impl FixedRepositoriesEnumerator {
    fn new(repositories: Vec<Repository>) -> Self {
        Self { repositories }
    }
}

#[async_trait]
impl RepositoriesEnumerator for FixedRepositoriesEnumerator {
    async fn list_repositories(&self) -> Vec<Repository> {
        self.repositories.clone()
    }

    fn description(&self) -> &str {
        "FixedRepositoriesEnumerator"
    }
}

#[test]
fn test_repository_modal_accepts_existing_directory_path() {
    let (mut log, log_path) = common::create_test_log("repository_modal_accepts_directory_path");

    let mut vm = common::build_view_model();
    vm.change_focus(DashboardFocusState::DraftTask(0));

    let log_hint = common::format_log_hint(&log_path, &mut log);
    let draft = vm
        .draft_cards
        .get(0)
        .unwrap_or_else(|| panic!("expected a draft card (log: {})", log_hint));
    let initial_repo = draft.repository.clone();

    let dir = tempfile::tempdir().expect("tempdir");
    let dir_path = dir.path().to_string_lossy().to_string();

    vm.open_modal(ModalState::RepositorySearch);

    // Type the path character by character so suggestions refresh correctly.
    // Previously this test set modal.input_value directly, but the DS-157 fix
    // changed Enter to prefer the highlighted suggestion, so the modal's
    // filtered_options must be synced with the typed input.
    for ch in dir_path.chars() {
        vm.handle_char_input(ch);
    }

    let handled = vm.handle_keyboard_operation(
        KeyboardOperation::ActivateCurrentItem,
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );

    let _ = writeln!(log, "handled={}", handled);
    let _ = writeln!(log, "initial_repo={}", initial_repo);
    let _ = writeln!(log, "dir_path={}", dir_path);
    let _ = writeln!(log, "selected_repo={}", vm.draft_cards[0].repository);
    let _ = writeln!(log, "modal_state={:?}", vm.modal_state);
    let _ = writeln!(log, "error={:?}", vm.status_bar.error_message);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        handled,
        "expected modal activation handled (log: {})",
        log_hint
    );
    assert_eq!(
        vm.draft_cards[0].repository, dir_path,
        "expected repository to be updated from typed path (log: {})",
        log_hint
    );
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "expected modal to close after applying selection (log: {})",
        log_hint
    );
    assert!(
        vm.active_modal.is_none(),
        "expected active_modal cleared (log: {})",
        log_hint
    );
    assert!(
        vm.status_bar.error_message.is_none(),
        "expected no error message (log: {})",
        log_hint
    );
}

#[tokio::test]
async fn test_repository_modal_populates_after_background_load() {
    let (mut log, log_path) = common::create_test_log("repository_modal_populates_after_load");

    let mut vm = common::build_view_model();
    vm.repositories_enumerator = Arc::new(FixedRepositoriesEnumerator::new(vec![
        Repository {
            id: "repo-1".to_string(),
            name: "repo-one".to_string(),
            url: String::new(),
            default_branch: "main".to_string(),
        },
        Repository {
            id: "repo-2".to_string(),
            name: "repo-two".to_string(),
            url: String::new(),
            default_branch: "main".to_string(),
        },
    ]));

    vm.available_repositories.clear();
    vm.loading_repositories = false;
    vm.change_focus(DashboardFocusState::DraftTask(0));

    vm.open_modal(ModalState::RepositorySearch);

    let _ = writeln!(
        log,
        "after_open: loading_repositories={}",
        vm.loading_repositories
    );
    let _ = writeln!(
        log,
        "after_open: available_repositories={:?}",
        vm.available_repositories
    );
    let _ = writeln!(
        log,
        "after_open: modal_options_len={}",
        vm.active_modal.as_ref().map(|m| m.filtered_options.len()).unwrap_or(0)
    );

    vm.start_background_loading();

    for _ in 0..50 {
        vm.check_background_loading();
        if !vm.loading_repositories {
            break;
        }
        tokio::task::yield_now().await;
    }
    vm.check_background_loading();

    let _ = writeln!(
        log,
        "after_load: loading_repositories={}",
        vm.loading_repositories
    );
    let _ = writeln!(
        log,
        "after_load: available_repositories={:?}",
        vm.available_repositories
    );
    let _ = writeln!(
        log,
        "after_load: modal_options_len={}",
        vm.active_modal.as_ref().map(|m| m.filtered_options.len()).unwrap_or(0)
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        !vm.loading_repositories,
        "expected repository load to complete (log: {})",
        log_hint
    );
    assert_eq!(
        vm.available_repositories,
        vec!["repo-one".to_string(), "repo-two".to_string()],
        "expected repositories to be populated (log: {})",
        log_hint
    );

    assert_eq!(
        vm.modal_state,
        ModalState::RepositorySearch,
        "expected repository modal to remain open (log: {})",
        log_hint
    );
    let modal = vm
        .active_modal
        .as_ref()
        .unwrap_or_else(|| panic!("expected repository modal open (log: {})", log_hint));
    let option_texts = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        option_texts.contains(&"repo-one"),
        "expected repo-one option present (log: {})",
        log_hint
    );
    assert!(
        option_texts.contains(&"repo-two"),
        "expected repo-two option present (log: {})",
        log_hint
    );

    let handled = vm.handle_keyboard_operation(
        KeyboardOperation::ActivateCurrentItem,
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );

    let _ = writeln!(log, "handled={}", handled);
    let _ = writeln!(log, "selected_repo={}", vm.draft_cards[0].repository);
    let _ = writeln!(log, "modal_state={:?}", vm.modal_state);
    let _ = writeln!(log, "error={:?}", vm.status_bar.error_message);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        handled,
        "expected modal activation handled (log: {})",
        log_hint
    );
    assert_eq!(
        vm.draft_cards[0].repository, "repo-one",
        "expected repository selection to apply (log: {})",
        log_hint
    );
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "expected modal to close after applying selection (log: {})",
        log_hint
    );
    assert!(
        vm.active_modal.is_none(),
        "expected active_modal cleared (log: {})",
        log_hint
    );
    assert!(
        vm.status_bar.error_message.is_none(),
        "expected no error message (log: {})",
        log_hint
    );
}

#[test]
fn test_repository_modal_rejects_missing_directory_path() {
    let (mut log, log_path) = common::create_test_log("repository_modal_rejects_missing_directory");

    let mut vm = common::build_view_model();
    vm.change_focus(DashboardFocusState::DraftTask(0));

    let log_hint = common::format_log_hint(&log_path, &mut log);
    let draft = vm
        .draft_cards
        .get(0)
        .unwrap_or_else(|| panic!("expected a draft card (log: {})", log_hint));
    let initial_repo = draft.repository.clone();

    let dir = tempfile::tempdir().expect("tempdir");
    let missing_path = dir.path().join("definitely-does-not-exist").to_string_lossy().to_string();

    vm.open_modal(ModalState::RepositorySearch);

    // Type the path character by character so suggestions refresh correctly.
    // Previously this test set modal.input_value directly, but the DS-157 fix
    // changed Enter to prefer the highlighted suggestion, so the modal's
    // filtered_options must be synced with the typed input.
    for ch in missing_path.chars() {
        vm.handle_char_input(ch);
    }

    let handled = vm.handle_keyboard_operation(
        KeyboardOperation::ActivateCurrentItem,
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );

    let _ = writeln!(log, "handled={}", handled);
    let _ = writeln!(log, "initial_repo={}", initial_repo);
    let _ = writeln!(log, "missing_path={}", missing_path);
    let _ = writeln!(log, "selected_repo={}", vm.draft_cards[0].repository);
    let _ = writeln!(log, "modal_state={:?}", vm.modal_state);
    let _ = writeln!(log, "error={:?}", vm.status_bar.error_message);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        handled,
        "expected modal activation handled (log: {})",
        log_hint
    );
    assert_eq!(
        vm.draft_cards[0].repository, initial_repo,
        "expected repository unchanged on invalid path (log: {})",
        log_hint
    );
    assert_eq!(
        vm.modal_state,
        ModalState::RepositorySearch,
        "expected modal to remain open on error (log: {})",
        log_hint
    );
    assert!(
        vm.active_modal.is_some(),
        "expected active_modal to remain set (log: {})",
        log_hint
    );
    let err = vm
        .status_bar
        .error_message
        .clone()
        .unwrap_or_else(|| panic!("expected error message (log: {})", log_hint));
    assert!(
        err.contains("Directory does not exist"),
        "expected directory missing error message, got {:?} (log: {})",
        err,
        log_hint
    );
}

#[test]
fn test_branch_modal_accepts_typed_branch_name() {
    let (mut log, log_path) = common::create_test_log("branch_modal_accepts_typed_branch_name");

    let mut vm = common::build_view_model();
    vm.change_focus(DashboardFocusState::DraftTask(0));

    let branch = "feature/typed-branch".to_string();

    vm.open_modal(ModalState::BranchSearch);
    let modal = vm.active_modal.as_mut().unwrap_or_else(|| panic!("expected branch modal open"));
    modal.input_value = branch.clone();

    let handled = vm.handle_keyboard_operation(
        KeyboardOperation::ActivateCurrentItem,
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );

    let _ = writeln!(log, "handled={}", handled);
    let _ = writeln!(log, "typed_branch={}", branch);
    let _ = writeln!(log, "selected_branch={}", vm.draft_cards[0].branch);
    let _ = writeln!(log, "modal_state={:?}", vm.modal_state);
    let _ = writeln!(log, "error={:?}", vm.status_bar.error_message);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        handled,
        "expected modal activation handled (log: {})",
        log_hint
    );
    assert_eq!(
        vm.draft_cards[0].branch, branch,
        "expected typed branch to be applied (log: {})",
        log_hint
    );
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "expected modal to close after applying selection (log: {})",
        log_hint
    );
    assert!(
        vm.active_modal.is_none(),
        "expected active_modal cleared (log: {})",
        log_hint
    );
    assert!(
        vm.status_bar.error_message.is_none(),
        "expected no error message (log: {})",
        log_hint
    );
}

#[tokio::test]
async fn test_branch_modal_populates_after_background_load() {
    let (mut log, log_path) = common::create_test_log("branch_modal_populates_after_load");

    let mut vm = common::build_view_model();
    vm.branches_enumerator = Arc::new(FixedBranchesEnumerator::new(vec![
        Branch {
            name: "main".to_string(),
            is_default: true,
            last_commit: None,
        },
        Branch {
            name: "feature-x".to_string(),
            is_default: false,
            last_commit: None,
        },
    ]));

    vm.available_branches.clear();
    vm.loading_branches = false;
    vm.change_focus(DashboardFocusState::DraftTask(0));
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.repository = "/tmp/example-repo".to_string();
    }

    vm.open_modal(ModalState::BranchSearch);

    let _ = writeln!(log, "after_open: loading_branches={}", vm.loading_branches);
    let _ = writeln!(
        log,
        "after_open: available_branches={:?}",
        vm.available_branches
    );
    let _ = writeln!(log, "after_open: modal_state={:?}", vm.modal_state);
    let _ = writeln!(
        log,
        "after_open: active_modal={}",
        vm.active_modal.is_some()
    );

    for _ in 0..50 {
        vm.check_background_loading();
        if !vm.loading_branches {
            break;
        }
        tokio::task::yield_now().await;
    }
    vm.check_background_loading();

    let _ = writeln!(log, "after_load: loading_branches={}", vm.loading_branches);
    let _ = writeln!(
        log,
        "after_load: available_branches={:?}",
        vm.available_branches
    );
    let _ = writeln!(
        log,
        "after_load: modal_options_len={}",
        vm.active_modal.as_ref().map(|m| m.filtered_options.len()).unwrap_or(0)
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        !vm.loading_branches,
        "expected branch load to complete (log: {})",
        log_hint
    );
    assert_eq!(
        vm.modal_state,
        ModalState::BranchSearch,
        "expected branch modal to remain open (log: {})",
        log_hint
    );
    assert_eq!(
        vm.available_branches,
        vec!["main".to_string(), "feature-x".to_string()],
        "expected branches to be populated (log: {})",
        log_hint
    );

    let modal = vm
        .active_modal
        .as_ref()
        .unwrap_or_else(|| panic!("expected active branch modal (log: {})", log_hint));
    let option_texts = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();

    assert!(
        option_texts.contains(&"main"),
        "expected main branch option present (log: {})",
        log_hint
    );
    assert!(
        option_texts.contains(&"feature-x"),
        "expected feature-x branch option present (log: {})",
        log_hint
    );
}
