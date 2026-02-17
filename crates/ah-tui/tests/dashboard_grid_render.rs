// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Golden snapshot tests for the dashboard task grid.
//!
//! These tests render the full dashboard into a TestBackend buffer and snapshot the
//! resulting ASCII output to guard against regressions in the dense grid layout.

mod common;
mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use ah_core::SessionEvent;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::theme::Theme;
use ah_tui::view_model::task_execution::{
    AgentActivityRow, TaskCardType, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{DashboardFocusState, Msg, ViewModel};
use chrono::Utc;
use serde_json::json;

use support::buffer_invariants::check_arena_gap_cleanliness;
use support::dashboard_render::{framed_ascii, render_dashboard_buffer};

fn is_task_title_border_symbol(symbol: &str) -> bool {
    matches!(symbol, "┌" | "╭" | "╔")
}

fn task_title_outline_style_for_icon(
    buffer: &ratatui::buffer::Buffer,
    icon: char,
) -> Option<ratatui::style::Style> {
    let area = buffer.area();
    for y in 0..area.height {
        for x in 1..area.width {
            let cell = buffer.cell((x, y)).expect("cell");
            if !cell.symbol().contains(icon) {
                continue;
            }

            let left = buffer.cell((x - 1, y)).expect("cell");
            if is_task_title_border_symbol(left.symbol()) {
                return Some(left.style());
            }
        }
    }

    None
}

fn make_settings() -> insta::Settings {
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_suffix("");
    settings.set_snapshot_path("dashboard_grid_render");
    settings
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
        working_dir: None,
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
            start_time: std::time::Instant::now(),
            end_time: None,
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
        collapsed_winner_session_id: None,
        last_tool_use_event: None,
        token_usage: Default::default(),
    }
}

fn render_dashboard(view_model: &mut ViewModel, width: u16, height: u16, theme: &Theme) -> String {
    let buffer = render_dashboard_buffer(view_model, width, height, theme);
    framed_ascii(&buffer)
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

/// DS-085: Keyboard-driven scroll (Down arrow) navigates the task grid.
///
/// With more tasks than fit on screen, pressing Down arrow key repeatedly
/// should change which cards are visible. This tests the non-mouse scroll
/// path that relies on focus navigation and auto-scroll.
#[test]
fn dashboard_keyboard_scroll_navigates_overflow_rows() {
    let (mut log, log_path) =
        common::create_test_log("dashboard_keyboard_scroll_navigates_overflow_rows");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    // Create 10 tasks to overflow the 80x24 viewport.
    vm.task_cards = (0..10)
        .map(|i| Arc::new(Mutex::new(make_task_vm(i, TaskState::Running))))
        .collect();

    vm.change_focus(DashboardFocusState::ExistingTask(0));
    let initial = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "initial:\n{}", initial);

    let initial_scroll = vm.scroll_offset;
    let _ = writeln!(log, "initial_scroll_offset={}", initial_scroll);

    // Navigate down several times to trigger scroll.
    for i in 0..8 {
        vm.change_focus(DashboardFocusState::ExistingTask(i + 1));
        let _ = render_dashboard(&mut vm, 80, 24, &theme);
    }

    let after = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "after_nav_down_8:\n{}", after);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    // Verify scroll offset changed (tasks scrolled down).
    assert!(
        vm.scroll_offset > initial_scroll,
        "scroll_offset should increase when navigating past visible cards, \
         was {} now {} (log: {})",
        initial_scroll,
        vm.scroll_offset,
        log_hint
    );

    // Save the scroll offset after scrolling down (before navigating back up).
    let scroll_after_down = vm.scroll_offset;

    // Navigate back up.
    vm.change_focus(DashboardFocusState::ExistingTask(0));
    let _ = render_dashboard(&mut vm, 80, 24, &theme);

    let final_scroll = vm.scroll_offset;
    let _ = writeln!(log, "final_scroll_after_nav_up={}", final_scroll);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        final_scroll < scroll_after_down,
        "scroll_offset should decrease when navigating back up to task 0, \
         was {} after down, now {} (log: {})",
        scroll_after_down,
        final_scroll,
        log_hint
    );
}

