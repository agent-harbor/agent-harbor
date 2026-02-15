// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Criterion benchmarks for the TUI rendering hot path.
//!
//! These benchmarks measure the core rendering pipeline to establish baselines
//! and detect regressions. They exercise the same code paths as the real event
//! loop: `ViewModel` setup → `render()` → terminal buffer diff.
//!
//! # Benchmark Groups
//!
//! 1. **`full_render`** — End-to-end `render()` timing across viewport sizes and card counts.
//! 2. **`multi_frame_diff`** — Persistent terminal differential rendering (frame 2+).
//! 3. **`text_processing`** — Individual hot-path text sanitization functions.
//! 4. **`event_to_render`** — Responsiveness: event handling + render as one unit.
//! 5. **`scaling`** — Card count regression curve (linear vs superlinear detection).
//!
//! # Running
//!
//! ```bash
//! just bench-tui                    # Run all TUI benchmarks
//! cargo bench -p ah-tui -- scaling  # Run only the scaling group
//! ```
//!
//! Results are written to `target/criterion/` with HTML reports.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ah_domain_types::{
    AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState, ToolStatus,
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
use ah_rest_mock_client::MockRestClient;
use ah_workflows::{
    WorkflowCommand, WorkflowCommandSource, WorkflowError, WorkspaceWorkflowsEnumerator,
};

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

// ──────────────────────────────────────────────────────────────────────
// Test helpers (replicated from tests/common.rs since benches can't
// import from the `tests/` directory)
// ──────────────────────────────────────────────────────────────────────

/// Simple test implementation of WorkspaceFilesEnumerator.
#[derive(Clone)]
struct BenchWorkspaceFilesEnumerator {
    files: Vec<String>,
}

#[async_trait::async_trait]
impl WorkspaceFilesEnumerator for BenchWorkspaceFilesEnumerator {
    async fn stream_repository_files(
        &self,
    ) -> Result<ah_core::FileStream, ah_core::RepositoryError> {
        let files = self
            .files
            .clone()
            .into_iter()
            .map(|path| ah_core::RepositoryFile {
                path,
                detail: Some("Bench file".to_string()),
            })
            .collect::<Vec<_>>();
        let stream = futures::stream::iter(files.into_iter().map(Ok));
        Ok(Box::pin(stream))
    }
}

/// Simple test implementation of WorkspaceWorkflowsEnumerator.
#[derive(Clone)]
struct BenchWorkspaceWorkflowsEnumerator;

#[async_trait::async_trait]
impl WorkspaceWorkflowsEnumerator for BenchWorkspaceWorkflowsEnumerator {
    async fn enumerate_workflow_commands(&self) -> Result<Vec<WorkflowCommand>, WorkflowError> {
        Ok(vec![WorkflowCommand {
            name: "bench-workflow".to_string(),
            source: WorkflowCommandSource::Script(std::path::PathBuf::from("bench.sh")),
            description: Some("Benchmark workflow".to_string()),
        }])
    }
}

#[derive(Clone)]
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

/// Build a ViewModel with mock dependencies for benchmarking.
///
/// Mirrors `tests/common.rs::build_view_model()` but avoids the `tests/`
/// import restriction for bench targets.
fn build_bench_view_model() -> ViewModel {
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(BenchWorkspaceFilesEnumerator {
            files: vec!["src/main.rs".to_string(), "Cargo.toml".to_string()],
        });
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(BenchWorkspaceWorkflowsEnumerator);
    let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(NoopWorkspaceTermsEnumerator);
    let task_manager = Arc::new(MockRestClient::new());
    let mock_client = MockRestClient::new();
    let repositories_enumerator: Arc<dyn ah_core::RepositoriesEnumerator> = Arc::new(
        ah_core::RemoteRepositoriesEnumerator::new(mock_client.clone(), "http://bench".to_string()),
    );
    let branches_enumerator: Arc<dyn ah_core::BranchesEnumerator> = Arc::new(
        ah_core::RemoteBranchesEnumerator::new(mock_client, "http://bench".to_string()),
    );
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
    vm.available_models =
        catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

    vm
}

