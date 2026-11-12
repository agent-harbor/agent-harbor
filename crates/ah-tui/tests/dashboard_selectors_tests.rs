// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for dashboard selector workflows (repository path + branch modal).
//!
//! The repository and branch dialogs are instances of the picker (TPK-AREQ1 to
//! TPK-AREQ5 of `specs/TUI-PRD.md`, "Picker Dialog"; milestone M13 of the
//! status-row plan). The assertions that existed before pass unchanged except
//! where the spec changed them. Those, and only those, are:
//!
//! - **The in-place restriction is now disabled rows with a reason.** The
//!   branch dialog used to list only the checked-out branch in `in-place`
//!   working copy mode, which is the default; it now lists the other branches
//!   too, disabled with the reason of `specs/Task-Entry-TUI-PRD.md` §6.3.2, so
//!   `Enter` on one of them chooses nothing (TPK-AREQ4).
//!   `test_branch_modal_full_keyboard_workflow` chooses a branch other than the
//!   checked-out one, so it now sets the working copy mode to `worktree`, where
//!   every branch can be chosen. `test_branch_dialog_in_place_*` covers the
//!   in-place behaviour itself.
//! - **The fallback list is now fuzzy.** The typed-text fallback beside the
//!   pickers filtered by substring only; it now uses the picker's matcher
//!   (TPK-AREQ2), so a filter such as `ftr` finds subsequence matches there
//!   too. No assertion of this file depended on the old behaviour.
//! - **Mouse and keys of the picker.** A click on a row chooses that row of the
//!   picker (it used to choose the row of the fallback list with the same
//!   index), `Tab` moves focus between the filter and the list, and `j` and `k`
//!   are text with focus on the filter (TPK-AREQ3). New tests below cover them.
//!
//! The dashboard rendering goldens of these dialogs are unchanged byte for
//! byte (`tests/dashboard_view_render/*branch_selector_modal*`): the picker
//! draws the dialogs as the selectors did. No golden line differs, so none is
//! named here. The repository dialog has no golden; its row layout is the
//! same function as the branch dialog's.
//!
//! Negative controls, each verified by breaking the code and watching the named
//! test fail (the breakage was then reverted):
//! - listing the in-place mode's other branches enabled fails
//!   `test_branch_dialog_in_place_lists_other_branches_disabled_with_reason`;
//! - the old generic substring fallback for the text-entry list beside the
//!   picker fails `test_branch_dialog_ranks_ftr_by_the_pickers_matcher_and_enter_chooses_the_best_match`;
//! - a repository dialog that filters by a rule of its own fails
//!   `test_one_matcher_serves_both_dialogs_and_the_agent_selector` (and
//!   `test_repository_dialog_click_chooses_the_clicked_row`).
//!
//! No mock is used for the dialogs: they run in the real `ViewModel`. The
//! enumerators the module defines below are fixed-data enumerators standing in
//! for the filesystem and git, which these tests do not exercise (the
//! enumerators' own tests do).

mod common;

use std::io::Write;
use std::sync::Arc;

