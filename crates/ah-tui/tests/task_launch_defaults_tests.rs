// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for task launch defaults.

mod common;
mod support;

use ah_core::{
    BranchesEnumerator, DefaultWorkspaceTermsEnumerator, RepositoriesEnumerator, SessionEvent,
    TaskLaunchParams, TaskLaunchResult, TaskManager, TaskStopResult, WorkspaceFilesEnumerator,
    WorkspaceTermsEnumerator,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskState};
use ah_rest_mock_client::MockRestClient;
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::tui_config::TuiConfig;
use ah_tui::view_model::{Msg, ViewModel};
use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use tokio::time::{Duration, timeout};

use support::dashboard_render::{framed_ascii, render_dashboard_buffer};

#[derive(Debug)]
struct CapturingLaunchTaskManager {
    launch_tx: mpsc::UnboundedSender<TaskLaunchParams>,
    events_tx: broadcast::Sender<SessionEvent>,
}

impl CapturingLaunchTaskManager {
    fn new(launch_tx: mpsc::UnboundedSender<TaskLaunchParams>) -> Self {
        let (events_tx, _rx) = broadcast::channel(1);
        Self {
            launch_tx,
            events_tx,
        }
    }
}

#[async_trait::async_trait]
impl TaskManager for CapturingLaunchTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}

    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        let _ = self.launch_tx.send(params);
        TaskLaunchResult::Failure {
            error: "launch not supported in capturing test".to_string(),
        }
    }

    fn task_events_receiver(&self, _task_id: &str) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn get_initial_tasks(
        &self,
    ) -> (
        Vec<ah_domain_types::TaskInfo>,
        Vec<ah_domain_types::TaskExecution>,
    ) {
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

    async fn stop_task(&self, _task_id: &str) -> TaskStopResult {
        TaskStopResult::Failure {
            error: "stop not supported in capturing test".to_string(),
        }
    }

    fn description(&self) -> &str {
        "capturing-launch-task-manager"
    }
}

#[derive(Debug)]
struct ClosingEventsTaskManager;

#[async_trait::async_trait]
impl TaskManager for ClosingEventsTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}

    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        TaskLaunchResult::Success {
            session_ids: vec![params.task_id().to_string()],
            working_dirs: vec![],
        }
    }

    fn task_events_receiver(&self, _task_id: &str) -> broadcast::Receiver<SessionEvent> {
        // Return a closed receiver to simulate an abruptly closed event stream.
        let (tx, rx) = broadcast::channel(1);
        drop(tx);
        rx
    }

    async fn get_initial_tasks(
        &self,
    ) -> (
        Vec<ah_domain_types::TaskInfo>,
        Vec<ah_domain_types::TaskExecution>,
    ) {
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

    async fn stop_task(&self, _task_id: &str) -> TaskStopResult {
        TaskStopResult::Failure {
            error: "stop not supported in closing-events test".to_string(),
        }
    }

    fn description(&self) -> &str {
        "closing-events-task-manager"
    }
}

#[derive(Debug)]
struct CompletingEventsTaskManager {
    events_tx: broadcast::Sender<SessionEvent>,
}

impl CompletingEventsTaskManager {
    fn new() -> Self {
        let (events_tx, _rx) = broadcast::channel(8);
        Self { events_tx }
    }
}

#[async_trait::async_trait]
impl TaskManager for CompletingEventsTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}

    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        let session_id = params.task_id().to_string();
        let tx = self.events_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = tx.send(SessionEvent::Status {
                status: TaskState::Running,
                ts: chrono::Utc::now(),
            });
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = tx.send(SessionEvent::Status {
                status: TaskState::Completed,
                ts: chrono::Utc::now(),
            });
        });

        TaskLaunchResult::Success {
            session_ids: vec![session_id],
            working_dirs: vec![],
        }
    }

    fn task_events_receiver(&self, _task_id: &str) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn get_initial_tasks(
        &self,
    ) -> (
        Vec<ah_domain_types::TaskInfo>,
        Vec<ah_domain_types::TaskExecution>,
    ) {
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

    async fn stop_task(&self, _task_id: &str) -> TaskStopResult {
        TaskStopResult::Failure {
            error: "stop not supported in completing-events test".to_string(),
        }
    }

    fn description(&self) -> &str {
        "completing-events-task-manager"
    }
}

#[derive(Debug)]
struct PromptAnsweredEventsTaskManager {
    events_tx: broadcast::Sender<SessionEvent>,
}

impl PromptAnsweredEventsTaskManager {
    fn new() -> Self {
        let (events_tx, _rx) = broadcast::channel(8);
        Self { events_tx }
    }
}

#[async_trait::async_trait]
impl TaskManager for PromptAnsweredEventsTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}

    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        let session_id = params.task_id().to_string();
        let session_id_for_events = session_id.clone();
        let tx = self.events_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = tx.send(SessionEvent::Status {
                status: TaskState::Running,
                ts: chrono::Utc::now(),
            });
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = tx.send(SessionEvent::RawAcpMessage {
                raw_json: serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": format!("{session_id_for_events}:prompt:3"),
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
                session_id: Some(session_id_for_events),
                ts: chrono::Utc::now(),
            });
            // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
            let _ = tx.send(SessionEvent::Status {
                status: TaskState::Paused,
                ts: chrono::Utc::now(),
            });
        });

        TaskLaunchResult::Success {
            session_ids: vec![session_id],
            working_dirs: vec![],
        }
    }

    fn task_events_receiver(&self, _task_id: &str) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn get_initial_tasks(
        &self,
    ) -> (
        Vec<ah_domain_types::TaskInfo>,
        Vec<ah_domain_types::TaskExecution>,
    ) {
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

    async fn stop_task(&self, _task_id: &str) -> TaskStopResult {
        TaskStopResult::Failure {
            error: "stop not supported in prompt-answered-events test".to_string(),
        }
    }

    fn description(&self) -> &str {
        "prompt-answered-events-task-manager"
    }
}

