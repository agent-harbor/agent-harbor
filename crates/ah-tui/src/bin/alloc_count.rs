// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Profiling binaries intentionally write results to stdout/stderr — this is
// their primary output mechanism, not a logging concern.
#![allow(clippy::disallowed_methods)]

//! Allocation-counting binary for TUI rendering profiling.
//!
//! Wraps the global allocator with a lightweight counter that tracks the number
//! and total bytes of heap allocations per render frame. Prints a summary table
//! to stdout for quick regression detection.
//!
//! # Usage
//!
//! ```bash
//! just profile-tui-alloc
//! # Or manually:
//! cargo run -p ah-tui --bin alloc_count --release
//! ```
//!
//! # What It Measures
//!
//! Each frame's allocation count and byte total, validating the TUI Rendering
//! Optimization Research document's estimate of 50–150 transient allocations
//! per frame. The first frame is typically more expensive (cold caches); frame
//! 2+ show the steady-state cost that the event loop pays on every tick.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ah_core::task_manager::{
    SaveDraftResult, SessionEvent, TaskLaunchCommand, TaskLaunchParams, TaskLaunchResult,
    TaskStopResult,
};
use ah_domain_types::{
    AgentChoice, AgentSoftware, AgentSoftwareBuild, Branch, Repository, TaskExecution, TaskInfo,
    TaskState, ToolStatus,
};
use ah_tui::Settings;
use ah_tui::theme::Theme;
use ah_tui::tui_config::TuiConfig;
use ah_tui::view::{HitTestRegistry, ViewCache, render};
use ah_tui::view_model::task_execution::{
    TaskCardType, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{AgentActivityRow, MouseAction, TaskExecutionFocusState, ViewModel};

use ah_core::{LookupOutcome, WorkspaceFilesEnumerator, WorkspaceTermsEnumerator};
use ah_workflows::{WorkflowCommand, WorkflowError, WorkspaceWorkflowsEnumerator};

use ratatui::Terminal;
use ratatui::backend::TestBackend;

// ──────────────────────────────────────────────────────────────────────
// Counting allocator
// ──────────────────────────────────────────────────────────────────────

/// A transparent allocator wrapper that counts allocations and bytes while
/// the `COUNTING` flag is set to `true`. Delegates all actual allocation
/// to the system allocator.
struct CountingAllocator;

/// Whether allocation counting is currently active.
static COUNTING: AtomicBool = AtomicBool::new(false);
/// Number of allocations since last reset.
static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
/// Total bytes allocated since last reset.
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        // SAFETY: Delegates to the system allocator with the same layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Delegates to the system allocator with the same pointer and layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

/// Reset counters and start counting.
fn start_counting() {
    ALLOC_COUNT.store(0, Ordering::Relaxed);
    ALLOC_BYTES.store(0, Ordering::Relaxed);
    COUNTING.store(true, Ordering::Relaxed);
}

/// Stop counting and return (alloc_count, alloc_bytes).
fn stop_counting() -> (u64, u64) {
    COUNTING.store(false, Ordering::Relaxed);
    (
        ALLOC_COUNT.load(Ordering::Relaxed),
        ALLOC_BYTES.load(Ordering::Relaxed),
    )
}

// ──────────────────────────────────────────────────────────────────────
// Minimal no-op implementations for profiling
// (Binaries cannot access dev-dependencies like ah-rest-mock-client)
// ──────────────────────────────────────────────────────────────────────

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
        "noop-alloc-count"
    }
    fn launch_commands(&self, _params: &TaskLaunchParams) -> Vec<TaskLaunchCommand> {
        vec![]
    }
}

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
struct AllocFilesEnumerator;

#[async_trait::async_trait]
impl WorkspaceFilesEnumerator for AllocFilesEnumerator {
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
struct AllocWorkflowsEnumerator;

#[async_trait::async_trait]
impl WorkspaceWorkflowsEnumerator for AllocWorkflowsEnumerator {
    async fn enumerate_workflow_commands(&self) -> Result<Vec<WorkflowCommand>, WorkflowError> {
        Ok(vec![])
    }
}

fn build_alloc_view_model() -> ViewModel {
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> = Arc::new(AllocFilesEnumerator);
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(AllocWorkflowsEnumerator);
    let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(NoopWorkspaceTermsEnumerator);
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

fn make_alloc_task_cards(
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
                title: format!("Task {i} — alloc count"),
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

// ──────────────────────────────────────────────────────────────────────
// Main
// ──────────────────────────────────────────────────────────────────────

/// Frame measurement configuration.
struct FrameConfig {
    label: &'static str,
    cards: usize,
    activity: usize,
    viewport: (u16, u16),
    num_frames: usize,
}

fn main() {
    let configs = [
        FrameConfig {
            label: "empty",
            cards: 0,
            activity: 0,
            viewport: (160, 40),
            num_frames: 10,
        },
        FrameConfig {
            label: "1 card",
            cards: 1,
            activity: 3,
            viewport: (160, 40),
            num_frames: 10,
        },
        FrameConfig {
            label: "4 cards",
            cards: 4,
            activity: 3,
            viewport: (160, 40),
            num_frames: 10,
        },
        FrameConfig {
            label: "8 cards",
            cards: 8,
            activity: 6,
            viewport: (160, 40),
            num_frames: 10,
        },
        FrameConfig {
            label: "4K pane",
            cards: 4,
            activity: 3,
            viewport: (188, 45),
            num_frames: 10,
        },
        FrameConfig {
            label: "minimal",
            cards: 4,
            activity: 3,
            viewport: (80, 24),
            num_frames: 10,
        },
    ];

    println!(
        "{:<12} {:>6} {:>5} {:>9} {:>10} {:>10} {:>10}",
        "Config", "Frame", "Cards", "Viewport", "Allocs", "Bytes", "Note"
    );
    println!("{}", "-".repeat(75));

    for config in &configs {
        let (w, h) = config.viewport;

        let mut vm = build_alloc_view_model();
        vm.task_cards = make_alloc_task_cards(config.cards, config.activity);

        let mut terminal = Terminal::new(TestBackend::new(w, h)).expect("terminal");
        let mut cache = ViewCache::default();
        let mut hits = HitTestRegistry::<MouseAction>::new();

        for frame in 0..config.num_frames {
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
                                thought: format!("Frame {frame}: step {}", frame % 10),
                            };
                        }
                    }
                }
            }

            start_counting();
            terminal
                .draw(|f| render(f, &mut vm, &mut cache, &mut hits, &Theme::default()))
                .expect("render");
            let (allocs, bytes) = stop_counting();

            let note = if frame == 0 { "cold start" } else { "diff" };
            println!(
                "{:<12} {:>6} {:>5} {:>4}x{:<4} {:>10} {:>10} {:>10}",
                config.label, frame, config.cards, w, h, allocs, bytes, note
            );
        }

        println!();
    }
}