#[test]
fn dashboard_grid_uses_two_columns_when_width_allows() {
    let (mut log, log_path) = common::create_test_log("dashboard_grid_uses_two_columns");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = (0..12)
        .map(|i| Arc::new(Mutex::new(make_task_vm(i, TaskState::Running))))
        .collect();
    vm.scroll_offset = 0;
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let ascii = render_dashboard(&mut vm, 120, 24, &theme);
    let _ = writeln!(log, "{}", ascii);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_eq!(
        vm.task_grid_columns, 2,
        "expected 2 task columns on wide terminal (log: {})",
        log_hint
    );
}

#[test]
fn dashboard_keeps_new_task_visible_until_task_grid_scrolls() {
    let (mut log, log_path) =
        common::create_test_log("dashboard_keeps_new_task_visible_until_scroll");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = (0..24)
        .map(|i| Arc::new(Mutex::new(make_task_vm(i, TaskState::Running))))
        .collect();
    vm.scroll_offset = 0;

    assert!(vm.navigate_down_hierarchy(), "expected Draft -> FilterBar");
    assert!(
        vm.navigate_down_hierarchy(),
        "expected FilterBar -> ExistingTask"
    );
    assert_eq!(vm.focus_element, DashboardFocusState::ExistingTask(0));

    let top_ascii = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "at_top:\n{}", top_ascii);
    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(
        top_ascii.contains("New Task"),
        "expected draft card to remain visible before grid scroll (log: {})",
        log_hint
    );

    vm.change_focus(DashboardFocusState::ExistingTask(10));
    let scrolled_ascii = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "scrolled:\n{}", scrolled_ascii);
    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(
        vm.scroll_offset > 0,
        "expected focused far task to move grid scroll offset (log: {})",
        log_hint
    );
    assert!(
        !scrolled_ascii.contains("New Task"),
        "expected draft card to hide after grid scroll moves down (log: {})",
        log_hint
    );
}

#[test]
fn test_dashboard_completed_task_has_done_visual_cue() {
    let (mut log, log_path) = common::create_test_log("dashboard_done_visual_cue");
    let settings = make_settings();
    settings.bind(move || {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        vm.task_cards = vec![
            Arc::new(Mutex::new(make_task_vm(0, TaskState::Completed))),
            Arc::new(Mutex::new(make_task_vm(1, TaskState::Running))),
            Arc::new(Mutex::new(make_task_vm(2, TaskState::Completed))),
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
fn completed_task_uses_success_color() {
    let (mut log, log_path) = common::create_test_log("dashboard_completed_uses_success_color");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Completed)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let buffer = render_dashboard_buffer(&mut vm, 80, 24, &theme);
    let mut completion_icon_position = None;
    for y in 0..buffer.area().height {
        for x in 0..buffer.area().width {
            let symbol = buffer.cell((x, y)).expect("cell").symbol();
            if symbol.contains('✓') {
                completion_icon_position = Some((x, y));
                break;
            }
        }
        if completion_icon_position.is_some() {
            break;
        }
    }

    let _ = writeln!(
        log,
        "completion_icon_position={:?}",
        completion_icon_position
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);
    let (x, y) = completion_icon_position.unwrap_or_else(|| {
        panic!(
            "expected completed task icon in rendered card (log: {})",
            log_hint
        )
    });
    let style = buffer.cell((x, y)).expect("cell").style();
    assert_eq!(
        style.fg,
        Some(theme.success),
        "expected completed task icon to use success color (log: {})",
        log_hint
    );
}

#[test]
fn failed_task_outline_uses_error_color() {
    let (mut log, log_path) = common::create_test_log("dashboard_failed_outline_uses_error_color");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Failed)))];
    // Keep the task unselected so this test checks semantic failure coloring.
    vm.change_focus(DashboardFocusState::FilterBarLine);

    let rendered = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "{}", rendered);
    let log_hint = common::format_log_hint(&log_path, &mut log);
    let buffer = render_dashboard_buffer(&mut vm, 80, 24, &theme);
    let outline_style = task_title_outline_style_for_icon(&buffer, '✗').unwrap_or_else(|| {
        panic!(
            "expected failed task title icon with outline border in rendered card (log: {})",
            log_hint
        )
    });

    assert_eq!(
        outline_style.fg,
        Some(theme.error),
        "expected failed task outline to use error color (log: {})",
        log_hint
    );
}

