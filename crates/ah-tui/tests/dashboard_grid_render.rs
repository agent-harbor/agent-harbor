// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Golden snapshot tests for the dashboard task grid.
//!
//! These tests render the full dashboard into a TestBackend buffer and snapshot the
//! resulting ASCII output to guard against regressions in the dense grid layout.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use ah_core::SessionEvent;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::theme::Theme;
use ah_tui::view::{HitTestRegistry, ViewCache, render};
use ah_tui::view_model::task_execution::{
    AgentActivityRow, TaskCardType, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{DashboardFocusState, Msg, ViewModel};
use chrono::Utc;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn make_settings() -> insta::Settings {
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_suffix("");
    settings.set_snapshot_path("dashboard_grid_render");
    settings
}

fn framed_ascii(buffer: &ratatui::buffer::Buffer) -> String {
    let w = buffer.area().width as usize;
    let h = buffer.area().height as usize;
    let mut ascii = String::new();
    ascii.push('╔');
    ascii.push_str(&"═".repeat(w));
    ascii.push('╗');
    ascii.push('\n');
    for y in 0..h {
        ascii.push('║');
        for x in 0..w {
            let cell = buffer.cell((x as u16, y as u16)).expect("cell in bounds");
            ascii.push(cell.symbol().chars().next().unwrap_or(' '));
        }
        ascii.push('║');
        ascii.push('\n');
    }
    ascii.push('╚');
    ascii.push_str(&"═".repeat(w));
    ascii.push('╝');
    ascii
}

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

fn make_task_vm(index: usize, state: TaskState) -> TaskExecutionViewModel {
    let agent_choice = make_agent_choice();

    let task = TaskExecution {
        id: format!("task-{:03}", index),
        repository: "agent-harbor".to_string(),
        branch: format!("branch-{}", index % 4),
        agents: vec![agent_choice.clone()],
        state,
        timestamp: "2026-01-07T12:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
    };

    let metadata = TaskMetadataViewModel {
        repository: task.repository.clone(),
        branch: task.branch.clone(),
        models: vec![agent_choice],
        state,
        timestamp: "12:00".to_string(),
        delivery_indicators: String::new(),
    };

    let activity = vec![
        AgentActivityRow::AgentThought {
            thought: format!("thinking {}", index),
        },
        AgentActivityRow::ToolUse {
            tool_name: "rg".to_string(),
            tool_execution_id: format!("tool-{}", index),
            last_line: Some("Found matches".to_string()),
            completed: false,
            status: ah_domain_types::task::ToolStatus::Started,
            pipeline: None,
        },
    ];

    TaskExecutionViewModel {
        id: task.id.clone(),
        task,
        title: format!("Task {}", index),
        metadata,
        info: Default::default(),
        height: 5,
        card_type: TaskCardType::Active {
            activity_entries: activity,
            pause_delete_buttons: String::new(),
        },
        recent_output: vec![],
        arena: None,
        launch_command: None,
        focus_element: ah_tui::view_model::TaskExecutionFocusState::None,
        needs_redraw: false,
    }
}

fn render_dashboard(view_model: &mut ViewModel, width: u16, height: u16, theme: &Theme) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let mut cache = ViewCache::default();
    let mut hits = HitTestRegistry::new();

    terminal
        .draw(|f| render(f, view_model, &mut cache, &mut hits, theme))
        .expect("render");

    framed_ascii(terminal.backend().buffer())
}

#[test]
fn test_dashboard_grid_renders_as_2x2() {
    let (mut log, log_path) = common::create_test_log("dashboard_grid_2x2");
    let settings = make_settings();
    settings.bind(move || {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        vm.task_cards = (0..9)
            .map(|i| Arc::new(Mutex::new(make_task_vm(i, TaskState::Running))))
            .collect();

        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let ascii = render_dashboard(&mut vm, 80, 24, &theme);
        let _ = writeln!(log, "{}", ascii);
        let log_hint = common::format_log_hint(&log_path, &mut log);

        let result = std::panic::catch_unwind(|| {
            insta::assert_snapshot!(ascii);
        });
        if result.is_err() {
            panic!("dashboard snapshot mismatch (log: {})", log_hint);
        }
    });
}

#[test]
fn dashboard_grid_scrolls_down_by_one_row_on_80x24() {
    let (mut log, log_path) = common::create_test_log("dashboard_grid_scroll_down_one_row");
    let settings = make_settings();
    settings.bind(move || {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        vm.task_cards = (0..20)
            .map(|i| Arc::new(Mutex::new(make_task_vm(i, TaskState::Running))))
            .collect();

        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Prime view-derived layout hints (e.g. max scroll offset) before scrolling.
        let initial = render_dashboard(&mut vm, 80, 24, &theme);
        let _ = writeln!(log, "initial:\n{}", initial);

        vm.update(Msg::MouseScrollDown { column: 0, row: 0 }).expect("scroll down");

        let ascii = render_dashboard(&mut vm, 80, 24, &theme);
        let _ = writeln!(log, "after_scroll:\n{}", ascii);
        let log_hint = common::format_log_hint(&log_path, &mut log);

        let result = std::panic::catch_unwind(|| {
            insta::assert_snapshot!(ascii);
        });
        if result.is_err() {
            panic!("dashboard snapshot mismatch (log: {})", log_hint);
        }
    });
}

#[test]
fn test_dashboard_paused_task_has_ready_visual_cue() {
    let (mut log, log_path) = common::create_test_log("dashboard_ready_visual_cue");
    let settings = make_settings();
    settings.bind(move || {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        vm.task_cards = vec![
            Arc::new(Mutex::new(make_task_vm(0, TaskState::Paused))),
            Arc::new(Mutex::new(make_task_vm(1, TaskState::Running))),
            Arc::new(Mutex::new(make_task_vm(2, TaskState::Paused))),
        ];

        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let ascii = render_dashboard(&mut vm, 80, 24, &theme);
        let _ = writeln!(log, "{}", ascii);
        let log_hint = common::format_log_hint(&log_path, &mut log);

        let result = std::panic::catch_unwind(|| {
            insta::assert_snapshot!(ascii);
        });
        if result.is_err() {
            panic!("dashboard snapshot mismatch (log: {})", log_hint);
        }
    });
}

#[test]
fn test_dashboard_completed_task_renders_clear_action() {
    let (mut log, log_path) = common::create_test_log("dashboard_clear_action");
    let settings = make_settings();
    settings.bind(move || {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Completed)))];

        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let ascii = render_dashboard(&mut vm, 80, 24, &theme);
        let _ = writeln!(log, "{}", ascii);
        let log_hint = common::format_log_hint(&log_path, &mut log);

        let result = std::panic::catch_unwind(|| {
            insta::assert_snapshot!(ascii);
        });
        if result.is_err() {
            panic!("dashboard snapshot mismatch (log: {})", log_hint);
        }
    });
}

#[test]
fn stop_action_transitions_to_clear_on_completion() {
    let (mut log, log_path) = common::create_test_log("dashboard_stop_transitions_to_clear");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Running)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let before = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "before:\n{}", before);

    let task_id = "task-000";
    vm.process_task_event(
        task_id,
        SessionEvent::Status {
            status: TaskState::Completed,
            ts: Utc::now(),
        },
    );

    let after = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "after:\n{}", after);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        before.contains("Stop"),
        "expected running task to show Stop (log: {})",
        log_hint
    );
    assert!(
        after.contains("Clear"),
        "expected completed task to show Clear (log: {})",
        log_hint
    );
    assert!(
        !after.contains("Stop"),
        "expected completed task to not show Stop (log: {})",
        log_hint
    );
}
