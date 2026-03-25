// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

mod common;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::view_model::agents_selector_model::Msg;
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::task_execution::{
    TaskCardType, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{DashboardFocusState, ModalState};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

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

fn press_key(vm: &mut ah_tui::view_model::ViewModel, code: KeyCode) {
    let key = KeyEvent::new(code, KeyModifiers::empty());
    vm.handle_key_event(key);
}

fn type_query(vm: &mut ah_tui::view_model::ViewModel, query: &str) {
    for ch in query.chars() {
        press_key(vm, KeyCode::Char(ch));
    }
}

#[test]
fn reset_drafts_for_automation_prunes_extra_cards_and_clears_primary_text() {
    let (mut log, log_path) =
        common::create_test_log("reset_drafts_for_automation_prunes_extra_cards");

    let mut vm = common::build_view_model_with_repos();
    let first_id = vm.draft_cards[0].id.clone();
    vm.update_draft_text("primary draft text", &first_id);
    assert!(
        vm.handle_ctrl_n(),
        "{}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        vm.handle_ctrl_n(),
        "{}",
        common::format_log_hint(&log_path, &mut log)
    );

    writeln!(log, "draft_count_before={}", vm.draft_cards.len()).expect("write log");
    vm.open_modal(ModalState::RepositorySearch);
    writeln!(log, "modal_before={:?}", vm.modal_state).expect("write log");

    vm.update(Msg::ResetDrafts {
        keep: 1,
        clear_text: true,
    })
    .expect("reset drafts");

    writeln!(log, "draft_count_after={}", vm.draft_cards.len()).expect("write log");
    writeln!(log, "modal_after={:?}", vm.modal_state).expect("write log");
    writeln!(
        log,
        "focus_after={:?} card_focus={:?}",
        vm.focus_element, vm.draft_cards[0].focus_element
    )
    .expect("write log");

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_eq!(
        vm.draft_cards.len(),
        1,
        "expected reset to keep a single draft card (log: {log_hint})"
    );
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "expected reset to close any visible modal (log: {log_hint})"
    );
    assert_eq!(
        vm.draft_cards[0].description.lines().join("\n"),
        "",
        "expected kept draft text to be cleared (log: {log_hint})"
    );
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::DraftTask(0),
        "expected focus to return to the primary draft (log: {log_hint})"
    );
    assert_eq!(
        vm.draft_cards[0].focus_element,
        CardFocusElement::TaskDescription,
        "expected textarea focus after reset (log: {log_hint})"
    );
    assert!(
        vm.status_bar
            .status_message
            .as_deref()
            .unwrap_or_default()
            .contains("Reset drafts"),
        "expected reset status message (log: {log_hint})"
    );
}

#[test]
fn reset_drafts_for_automation_clears_arena_and_selected_agents() {
    let (mut log, log_path) =
        common::create_test_log("reset_drafts_for_automation_clears_arena_and_selected_agents");

    let mut vm = common::build_view_model_with_repos();
    vm.draft_cards[0].arena_mode_enabled = true;
    vm.draft_cards[0].arena_opponent = vm.draft_cards[0].selected_agents.first().cloned();
    vm.draft_cards[0].advanced_options = Some(Default::default());
    vm.draft_cards[0].selected_agents = vec![
        ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5.2-codex".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("GPT-5.2 Codex (xhigh thinking)".to_string()),
            acp_stdio_launch_command: None,
        },
        ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "claude-opus-4.6".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Claude Opus 4.6".to_string()),
            acp_stdio_launch_command: None,
        },
    ];
    vm.set_dashboard_mouse_handoff_suspended(true);

    vm.update(Msg::ResetDrafts {
        keep: 1,
        clear_text: true,
    })
    .expect("reset drafts");

    writeln!(
        log,
        "arena={} selected_agents={} advanced_options={} suspended={}",
        vm.draft_cards[0].arena_mode_enabled,
        vm.draft_cards[0].selected_agents.len(),
        vm.draft_cards[0].advanced_options.is_some(),
        vm.is_dashboard_mouse_handoff_suspended()
    )
    .expect("write log");

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(
        !vm.draft_cards[0].arena_mode_enabled,
        "expected arena mode to be cleared (log: {log_hint})"
    );
    assert!(
        vm.draft_cards[0].arena_opponent.is_none(),
        "expected arena opponent to be cleared (log: {log_hint})"
    );
    assert!(
        vm.draft_cards[0].selected_agents.is_empty(),
        "expected selected agents to be cleared (log: {log_hint})"
    );
    assert!(
        vm.draft_cards[0].advanced_options.is_some(),
        "expected automation reset to restore explicit advanced options (log: {log_hint})"
    );
    assert!(
        !vm.is_dashboard_mouse_handoff_suspended(),
        "expected mouse handoff suspension to be cleared (log: {log_hint})"
    );
}