#[test]
fn cancelled_task_outline_uses_error_color() {
    let (mut log, log_path) =
        common::create_test_log("dashboard_cancelled_outline_uses_error_color");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Cancelled)))];
    // Keep the task unselected so this test checks semantic failure coloring.
    vm.change_focus(DashboardFocusState::FilterBarLine);

    let rendered = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "{}", rendered);
    let log_hint = common::format_log_hint(&log_path, &mut log);
    let buffer = render_dashboard_buffer(&mut vm, 80, 24, &theme);
    let outline_style = task_title_outline_style_for_icon(&buffer, '⏸').unwrap_or_else(|| {
        panic!(
            "expected cancelled task title icon with outline border in rendered card (log: {})",
            log_hint
        )
    });

    assert_eq!(
        outline_style.fg,
        Some(theme.error),
        "expected cancelled task outline to use error color (log: {})",
        log_hint
    );
}

#[test]
fn battle_complete_task_outline_uses_success_color() {
    let (mut log, log_path) =
        common::create_test_log("dashboard_battle_complete_outline_uses_success_color");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    let task = Arc::new(Mutex::new(make_task_vm(0, TaskState::Failed)));
    task.lock().expect("task lock").battle_complete = true;
    vm.task_cards = vec![task];
    // Keep the task unselected so this test checks semantic success coloring.
    vm.change_focus(DashboardFocusState::FilterBarLine);

    let rendered = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "{}", rendered);
    let log_hint = common::format_log_hint(&log_path, &mut log);
    let buffer = render_dashboard_buffer(&mut vm, 80, 24, &theme);
    let outline_style = task_title_outline_style_for_icon(&buffer, '⚔').unwrap_or_else(|| {
        panic!(
            "expected battle-complete title icon with outline border in rendered card (log: {})",
            log_hint
        )
    });

    assert_eq!(
        outline_style.fg,
        Some(theme.success),
        "expected battle-complete task outline to use success color (log: {})",
        log_hint
    );
}

#[test]
fn idle_task_uses_warning_color_and_kill_action() {
    let (mut log, log_path) = common::create_test_log("dashboard_idle_uses_warning_color");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Paused)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let rendered = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "{}", rendered);

    let buffer = render_dashboard_buffer(&mut vm, 80, 24, &theme);
    let mut idle_icon_position = None;
    for y in 0..buffer.area().height {
        for x in 0..buffer.area().width {
            let symbol = buffer.cell((x, y)).expect("cell").symbol();
            if symbol.contains('⏸') {
                idle_icon_position = Some((x, y));
                break;
            }
        }
        if idle_icon_position.is_some() {
            break;
        }
    }

    let log_hint = common::format_log_hint(&log_path, &mut log);
    let (x, y) = idle_icon_position.unwrap_or_else(|| {
        panic!(
            "expected idle icon in rendered paused card (log: {})",
            log_hint
        )
    });
    let style = buffer.cell((x, y)).expect("cell").style();
    assert_eq!(
        style.fg,
        Some(theme.warning),
        "expected idle icon to use warning color (log: {})",
        log_hint
    );
    assert!(
        rendered.contains("Idle"),
        "expected paused task to render Idle status label (log: {})",
        log_hint
    );
    assert!(
        rendered.contains("Kill"),
        "expected paused task to render Kill action (log: {})",
        log_hint
    );
    assert!(
        !rendered.contains("Clear"),
        "paused task should not render Clear action (log: {})",
        log_hint
    );
}