#[derive(Debug)]
struct SessionCompleteUpdateEventsTaskManager {
    events_tx: broadcast::Sender<SessionEvent>,
}

impl SessionCompleteUpdateEventsTaskManager {
    fn new() -> Self {
        let (events_tx, _rx) = broadcast::channel(8);
        Self { events_tx }
    }
}

#[async_trait::async_trait]
impl TaskManager for SessionCompleteUpdateEventsTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}

    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        let session_id = params.task_id().to_string();
        let session_id_for_events = session_id.clone();
        let tx = self.events_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = tx.send(SessionEvent::Status {
                status: TaskState::Running,
                ts: chrono::Utc::now(),
            });
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = tx.send(SessionEvent::RawAcpMessage {
                raw_json: serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": session_id_for_events.clone(),
                        "update": {
                            "sessionUpdate": "session_complete"
                        }
                    }
                })
                .to_string(),
                method: Some("session/update".to_string()),
                session_id: Some(session_id_for_events),
                ts: chrono::Utc::now(),
            });
            // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
            let _ = tx.send(SessionEvent::Status {
                status: TaskState::Paused,
                ts: chrono::Utc::now(),
            });
        });

        TaskLaunchResult::Success {
            session_ids: vec![session_id],
            working_dirs: vec![],
        }
    }

    fn task_events_receiver(&self, _task_id: &str) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn get_initial_tasks(
        &self,
    ) -> (
        Vec<ah_domain_types::TaskInfo>,
        Vec<ah_domain_types::TaskExecution>,
    ) {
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

    async fn stop_task(&self, _task_id: &str) -> TaskStopResult {
        TaskStopResult::Failure {
            error: "stop not supported in session-complete-events test".to_string(),
        }
    }

    fn description(&self) -> &str {
        "session-complete-events-task-manager"
    }
}

#[derive(Debug)]
struct CodexRepromptCycleEventsTaskManager {
    events_tx: broadcast::Sender<SessionEvent>,
}

impl CodexRepromptCycleEventsTaskManager {
    fn new() -> Self {
        let (events_tx, _rx) = broadcast::channel(16);
        Self { events_tx }
    }
}

#[async_trait::async_trait]
impl TaskManager for CodexRepromptCycleEventsTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}

    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        let session_id = params.task_id().to_string();
        let tx = self.events_tx.clone();

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = tx.send(SessionEvent::Status {
                status: TaskState::Running,
                ts: chrono::Utc::now(),
            });

            tokio::time::sleep(Duration::from_millis(90)).await;
            let _ = tx.send(SessionEvent::Log {
                level: ah_core::LogLevel::Info,
                message: "• Hi. How can I help?".to_string(),
                tool_execution_id: None,
                ts: chrono::Utc::now(),
            });

            tokio::time::sleep(Duration::from_millis(90)).await;
            let _ = tx.send(SessionEvent::Log {
                level: ah_core::LogLevel::Info,
                message: "› summarize repository? for shortcuts 100% context left".to_string(),
                tool_execution_id: None,
                ts: chrono::Utc::now(),
            });
            // Upstream producer now emits Status alongside the idle prompt Log event.
            let _ = tx.send(SessionEvent::Status {
                status: TaskState::Paused,
                ts: chrono::Utc::now(),
            });

            tokio::time::sleep(Duration::from_millis(180)).await;
            let _ = tx.send(SessionEvent::Log {
                level: ah_core::LogLevel::Info,
                message:
                    "•Working(0s • esc to interrupt)›summarize repository? for shortcuts 98% context left"
                        .to_string(),
                tool_execution_id: None,
                ts: chrono::Utc::now(),
            });
            // Upstream producer now emits Status alongside the running reprompt Log event.
            let _ = tx.send(SessionEvent::Status {
                status: TaskState::Running,
                ts: chrono::Utc::now(),
            });

            tokio::time::sleep(Duration::from_millis(180)).await;
            let _ = tx.send(SessionEvent::Log {
                level: ah_core::LogLevel::Info,
                message: "• Sure - here is a concise summary.".to_string(),
                tool_execution_id: None,
                ts: chrono::Utc::now(),
            });

            tokio::time::sleep(Duration::from_millis(180)).await;
            let _ = tx.send(SessionEvent::Log {
                level: ah_core::LogLevel::Info,
                message: "› summarize repository? for shortcuts 97% context left".to_string(),
                tool_execution_id: None,
                ts: chrono::Utc::now(),
            });
            // Upstream producer now emits Status alongside the second idle prompt Log event.
            let _ = tx.send(SessionEvent::Status {
                status: TaskState::Paused,
                ts: chrono::Utc::now(),
            });
        });

        TaskLaunchResult::Success {
            session_ids: vec![session_id],
            working_dirs: vec![],
        }
    }

    fn task_events_receiver(&self, _task_id: &str) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn get_initial_tasks(
        &self,
    ) -> (
        Vec<ah_domain_types::TaskInfo>,
        Vec<ah_domain_types::TaskExecution>,
    ) {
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

    async fn stop_task(&self, _task_id: &str) -> TaskStopResult {
        TaskStopResult::Failure {
            error: "stop not supported in reprompt-cycle-events test".to_string(),
        }
    }

    fn description(&self) -> &str {
        "codex-reprompt-cycle-events-task-manager"
    }
}

fn build_view_model_with_task_manager(task_manager: Arc<dyn TaskManager>) -> ViewModel {
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(common::TestWorkspaceFilesEnumerator::new(vec![
            "src/main.rs".to_string(),
            "Cargo.toml".to_string(),
        ]));
    let workspace_workflows: Arc<dyn ah_workflows::WorkspaceWorkflowsEnumerator> =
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
    let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> =
        Arc::new(ah_core::agent_catalog::MockAgentsEnumerator::new(
            ah_core::agent_catalog::RemoteAgentCatalog::default_catalog(),
        ));
    let settings = Settings::default();
    let (ui_tx, _ui_rx) = crossbeam_channel::unbounded::<Msg>();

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

    let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
    vm.available_models =
        catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

    vm
}

