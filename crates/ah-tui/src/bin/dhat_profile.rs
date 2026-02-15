// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Profiling binaries intentionally write results to stdout/stderr — this is
// their primary output mechanism, not a logging concern.
#![allow(clippy::disallowed_methods)]

//! DHAT heap profiling binary for the TUI rendering path.
//!
//! Renders 100 frames with 4 task cards (each having 3 activity entries) at a
//! 160×40 viewport, writing `dhat-heap.json` to the current directory. Between
//! frames, activity entries are mutated to exercise the differential rendering
//! path.
//!
//! # Usage
//!
//! ```bash
//! just profile-tui-heap
//! # Or manually:
//! cargo run -p ah-tui --bin dhat_profile --features dhat-heap --release
//! ```
//!
//! The output file can be viewed at:
//! <https://nnethercote.github.io/dh_view/dh_view.html>
//!
//! # What It Measures
//!
//! DHAT records every heap allocation (malloc/free) with full call stacks,
//! showing:
//! - Per-function allocation counts and byte totals
//! - Allocation lifetimes (transient vs long-lived)
//! - Peak heap usage and allocation hot spots
//!
//! This directly validates the TUI Rendering Optimization Research document's
//! estimate of 50–150 transient heap allocations per frame.

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

// All imports and helpers are gated behind the dhat-heap feature because
// without it, main() just prints an error message and exits — nothing else
// is needed.
#[cfg(feature = "dhat-heap")]
mod profiling {

    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use ah_core::task_manager::{
        SaveDraftResult, SessionEvent, TaskLaunchCommand, TaskLaunchParams, TaskLaunchResult,
        TaskStopResult,
    };
    use ah_domain_types::{
        AgentChoice, AgentSoftware, AgentSoftwareBuild, Branch, Repository, TaskExecution,
        TaskInfo, TaskState, ToolStatus,
    };
    use ah_tui::Settings;
    use ah_tui::tui_config::TuiConfig;
    use ah_tui::view_model::task_execution::{
        TaskCardType, TaskExecutionViewModel, TaskMetadataViewModel,
    };
    use ah_tui::view_model::{AgentActivityRow, TaskExecutionFocusState, ViewModel};

    use ah_core::{LookupOutcome, WorkspaceFilesEnumerator, WorkspaceTermsEnumerator};
    use ah_workflows::{WorkflowCommand, WorkflowError, WorkspaceWorkflowsEnumerator};

    // ──────────────────────────────────────────────────────────────────────
    // Minimal no-op implementations for profiling
    // (Binaries cannot access dev-dependencies like ah-rest-mock-client)
    // ──────────────────────────────────────────────────────────────────────

    /// No-op TaskManager for headless rendering profiling.
    struct NoopTaskManager {
        event_tx: tokio::sync::broadcast::Sender<SessionEvent>,
    }

    impl NoopTaskManager {
        fn new() -> Arc<Self> {
            let (event_tx, _rx) = tokio::sync::broadcast::channel(1);
            Arc::new(Self { event_tx })
        }
    }