#[test]
fn completed_task_renders_clear_action() {
    let (mut log, log_path) = common::create_test_log("completed_task_renders_clear_action");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Completed)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let rendered = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "{}", rendered);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        rendered.contains("Clear"),
        "expected completed card to offer Clear action (log: {})",
        log_hint
    );
    assert!(
        !rendered.contains("Interrupt"),
        "completed card should no longer show Interrupt action (log: {})",
        log_hint
    );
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
        before.contains("Interrupt"),
        "expected running task to show Interrupt (log: {})",
        log_hint
    );
    assert!(
        after.contains("Clear"),
        "expected completed task to show Clear (log: {})",
        log_hint
    );
    assert!(
        !after.contains("Interrupt"),
        "expected completed task to not show Interrupt (log: {})",
        log_hint
    );
}

#[test]
fn answered_prompt_transitions_stop_to_clear_visual() {
    let (mut log, log_path) =
        common::create_test_log("answered_prompt_transitions_stop_to_clear_visual");
    let settings = make_settings();
    settings.bind(move || {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Running)))];
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let before = render_dashboard(&mut vm, 80, 24, &theme);
        let _ = writeln!(log, "before:\n{}", before);

        vm.process_task_event(
            "task-000",
            SessionEvent::RawAcpMessage {
                raw_json: json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "result": {
                        "response": {
                            "output": [
                                {
                                    "type": "message",
                                    "role": "assistant",
                                    "content": [
                                        {
                                            "type": "output_text",
                                            "text": "answer complete"
                                        }
                                    ]
                                }
                            ]
                        }
                    }
                })
                .to_string(),
                method: None,
                session_id: Some("task-000".to_string()),
                ts: Utc::now(),
            },
        );
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "task-000",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );
        let after_answer = render_dashboard(&mut vm, 80, 24, &theme);
        let _ = writeln!(log, "after_answer:\n{}", after_answer);

        let log_hint = common::format_log_hint(&log_path, &mut log);
        assert!(
            before.contains("Interrupt"),
            "expected running card to show Interrupt before response (log: {})",
            log_hint
        );
        assert!(
            after_answer.contains("Kill"),
            "expected answered prompt response to show Kill with upstream status event (log: {})",
            log_hint
        );
        assert!(
            !after_answer.contains("Interrupt"),
            "expected answered prompt response to hide Interrupt (log: {})",
            log_hint
        );

        let result = std::panic::catch_unwind(|| {
            insta::assert_snapshot!(after_answer);
        });
        if result.is_err() {
            panic!("dashboard snapshot mismatch (log: {})", log_hint);
        }
    });
}

#[test]
fn codex_answer_then_idle_prompt_transitions_interrupt_to_clear_visual() {
    let (mut log, log_path) = common::create_test_log(
        "codex_answer_then_idle_prompt_transitions_interrupt_to_clear_visual",
    );
    let settings = make_settings();
    settings.bind(move || {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Running)))];
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let before = render_dashboard(&mut vm, 80, 24, &theme);
        let _ = writeln!(log, "before:\n{}", before);

        vm.process_task_event(
            "task-000",
            SessionEvent::Log {
                level: ah_core::LogLevel::Info,
                message: "• Hi. How can I help?".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "task-000",
            SessionEvent::Log {
                level: ah_core::LogLevel::Info,
                message: "› Use /skills to list available skills? for shortcuts 100% context left"
                    .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "task-000",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let after = render_dashboard(&mut vm, 80, 24, &theme);
        let _ = writeln!(log, "after:\n{}", after);
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert!(
            before.contains("Interrupt"),
            "expected running card to show Interrupt before codex response (log: {})",
            log_hint
        );
        assert!(
            after.contains("Kill"),
            "expected idle card to show Kill after codex answer+idle prompt (log: {})",
            log_hint
        );
        assert!(
            !after.contains("Interrupt"),
            "expected idle card to hide Interrupt after codex answer+idle prompt (log: {})",
            log_hint
        );

        let result = std::panic::catch_unwind(|| {
            insta::assert_snapshot!(after);
        });
        if result.is_err() {
            panic!("dashboard snapshot mismatch (log: {})", log_hint);
        }
    });
}

