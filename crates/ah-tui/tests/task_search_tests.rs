// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the task search palette and filtering behavior.

mod common;

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::view_model::task_execution::{
    TaskCardType, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{DashboardFocusState, ModalState, ViewModel};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn make_task_card(
    index: usize,
    title: &str,
    repository: &str,
    model: &str,
    state: TaskState,
) -> Arc<Mutex<TaskExecutionViewModel>> {
    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: model.to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some(model.to_string()),
        acp_stdio_launch_command: None,
    };

    let task = TaskExecution {
        id: format!("task-{index:03}"),
        repository: repository.to_string(),
        branch: "main".to_string(),
        agents: vec![agent_choice.clone()],
        state,
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
    };

    let metadata = TaskMetadataViewModel {
        repository: task.repository.clone(),
        branch: task.branch.clone(),
        models: vec![agent_choice],
        state,
        timestamp: "00:00".to_string(),
        delivery_indicators: String::new(),
    };

    Arc::new(Mutex::new(TaskExecutionViewModel {
        id: task.id.clone(),
        task,
        title: title.to_string(),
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
    }))
}

fn press_key(vm: &mut ViewModel, code: KeyCode) {
    let key = KeyEvent::new(code, KeyModifiers::empty());
    vm.handle_key_event(key);
}

fn type_query(vm: &mut ViewModel, query: &str) {
    for ch in query.chars() {
        press_key(vm, KeyCode::Char(ch));
    }
}

fn clear_query(vm: &mut ViewModel) {
    while !vm.task_search_query.is_empty() {
        press_key(vm, KeyCode::Backspace);
    }
}

#[test]
fn task_search_filters_case_insensitive_substrings() {
    let (mut log, log_path) = common::create_test_log("task_search_filters");
    let mut vm = common::build_view_model();
    vm.task_cards = vec![
        make_task_card(0, "Fix docs", "agent-harbor", "GPT-5.2", TaskState::Running),
        make_task_card(
            1,
            "Cleanup",
            "design-system",
            "Claude Opus 4.6",
            TaskState::Paused,
        ),
        make_task_card(
            2,
            "Ship release",
            "infra",
            "Gemini 2.5",
            TaskState::Completed,
        ),
        make_task_card(3, "Misc", "tools", "GPT-4o", TaskState::Failed),
    ];
    vm.focus_element = DashboardFocusState::ExistingTask(0);

    press_key(&mut vm, KeyCode::Char('/'));
    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_eq!(
        vm.modal_state,
        ModalState::TaskSearch,
        "Slash should open task search (log: {log_hint})"
    );

    type_query(&mut vm, "fix");
    writeln!(log, "query=fix indices={:?}", vm.filtered_task_indices()).expect("write log");
    assert_eq!(
        vm.filtered_task_indices(),
        &[0],
        "Title match should filter to task 0 (log: {log_hint})"
    );

    clear_query(&mut vm);
    type_query(&mut vm, "HARBOR");
    writeln!(log, "query=HARBOR indices={:?}", vm.filtered_task_indices()).expect("write log");
    assert_eq!(
        vm.filtered_task_indices(),
        &[0],
        "Repo match should be case-insensitive (log: {log_hint})"
    );

    clear_query(&mut vm);
    type_query(&mut vm, "opus");
    writeln!(log, "query=opus indices={:?}", vm.filtered_task_indices()).expect("write log");
    assert_eq!(
        vm.filtered_task_indices(),
        &[1],
        "Model match should filter to task 1 (log: {log_hint})"
    );

    clear_query(&mut vm);
    type_query(&mut vm, "DONE");
    writeln!(log, "query=DONE indices={:?}", vm.filtered_task_indices()).expect("write log");
    assert_eq!(
        vm.filtered_task_indices(),
        &[2],
        "Status match should be case-insensitive (log: {log_hint})"
    );
}

