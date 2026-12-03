// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for stopping tasks from the dashboard UI.

mod common;

use ah_core::agent_catalog::{MockAgentsEnumerator, RemoteAgentCatalog};
use ah_core::{
    BranchesEnumerator, DefaultWorkspaceTermsEnumerator, RepositoriesEnumerator, SessionEvent,
    TaskLaunchParams, TaskLaunchResult, TaskManager, TaskStopResult, WorkspaceFilesEnumerator,
    WorkspaceTermsEnumerator,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_rest_mock_client::MockRestClient;
use ah_tui::settings::Settings;
use ah_tui::tui_config::TuiConfig;
use ah_tui::view_model::agents_selector_model::MouseAction;
use ah_tui::view_model::task_execution::{
    ArenaOutcome, ArenaTaskViewModel, TaskCardType, TaskExecutionFocusState,
    TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{ModalState, Msg, ViewModel};
use ah_workflows::WorkspaceWorkflowsEnumerator;
use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, mpsc};
use tokio::time::{Duration, timeout};

#[derive(Debug)]
struct StopTrackingTaskManager {
    stop_tx: mpsc::UnboundedSender<String>,
    clear_tx: mpsc::UnboundedSender<String>,
    events_tx: broadcast::Sender<SessionEvent>,
}

impl StopTrackingTaskManager {
    fn new(
        stop_tx: mpsc::UnboundedSender<String>,
        clear_tx: mpsc::UnboundedSender<String>,
    ) -> Self {
        let (events_tx, _rx) = broadcast::channel(1);
        Self {
            stop_tx,
            clear_tx,
            events_tx,
        }
    }
}

#[async_trait::async_trait]
impl TaskManager for StopTrackingTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {
        // Not needed for stop-button behavior tests.
    }

    async fn launch_task(&self, _params: TaskLaunchParams) -> TaskLaunchResult {
        TaskLaunchResult::Failure {
            error: "launch not supported in stop test".to_string(),
        }
    }

    fn task_events_receiver(&self, _task_id: &str) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn get_initial_tasks(&self) -> (Vec<ah_domain_types::TaskInfo>, Vec<TaskExecution>) {
        (Vec::new(), Vec::new())
    }

    async fn save_draft_task(
        &self,
        _draft_id: &str,
        _description: &str,
        _repository: &str,
        _branch: &str,
        _models: &[AgentChoice],
    ) -> ah_core::task_manager::SaveDraftResult {
        ah_core::task_manager::SaveDraftResult::Success
    }

    async fn stop_task(&self, task_id: &str) -> TaskStopResult {
        if let Err(err) = self.stop_tx.send(task_id.to_string()) {
            return TaskStopResult::Failure {
                error: format!("stop channel failed: {}", err),
            };
        }
        TaskStopResult::Success
    }

    async fn clear_task(&self, task_id: &str) -> TaskStopResult {
        if let Err(err) = self.clear_tx.send(task_id.to_string()) {
            return TaskStopResult::Failure {
                error: format!("clear channel failed: {}", err),
            };
        }
        TaskStopResult::Success
    }

    fn description(&self) -> &str {
        "stop-tracking-task-manager"
    }
}

fn build_view_model_with_task_manager(task_manager: Arc<dyn TaskManager>) -> ViewModel {
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(common::TestWorkspaceFilesEnumerator::new(vec![
            "src/main.rs".to_string(),
            "Cargo.toml".to_string(),
        ]));
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(common::TestWorkspaceWorkflowsEnumerator::new(vec![
            "test-workflow".to_string(),
            "another-workflow".to_string(),
        ]));
    let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
        DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let mock_client = MockRestClient::new();
    let repositories_enumerator: Arc<dyn RepositoriesEnumerator> = Arc::new(
        ah_core::RemoteRepositoriesEnumerator::new(mock_client.clone(), "http://test".to_string()),
    );
    let branches_enumerator: Arc<dyn BranchesEnumerator> = Arc::new(
        ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
    );
    let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> = Arc::new(
        MockAgentsEnumerator::new(RemoteAgentCatalog::default_catalog()),
    );
    let settings = Settings::from_config().unwrap_or_else(|_| Settings::default());
    let (ui_tx, _ui_rx) = crossbeam_channel::unbounded();

    let mut vm = ViewModel::new_with_background_loading_and_current_repo(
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
    );

    let catalog = RemoteAgentCatalog::default_catalog();
    vm.available_models =
        catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

    vm
}