#[test]
fn codex_user_prompt_then_merged_working_shortcuts_transitions_interrupt_to_kill_visual() {
    let (mut log, log_path) = common::create_test_log(
        "codex_user_prompt_then_merged_working_shortcuts_transitions_interrupt_to_kill_visual",
    );
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Running)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let before = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "before:\n{}", before);

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "› Write tests for @filename".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message:
                "•Working(0s • esc to interrupt)›Write tests for @filename? for shortcuts 96% context left"
                    .to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the idle prompt Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Paused,
            ts: Utc::now(),
        },
    );

    let after = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "after:\n{}", after);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        before.contains("Interrupt"),
        "expected running card to show Interrupt before merged codex line (log: {})",
        log_hint
    );
    assert!(
        after.contains("Kill"),
        "expected merged working+shortcuts line to move card to idle/Kill (log: {})",
        log_hint
    );
    assert!(
        !after.contains("Interrupt"),
        "expected merged working+shortcuts idle card to hide Interrupt (log: {})",
        log_hint
    );
}

#[test]
fn stale_running_marker_after_codex_idle_prompt_keeps_kill_action_visual() {
    let (mut log, log_path) = common::create_test_log(
        "stale_running_marker_after_codex_idle_prompt_keeps_kill_action_visual",
    );
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Running)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "• Hi. How can I help?".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "› Use /skills to list available skills? for shortcuts 100% context left"
                .to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the idle prompt Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Paused,
            ts: Utc::now(),
        },
    );
    let idle = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "idle:\n{}", idle);

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "Working(2s) · esc to interrupt".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    let after_stale_running = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "after_stale_running:\n{}", after_stale_running);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        idle.contains("Kill"),
        "expected idle card to show Kill before stale running marker (log: {})",
        log_hint
    );
    assert!(
        after_stale_running.contains("Kill"),
        "expected stale running marker after codex idle prompt to keep Kill (log: {})",
        log_hint
    );
    assert!(
        !after_stale_running.contains("Interrupt"),
        "expected stale running marker after codex idle prompt to keep Interrupt hidden (log: {})",
        log_hint
    );
}

#[test]
fn spinner_only_running_marker_after_idle_prompt_shows_interrupt_visual() {
    let (mut log, log_path) = common::create_test_log(
        "spinner_only_running_marker_after_idle_prompt_shows_interrupt_visual",
    );
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Running)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "• Hi. How can I help?".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "› Use /skills to list available skills? for shortcuts 100% context left"
                .to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the idle prompt Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Paused,
            ts: Utc::now(),
        },
    );
    let idle = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "idle:\n{}", idle);

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "• Summarizing tests (0s • esc to interrupt)".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the running marker Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Running,
            ts: Utc::now(),
        },
    );
    let running = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "running:\n{}", running);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        idle.contains("Kill"),
        "expected idle card to show Kill before spinner running marker (log: {})",
        log_hint
    );
    assert!(
        running.contains("Interrupt"),
        "expected spinner-only running marker to show Interrupt (log: {})",
        log_hint
    );
    assert!(
        !running.contains("Kill"),
        "expected spinner-only running marker to hide Kill (log: {})",
        log_hint
    );
}

#[test]
fn warning_prefixed_running_marker_after_idle_prompt_shows_interrupt_visual() {
    let (mut log, log_path) = common::create_test_log(
        "warning_prefixed_running_marker_after_idle_prompt_shows_interrupt_visual",
    );
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Running)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "• Hi. How can I help?".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "› Use /skills to list available skills? for shortcuts 100% context left"
                .to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the idle prompt Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Paused,
            ts: Utc::now(),
        },
    );
    let idle = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "idle:\n{}", idle);

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message:
                "⚠ Heads up, quota is low. • Confirming reply protocol (0s • esc to interrupt)"
                    .to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the running marker Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Running,
            ts: Utc::now(),
        },
    );
    let running = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "running:\n{}", running);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        idle.contains("Kill"),
        "expected idle card to show Kill before warning-prefixed running marker (log: {})",
        log_hint
    );
    assert!(
        running.contains("Interrupt"),
        "expected warning-prefixed running marker to show Interrupt (log: {})",
        log_hint
    );
    assert!(
        !running.contains("Kill"),
        "expected warning-prefixed running marker to hide Kill (log: {})",
        log_hint
    );
}

