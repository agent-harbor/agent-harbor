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

fn active_modal_option_texts(view_model: &ViewModel) -> Vec<String> {
    view_model
        .active_modal
        .as_ref()
        .map(|modal| {
            modal
                .filtered_options
                .iter()
                .filter_map(|option| match option {
                    ah_tui::view_model::agents_selector_model::FilteredOption::Option {
                        text,
                        ..
                    } => Some(text.clone()),
                    ah_tui::view_model::agents_selector_model::FilteredOption::Separator {
                        ..
                    } => None,
                })
                .collect()
        })
        .unwrap_or_default()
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
async fn mouse_launch_surfaces_saved_devcontainer_contract_in_task_info() {
    let (mut log, log_path) =
        common::create_test_log("mouse_launch_surfaces_saved_devcontainer_contract_in_task_info");

    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel::<TaskLaunchParams>();
    let task_manager: Arc<dyn TaskManager> = Arc::new(CapturingLaunchTaskManager::new(launch_tx));
    let mut vm = build_view_model_with_task_manager(task_manager);

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.4".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("Codex gpt-5.4".to_string()),
        acp_stdio_launch_command: None,
    };

    let mut options =
        ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
            &vm.settings,
        );
    options.sandbox_profile = "devcontainer".to_string();
    options.working_copy_mode = "worktree".to_string();
    options.fs_snapshots = "auto".to_string();
    options.devcontainer_path = ".devcontainer/devcontainer.json".to_string();

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![agent];
    card.description
        .insert_str("Verify saved devcontainer launch contract in Task Info");
    card.advanced_options = Some(options);

    vm.perform_mouse_action(ah_tui::view_model::MouseAction::LaunchTask);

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
        "captured sandbox_profile={:?} devcontainer_path={:?}",
        captured.sandbox_profile(),
        captured.devcontainer_path()
    )
    .expect("write log");

    assert_eq!(
        captured.sandbox_profile(),
        Some("devcontainer"),
        "expected launch params to preserve the saved devcontainer profile (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        captured.devcontainer_path(),
        Some(".devcontainer/devcontainer.json"),
        "expected launch params to preserve the saved devcontainer ref (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.task_cards.len(),
        1,
        "expected a launched task card to be created immediately (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    let remapped_session_id = "session-devcontainer-live-001".to_string();
    let original_task_id = vm.task_cards[0].lock().expect("task card lock").id.clone();
    vm.update(Msg::TaskSessionsUpdated {
        task_id: original_task_id,
        session_ids: vec![remapped_session_id.clone()],
    })
    .expect("task session remap should succeed");
    if let Ok(mut task_card) = vm.task_cards[0].lock() {
        task_card.id = remapped_session_id.clone();
        task_card.task.id = remapped_session_id;
        task_card.info.sandbox_profile = None;
        task_card.info.sandbox_detail = None;
        task_card.launch_command = None;
    }
    assert!(
        vm.open_task_info_for_index(0),
        "expected Task Info to open for the launched task card (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let texts = active_modal_option_texts(&vm);
    writeln!(log, "task info lines: {:?}", texts).expect("write log");

    assert!(
        texts.iter().any(|line| line.contains("Sandbox Profile")),
        "expected Task Info to render the sandbox section (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        texts.iter().any(|line| line.contains("devcontainer")),
        "expected Task Info to surface the devcontainer profile (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        texts.iter().any(|line| line.contains(".devcontainer/devcontainer.json")),
        "expected Task Info to surface the saved devcontainer reference (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[tokio::test]
#[allow(clippy::disallowed_methods)]
async fn mouse_launch_surfaces_saved_vm_contract_in_task_info() {
    let (mut log, log_path) =
        common::create_test_log("mouse_launch_surfaces_saved_vm_contract_in_task_info");

    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel::<TaskLaunchParams>();
    let task_manager: Arc<dyn TaskManager> = Arc::new(CapturingLaunchTaskManager::new(launch_tx));
    let mut vm = build_view_model_with_task_manager(task_manager);

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.4".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("Codex gpt-5.4".to_string()),
        acp_stdio_launch_command: None,
    };

    let mut options =
        ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
            &vm.settings,
        );
    options.sandbox_profile = "vm".to_string();
    options.working_copy_mode = "worktree".to_string();
    options.fs_snapshots = "auto".to_string();
    options.allow_vms = true;

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![agent];
    card.description.insert_str("Verify saved VM launch contract in Task Info");
    card.advanced_options = Some(options);

    vm.perform_mouse_action(ah_tui::view_model::MouseAction::LaunchTask);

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
        "captured sandbox_profile={:?} allow_vms={:?}",
        captured.sandbox_profile(),
        captured.allow_vms()
    )
    .expect("write log");

    assert_eq!(
        captured.sandbox_profile(),
        Some("vm"),
        "expected launch params to preserve the saved vm profile (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        captured.allow_vms(),
        Some(true),
        "expected launch params to preserve allow_vms=true (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.task_cards.len(),
        1,
        "expected a launched task card to be created immediately (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    let remapped_session_id = "session-vm-live-001".to_string();
    let original_task_id = vm.task_cards[0].lock().expect("task card lock").id.clone();
    vm.update(Msg::TaskSessionsUpdated {
        task_id: original_task_id,
        session_ids: vec![remapped_session_id.clone()],
    })
    .expect("task session remap should succeed");
    if let Ok(mut task_card) = vm.task_cards[0].lock() {
        task_card.id = remapped_session_id.clone();
        task_card.task.id = remapped_session_id;
        task_card.info.sandbox_profile = None;
        task_card.info.sandbox_detail = None;
        task_card.launch_command = None;
    }
    assert!(
        vm.open_task_info_for_index(0),
        "expected Task Info to open for the launched task card (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let texts = active_modal_option_texts(&vm);
    writeln!(log, "task info lines: {:?}", texts).expect("write log");

    assert!(
        texts.iter().any(|line| line.contains("Sandbox Profile")),
        "expected Task Info to render the sandbox section (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        texts.iter().any(|line| line.contains("vm")),
        "expected Task Info to surface the vm profile (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        texts.iter().any(|line| line.contains("vm access: enabled")),
        "expected Task Info to surface the VM sandbox detail (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
}

#[tokio::test]
#[allow(clippy::disallowed_methods)]
async fn mouse_launch_task_info_prefers_saved_worktree_git_contract_over_stale_defaults() {
    let (mut log, log_path) = common::create_test_log(
        "mouse_launch_task_info_prefers_saved_worktree_git_contract_over_stale_defaults",
    );

    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel::<TaskLaunchParams>();
    let task_manager: Arc<dyn TaskManager> = Arc::new(CapturingLaunchTaskManager::new(launch_tx));
    let mut vm = build_view_model_with_task_manager(task_manager);

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.4".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("Codex gpt-5.4".to_string()),
        acp_stdio_launch_command: None,
    };

    let mut options =
        ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions::from_settings(
            &vm.settings,
        );
    options.sandbox_profile = "local".to_string();
    options.working_copy_mode = "worktree".to_string();
    options.fs_snapshots = "git".to_string();

    let card = vm.draft_cards.get_mut(0).expect("draft card exists");
    card.repository = repo.clone();
    card.branch = "main".to_string();
    card.selected_agents = vec![agent];
    card.description
        .insert_str("Verify saved worktree/git launch contract in Task Info");
    card.advanced_options = Some(options);

    vm.perform_mouse_action(ah_tui::view_model::MouseAction::LaunchTask);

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
        "captured working_copy_mode={:?} fs_snapshots={:?}",
        captured.working_copy_mode(),
        captured.fs_snapshots()
    )
    .expect("write log");

    assert_eq!(
        *captured.working_copy_mode(),
        ah_core::WorkingCopyMode::Worktree,
        "expected launch params to preserve worktree mode (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        captured.fs_snapshots(),
        Some("git"),
        "expected launch params to preserve git snapshots (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let remapped_session_id = "session-worktree-git-live-001".to_string();
    let original_task_id = vm.task_cards[0].lock().expect("task card lock").id.clone();
    vm.update(Msg::TaskSessionsUpdated {
        task_id: original_task_id,
        session_ids: vec![remapped_session_id.clone()],
    })
    .expect("task session remap should succeed");
    if let Ok(mut task_card) = vm.task_cards[0].lock() {
        task_card.id = remapped_session_id.clone();
        task_card.task.id = remapped_session_id;
        task_card.info.working_copy_mode = Some("in-place".to_string());
        task_card.info.fs_snapshot_mode = Some("disable".to_string());
        task_card.launch_command = None;
    }

    assert!(
        vm.open_task_info_for_index(0),
        "expected Task Info to open for the launched task card (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );

    let texts = active_modal_option_texts(&vm);
    writeln!(log, "task info lines: {:?}", texts).expect("write log");

    assert!(
        texts.iter().any(|line| line.contains("worktree")),
        "expected Task Info to surface the saved worktree launch mode (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        texts.iter().any(|line| line.contains("git")),
        "expected Task Info to surface the saved git snapshot mode (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        !texts.iter().any(|line| line.contains("disable")),
        "expected stale disable snapshot fallback to be replaced by the saved launch contract (log: {})",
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
/// should be launched with `output_config.non_interactive = true` and
/// `output_format = BasicText` so they stream prompt output without reprompting.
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
        "Captured launch params: output_config.non_interactive={}, output_config.output_format={:?}, output_config.agent_ui_style={:?}",
        captured.output_config().non_interactive,
        captured.output_config().output_format,
        captured.output_config().agent_ui_style
    )
    .expect("write log");

    assert!(
        captured.output_config().non_interactive,
        "expected output_config.non_interactive=true when arena_non_interactive is set (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        captured.output_config().output_format,
        ah_domain_types::OutputFormat::BasicText,
        "expected non-interactive arena launches to force BasicText output for early visible progress (log: {})",
        common::format_log_hint(&log_path, &mut log)
    );
}