#[test]
fn task_search_escape_closes_then_clears_filter() {
    let (mut log, log_path) = common::create_test_log("task_search_escape");
    let mut vm = common::build_view_model();
    vm.task_cards = vec![
        make_task_card(0, "Alpha", "agent-harbor", "GPT-5.2", TaskState::Running),
        make_task_card(1, "Beta", "infra", "Claude Opus 4.6", TaskState::Paused),
    ];
    vm.focus_element = DashboardFocusState::ExistingTask(0);

    press_key(&mut vm, KeyCode::Char('/'));
    type_query(&mut vm, "har");

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_eq!(
        vm.modal_state,
        ModalState::TaskSearch,
        "Task search modal should be open (log: {log_hint})"
    );
    assert_eq!(
        vm.filtered_task_indices(),
        &[0],
        "Filter should be active before Esc (log: {log_hint})"
    );

    press_key(&mut vm, KeyCode::Esc);
    writeln!(
        log,
        "after esc: modal={:?} query={} indices={:?}",
        vm.modal_state,
        vm.task_search_query,
        vm.filtered_task_indices()
    )
    .expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "First Esc should close modal (log: {log_hint})"
    );
    assert!(
        !vm.task_search_query.is_empty(),
        "Query should persist after closing modal (log: {log_hint})"
    );
    assert_eq!(
        vm.filtered_task_indices(),
        &[0],
        "Filter should persist after closing modal (log: {log_hint})"
    );

    press_key(&mut vm, KeyCode::Esc);
    writeln!(
        log,
        "after esc esc: modal={:?} query={} indices={:?}",
        vm.modal_state,
        vm.task_search_query,
        vm.filtered_task_indices()
    )
    .expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Second Esc should not open modal (log: {log_hint})"
    );
    assert!(
        vm.task_search_query.is_empty(),
        "Query should clear on second Esc (log: {log_hint})"
    );
    assert_eq!(
        vm.filtered_task_indices().len(),
        vm.task_cards.len(),
        "Filter should reset to all tasks (log: {log_hint})"
    );
}

#[test]
fn task_search_ctrl_f_opens_modal() {
    let (mut log, log_path) = common::create_test_log("task_search_ctrl_f_opens_modal");
    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_task_card(
        0,
        "Ctrl-F",
        "agent-harbor",
        "GPT-5.2",
        TaskState::Running,
    )];
    vm.focus_element = DashboardFocusState::ExistingTask(0);

    let key = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL);
    vm.handle_key_event(key);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    writeln!(
        log,
        "modal_state={:?} query={} indices={:?}",
        vm.modal_state,
        vm.task_search_query,
        vm.filtered_task_indices()
    )
    .expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::TaskSearch,
        "Ctrl+F should open task search (log: {log_hint})"
    );
}

#[test]
fn slash_opens_task_search_from_empty_draft_when_tasks_exist() {
    let (mut log, log_path) =
        common::create_test_log("task_search_opens_from_empty_draft_with_visible_tasks");
    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_task_card(
        0,
        "Alpha",
        "agent-harbor",
        "GPT-5.2",
        TaskState::Running,
    )];
    vm.focus_element = DashboardFocusState::DraftTask(0);

    press_key(&mut vm, KeyCode::Char('/'));

    let log_hint = common::format_log_hint(&log_path, &mut log);
    writeln!(
        log,
        "modal_state={:?} query={} drafts={}",
        vm.modal_state,
        vm.task_search_query,
        vm.draft_cards.len()
    )
    .expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::TaskSearch,
        "Slash should open task search from an empty focused draft when tasks exist (log: {log_hint})"
    );
    assert!(
        vm.draft_cards[0].description.lines().iter().all(|line| line.trim().is_empty()),
        "Opening search must not inject a literal slash into the draft textarea (log: {log_hint})"
    );
}

#[test]
fn slash_does_not_open_task_search_when_modal_active() {
    let (mut log, log_path) = common::create_test_log("task_search_blocked_by_modal");
    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_task_card(
        0,
        "Alpha",
        "agent-harbor",
        "GPT-5.2",
        TaskState::Running,
    )];

    vm.open_modal(ModalState::Settings);
    press_key(&mut vm, KeyCode::Char('/'));

    let log_hint = common::format_log_hint(&log_path, &mut log);
    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::Settings,
        "Slash should not override active modal (log: {log_hint})"
    );
}