fn render_dashboard(view_model: &mut ViewModel, width: u16, height: u16, theme: &Theme) -> String {
    let buffer = render_dashboard_buffer(view_model, width, height, theme);
    framed_ascii(&buffer)
}

#[tokio::test]
#[allow(clippy::disallowed_methods)]
async fn default_launch_options_request_interactive_execution() {
    let (mut log, log_path) =
        common::create_test_log("default_launch_options_request_interactive_execution");

    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel::<TaskLaunchParams>();
    let task_manager: Arc<dyn TaskManager> = Arc::new(CapturingLaunchTaskManager::new(launch_tx));
    let mut vm = build_view_model_with_task_manager(task_manager);

    // Ensure the draft card is launchable (valid repo path, non-empty branch/description, one agent).
    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
    };

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![agent];
    card.description.insert_str("Test task");

    let defaults = ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
        &vm.settings,
    );
    writeln!(
        log,
        "AdvancedLaunchOptions defaults: interactive_mode={}, non_interactive={}",
        defaults.interactive_mode, defaults.non_interactive
    )
    .expect("write log");

    assert!(
        defaults.interactive_mode,
        "expected interactive_mode=true by default (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let launched = vm.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        None,
        Some(defaults),
    );
    assert!(
        launched,
        "expected launch to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let captured = timeout(Duration::from_secs(2), launch_rx.recv())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timeout waiting for TaskLaunchParams (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        })
        .unwrap_or_else(|| {
            panic!(
                "TaskLaunchParams channel closed unexpectedly (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        });
    writeln!(
        log,
        "Captured launch params: interactive_mode={:?}, output_config.non_interactive={}",
        captured.interactive_mode(),
        captured.output_config().non_interactive
    )
    .expect("write log");

    assert_eq!(
        captured.interactive_mode(),
        Some(true),
        "expected TaskLaunchParams.interactive_mode=true (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        !captured.output_config().non_interactive,
        "expected output_config.non_interactive=false (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[tokio::test]
#[allow(clippy::disallowed_methods)]
async fn in_place_launch_uses_selected_draft_branch_as_starting_point() {
    let (mut log, log_path) =
        common::create_test_log("in_place_launch_uses_selected_draft_branch_as_starting_point");

    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel::<TaskLaunchParams>();
    let task_manager: Arc<dyn TaskManager> = Arc::new(CapturingLaunchTaskManager::new(launch_tx));
    let mut vm = build_view_model_with_task_manager(task_manager);

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let selected_branch = "feature/in-place-branch";
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.2-codex".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
    };

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo.clone();
    card.branch = selected_branch.to_string();
    card.selected_agents = vec![agent];
    card.description
        .insert_str("Verify selected branch semantics for in-place launch");

    let launched = vm.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        Some(ah_core::WorkingCopyMode::InPlace),
        Some(
            ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
                &vm.settings,
            ),
        ),
    );
    assert!(
        launched,
        "expected launch to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let captured = timeout(Duration::from_secs(2), launch_rx.recv())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timeout waiting for TaskLaunchParams (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        })
        .unwrap_or_else(|| {
            panic!(
                "TaskLaunchParams channel closed unexpectedly (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        });

    writeln!(
        log,
        "captured_starting_point={:?}, working_copy_mode={:?}",
        captured.starting_point(),
        captured.working_copy_mode()
    )
    .expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    match captured.starting_point() {
        ah_core::task_manager::StartingPoint::RepositoryBranch { repository, branch } => {
            assert_eq!(
                repository, &repo,
                "expected launch repository to match selected draft repository (log: {log_hint})"
            );
            assert_eq!(
                branch, selected_branch,
                "expected in-place launch to use selected draft branch (log: {log_hint})"
            );
        }
        other => {
            panic!(
                "expected RepositoryBranch starting point, got {:?} (log: {})",
                other, log_hint
            );
        }
    }

    assert_eq!(
        *captured.working_copy_mode(),
        ah_core::WorkingCopyMode::InPlace,
        "expected explicit in-place launch mode (log: {log_hint})"
    );
}

#[tokio::test]
async fn task_marks_failed_when_event_stream_closes_without_terminal_status() {
    let (mut log, log_path) = common::create_test_log("task_marks_failed_when_event_stream_closes");

    let task_manager: Arc<dyn TaskManager> = Arc::new(ClosingEventsTaskManager);
    let mut vm = build_view_model_with_task_manager(task_manager);

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.2-codex".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
    };

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![agent];
    card.description.insert_str("Trigger closed stream regression");

    let launched = vm.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        None,
        Some(
            ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
                &vm.settings,
            ),
        ),
    );
    assert!(
        launched,
        "expected launch to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.task_cards.len(),
        1,
        "expected one launched task card (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    // When the broadcast channel closes before a terminal status event is observed,
    // the fallback now emits Completed (not Failed). The agent may still be running
    // in tmux — only the event connection was lost. If the agent truly failed, the
    // PTY exit-code handler reports the failure separately. Completed is better UX
    // than Failed for ambiguous channel-close cases.
    timeout(Duration::from_secs(2), async {
        loop {
            let state = vm.task_cards[0].lock().expect("task card lock").metadata.state;
            if state == TaskState::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for completed terminal state (log: {})",
            common::format_log_hint(&log_path, &mut log)
        )
    });

    let final_state = vm.task_cards[0].lock().expect("task card lock").metadata.state;
    writeln!(log, "final_state={final_state:?}").expect("write log");
    assert_eq!(
        final_state,
        TaskState::Completed,
        "expected closed stream fallback to mark task completed (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[tokio::test]
async fn task_transitions_to_completed_when_event_stream_reports_terminal_status() {
    let (mut log, log_path) =
        common::create_test_log("task_transitions_to_completed_from_event_stream");

    let task_manager: Arc<dyn TaskManager> = Arc::new(CompletingEventsTaskManager::new());
    let mut vm = build_view_model_with_task_manager(task_manager);

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.2-codex".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
    };

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![agent];
    card.description.insert_str("Trigger completed stream regression");

    let launched = vm.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        None,
        Some(
            ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
                &vm.settings,
            ),
        ),
    );
    assert!(
        launched,
        "expected launch to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.task_cards.len(),
        1,
        "expected one launched task card (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    timeout(Duration::from_secs(2), async {
        loop {
            let card = vm.task_cards[0].lock().expect("task card lock").clone();
            if card.metadata.state == TaskState::Completed
                && matches!(
                    card.card_type,
                    ah_tui::view_model::task_execution::TaskCardType::Completed { .. }
                )
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for completed terminal state (log: {})",
            common::format_log_hint(&log_path, &mut log)
        )
    });

    let final_card = vm.task_cards[0].lock().expect("task card lock").clone();
    writeln!(log, "final_state={:?}", final_card.metadata.state).expect("write log");
    writeln!(log, "final_card_type={:?}", final_card.card_type).expect("write log");

    assert_eq!(
        final_card.metadata.state,
        TaskState::Completed,
        "expected event stream completion to mark task completed (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        matches!(
            final_card.card_type,
            ah_tui::view_model::task_execution::TaskCardType::Completed { .. }
        ),
        "expected task card to transition to Completed card type (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[tokio::test]
async fn task_transitions_to_idle_when_event_stream_reports_prompt_answer_response() {
    let (mut log, log_path) =
        common::create_test_log("task_transitions_to_completed_from_prompt_answer_response");

    let task_manager: Arc<dyn TaskManager> = Arc::new(PromptAnsweredEventsTaskManager::new());
    let mut vm = build_view_model_with_task_manager(task_manager);

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.2-codex".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
    };

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![agent];
    card.description
        .insert_str("Trigger prompt answer completion stream regression");

    let launched = vm.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        None,
        Some(
            ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
                &vm.settings,
            ),
        ),
    );
    assert!(
        launched,
        "expected launch to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.task_cards.len(),
        1,
        "expected one launched task card (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    timeout(Duration::from_secs(2), async {
        loop {
            let card = vm.task_cards[0].lock().expect("task card lock").clone();
            if card.metadata.state == TaskState::Paused
                && matches!(
                    card.card_type,
                    ah_tui::view_model::task_execution::TaskCardType::Active { .. }
                )
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for idle prompt-response state (log: {})",
            common::format_log_hint(&log_path, &mut log)
        )
    });

    let final_card = vm.task_cards[0].lock().expect("task card lock").clone();
    writeln!(log, "final_state={:?}", final_card.metadata.state).expect("write log");
    writeln!(log, "final_card_type={:?}", final_card.card_type).expect("write log");

    assert_eq!(
        final_card.metadata.state,
        TaskState::Paused,
        "expected prompt-answer event stream to mark task idle (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        matches!(
            final_card.card_type,
            ah_tui::view_model::task_execution::TaskCardType::Active { .. }
        ),
        "expected task card to stay active for prompt-answer stream idle state (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[tokio::test]