fn make_task_card(task_id: &str, state: TaskState) -> TaskExecutionViewModel {
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("GPT-5".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };
    let task = TaskExecution {
        id: task_id.to_string(),
        repository: "repo".to_string(),
        branch: "main".to_string(),
        agents: vec![agent.clone()],
        state,
        timestamp: "2025-01-01T00:00:00Z".to_string(),
        activity: Vec::new(),
        delivery_status: Vec::new(),
        working_dir: None,
        handle: None,
    };

    TaskExecutionViewModel {
        id: task_id.to_string(),
        task: task.clone(),
        title: task_id.to_string(),
        metadata: TaskMetadataViewModel {
            repository: task.repository.clone(),
            branch: task.branch.clone(),
            models: task.agents.clone(),
            state: task.state,
            timestamp: task.timestamp.clone(),
            delivery_indicators: String::new(),
        },
        info: Default::default(),
        height: 1,
        card_type: match state {
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged => {
                TaskCardType::Completed {
                    delivery_indicators: String::new(),
                }
            }
            _ => TaskCardType::Active {
                activity_entries: Vec::new(),
                pause_delete_buttons: "Pause | Delete".to_string(),
            },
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

fn make_arena_task_card(task_id: &str, state: TaskState) -> TaskExecutionViewModel {
    let left = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "opus".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("Claude Opus".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };
    let right = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.1".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("GPT-5.1".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let task = TaskExecution {
        id: task_id.to_string(),
        repository: "repo".to_string(),
        branch: "main".to_string(),
        agents: vec![left, right],
        state,
        timestamp: "2025-01-01T00:00:00Z".to_string(),
        activity: Vec::new(),
        delivery_status: Vec::new(),
        working_dir: None,
        handle: None,
    };

    TaskExecutionViewModel {
        id: task_id.to_string(),
        task: task.clone(),
        title: task_id.to_string(),
        metadata: TaskMetadataViewModel {
            repository: task.repository.clone(),
            branch: task.branch.clone(),
            models: task.agents.clone(),
            state: task.state,
            timestamp: task.timestamp.clone(),
            delivery_indicators: String::new(),
        },
        info: Default::default(),
        height: 1,
        card_type: TaskCardType::Active {
            activity_entries: Vec::new(),
            pause_delete_buttons: "Pause | Delete".to_string(),
        },
        recent_output: std::collections::VecDeque::new(),
        arena_originated: false,
        battle_complete: false,
        arena: ArenaTaskViewModel::maybe_from_agents(&task.agents, task.state),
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

#[tokio::test]
async fn stop_button_invokes_task_manager_stop() {
    let (mut log, log_path) = common::create_test_log("stop_button_invokes_task_manager_stop");
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);
    let task_id = "task-stop-1";
    vm.task_cards.push(Arc::new(Mutex::new(make_task_card(
        task_id,
        TaskState::Running,
    ))));

    vm.perform_mouse_action(MouseAction::StopTask(0));

    let stopped = timeout(Duration::from_secs(1), stop_rx.recv())
        .await
        .expect("stop request timed out")
        .expect("stop channel closed");

    writeln!(log, "stop requested for task_id={}", stopped).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        stopped, task_id,
        "stop should target the selected task (log: {log_hint})"
    );
    assert!(
        timeout(Duration::from_millis(200), clear_rx.recv()).await.is_err(),
        "stop should not trigger clear (log: {log_hint})"
    );
}

#[tokio::test]
async fn stop_button_on_idle_task_invokes_clear_for_kill() {
    let (mut log, log_path) =
        common::create_test_log("stop_button_on_idle_task_invokes_clear_for_kill");
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);
    let task_id = "task-kill-from-idle-1";
    vm.task_cards.push(Arc::new(Mutex::new(make_task_card(
        task_id,
        TaskState::Paused,
    ))));

    vm.perform_mouse_action(MouseAction::StopTask(0));

    let cleared = timeout(Duration::from_secs(1), clear_rx.recv())
        .await
        .expect("clear request timed out")
        .expect("clear channel closed");
    writeln!(log, "clear requested for task_id={}", cleared).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        cleared, task_id,
        "idle task kill should target clear API for selected task (log: {log_hint})"
    );
    assert!(
        timeout(Duration::from_millis(200), stop_rx.recv()).await.is_err(),
        "idle task kill should not trigger stop-only interrupt API (log: {log_hint})"
    );
}