use ah_core::{BranchesEnumerator, RepositoriesEnumerator};
use ah_domain_types::{Branch, Repository};
use ah_tui::settings::KeyboardOperation;
use ah_tui::view_model::agents_selector_model::{
    AdvancedLaunchOptions, FilteredOption, LaunchOptionsColumn, MouseAction,
};
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{DashboardFocusState, ModalState, ModalType, PickerFocus};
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
    // Canonicalize to resolve symlinks (e.g., /var -> /private/var on macOS).
    // The code under test canonicalizes paths, so we must do the same for comparison.
    let dir_path = dir.path().canonicalize().expect("canonicalize").to_string_lossy().to_string();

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

    // This test exercises the background-loading lifecycle itself, so opt in
    // to the channels that the default synchronous property-test fixture omits.
    let mut vm = common::build_view_model_with_background_loading();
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

    // Set the option index to "Allow Egress" (index 6) and toggle
    if let Some(modal) = &mut vm.active_modal {
        if let ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
            view_model.selected_option_index = 6;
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

    // In the default `in-place` working copy mode only the checked-out branch can
    // be chosen (TPK-AREQ4, listed in the header), and this test chooses another.
    set_working_copy_mode(&mut vm, "worktree");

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

// ---------------------------------------------------------------------------
// The dialogs as picker instances (TPK-AREQ1 to TPK-AREQ4)
// ---------------------------------------------------------------------------

/// Names used by the cross-dialog tests: `ftr` is a substring of `ftr-config`
/// only, a subsequence of `fix/tracker`, `frozen-tree` and `feature/new-ui`
/// (scores 35, 35, 30) and not in `main` or `zzz`.
const NAMES: [&str; 6] = [
    "main",
    "feature/new-ui",
    "fix/tracker",
    "ftr-config",
    "frozen-tree",
    "zzz",
];
/// What the filter `ftr` lists over `NAMES`, best match first.
const FTR_ORDER: [&str; 4] = ["ftr-config", "fix/tracker", "frozen-tree", "feature/new-ui"];

fn set_working_copy_mode(vm: &mut ah_tui::view_model::ViewModel, mode: &str) {
    vm.draft_cards[0].advanced_options = Some(AdvancedLaunchOptions {
        working_copy_mode: mode.to_string(),
        ..AdvancedLaunchOptions::default()
    });
}

fn domain_branch(name: &str, is_current: bool) -> Branch {
    Branch {
        name: name.to_string(),
        is_default: name == "main",
        is_current,
        is_protected: false,
        state: "active".to_string(),
        ahead_count: None,
        behind_count: None,
        tip_commit_time: None,
        tip_commit_message: None,
        last_commit: None,
    }
}

fn repository(index: usize, name: &str) -> Repository {
    Repository {
        id: format!("repo-{index}"),
        name: name.to_string(),
        // Nothing of the path or URL may match `ftr` differently from the name.
        path: format!("/p/{index}"),
        url: String::new(),
        default_branch: "main".to_string(),
        last_accessed: 0,
    }
}

fn type_text(vm: &mut ah_tui::view_model::ViewModel, text: &str) {
    for ch in text.chars() {
        assert!(vm.handle_char_input(ch), "typing {ch:?} into the dialog");
    }
}

fn key(vm: &mut ah_tui::view_model::ViewModel, code: KeyCode) -> bool {
    vm.handle_key_event(KeyEvent::new(code, KeyModifiers::NONE))
}

/// The labels of the rows the picker of the open repository or branch dialog shows.
fn picker_labels(vm: &ah_tui::view_model::ViewModel) -> Vec<String> {
    let picker = match vm.modal_state {
        ModalState::RepositorySearch => vm.repository_selector.as_ref(),
        ModalState::BranchSearch => vm.branch_selector.as_ref(),
        other => panic!("no picker dialog open: {other:?}"),
    }
    .expect("the picker of the open dialog");
    picker.visible_items().map(|item| item.label.clone()).collect()
}

/// The names the fallback list beside the picker holds.
fn fallback_labels(vm: &ah_tui::view_model::ViewModel) -> Vec<String> {
    vm.active_modal
        .as_ref()
        .expect("the modal beside the picker")
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The dashboard with its modal overlay, as the event loop draws it
/// (`view::render`, then `modals::render_modals`).
fn render_with_modals(
    vm: &mut ah_tui::view_model::ViewModel,
    width: u16,
    height: u16,
) -> ratatui::buffer::Buffer {
    use ah_tui::view::{HitTestRegistry, ViewCache, modals, render};

    let theme = ah_tui::theme::Theme::default();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
        .expect("terminal");
    let mut cache = ViewCache::default();
    let mut hits = HitTestRegistry::<MouseAction>::new();
    terminal
        .draw(|frame| {
            let area = frame.area();
            render(frame, vm, &mut cache, &mut hits, &theme);
            modals::render_modals(frame, vm, area, &theme, &mut hits);
        })
        .expect("render");
    terminal.backend().buffer().clone()
}

fn vm_with_branches(names: &[&str], current: &str) -> ah_tui::view_model::ViewModel {
    let mut vm = common::build_view_model();
    vm.available_branches = names.iter().map(|n| domain_branch(n, *n == current)).collect();
    vm.change_focus(DashboardFocusState::DraftTask(0));
    vm.draft_cards[0].repository = "/tmp/example-repo".to_string();
    // Every branch can be chosen, as outside the in-place mode.
    set_working_copy_mode(&mut vm, "worktree");
    vm
}

fn vm_with_repositories(names: &[&str]) -> ah_tui::view_model::ViewModel {
    let mut vm = common::build_view_model();
    vm.raw_repositories = names.iter().enumerate().map(|(i, n)| repository(i, n)).collect();
    vm.available_repositories = names.iter().map(|n| n.to_string()).collect();
    vm.repository_display_to_info = vm
        .raw_repositories
        .iter()
        .map(|r| (r.name.clone(), (r.path.clone(), r.id.clone())))
        .collect();
    vm.change_focus(DashboardFocusState::DraftTask(0));
    vm
}

/// A dashboard whose agent multi-selector is open over models with these names
/// (one agent group, so the rows are comparable with the other dialogs').
fn vm_with_agent_selector(names: &[&str]) -> ah_tui::view_model::ViewModel {
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use std::collections::HashMap;

    let mut vm = common::build_view_model();
    vm.available_models = names
        .iter()
        .map(|name| AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: name.to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some(name.to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        })
        .collect();
    vm.change_focus(DashboardFocusState::DraftTask(0));
    vm.open_modal(ModalState::ModelSearch);
    vm
}

/// The names of the rows of the agent multi-selector (headers left out).
fn agent_selector_labels(vm: &ah_tui::view_model::ViewModel) -> Vec<String> {
    fallback_labels(vm).into_iter().map(|text| text.trim().to_string()).collect()
}

/// The name of the row the agent multi-selector's highlight is on.
fn agent_selector_highlighted(vm: &ah_tui::view_model::ViewModel) -> String {
    let modal = vm.active_modal.as_ref().expect("the agent selector");
    match &modal.filtered_options[modal.selected_index] {
        FilteredOption::Option { text, .. } => text.trim().to_string(),
        FilteredOption::Separator { label } => format!("header {label:?}"),
    }
}

/// `ftr` lists `fix/tracker` and `feature/new-ui` with `f`, `t` and `r`
/// highlighted (TPK-AREQ2), best match first, and `Enter` chooses the first.
#[test]
fn test_branch_dialog_ranks_ftr_by_the_pickers_matcher_and_enter_chooses_the_best_match() {
    let (mut log, log_path) = common::create_test_log("branch_dialog_ftr");
    let mut vm = vm_with_branches(&NAMES, "main");
    vm.open_modal(ModalState::BranchSearch);

    // Vacuity guard: before typing, every branch is listed, so the filter is
    // what hides `main` and `zzz`.
    assert_eq!(picker_labels(&vm).len(), NAMES.len());

    type_text(&mut vm, "ftr");
    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_eq!(
        picker_labels(&vm),
        FTR_ORDER,
        "picker rows for `ftr` (log: {log_hint})"
    );

    // The highlighted ranges: f, t and r of the first subsequence match.
    let picker = vm.branch_selector.as_ref().unwrap();
    assert_eq!(
        picker.rows()[0].label_ranges,
        vec![(0, 3)],
        "ftr-config: the substring"
    );
    assert_eq!(
        picker.rows()[1].label_ranges,
        vec![(0, 1), (4, 6)],
        "fix/tracker: f, tr"
    );
    assert_eq!(
        picker.rows()[3].label_ranges,
        vec![(0, 1), (3, 4), (5, 6)],
        "feature/new-ui"
    );

    // The typed-text fallback beside the picker ranks the same way (it used to
    // filter by substring and would list `ftr-config` alone).
    assert_eq!(
        fallback_labels(&vm),
        FTR_ORDER,
        "fallback list (log: {log_hint})"
    );

    // Enter chooses the highlighted best match; focus returns to the description.
    assert!(vm.handle_keyboard_operation(
        KeyboardOperation::ActivateCurrentItem,
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    ));
    assert_eq!(vm.draft_cards[0].branch, "ftr-config", "(log: {log_hint})");
    assert_eq!(vm.modal_state, ModalState::None);
    assert_eq!(
        vm.draft_cards[0].focus_element,
        CardFocusElement::TaskDescription
    );
}

/// One matcher serves the repository dialog, the branch dialog and the agent
/// multi-selector: the same fixture, run through each, ranks identically.
#[test]
fn test_one_matcher_serves_both_dialogs_and_the_agent_selector() {
    let mut repositories = vm_with_repositories(&NAMES);
    repositories.open_modal(ModalState::RepositorySearch);
    let mut branches = vm_with_branches(&NAMES, "main");
    branches.open_modal(ModalState::BranchSearch);

    // Vacuity guard: all six are listed before the filter narrows them.
    assert_eq!(picker_labels(&repositories).len(), NAMES.len());
    assert_eq!(picker_labels(&branches).len(), NAMES.len());

    type_text(&mut repositories, "ftr");
    type_text(&mut branches, "ftr");
    let from_repositories = picker_labels(&repositories);
    let from_branches = picker_labels(&branches);
    let mut agents = vm_with_agent_selector(&NAMES);
    type_text(&mut agents, "ftr");
    let from_agents = agent_selector_labels(&agents);

    assert_eq!(from_repositories, FTR_ORDER, "repository dialog");
    assert_eq!(
        from_repositories, from_branches,
        "the two dialogs rank the fixture alike"
    );
    assert_eq!(
        from_repositories, from_agents,
        "the agent multi-selector ranks it alike too"
    );
}

/// In `in-place` working copy mode the branch dialog lists the other branches,
/// disabled with the reason of Task-Entry-TUI-PRD.md §6.3.2 (TPK-AREQ4).
#[test]
fn test_branch_dialog_in_place_lists_other_branches_disabled_with_reason() {
    let (mut log, log_path) = common::create_test_log("branch_dialog_in_place");
    let mut vm = vm_with_branches(&["main", "develop", "feature/auth"], "main");
    set_working_copy_mode(&mut vm, "in-place");
    vm.draft_cards[0].branch = "main".to_string();
    vm.open_modal(ModalState::BranchSearch);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    let picker = vm.branch_selector.as_ref().expect("the branch picker");
    let rows: Vec<(String, Option<String>)> = picker
        .visible_items()
        .map(|item| (item.label.clone(), item.disabled_reason.clone()))
        .collect();
    let reason = Some("in-place mode works on the checked-out branch".to_string());
    assert_eq!(
        rows,
        vec![
            ("main".to_string(), None),
            ("develop".to_string(), reason.clone()),
            ("feature/auth".to_string(), reason),
        ],
        "rows in in-place mode (log: {log_hint})"
    );
    assert_eq!(picker.options().title, "Branch Selection (In-Place Mode)");
    assert_eq!(
        picker.highlighted_item().unwrap().label,
        "main",
        "the highlight starts on the checked-out branch"
    );

    // The reason shows in the dialog's hint line while the highlight rests on a
    // disabled branch (rendered through the dashboard).
    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
    assert!(vm.handle_keyboard_operation(KeyboardOperation::MoveToNextLine, &down));
    assert_eq!(
        vm.branch_selector.as_ref().unwrap().highlighted_item().unwrap().label,
        "develop"
    );
    let buffer = render_with_modals(&mut vm, 100, 28);
    let screen: String = (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        screen.contains("in-place mode works on the checked-out branch"),
        "the hint line names the reason (log: {log_hint})\n{screen}"
    );

    // Enter on the disabled branch chooses nothing and the dialog stays open ...
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert!(vm.handle_keyboard_operation(KeyboardOperation::ActivateCurrentItem, &enter));
    assert_eq!(
        vm.modal_state,
        ModalState::BranchSearch,
        "(log: {log_hint})"
    );
    assert_eq!(vm.draft_cards[0].branch, "main");

    // ... and so does a click on it.
    vm.perform_mouse_action(MouseAction::ModalSelectOption(1));
    assert_eq!(
        vm.modal_state,
        ModalState::BranchSearch,
        "(log: {log_hint})"
    );
    assert_eq!(vm.draft_cards[0].branch, "main");

    // The checked-out branch can still be chosen.
    assert!(vm.handle_keyboard_operation(KeyboardOperation::MoveToPreviousLine, &down));
    assert!(vm.handle_keyboard_operation(KeyboardOperation::ActivateCurrentItem, &enter));
    assert_eq!(vm.modal_state, ModalState::None, "(log: {log_hint})");
    assert_eq!(vm.draft_cards[0].branch, "main");
}

/// A click on a row of the repository dialog chooses that row of the picker,
/// whatever the order of the typed-text list beside it.
#[test]
fn test_repository_dialog_click_chooses_the_clicked_row() {
    let mut vm = vm_with_repositories(&NAMES);
    vm.open_modal(ModalState::RepositorySearch);
    type_text(&mut vm, "ftr");
    assert_eq!(picker_labels(&vm), FTR_ORDER);

    // The third row of the picker is `frozen-tree` (index 2), not what the
    // unfiltered list beside it has third.
    vm.perform_mouse_action(MouseAction::ModalSelectOption(2));
    assert_eq!(
        vm.draft_cards[0].repository, "/p/4",
        "frozen-tree is the fifth repository"
    );
    assert_eq!(vm.modal_state, ModalState::None);
}

/// `j` is text while the filter has focus; after `Tab` it moves the highlight
/// and `/` returns to the filter (TPK-AREQ3).
#[test]
fn test_dialog_tab_moves_focus_and_j_is_text_only_in_the_filter() {
    let mut vm = vm_with_branches(&NAMES, "main");
    vm.open_modal(ModalState::BranchSearch);

    assert!(key(&mut vm, KeyCode::Char('j')));
    assert_eq!(
        vm.branch_selector.as_ref().unwrap().filter(),
        "j",
        "j is text with focus on the filter"
    );
    assert_eq!(vm.active_modal.as_ref().unwrap().input_value, "j");
    assert!(key(&mut vm, KeyCode::Backspace));
    assert_eq!(vm.branch_selector.as_ref().unwrap().filter(), "");

    // Tab moves focus to the list; there j and k move the highlight.
    assert!(key(&mut vm, KeyCode::Tab));
    assert!(key(&mut vm, KeyCode::Char('j')));
    assert_eq!(vm.branch_selector.as_ref().unwrap().highlight(), 1);
    assert!(key(&mut vm, KeyCode::Char('j')));
    assert!(key(&mut vm, KeyCode::Char('k')));
    assert_eq!(vm.branch_selector.as_ref().unwrap().highlight(), 1);
    assert_eq!(
        vm.branch_selector.as_ref().unwrap().filter(),
        "",
        "no j or k reached the filter"
    );

    // `/` returns focus to the filter; Home, End and PageDown move the highlight.
    assert!(key(&mut vm, KeyCode::Char('/')));
    assert!(key(&mut vm, KeyCode::End));
    assert_eq!(
        vm.branch_selector.as_ref().unwrap().highlight(),
        NAMES.len() - 1
    );
    assert!(key(&mut vm, KeyCode::Home));
    assert_eq!(vm.branch_selector.as_ref().unwrap().highlight(), 0);
    assert!(key(&mut vm, KeyCode::PageDown));
    assert_eq!(
        vm.branch_selector.as_ref().unwrap().highlight(),
        NAMES.len() - 1,
        "a page stops at the end"
    );
    assert!(key(&mut vm, KeyCode::Char('j')));
    assert_eq!(
        vm.branch_selector.as_ref().unwrap().filter(),
        "j",
        "j is text again after `/`"
    );
}

/// The agent multi-selector takes the picker's filter, focus and list keys; its
/// counts stay its own (TPK-AREQ1 table, "Agent multi-selector").
#[test]
fn test_agent_selector_takes_the_pickers_focus_and_list_keys() {
    let mut vm = vm_with_agent_selector(&NAMES);
    assert_eq!(
        vm.agent_selector_focus,
        PickerFocus::Filter,
        "the filter has focus on opening"
    );

    // With focus on the filter, j is text.
    assert!(key(&mut vm, KeyCode::Char('j')));
    assert_eq!(vm.active_modal.as_ref().unwrap().input_value, "j");
    assert!(key(&mut vm, KeyCode::Backspace));
    assert_eq!(vm.active_modal.as_ref().unwrap().input_value, "");

    // Tab moves focus to the list: j and k move the highlight (over models, not
    // the group header) and are not text.
    assert!(key(&mut vm, KeyCode::Tab));
    assert_eq!(vm.agent_selector_focus, PickerFocus::List);
    let first = agent_selector_highlighted(&vm);
    assert!(key(&mut vm, KeyCode::Char('j')));
    let second = agent_selector_highlighted(&vm);
    assert_ne!(first, second);
    assert!(key(&mut vm, KeyCode::Char('j')));
    assert!(key(&mut vm, KeyCode::Char('k')));
    assert_eq!(agent_selector_highlighted(&vm), second);
    assert_eq!(
        vm.active_modal.as_ref().unwrap().input_value,
        "",
        "no j or k reached the filter"
    );
    // Other characters and Backspace are not text with focus on the list.
    assert!(key(&mut vm, KeyCode::Char('x')));
    assert!(key(&mut vm, KeyCode::Backspace));
    assert_eq!(vm.active_modal.as_ref().unwrap().input_value, "");

    // End and Home go to the last and the first model.
    assert!(key(&mut vm, KeyCode::End));
    assert_eq!(agent_selector_highlighted(&vm), "zzz");
    assert!(key(&mut vm, KeyCode::Home));
    assert_eq!(agent_selector_highlighted(&vm), "main");

    // `/` returns to the filter, where typing filters (and ranks) again.
    assert!(key(&mut vm, KeyCode::Char('/')));
    assert_eq!(vm.agent_selector_focus, PickerFocus::Filter);
    type_text(&mut vm, "ftr");
    assert_eq!(agent_selector_labels(&vm), FTR_ORDER);

    // The counts are the selector's own: Right still raises the highlighted count.
    let count_of = |vm: &ah_tui::view_model::ViewModel, name: &str| -> usize {
        match &vm.active_modal.as_ref().unwrap().modal_type {
            ModalType::AgentSelection { options, .. } => {
                options.iter().find(|o| o.name == name).expect("the model").count
            }
            other => panic!("not the agent selector: {other:?}"),
        }
    };
    let name = agent_selector_highlighted(&vm);
    assert_eq!(name, "ftr-config", "the best match is highlighted");
    let before = count_of(&vm, &name);
    assert!(key(&mut vm, KeyCode::Right));
    assert_eq!(count_of(&vm, &name), before + 1);
}

/// The characters the filter matched are highlighted in the agent
/// multi-selector as in every picker (TPK-AREQ2).
#[test]
fn test_agent_selector_highlights_the_matched_characters() {
    let mut vm = vm_with_agent_selector(&NAMES);
    type_text(&mut vm, "ftr");
    let buffer = render_with_modals(&mut vm, 100, 28);
    let yellow_bold = |cell: &ratatui::buffer::Cell| {
        cell.fg == ratatui::style::Color::Yellow
            && cell.modifier.contains(ratatui::style::Modifier::BOLD)
    };
    // Per row of the screen: the highlighted characters of the rows that hold a model name.
    let mut highlighted_per_row: Vec<(String, String)> = Vec::new();
    for y in 0..buffer.area.height {
        let text: String =
            (0..buffer.area.width).map(|x| buffer[(x, y)].symbol().to_string()).collect();
        let marked: String = (0..buffer.area.width)
            .filter(|&x| yellow_bold(&buffer[(x, y)]))
            .map(|x| buffer[(x, y)].symbol().to_string())
            .collect();
        if !marked.is_empty() {
            highlighted_per_row.push((text, marked));
        }
    }
    // Four models match; the first row is the highlighted one (underlined, not yellow),
    // so three rows carry yellow characters: f, tr / f, tr / f, t, r.
    let marked: Vec<&str> = highlighted_per_row.iter().map(|(_, m)| m.as_str()).collect();
    assert_eq!(
        marked,
        vec!["ftr", "ftr", "ftr"],
        "{highlighted_per_row:#?}"
    );
    assert!(highlighted_per_row[0].0.contains("fix/tracker"));
    assert!(highlighted_per_row[1].0.contains("frozen-tree"));
    assert!(highlighted_per_row[2].0.contains("feature/new-ui"));
}