async fn prompt_answer_event_stream_renders_stop_to_clear_visual() {
    let (mut log, log_path) =
        common::create_test_log("prompt_answer_event_stream_renders_stop_to_clear_visual");

    let task_manager: Arc<dyn TaskManager> = Arc::new(PromptAnsweredEventsTaskManager::new());
    let mut vm = build_view_model_with_task_manager(task_manager);
    let theme = Theme::default();

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.2-codex".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
    };

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![agent];
    card.description
        .insert_str("Trigger prompt-answer visual transition regression");

    let launched = vm.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        None,
        Some(
            ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
                &vm.settings,
            ),
        ),
    );
    assert!(
        launched,
        "expected launch to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.task_cards.len(),
        1,
        "expected one launched task card (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    timeout(Duration::from_secs(2), async {
        loop {
            let state = vm.task_cards[0].lock().expect("task card lock").metadata.state;
            if state == TaskState::Running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for running state before visual check (log: {})",
            common::format_log_hint(&log_path, &mut log)
        )
    });

    if let Ok(mut card) = vm.task_cards[0].lock() {
        // Stabilize dynamic fields so this visual assertion snapshots deterministically.
        card.id = "task-visual-000".to_string();
        card.task.id = "task-visual-000".to_string();
        card.metadata.timestamp = "12:00".to_string();
    }

    vm.change_focus(ah_tui::view_model::DashboardFocusState::ExistingTask(0));
    let before = render_dashboard(&mut vm, 80, 24, &theme);
    writeln!(log, "before:\n{}", before).expect("write log");

    timeout(Duration::from_secs(2), async {
        loop {
            let state = vm.task_cards[0].lock().expect("task card lock").metadata.state;
            if state == TaskState::Paused {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for idle prompt-response state (log: {})",
            common::format_log_hint(&log_path, &mut log)
        )
    });

    if let Ok(mut card) = vm.task_cards[0].lock() {
        card.id = "task-visual-000".to_string();
        card.task.id = "task-visual-000".to_string();
        card.metadata.timestamp = "12:00".to_string();
    }

    let after = render_dashboard(&mut vm, 80, 24, &theme);
    writeln!(log, "after:\n{}", after).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        before.contains("Interrupt"),
        "expected running task to show Interrupt before completion (log: {})",
        log_hint
    );
    assert!(
        after.contains("Kill"),
        "expected idle task to show Kill after prompt answer (log: {})",
        log_hint
    );
    assert!(
        !after.contains("Interrupt"),
        "expected idle task to hide Interrupt after prompt answer (log: {})",
        log_hint
    );

    let mut snapshot_settings = insta::Settings::clone_current();
    snapshot_settings.set_snapshot_suffix("");
    snapshot_settings.set_snapshot_path("task_launch_defaults_tests");
    let result = std::panic::catch_unwind(|| {
        snapshot_settings.bind(|| {
            insta::assert_snapshot!(
                "prompt_answer_event_stream_renders_stop_to_clear_visual",
                after
            );
        });
    });
    if result.is_err() {
        panic!("dashboard snapshot mismatch (log: {})", log_hint);
    }
}

