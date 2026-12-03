// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared test utilities for TUI tests

/// An `AH_HOME` of this test process's own, set before `main`, so that a
/// Settings save never reaches the real user configuration.
#[path = "support/user_config_home.rs"]
pub mod user_config_home;

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use ah_domain_types::{
    AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState, ToolStatus,
};
use ah_tui::tui_config::TuiConfig;
use ah_tui::view_model::task_execution::{
    ArenaTaskViewModel, TaskCardType, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{AgentActivityRow, TaskExecutionFocusState};

use ah_core::{
    BranchesEnumerator, DefaultWorkspaceTermsEnumerator, MockWorkspaceTermsEnumerator,
    RepositoriesEnumerator, WorkspaceFilesEnumerator, WorkspaceTermsEnumerator,
};
use ah_rest_mock_client::MockRestClient;
use ah_tui::settings::Settings;
use ah_tui::view_model::{Msg, ViewModel};
use ah_workflows::{
    WorkflowCommand, WorkflowCommandSource, WorkflowError, WorkspaceWorkflowsEnumerator,
};
use futures::stream::{self};
use std::path::PathBuf;

/// Simple test implementation of WorkspaceFilesEnumerator for testing
#[derive(Clone)]
pub struct TestWorkspaceFilesEnumerator {
    pub files: Vec<String>,
}

impl TestWorkspaceFilesEnumerator {
    pub fn new(files: Vec<String>) -> Self {
        Self { files }
    }
}

#[async_trait::async_trait]
impl WorkspaceFilesEnumerator for TestWorkspaceFilesEnumerator {
    async fn stream_repository_files(
        &self,
    ) -> Result<ah_core::FileStream, ah_core::RepositoryError> {
        let files = self
            .files
            .clone()
            .into_iter()
            .map(|path| ah_core::RepositoryFile {
                path,
                detail: Some("Test file".to_string()),
            })
            .collect::<Vec<_>>();
        let stream = stream::iter(files.into_iter().map(Ok));
        Ok(Box::pin(stream))
    }
}

/// Simple test implementation of WorkspaceWorkflowsEnumerator for testing
#[derive(Clone)]
pub struct TestWorkspaceWorkflowsEnumerator {
    pub workflows: Vec<String>,
}

impl TestWorkspaceWorkflowsEnumerator {
    pub fn new(workflows: Vec<String>) -> Self {
        Self { workflows }
    }
}

#[async_trait::async_trait]
impl WorkspaceWorkflowsEnumerator for TestWorkspaceWorkflowsEnumerator {
    async fn enumerate_workflow_commands(
        &self,
    ) -> std::result::Result<Vec<WorkflowCommand>, WorkflowError> {
        let commands = self
            .workflows
            .iter()
            .map(|name| WorkflowCommand {
                name: name.clone(),
                source: WorkflowCommandSource::Script(PathBuf::from(format!(
                    ".agents/workflows/{}.sh",
                    name
                ))),
                description: Some(format!("Test workflow: {}", name)),
            })
            .collect();
        Ok(commands)
    }
}

/// Create a temporary log file for test debugging
#[allow(dead_code)] // Useful for diagnosing flaky tests; disabled by default to keep logs minimal.
pub fn create_test_log(test_name: &str) -> (std::fs::File, std::path::PathBuf) {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();

    let mut temp_dir = std::env::temp_dir();
    temp_dir.push("ah_tui_vm_logs");
    candidates.push(temp_dir);

    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        let mut dir = std::path::PathBuf::from(target_dir);
        dir.push("ah_tui_vm_logs");
        candidates.push(dir);
    }

    if let Ok(current_dir) = std::env::current_dir() {
        let mut dir = current_dir;
        dir.push("target");
        dir.push("ah_tui_vm_logs");
        candidates.push(dir);
    }

    let mut dir = None;
    for candidate in candidates {
        if std::fs::create_dir_all(&candidate).is_ok() {
            dir = Some(candidate);
            break;
        }
    }

    let mut dir = dir.expect("create log directory");

    let timestamp = SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
    let file_name = format!(
        "{}_{}_{}.log",
        test_name,
        std::process::id(),
        timestamp.as_nanos()
    );
    dir.push(file_name);
    let file = std::fs::File::create(&dir).expect("create log file");
    (file, dir)
}

/// Format a log hint with file path and size for failure messages.
#[allow(dead_code)] // Only used by tests that need explicit log size reporting.
pub fn format_log_hint(log_path: &std::path::Path, log: &mut std::fs::File) -> String {
    let _ = log.flush();
    let size = std::fs::metadata(log_path).map(|m| m.len()).unwrap_or(0);
    format!("{} ({} bytes)", log_path.display(), size)
}