#[test]
fn task_kill_success_message_marks_task_completed() {
    let (mut log, log_path) =
        common::create_test_log("task_kill_success_message_marks_task_completed");
    let (stop_tx, _stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, _clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);
    let task_id = "task-kill-success-1";
    vm.task_cards.push(Arc::new(Mutex::new(make_task_card(
        task_id,
        TaskState::Paused,
    ))));

    vm.update(Msg::TaskKillSucceeded {
        task_id: task_id.to_string(),
    })
    .expect("task kill update");

    let card = vm.task_cards[0].lock().expect("task card lock");
    writeln!(
        log,
        "state={:?} card_type={:?} status={:?}",
        card.metadata.state, card.card_type, vm.status_bar.status_message
    )
    .expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        card.metadata.state,
        TaskState::Completed,
        "expected kill success to mark task completed (log: {log_hint})"
    );
    assert!(
        matches!(card.card_type, TaskCardType::Completed { .. }),
        "expected completed card type after kill success (log: {log_hint})"
    );
}

/// Picking a winner in interactive mode no longer kills the loser — both sides
/// persist. No clear or stop requests should be sent.
#[tokio::test]
async fn arena_keep_does_not_stop_loser_in_interactive_mode() {
    let (mut log, log_path) =
        common::create_test_log("arena_keep_does_not_stop_loser_in_interactive_mode");
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);
    let task_id = "task-arena-keep-1";
    vm.task_cards.push(Arc::new(Mutex::new(make_arena_task_card(
        task_id,
        TaskState::Running,
    ))));

    vm.update(Msg::TaskSessionsUpdated {
        task_id: task_id.to_string(),
        session_ids: vec!["session-left".to_string(), "session-right".to_string()],
    })
    .expect("session mapping update ok");

    vm.perform_mouse_action(MouseAction::ArenaKeepLeft(0));

    // No clear or stop request should be sent — both sides persist.
    assert!(
        timeout(Duration::from_millis(300), clear_rx.recv()).await.is_err(),
        "no clear request should be sent when keeping a winner"
    );
    assert!(
        timeout(Duration::from_millis(200), stop_rx.recv()).await.is_err(),
        "no stop request should be sent when keeping a winner"
    );

    let card = vm.task_cards[0].lock().expect("task card lock");
    let arena = card.arena.as_ref().expect("arena state");

    writeln!(
        log,
        "left.outcome={:?}, right.outcome={:?}",
        arena.left.outcome, arena.right.outcome
    )
    .expect("write log");
    let _log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(arena.left.outcome, ArenaOutcome::Winner);
    assert_eq!(arena.right.outcome, ArenaOutcome::Loser);
}

/// In non-interactive arena mode, picking a winner should NOT kill the loser
/// or send any clear/stop requests. Both sides persist.
#[tokio::test]
async fn arena_keep_does_not_stop_loser_in_non_interactive_mode() {
    let (mut log, log_path) =
        common::create_test_log("arena_keep_does_not_stop_loser_in_non_interactive_mode");
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);

    // Enable non-interactive arena mode.
    vm.settings.agent_arena_non_interactive = Some(true);

    let task_id = "task-arena-ni-1";
    vm.task_cards.push(Arc::new(Mutex::new(make_arena_task_card(
        task_id,
        TaskState::Running,
    ))));

    vm.update(Msg::TaskSessionsUpdated {
        task_id: task_id.to_string(),
        session_ids: vec!["session-left".to_string(), "session-right".to_string()],
    })
    .expect("session mapping update ok");

    vm.perform_mouse_action(MouseAction::ArenaKeepLeft(0));

    // In non-interactive mode, no clear or stop request should be sent.
    assert!(
        timeout(Duration::from_millis(300), clear_rx.recv()).await.is_err(),
        "no clear request should be sent in non-interactive mode"
    );
    assert!(
        timeout(Duration::from_millis(200), stop_rx.recv()).await.is_err(),
        "no stop request should be sent in non-interactive mode"
    );

    let card = vm.task_cards[0].lock().expect("task card lock");
    let arena = card.arena.as_ref().expect("arena must still exist");

    writeln!(
        log,
        "left.outcome={:?}, right.outcome={:?}",
        arena.left.outcome, arena.right.outcome
    )
    .expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.outcome,
        ArenaOutcome::Winner,
        "left should be winner (log: {log_hint})"
    );
    assert_eq!(
        arena.right.outcome,
        ArenaOutcome::Loser,
        "right should be loser (log: {log_hint})"
    );
}