/// Create task cards with realistic activity entries for benchmarking.
///
/// Mirrors `tests/common.rs::make_task_cards_with_activity()`.
fn make_bench_task_cards(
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
                        start_time: Instant::now(),
                        end_time: None,
                    },
                    _ => AgentActivityRow::AgentEdit {
                        file_path: format!("src/module_{j}.rs"),
                        lines_added: j + 1,
                        lines_removed: j.saturating_sub(1),
                        description: Some(format!("refactor module {j}")),
                    },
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

            let height = (3 + activity_entries.len() + 1).min(20) as u16;

            Arc::new(Mutex::new(TaskExecutionViewModel {
                id: task.id.clone(),
                task,
                title: format!("Task {} — bench activity", i),
                metadata,
                info: Default::default(),
                height,
                card_type: TaskCardType::Active {
                    activity_entries,
                    pause_delete_buttons: "Pause | Delete".to_string(),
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

/// Render the dashboard into a buffer with a persistent cache (matches real event loop).
fn render_with_cache(
    vm: &mut ViewModel,
    width: u16,
    height: u16,
    theme: &Theme,
    cache: &mut ViewCache,
) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let mut hits = HitTestRegistry::<MouseAction>::new();
    terminal.draw(|f| render(f, vm, cache, &mut hits, theme)).expect("render");
    terminal.backend().buffer().clone()
}

/// Standard viewport dimensions for benchmarks (subset of DASHBOARD_VIEWPORTS).
const BENCH_VIEWPORTS: &[(u16, u16)] = &[
    (80, 24),  // minimal
    (120, 32), // medium
    (160, 40), // common 1080p tmux split
    (188, 45), // full 4K tmux pane
];

// ──────────────────────────────────────────────────────────────────────
// Benchmark Group 1: Full Render
// ──────────────────────────────────────────────────────────────────────

/// End-to-end `render()` timing with varying card counts, activity counts,
/// and viewport sizes.
fn bench_full_render(c: &mut Criterion) {
    let mut group = c.benchmark_group("full_render");
    // Limit sample count for faster CI runs; Criterion still converges
    // with ~50 samples for microsecond-scale benchmarks.
    group.sample_size(50);

    let theme = Theme::default();
    let card_counts = [0, 1, 4, 8];
    let activity_counts = [0, 3, 6];

    for &cards in &card_counts {
        for &activity in &activity_counts {
            for &(w, h) in BENCH_VIEWPORTS {
                let id = BenchmarkId::new(
                    format!("cards={cards}_activity={activity}"),
                    format!("{w}x{h}"),
                );
                group.bench_with_input(
                    id,
                    &(cards, activity, w, h),
                    |b, &(cards, activity, w, h)| {
                        let mut vm = build_bench_view_model();
                        vm.task_cards = make_bench_task_cards(cards, activity);
                        let mut cache = ViewCache::default();

                        b.iter(|| {
                            render_with_cache(&mut vm, w, h, &theme, &mut cache);
                        });
                    },
                );
            }
        }
    }

    group.finish();
}

// ──────────────────────────────────────────────────────────────────────
// Benchmark Group 2: Multi-Frame Differential Rendering
// ──────────────────────────────────────────────────────────────────────

/// Measure the cost of the second+ frame when ratatui's cell diff is active.
///
/// The first `draw()` populates the terminal's "previous" buffer; subsequent
/// draws only re-send changed cells. This benchmark measures the steady-state
/// cost, which is what matters for the real event loop.
fn bench_multi_frame_diff(c: &mut Criterion) {
    let mut group = c.benchmark_group("multi_frame_diff");
    group.sample_size(50);

    let theme = Theme::default();

    for &(w, h) in BENCH_VIEWPORTS {
        let id = BenchmarkId::new("diff_frame", format!("{w}x{h}"));
        group.bench_with_input(id, &(w, h), |b, &(w, h)| {
            let mut vm = build_bench_view_model();
            vm.task_cards = make_bench_task_cards(4, 3);

            // Use a persistent terminal to exercise the buffer diff path.
            let mut terminal = Terminal::new(TestBackend::new(w, h)).expect("terminal");
            let mut cache = ViewCache::default();

            // First frame: cold start (populates the "previous" buffer).
            let mut hits = HitTestRegistry::<MouseAction>::new();
            terminal
                .draw(|f| render(f, &mut vm, &mut cache, &mut hits, &theme))
                .expect("first render");

            b.iter(|| {
                let mut hits = HitTestRegistry::<MouseAction>::new();
                terminal
                    .draw(|f| render(f, &mut vm, &mut cache, &mut hits, &theme))
                    .expect("diff render");
            });
        });
    }

    group.finish();
}

// ──────────────────────────────────────────────────────────────────────
// Benchmark Group 3: Text Processing
// ──────────────────────────────────────────────────────────────────────

/// Benchmark individual text sanitization functions that run on every activity
/// row in every frame.
fn bench_text_processing(c: &mut Criterion) {
    let mut group = c.benchmark_group("text_processing");

    // Clean text (no escape sequences) — common fast path
    let clean_text = "Analyzing the authentication module for security vulnerabilities and edge cases in the login flow";

    // ANSI-heavy text (typical git diff / shell output captured as agent activity)
    let ansi_text = "\x1b[1;32m+Added line\x1b[0m \x1b[31m-Removed\x1b[0m \x1b]0;title\x07 \x1b[1mBold \x1b[4munderline\x1b[0m normal \x1b[38;5;196mextended color\x1b[0m end";

    // Long text that triggers truncation
    let long_text = "A".repeat(500);

    group.bench_function("sanitize_display_text/clean", |b| {
        b.iter(|| ah_tui::view::text_utils::sanitize_display_text(clean_text, None));
    });

    group.bench_function("sanitize_display_text/ansi_heavy", |b| {
        b.iter(|| ah_tui::view::text_utils::sanitize_display_text(ansi_text, None));
    });

    group.bench_function("sanitize_display_text/truncate_50", |b| {
        b.iter(|| ah_tui::view::text_utils::sanitize_display_text(&long_text, Some(50)));
    });

    group.bench_function("sanitize_single_line/clean", |b| {
        b.iter(|| ah_tui::view::text_utils::sanitize_single_line(clean_text, None));
    });

    group.bench_function("sanitize_single_line/ansi_heavy", |b| {
        b.iter(|| ah_tui::view::text_utils::sanitize_single_line(ansi_text, None));
    });

    group.finish();
}

// ──────────────────────────────────────────────────────────────────────
// Benchmark Group 4: Event-to-Render Responsiveness
// ──────────────────────────────────────────────────────────────────────

/// Measure the full cycle: `handle_key_event()` + `render()`.
///
/// This represents the user-perceived latency from keypress to screen update.
fn bench_event_to_render(c: &mut Criterion) {
    let mut group = c.benchmark_group("event_to_render");
    group.sample_size(50);

    let theme = Theme::default();
    let (w, h) = (160, 40);

    // Scenario: character input in the task entry field
    group.bench_function("char_input", |b| {
        let mut vm = build_bench_view_model();
        vm.task_cards = make_bench_task_cards(4, 3);
        let mut cache = ViewCache::default();

        b.iter(|| {
            let key = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
            vm.handle_key_event(key);
            render_with_cache(&mut vm, w, h, &theme, &mut cache);
        });
    });

    // Scenario: Tab to cycle focus between task cards
    group.bench_function("tab_focus", |b| {
        let mut vm = build_bench_view_model();
        vm.task_cards = make_bench_task_cards(4, 3);
        let mut cache = ViewCache::default();

        b.iter(|| {
            let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
            vm.handle_key_event(key);
            render_with_cache(&mut vm, w, h, &theme, &mut cache);
        });
    });

    // Scenario: scroll with many cards
    group.bench_function("scroll_8_cards", |b| {
        let mut vm = build_bench_view_model();
        vm.task_cards = make_bench_task_cards(8, 6);
        let mut cache = ViewCache::default();

        b.iter(|| {
            let key = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
            vm.handle_key_event(key);
            render_with_cache(&mut vm, w, h, &theme, &mut cache);
        });
    });

    group.finish();
}

// ──────────────────────────────────────────────────────────────────────
// Benchmark Group 5: Scaling
// ──────────────────────────────────────────────────────────────────────

/// Measure render time as card count increases to detect superlinear scaling.
///
/// If render time grows faster than linearly with card count, it indicates
/// an O(n²) or worse algorithm in the rendering or layout path.
fn bench_scaling(c: &mut Criterion) {
    let mut group = c.benchmark_group("scaling");
    group.sample_size(30);

    let theme = Theme::default();
    let (w, h) = (160, 40);
    let card_counts = [1, 2, 4, 8, 16, 32];

    for &cards in &card_counts {
        let id = BenchmarkId::new("cards", cards);
        group.bench_with_input(id, &cards, |b, &cards| {
            let mut vm = build_bench_view_model();
            vm.task_cards = make_bench_task_cards(cards, 3);
            let mut cache = ViewCache::default();

            b.iter(|| {
                render_with_cache(&mut vm, w, h, &theme, &mut cache);
            });
        });
    }

    group.finish();
}

// ──────────────────────────────────────────────────────────────────────
// Criterion harness
// ──────────────────────────────────────────────────────────────────────

criterion_group!(
    benches,
    bench_full_render,
    bench_multi_frame_diff,
    bench_text_processing,
    bench_event_to_render,
    bench_scaling,
);
criterion_main!(benches);