/// Build a ViewModel with test enumerators for predictable test data
pub fn build_view_model() -> ViewModel {
    build_view_model_internal(false).0
}

/// [`build_view_model`], with the receiving end of its UI channel, for tests
/// that deliver the messages its background work sends (`Msg::InboxLoaded`).
#[allow(dead_code)]
pub fn build_view_model_with_ui_channel() -> (ViewModel, crossbeam_channel::Receiver<Msg>) {
    build_view_model_internal(false)
}

/// Build a ViewModel whose background-loading channels are available.
///
/// Most tests should use [`build_view_model`] so generated cases cannot create
/// unbounded worker churn. This variant is reserved for tests that explicitly
/// exercise the asynchronous loading lifecycle.
#[allow(dead_code)]
pub fn build_view_model_with_background_loading() -> ViewModel {
    build_view_model_internal(true).0
}

fn build_view_model_internal(
    with_background_loading: bool,
) -> (ViewModel, crossbeam_channel::Receiver<Msg>) {
    // Use test enumerators for predictable test data
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(TestWorkspaceFilesEnumerator::new(vec![
            "src/main.rs".to_string(),
            "Cargo.toml".to_string(),
        ]));
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(TestWorkspaceWorkflowsEnumerator::new(vec![
            "test-workflow".to_string(),
            "another-workflow".to_string(),
        ]));
    let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
        DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let task_manager = Arc::new(MockRestClient::new());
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
    // Most ViewModel tests exercise interactive behaviors (autocomplete, command palette, etc.)
    // which require workspace suggestions to be enabled.
    let settings = Settings {
        workspace_suggestions: Some(true),
        ..Default::default()
    };
    let (ui_tx, ui_rx) = crossbeam_channel::unbounded();

    // Proptests construct hundreds of ViewModels. Keep the default path
    // synchronous instead of provisioning repository, branch, agent, file,
    // and workflow workers that can starve one another under a full nextest
    // run. Tests of the loading lifecycle opt in explicitly.
    let mut vm = if with_background_loading {
        ViewModel::new_with_background_loading_and_current_repo(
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
        )
    } else {
        ViewModel::new(
            workspace_files,
            workspace_workflows,
            workspace_terms,
            task_manager,
            repositories_enumerator,
            branches_enumerator,
            agents_enumerator,
            settings,
            TuiConfig::default(),
            ui_tx,
        )
    };

    // The no-background constructor intentionally leaves models for the test
    // fixture to seed synchronously.
    let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
    vm.available_models =
        catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

    (vm, ui_rx)
}

#[allow(dead_code)] // Alternate builder for future term-focused tests.
pub fn build_view_model_with_terms(terms: Vec<String>) -> ViewModel {
    let settings = Settings {
        workspace_suggestions: Some(true),
        ..Default::default()
    };
    build_view_model_with_terms_and_settings(terms, settings)
}

#[allow(dead_code)] // Extended builder variant kept for future settings-driven tests.
pub fn build_view_model_with_terms_and_settings(
    terms: Vec<String>,
    settings: Settings,
) -> ViewModel {
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(TestWorkspaceFilesEnumerator::new(vec![
            "src/main.rs".to_string(),
            "Cargo.toml".to_string(),
        ]));
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(TestWorkspaceWorkflowsEnumerator::new(vec![
            "test-workflow".to_string(),
            "another-workflow".to_string(),
        ]));
    let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> =
        Arc::new(MockWorkspaceTermsEnumerator::new(terms));
    let task_manager = Arc::new(MockRestClient::new());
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
    let (ui_tx, _ui_rx) = crossbeam_channel::unbounded();

    let mut vm = ViewModel::new(
        workspace_files,
        workspace_workflows,
        workspace_terms,
        task_manager,
        repositories_enumerator,
        branches_enumerator,
        agents_enumerator,
        settings,
        TuiConfig::default(),
        ui_tx,
    );

    // The no-background constructor intentionally leaves models for the test
    // fixture to seed synchronously.
    let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
    vm.available_models =
        catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

    vm
}