#[test]
fn reset_drafts_for_automation_restores_interactive_launch_defaults() {
    let (mut log, log_path) =
        common::create_test_log("reset_drafts_for_automation_restores_interactive_launch_defaults");

    let mut vm = common::build_view_model_with_repos();
    vm.settings.agent_arena_non_interactive = Some(true);
    vm.settings.agent_working_copy_mode = Some("worktree".to_string());
    vm.settings.agent_fs_snapshots_provider = Some("git".to_string());
    vm.draft_cards[0].advanced_options = None;

    vm.update(Msg::ResetDrafts {
        keep: 1,
        clear_text: true,
    })
    .expect("reset drafts");

    let options = vm.draft_cards[0]
        .advanced_options
        .clone()
        .expect("automation reset should materialize launch defaults");

    writeln!(
        log,
        "sandbox={} working_copy={} fs_snapshots={} arena_non_interactive={}",
        options.sandbox_profile,
        options.working_copy_mode,
        options.fs_snapshots,
        options.arena_non_interactive
    )
    .expect("write log");

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_eq!(
        options.sandbox_profile, "local",
        "expected automation reset to restore local sandbox baseline (log: {log_hint})"
    );
    assert_eq!(
        options.working_copy_mode, "auto",
        "expected automation reset to restore auto working-copy baseline (log: {log_hint})"
    );
    assert_eq!(
        options.fs_snapshots, "auto",
        "expected automation reset to restore auto snapshot baseline (log: {log_hint})"
    );
    assert!(
        !options.arena_non_interactive,
        "expected automation reset to restore interactive arena baseline (log: {log_hint})"
    );
}

#[test]
fn reset_drafts_for_automation_clears_task_search_filter() {
    let (mut log, log_path) =
        common::create_test_log("reset_drafts_for_automation_clears_task_search_filter");

    let mut vm = common::build_view_model();
    vm.task_cards = vec![
        make_task_card(
            0,
            "Alpha build",
            "agent-harbor",
            "GPT-5.2",
            TaskState::Running,
        ),
        make_task_card(
            1,
            "Beta release",
            "infra",
            "Claude Opus 4.6",
            TaskState::Paused,
        ),
    ];
    vm.focus_element = DashboardFocusState::ExistingTask(0);
    press_key(&mut vm, KeyCode::Char('/'));
    type_query(&mut vm, "alpha");

    writeln!(
        log,
        "before query={} visible={:?}",
        vm.task_search_query,
        vm.filtered_task_indices()
    )
    .expect("write log");

    vm.update(Msg::ResetDrafts {
        keep: 1,
        clear_text: true,
    })
    .expect("reset drafts");

    writeln!(
        log,
        "after query={} visible={:?}",
        vm.task_search_query,
        vm.filtered_task_indices()
    )
    .expect("write log");

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(
        vm.task_search_query.is_empty(),
        "expected automation reset to clear the persistent task-search query (log: {log_hint})"
    );
    assert_eq!(
        vm.filtered_task_indices().len(),
        vm.task_cards.len(),
        "expected automation reset to expose all task cards after clearing the search filter (log: {log_hint})"
    );
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::DraftTask(0),
        "expected focus to return to the primary draft after clearing the task search filter (log: {log_hint})"
    );
}