#[tokio::test]
async fn stop_button_targets_session_ids_from_mapping() {
    let (mut log, log_path) =
        common::create_test_log("stop_button_targets_session_ids_from_mapping");
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);
    let task_id = "task-stop-2";
    vm.task_cards.push(Arc::new(Mutex::new(make_task_card(
        task_id,
        TaskState::Running,
    ))));

    vm.update(Msg::TaskSessionsUpdated {
        task_id: task_id.to_string(),
        session_ids: vec!["session-a".to_string(), "session-b".to_string()],
    })
    .expect("session mapping update ok");

    vm.perform_mouse_action(MouseAction::StopTask(0));

    let mut stopped = Vec::new();
    for _ in 0..2 {
        let id = timeout(Duration::from_secs(1), stop_rx.recv())
            .await
            .expect("stop request timed out")
            .expect("stop channel closed");
        stopped.push(id);
    }
    stopped.sort();

    writeln!(log, "stop requested for sessions={:?}", stopped).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        stopped,
        vec!["session-a".to_string(), "session-b".to_string()],
        "stop should target mapped session IDs (log: {log_hint})"
    );
    assert!(
        timeout(Duration::from_millis(200), clear_rx.recv()).await.is_err(),
        "stop should not trigger clear requests (log: {log_hint})"
    );
}

#[tokio::test]
async fn delete_button_removes_completed_task() {
    let (mut log, log_path) = common::create_test_log("delete_button_removes_completed_task");
    let (stop_tx, _stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);
    let task_id = "task-delete-1";
    vm.task_cards.push(Arc::new(Mutex::new(make_task_card(
        task_id,
        TaskState::Completed,
    ))));

    vm.perform_mouse_action(MouseAction::DeleteTask(0));

    writeln!(log, "remaining_task_cards={}", vm.task_cards.len()).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        vm.task_cards.is_empty(),
        "delete should remove the completed task (log: {log_hint})"
    );
    let cleared = timeout(Duration::from_secs(1), clear_rx.recv())
        .await
        .expect("clear request timed out")
        .expect("clear channel closed");
    assert_eq!(
        cleared, task_id,
        "delete should request clear for completed task (log: {log_hint})"
    );
}

