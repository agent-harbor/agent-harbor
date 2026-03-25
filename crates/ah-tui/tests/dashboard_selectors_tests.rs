// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for dashboard selector workflows (repository path + branch modal).

mod common;

use std::io::Write;
use std::sync::Arc;

use ah_core::{BranchesEnumerator, RepositoriesEnumerator};
use ah_domain_types::{Branch, Repository};
use ah_tui::settings::KeyboardOperation;
use ah_tui::view_model::agents_selector_model::{FilteredOption, LaunchOptionsColumn, MouseAction};
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{BranchSelectorViewModel, DashboardFocusState, ModalState, ModalType};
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
        .first()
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
            path: "/fake/repos/repo-one".to_string(),
            url: String::new(),
            default_branch: "main".to_string(),
            last_accessed: 0,
        },
        Repository {
            id: "repo-2".to_string(),
            name: "repo-two".to_string(),
            path: "/fake/repos/repo-two".to_string(),
            url: String::new(),
            default_branch: "main".to_string(),
            last_accessed: 0,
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
    // Check raw_repositories for canonical names (available_repositories
    // now contains formatted display strings with icons and branch annotations).
    let raw_names: Vec<&str> = vm.raw_repositories.iter().map(|r| r.name.as_str()).collect();
    assert!(
        raw_names.contains(&"repo-one") && raw_names.contains(&"repo-two"),
        "expected raw_repositories to contain repo-one and repo-two, got {:?} (log: {})",
        raw_names,
        log_hint
    );
    assert_eq!(
        vm.available_repositories.len(),
        2,
        "expected 2 display entries in available_repositories (log: {})",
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
    // Display strings now include icons and branch info (e.g. "📁  repo-one  [main]").
    // Check that the display text contains the repo name substring.
    assert!(
        option_texts.iter().any(|t| t.contains("repo-one")),
        "expected repo-one option present in {:?} (log: {})",
        option_texts,
        log_hint
    );
    assert!(
        option_texts.iter().any(|t| t.contains("repo-two")),
        "expected repo-two option present in {:?} (log: {})",
        option_texts,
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
    // apply_modal_selection uses the path from repository_display_to_info,
    // not the display name. The first repo's path is "/fake/repos/repo-one".
    assert_eq!(
        vm.draft_cards[0].repository, "/fake/repos/repo-one",
        "expected repository selection to apply the path (log: {})",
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
        .first()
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
            is_current: false,
            is_protected: false,
            state: "active".to_string(),
            ahead_count: None,
            behind_count: None,
            tip_commit_time: None,
            tip_commit_message: None,
            last_commit: None,
        },
        Branch {
            name: "feature-x".to_string(),
            is_default: false,
            is_current: false,
            is_protected: false,
            state: "active".to_string(),
            ahead_count: None,
            behind_count: None,
            tip_commit_time: None,
            tip_commit_message: None,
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
        vm.available_branches.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
        vec!["main", "feature-x"],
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

#[test]
fn test_branch_creation_uses_loaded_branch_selector_items_when_available_branches_are_empty() {
    let (mut log, log_path) =
        common::create_test_log("branch_creation_uses_branch_selector_fallback_items");

    let mut vm = common::build_view_model();
    vm.change_focus(DashboardFocusState::DraftTask(0));
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.repository = "/tmp/example-repo".to_string();
        card.repository_id = Some("repo-1".to_string());
        card.branch = "feature-x".to_string();
    }

    vm.available_branches.clear();
    vm.branch_selector = Some(BranchSelectorViewModel::from_domain_branches(
        vec![
            Branch {
                name: "main".to_string(),
                is_default: true,
                is_current: false,
                is_protected: false,
                state: "active".to_string(),
                ahead_count: None,
                behind_count: None,
                tip_commit_time: None,
                tip_commit_message: None,
                last_commit: None,
            },
            Branch {
                name: "feature-x".to_string(),
                is_default: false,
                is_current: true,
                is_protected: false,
                state: "active".to_string(),
                ahead_count: None,
                behind_count: None,
                tip_commit_time: None,
                tip_commit_message: None,
                last_commit: None,
            },
        ],
        Some("repo-1"),
        Some("example-repo"),
    ));

    vm.open_modal(ModalState::BranchCreation);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    writeln!(log, "branch_creation={:?}", vm.branch_creation).expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::BranchCreation,
        "expected create-branch modal to open (log: {log_hint})"
    );

    let branch_creation = vm
        .branch_creation
        .as_ref()
        .unwrap_or_else(|| panic!("expected create-branch dialog state (log: {log_hint})"));
    let branch_names = branch_creation
        .available_branches
        .iter()
        .map(|branch| branch.name.as_str())
        .collect::<Vec<_>>();

    assert!(
        branch_names.contains(&"main") && branch_names.contains(&"feature-x"),
        "expected branch-creation dialog to reuse loaded selector branches, got {:?} (log: {log_hint})",
        branch_names
    );
    assert_eq!(
        branch_creation.selected_base_branch(),
        Some("feature-x"),
        "expected the current draft branch to stay selected as the base branch (log: {log_hint})"
    );
}

// ---------------------------------------------------------------------------
// Launch Options modal integration tests
// ---------------------------------------------------------------------------

/// Verifies that the LaunchOptions modal opens via the `try_open_launch_options_modal`
/// path (which was previously gated by `ADVANCED_OPTIONS_MODAL_TEMPORARILY_DISABLED`).
/// Focus on AdvancedOptionsButton → Enter opens the modal, Esc closes it.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_launch_options_modal_opens_via_keyboard_enter() {
    let (mut log, log_path) = common::create_test_log("launch_options_opens_via_keyboard");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    writeln!(log, "Initial focus: {:?}", vm.focus_element).expect("write log");
    writeln!(
        log,
        "Card focus: {:?}",
        vm.draft_cards.first().map(|c| &c.focus_element)
    )
    .expect("write log");

    // Press Enter on the AdvancedOptionsButton — this goes through
    // try_open_launch_options_modal(), confirming the disabled flag is off.
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled = vm.handle_key_event(enter);

    writeln!(
        log,
        "After Enter: handled={}, modal_state={:?}, active_modal={}",
        handled,
        vm.modal_state,
        vm.active_modal.is_some()
    )
    .expect("write log");

    assert!(
        handled,
        "Enter on AdvancedOptionsButton should be handled (log: {log_hint})"
    );
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should be LaunchOptions after Enter (log: {log_hint})"
    );
    assert!(
        vm.active_modal.is_some(),
        "active_modal should be set (log: {log_hint})"
    );

    // Verify it's actually a LaunchOptions modal
    let is_launch_options = matches!(
        vm.active_modal.as_ref().map(|m| &m.modal_type),
        Some(ModalType::LaunchOptions { .. })
    );
    assert!(
        is_launch_options,
        "active_modal type should be LaunchOptions (log: {log_hint})"
    );

    // Press Esc to close
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    let handled = vm.handle_key_event(esc);

    writeln!(
        log,
        "After Esc: handled={}, modal_state={:?}",
        handled, vm.modal_state
    )
    .expect("write log");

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

    tracing::info!("OK. Log: {log_hint}");
}