    #[async_trait::async_trait]
    impl ah_core::TaskManager for NoopTaskManager {
        fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}
        async fn launch_task(&self, _params: TaskLaunchParams) -> TaskLaunchResult {
            TaskLaunchResult::Failure {
                error: "not implemented".into(),
            }
        }
        fn task_events_receiver(
            &self,
            _task_id: &str,
        ) -> tokio::sync::broadcast::Receiver<SessionEvent> {
            self.event_tx.subscribe()
        }
        async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>) {
            (vec![], vec![])
        }
        async fn save_draft_task(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &[AgentChoice],
        ) -> SaveDraftResult {
            SaveDraftResult::Success
        }
        async fn stop_task(&self, _task_id: &str) -> TaskStopResult {
            TaskStopResult::Success
        }
        fn description(&self) -> &str {
            "noop-profiling"
        }
        fn launch_commands(&self, _params: &TaskLaunchParams) -> Vec<TaskLaunchCommand> {
            vec![]
        }
    }

    /// No-op RepositoriesEnumerator.
    struct NoopRepositoriesEnumerator;

    #[async_trait::async_trait]
    impl ah_core::RepositoriesEnumerator for NoopRepositoriesEnumerator {
        async fn list_repositories(&self) -> Vec<Repository> {
            vec![]
        }
        fn description(&self) -> &str {
            "noop"
        }
    }

    /// No-op BranchesEnumerator.
    struct NoopBranchesEnumerator;

    #[async_trait::async_trait]
    impl ah_core::BranchesEnumerator for NoopBranchesEnumerator {
        async fn list_branches(&self, _repository_id: &str) -> Vec<Branch> {
            vec![]
        }
        fn description(&self) -> &str {
            "noop"
        }
    }

    struct NoopWorkspaceTermsEnumerator;

    impl WorkspaceTermsEnumerator for NoopWorkspaceTermsEnumerator {
        fn lookup(&self, _prefix: &str, _limit: usize) -> LookupOutcome {
            LookupOutcome::empty()
        }

        fn request_refresh(&self) {}

        fn is_ready(&self) -> bool {
            true
        }

        fn last_updated(&self) -> Option<Instant> {
            None
        }
    }

    #[derive(Clone)]
    struct ProfileFilesEnumerator;

    #[async_trait::async_trait]
    impl WorkspaceFilesEnumerator for ProfileFilesEnumerator {
        async fn stream_repository_files(
            &self,
        ) -> Result<ah_core::FileStream, ah_core::RepositoryError> {
            let files = vec![
                ah_core::RepositoryFile {
                    path: "src/main.rs".into(),
                    detail: None,
                },
                ah_core::RepositoryFile {
                    path: "Cargo.toml".into(),
                    detail: None,
                },
            ];
            Ok(Box::pin(futures::stream::iter(files.into_iter().map(Ok))))
        }
    }

    #[derive(Clone)]
    struct ProfileWorkflowsEnumerator;

    #[async_trait::async_trait]
    impl WorkspaceWorkflowsEnumerator for ProfileWorkflowsEnumerator {
        async fn enumerate_workflow_commands(&self) -> Result<Vec<WorkflowCommand>, WorkflowError> {
            Ok(vec![])
        }
    }

    fn build_profile_view_model() -> ViewModel {
        let workspace_files: Arc<dyn WorkspaceFilesEnumerator> = Arc::new(ProfileFilesEnumerator);
        let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
            Arc::new(ProfileWorkflowsEnumerator);
        let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> =
            Arc::new(NoopWorkspaceTermsEnumerator);
        let task_manager = NoopTaskManager::new();
        let repositories_enumerator: Arc<dyn ah_core::RepositoriesEnumerator> =
            Arc::new(NoopRepositoriesEnumerator);
        let branches_enumerator: Arc<dyn ah_core::BranchesEnumerator> =
            Arc::new(NoopBranchesEnumerator);
        let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> =
            Arc::new(ah_core::agent_catalog::MockAgentsEnumerator::new(
                ah_core::agent_catalog::RemoteAgentCatalog::default_catalog(),
            ));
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

        let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
        vm.available_models = catalog.agents.into_iter().map(|m| m.to_agent_choice()).collect();
        vm
    }

    fn make_profile_task_cards(
        count: usize,
        activity_per_card: usize,
    ) -> Vec<Arc<Mutex<TaskExecutionViewModel>>> {
        (0..count)
            .map(|i| {
                let agent_choice = AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Codex,
                        version: "latest".into(),
                    },
                    model: "gpt-5".into(),
                    count: 1,
                    settings: HashMap::new(),
                    display_name: Some("GPT-5".into()),
                    acp_stdio_launch_command: None,
                };
                let mut activity_entries = Vec::with_capacity(activity_per_card);
                for j in 0..activity_per_card {
                    activity_entries.push(match j % 3 {
                        0 => AgentActivityRow::AgentThought {
                            thought: format!("Analyzing module {j} for task {i}"),
                        },
                        1 => AgentActivityRow::ToolUse {
                            tool_name: "sed".into(),
                            tool_execution_id: format!("exec-{i}-{j}"),
                            last_line: Some(format!("editing file_{j}.rs")),
                            completed: j % 2 == 0,
                            status: if j % 2 == 0 {
                                ToolStatus::Completed
                            } else {
                                ToolStatus::Started
                            },
                            pipeline: None,
                            start_time: Instant::now(),
                            end_time: None,
                        },
                        _ => AgentActivityRow::AgentEdit {
                            file_path: format!("src/module_{j}.rs"),
                            lines_added: j + 1,
                            lines_removed: j.saturating_sub(1),
                            description: Some(format!("refactor module {j}")),
                        },
                    });
                }
                let task = TaskExecution {
                    id: format!("task-{i:04}"),
                    repository: "test-repo".into(),
                    branch: "main".into(),
                    agents: vec![agent_choice.clone()],
                    state: TaskState::Running,
                    timestamp: "2026-01-01T00:00:00Z".into(),
                    activity: vec![],
                    delivery_status: vec![],
                    working_dir: None,
                };
                let metadata = TaskMetadataViewModel {
                    repository: task.repository.clone(),
                    branch: task.branch.clone(),
                    models: vec![agent_choice],
                    state: TaskState::Running,
                    timestamp: "00:00".into(),
                    delivery_indicators: String::new(),
                };
                let height = (3 + activity_entries.len() + 1).min(20) as u16;
                Arc::new(Mutex::new(TaskExecutionViewModel {
                    id: task.id.clone(),
                    task,
                    title: format!("Task {i} — dhat profile"),
                    metadata,
                    info: Default::default(),
                    height,
                    card_type: TaskCardType::Active {
                        activity_entries,
                        pause_delete_buttons: "Pause | Delete".into(),
                    },
                    recent_output: vec![],
                    arena: None,
                    launch_command: None,
                    focus_element: TaskExecutionFocusState::None,
                    needs_redraw: false,
                    show_logs: false,
                    arena_originated: false,
                    battle_complete: false,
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

    /// Entry point: renders `num_frames` frames and writes `dhat-heap.json`.
    pub fn run() {
        use ah_tui::theme::Theme;
        use ah_tui::view::{HitTestRegistry, ViewCache, render};
        use ah_tui::view_model::task_execution::TaskCardType;
        use ah_tui::view_model::{AgentActivityRow, MouseAction};
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let _profiler = dhat::Profiler::new_heap();

        let (width, height) = (160, 40);
        let num_frames = 100;
        let theme = Theme::default();

        let mut vm = build_profile_view_model();
        vm.task_cards = make_profile_task_cards(4, 3);

        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        let mut cache = ViewCache::default();
        let mut hits = HitTestRegistry::<MouseAction>::new();

        eprintln!(
            "DHAT profiling: rendering {num_frames} frames at {width}x{height} with {} cards",
            vm.task_cards.len()
        );

        for frame in 0..num_frames {
            if frame > 0 {
                for card in &vm.task_cards {
                    let mut card = card.lock().unwrap();
                    if let TaskCardType::Active {
                        ref mut activity_entries,
                        ..
                    } = card.card_type
                    {
                        if let Some(entry) = activity_entries.first_mut() {
                            *entry = AgentActivityRow::AgentThought {
                                thought: format!("Frame {frame}: processing step {}", frame % 10),
                            };
                        }
                    }
                }
            }

            terminal
                .draw(|f| render(f, &mut vm, &mut cache, &mut hits, &theme))
                .expect("render");
        }

        eprintln!("DHAT profiling complete. Output: dhat-heap.json");
    }
} // mod profiling

// ──────────────────────────────────────────────────────────────────────
// Main
// ──────────────────────────────────────────────────────────────────────

fn main() {
    #[cfg(not(feature = "dhat-heap"))]
    {
        eprintln!("Error: this binary must be compiled with --features dhat-heap");
        eprintln!("Usage: cargo run -p ah-tui --bin dhat_profile --features dhat-heap --release");
        std::process::exit(1);
    }

    #[cfg(feature = "dhat-heap")]
    profiling::run();
}