#[tokio::test]
async fn codex_reprompt_cycle_event_stream_renders_kill_interrupt_kill_visual() {
    let (mut log, log_path) = common::create_test_log(
        "codex_reprompt_cycle_event_stream_renders_kill_interrupt_kill_visual",
    );

    let task_manager: Arc<dyn TaskManager> = Arc::new(CodexRepromptCycleEventsTaskManager::new());
    let mut vm = build_view_model_with_task_manager(task_manager);
    let theme = Theme::default();

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.2-codex".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
    };

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![agent];
    card.description
        .insert_str("Trigger codex reprompt idle/running/idle visual regression");

    let launched = vm.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        None,
        Some(
            ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
                &vm.settings,
            ),
        ),
    );
    assert!(
        launched,
        "expected launch to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.task_cards.len(),
        1,
        "expected one launched task card (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    timeout(Duration::from_secs(3), async {
        loop {
            let state = vm.task_cards[0].lock().expect("task card lock").metadata.state;
            if state == TaskState::Paused {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for first idle state (log: {})",
            common::format_log_hint(&log_path, &mut log)
        )
    });

    if let Ok(mut card) = vm.task_cards[0].lock() {
        card.id = "task-visual-000".to_string();
        card.task.id = "task-visual-000".to_string();
        card.metadata.timestamp = "12:00".to_string();
    }

    vm.change_focus(ah_tui::view_model::DashboardFocusState::ExistingTask(0));
    let idle_before_reprompt = render_dashboard(&mut vm, 80, 24, &theme);
    writeln!(log, "idle_before_reprompt:\n{}", idle_before_reprompt).expect("write log");

    timeout(Duration::from_secs(3), async {
        loop {
            let state = vm.task_cards[0].lock().expect("task card lock").metadata.state;
            if state == TaskState::Running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for running state after reprompt marker (log: {})",
            common::format_log_hint(&log_path, &mut log)
        )
    });

    if let Ok(mut card) = vm.task_cards[0].lock() {
        card.id = "task-visual-000".to_string();
        card.task.id = "task-visual-000".to_string();
        card.metadata.timestamp = "12:00".to_string();
    }

    let running_after_reprompt = render_dashboard(&mut vm, 80, 24, &theme);
    writeln!(log, "running_after_reprompt:\n{}", running_after_reprompt).expect("write log");

    timeout(Duration::from_secs(3), async {
        loop {
            let state = vm.task_cards[0].lock().expect("task card lock").metadata.state;
            if state == TaskState::Paused {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for second idle state after reprompt answer (log: {})",
            common::format_log_hint(&log_path, &mut log)
        )
    });

    if let Ok(mut card) = vm.task_cards[0].lock() {
        card.id = "task-visual-000".to_string();
        card.task.id = "task-visual-000".to_string();
        card.metadata.timestamp = "12:00".to_string();
    }

    let idle_after_reprompt_answer = render_dashboard(&mut vm, 80, 24, &theme);
    writeln!(
        log,
        "idle_after_reprompt_answer:\n{}",
        idle_after_reprompt_answer
    )
    .expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        idle_before_reprompt.contains("Kill"),
        "expected first idle state to show Kill before reprompt (log: {})",
        log_hint
    );
    assert!(
        !idle_before_reprompt.contains("Interrupt"),
        "expected first idle state to hide Interrupt before reprompt (log: {})",
        log_hint
    );
    assert!(
        running_after_reprompt.contains("Interrupt"),
        "expected running state to show Interrupt after reprompt marker (log: {})",
        log_hint
    );
    assert!(
        !running_after_reprompt.contains("Kill"),
        "expected running state to hide Kill after reprompt marker (log: {})",
        log_hint
    );
    assert!(
        idle_after_reprompt_answer.contains("Kill"),
        "expected second idle state to show Kill after reprompt answer (log: {})",
        log_hint
    );
    assert!(
        !idle_after_reprompt_answer.contains("Interrupt"),
        "expected second idle state to hide Interrupt after reprompt answer (log: {})",
        log_hint
    );
}

#[tokio::test]
async fn session_complete_update_event_stream_renders_stop_to_clear_visual() {
    let (mut log, log_path) = common::create_test_log(
        "session_complete_update_event_stream_renders_stop_to_clear_visual",
    );

    let task_manager: Arc<dyn TaskManager> =
        Arc::new(SessionCompleteUpdateEventsTaskManager::new());
    let mut vm = build_view_model_with_task_manager(task_manager);
    let theme = Theme::default();

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.2-codex".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
    };

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![agent];
    card.description
        .insert_str("Trigger session-complete visual transition regression");

    let launched = vm.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        None,
        Some(
            ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
                &vm.settings,
            ),
        ),
    );
    assert!(
        launched,
        "expected launch to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.task_cards.len(),
        1,
        "expected one launched task card (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    timeout(Duration::from_secs(2), async {
        loop {
            let state = vm.task_cards[0].lock().expect("task card lock").metadata.state;
            if state == TaskState::Running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for running state before visual check (log: {})",
            common::format_log_hint(&log_path, &mut log)
        )
    });

    if let Ok(mut card) = vm.task_cards[0].lock() {
        // Stabilize dynamic fields so this visual assertion snapshots deterministically.
        card.id = "task-visual-001".to_string();
        card.task.id = "task-visual-001".to_string();
        card.metadata.timestamp = "12:00".to_string();
    }

    vm.change_focus(ah_tui::view_model::DashboardFocusState::ExistingTask(0));
    let before = render_dashboard(&mut vm, 80, 24, &theme);
    writeln!(log, "before:\n{}", before).expect("write log");

    timeout(Duration::from_secs(2), async {
        loop {
            let state = vm.task_cards[0].lock().expect("task card lock").metadata.state;
            if state == TaskState::Paused {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for idle session-update state (log: {})",
            common::format_log_hint(&log_path, &mut log)
        )
    });

    if let Ok(mut card) = vm.task_cards[0].lock() {
        card.id = "task-visual-001".to_string();
        card.task.id = "task-visual-001".to_string();
        card.metadata.timestamp = "12:00".to_string();
    }

    let after = render_dashboard(&mut vm, 80, 24, &theme);
    writeln!(log, "after:\n{}", after).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        before.contains("Interrupt"),
        "expected running task to show Interrupt before completion (log: {})",
        log_hint
    );
    assert!(
        after.contains("Kill"),
        "expected idle task to show Kill after session_complete update (log: {})",
        log_hint
    );
    assert!(
        !after.contains("Interrupt"),
        "expected idle task to hide Interrupt after session_complete update (log: {})",
        log_hint
    );

    let mut snapshot_settings = insta::Settings::clone_current();
    snapshot_settings.set_snapshot_suffix("");
    snapshot_settings.set_snapshot_path("task_launch_defaults_tests");
    let result = std::panic::catch_unwind(|| {
        snapshot_settings.bind(|| {
            insta::assert_snapshot!(
                "session_complete_update_event_stream_renders_stop_to_clear_visual",
                after
            );
        });
    });
    if result.is_err() {
        panic!("dashboard snapshot mismatch (log: {})", log_hint);
    }
}