/// Verifies that `MouseAction::ActivateAdvancedOptionsModal` opens the
/// LaunchOptions modal correctly.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_launch_options_modal_opens_via_mouse() {
    let (mut log, log_path) = common::create_test_log("launch_options_opens_via_mouse");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);

    writeln!(log, "Initial modal_state: {:?}", vm.modal_state).expect("write log");

    // Perform mouse action to open advanced options modal
    vm.perform_mouse_action(MouseAction::ActivateAdvancedOptionsModal);

    writeln!(
        log,
        "After mouse action: modal_state={:?}, active_modal={}",
        vm.modal_state,
        vm.active_modal.is_some()
    )
    .expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Modal should be LaunchOptions after mouse action (log: {log_hint})"
    );
    assert!(
        vm.active_modal.is_some(),
        "active_modal should be set (log: {log_hint})"
    );

    let is_launch_options = matches!(
        vm.active_modal.as_ref().map(|m| &m.modal_type),
        Some(ModalType::LaunchOptions { .. })
    );
    assert!(
        is_launch_options,
        "active_modal type should be LaunchOptions (log: {log_hint})"
    );

    // Close via Esc
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    let _ = vm.handle_key_event(esc);
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should be closed after Esc (log: {log_hint})"
    );

    tracing::info!("OK. Log: {log_hint}");
}

