// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hit-test regression tests for dashboard task cards.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::theme::Theme;
use ah_tui::view::{HitTestRegistry, ViewCache, render};
use ah_tui::view_model::task_execution::{
    TaskCardType, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{DashboardFocusState, MouseAction, ViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn make_agent_choice() -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("GPT-5".to_string()),
        acp_stdio_launch_command: None,
    }
}

fn make_task_vm(id: &str) -> TaskExecutionViewModel {
    let agent_choice = make_agent_choice();

    let task = TaskExecution {
        id: id.to_string(),
        repository: "agent-harbor".to_string(),
        branch: "main".to_string(),
        agents: vec![agent_choice.clone()],
        state: TaskState::Running,
        timestamp: "2026-01-07T12:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
    };

    let metadata = TaskMetadataViewModel {
        repository: task.repository.clone(),
        branch: task.branch.clone(),
        models: vec![agent_choice],
        state: task.state,
        timestamp: "12:00".to_string(),
        delivery_indicators: String::new(),
    };

    TaskExecutionViewModel {
        id: task.id.clone(),
        task,
        title: "Task".to_string(),
        metadata,
        height: 5,
        card_type: TaskCardType::Active {
            activity_entries: vec![],
            pause_delete_buttons: String::new(),
        },
        recent_output: vec![],
        arena: None,
        launch_command: None,
        focus_element: ah_tui::view_model::TaskExecutionFocusState::None,
        needs_redraw: false,
    }
}

fn render_dashboard(
    view_model: &mut ViewModel,
    width: u16,
    height: u16,
    theme: &Theme,
) -> HitTestRegistry<MouseAction> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let mut cache = ViewCache::default();
    let mut hits = HitTestRegistry::new();

    terminal
        .draw(|f| render(f, view_model, &mut cache, &mut hits, theme))
        .expect("render");

    hits
}

#[test]
fn task_cards_register_select_card_actions() {
    let (mut log, log_path) = common::create_test_log("task_cards_register_select_card_actions");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![
        Arc::new(Mutex::new(make_task_vm("task-001"))),
        Arc::new(Mutex::new(make_task_vm("task-002"))),
    ];

    // Ensure drafts are hidden so the task grid is rendered in compact mode.
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let hits = render_dashboard(&mut vm, 80, 24, &theme);

    let zones = hits.zones();
    writeln!(log, "registered zones: {}", zones.len()).expect("write log");

    let has_select = zones.iter().any(|zone| zone.action == MouseAction::SelectCard(1));
    let has_open = zones.iter().any(|zone| matches!(zone.action, MouseAction::OpenTaskWindow(_)));

    assert!(
        has_select,
        "expected at least one task card SelectCard hit zone; log={}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        !has_open,
        "did not expect task cards to register OpenTaskWindow hit zones; log={}",
        common::format_log_hint(&log_path, &mut log)
    );
}