#[test]
fn merged_running_prompt_with_new_signature_transitions_kill_to_interrupt_visual() {
    let (mut log, log_path) = common::create_test_log(
        "merged_running_prompt_with_new_signature_transitions_kill_to_interrupt_visual",
    );
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Running)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "• Hi. How can I help?".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "› summarize repo? for shortcuts 100% context left".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the idle prompt Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Paused,
            ts: Utc::now(),
        },
    );
    let idle = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "idle:\n{}", idle);

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message:
                "•Working(0s • esc to interrupt)›different reprompt text? for shortcuts 98% context left"
                    .to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the running reprompt Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Running,
            ts: Utc::now(),
        },
    );
    let running = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "running:\n{}", running);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        idle.contains("Kill"),
        "expected idle card to show Kill before merged running reprompt (log: {})",
        log_hint
    );
    assert!(
        running.contains("Interrupt"),
        "expected merged running+shortcuts line with new prompt signature to show Interrupt (log: {})",
        log_hint
    );
    assert!(
        !running.contains("Kill"),
        "expected resumed card to hide Kill action after merged running reprompt (log: {})",
        log_hint
    );
}

#[test]
fn codex_idle_reprompt_cycle_transitions_kill_interrupt_kill_visual() {
    let (mut log, log_path) =
        common::create_test_log("codex_idle_reprompt_cycle_transitions_kill_interrupt_kill_visual");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Running)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let running_before = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "running_before:\n{}", running_before);

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "• Hi. How can I help?".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "› Use /skills to list available skills? for shortcuts 100% context left"
                .to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the idle prompt Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Paused,
            ts: Utc::now(),
        },
    );
    let idle_after_answer = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "idle_after_answer:\n{}", idle_after_answer);

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "› explain state transitions".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "Working(2s) · esc to interrupt".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the running marker Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Running,
            ts: Utc::now(),
        },
    );
    let running_after_reprompt = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "running_after_reprompt:\n{}", running_after_reprompt);

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "• I updated the state machine.".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "› explain state transitions? for shortcuts 99% context left".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the second idle prompt Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Paused,
            ts: Utc::now(),
        },
    );
    let idle_after_second_answer = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(
        log,
        "idle_after_second_answer:\n{}",
        idle_after_second_answer
    );

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(
        running_before.contains("Interrupt"),
        "expected initial running card to show Interrupt (log: {})",
        log_hint
    );
    assert!(
        idle_after_answer.contains("Kill"),
        "expected first completion to show Kill (log: {})",
        log_hint
    );
    assert!(
        running_after_reprompt.contains("Interrupt"),
        "expected reprompted task to return to Interrupt/running (log: {})",
        log_hint
    );
    assert!(
        idle_after_second_answer.contains("Kill"),
        "expected second completion to return to Kill/idle (log: {})",
        log_hint
    );
}

#[test]
fn codex_idle_user_input_resume_transitions_kill_to_interrupt_visual() {
    let (mut log, log_path) = common::create_test_log(
        "codex_idle_user_input_resume_transitions_kill_to_interrupt_visual",
    );
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Running)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "• Hi. How can I help?".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    vm.process_task_event(
        "task-000",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "› Use /skills to list available skills? for shortcuts 100% context left"
                .to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
    );
    // Upstream producer now emits Status alongside the idle prompt Log event.
    vm.process_task_event(
        "task-000",
        SessionEvent::Status {
            status: TaskState::Paused,
            ts: Utc::now(),
        },
    );
    let idle_before_reprompt = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "idle_before_reprompt:\n{}", idle_before_reprompt);

    vm.process_task_event(
        "task-000",
        SessionEvent::UserInput {
            author: "YOU".to_string(),
            content: "continue".to_string(),
            ts: Utc::now(),
        },
    );
    let running_after_reprompt = render_dashboard(&mut vm, 80, 24, &theme);
    let _ = writeln!(log, "running_after_reprompt:\n{}", running_after_reprompt);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(
        idle_before_reprompt.contains("Kill"),
        "expected idle state to show Kill before user input resume (log: {})",
        log_hint
    );
    assert!(
        !idle_before_reprompt.contains("Interrupt"),
        "expected idle state to hide Interrupt before user input resume (log: {})",
        log_hint
    );
    assert!(
        running_after_reprompt.contains("Interrupt"),
        "expected user input resume to show Interrupt/running (log: {})",
        log_hint
    );
    assert!(
        !running_after_reprompt.contains("Kill"),
        "expected resumed state to hide Kill after user input resume (log: {})",
        log_hint
    );
}