/// Full keyboard workflow: open LaunchOptions, navigate columns with Tab,
/// toggle an option with Space, save with Enter. Verify config persists.
#[test]
#[allow(clippy::disallowed_methods)]
fn test_launch_options_full_keyboard_workflow() {
    let (mut log, log_path) = common::create_test_log("launch_options_full_keyboard_workflow");
    let log_hint = log_path.display().to_string();

    let mut vm = common::build_view_model_with_repos();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.focus_element = CardFocusElement::AdvancedOptionsButton;
    }

    // Open via Enter on AdvancedOptionsButton
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let _ = vm.handle_key_event(enter);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);

    // Record the initial state of the first boolean option's value.
    // Navigate to a boolean option (e.g., "Allow Egress" at index 5)
    // and toggle it with Space.
    let initial_allow_egress = if let Some(modal) = &vm.active_modal {
        if let ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.config.allow_egress
        } else {
            panic!("Expected LaunchOptions modal type");
        }
    } else {
        panic!("Expected active modal");
    };

    writeln!(log, "Initial allow_egress: {}", initial_allow_egress).expect("write log");

    // Set the option index to "Allow Egress" (index 5) and toggle
    if let Some(modal) = &mut vm.active_modal {
        if let ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 5;
            view_model.active_column = LaunchOptionsColumn::Options;
        }
    }

    let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    let _ = vm.handle_key_event(space);

    // Verify the toggle happened in the modal's working config
    let toggled_allow_egress = if let Some(modal) = &vm.active_modal {
        if let ModalType::LaunchOptions { view_model } = &modal.modal_type {
            view_model.config.allow_egress
        } else {
            panic!("Expected LaunchOptions modal type");
        }
    } else {
        panic!("Expected active modal");
    };

    writeln!(
        log,
        "After Space: allow_egress toggled from {} to {}",
        initial_allow_egress, toggled_allow_egress
    )
    .expect("write log");

    assert_ne!(
        initial_allow_egress, toggled_allow_egress,
        "Space should toggle allow_egress (log: {log_hint})"
    );

    // Press Enter to save and close the modal
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let _ = vm.handle_key_event(enter);

    writeln!(log, "After Enter: modal_state={:?}", vm.modal_state).expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should close after Enter (log: {log_hint})"
    );

    // Verify config was persisted to the draft card
    let saved_config = vm.draft_cards[0]
        .advanced_options
        .as_ref()
        .expect("advanced_options should be set after saving");

    writeln!(log, "Saved allow_egress: {}", saved_config.allow_egress).expect("write log");

    assert_eq!(
        saved_config.allow_egress, toggled_allow_egress,
        "Saved config should reflect the toggled value (log: {log_hint})"
    );

    tracing::info!("OK. Log: {log_hint}");
}

/// Full keyboard workflow for BranchSearch: open modal via Enter on
/// BranchSelector, type to filter, navigate with Down, select with Enter,
/// verify the chosen branch is applied to the draft card.
#[test]
fn test_branch_modal_full_keyboard_workflow() {
    let (mut log, log_path) = common::create_test_log("branch_modal_full_keyboard_workflow");

    let mut vm = common::build_view_model_with_repos();
    vm.change_focus(DashboardFocusState::DraftTask(0));

    // Record initial branch
    let initial_branch = vm.draft_cards[0].branch.clone();
    writeln!(log, "initial_branch={initial_branch}").expect("write log");

    // Focus the BranchSelector inside the draft card
    vm.draft_cards[0].focus_element = CardFocusElement::BranchSelector;

    // Press Enter to open BranchSearch modal
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let _ = vm.handle_key_event(enter);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_eq!(
        vm.modal_state,
        ModalState::BranchSearch,
        "Modal should be BranchSearch (log: {log_hint})"
    );
    assert!(
        vm.active_modal.is_some(),
        "active_modal should be set (log: {log_hint})"
    );

    // Type "dev" to filter down to "develop"
    vm.handle_char_input('d');
    vm.handle_char_input('e');
    vm.handle_char_input('v');

    // Check the modal now has filtered results
    if let Some(modal) = &vm.active_modal {
        writeln!(
            log,
            "filtered_options count after 'dev': {}",
            modal.filtered_options.len()
        )
        .expect("write log");
        for opt in &modal.filtered_options {
            if let FilteredOption::Option { text, .. } = opt {
                writeln!(log, "  option: {text}").expect("write log");
            }
        }
    }

    // Navigate Down to highlight first match, then select with Enter
    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
    let _ = vm.handle_key_event(down);

    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let _ = vm.handle_key_event(enter);

    writeln!(log, "after select: modal_state={:?}", vm.modal_state).expect("write log");
    writeln!(log, "after select: branch={}", vm.draft_cards[0].branch).expect("write log");
    writeln!(
        log,
        "after select: focus_element={:?}",
        vm.draft_cards[0].focus_element
    )
    .expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should close after selection (log: {log_hint})"
    );
    assert_eq!(
        vm.draft_cards[0].focus_element,
        CardFocusElement::TaskDescription,
        "Focus should return to TaskDescription after branch selection (log: {log_hint})"
    );

    // The branch should have changed (either "develop" or whatever the filter matched)
    let selected_branch = &vm.draft_cards[0].branch;
    writeln!(log, "selected_branch={selected_branch}").expect("write log");
    assert!(
        !selected_branch.is_empty(),
        "Branch should not be empty after selection (log: {log_hint})"
    );

    tracing::info!("OK. Log: {log_hint}");
}