/// Build a ViewModel with additional repository/branch data for modal tests
#[allow(dead_code)] // Builder retained for repository-focused test scenarios.
pub fn build_view_model_with_repos() -> ViewModel {
    #[allow(dead_code)] // Alternate builder retained for future repository enumeration tests.
    let mut vm = build_view_model();

    // For tests, synchronously populate the available repositories and branches
    // since background loading doesn't run in test environment
    vm.available_repositories = vec![
        "myapp/backend".to_string(),
        "myapp/frontend".to_string(),
        "myapp/mobile".to_string(),
    ];
    vm.available_branches = vec![
        ah_domain_types::Branch {
            name: "main".to_string(),
            is_default: true,
            is_current: true, // main is the current branch
            is_protected: true,
            state: "active".to_string(),
            ahead_count: Some(0),
            behind_count: Some(0),
            tip_commit_time: None,
            tip_commit_message: None,
            last_commit: None,
        },
        ah_domain_types::Branch {
            name: "develop".to_string(),
            is_default: false,
            is_current: false,
            is_protected: false,
            state: "active".to_string(),
            ahead_count: Some(2),
            behind_count: Some(1),
            tip_commit_time: None,
            tip_commit_message: None,
            last_commit: None,
        },
        ah_domain_types::Branch {
            name: "feature/auth".to_string(),
            is_default: false,
            is_current: false,
            is_protected: false,
            state: "active".to_string(),
            ahead_count: Some(5),
            behind_count: Some(0),
            tip_commit_time: None,
            tip_commit_message: None,
            last_commit: None,
        },
    ];

    // Also populate raw_repositories: the items of the repository dialog's picker
    // (TPK-AREQ1) when opening the RepositorySearch modal
    vm.raw_repositories = vec![
        ah_domain_types::Repository {
            id: "repo-1".to_string(),
            name: "myapp/backend".to_string(),
            path: "/home/test/repos/myapp/backend".to_string(),
            url: "https://github.com/myapp/backend".to_string(),
            default_branch: "main".to_string(),
            last_accessed: 1000,
        },
        ah_domain_types::Repository {
            id: "repo-2".to_string(),
            name: "myapp/frontend".to_string(),
            path: "/home/test/repos/myapp/frontend".to_string(),
            url: "https://github.com/myapp/frontend".to_string(),
            default_branch: "main".to_string(),
            last_accessed: 900,
        },
        ah_domain_types::Repository {
            id: "repo-3".to_string(),
            name: "myapp/mobile".to_string(),
            path: "/home/test/repos/myapp/mobile".to_string(),
            url: "https://github.com/myapp/mobile".to_string(),
            default_branch: "develop".to_string(),
            last_accessed: 800,
        },
    ];

    // Populate repository_display_to_info mapping used by apply_modal_selection
    // This maps display strings to (path, id) tuples
    for repo in &vm.raw_repositories {
        let icon = if repo.url.is_empty() { "📁" } else { "🌐" };
        let branch = if repo.default_branch.is_empty() {
            String::new()
        } else {
            format!("[{}]", repo.default_branch)
        };
        let display = if branch.is_empty() {
            format!("{}  {}", icon, repo.name)
        } else {
            format!("{}  {:<32} {}", icon, repo.name, branch)
        };
        vm.repository_display_to_info
            .insert(display, (repo.path.clone(), repo.id.clone()));
    }

    vm
}

/// Create a vector of minimal task cards suitable for rendering and
/// interaction tests.
///
/// Each card has a unique ID, is in [`TaskState::Running`], and contains the
/// minimum metadata needed for the renderer to not panic. Activity entries are
/// left empty to keep the factory fast.
#[allow(dead_code)]
pub fn make_minimal_task_cards(count: usize) -> Vec<Arc<Mutex<TaskExecutionViewModel>>> {
    (0..count)
        .map(|i| {
            let agent_choice = AgentChoice {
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
                id: format!("task-{:04}", i),
                repository: "test-repo".to_string(),
                branch: "main".to_string(),
                agents: vec![agent_choice.clone()],
                state: TaskState::Running,
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                activity: vec![],
                delivery_status: vec![],
                working_dir: None,
                handle: None,
            };

            let metadata = TaskMetadataViewModel {
                repository: task.repository.clone(),
                branch: task.branch.clone(),
                models: vec![agent_choice],
                state: TaskState::Running,
                timestamp: "00:00".to_string(),
                delivery_indicators: String::new(),
            };

            Arc::new(Mutex::new(TaskExecutionViewModel {
                id: task.id.clone(),
                task,
                title: format!("Task {}", i),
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
            }))
        })
        .collect()
}

