// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared test utilities for TUI tests

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use ah_domain_types::{
    AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState, ToolStatus,
};
use ah_tui::tui_config::TuiConfig;
use ah_tui::view_model::task_execution::{
    TaskCardType, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{AgentActivityRow, TaskExecutionFocusState};

use ah_core::{
    BranchesEnumerator, DefaultWorkspaceTermsEnumerator, MockWorkspaceTermsEnumerator,
    RepositoriesEnumerator, WorkspaceFilesEnumerator, WorkspaceTermsEnumerator,
};
use ah_rest_mock_client::MockRestClient;
use ah_tui::settings::Settings;
use ah_tui::view_model::ViewModel;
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
    let mut dir = std::env::temp_dir();
    dir.push("ah_tui_vm_logs");
    std::fs::create_dir_all(&dir).expect("create log directory");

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

    // Manually populate available models for test (since background loading is async)
    let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
    vm.available_models =
        catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

    vm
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

    // Manually populate available models for test (since background loading is async)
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

    // Also populate raw_repositories for the specialized RepositorySelectorViewModel
    // used when opening RepositorySearch modal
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
                recent_output: vec![],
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
                collapsed_winner_session_id: None,
                last_tool_use_event: None,
                token_usage: Default::default(),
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
            };

            // Build a repeating cycle of activity types.
            let mut activity_entries = Vec::with_capacity(activity_per_card);
            for j in 0..activity_per_card {
                let entry = match j % 3 {
                    0 => AgentActivityRow::AgentThought {
                        thought: format!("Analyzing module {} for task {}", j, i),
                    },
                    1 => AgentActivityRow::ToolUse {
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
                recent_output: vec![],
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
                collapsed_winner_session_id: None,
                last_tool_use_event: None,
                token_usage: Default::default(),
            }))
        })
        .collect()
}