#[test]
fn paused_arena_card_paints_background_across_entire_card_area() {
    let (mut log, log_path) =
        common::create_test_log("paused_arena_card_paints_background_across_entire_card_area");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    let left = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
    };
    let right = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.2-codex".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("GPT-5.2 Codex".to_string()),
        acp_stdio_launch_command: None,
    };
    let arena_agents = vec![left.clone(), right.clone()];
    let arena_task = TaskExecution {
        id: "task-arena-bg".to_string(),
        repository: "agent-harbor".to_string(),
        branch: "main".to_string(),
        agents: arena_agents.clone(),
        state: TaskState::Paused,
        timestamp: "2026-02-06T12:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
    };

    vm.task_cards = vec![Arc::new(Mutex::new(TaskExecutionViewModel {
        id: arena_task.id.clone(),
        task: arena_task.clone(),
        title: "Arena paused".to_string(),
        metadata: TaskMetadataViewModel {
            repository: arena_task.repository.clone(),
            branch: arena_task.branch.clone(),
            models: arena_agents.clone(),
            state: arena_task.state,
            timestamp: "12:00".to_string(),
            delivery_indicators: String::new(),
        },
        info: Default::default(),
        height: 5,
        card_type: TaskCardType::Active {
            activity_entries: vec![],
            pause_delete_buttons: String::new(),
        },
        recent_output: vec![],
        arena_originated: false,
        battle_complete: false,
        arena: ah_tui::view_model::task_execution::ArenaTaskViewModel::maybe_from_agents(
            &arena_agents,
            TaskState::Paused,
        ),
        launch_command: None,
        focus_element: ah_tui::view_model::TaskExecutionFocusState::None,
        needs_redraw: false,
        show_logs: false,
        started_at: None,
        stopped_at: None,
        estimated_input_tokens: 0,
        estimated_output_tokens: 0,
        collapsed_winner_session_id: None,
        last_tool_use_event: None,
        token_usage: Default::default(),
    }))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let buffer = render_dashboard_buffer(&mut vm, 80, 24, &theme);
    let first_rect = vm
        .last_rendered_task_card_areas
        .first()
        .copied()
        .expect("expected a rendered task card area");
    let _ = writeln!(log, "card_rect={:?}", first_rect);

    for y in first_rect.y..first_rect.y.saturating_add(first_rect.height) {
        for x in first_rect.x..first_rect.x.saturating_add(first_rect.width) {
            let cell = buffer.cell((x, y)).expect("cell in bounds");
            assert!(
                cell.style().bg.is_some(),
                "expected explicit background for task card cell ({x},{y}), symbol='{}' (log: {})",
                cell.symbol(),
                common::format_log_hint(&log_path, &mut log)
            );
        }
    }
}