#[tokio::test]
async fn delete_button_removes_terminal_task_states() {
    let (mut log, log_path) = common::create_test_log("delete_button_removes_terminal_task_states");
    let (stop_tx, _stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let terminal_states = [
        TaskState::Stopped,
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Cancelled,
        TaskState::Merged,
    ];

    for (idx, state) in terminal_states.into_iter().enumerate() {
        let mut vm = build_view_model_with_task_manager(Arc::clone(&task_manager));
        let task_id = format!("task-delete-terminal-{}", idx);
        vm.task_cards.push(Arc::new(Mutex::new(make_task_card(&task_id, state))));

        vm.perform_mouse_action(MouseAction::DeleteTask(0));

        writeln!(
            log,
            "state={:?} remaining_task_cards={}",
            state,
            vm.task_cards.len()
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert!(
            vm.task_cards.is_empty(),
            "delete should remove terminal state {:?} (log: {log_hint})",
            state
        );

        let cleared = timeout(Duration::from_secs(1), clear_rx.recv())
            .await
            .expect("clear request timed out")
            .expect("clear channel closed");
        assert_eq!(
            cleared, task_id,
            "delete should request clear for terminal state {:?} (log: {log_hint})",
            state
        );
    }
}

#[tokio::test]
async fn clear_button_targets_session_ids_from_mapping() {
    let (mut log, log_path) =
        common::create_test_log("clear_button_targets_session_ids_from_mapping");
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);
    let task_id = "task-clear-1";
    vm.task_cards.push(Arc::new(Mutex::new(make_task_card(
        task_id,
        TaskState::Running,
    ))));
    vm.update(Msg::TaskSessionsUpdated {
        task_id: task_id.to_string(),
        session_ids: vec!["session-a".to_string(), "session-b".to_string()],
    })
    .expect("session mapping update ok");

    vm.perform_mouse_action(MouseAction::DeleteTask(0));

    let mut cleared = Vec::new();
    for _ in 0..2 {
        let id = timeout(Duration::from_secs(1), clear_rx.recv())
            .await
            .expect("clear request timed out")
            .expect("clear channel closed");
        cleared.push(id);
    }
    cleared.sort();

    writeln!(log, "clear requested for sessions={:?}", cleared).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        cleared,
        vec!["session-a".to_string(), "session-b".to_string()],
        "clear should target mapped session IDs (log: {log_hint})"
    );
    assert!(
        timeout(Duration::from_millis(200), stop_rx.recv()).await.is_err(),
        "clear should not invoke stop requests (log: {log_hint})"
    );
    assert!(
        vm.task_cards.is_empty(),
        "clear should remove the task card (log: {log_hint})"
    );
}

#[tokio::test]
async fn stop_click_still_works_when_mouse_capture_is_suspended() {
    let (mut log, log_path) =
        common::create_test_log("stop_click_still_works_when_mouse_capture_is_suspended");
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);
    let task_id = "task-stop-suspended";
    vm.task_cards.push(Arc::new(Mutex::new(make_task_card(
        task_id,
        TaskState::Running,
    ))));
    vm.set_dashboard_mouse_handoff_suspended(true);

    vm.update(Msg::MouseClick {
        action: MouseAction::StopTask(0),
        column: 5,
        row: 2,
        bounds: ratatui::layout::Rect::new(0, 0, 12, 1),
    })
    .expect("mouse click update");

    let stopped = timeout(Duration::from_secs(1), stop_rx.recv())
        .await
        .expect("stop request timed out")
        .expect("stop channel closed");
    writeln!(log, "stop requested for task_id={}", stopped).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        stopped, task_id,
        "stop click should still dispatch while mouse capture is suspended (log: {log_hint})"
    );
    assert!(
        timeout(Duration::from_millis(200), clear_rx.recv()).await.is_err(),
        "stop click should not trigger clear (log: {log_hint})"
    );
}

#[tokio::test]
async fn clear_click_still_works_when_mouse_capture_is_suspended() {
    let (mut log, log_path) =
        common::create_test_log("clear_click_still_works_when_mouse_capture_is_suspended");
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);
    let task_id = "task-clear-suspended";
    vm.task_cards.push(Arc::new(Mutex::new(make_task_card(
        task_id,
        TaskState::Completed,
    ))));
    vm.set_dashboard_mouse_handoff_suspended(true);

    vm.update(Msg::MouseClick {
        action: MouseAction::DeleteTask(0),
        column: 5,
        row: 2,
        bounds: ratatui::layout::Rect::new(0, 0, 12, 1),
    })
    .expect("mouse click update");

    let cleared = timeout(Duration::from_secs(1), clear_rx.recv())
        .await
        .expect("clear request timed out")
        .expect("clear channel closed");
    writeln!(log, "clear requested for task_id={}", cleared).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        cleared, task_id,
        "clear click should still dispatch while mouse capture is suspended (log: {log_hint})"
    );
    assert!(
        timeout(Duration::from_millis(200), stop_rx.recv()).await.is_err(),
        "clear click should not trigger stop (log: {log_hint})"
    );
}

