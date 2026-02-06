// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for task launch defaults.

mod common;

use ah_core::{
    BranchesEnumerator, DefaultWorkspaceTermsEnumerator, RepositoriesEnumerator, SessionEvent,
    TaskLaunchParams, TaskLaunchResult, TaskManager, TaskStopResult, WorkspaceFilesEnumerator,
    WorkspaceTermsEnumerator,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskState};
use ah_rest_mock_client::MockRestClient;
use ah_tui::settings::Settings;
use ah_tui::tui_config::TuiConfig;
use ah_tui::view_model::{Msg, ViewModel};
use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use tokio::time::{Duration, timeout};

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
    let (mut log, log_path) = common::create_test_log(
        "in_place_launch_uses_selected_draft_branch_as_starting_point",
    );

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

    timeout(Duration::from_secs(2), async {
        loop {
            let state = vm.task_cards[0].lock().expect("task card lock").metadata.state;
            if state == TaskState::Failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for failed terminal state (log: {})",
            common::format_log_hint(&log_path, &mut log)
        )
    });

    let final_state = vm.task_cards[0].lock().expect("task card lock").metadata.state;
    writeln!(log, "final_state={final_state:?}").expect("write log");
    assert_eq!(
        final_state,
        TaskState::Failed,
        "expected closed stream fallback to mark task failed (log: {})",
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