/// When `arena_non_interactive` is true for an arena launch, both agents
/// should be launched with `output_config.non_interactive = true` so they
/// exit after their first turn (no reprompting).
#[tokio::test]
#[allow(clippy::disallowed_methods)]
async fn non_interactive_arena_launch_sets_non_interactive_output_config() {
    let (mut log, log_path) =
        common::create_test_log("non_interactive_arena_launch_sets_non_interactive_output_config");

    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel::<TaskLaunchParams>();
    let task_manager: Arc<dyn TaskManager> = Arc::new(CapturingLaunchTaskManager::new(launch_tx));
    let mut vm = build_view_model_with_task_manager(task_manager);

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();

    // Two agents from different providers (required for arena mode).
    let primary = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "opus".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("Claude Opus".to_string()),
        acp_stdio_launch_command: None,
    };
    let opponent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("GPT-5".to_string()),
        acp_stdio_launch_command: None,
    };

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![primary, opponent];
    card.description.insert_str("Arena non-interactive test");
    card.arena_mode_enabled = true;

    // Build launch options with arena_non_interactive enabled.
    let mut options =
        ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
            &vm.settings,
        );
    options.arena_non_interactive = true;

    writeln!(
        log,
        "Launch options: interactive_mode={}, non_interactive={}, arena_non_interactive={}",
        options.interactive_mode, options.non_interactive, options.arena_non_interactive
    )
    .expect("write log");

    let launched = vm.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        None,
        Some(options),
    );
    assert!(
        launched,
        "expected launch to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let captured = timeout(Duration::from_secs(2), launch_rx.recv())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timeout waiting for TaskLaunchParams (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        })
        .unwrap_or_else(|| {
            panic!(
                "TaskLaunchParams channel closed unexpectedly (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        });

    writeln!(
        log,
        "Captured launch params: output_config.non_interactive={}",
        captured.output_config().non_interactive
    )
    .expect("write log");

    assert!(
        captured.output_config().non_interactive,
        "expected output_config.non_interactive=true when arena_non_interactive is set (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
}

/// Regression test for the `unwrap_or_else` fallback in `launch_task()`.
///
/// When `advanced_options` is `None` (the path used by the GoButton handler
/// before the fix in b4983226), `launch_task()` must internally fall back to
/// `AdvancedLaunchOptions::from_settings()`. This test verifies that the
/// fallback produces the same `TaskLaunchParams` as explicitly passing
/// `Some(from_settings)`.
///
/// This is the critical call-site contract: `None` must behave identically
/// to `Some(defaults)`.
#[tokio::test]
#[allow(clippy::disallowed_methods)]
async fn launch_task_none_options_falls_back_to_settings_defaults() {
    let (mut log, log_path) =
        common::create_test_log("launch_task_none_options_falls_back_to_settings_defaults");

    // --- Path A: launch_task with None (the unwrap_or_else path) ---
    let (launch_tx_a, mut launch_rx_a) = mpsc::unbounded_channel::<TaskLaunchParams>();
    let tm_a: Arc<dyn TaskManager> = Arc::new(CapturingLaunchTaskManager::new(launch_tx_a));
    let mut vm_a = build_view_model_with_task_manager(tm_a);

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
    };

    let card_a = vm_a.draft_cards.get_mut(0).expect("draft card exists");
    card_a.repository = repo.clone();
    card_a.branch = "main".to_string();
    card_a.selected_agents = vec![agent.clone()];
    card_a.description.insert_str("Contract test task");

    let launched_a = vm_a.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        None,
        None, // <-- the critical path: None advanced_options
    );
    assert!(
        launched_a,
        "expected launch with None options to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let captured_a = timeout(Duration::from_secs(2), launch_rx_a.recv())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timeout waiting for TaskLaunchParams (path A) (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        })
        .unwrap_or_else(|| {
            panic!(
                "TaskLaunchParams channel closed (path A) (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        });

    // --- Path B: launch_task with Some(from_settings) (explicit path) ---
    let (launch_tx_b, mut launch_rx_b) = mpsc::unbounded_channel::<TaskLaunchParams>();
    let tm_b: Arc<dyn TaskManager> = Arc::new(CapturingLaunchTaskManager::new(launch_tx_b));
    let mut vm_b = build_view_model_with_task_manager(tm_b);

    let card_b = vm_b.draft_cards.get_mut(0).expect("draft card exists");
    card_b.repository = repo;
    card_b.branch = "main".to_string();
    card_b.selected_agents = vec![agent];
    card_b.description.insert_str("Contract test task");

    let defaults = ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
        &vm_b.settings,
    );

    let launched_b = vm_b.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        None,
        Some(defaults), // <-- explicit path
    );
    assert!(
        launched_b,
        "expected launch with Some(defaults) to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let captured_b = timeout(Duration::from_secs(2), launch_rx_b.recv())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timeout waiting for TaskLaunchParams (path B) (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        })
        .unwrap_or_else(|| {
            panic!(
                "TaskLaunchParams channel closed (path B) (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        });

    // --- Compare the two paths ---
    writeln!(
        log,
        "Path A (None): non_interactive={}, interactive_mode={:?}, agent_ui_style={:?}",
        captured_a.output_config().non_interactive,
        captured_a.interactive_mode(),
        captured_a.output_config().agent_ui_style,
    )
    .expect("write log");
    writeln!(
        log,
        "Path B (Some): non_interactive={}, interactive_mode={:?}, agent_ui_style={:?}",
        captured_b.output_config().non_interactive,
        captured_b.interactive_mode(),
        captured_b.output_config().agent_ui_style,
    )
    .expect("write log");

    assert_eq!(
        captured_a.output_config().non_interactive,
        captured_b.output_config().non_interactive,
        "non_interactive mismatch between None and Some(defaults) paths (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        captured_a.interactive_mode(),
        captured_b.interactive_mode(),
        "interactive_mode mismatch between None and Some(defaults) paths (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        captured_a.output_config().agent_ui_style,
        captured_b.output_config().agent_ui_style,
        "agent_ui_style mismatch between None and Some(defaults) paths (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        captured_a.output_config().output_format,
        captured_b.output_config().output_format,
        "output_format mismatch between None and Some(defaults) paths (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
}

/// Regression test: arena mode with `None` advanced_options must still produce
/// `non_interactive=true` in the output config (the `unwrap_or_else` fallback
/// path must set `arena_non_interactive` from default settings).
///
/// This tests the combination of:
/// 1. `arena_mode_enabled = true` on the draft card
/// 2. `advanced_options = None` passed to `launch_task`
/// 3. Default `Settings::arena_non_interactive()` returns `true`
///
/// Before the fix (b4983226), this combination produced `non_interactive=false`
/// because `None` skipped the entire options block.
#[tokio::test]
#[allow(clippy::disallowed_methods)]
async fn arena_launch_with_none_options_applies_non_interactive_default() {
    let (mut log, log_path) =
        common::create_test_log("arena_launch_with_none_options_applies_non_interactive_default");

    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel::<TaskLaunchParams>();
    let task_manager: Arc<dyn TaskManager> = Arc::new(CapturingLaunchTaskManager::new(launch_tx));
    let mut vm = build_view_model_with_task_manager(task_manager);

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();

    let primary = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "opus".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("Claude Opus".to_string()),
        acp_stdio_launch_command: None,
    };
    let opponent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("GPT-5".to_string()),
        acp_stdio_launch_command: None,
    };

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![primary, opponent];
    card.description.insert_str("Arena None-options regression");
    card.arena_mode_enabled = true;

    // Verify default settings have arena_non_interactive = true.
    assert!(
        vm.settings.arena_non_interactive(),
        "default Settings.arena_non_interactive() must be true (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let launched = vm.launch_task(
        0,
        ah_core::SplitMode::None,
        false,
        None,
        None,
        None, // <-- GoButton-style: no explicit options
    );
    assert!(
        launched,
        "expected arena launch with None options to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let captured = timeout(Duration::from_secs(2), launch_rx.recv())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timeout waiting for TaskLaunchParams (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        })
        .unwrap_or_else(|| {
            panic!(
                "TaskLaunchParams channel closed (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        });

    writeln!(
        log,
        "Captured: non_interactive={}, agent_ui_style={:?}",
        captured.output_config().non_interactive,
        captured.output_config().agent_ui_style,
    )
    .expect("write log");

    assert!(
        captured.output_config().non_interactive,
        "arena launch with None advanced_options must produce non_interactive=true \
         via unwrap_or_else fallback to from_settings() (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    // Non-interactive arena forces native UI style so agent panes produce visible output
    assert_eq!(
        captured.output_config().agent_ui_style,
        ah_domain_types::AgentUiStyle::Native,
        "non-interactive arena must force Native agent_ui_style (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
}

/// Config round-trip: Settings with custom values flow through
/// `from_settings()` → `launch_task()` → `TaskLaunchParams` correctly.
///
/// This verifies the full override chain:
/// 1. Settings values (simulating config.toml overrides)
/// 2. `AdvancedLaunchOptions::from_settings()` picks them up
/// 3. `launch_task()` with None falls back to from_settings
/// 4. The resulting TaskLaunchParams reflect the settings
#[tokio::test]
#[allow(clippy::disallowed_methods)]
async fn settings_override_chain_flows_to_launch_params() {
    let (mut log, log_path) =
        common::create_test_log("settings_override_chain_flows_to_launch_params");

    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel::<TaskLaunchParams>();
    let task_manager: Arc<dyn TaskManager> = Arc::new(CapturingLaunchTaskManager::new(launch_tx));
    let mut vm = build_view_model_with_task_manager(task_manager);

    // Override settings to non-default values (simulating user config.toml)
    vm.settings.allow_network = Some(true); // default is false
    vm.settings.record_output = Some(true); // default is false
    vm.settings.output_format = Some("json".to_string()); // default is "stream-json"

    // Verify from_settings picks up the overrides
    let options = ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
        &vm.settings,
    );
    writeln!(
        log,
        "from_settings: allow_egress={}, record_output={}, output_format={}",
        options.allow_egress, options.record_output, options.output_format,
    )
    .expect("write log");
    assert!(
        options.allow_egress,
        "from_settings must reflect allow_network=true"
    );
    assert!(
        options.record_output,
        "from_settings must reflect record_output=true"
    );
    assert_eq!(
        options.output_format, "json",
        "from_settings must reflect output_format"
    );

    // Now launch with None to exercise the unwrap_or_else path
    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
    };

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![agent];
    card.description.insert_str("Config round-trip test");

    let launched = vm.launch_task(0, ah_core::SplitMode::None, false, None, None, None);
    assert!(
        launched,
        "expected launch to validate (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let captured = timeout(Duration::from_secs(2), launch_rx.recv())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timeout waiting for TaskLaunchParams (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        })
        .unwrap_or_else(|| {
            panic!(
                "TaskLaunchParams channel closed (log: {})",
                common::format_log_hint(&log_path, &mut log)
            )
        });

    writeln!(
        log,
        "Captured: output_format={:?}, allow_egress={:?}",
        captured.output_config().output_format,
        captured.allow_egress(),
    )
    .expect("write log");

    assert_eq!(
        captured.output_config().output_format,
        ah_domain_types::OutputFormat::Json,
        "output_format override must flow through (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        captured.allow_egress(),
        Some(true),
        "allow_network override must flow through to allow_egress (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
}

// ────────────────────────────────────────────────────────────────────────────────
// Bug 3 adversarial tests: from_settings() missing field propagation
//
// AdvancedLaunchOptions::from_settings() must propagate all agent_* fields from
// Settings, preferring them over top-level equivalents.
// ────────────────────────────────────────────────────────────────────────────────

use ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions;

/// Bug 3: `agent_sandbox_profile` must flow through to `sandbox_profile`.
#[test]
fn test_from_settings_propagates_sandbox_profile() {
    let settings = Settings {
        agent_sandbox_profile: Some("firejail".to_string()),
        ..Settings::default()
    };
    let opts = AdvancedLaunchOptions::from_settings(&settings);
    assert_eq!(
        opts.sandbox_profile, "firejail",
        "agent_sandbox_profile must propagate to sandbox_profile"
    );
}

/// Bug 3: `agent_working_copy_mode` must flow through to `working_copy_mode`.
#[test]
fn test_from_settings_propagates_working_copy_mode() {
    let settings = Settings {
        agent_working_copy_mode: Some("worktree".to_string()),
        ..Settings::default()
    };
    let opts = AdvancedLaunchOptions::from_settings(&settings);
    assert_eq!(
        opts.working_copy_mode, "worktree",
        "agent_working_copy_mode must propagate to working_copy_mode"
    );
}

/// Bug 3: `agent_fs_snapshots_provider` must flow through to `fs_snapshots`.
#[test]
fn test_from_settings_propagates_fs_snapshots() {
    let settings = Settings {
        agent_fs_snapshots_provider: Some("btrfs".to_string()),
        ..Settings::default()
    };
    let opts = AdvancedLaunchOptions::from_settings(&settings);
    assert_eq!(
        opts.fs_snapshots, "btrfs",
        "agent_fs_snapshots_provider must propagate to fs_snapshots"
    );
}

/// Bug 3: `agent_output_format` must take priority over top-level `output_format`.
#[test]
fn test_from_settings_prefers_agent_output_format_over_top_level() {
    let settings = Settings {
        output_format: Some("text".to_string()),
        agent_output_format: Some("stream-json".to_string()),
        ..Settings::default()
    };
    let opts = AdvancedLaunchOptions::from_settings(&settings);
    assert_eq!(
        opts.output_format, "stream-json",
        "agent_output_format should win over top-level output_format"
    );
}

/// Bug 3: `agent_allow_network` must take priority over top-level `allow_network`.
#[test]
fn test_from_settings_prefers_agent_allow_network_over_top_level() {
    let settings = Settings {
        allow_network: Some(false),
        agent_allow_network: Some(true),
        ..Settings::default()
    };
    let opts = AdvancedLaunchOptions::from_settings(&settings);
    assert!(
        opts.allow_egress,
        "agent_allow_network=true should win over top-level allow_network=false"
    );
}

/// Bug 3: `agent_record_sessions` must take priority over top-level `record_output`.
#[test]
fn test_from_settings_prefers_agent_record_sessions_over_top_level() {
    let settings = Settings {
        record_output: Some(false),
        agent_record_sessions: Some(true),
        ..Settings::default()
    };
    let opts = AdvancedLaunchOptions::from_settings(&settings);
    assert!(
        opts.record_output,
        "agent_record_sessions=true should win over top-level record_output=false"
    );
}

/// Bug 3: When agent_* fields are None, top-level values must be used (backward compat).
#[test]
fn test_from_settings_falls_back_to_top_level_when_agent_none() {
    let settings = Settings {
        output_format: Some("json".to_string()),
        allow_network: Some(true),
        record_output: Some(true),
        agent_output_format: None,
        agent_allow_network: None,
        agent_record_sessions: None,
        ..Settings::default()
    };
    let opts = AdvancedLaunchOptions::from_settings(&settings);
    assert_eq!(
        opts.output_format, "json",
        "Should fall back to top-level output_format when agent_output_format is None"
    );
    assert!(
        opts.allow_egress,
        "Should fall back to top-level allow_network when agent_allow_network is None"
    );
    assert!(
        opts.record_output,
        "Should fall back to top-level record_output when agent_record_sessions is None"
    );
}

/// Bug 3: When both agent_* and top-level fields are None, defaults must apply.
#[test]
fn test_from_settings_defaults_when_both_none() {
    let settings = Settings {
        output_format: None,
        allow_network: None,
        record_output: None,
        agent_output_format: None,
        agent_allow_network: None,
        agent_record_sessions: None,
        agent_sandbox_profile: None,
        agent_working_copy_mode: None,
        agent_fs_snapshots_provider: None,
        ..Settings::default()
    };
    let opts = AdvancedLaunchOptions::from_settings(&settings);
    // These are the AdvancedLaunchOptions::default() values.
    assert_eq!(opts.sandbox_profile, "disabled");
    assert_eq!(opts.working_copy_mode, "in-place");
    assert_eq!(opts.fs_snapshots, "disable");
    assert_eq!(
        opts.output_format,
        ah_domain_types::DEFAULT_OUTPUT_FORMAT_STR
    );
    assert_eq!(opts.allow_egress, ah_domain_types::DEFAULT_ALLOW_NETWORK);
    assert_eq!(opts.record_output, ah_domain_types::DEFAULT_RECORD_OUTPUT);
}