#[tokio::test]
async fn suspended_mouse_blocks_draft_double_click_but_allows_stop_click() {
    let (mut log, log_path) =
        common::create_test_log("suspended_mouse_blocks_draft_double_click_but_allows_stop_click");
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);
    let task_id = "task-stop-suspended-double-click";
    vm.task_cards.push(Arc::new(Mutex::new(make_task_card(
        task_id,
        TaskState::Running,
    ))));
    vm.selected_card = 1;
    vm.focus_element = ah_tui::view_model::DashboardFocusState::ExistingTask(0);
    vm.set_dashboard_mouse_handoff_suspended(true);

    // Simulate a double-click on the draft textarea hit-zone that should be blocked while
    // dashboard mouse capture is suspended.
    for _ in 0..2 {
        vm.update(Msg::MouseClick {
            action: MouseAction::FocusDraftTextarea(0),
            column: 8,
            row: 3,
            bounds: ratatui::layout::Rect::new(0, 0, 20, 3),
        })
        .expect("mouse click update");
    }

    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "draft double-click should not open modals while capture is suspended"
    );

    vm.update(Msg::MouseClick {
        action: MouseAction::StopTask(0),
        column: 5,
        row: 2,
        bounds: ratatui::layout::Rect::new(0, 0, 12, 1),
    })
    .expect("mouse click update");

    let stopped = timeout(Duration::from_secs(1), stop_rx.recv())
        .await
        .expect("stop request timed out")
        .expect("stop channel closed");
    writeln!(log, "stop requested for task_id={}", stopped).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        stopped, task_id,
        "stop click should still dispatch after blocked draft double-click (log: {log_hint})"
    );
    assert!(
        timeout(Duration::from_millis(200), clear_rx.recv()).await.is_err(),
        "stop flow should not trigger clear (log: {log_hint})"
    );
}

/// DS-051: In the current design, keeping an arena winner does NOT stop or
/// kill the losing session.  Both sessions persist and the loser is simply
/// marked with `ArenaOutcome::Loser`.  No stop or clear request should be
/// dispatched to the task manager.
///
/// This test verifies the correct behavior from the dashboard/ViewModel side:
/// ArenaKeepLeft marks outcomes correctly without issuing task-manager calls.
#[tokio::test]
async fn arena_keep_marks_loser_without_stop_or_clear() {
    let (mut log, log_path) =
        common::create_test_log("arena_keep_marks_loser_without_stop_or_clear");
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let (clear_tx, mut clear_rx) = mpsc::unbounded_channel();
    let task_manager: Arc<dyn TaskManager> =
        Arc::new(StopTrackingTaskManager::new(stop_tx, clear_tx));

    let mut vm = build_view_model_with_task_manager(task_manager);
    let task_id = "task-arena-ds051";
    vm.task_cards.push(Arc::new(Mutex::new(make_arena_task_card(
        task_id,
        TaskState::Running,
    ))));

    // Map sessions to the arena card.
    vm.update(Msg::TaskSessionsUpdated {
        task_id: task_id.to_string(),
        session_ids: vec!["session-left".to_string(), "session-right".to_string()],
    })
    .expect("session mapping update ok");

    // Keep left → right is the loser.
    vm.perform_mouse_action(MouseAction::ArenaKeepLeft(0));

    // No stop or clear request should be sent — both sessions persist.
    assert!(
        timeout(Duration::from_millis(300), stop_rx.recv()).await.is_err(),
        "arena keep should not dispatch stop for any session"
    );
    assert!(
        timeout(Duration::from_millis(200), clear_rx.recv()).await.is_err(),
        "arena keep should not dispatch clear for any session"
    );

    let card = vm.task_cards[0].lock().expect("task card lock");
    let arena = card.arena.as_ref().expect("arena must persist after keep");

    writeln!(
        log,
        "left.outcome={:?}, right.outcome={:?}, left.session={:?}, right.session={:?}",
        arena.left.outcome, arena.right.outcome, arena.left.session_id, arena.right.session_id,
    )
    .expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.outcome,
        ArenaOutcome::Winner,
        "left should be winner (log: {log_hint})"
    );
    assert_eq!(
        arena.right.outcome,
        ArenaOutcome::Loser,
        "right should be loser — not stopped, just marked (log: {log_hint})"
    );
    // Both sessions must still be assigned.
    assert!(
        arena.left.session_id.is_some(),
        "winner session_id must remain (log: {log_hint})"
    );
    assert!(
        arena.right.session_id.is_some(),
        "loser session_id must remain (log: {log_hint})"
    );
}
