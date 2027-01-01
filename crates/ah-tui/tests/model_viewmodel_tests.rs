// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Comprehensive ViewModel tests for PRD compliance
//!
//! These tests validate PRD-compliant behavior using the ViewModel architecture,
//! testing draft editing, navigation, task creation, and auto-save functionality.

// An `AH_HOME` of this test process's own, set before `main`: these tests
// build the dashboard view model, whose Settings dialog saves to the User
// scope.
#[path = "support/user_config_home.rs"]
mod user_config_home;

use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_tui::tui_config::TuiConfig;

use ah_core::{
    BranchesEnumerator, DefaultWorkspaceTermsEnumerator, RepositoriesEnumerator, TaskManager,
    WorkspaceFilesEnumerator, WorkspaceTermsEnumerator, task_manager::SaveDraftResult,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_repo::VcsRepo;
use ah_rest_mock_client::MockRestClient;
use ah_tui::settings::KeyboardOperation;
use ah_tui::view_model::agents_selector_model::{FilteredOption, MouseAction};
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{
    DashboardFocusState, DraftSaveState, ModalState, ModalType, Msg, ViewModel,
};
use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Helper function to create a test ViewModel with mock dependencies
fn create_test_view_model() -> ViewModel {
    let (vm, _rx) = create_test_view_model_with_channel();
    vm
}

fn create_test_view_model_with_channel() -> (ViewModel, crossbeam_channel::Receiver<Msg>) {
    let settings = ah_tui::settings::Settings::from_config()
        .unwrap_or_else(|_| ah_tui::settings::Settings::default());
    create_test_view_model_with_settings(settings)
}

/// Create a ViewModel with the given settings. Use this when a test needs
/// to control `default_agents` or other settings fields explicitly.
fn create_test_view_model_with_settings(
    settings: ah_tui::settings::Settings,
) -> (ViewModel, crossbeam_channel::Receiver<Msg>) {
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
        DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let task_manager: Arc<dyn TaskManager> = Arc::new(MockRestClient::new());
    let mock_client = MockRestClient::new();
    let repositories_enumerator: Arc<dyn RepositoriesEnumerator> = Arc::new(
        ah_core::RemoteRepositoriesEnumerator::new(mock_client.clone(), "http://test".to_string()),
    );
    let branches_enumerator: Arc<dyn BranchesEnumerator> = Arc::new(
        ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
    );
    let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> =
        Arc::new(ah_core::agent_catalog::MockAgentsEnumerator::new(
            ah_core::agent_catalog::RemoteAgentCatalog::default_catalog(),
        ));
    let (ui_tx, ui_rx) = crossbeam_channel::unbounded();

    (
        ViewModel::new_with_background_loading_and_current_repo(
            workspace_files,
            workspace_workflows,
            workspace_terms,
            task_manager,
            repositories_enumerator,
            branches_enumerator,
            agents_enumerator,
            settings,
            TuiConfig::default(),
            None,
            ui_tx,
        ),
        ui_rx,
    )
}

/// Helper function to create a test key event
fn key_event(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent {
        code,
        modifiers,
        kind: crossterm::event::KeyEventKind::Press,
        state: crossterm::event::KeyEventState::empty(),
    }
}

fn create_viewmodel_test_log(test_name: &str) -> (std::fs::File, std::path::PathBuf) {
    let mut dir = std::env::temp_dir();
    dir.push("ah_tui_vm_logs");
    std::fs::create_dir_all(&dir).expect("create log directory");

    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("valid time");
    let file_name = format!(
        "{}_{}_{}.log",
        test_name,
        std::process::id(),
        timestamp.as_nanos()
    );
    dir.push(file_name);
    let file = std::fs::File::create(&dir).expect("create log file");
    (file, dir)
}

#[cfg(test)]
mod viewmodel_tests {
    use super::*;

    /// Verifies initial focus is on the first draft task card.
    #[test]
    fn viewmodel_initial_focus_is_draft_task_description() {
        // Test PRD requirement: "The initially focused element is the top draft task card."
        let vm = create_test_view_model();
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
    }

    /// Verifies Tab cycles through draft card controls in order.
    #[test]
    fn viewmodel_tab_navigation_cycles_through_draft_card_controls() {
        // Test PRD requirement: "TAB navigation between controls" for draft cards
        let mut vm = create_test_view_model();

        // Start with focus on draft task (initial state)
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));

        // Check that the draft card's internal focus starts on TaskDescription
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::TaskDescription);
        }

        // Tab from draft task should cycle through the card's internal controls
        assert!(vm.focus_next_control());
        // Global focus should remain on the draft task
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        // But internal focus should move to ArenaModeButton
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::ArenaModeButton);
        }

        assert!(vm.focus_next_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::RepositorySelector);
        }

        assert!(vm.focus_next_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::BranchSelector);
        }

        assert!(vm.focus_next_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::ModelSelector);
        }

        assert!(vm.focus_next_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::GoButton);
        }

        assert!(vm.focus_next_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::AdvancedOptionsButton);
        }

        // Next tab should cycle back to TaskDescription
        assert!(vm.focus_next_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::TaskDescription);
        }
    }

    /// Verifies Shift+Tab cycles backward through draft card controls.
    #[test]
    fn viewmodel_shift_tab_navigation_cycles_backward_through_card_controls() {
        // Test PRD requirement: "TAB navigation between controls" (reverse direction)
        let mut vm = create_test_view_model();

        // Start with draft task focused (initial state)
        vm.focus_element = DashboardFocusState::DraftTask(0);

        // Shift+Tab backward through card internal controls
        assert!(vm.focus_previous_control());
        // Global focus should remain on the draft task
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        // But internal focus should move to AdvancedOptionsButton
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::AdvancedOptionsButton);
        }

        assert!(vm.focus_previous_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::GoButton);
        }

        assert!(vm.focus_previous_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::ModelSelector);
        }

        assert!(vm.focus_previous_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::BranchSelector);
        }

        assert!(vm.focus_previous_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::RepositorySelector);
        }

        // Next shift+tab should cycle back to TaskDescription
        assert!(vm.focus_previous_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::ArenaModeButton);
        }

        assert!(vm.focus_previous_control());
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::TaskDescription);
        }
    }

    /// Verifies text input updates draft description correctly.
    #[test]
    fn viewmodel_text_input_updates_draft_description() {
        // Test PRD requirement: text input in draft description
        let mut vm = create_test_view_model();

        // Start with draft task focused (global focus)
        vm.focus_element = DashboardFocusState::DraftTask(0);

        // Verify the card's internal focus is on TaskDescription
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::TaskDescription);
        }

        // Type some text - should work because card internal focus is TaskDescription
        assert!(vm.handle_char_input('H'));
        assert!(vm.handle_char_input('e'));
        assert!(vm.handle_char_input('l'));
        assert!(vm.handle_char_input('l'));
        assert!(vm.handle_char_input('o'));

        // Check that the draft description was updated
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.description.lines().join("\n"), "Hello");
        } else {
            panic!("Expected draft card");
        }
    }

    /// Verifies backspace removes characters from draft description.
    #[test]
    fn viewmodel_backspace_removes_characters() {
        // Test PRD requirement: backspace functionality in text input
        let mut vm = create_test_view_model();

        // Start with draft task focused and add some text
        vm.focus_element = DashboardFocusState::DraftTask(0);
        vm.handle_char_input('H');
        vm.handle_char_input('e');
        vm.handle_char_input('l');
        vm.handle_char_input('l');
        vm.handle_char_input('o');

        // Check initial state
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.description.lines().join("\n"), "Hello");
        }

        // Backspace should remove characters
        assert!(vm.handle_backspace());
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.description.lines().join("\n"), "Hell");
        }

        assert!(vm.handle_backspace());
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.description.lines().join("\n"), "Hel");
        }
    }

    /// Verifies Shift+Enter adds newline to draft description.
    #[test]
    fn viewmodel_shift_enter_adds_newline() {
        // Test PRD requirement: "Shift+Enter creates a new line in the text area"
        let mut vm = create_test_view_model();

        // Start with draft task focused and add some text
        vm.focus_element = DashboardFocusState::DraftTask(0);
        vm.handle_char_input('L');
        vm.handle_char_input('i');
        vm.handle_char_input('n');
        vm.handle_char_input('e');
        vm.handle_char_input(' ');

        // Check initial state
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.description.lines().join("\n"), "Line ");
        }

        // Shift+Enter should add a newline
        assert!(vm.handle_enter(true)); // true = shift modifier

        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.description.lines().join("\n"), "Line \n");
        } else {
            panic!("Expected draft card");
        }
    }

    /// Verifies Enter opens selector modals for all selectors.
    #[test]
    fn viewmodel_enter_opens_modal_for_selectors() {
        // Test PRD requirement: Enter key activates modal dialogs for selectors
        let mut vm = create_test_view_model();

        // Test repository selector (card internal focus)
        vm.focus_element = DashboardFocusState::DraftTask(0);
        vm.draft_cards[0].focus_element = CardFocusElement::RepositorySelector;
        assert!(vm.handle_enter(false));
        assert_eq!(vm.modal_state, ModalState::RepositorySearch);

        // Reset modal state
        vm.close_modal(false);

        // Test branch selector (card internal focus)
        vm.draft_cards[0].focus_element = CardFocusElement::BranchSelector;
        assert!(vm.handle_enter(false));
        assert_eq!(vm.modal_state, ModalState::BranchSearch);

        // Reset modal state
        vm.close_modal(false);

        // Test model selector (card internal focus)
        vm.draft_cards[0].focus_element = CardFocusElement::ModelSelector;
        assert!(vm.handle_enter(false));
        assert_eq!(vm.modal_state, ModalState::ModelSearch);
    }

    /// Verifies suspended-mouse routing keeps task actions clickable while draft actions stay blocked.
    #[test]
    fn suspended_mouse_action_allowlist_matches_expected_behavior() {
        assert!(ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::SelectCard(1)
        ));
        assert!(ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::OpenTaskWindow(0)
        ));
        assert!(ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::StopTask(0)
        ));
        assert!(ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::DeleteTask(0)
        ));
        assert!(ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::OpenTaskInfo(0)
        ));
        assert!(ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::ArenaKeepLeft(0)
        ));
        assert!(ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::ArenaKeepRight(0)
        ));

        assert!(!ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::SelectCard(0)
        ));
        assert!(!ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::FocusDraftTextarea(0)
        ));
        assert!(!ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::ActivateRepositoryModal
        ));
        assert!(!ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::ActivateBranchModal
        ));
        assert!(!ViewModel::mouse_action_allowed_when_suspended(
            &MouseAction::ActivateAdvancedOptionsModal
        ));
    }

    /// Verifies Enter behavior depends on card internal focus element.
    #[test]
    fn arena_opponent_selector_sets_second_agent() {
        let (mut log, log_path) =
            create_viewmodel_test_log("arena_opponent_selector_sets_second_agent");
        let log_hint = log_path.display().to_string();

        let mut vm = create_test_view_model();

        let codex = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("GPT-5".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        };

        let claude = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "opus".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Claude Opus".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        };

        vm.available_models = vec![codex.clone(), claude.clone()];
        vm.focus_element = DashboardFocusState::DraftTask(0);
        vm.draft_cards[0].selected_agents = vec![codex];

        // Enable arena mode (should be available because we have a second provider).
        vm.draft_cards[0].focus_element = CardFocusElement::ArenaModeButton;
        assert!(
            vm.handle_enter(false),
            "Enter should toggle arena mode (log: {log_hint})"
        );
        assert!(
            vm.draft_cards[0].arena_mode_enabled,
            "Arena mode should be enabled (log: {log_hint})"
        );
        assert_eq!(
            vm.draft_cards[0].selected_agents.len(),
            1,
            "Toggling arena should not auto-insert an explicit opponent (log: {log_hint})"
        );

        // Open opponent selector and accept the (auto) opponent.
        vm.draft_cards[0].focus_element = CardFocusElement::ArenaOpponentModelSelector;
        assert!(
            vm.handle_enter(false),
            "Enter should open model search for opponent selector (log: {log_hint})"
        );
        assert_eq!(
            vm.modal_state,
            ModalState::ModelSearch,
            "Model search modal should be open (log: {log_hint})"
        );

        // Apply selection.
        assert!(
            vm.handle_key_event(key_event(KeyCode::Enter, KeyModifiers::empty())),
            "Enter should apply selection in modal (log: {log_hint})"
        );
        assert_eq!(
            vm.modal_state,
            ModalState::None,
            "Modal should be closed after selection (log: {log_hint})"
        );

        writeln!(
            log,
            "selected_agents={:?}",
            vm.draft_cards[0]
                .selected_agents
                .iter()
                .map(|a| (a.display_name(), a.agent.software))
                .collect::<Vec<_>>()
        )
        .expect("write log");

        assert_eq!(
            vm.draft_cards[0].selected_agents.len(),
            2,
            "Expected an explicit opponent after selection (log: {log_hint})"
        );
        assert_eq!(
            vm.draft_cards[0].selected_agents[1].agent.software,
            AgentSoftware::Claude,
            "Expected Claude as opponent (log: {log_hint})"
        );
    }

    #[test]
    fn viewmodel_enter_on_draft_card_activates_based_on_internal_focus() {
        // Test PRD requirement: Enter key on draft card activates based on internal focus
        let mut vm = create_test_view_model();

        // Start with draft task focused
        vm.focus_element = DashboardFocusState::DraftTask(0);

        // Initially, card internal focus should be on TaskDescription
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::TaskDescription);
        }

        // Enter with TaskDescription focused should launch task (same as Go button)
        // This will fail validation since description is empty, but that's expected
        assert!(!vm.handle_enter(false)); // Should return false due to validation failure
        assert!(vm.status_bar.error_message.is_some());

        // Now test with repository selector focused internally
        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.focus_element = CardFocusElement::RepositorySelector;
        }
        vm.modal_state = ModalState::None; // Reset modal state
        vm.status_bar.error_message = None; // Reset error

        assert!(vm.handle_enter(false));
        assert_eq!(vm.modal_state, ModalState::RepositorySearch);

        // Test branch selector
        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.focus_element = CardFocusElement::BranchSelector;
        }
        vm.close_modal(false);

        assert!(vm.handle_enter(false));
        assert_eq!(vm.modal_state, ModalState::BranchSearch);

        // Test model selector
        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.focus_element = CardFocusElement::ModelSelector;
        }
        vm.close_modal(false);

        assert!(vm.handle_enter(false));
        assert_eq!(vm.modal_state, ModalState::ModelSearch);

        // Test go button
        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.focus_element = CardFocusElement::GoButton;
        }
        vm.modal_state = ModalState::None;

        // Should try to launch task (will fail validation again)
        assert!(!vm.handle_enter(false));
        assert!(vm.status_bar.error_message.is_some());
    }

    /// Verifies double Esc required for exit, interrupted by other keys.
    #[test]
    fn viewmodel_escape_requires_double_press_to_request_exit() {
        let (mut log, log_path) = create_viewmodel_test_log("escape_double_press");
        let log_hint = log_path.display().to_string();

        let mut vm = create_test_view_model();
        vm.focus_element = DashboardFocusState::DraftTask(0);

        // First ESC should arm the exit confirmation state
        assert!(
            vm.handle_escape(),
            "first ESC should be handled (log: {log_hint})"
        );
        writeln!(
            log,
            "After first ESC -> armed {} requested {}",
            vm.exit_confirmation_armed, vm.exit_requested
        )
        .expect("write log");
        assert!(
            vm.exit_confirmation_armed,
            "first ESC arms exit (log: {log_hint})"
        );
        assert!(
            !vm.exit_requested,
            "no exit request after first ESC (log: {log_hint})"
        );

        // Any other key should discharge the confirmation state
        assert!(
            vm.handle_key_event(key_event(KeyCode::Tab, KeyModifiers::empty())),
            "Tab should remain handled (log: {log_hint})"
        );
        assert!(
            !vm.exit_confirmation_armed,
            "non-ESC key discharges confirmation (log: {log_hint})"
        );

        // Press ESC twice without other keys to request exit
        vm.handle_escape();
        assert!(vm.exit_confirmation_armed);
        vm.handle_escape();
        writeln!(
            log,
            "After second ESC -> armed {} requested {}",
            vm.exit_confirmation_armed, vm.exit_requested
        )
        .expect("write log");
        assert!(
            vm.exit_requested,
            "second ESC requests exit (log: {log_hint})"
        );

        // Isolate tmux operations to a test-only socket so that take_exit_request()
        // (which calls best_effort_kill_all_ah_tmux_sessions()) never kills
        // production agent panes when this test runs inside a dashboard tmux session.
        // See: DS-160 — tests killing production tmux sessions.
        std::env::set_var("TMUX_TEST_SOCKET", "ah-test-viewmodel");

        assert!(
            vm.take_exit_request(),
            "take_exit_request returns true (log: {log_hint})"
        );
        assert!(
            !vm.exit_requested,
            "exit request clears after take_exit_request (log: {log_hint})"
        );
    }

    /// Verifies task launch fails validation without description.
    #[test]
    fn viewmodel_task_launch_validation_requires_description() {
        // Test PRD requirement: Task launch validation
        let mut vm = create_test_view_model();

        // Try to launch without description
        vm.focus_element = DashboardFocusState::DraftTask(0);

        // Should fail validation
        assert!(!vm.launch_task(0, ah_core::SplitMode::None, false, None, None, None)); // Should return false for validation failure
        assert!(vm.status_bar.error_message.is_some());
        assert!(vm.status_bar.error_message.as_ref().unwrap().contains("required"));
    }

    /// Verifies task launch fails validation without models selected.
    #[test]
    fn viewmodel_task_launch_validation_requires_models() {
        // Test PRD requirement: Task launch validation
        let mut vm = create_test_view_model();

        // Add description and clear models
        vm.focus_element = DashboardFocusState::DraftTask(0);
        vm.handle_char_input('T');
        vm.handle_char_input('e');
        vm.handle_char_input('s');
        vm.handle_char_input('t');

        // Clear the models to make validation fail
        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.selected_agents.clear();
        }

        vm.focus_element = DashboardFocusState::DraftTask(0);

        // Should fail validation
        assert!(!vm.launch_task(0, ah_core::SplitMode::None, false, None, None, None)); // Should return false for validation failure
        assert!(vm.status_bar.error_message.is_some());
        assert!(vm.status_bar.error_message.as_ref().unwrap().contains("model"));
    }

    /// Verifies Ctrl+N creates new draft task and moves focus to it.
    #[test]
    fn viewmodel_ctrl_n_creates_new_draft_task() {
        // Test PRD requirement: Ctrl+N creates new draft task
        let mut vm = create_test_view_model();

        let initial_draft_count = vm.draft_cards.len();

        // Send Ctrl+N
        let ctrl_n_event = key_event(KeyCode::Char('n'), KeyModifiers::CONTROL);
        let result = vm.handle_key_event(ctrl_n_event);
        assert!(result);

        // Should have created a new draft task
        assert_eq!(vm.draft_cards.len(), initial_draft_count + 1);
        // Global focus should be on the new draft task
        assert_eq!(
            vm.focus_element,
            DashboardFocusState::DraftTask(initial_draft_count)
        );
        // The new card's internal focus should be on TaskDescription
        if let Some(card) = vm.draft_cards.get(initial_draft_count) {
            assert_eq!(card.focus_element, CardFocusElement::TaskDescription);
        }
    }

    /// Verifies auto-save timer is set when text is typed.
    #[test]
    fn viewmodel_auto_save_timer_gets_set_on_text_input() {
        // Test PRD requirement: Auto-save functionality
        let mut vm = create_test_view_model();

        // Start with draft task focused (global focus)
        vm.focus_element = DashboardFocusState::DraftTask(0);

        // Type some text (should work since card internal focus is on TaskDescription)
        vm.handle_char_input('T');
        vm.handle_char_input('e');
        vm.handle_char_input('x');
        vm.handle_char_input('t');

        // Auto-save timer should be set on the draft card
        if let Some(card) = vm.draft_cards.first() {
            assert!(card.auto_save_timer.is_some());
            assert_eq!(card.save_state, DraftSaveState::Unsaved);
            assert_eq!(card.dirty_generation, 4);
            assert_eq!(card.last_saved_generation, 0);
            assert!(card.pending_save_request_id.is_none());
        } else {
            panic!("Expected draft card");
        }
    }

    /// Verifies auto-save triggers after timer expires.
    #[test]
    fn viewmodel_auto_save_timer_expires_after_delay() {
        // Test PRD requirement: Auto-save timer expiration
        let (mut vm, ui_rx) = create_test_view_model_with_channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let _guard = runtime.enter();

        // Start with draft task focused and type something to set the timer
        vm.focus_element = DashboardFocusState::DraftTask(0);
        vm.handle_char_input('T');

        // Get the first draft card and manually set its timer to expired state
        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.auto_save_timer =
                Some(std::time::Instant::now() - std::time::Duration::from_millis(600));
        }

        // Handle tick should mark as saved
        assert!(vm.handle_tick());

        // Allow the spawned auto-save task to run and deliver its completion
        runtime.block_on(async { tokio::task::yield_now().await });
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            runtime.block_on(async { tokio::task::yield_now().await });
            if let Ok(msg) = ui_rx.try_recv() {
                vm.update(msg).expect("apply auto-save completion");
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!("Expected auto-save completion message");
            }
        }

        // Check the first draft card
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.save_state, DraftSaveState::Saved);
            assert!(card.auto_save_timer.is_none());
            assert_eq!(card.dirty_generation, card.last_saved_generation);
            assert!(card.pending_save_request_id.is_none());
        }
    }

    /// Verifies save completion updates state when generation matches.
    #[test]
    fn auto_save_completion_updates_saved_state_for_matching_generation() {
        let (mut vm, _rx) = create_test_view_model_with_channel();
        vm.focus_element = DashboardFocusState::DraftTask(0);

        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.dirty_generation = 3;
            card.last_saved_generation = 1;
            card.pending_save_request_id = Some(7);
            card.save_state = DraftSaveState::Saving;
            card.pending_save_invalidated = true;
        }

        let msg = Msg::DraftSaveCompleted {
            draft_id: vm.draft_cards[0].id.clone(),
            request_id: 7,
            generation: 3,
            result: SaveDraftResult::Success,
        };
        vm.needs_redraw = false;
        vm.update(msg).expect("update succeeds");

        let card = &vm.draft_cards[0];
        assert_eq!(card.save_state, DraftSaveState::Saved);
        assert_eq!(card.last_saved_generation, 3);
        assert!(card.pending_save_request_id.is_none());
        assert!(!card.pending_save_invalidated);
        assert!(vm.needs_redraw);
    }

    /// Verifies save completion is ignored when request ID mismatches.
    #[test]
    fn auto_save_completion_is_ignored_when_request_id_mismatch() {
        let (mut vm, _rx) = create_test_view_model_with_channel();

        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.dirty_generation = 4;
            card.last_saved_generation = 2;
            card.pending_save_request_id = Some(9);
            card.save_state = DraftSaveState::Saving;
        }

        let msg = Msg::DraftSaveCompleted {
            draft_id: vm.draft_cards[0].id.clone(),
            request_id: 8,
            generation: 4,
            result: SaveDraftResult::Success,
        };
        vm.needs_redraw = false;
        vm.update(msg).expect("update succeeds");

        let card = &vm.draft_cards[0];
        assert_eq!(card.save_state, DraftSaveState::Saving);
        assert_eq!(card.pending_save_request_id, Some(9));
        assert_eq!(card.last_saved_generation, 2);
        // No redraw should be scheduled when we ignore the completion
        assert!(!vm.needs_redraw);
    }

    /// Verifies save failure sets error state and shows error message.
    #[test]
    fn auto_save_completion_sets_error_state_on_failure() {
        let (mut vm, _rx) = create_test_view_model_with_channel();
        vm.focus_element = DashboardFocusState::DraftTask(0);

        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.dirty_generation = 5;
            card.last_saved_generation = 3;
            card.pending_save_request_id = Some(11);
            card.save_state = DraftSaveState::Saving;
        }

        let msg = Msg::DraftSaveCompleted {
            draft_id: vm.draft_cards[0].id.clone(),
            request_id: 11,
            generation: 5,
            result: SaveDraftResult::Failure {
                error: "network timeout".to_string(),
            },
        };
        vm.needs_redraw = false;
        vm.update(msg).expect("update succeeds");

        let card = &vm.draft_cards[0];
        assert_eq!(card.save_state, DraftSaveState::Error);
        assert!(card.pending_save_request_id.is_none());
        assert!(
            vm.status_bar
                .error_message
                .as_ref()
                .map(|msg| msg.contains("network timeout"))
                .unwrap_or(false)
        );
        assert!(vm.needs_redraw);
    }

    /// Verifies state is Unsaved when generation has advanced past saved.
    #[test]
    fn auto_save_completion_leaves_unsaved_when_generation_has_advanced() {
        let (mut vm, _rx) = create_test_view_model_with_channel();

        if let Some(card) = vm.draft_cards.get_mut(0) {
            card.dirty_generation = 6;
            card.last_saved_generation = 3;
            card.pending_save_request_id = Some(12);
            card.save_state = DraftSaveState::Saving;
        }

        let msg = Msg::DraftSaveCompleted {
            draft_id: vm.draft_cards[0].id.clone(),
            request_id: 12,
            generation: 4,
            result: SaveDraftResult::Success,
        };
        vm.needs_redraw = false;
        vm.update(msg).expect("update succeeds");

        let card = &vm.draft_cards[0];
        assert_eq!(card.save_state, DraftSaveState::Unsaved);
        assert!(card.pending_save_request_id.is_none());
        assert_eq!(card.last_saved_generation, 4);
        assert!(vm.needs_redraw);
    }

    /// Verifies Enter selects from modal and returns focus to task.
    #[test]
    fn viewmodel_enter_selects_from_modal_and_returns_focus() {
        // Test PRD requirement: Enter key selects entry from modal and returns focus to task entry
        let mut vm = create_test_view_model();

        // Start with focus on draft task (initial state)
        vm.focus_element = DashboardFocusState::DraftTask(0);
        vm.draft_cards[0].focus_element = CardFocusElement::ModelSelector;

        // Manually populate available models for test (since background loading is async)
        let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
        vm.available_models =
            catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

        // Open model selection modal
        assert!(vm.handle_enter(false));
        assert_eq!(vm.modal_state, ModalState::ModelSearch);
        assert!(vm.active_modal.is_some());

        // Verify initial modal state
        if let Some(modal) = &vm.active_modal {
            // Should have model options available
            assert!(!modal.filtered_options.is_empty());
            // There should be a selected option by default
            let selected_option_index = modal
                .filtered_options
                .iter()
                .enumerate()
                .find_map(|(idx, opt)| match opt {
                    FilteredOption::Option { selected: true, .. } => Some(idx),
                    _ => None,
                })
                .expect("expected at least one selected option in model selector modal");

            // The modal's selected_index should point at the same option row
            assert_eq!(modal.selected_index, selected_option_index);
        }

        // Initially, draft card buttons should not be pressed (no focus on them)
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::ModelSelector);
            // Buttons should not be focused/pressed
            assert_ne!(card.focus_element, CardFocusElement::GoButton);
        }

        // Press Enter to select from modal
        let enter_key = key_event(KeyCode::Enter, KeyModifiers::empty());
        let handled = vm.handle_key_event(enter_key);

        // The modal should be closed and selection should be applied
        assert!(handled);
        assert_eq!(vm.modal_state, ModalState::None);
        assert!(vm.active_modal.is_none());

        // Focus should return to the task description
        assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
        if let Some(card) = vm.draft_cards.first() {
            assert_eq!(card.focus_element, CardFocusElement::TaskDescription);
        }

        // Verify that the selected model was applied to the card
        if let Some(card) = vm.draft_cards.first() {
            // Should have at least one model selected
            assert!(!card.selected_agents.is_empty());
            // The first model should be the one that was selected
            if let Some(selected_model) = card.selected_agents.first() {
                // Should be one of the available models
                let model_exists = vm
                    .available_models
                    .iter()
                    .any(|model| model.display_name() == selected_model.display_name());
                assert!(model_exists);
            }
        }
    }

    /// Verifies model selection modal creates AgentSelection type.
    #[test]
    fn test_modal_input_height() {
        let mut vm = create_test_view_model();

        // Open model selection modal
        vm.open_modal(ModalState::ModelSearch);
        assert_eq!(vm.modal_state, ModalState::ModelSearch);
        assert!(vm.active_modal.is_some());

        // Check that the modal is created with AgentSelection type
        // This is tested implicitly through the rendering, but we can verify the modal type
        if let Some(modal) = &vm.active_modal {
            match &modal.modal_type {
                ModalType::AgentSelection { .. } => {} // Correct type
                _ => panic!("Expected AgentSelection modal type"),
            }
        }
    }

    /// Verifies modal text editing with backspace and delete operations.
    #[test]
    fn test_modal_text_editing_operations() {
        let mut vm = create_test_view_model();

        // Open repository search modal (which uses Search modal type)
        vm.open_modal(ModalState::RepositorySearch);
        vm.handle_char_input('t');
        vm.handle_char_input('e');
        vm.handle_char_input('s');
        vm.handle_char_input('t');

        // Verify input was added
        assert_eq!(vm.active_modal.as_ref().unwrap().input_value, "test");

        // Test delete character backward
        let backspace_event = key_event(KeyCode::Backspace, KeyModifiers::empty());
        let _ = vm.handle_keyboard_operation(
            KeyboardOperation::DeleteCharacterBackward,
            &backspace_event,
        );

        // Verify character was deleted
        assert_eq!(vm.active_modal.as_ref().unwrap().input_value, "tes");

        // Test delete to end of line
        let ctrl_k_event = key_event(KeyCode::Char('k'), KeyModifiers::CONTROL); // Ctrl+K
        let _ = vm.handle_keyboard_operation(KeyboardOperation::DeleteToEndOfLine, &ctrl_k_event);

        // Verify line was cleared
        assert_eq!(vm.active_modal.as_ref().unwrap().input_value, "");
    }

    /// Verifies Enter opens correct modal for each draft card button.
    #[test]
    fn test_draft_button_navigation_focus() {
        let mut vm = create_test_view_model();

        // Create a draft task
        vm.create_draft_task(
            "Test task".to_string(),
            "test-repo".to_string(),
            "main".to_string(),
            vec![],
            CardFocusElement::TaskDescription,
        );

        // Focus on the draft task
        vm.focus_element = DashboardFocusState::DraftTask(0);

        // Test RepositorySelector - opens RepositorySearch modal
        {
            // Set focus on repository selector
            if let Some(card) = vm.draft_cards.get_mut(0) {
                card.focus_element = CardFocusElement::RepositorySelector;
            }

            // Verify focus is set correctly
            assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
            assert_eq!(
                vm.draft_cards[0].focus_element,
                CardFocusElement::RepositorySelector
            );

            // Press ENTER to open repository search modal
            let enter_result =
                vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
            assert!(
                enter_result,
                "ENTER should be handled for RepositorySelector"
            );
            assert_eq!(
                vm.modal_state,
                ModalState::RepositorySearch,
                "Repository search modal should be open"
            );

            // Press ESC to dismiss the modal
            let esc_result =
                vm.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
            assert!(esc_result, "ESC should be handled to dismiss modal");
            assert_eq!(
                vm.modal_state,
                ModalState::None,
                "Modal should be dismissed"
            );

            // Focus should return to task description after closing repository modal.
            assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
            assert_eq!(
                vm.draft_cards[0].focus_element,
                CardFocusElement::TaskDescription
            );
        }

        // Test BranchSelector - opens BranchSearch modal
        {
            // Set focus on branch selector
            if let Some(card) = vm.draft_cards.get_mut(0) {
                card.focus_element = CardFocusElement::BranchSelector;
            }

            // Verify focus is set correctly
            assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
            assert_eq!(
                vm.draft_cards[0].focus_element,
                CardFocusElement::BranchSelector
            );

            // Press ENTER to open branch modal
            let enter_result =
                vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
            assert!(enter_result, "ENTER should be handled for BranchSelector");
            assert_eq!(
                vm.modal_state,
                ModalState::BranchSearch,
                "Branch search modal should open"
            );

            // Dismiss with Esc
            let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
            let _ = vm.handle_key_event(esc);
            assert_eq!(
                vm.modal_state,
                ModalState::None,
                "Modal should close on Esc"
            );

            // Focus returns to TaskDescription after modal dismiss (consistent with other selectors)
            assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
            assert_eq!(
                vm.draft_cards[0].focus_element,
                CardFocusElement::TaskDescription
            );
        }

        // Test ModelSelector - opens ModelSearch modal
        {
            // Set focus on model selector
            if let Some(card) = vm.draft_cards.get_mut(0) {
                card.focus_element = CardFocusElement::ModelSelector;
            }

            // Verify focus is set correctly
            assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
            assert_eq!(
                vm.draft_cards[0].focus_element,
                CardFocusElement::ModelSelector
            );

            // Press ENTER to open model search modal
            let enter_result =
                vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
            assert!(enter_result, "ENTER should be handled for ModelSelector");
            assert_eq!(
                vm.modal_state,
                ModalState::ModelSearch,
                "Model search modal should be open"
            );

            // Press ESC to dismiss the modal
            let esc_result =
                vm.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
            assert!(esc_result, "ESC should be handled to dismiss modal");
            assert_eq!(
                vm.modal_state,
                ModalState::None,
                "Modal should be dismissed"
            );

            // Focus should return to task description
            assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
            assert_eq!(
                vm.draft_cards[0].focus_element,
                CardFocusElement::TaskDescription
            );
        }

        // Test GoButton - launches task (no modal)
        {
            // Set focus on go button
            if let Some(card) = vm.draft_cards.get_mut(0) {
                card.focus_element = CardFocusElement::GoButton;
            }

            // Verify focus is set correctly
            assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
            assert_eq!(vm.draft_cards[0].focus_element, CardFocusElement::GoButton);

            // Go button doesn't open a modal, just verify no modal is open
            assert_eq!(
                vm.modal_state,
                ModalState::None,
                "No modal should be open for GoButton"
            );
        }

        // Test AdvancedOptionsButton - opens LaunchOptions modal
        // NOTE: Comprehensive keyboard & mouse interaction tests for Launch Options modal in:
        //   `crates/ah-tui/tests/launch_options_modal_interaction_tests.rs`
        {
            // Set focus on advanced options button
            if let Some(card) = vm.draft_cards.get_mut(0) {
                card.focus_element = CardFocusElement::AdvancedOptionsButton;
            }

            // Verify focus is set correctly
            assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
            assert_eq!(
                vm.draft_cards[0].focus_element,
                CardFocusElement::AdvancedOptionsButton
            );

            // Press ENTER to open the launch options modal
            let enter_result =
                vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
            assert!(
                enter_result,
                "ENTER should be handled for AdvancedOptionsButton"
            );
            assert_eq!(
                vm.modal_state,
                ModalState::LaunchOptions,
                "Launch options modal should open"
            );
            assert!(vm.active_modal.is_some(), "active_modal should be set");

            // Press ESC to dismiss the modal
            let esc_result =
                vm.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
            assert!(esc_result, "ESC should be handled to dismiss modal");
            assert_eq!(
                vm.modal_state,
                ModalState::None,
                "Modal should be dismissed"
            );

            // Focus should return to task description after closing modal.
            assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
            assert_eq!(
                vm.draft_cards[0].focus_element,
                CardFocusElement::TaskDescription
            );
        }

        // Test TaskDescription - no modal (back to start)
        {
            // Set focus on task description
            if let Some(card) = vm.draft_cards.get_mut(0) {
                card.focus_element = CardFocusElement::TaskDescription;
            }

            // Verify focus is set correctly
            assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
            assert_eq!(
                vm.draft_cards[0].focus_element,
                CardFocusElement::TaskDescription
            );

            // Task description doesn't open a modal, just verify no modal is open
            assert_eq!(
                vm.modal_state,
                ModalState::None,
                "No modal should be open for TaskDescription"
            );
        }
    }

    /// Verifies model selection modal populates with catalog agents.
    #[test]
    fn test_model_selection_modal_creation() {
        let mut vm = create_test_view_model();

        // Update the default draft task with a model
        // Use "opus" which is the default model ID in the catalog
        if let Some(card) = vm.draft_cards.first_mut() {
            card.selected_agents = vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "opus".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: Some("Claude Opus 4.6".to_string()),
                acp_stdio_launch_command: None,
                tier: None,
            }];
        }

        // Manually populate available models for test (since background loading is async)
        let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
        vm.available_models =
            catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

        // Open model selection modal
        vm.open_modal(ModalState::ModelSearch);

        // Verify modal was created with the correct type
        assert!(vm.active_modal.is_some());
        if let Some(modal) = &vm.active_modal {
            match &modal.modal_type {
                ModalType::AgentSelection { options, .. } => {
                    assert_eq!(
                        options.len(),
                        vm.available_models.len(),
                        "modal should expose every agent loaded from the catalog"
                    );
                    // Find the "Claude Opus 4.6" that was selected
                    let test_model =
                        options.iter().find(|opt| opt.name == "Claude Opus 4.6").unwrap();
                    assert_eq!(test_model.count, 1);
                    assert!(test_model.is_selected);
                }
                _ => panic!("Expected AgentSelection modal type"),
            }
        }
    }

    #[test]
    fn test_model_selection_groups_codex_models_under_provider_in_descending_order() {
        let mut vm = create_test_view_model();

        let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
        vm.available_models =
            catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

        vm.open_modal(ModalState::ModelSearch);

        let modal = vm.active_modal.as_ref().expect("model selection modal should open");
        let codex_header_index = modal
            .filtered_options
            .iter()
            .position(|option| {
                matches!(
                    option,
                    FilteredOption::Separator {
                        label: Some(label)
                    } if label == "▾ Codex"
                )
            })
            .expect("modal should contain a Codex group header");

        let codex_rows: Vec<String> = modal
            .filtered_options
            .iter()
            .skip(codex_header_index + 1)
            .take_while(|option| matches!(option, FilteredOption::Option { .. }))
            .map(|option| match option {
                FilteredOption::Option { text, .. } => text.trim().to_string(),
                _ => unreachable!("Codex rows should be selectable options"),
            })
            .collect();

        assert!(
            codex_rows.starts_with(&[
                "GPT-5.4 Codex".to_string(),
                "GPT-5.3 Codex".to_string(),
                "GPT-5.2 Codex".to_string(),
            ]),
            "Codex rows should start with descending model versions, got {:?}",
            codex_rows
        );
    }

    /// Test that Ctrl+R opens the repository switcher modal from dashboard
    #[test]
    fn test_ctrl_r_opens_repository_switcher() {
        let mut vm = create_test_view_model();

        // Verify initial state - no modal open
        assert_eq!(vm.modal_state, ModalState::None);

        // Create Ctrl+R key event
        let ctrl_r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);

        // Handle the key event
        let handled = vm.handle_key_event(ctrl_r);

        // Should be handled and modal should open
        assert!(handled, "Ctrl+R should be handled");
        assert_eq!(
            vm.modal_state,
            ModalState::RepositorySearch,
            "Modal should be RepositorySearch after Ctrl+R"
        );
        assert!(
            vm.active_modal.is_some(),
            "active_modal should be set after opening modal"
        );
    }

    /// Test that Ctrl+R works from text editing context (draft card focused)
    #[test]
    fn test_ctrl_r_works_from_draft_card() {
        let mut vm = create_test_view_model();

        // Focus on a draft card with text editing
        vm.focus_element = DashboardFocusState::DraftTask(0);
        vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

        // Verify initial state - no modal open
        assert_eq!(vm.modal_state, ModalState::None);

        // Create Ctrl+R key event
        let ctrl_r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);

        // Handle the key event
        let handled = vm.handle_key_event(ctrl_r);

        // Should be handled and modal should open (operation bubbles up)
        assert!(handled, "Ctrl+R should be handled from draft card");
        assert_eq!(
            vm.modal_state,
            ModalState::RepositorySearch,
            "Modal should be RepositorySearch after Ctrl+R from draft card"
        );
    }

    // ── Bug 3: Empty catalog guard ─────────────────────────────────────

    /// Helper to create a minimal `AgentChoice` for testing.
    fn test_agent_choice(name: &str) -> AgentChoice {
        AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: name.to_string(),
            count: 1,
            settings: Default::default(),
            display_name: Some(name.to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }
    }

    /// When the sender is dropped without sending (real catalog error: network, auth, etc.),
    /// the existing model list must be preserved so users don't lose a valid catalog on a
    /// transient failure.
    ///
    /// Regression guard for the pre-fix behavior: previously the Err path sent Vec::new()
    /// which could wipe out the catalog. Now the sender is dropped on error, signalling
    /// TryRecvError::Closed.
    #[test]
    fn check_background_loading_closed_sender_preserves_existing_models() {
        let (mut log, log_path) =
            create_viewmodel_test_log("check_background_loading_closed_preserves");
        writeln!(log, "Setting up VM with existing models").unwrap();

        let mut vm = create_test_view_model();

        // Pre-populate models to simulate a successful initial load.
        let existing_models = vec![
            test_agent_choice("claude-sonnet"),
            test_agent_choice("claude-opus"),
        ];
        vm.available_models = existing_models.clone();

        // Wire up a oneshot where the sender is dropped without sending,
        // simulating a catalog refresh error (network, auth, etc.).
        let (tx, rx) = tokio::sync::oneshot::channel::<Vec<ah_domain_types::AgentChoice>>();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        drop(tx); // Simulate refresh error: drop sender without sending.

        // Process the closed channel.
        vm.check_background_loading();

        writeln!(
            log,
            "After check_background_loading: {} models",
            vm.available_models.len()
        )
        .unwrap();

        assert_eq!(
            vm.available_models.len(),
            2,
            "Existing models must be preserved when the sender drops on error. Log: {}",
            log_path.display()
        );
        assert_eq!(vm.available_models[0].model, "claude-sonnet");
        assert_eq!(vm.available_models[1].model, "claude-opus");
        assert!(!vm.loading_models, "Loading flag must be cleared");
        assert!(vm.agents_receiver.is_none(), "Receiver must be consumed");
    }

    /// When check_background_loading receives an empty vec (Ok path: local discovery
    /// found no installed agents), the existing catalog MUST be replaced with empty.
    ///
    /// This is the core regression test for DS-bug: previously an empty Ok result was
    /// treated the same as an error and preserved the hardcoded initial list. Outside
    /// the nix devshell the discovery correctly returns empty (no agents in PATH), but
    /// the old guard kept Claude Opus 4.6 selected from the initial list → insta fail
    /// when the user tried to launch it.
    #[test]
    fn check_background_loading_empty_ok_result_replaces_existing_models() {
        let (mut log, log_path) =
            create_viewmodel_test_log("check_background_loading_empty_ok_replaces");
        writeln!(log, "Setting up VM with hardcoded initial models").unwrap();

        let mut vm = create_test_view_model();
        vm.settings.default_agents = None; // Fresh user: no configured defaults.

        // Simulate the hardcoded initial list that is set before the first real catalog refresh.
        vm.available_models = vec![
            test_agent_choice("opus"),   // Claude Opus 4.6 (hardcoded placeholder)
            test_agent_choice("sonnet"), // Claude Sonnet 4.5
        ];
        // Draft card starts empty (no default_agents configured).
        if let Some(card) = vm.draft_cards.first_mut() {
            card.selected_agents.clear();
        }

        // Wire up a oneshot that sends an empty vec (Ok path: no agents found in PATH).
        let (tx, rx) = tokio::sync::oneshot::channel();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        tx.send(Vec::new()).unwrap(); // Legitimate empty discovery result.

        vm.check_background_loading();

        writeln!(
            log,
            "After check_background_loading: {} models, draft card agents: {:?}",
            vm.available_models.len(),
            vm.draft_cards.first().map(|c| &c.selected_agents),
        )
        .unwrap();

        assert!(
            vm.available_models.is_empty(),
            "Empty Ok result must replace the hardcoded initial list so UI shows no agents available. Log: {}",
            log_path.display()
        );
        // No auto-selection should happen when catalog is empty.
        if let Some(card) = vm.draft_cards.first() {
            assert!(
                card.selected_agents.is_empty(),
                "No agent must be auto-selected when catalog is empty. Log: {}",
                log_path.display()
            );
        }
        assert!(!vm.loading_models, "Loading flag must be cleared");
    }

    /// Regression test: saved default agents (e.g. Claude from a previous nix-devshell
    /// session) must be evicted from draft card `selected_agents` when the refreshed
    /// catalog is empty (outside the devshell, binary not in PATH).
    ///
    /// Without the eviction step, the draft card retains Claude in `selected_agents`,
    /// `launch_task` passes the `!selected_agents.is_empty()` guard, and the spawn
    /// fails with "No such file or directory" because `binary_resolver` falls back to
    /// the bare binary name when it is not on PATH.
    #[test]
    fn check_background_loading_evicts_unavailable_saved_agents() {
        let (mut log, log_path) =
            create_viewmodel_test_log("check_background_loading_evicts_unavailable_saved");
        writeln!(
            log,
            "Simulating settings-restored Claude outside nix devshell"
        )
        .unwrap();

        // Use clean default settings to avoid loading `configured_agent_software`
        // from the user's config file, which would cause agents to be re-added
        // after eviction.
        let clean_settings = ah_tui::settings::Settings::default();
        let (mut vm, _rx) = create_test_view_model_with_settings(clean_settings);
        // Simulate settings.default_agents = Some([Claude opus]) — user saved this in a
        // previous session inside the nix devshell.
        let saved_claude = test_agent_choice("opus");
        vm.settings.default_agents = Some(vec![saved_claude.clone()]);

        // Draft card already has Claude selected (set during ViewModel construction from settings).
        if let Some(card) = vm.draft_cards.first_mut() {
            card.selected_agents = vec![saved_claude.clone()];
        }

        // Catalog refresh returns empty — binary not in PATH outside nix devshell.
        let (tx, rx) = tokio::sync::oneshot::channel();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        tx.send(Vec::new()).unwrap();

        vm.check_background_loading();

        writeln!(
            log,
            "After check_background_loading: draft card agents: {:?}",
            vm.draft_cards.first().map(|c| &c.selected_agents),
        )
        .unwrap();

        // Claude must be evicted so launch_task cannot fire with an unavailable binary.
        if let Some(card) = vm.draft_cards.first() {
            assert!(
                card.selected_agents.is_empty(),
                "Saved Claude selection must be evicted when catalog is empty. \
                 Without this, launch_task passes validation and spawn fails \
                 with binary-not-found. Log: {}",
                log_path.display()
            );
        } else {
            panic!("Expected a draft card");
        }
        assert!(
            vm.available_models.is_empty(),
            "available_models must be empty after empty catalog"
        );
        assert!(!vm.loading_models, "Loading flag must be cleared");
    }

    /// When `available_models` has Codex but NOT Claude, and the draft card has
    /// Claude saved in `selected_agents`, the Claude entry must be evicted while
    /// other agents remain unaffected.
    #[test]
    fn check_background_loading_evicts_only_unavailable_software() {
        let (mut log, log_path) =
            create_viewmodel_test_log("check_background_loading_evicts_only_unavailable");
        writeln!(log, "Catalog has Codex only; draft card has Claude").unwrap();

        let mut vm = create_test_view_model();
        let saved_claude = test_agent_choice("opus");
        if let Some(card) = vm.draft_cards.first_mut() {
            card.selected_agents = vec![saved_claude.clone()];
        }

        let codex_choice = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5-3".to_string(),
            count: 1,
            settings: Default::default(),
            display_name: Some("GPT-5.3 Codex".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        };

        // Catalog returns only Codex.
        let (tx, rx) = tokio::sync::oneshot::channel();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        tx.send(vec![codex_choice.clone()]).unwrap();

        vm.check_background_loading();

        writeln!(
            log,
            "After check_background_loading: draft card agents: {:?}, available_models: {}",
            vm.draft_cards.first().map(|c| &c.selected_agents),
            vm.available_models.len(),
        )
        .unwrap();

        if let Some(card) = vm.draft_cards.first() {
            assert!(
                !card.selected_agents.iter().any(|a| a.agent.software == AgentSoftware::Claude),
                "Claude must be evicted when only Codex is in the catalog. \
                 selected_agents: {:?}. Log: {}",
                card.selected_agents,
                log_path.display()
            );
        } else {
            panic!("Expected a draft card");
        }
        assert_eq!(
            vm.available_models.len(),
            1,
            "Codex must remain in available_models"
        );
        assert!(!vm.loading_models, "Loading flag must be cleared");
    }

    /// The catalog lists an installed agent with its default model only. The
    /// models the person stored, as a default agent and in a draft, are offered
    /// beside it, after each refresh, and confirming the selector keeps the
    /// draft's.
    #[test]
    fn stored_model_choices_stay_in_the_selector() {
        let settings = ah_tui::settings::Settings {
            default_agents: Some(vec![test_agent_choice("stored-default")]),
            ..Default::default()
        };
        let (mut vm, _rx) = create_test_view_model_with_settings(settings);
        vm.draft_cards[0].selected_agents = vec![test_agent_choice("stored-in-draft")];
        vm.focus_element = DashboardFocusState::DraftTask(0);

        for refresh in 1..=2 {
            let (tx, rx) = tokio::sync::oneshot::channel();
            vm.agents_receiver = Some(rx);
            vm.loading_models = true;
            tx.send(vec![test_agent_choice("default")]).unwrap();
            vm.check_background_loading();
            let listed: Vec<&str> = vm.available_models.iter().map(|m| m.model.as_str()).collect();
            assert_eq!(
                listed,
                ["default", "stored-default", "stored-in-draft"],
                "refresh {refresh}: a stored model is not offered"
            );
        }

        vm.open_modal(ModalState::ModelSearch);
        let modal = vm.active_modal.as_ref().expect("the selector is open");
        let ModalType::AgentSelection { options, .. } = &modal.modal_type else {
            panic!("expected the agent selector");
        };
        let offered: Vec<(&str, usize)> =
            options.iter().map(|option| (option.name.as_str(), option.count)).collect();
        assert_eq!(offered, [("stored-default", 0), ("stored-in-draft", 1)]);
    }

    /// With the agents named by software (the `agents` key onboarding writes),
    /// the first refresh gives a draft without an agent the first one's default
    /// model, and no refresh replaces the model of a draft that has one.
    #[test]
    fn a_refresh_keeps_the_model_chosen_in_a_draft() {
        let settings = ah_tui::settings::Settings {
            configured_agent_software: Some(vec![AgentSoftware::Claude]),
            ..Default::default()
        };
        let (mut vm, _rx) = create_test_view_model_with_settings(settings);
        let refresh = |vm: &mut ViewModel| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            vm.agents_receiver = Some(rx);
            vm.loading_models = true;
            tx.send(vec![test_agent_choice("default")]).unwrap();
            vm.check_background_loading();
            vm.draft_cards[0]
                .selected_agents
                .iter()
                .map(|choice| choice.model.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(refresh(&mut vm), ["default"], "the configured agent");

        vm.draft_cards[0].selected_agents = vec![test_agent_choice("chosen")];
        assert_eq!(
            refresh(&mut vm),
            ["chosen"],
            "a refresh replaced the draft's model"
        );
    }

    /// When check_background_loading receives empty agents and NO models
    /// exist yet (Ok path), the empty result is accepted (consistent with new behavior).
    #[test]
    fn check_background_loading_empty_result_accepted_on_initial_load() {
        let (mut log, log_path) =
            create_viewmodel_test_log("check_background_loading_empty_initial");
        writeln!(log, "Setting up VM with no existing models").unwrap();

        let mut vm = create_test_view_model();
        vm.available_models = Vec::new(); // No existing models.

        let (tx, rx) = tokio::sync::oneshot::channel();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        tx.send(Vec::new()).unwrap();

        vm.check_background_loading();

        writeln!(
            log,
            "After check_background_loading: {} models",
            vm.available_models.len()
        )
        .unwrap();

        assert!(
            vm.available_models.is_empty(),
            "Empty result should be accepted when no models exist. Log: {}",
            log_path.display()
        );
        assert!(!vm.loading_models, "Loading flag must be cleared");
    }

    /// When check_background_loading receives non-empty agents, the
    /// model catalog must be replaced normally.
    #[test]
    fn check_background_loading_replaces_models_with_nonempty_result() {
        let (mut log, log_path) = create_viewmodel_test_log("check_background_loading_replace");
        writeln!(log, "Setting up VM with old models").unwrap();

        let mut vm = create_test_view_model();
        vm.available_models = vec![test_agent_choice("old-model")];

        let new_models = vec![
            test_agent_choice("new-sonnet"),
            test_agent_choice("new-opus"),
            test_agent_choice("new-haiku"),
        ];
        let (tx, rx) = tokio::sync::oneshot::channel();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        tx.send(new_models).unwrap();

        vm.check_background_loading();

        writeln!(
            log,
            "After check_background_loading: {} models",
            vm.available_models.len()
        )
        .unwrap();

        assert_eq!(
            vm.available_models.len(),
            3,
            "Models must be replaced with non-empty result. Log: {}",
            log_path.display()
        );
        assert_eq!(vm.available_models[0].model, "new-sonnet");
        assert!(!vm.loading_models, "Loading flag must be cleared");
    }

    // -----------------------------------------------------------------------
    // Fresh-user agent selection (no hardcoded default)
    // -----------------------------------------------------------------------

    /// When `settings.default_agents` is `None` (fresh user), the draft card
    /// must start with an empty `selected_agents` list so the user is forced
    /// to pick a model explicitly.
    #[test]
    fn draft_card_has_no_default_agent_when_settings_empty() {
        let (mut log, log_path) = create_viewmodel_test_log("draft_card_no_default_agent");
        // Settings::default() has default_agents = None, matching a fresh user.
        let settings = ah_tui::settings::Settings::default();

        let (vm, _rx) = create_test_view_model_with_settings(settings);

        writeln!(
            log,
            "selected_agents count: {}",
            vm.draft_cards[0].selected_agents.len()
        )
        .unwrap();

        assert!(
            vm.draft_cards[0].selected_agents.is_empty(),
            "Draft card must have no pre-selected agents when settings.default_agents is None. Log: {}",
            log_path.display()
        );
    }

    /// When `settings.default_agents` contains explicit agent choices, those
    /// choices must appear in the draft card's `selected_agents`.
    #[test]
    fn draft_card_uses_configured_default_agents() {
        let (mut log, log_path) = create_viewmodel_test_log("draft_card_configured_default");
        let configured_agent = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "opus-test".to_string(),
            count: 1,
            settings: Default::default(),
            display_name: Some("Claude Opus Test".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        };
        let settings = ah_tui::settings::Settings {
            default_agents: Some(vec![configured_agent.clone()]),
            ..Default::default()
        };

        let (vm, _rx) = create_test_view_model_with_settings(settings);

        writeln!(
            log,
            "selected_agents count: {}, first model: {:?}",
            vm.draft_cards[0].selected_agents.len(),
            vm.draft_cards[0].selected_agents.first().map(|a| &a.model)
        )
        .unwrap();

        assert_eq!(
            vm.draft_cards[0].selected_agents.len(),
            1,
            "Draft card must contain the configured default agent. Log: {}",
            log_path.display()
        );
        assert_eq!(
            vm.draft_cards[0].selected_agents[0].model,
            "opus-test",
            "Default agent model must match configuration. Log: {}",
            log_path.display()
        );
    }

    /// Attempting to launch a task with no agent selected must fail and set an
    /// actionable hint in the status bar.
    #[test]
    fn launch_blocked_without_agent_shows_hint() {
        let (mut log, log_path) = create_viewmodel_test_log("launch_blocked_no_agent");
        // Settings::default() has default_agents = None, matching a fresh user.
        let settings = ah_tui::settings::Settings::default();

        let (mut vm, _rx) = create_test_view_model_with_settings(settings);
        // The draft card starts with no agents (verified by the test above).
        // Give it a description so the *only* validation failure is the missing agent.
        vm.draft_cards[0].description = tui_textarea::TextArea::from(["test task"]);

        let launched = vm.launch_task(0, ah_core::SplitMode::None, false, None, None, None);

        writeln!(
            log,
            "launched: {}, status_bar error: {:?}",
            launched, vm.status_bar.error_message
        )
        .unwrap();

        assert!(
            !launched,
            "launch_task must return false when no agent is selected. Log: {}",
            log_path.display()
        );
        let msg = vm.status_bar.error_message.as_deref().expect("status bar error must be set");
        assert!(
            msg.contains("AGENTS"),
            "Hint must mention AGENTS button, got: {msg:?}. Log: {}",
            log_path.display()
        );
    }

    /// When the agent catalog loads but is empty, a status-bar warning must be
    /// shown so the user knows why no models are available.
    #[test]
    fn empty_catalog_sets_status_bar_warning() {
        let (mut log, log_path) = create_viewmodel_test_log("empty_catalog_status_bar");
        let mut vm = create_test_view_model();
        vm.available_models = Vec::new();

        let (tx, rx) = tokio::sync::oneshot::channel();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        tx.send(Vec::new()).unwrap();

        vm.check_background_loading();

        writeln!(
            log,
            "status_bar error after empty catalog: {:?}",
            vm.status_bar.error_message
        )
        .unwrap();

        assert!(
            vm.available_models.is_empty(),
            "Empty result should be accepted when no models exist. Log: {}",
            log_path.display()
        );
        let msg = vm
            .status_bar
            .error_message
            .as_deref()
            .expect("status bar warning must be set when catalog is empty");
        assert!(
            msg.contains("No agents found"),
            "Warning must mention 'No agents found', got: {msg:?}. Log: {}",
            log_path.display()
        );
    }

    // -----------------------------------------------------------------------
    // Auto-selection of best available agent
    // -----------------------------------------------------------------------

    /// When `default_agents` is `None` and agents load from the catalog,
    /// the draft card must auto-select the best available agent.
    /// Priority: Claude > Codex > OpenCode > anything else.
    #[test]
    fn catalog_load_auto_selects_claude_when_available() {
        let (mut log, log_path) = create_viewmodel_test_log("auto_select_claude");
        let settings = ah_tui::settings::Settings::default();
        let (mut vm, _rx) = create_test_view_model_with_settings(settings);

        // Draft card starts empty (no default_agents configured).
        assert!(
            vm.draft_cards[0].selected_agents.is_empty(),
            "Pre-condition: draft card must have no agents before catalog loads. Log: {}",
            log_path.display()
        );

        // Simulate async catalog delivery with Claude and Codex agents.
        let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
        let agents: Vec<AgentChoice> =
            catalog.agents.into_iter().map(|m| m.to_agent_choice()).collect();
        let (tx, rx) = tokio::sync::oneshot::channel();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        tx.send(agents).unwrap();

        vm.check_background_loading();

        writeln!(
            log,
            "selected_agents after catalog load: {:?}",
            vm.draft_cards[0].selected_agents
        )
        .unwrap();

        assert_eq!(
            vm.draft_cards[0].selected_agents.len(),
            1,
            "Exactly one agent must be auto-selected. Log: {}",
            log_path.display()
        );
        assert_eq!(
            vm.draft_cards[0].selected_agents[0].agent.software,
            AgentSoftware::Claude,
            "Claude must be auto-selected as highest-priority agent. Log: {}",
            log_path.display()
        );
    }

    /// When `default_agents` is `None` and only Codex is available (no Claude),
    /// the draft card must auto-select Codex.
    #[test]
    fn catalog_load_auto_selects_codex_when_claude_unavailable() {
        let (mut log, log_path) = create_viewmodel_test_log("auto_select_codex");
        let settings = ah_tui::settings::Settings::default();
        let (mut vm, _rx) = create_test_view_model_with_settings(settings);

        // Simulate catalog with only Codex agent.
        let codex_agent = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5.2".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Codex GPT-5.2".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        tx.send(vec![codex_agent.clone()]).unwrap();

        vm.check_background_loading();

        writeln!(
            log,
            "selected_agents after catalog load: {:?}",
            vm.draft_cards[0].selected_agents
        )
        .unwrap();

        assert_eq!(
            vm.draft_cards[0].selected_agents.len(),
            1,
            "Exactly one agent must be auto-selected. Log: {}",
            log_path.display()
        );
        assert_eq!(
            vm.draft_cards[0].selected_agents[0].agent.software,
            AgentSoftware::Codex,
            "Codex must be auto-selected when Claude is absent. Log: {}",
            log_path.display()
        );
    }

    /// When only non-core agents are available, Grok Build should outrank
    /// unprioritized catalog entries.
    #[test]
    fn catalog_load_auto_selects_grok_before_unprioritized_agents() {
        let (mut log, log_path) = create_viewmodel_test_log("auto_select_grok");
        let settings = ah_tui::settings::Settings::default();
        let (mut vm, _rx) = create_test_view_model_with_settings(settings);

        let amp_agent = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Amp,
                version: "latest".to_string(),
            },
            model: "amp".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Amp Code".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        };
        let grok_agent = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Grok,
                version: "latest".to_string(),
            },
            model: "grok-build".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Grok Build".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        };

        let (tx, rx) = tokio::sync::oneshot::channel();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        tx.send(vec![amp_agent, grok_agent]).unwrap();

        vm.check_background_loading();

        writeln!(
            log,
            "selected_agents after catalog load: {:?}",
            vm.draft_cards[0].selected_agents
        )
        .unwrap();

        assert_eq!(
            vm.draft_cards[0].selected_agents.len(),
            1,
            "Exactly one agent must be auto-selected. Log: {}",
            log_path.display()
        );
        assert_eq!(
            vm.draft_cards[0].selected_agents[0].agent.software,
            AgentSoftware::Grok,
            "Grok Build must be auto-selected before unprioritized agents. Log: {}",
            log_path.display()
        );
    }

    /// When `default_agents` is explicitly configured (even if empty Vec),
    /// auto-selection must NOT override the user's choice.
    #[test]
    fn catalog_load_does_not_auto_select_when_default_agents_configured() {
        let (mut log, log_path) = create_viewmodel_test_log("no_auto_select_with_config");
        // User explicitly configured default_agents to an empty list
        // (intentional "no default" choice).
        let settings = ah_tui::settings::Settings {
            default_agents: Some(vec![]),
            ..Default::default()
        };
        let (mut vm, _rx) = create_test_view_model_with_settings(settings);

        // Simulate catalog delivery with agents available.
        let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
        let agents: Vec<AgentChoice> =
            catalog.agents.into_iter().map(|m| m.to_agent_choice()).collect();
        let (tx, rx) = tokio::sync::oneshot::channel();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        tx.send(agents).unwrap();

        vm.check_background_loading();

        writeln!(
            log,
            "selected_agents after catalog load with configured defaults: {:?}",
            vm.draft_cards[0].selected_agents
        )
        .unwrap();

        assert!(
            vm.draft_cards[0].selected_agents.is_empty(),
            "Must not auto-select when default_agents is explicitly configured. Log: {}",
            log_path.display()
        );
    }

    /// When the catalog loads empty, no agent should be auto-selected.
    #[test]
    fn catalog_load_empty_does_not_auto_select() {
        let (mut log, log_path) = create_viewmodel_test_log("no_auto_select_empty_catalog");
        let settings = ah_tui::settings::Settings::default();
        let (mut vm, _rx) = create_test_view_model_with_settings(settings);

        let (tx, rx) = tokio::sync::oneshot::channel();
        vm.agents_receiver = Some(rx);
        vm.loading_models = true;
        tx.send(vec![]).unwrap();

        vm.check_background_loading();

        writeln!(
            log,
            "selected_agents after empty catalog load: {:?}",
            vm.draft_cards[0].selected_agents
        )
        .unwrap();

        assert!(
            vm.draft_cards[0].selected_agents.is_empty(),
            "Must not auto-select when catalog is empty. Log: {}",
            log_path.display()
        );
    }
}
