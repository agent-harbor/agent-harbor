// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mouse interaction context guards for dashboard draft controls.

mod common;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::view_model::agents_selector_model::MouseAction;
use ah_tui::view_model::task_execution::{
    TaskCardType, TaskExecutionFocusState, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{DashboardFocusState, ModalState};
use std::io::Write;
use std::sync::{Arc, Mutex};

fn make_running_task_vm(task_id: &str) -> TaskExecutionViewModel {
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.2-codex".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("GPT-5.2 Codex".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let task = TaskExecution {
        id: task_id.to_string(),
        repository: "repo".to_string(),
        branch: "main".to_string(),
        agents: vec![agent.clone()],
        state: TaskState::Running,
        timestamp: "2026-02-06T00:00:00Z".to_string(),
        activity: vec!["Working".to_string()],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    TaskExecutionViewModel {
        id: task.id.clone(),
        task: task.clone(),
        title: "Running task".to_string(),
        metadata: TaskMetadataViewModel {
            repository: task.repository,
            branch: task.branch,
            models: vec![agent],
            state: task.state,
            timestamp: task.timestamp,
            delivery_indicators: String::new(),
        },
        info: Default::default(),
        height: 2,
        card_type: TaskCardType::Active {
            activity_entries: Vec::new(),
            pause_delete_buttons: "Pause | Delete".to_string(),
        },
        recent_output: std::collections::VecDeque::new(),
        arena_originated: false,
        battle_complete: false,
        arena: None,
        launch_command: None,
        focus_element: TaskExecutionFocusState::None,
        needs_redraw: false,
        show_logs: false,
        started_at: None,
        stopped_at: None,
        estimated_input_tokens: 0,
        estimated_output_tokens: 0,
        cumulative_running: chrono::Duration::zero(),
        last_running_start: None,
        collapsed_winner_session_id: None,
        last_tool_use_event: None,
        token_usage: Default::default(),
        prepared_workspace: Default::default(),
    }
}

#[test]
fn draft_modal_mouse_actions_are_ignored_when_existing_task_is_focused() {
    let (mut log, log_path) =
        common::create_test_log("draft_modal_mouse_actions_ignored_when_existing_task_focused");

    let mut vm = common::build_view_model();
    vm.task_cards.push(Arc::new(Mutex::new(make_running_task_vm("task-1"))));
    vm.change_focus(DashboardFocusState::ExistingTask(0));
    vm.selected_card = 1;

    vm.perform_mouse_action(MouseAction::ActivateRepositoryModal);
    vm.perform_mouse_action(MouseAction::ActivateBranchModal);
    vm.perform_mouse_action(MouseAction::ActivateModelModal);
    vm.perform_mouse_action(MouseAction::ActivateAdvancedOptionsModal);

    writeln!(log, "focus={:?}", vm.focus_element).expect("write log");
    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        vm.focus_element,
        DashboardFocusState::ExistingTask(0),
        "draft-only mouse actions should not steal focus from existing task cards (log: {})",
        log_hint
    );
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "draft-only mouse actions should not open modals when draft is not focused (log: {})",
        log_hint
    );
}

#[test]
fn branch_mouse_action_opens_modal_when_draft_is_focused() {
    let (mut log, log_path) =
        common::create_test_log("branch_mouse_action_opens_modal_when_draft_is_focused");

    let mut vm = common::build_view_model();
    vm.change_focus(DashboardFocusState::DraftTask(0));

    // Branch modal should open via mouse action
    vm.perform_mouse_action(MouseAction::ActivateBranchModal);

    writeln!(log, "focus={:?}", vm.focus_element).expect("write log");
    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        vm.modal_state,
        ModalState::BranchSearch,
        "branch mouse action should open BranchSearch modal (log: {})",
        log_hint
    );
    assert!(
        vm.active_modal.is_some(),
        "active_modal should be set after opening branch modal (log: {})",
        log_hint
    );

    tracing::info!("OK. Log: {log_hint}");
}

#[test]
fn advanced_options_mouse_action_opens_modal_when_draft_is_focused() {
    let (mut log, log_path) =
        common::create_test_log("advanced_options_mouse_action_opens_modal_when_draft_is_focused");

    let mut vm = common::build_view_model();
    vm.change_focus(DashboardFocusState::DraftTask(0));

    // Advanced options modal is now enabled
    vm.perform_mouse_action(MouseAction::ActivateAdvancedOptionsModal);

    writeln!(log, "focus={:?}", vm.focus_element).expect("write log");
    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "advanced options mouse action should open LaunchOptions modal (log: {})",
        log_hint
    );
    assert!(
        vm.active_modal.is_some(),
        "active_modal should be set after opening LaunchOptions (log: {})",
        log_hint
    );
}