/// DS-108: Empty space in task card area renders with explicit background.
///
/// Task cards that are shorter than their allocated slot should fill the
/// remaining space with an explicit background color. This ensures no
/// "holes" where the terminal's default background leaks through.
#[test]
fn task_card_empty_space_has_explicit_background() {
    let (mut log, log_path) =
        common::create_test_log("task_card_empty_space_has_explicit_background");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    // Single short card on a large viewport — lots of empty space.
    vm.task_cards = vec![Arc::new(Mutex::new(make_task_vm(0, TaskState::Running)))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    let buffer = render_dashboard_buffer(&mut vm, 80, 24, &theme);
    let card_rects = vm.last_rendered_task_card_areas.clone();

    let _ = writeln!(log, "card_rects={:?}", card_rects);

    // For the focused card area, every cell must have an explicit background.
    if let Some(rect) = card_rects.first() {
        let mut missing_bg_count = 0;
        for y in rect.y..rect.y.saturating_add(rect.height) {
            for x in rect.x..rect.x.saturating_add(rect.width) {
                let cell = buffer.cell((x, y)).expect("cell in bounds");
                if cell.style().bg.is_none() {
                    missing_bg_count += 1;
                    let _ = writeln!(
                        log,
                        "  missing bg at ({},{}) symbol='{}'",
                        x,
                        y,
                        cell.symbol()
                    );
                }
            }
        }
        let log_hint = common::format_log_hint(&log_path, &mut log);
        assert_eq!(
            missing_bg_count, 0,
            "all cells in task card area must have explicit background color \
             ({} cells missing bg, log: {})",
            missing_bg_count, log_hint
        );
    }
}

/// Regression test for Bug C: the 1-column arena gap between left and right
/// panes must contain only whitespace after rendering. Before the fix, the gap
/// column was never rendered, causing stale content from previous frames to
/// accumulate (visible as garbled characters in the live dashboard).
#[test]
fn test_arena_gap_cleared_after_render() {
    let (mut log, log_path) = common::create_test_log("arena_gap_cleared_after_render");
    let theme = Theme::default();
    let mut vm = common::build_view_model();

    // Build an arena task card with two different agents.
    let left_agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
    };
    let right_agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("GPT-5".to_string()),
        acp_stdio_launch_command: None,
    };
    let agents = vec![left_agent.clone(), right_agent.clone()];

    let task = TaskExecution {
        id: "task-arena-gap".to_string(),
        repository: "test-repo".to_string(),
        branch: "main".to_string(),
        agents: agents.clone(),
        state: TaskState::Running,
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
    };

    let metadata = ah_tui::view_model::task_execution::TaskMetadataViewModel {
        repository: task.repository.clone(),
        branch: task.branch.clone(),
        models: agents.clone(),
        state: TaskState::Running,
        timestamp: "00:00".to_string(),
        delivery_indicators: String::new(),
    };

    vm.task_cards = vec![Arc::new(Mutex::new(
        ah_tui::view_model::task_execution::TaskExecutionViewModel {
            id: task.id.clone(),
            task,
            title: "Arena gap test".to_string(),
            metadata,
            info: Default::default(),
            height: 8,
            card_type: TaskCardType::Active {
                activity_entries: vec![],
                pause_delete_buttons: String::new(),
            },
            recent_output: vec![],
            arena_originated: false,
            battle_complete: false,
            arena: ah_tui::view_model::task_execution::ArenaTaskViewModel::maybe_from_agents(
                &agents,
                TaskState::Running,
            ),
            launch_command: None,
            focus_element: ah_tui::view_model::TaskExecutionFocusState::None,
            needs_redraw: false,
            show_logs: false,
            started_at: None,
            stopped_at: None,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            collapsed_winner_session_id: None,
            last_tool_use_event: None,
            token_usage: Default::default(),
        },
    ))];
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    // Render at multiple viewport sizes to catch width-dependent issues.
    for &(width, height) in &[(80u16, 24u16), (120, 32), (160, 40)] {
        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        let card_rects = vm.last_rendered_task_card_areas.clone();
        let _ = writeln!(
            log,
            "viewport {}x{}, card_rects={:?}",
            width, height, card_rects
        );

        let violations = check_arena_gap_cleanliness(&buffer, &card_rects);
        let log_hint = common::format_log_hint(&log_path, &mut log);
        assert!(
            violations.is_empty(),
            "arena gap cleanliness violations at {}x{}: {:?} (log: {})",
            width,
            height,
            violations,
            log_hint,
        );
    }
}
