// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hit-test regression tests for dashboard task cards.

mod common;
mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::theme::Theme;
use ah_tui::view::{HitTestRegistry, ViewCache, render};
use ah_tui::view_model::task_execution::ArenaTaskViewModel;
use ah_tui::view_model::task_execution::{
    TaskCardType, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{DashboardFocusState, MouseAction, ViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use support::dashboard_render::{DASHBOARD_VIEWPORTS, render_dashboard_buffer};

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
        tier: None,
    }
}

fn make_task_vm_with_state(id: &str, state: TaskState) -> TaskExecutionViewModel {
    let agent_choice = make_agent_choice();

    let task = TaskExecution {
        id: id.to_string(),
        repository: "agent-harbor".to_string(),
        branch: "main".to_string(),
        agents: vec![agent_choice.clone()],
        state,
        timestamp: "2026-01-07T12:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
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
        info: Default::default(),
        height: 5,
        card_type: match state {
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged => {
                TaskCardType::Completed {
                    delivery_indicators: String::new(),
                }
            }
            _ => TaskCardType::Active {
                activity_entries: vec![],
                pause_delete_buttons: String::new(),
            },
        },
        recent_output: std::collections::VecDeque::new(),
        arena_originated: false,
        battle_complete: false,
        arena: None,
        launch_command: None,
        focus_element: ah_tui::view_model::TaskExecutionFocusState::None,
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

fn make_task_vm(id: &str) -> TaskExecutionViewModel {
    make_task_vm_with_state(id, TaskState::Running)
}

fn make_arena_task_vm(id: &str) -> TaskExecutionViewModel {
    let left = AgentChoice {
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
    let right = make_agent_choice();

    let task = TaskExecution {
        id: id.to_string(),
        repository: "agent-harbor".to_string(),
        branch: "main".to_string(),
        agents: vec![left.clone(), right.clone()],
        state: TaskState::Running,
        timestamp: "2026-01-07T12:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    let arena = ArenaTaskViewModel::maybe_from_agents(&task.agents, task.state);

    let metadata = TaskMetadataViewModel {
        repository: task.repository.clone(),
        branch: task.branch.clone(),
        models: vec![left, right],
        state: task.state,
        timestamp: "12:00".to_string(),
        delivery_indicators: String::new(),
    };

    TaskExecutionViewModel {
        id: task.id.clone(),
        task,
        title: "Arena: Claude Opus vs GPT-5".to_string(),
        metadata,
        info: Default::default(),
        height: 5,
        card_type: TaskCardType::Active {
            activity_entries: vec![],
            pause_delete_buttons: String::new(),
        },
        recent_output: std::collections::VecDeque::new(),
        arena_originated: false,
        battle_complete: false,
        arena,
        launch_command: None,
        focus_element: ah_tui::view_model::TaskExecutionFocusState::None,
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
fn draft_controls_register_expected_hit_zones() {
    let (mut log, log_path) = common::create_test_log("draft_controls_register_expected_hit_zones");
    let theme = Theme::default();
    let mut vm = common::build_view_model();
    vm.change_focus(DashboardFocusState::DraftTask(0));

    let hits = render_dashboard(&mut vm, 80, 24, &theme);
    let zones = hits.zones();

    writeln!(log, "registered zones: {}", zones.len()).expect("write log");

    let has_repository =
        zones.iter().any(|zone| zone.action == MouseAction::ActivateRepositoryModal);
    let has_model = zones.iter().any(|zone| zone.action == MouseAction::ActivateModelModal);
    let has_branch = zones.iter().any(|zone| zone.action == MouseAction::ActivateBranchModal);
    let has_advanced_options = zones
        .iter()
        .any(|zone| zone.action == MouseAction::ActivateAdvancedOptionsModal);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(
        has_repository && has_model,
        "expected repository/model controls to be clickable; log={log_hint}",
    );
    assert!(
        has_advanced_options,
        "expected advanced options control to be clickable (no longer disabled); log={log_hint}",
    );
    assert!(
        has_branch,
        "expected branch control to be clickable (no longer disabled); log={log_hint}",
    );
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
    vm.refresh_task_cards();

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
        has_open,
        "expected task cards to register OpenTaskWindow hit zones; log={}",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[test]
fn arena_task_cards_register_keep_actions() {
    let (mut log, log_path) = common::create_test_log("arena_task_cards_register_keep_actions");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_arena_task_vm("task-arena-001")))];
    vm.refresh_task_cards();
    vm.draft_cards.clear();

    // Arena cards should surface keep-left/keep-right hit zones even at
    // standard terminal sizes (regression: panes collapsed to a single card).
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let hits = render_dashboard(&mut vm, 80, 24, &theme);

    let zones = hits.zones();
    writeln!(log, "registered zones: {}", zones.len()).expect("write log");

    let has_keep_left = zones.iter().any(|zone| zone.action == MouseAction::ArenaKeepLeft(0));
    let has_keep_right = zones.iter().any(|zone| zone.action == MouseAction::ArenaKeepRight(0));

    assert!(
        has_keep_left && has_keep_right,
        "expected arena keep hit zones; log={}",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[test]
fn task_cards_register_open_task_info_actions() {
    let (mut log, log_path) = common::create_test_log("task_cards_register_open_task_info_actions");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm("task-001")))];
    vm.refresh_task_cards();

    // Ensure drafts are hidden so the task grid is rendered in compact mode.
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let hits = render_dashboard(&mut vm, 80, 24, &theme);

    let zones = hits.zones();
    writeln!(log, "registered zones: {}", zones.len()).expect("write log");

    let Some(info_zone) = zones.iter().find(|zone| zone.action == MouseAction::OpenTaskInfo(0))
    else {
        panic!(
            "expected a task card OpenTaskInfo hit zone; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
    };

    writeln!(log, "info zone rect: {:?}", info_zone.rect).expect("write log");

    let hit = hits.hit_test(info_zone.rect.x, info_zone.rect.y).expect("hit inside info zone");
    assert_eq!(
        hit.action,
        MouseAction::OpenTaskInfo(0),
        "expected hit-test to return OpenTaskInfo; log={}",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[test]
fn task_cards_register_open_task_window_actions() {
    let (mut log, log_path) =
        common::create_test_log("task_cards_register_open_task_window_actions");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm("task-001")))];
    vm.refresh_task_cards();

    // Ensure drafts are hidden so the task grid is rendered in compact mode.
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let hits = render_dashboard(&mut vm, 80, 24, &theme);

    let zones = hits.zones();
    writeln!(log, "registered zones: {}", zones.len()).expect("write log");

    let Some(open_zone) = zones.iter().find(|zone| zone.action == MouseAction::OpenTaskWindow(0))
    else {
        panic!(
            "expected a task card OpenTaskWindow hit zone; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
    };

    writeln!(log, "open zone rect: {:?}", open_zone.rect).expect("write log");

    let hit = hits.hit_test(open_zone.rect.x, open_zone.rect.y).expect("hit inside open zone");
    assert_eq!(
        hit.action,
        MouseAction::OpenTaskWindow(0),
        "expected hit-test to return OpenTaskWindow; log={}",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[test]
fn running_task_cards_register_stop_actions() {
    let (mut log, log_path) = common::create_test_log("running_task_cards_register_stop_actions");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm_with_state(
        "task-running-001",
        TaskState::Running,
    )))];
    vm.refresh_task_cards();
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let hits = render_dashboard(&mut vm, 80, 24, &theme);
    let zones = hits.zones();
    writeln!(log, "registered zones: {}", zones.len()).expect("write log");

    let Some(stop_zone) = zones.iter().find(|zone| zone.action == MouseAction::StopTask(0)) else {
        panic!(
            "expected a task card StopTask hit zone; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
    };

    let hit = hits.hit_test(stop_zone.rect.x, stop_zone.rect.y).expect("hit inside stop zone");
    assert_eq!(
        hit.action,
        MouseAction::StopTask(0),
        "expected hit-test to return StopTask; log={}",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[test]
fn idle_task_cards_register_kill_actions_via_stop_mouse_action() {
    let (mut log, log_path) =
        common::create_test_log("idle_task_cards_register_kill_actions_via_stop_mouse_action");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm_with_state(
        "task-idle-001",
        TaskState::Paused,
    )))];
    vm.refresh_task_cards();
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let hits = render_dashboard(&mut vm, 80, 24, &theme);
    let zones = hits.zones();
    writeln!(log, "registered zones: {}", zones.len()).expect("write log");

    let Some(kill_zone) = zones.iter().find(|zone| zone.action == MouseAction::StopTask(0)) else {
        panic!(
            "expected idle task card to expose StopTask action (kill flow); log={}",
            common::format_log_hint(&log_path, &mut log)
        );
    };

    let hit = hits.hit_test(kill_zone.rect.x, kill_zone.rect.y).expect("hit inside kill zone");
    assert_eq!(
        hit.action,
        MouseAction::StopTask(0),
        "expected hit-test to return StopTask for idle kill action; log={}",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[test]
fn completed_task_cards_register_clear_actions() {
    let (mut log, log_path) =
        common::create_test_log("completed_task_cards_register_clear_actions");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm_with_state(
        "task-completed-001",
        TaskState::Completed,
    )))];
    vm.refresh_task_cards();
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let hits = render_dashboard(&mut vm, 80, 24, &theme);
    let zones = hits.zones();
    writeln!(log, "registered zones: {}", zones.len()).expect("write log");

    let Some(clear_zone) = zones.iter().find(|zone| zone.action == MouseAction::DeleteTask(0))
    else {
        panic!(
            "expected a task card DeleteTask hit zone; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
    };

    let hit = hits
        .hit_test(clear_zone.rect.x, clear_zone.rect.y)
        .expect("hit inside clear zone");
    assert_eq!(
        hit.action,
        MouseAction::DeleteTask(0),
        "expected hit-test to return DeleteTask; log={}",
        common::format_log_hint(&log_path, &mut log)
    );
}

/// Regression test: the filter bar separator line must fill **exactly**
/// `area.width` cells.  A previous off-by-one in the trailing separator
/// ("───" instead of "──") caused the line to be 1 cell wider than the
/// viewport, which ratatui silently truncated — leaving the last column
/// as a stale/empty cell that manifested as visual artifacts on wide
/// terminals.
///
/// We render at every standard dashboard viewport width and check the row
/// containing the "Existing Tasks" label.  Every cell in that row must be
/// non-empty (i.e. not the default space-with-no-style that ratatui uses
/// for cells that were never written to).
#[test]
fn filter_bar_fills_full_width_at_all_viewports() {
    let (mut log, log_path) =
        common::create_test_log("filter_bar_fills_full_width_at_all_viewports");

    let theme = Theme::default();

    for &(width, height) in DASHBOARD_VIEWPORTS {
        let mut vm = common::build_view_model();
        // Focus on existing tasks so the filter bar is rendered and drafts
        // are collapsed, giving the filter bar its full-width layout.
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);

        // Find the row containing "Existing Tasks" by scanning for the text.
        let mut filter_row: Option<u16> = None;
        'outer: for y in 0..buffer.area().height {
            for x in 0..buffer.area().width.saturating_sub(8) {
                // Collect a short window of symbols starting at (x, y).
                let snippet: String = (x..x + 8)
                    .filter_map(|cx| buffer.cell((cx, y)).map(|c| c.symbol().to_string()))
                    .collect();
                if snippet.contains("Existing") {
                    filter_row = Some(y);
                    break 'outer;
                }
            }
            // Also check for the separator characters used in the filter bar
            // in case "Existing Tasks" is truncated at very narrow widths.
            let first_cell = buffer.cell((0, y)).map(|c| c.symbol().to_string());
            let second_cell = buffer.cell((1, y)).map(|c| c.symbol().to_string());
            if first_cell.as_deref() == Some("─") && second_cell.as_deref() == Some("─") {
                // Heuristic: row starts with "──" (the leading separator).
                // Verify it also contains "┤" to distinguish from other borders.
                let has_bracket: bool = (0..buffer.area().width)
                    .any(|cx| buffer.cell((cx, y)).map(|c| c.symbol()) == Some("┤"));
                if has_bracket {
                    filter_row = Some(y);
                    break;
                }
            }
        }

        let Some(row) = filter_row else {
            writeln!(
                log,
                "viewport {}x{}: filter bar row not found (skipped)",
                width, height
            )
            .ok();
            continue;
        };

        writeln!(
            log,
            "viewport {}x{}: filter bar at row {}",
            width, height, row
        )
        .ok();

        // Check that every cell in this row has been written to.  ratatui's
        // default cell has symbol " " with Style::default() (no fg/bg set).
        // The filter bar writes styled content to every cell, so any cell
        // that still has the default style AND is a plain space indicates an
        // unwritten cell — i.e. the line was too short.
        let mut unwritten_cells = Vec::new();
        for x in 0..width {
            let cell = buffer.cell((x, row)).expect("cell in bounds");
            let is_default_style = cell.fg == ratatui::style::Color::Reset
                && cell.bg == ratatui::style::Color::Reset
                && cell.underline_color == ratatui::style::Color::Reset
                && cell.modifier == ratatui::style::Modifier::empty();
            if cell.symbol() == " " && is_default_style {
                unwritten_cells.push(x);
            }
        }

        writeln!(log, "  unwritten cells: {:?}", unwritten_cells).ok();

        let log_hint = common::format_log_hint(&log_path, &mut log);
        assert!(
            unwritten_cells.is_empty(),
            "filter bar row at viewport {}x{} has {} unwritten cell(s) at columns {:?} — \
             the line is shorter than area.width; log={}",
            width,
            height,
            unwritten_cells.len(),
            unwritten_cells,
            log_hint,
        );
    }
}