/// Create task cards pre-populated with realistic activity entries.
///
/// Each card gets a mix of `AgentThought`, `ToolUse`, and `AgentEdit` rows
/// that contain emoji prefixes (💭, 🔧, 📝) matching what the real
/// dashboard renders. This exercises display-width-aware truncation and
/// the buffer diff path when activity text changes between frames.
///
/// `activity_per_card` controls how many activity entries each card receives.
#[allow(dead_code)]
pub fn make_task_cards_with_activity(
    count: usize,
    activity_per_card: usize,
) -> Vec<Arc<Mutex<TaskExecutionViewModel>>> {
    (0..count)
        .map(|i| {
            let agent_choice = AgentChoice {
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

            // Build a repeating cycle of activity types.
            let mut activity_entries = Vec::with_capacity(activity_per_card);
            for j in 0..activity_per_card {
                let entry = match j % 3 {
                    0 => AgentActivityRow::AgentThought {
                        thought: format!("Analyzing module {} for task {}", j, i),
                    },
                    1 => AgentActivityRow::ToolUse {
                        command: None,
                        tool_name: "sed".to_string(),
                        tool_execution_id: format!("exec-{i}-{j}"),
                        last_line: Some(format!("editing file_{j}.rs permissions")),
                        completed: j % 2 == 0,
                        status: if j % 2 == 0 {
                            ToolStatus::Completed
                        } else {
                            ToolStatus::Started
                        },
                        pipeline: None,
                        start_time: std::time::Instant::now(),
                        end_time: if j % 2 == 0 {
                            Some(std::time::Instant::now())
                        } else {
                            None
                        },
                    },
                    2 => AgentActivityRow::AgentEdit {
                        file_path: format!("src/module_{j}.rs"),
                        lines_added: j + 1,
                        lines_removed: j.saturating_sub(1),
                        description: Some(format!("refactor module {j}")),
                    },
                    _ => unreachable!(),
                };
                activity_entries.push(entry);
            }

            let task = TaskExecution {
                id: format!("task-{:04}", i),
                repository: "test-repo".to_string(),
                branch: "main".to_string(),
                agents: vec![agent_choice.clone()],
                state: TaskState::Running,
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                activity: vec![],
                delivery_status: vec![],
                working_dir: None,
                handle: None,
            };

            let metadata = TaskMetadataViewModel {
                repository: task.repository.clone(),
                branch: task.branch.clone(),
                models: vec![agent_choice],
                state: TaskState::Running,
                timestamp: "00:00".to_string(),
                delivery_indicators: String::new(),
            };

            // Height approximation: header (3) + activity lines + status (1).
            let height = (3 + activity_entries.len() + 1).min(20) as u16;

            Arc::new(Mutex::new(TaskExecutionViewModel {
                id: task.id.clone(),
                task,
                title: format!("Task {} — activity test 🔧📝", i),
                metadata,
                info: Default::default(),
                height,
                card_type: TaskCardType::Active {
                    activity_entries,
                    pause_delete_buttons: "Pause | Delete".to_string(),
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
            }))
        })
        .collect()
}

/// Build a ViewModel in the most degenerate state: zero repos, zero branches,
/// zero models, zero draft cards. This exercises all "empty collection" code
/// paths including modal opening on empty lists and navigation when there is
/// nothing to focus.
#[allow(dead_code)]
pub fn build_view_model_empty() -> ViewModel {
    let mut vm = build_view_model();
    vm.available_repositories.clear();
    vm.raw_repositories.clear();
    vm.available_branches.clear();
    vm.available_models.clear();
    // Delete all draft cards — the default builder creates one.
    vm.draft_cards.clear();
    // Reset focus to filter bar since there are no cards to focus.
    vm.change_focus(ah_tui::view_model::DashboardFocusState::FilterBarLine);
    vm
}

/// Build a ViewModel with custom [`Settings`] for settings-driven fuzz tests.
///
/// This is like `build_view_model()` but allows the caller to inject a
/// fully randomized `Settings` struct (from `arb_settings()`) to exercise
/// rendering paths that depend on settings values.
#[allow(dead_code)]
pub fn build_view_model_with_settings(settings: Settings) -> ViewModel {
    build_view_model_with_terms_and_settings(vec![], settings)
}

/// Build a ViewModel with custom [`Settings`] and [`TuiConfig`].
///
/// Combines both configuration surfaces for maximum permutation coverage.
#[allow(dead_code)]
pub fn build_view_model_with_config(settings: Settings, tui_config: TuiConfig) -> ViewModel {
    let workspace_files: Arc<dyn ah_core::WorkspaceFilesEnumerator> =
        Arc::new(TestWorkspaceFilesEnumerator::new(vec![
            "src/main.rs".to_string(),
            "Cargo.toml".to_string(),
        ]));
    let workspace_workflows: Arc<dyn ah_workflows::WorkspaceWorkflowsEnumerator> =
        Arc::new(TestWorkspaceWorkflowsEnumerator::new(vec![
            "test-workflow".to_string(),
        ]));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let task_manager = Arc::new(ah_rest_mock_client::MockRestClient::new());
    let mock_client = ah_rest_mock_client::MockRestClient::new();
    let repositories_enumerator: Arc<dyn ah_core::RepositoriesEnumerator> = Arc::new(
        ah_core::RemoteRepositoriesEnumerator::new(mock_client.clone(), "http://test".to_string()),
    );
    let branches_enumerator: Arc<dyn ah_core::BranchesEnumerator> = Arc::new(
        ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
    );
    let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> =
        Arc::new(ah_core::agent_catalog::MockAgentsEnumerator::new(
            ah_core::agent_catalog::RemoteAgentCatalog::default_catalog(),
        ));
    let (ui_tx, _ui_rx) = crossbeam_channel::unbounded();

    let mut vm = ViewModel::new(
        workspace_files,
        workspace_workflows,
        workspace_terms,
        task_manager,
        repositories_enumerator,
        branches_enumerator,
        agents_enumerator,
        settings,
        tui_config,
        ui_tx,
    );

    let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
    vm.available_models =
        catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

    vm
}

/// Create task cards using diverse [`AgentSoftware`] types.
///
/// `count` cards are created, cycling through the provided `agents` slice.
/// This ensures all 13 agent types' icons and labels render correctly.
#[allow(dead_code)]
pub fn make_task_cards_with_diverse_agents(
    count: usize,
    agents: &[AgentSoftware],
) -> Vec<Arc<Mutex<TaskExecutionViewModel>>> {
    (0..count)
        .map(|i| {
            let software = agents[i % agents.len()];
            let agent_choice = AgentChoice {
                agent: AgentSoftwareBuild {
                    software,
                    version: "latest".to_string(),
                },
                model: format!("model-{}", i),
                count: 1,
                settings: HashMap::new(),
                display_name: Some(format!("{:?}-{}", software, i)),
                acp_stdio_launch_command: None,
                tier: None,
            };

            let task = TaskExecution {
                id: format!("diverse-{:04}", i),
                repository: "test-repo".to_string(),
                branch: "main".to_string(),
                agents: vec![agent_choice.clone()],
                state: TaskState::Running,
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                activity: vec![],
                delivery_status: vec![],
                working_dir: None,
                handle: None,
            };

            let metadata = TaskMetadataViewModel {
                repository: task.repository.clone(),
                branch: task.branch.clone(),
                models: vec![agent_choice],
                state: TaskState::Running,
                timestamp: "00:00".to_string(),
                delivery_indicators: String::new(),
            };

            Arc::new(Mutex::new(TaskExecutionViewModel {
                id: task.id.clone(),
                task,
                title: format!("{:?} Agent Task {}", software, i),
                metadata,
                info: Default::default(),
                height: 6,
                card_type: TaskCardType::Active {
                    activity_entries: vec![],
                    pause_delete_buttons: "Pause | Delete".to_string(),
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
            }))
        })
        .collect()
}

/// Create task cards with extreme activity entry counts (100–1000+ per card).
///
/// Exercises rendering truncation, scroll calculations, and buffer allocation
/// when cards have far more activity entries than can be displayed.
#[allow(dead_code)]
pub fn make_task_cards_with_extreme_activity(
    count: usize,
    activity_per_card: usize,
) -> Vec<Arc<Mutex<TaskExecutionViewModel>>> {
    (0..count)
        .map(|i| {
            let agent_choice = AgentChoice {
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

            let mut activity_entries = Vec::with_capacity(activity_per_card);
            for j in 0..activity_per_card {
                let entry = match j % 3 {
                    0 => AgentActivityRow::AgentThought {
                        thought: format!("Deep analysis step {} for module {}", j, i),
                    },
                    1 => AgentActivityRow::ToolUse {
                        command: None,
                        tool_name: "bash".to_string(),
                        tool_execution_id: format!("extreme-{i}-{j}"),
                        last_line: Some(format!("running command {j}")),
                        completed: j % 2 == 0,
                        status: if j % 2 == 0 {
                            ToolStatus::Completed
                        } else {
                            ToolStatus::Started
                        },
                        pipeline: None,
                        start_time: std::time::Instant::now(),
                        end_time: if j % 2 == 0 {
                            Some(std::time::Instant::now())
                        } else {
                            None
                        },
                    },
                    _ => AgentActivityRow::AgentEdit {
                        file_path: format!("src/extreme_{j}.rs"),
                        lines_added: j + 1,
                        lines_removed: j.saturating_sub(1),
                        description: Some(format!("extreme edit {j}")),
                    },
                };
                activity_entries.push(entry);
            }

            let task = TaskExecution {
                id: format!("extreme-activity-{:04}", i),
                repository: "test-repo".to_string(),
                branch: "main".to_string(),
                agents: vec![agent_choice.clone()],
                state: TaskState::Running,
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                activity: vec![],
                delivery_status: vec![],
                working_dir: None,
                handle: None,
            };

            let metadata = TaskMetadataViewModel {
                repository: task.repository.clone(),
                branch: task.branch.clone(),
                models: vec![agent_choice],
                state: TaskState::Running,
                timestamp: "00:00".to_string(),
                delivery_indicators: String::new(),
            };

            let height = (3 + activity_entries.len() + 1).min(20) as u16;

            Arc::new(Mutex::new(TaskExecutionViewModel {
                id: task.id.clone(),
                task,
                title: format!(
                    "Extreme Activity Task {} ({} entries)",
                    i, activity_per_card
                ),
                metadata,
                info: Default::default(),
                height,
                card_type: TaskCardType::Active {
                    activity_entries,
                    pause_delete_buttons: "Pause | Delete".to_string(),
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
            }))
        })
        .collect()
}

/// Create task cards with u64 boundary token values.
///
/// Tests token formatting with extreme values: 0, u64::MAX/2, and u64::MAX.
/// These exercise `format_tokens()` for overflow, display-width calculations
/// with large numbers, and the token progress bar rendering.
#[allow(dead_code)]
pub fn make_task_cards_with_token_boundaries(
    count: usize,
) -> Vec<Arc<Mutex<TaskExecutionViewModel>>> {
    let token_values = [0u64, 1, u64::MAX / 2, u64::MAX - 1, u64::MAX];

    (0..count)
        .map(|i| {
            let input_tokens = token_values[i % token_values.len()];
            let output_tokens = token_values[(i + 1) % token_values.len()];

            let agent_choice = AgentChoice {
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
                id: format!("token-boundary-{:04}", i),
                repository: "test-repo".to_string(),
                branch: "main".to_string(),
                agents: vec![agent_choice.clone()],
                state: TaskState::Running,
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                activity: vec![],
                delivery_status: vec![],
                working_dir: None,
                handle: None,
            };

            let metadata = TaskMetadataViewModel {
                repository: task.repository.clone(),
                branch: task.branch.clone(),
                models: vec![agent_choice],
                state: TaskState::Running,
                timestamp: "00:00".to_string(),
                delivery_indicators: String::new(),
            };

            Arc::new(Mutex::new(TaskExecutionViewModel {
                id: task.id.clone(),
                task,
                title: format!("Token boundary: in={} out={}", input_tokens, output_tokens),
                metadata,
                info: Default::default(),
                height: 6,
                card_type: TaskCardType::Active {
                    activity_entries: vec![],
                    pause_delete_buttons: "Pause | Delete".to_string(),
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
                estimated_input_tokens: input_tokens,
                estimated_output_tokens: output_tokens,
                cumulative_running: chrono::Duration::zero(),
                last_running_start: None,
                collapsed_winner_session_id: None,
                last_tool_use_event: None,
                token_usage: Default::default(),
                prepared_workspace: Default::default(),
            }))
        })
        .collect()
}

/// Create task cards in a specific [`TaskState`] with the matching [`TaskCardType`].
///
/// Uses the appropriate `card_type` variant for each terminal state:
/// - `Completed`, `Stopped`, `Failed`, `Cancelled` → `TaskCardType::Completed`
/// - `Merged` → `TaskCardType::Merged`
/// - All others → `TaskCardType::Active`
#[allow(dead_code)]
pub fn make_task_cards_with_state(
    count: usize,
    state: TaskState,
) -> Vec<Arc<Mutex<TaskExecutionViewModel>>> {
    (0..count)
        .map(|i| {
            let agent_choice = AgentChoice {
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
                id: format!("state-{:?}-{:04}", state, i),
                repository: "test-repo".to_string(),
                branch: "main".to_string(),
                agents: vec![agent_choice.clone()],
                state,
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                activity: vec![],
                delivery_status: vec![],
                working_dir: None,
                handle: None,
            };

            let metadata = TaskMetadataViewModel {
                repository: task.repository.clone(),
                branch: task.branch.clone(),
                models: vec![agent_choice],
                state,
                timestamp: "00:00".to_string(),
                delivery_indicators: String::new(),
            };

            let card_type = match state {
                TaskState::Completed
                | TaskState::Stopped
                | TaskState::Failed
                | TaskState::Cancelled => TaskCardType::Completed {
                    delivery_indicators: "Done".to_string(),
                },
                TaskState::Merged => TaskCardType::Merged {
                    delivery_indicators: "Merged".to_string(),
                },
                _ => TaskCardType::Active {
                    activity_entries: vec![],
                    pause_delete_buttons: String::new(),
                },
            };

            Arc::new(Mutex::new(TaskExecutionViewModel {
                id: task.id.clone(),
                task,
                title: format!("{:?} Task {}", state, i),
                metadata,
                info: Default::default(),
                height: 5,
                card_type,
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
            }))
        })
        .collect()
}

/// Create a single running task card with timing data for metrics rendering.
///
/// Sets `started_at` and `last_running_start` to the given `started_at` time,
/// and uses a taller height (10) to ensure the metrics line renders.
#[allow(dead_code)]
pub fn make_task_card_running_with_time(
    id: &str,
    started_at: chrono::DateTime<chrono::Utc>,
) -> Arc<Mutex<TaskExecutionViewModel>> {
    let agent_choice = AgentChoice {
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

    let task = TaskExecution {
        id: id.to_string(),
        repository: "test-repo".to_string(),
        branch: "main".to_string(),
        agents: vec![agent_choice.clone()],
        state: TaskState::Running,
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    let metadata = TaskMetadataViewModel {
        repository: task.repository.clone(),
        branch: task.branch.clone(),
        models: vec![agent_choice],
        state: TaskState::Running,
        timestamp: "00:00".to_string(),
        delivery_indicators: String::new(),
    };

    Arc::new(Mutex::new(TaskExecutionViewModel {
        id: id.to_string(),
        task,
        title: format!("Timed Task {}", id),
        metadata,
        info: Default::default(),
        height: 10,
        card_type: TaskCardType::Active {
            activity_entries: vec![],
            pause_delete_buttons: String::new(),
        },
        recent_output: std::collections::VecDeque::new(),
        arena_originated: false,
        battle_complete: false,
        arena: None,
        launch_command: None,
        focus_element: TaskExecutionFocusState::None,
        needs_redraw: false,
        show_logs: false,
        started_at: Some(started_at),
        stopped_at: None,
        estimated_input_tokens: 0,
        estimated_output_tokens: 0,
        cumulative_running: chrono::Duration::zero(),
        last_running_start: Some(started_at),
        collapsed_winner_session_id: None,
        last_tool_use_event: None,
        token_usage: Default::default(),
        prepared_workspace: Default::default(),
    }))
}

/// Create a single task card with specific token counts for footer aggregation tests.
#[allow(dead_code)]
pub fn make_task_card_with_tokens(
    id: &str,
    input_tokens: u64,
    output_tokens: u64,
) -> Arc<Mutex<TaskExecutionViewModel>> {
    let agent_choice = AgentChoice {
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
        id: id.to_string(),
        repository: "test-repo".to_string(),
        branch: "main".to_string(),
        agents: vec![agent_choice.clone()],
        state: TaskState::Running,
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    let metadata = TaskMetadataViewModel {
        repository: task.repository.clone(),
        branch: task.branch.clone(),
        models: vec![agent_choice],
        state: TaskState::Running,
        timestamp: "00:00".to_string(),
        delivery_indicators: String::new(),
    };

    Arc::new(Mutex::new(TaskExecutionViewModel {
        id: id.to_string(),
        task,
        title: format!("Token Task {}", id),
        metadata,
        info: Default::default(),
        height: 6,
        card_type: TaskCardType::Active {
            activity_entries: vec![],
            pause_delete_buttons: String::new(),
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
        estimated_input_tokens: input_tokens,
        estimated_output_tokens: output_tokens,
        cumulative_running: chrono::Duration::zero(),
        last_running_start: None,
        collapsed_winner_session_id: None,
        last_tool_use_event: None,
        token_usage: Default::default(),
        prepared_workspace: Default::default(),
    }))
}

/// Create a completed arena card with `battle_complete = true` and a winner set.
///
/// The `winner_side` determines which agent is marked as winner/loser via
/// `arena.mark_winner()`. Both agents are set to `Completed` state.
#[allow(dead_code)]
pub fn make_arena_card_battle_complete(
    id: &str,
    left_software: AgentSoftware,
    right_software: AgentSoftware,
    winner_side: ah_tui::view_model::task_execution::ArenaSide,
) -> Arc<Mutex<TaskExecutionViewModel>> {
    let card = make_arena_task_card_with_agents(id, left_software, right_software);
    {
        let mut c = card.lock().unwrap();
        c.battle_complete = true;
        c.metadata.state = TaskState::Completed;
        c.task.state = TaskState::Completed;
        c.card_type = TaskCardType::Completed {
            delivery_indicators: "Battle Complete".to_string(),
        };
        if let Some(arena) = c.arena.as_mut() {
            arena.left.state = TaskState::Completed;
            arena.right.state = TaskState::Completed;
            arena.mark_winner(winner_side);
        }
    }
    card
}

/// Create a task card with a custom title for title rendering/truncation tests.
#[allow(dead_code)]
pub fn make_task_card_with_title(
    id: &str,
    title: &str,
    state: TaskState,
) -> Arc<Mutex<TaskExecutionViewModel>> {
    let agent_choice = AgentChoice {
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
        id: id.to_string(),
        repository: "test-repo".to_string(),
        branch: "main".to_string(),
        agents: vec![agent_choice.clone()],
        state,
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    let metadata = TaskMetadataViewModel {
        repository: task.repository.clone(),
        branch: task.branch.clone(),
        models: vec![agent_choice],
        state,
        timestamp: "00:00".to_string(),
        delivery_indicators: String::new(),
    };

    let card_type = match state {
        TaskState::Completed | TaskState::Stopped | TaskState::Failed | TaskState::Cancelled => {
            TaskCardType::Completed {
                delivery_indicators: "Done".to_string(),
            }
        }
        TaskState::Merged => TaskCardType::Merged {
            delivery_indicators: "Merged".to_string(),
        },
        _ => TaskCardType::Active {
            activity_entries: vec![],
            pause_delete_buttons: String::new(),
        },
    };

    Arc::new(Mutex::new(TaskExecutionViewModel {
        id: id.to_string(),
        task,
        title: title.to_string(),
        metadata,
        info: Default::default(),
        height: 5,
        card_type,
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
    }))
}

/// Create an arena task card with configurable left and right agent software.
///
/// Unlike the `make_arena_task_card` in interleaved tests (which hardcodes
/// Claude vs Codex), this factory allows any agent pair, enabling tests that
/// cover all 13 × 13 agent type combinations.
#[allow(dead_code)]
pub fn make_arena_task_card_with_agents(
    task_id: &str,
    left_software: AgentSoftware,
    right_software: AgentSoftware,
) -> Arc<Mutex<TaskExecutionViewModel>> {
    let left = AgentChoice {
        agent: AgentSoftwareBuild {
            software: left_software,
            version: "latest".to_string(),
        },
        model: format!("{:?}-model", left_software),
        count: 1,
        settings: HashMap::new(),
        display_name: Some(format!("{:?}", left_software)),
        acp_stdio_launch_command: None,
        tier: None,
    };
    let right = AgentChoice {
        agent: AgentSoftwareBuild {
            software: right_software,
            version: "latest".to_string(),
        },
        model: format!("{:?}-model", right_software),
        count: 1,
        settings: HashMap::new(),
        display_name: Some(format!("{:?}", right_software)),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let task = TaskExecution {
        id: task_id.to_string(),
        repository: "test-repo".to_string(),
        branch: "main".to_string(),
        agents: vec![left, right],
        state: TaskState::Running,
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    let mut arena = ArenaTaskViewModel::maybe_from_agents(&task.agents, task.state).expect("arena");
    arena.set_session_ids(&[
        format!("session-left-{}", task_id),
        format!("session-right-{}", task_id),
    ]);

    let metadata = TaskMetadataViewModel {
        repository: task.repository.clone(),
        branch: task.branch.clone(),
        models: task.agents.clone(),
        state: task.state,
        timestamp: "00:00".to_string(),
        delivery_indicators: String::new(),
    };

    Arc::new(Mutex::new(TaskExecutionViewModel {
        id: task_id.to_string(),
        task,
        title: format!("Arena: {:?} vs {:?}", left_software, right_software),
        metadata,
        info: Default::default(),
        height: 10,
        card_type: TaskCardType::Active {
            activity_entries: vec![],
            pause_delete_buttons: "Pause | Delete".to_string(),
        },
        recent_output: std::collections::VecDeque::new(),
        arena_originated: false,
        battle_complete: false,
        arena: Some(arena),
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
    }))
}