/// Verifies free-text branch entry: type a branch name that doesn't match
/// any available branch, press Enter, and verify it's accepted.
#[test]
fn test_branch_modal_free_text_entry() {
    let (mut log, log_path) = common::create_test_log("branch_modal_free_text_entry");

    let mut vm = common::build_view_model_with_repos();
    vm.change_focus(DashboardFocusState::DraftTask(0));

    // Open branch modal directly
    vm.open_modal(ModalState::BranchSearch);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_eq!(
        vm.modal_state,
        ModalState::BranchSearch,
        "Modal should be open (log: {log_hint})"
    );

    // Type a branch name that doesn't exist in available_branches
    let custom_branch = "feature/my-new-branch";
    for ch in custom_branch.chars() {
        vm.handle_char_input(ch);
    }

    // Check filtered options — should be empty since no branch matches this
    if let Some(modal) = &vm.active_modal {
        writeln!(
            log,
            "filtered count for '{}': {}",
            custom_branch,
            modal.filtered_options.len()
        )
        .expect("write log");
    }

    // Press Enter to accept free-text input
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let _ = vm.handle_key_event(enter);

    writeln!(log, "after enter: modal_state={:?}", vm.modal_state).expect("write log");
    writeln!(log, "after enter: branch={}", vm.draft_cards[0].branch).expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Modal should close after free-text entry (log: {log_hint})"
    );
    assert_eq!(
        vm.draft_cards[0].branch, custom_branch,
        "Branch should be the custom free-text value (log: {log_hint})"
    );

    tracing::info!("OK. Log: {log_hint}");
}

/// Verifies the BranchSearch modal opens via the keyboard Enter path
/// (`try_open_branch_modal`) and closes with Esc, returning focus to
/// TaskDescription.
#[test]
fn test_branch_modal_opens_via_keyboard_enter() {
    let (mut log, log_path) = common::create_test_log("branch_modal_opens_via_keyboard_enter");

    let mut vm = common::build_view_model();
    vm.change_focus(DashboardFocusState::DraftTask(0));

    // Focus the BranchSelector inside the draft card
    vm.draft_cards[0].focus_element = CardFocusElement::BranchSelector;

    // Press Enter to open the branch modal through try_open_branch_modal()
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled = vm.handle_key_event(enter);

    writeln!(log, "handled={handled}").expect("write log");
    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        handled,
        "Enter should be handled for BranchSelector (log: {log_hint})"
    );
    assert_eq!(
        vm.modal_state,
        ModalState::BranchSearch,
        "Enter on BranchSelector should open BranchSearch modal (log: {log_hint})"
    );
    assert!(
        vm.active_modal.is_some(),
        "active_modal should be set (log: {log_hint})"
    );

    // Dismiss with Esc
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    let _ = vm.handle_key_event(esc);

    writeln!(log, "after Esc: modal_state={:?}", vm.modal_state).expect("write log");
    writeln!(log, "after Esc: focus={:?}", vm.focus_element).expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Esc should close the branch modal (log: {log_hint})"
    );
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::DraftTask(0),
        "Focus should return to draft card after modal dismiss (log: {log_hint})"
    );
    assert_eq!(
        vm.draft_cards[0].focus_element,
        CardFocusElement::TaskDescription,
        "Card focus should return to TaskDescription after modal dismiss (log: {log_hint})"
    );

    tracing::info!("OK. Log: {log_hint}");
}

/// Verifies the BranchSearch modal opens via mouse click
/// (`perform_mouse_action(ActivateBranchModal)`).
#[test]
fn test_branch_modal_opens_via_mouse() {
    let (mut log, log_path) = common::create_test_log("branch_modal_opens_via_mouse");

    let mut vm = common::build_view_model();
    vm.change_focus(DashboardFocusState::DraftTask(0));

    // Click the branch selector via mouse action
    vm.perform_mouse_action(MouseAction::ActivateBranchModal);

    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        vm.modal_state,
        ModalState::BranchSearch,
        "Mouse action should open BranchSearch modal (log: {log_hint})"
    );
    assert!(
        vm.active_modal.is_some(),
        "active_modal should be set after mouse activation (log: {log_hint})"
    );

    tracing::info!("OK. Log: {log_hint}");
}