#[test]
fn question_mark_opens_shortcut_help_instead_of_task_search() {
    let (mut log, log_path) = common::create_test_log("shortcut_help_opens_from_question_mark");
    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_task_card(
        0,
        "Alpha",
        "agent-harbor",
        "GPT-5.2",
        TaskState::Running,
    )];
    vm.focus_element = DashboardFocusState::ExistingTask(0);

    let key = KeyEvent::new(KeyCode::Char('?'), KeyModifiers::SHIFT);
    vm.handle_key_event(key);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::ShortcutHelp,
        "Question mark should open shortcut help (log: {log_hint})"
    );

    let title = vm.active_modal.as_ref().map(|modal| modal.title.clone());
    assert_eq!(
        title.as_deref(),
        Some("Keyboard Shortcuts"),
        "Shortcut help should use the documented title (log: {log_hint})"
    );

    let key = KeyEvent::new(KeyCode::Char('?'), KeyModifiers::SHIFT);
    vm.handle_key_event(key);
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Pressing question mark again should close shortcut help (log: {log_hint})"
    );
}

#[test]
fn shift_slash_opens_shortcut_help_instead_of_task_search() {
    let (mut log, log_path) = common::create_test_log("shortcut_help_opens_from_shift_slash");
    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_task_card(
        0,
        "Alpha",
        "agent-harbor",
        "GPT-5.2",
        TaskState::Running,
    )];
    vm.focus_element = DashboardFocusState::ExistingTask(0);

    let key = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::SHIFT);
    vm.handle_key_event(key);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::ShortcutHelp,
        "Shift+/ should open shortcut help instead of task search (log: {log_hint})"
    );
}

#[test]
fn ctrl_n_does_not_create_draft_while_task_search_is_open() {
    let (mut log, log_path) = common::create_test_log("task_search_ctrl_n_does_not_create_draft");
    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_task_card(
        0,
        "Search target",
        "agent-harbor",
        "GPT-5.2",
        TaskState::Running,
    )];
    vm.focus_element = DashboardFocusState::ExistingTask(0);

    press_key(&mut vm, KeyCode::Char('/'));
    type_query(&mut vm, "search");
    let initial_drafts = vm.draft_cards.len();

    let handled = vm.handle_ctrl_n();
    writeln!(
        log,
        "handled={handled} modal={:?} drafts={} query={}",
        vm.modal_state,
        vm.draft_cards.len(),
        vm.task_search_query
    )
    .expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        !handled,
        "Ctrl+N should not create a draft while task search is open (log: {log_hint})"
    );
    assert_eq!(
        vm.modal_state,
        ModalState::TaskSearch,
        "Task search modal should remain open (log: {log_hint})"
    );
    assert_eq!(
        vm.draft_cards.len(),
        initial_drafts,
        "Draft count should stay unchanged while task search is open (log: {log_hint})"
    );
}

#[test]
fn ctrl_slash_opens_shortcut_help_from_textarea_focus() {
    let (mut log, log_path) = common::create_test_log("shortcut_help_opens_from_ctrl_slash");
    let mut vm = common::build_view_model();
    vm.focus_element = DashboardFocusState::DraftTask(0);

    let key = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::CONTROL);
    vm.handle_key_event(key);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    writeln!(log, "modal_state={:?}", vm.modal_state).expect("write log");
    assert_eq!(
        vm.modal_state,
        ModalState::ShortcutHelp,
        "Ctrl+/ should open shortcut help even from the draft textarea (log: {log_hint})"
    );
}

#[test]
fn literal_question_mark_in_draft_textarea_inserts_text_instead_of_opening_shortcut_help() {
    let (mut log, log_path) =
        common::create_test_log("literal_question_mark_in_draft_textarea_inserts_text");
    let mut vm = common::build_view_model();
    vm.focus_element = DashboardFocusState::DraftTask(0);

    let key = KeyEvent::new(KeyCode::Char('?'), KeyModifiers::SHIFT);
    vm.handle_key_event(key);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    writeln!(
        log,
        "modal_state={:?} draft_text={:?}",
        vm.modal_state,
        vm.draft_cards[0].description.lines()
    )
    .expect("write log");

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Typing a literal question mark in the draft textarea should not open shortcut help (log: {log_hint})"
    );
    assert_eq!(
        vm.draft_cards[0].description.lines().join("\n"),
        "?",
        "Typing a literal question mark in the draft textarea should insert '?' into the draft (log: {log_hint})"
    );
}
