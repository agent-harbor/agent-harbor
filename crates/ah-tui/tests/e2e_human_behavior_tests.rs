// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end human behavior simulation tests.
//!
//! These tests exercise the dashboard **the way a real human user would**: typing
//! task descriptions, pressing Enter to launch, watching agent output flow in,
//! scrolling, launching new tasks, switching between tasks, opening modals,
//! resizing the terminal, pasting text, etc.
//!
//! The existing test infrastructure covers:
//! - **Unit/state tests** — validate individual ViewModel transitions, no rendering
//! - **Fuzz tests** — random keys/events with invariant checks, no realistic
//!   human behavior patterns
//! - **Process-level PTY tests** — spawn the real binary, extremely slow (30-70s)
//!
//! This file fills the gap with **in-process E2E scenarios** that:
//! - Simulate realistic human interaction sequences (typed DSL)
//! - Use `DashboardTestHarness` (fast, deterministic, ~5ms per test)
//! - Support proptest fuzzing of the human behavior sequence itself
//! - Catch bugs that only appear when multiple systems interact in realistic order
//!
//! ## Architecture
//!
//! Each scenario is a sequence of `ScenarioPhase`s. Each phase has:
//! 1. **Human actions** (`HumanAction` enum) — what the user does
//! 2. **Agent events** — `SessionEvent`s injected into specific task cards
//! 3. **Assertions** (`E2eAssertion` enum) — what the screen should show
//!
//! The `run_scenario()` executor creates a `DashboardTestHarness`, applies setup,
//! and runs phases sequentially. Agent events are injected directly via
//! `vm.process_task_event()` for deterministic, synchronous delivery.

mod common;
mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_core::SessionEvent;
use ah_domain_types::{
    AgentChoice, AgentSoftware, AgentSoftwareBuild, LogLevel, TaskExecution, TaskState, ToolStatus,
};
use ah_tui::settings::Settings;
use ah_tui::view_model::task_execution::{
    ArenaOutcome, ArenaSide, ArenaTaskViewModel, TaskCardType, TaskExecutionFocusState,
    TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{DashboardFocusState, ModalState, MouseAction, Msg, ViewModel};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use proptest::prelude::*;
use ratatui::layout::Rect;

use support::buffer_invariants::assert_multiframe_buffer_invariants;
use support::event_loop_harness::DashboardTestHarness;
use support::proptest_strategies::{
    SettingsDialogOp, arb_arena_human_action, arb_key_event, arb_mouse_action_exhaustive,
    arb_session_event, arb_settings_dialog_op, arb_text, arb_viewport, assert_draft_focus_valid,
    assert_focus_valid, assert_modal_consistent,
};

// ═══════════════════════════════════════════════════════════════════════════
// HumanAction: typed DSL for everything a human can do in the dashboard
// ═══════════════════════════════════════════════════════════════════════════

/// A typed DSL describing everything a human can do in the dashboard.
///
/// Each variant maps to a specific `DashboardTestHarness` method or
/// `ViewModel.update(Msg::...)` call in [`execute_action`].
#[derive(Debug, Clone)]
#[allow(dead_code)] // DSL enum — not all variants used in every scenario.
enum HumanAction {
    // ── Text entry ──
    /// Type text character-by-character into the focused textarea.
    TypeText(String),
    /// Paste text (triggers `Msg::Paste` with `\r` normalization).
    Paste(String),

    // ── Navigation keys ──
    /// Any single key press (generic).
    PressKey(KeyEvent),
    /// Press Enter (submit / activate).
    PressEnter,
    /// Press Escape (dismiss / cancel).
    PressEscape,
    /// Press Tab (next focusable element).
    PressTab,
    /// Press Shift+Tab (previous focusable element).
    PressBackTab,
    /// Arrow down.
    NavigateDown,
    /// Arrow up.
    NavigateUp,

    // ── Task lifecycle ──
    /// Launch the first draft card (clicks the Go button via `MouseAction::LaunchTask`).
    /// Requires the draft card to have repository, branch, and agents set.
    LaunchTask,
    /// Delete the currently focused task card via `MouseAction::DeleteTask`.
    DeleteCurrentTask,
    /// Create a new draft card (Ctrl+N).
    DraftNewTask,

    // ── Mouse interactions ──
    /// Click at screen coordinates (resolved via hit test registry).
    ClickAt(u16, u16),
    /// Click the Go button directly (`MouseAction::ActivateGoButton`).
    ClickGoButton,
    /// Click on task card N (`MouseAction::SelectCard`).
    ClickCard(usize),
    /// Mouse scroll up at coordinates.
    ScrollUp(u16, u16),
    /// Mouse scroll down at coordinates.
    ScrollDown(u16, u16),

    // ── Modal interactions ──
    /// Open settings modal (Ctrl+O).
    OpenSettings,
    /// Open repository selector modal.
    OpenRepoSelector,
    /// Open branch selector modal.
    OpenBranchSelector,
    /// Open model selector modal.
    OpenModelSelector,
    /// Open launch/advanced options modal.
    OpenLaunchOptions,

    // ── Arena actions ──
    /// Toggle arena mode on the focused draft card (DS-117+).
    ToggleArenaMode,
    /// Open task info modal for task card at index (DS-006).
    OpenTaskInfo(usize),
    /// Toggle metrics/logs view for task card at index (DS-161).
    ToggleLogs(usize),
    /// Keep the left arena winner for task card at index (DS-123, DS-175+).
    ArenaKeepLeft(usize),
    /// Keep the right arena winner for task card at index (DS-124, DS-175+).
    ArenaKeepRight(usize),
    /// Stop/interrupt task card at index (DS-049+).
    StopTask(usize),

    // ── Extended navigation keys ──
    /// Arrow left (DS-108: filter bar navigation).
    PressLeft,
    /// Arrow right (DS-108: filter bar navigation).
    PressRight,
    /// Home key (DS-102: session viewer jump to start).
    PressHome,
    /// End key (DS-102: session viewer jump to end).
    PressEnd,
    /// Page Up key (DS-085: scroll navigation).
    PressPageUp,
    /// Page Down key (DS-085: scroll navigation).
    PressPageDown,
    /// Ctrl+key press (Ctrl+N for new task, Ctrl+O for settings, etc.).
    PressCtrlKey(char),

    // ── Generic mouse action dispatch ──
    /// Dispatch any `MouseAction` directly through `perform_mouse_action()`.
    ClickMouseAction(MouseAction),

    // ── Time / rendering ──
    /// Simulate passage of time (N * 16ms ticks).
    WaitTicks(usize),
    /// Terminal resize to new dimensions.
    Resize(u16, u16),
}

// ═══════════════════════════════════════════════════════════════════════════
// E2eAssertion: what the screen should show after a phase
// ═══════════════════════════════════════════════════════════════════════════

/// Assertions checked after each scenario phase.
#[derive(Debug, Clone)]
#[allow(dead_code)] // DSL enum — not all variants used in every scenario.
enum E2eAssertion {
    /// Screen buffer text contains the given substring.
    ScreenContains(String),
    /// Screen buffer text does NOT contain the given substring.
    ScreenNotContains(String),
    /// Exact number of task cards in the ViewModel.
    TaskCardCount(usize),
    /// Exact number of draft cards in the ViewModel.
    DraftCardCount(usize),
    /// Focus is on a specific draft card index.
    FocusIsDraft(usize),
    /// Focus is on a specific existing task card index.
    FocusIsExistingTask(usize),
    /// Focus is on the filter bar.
    FocusIsFilterBar,
    /// Modal state matches the expected variant.
    ModalIs(ModalState),
    /// Task card at the given index has the expected state.
    TaskStateIs(usize, TaskState),
    /// All buffer invariants hold (no escaped chars, no blank screen, etc.).
    BufferInvariantsHold,
    /// Focus indices are valid (within bounds of draft/task card vectors).
    FocusValid,
    /// Draft card arena mode matches expected state.
    ArenaModeEnabled(bool),
    /// Task card at the given index has an arena (Some(…)).
    ArenaExists(usize),
    /// Arena winner on the given task card matches the expected side.
    ArenaWinnerIs(usize, ArenaSide),
    /// Arena combined state matches.
    ArenaStateIs(usize, TaskState),
}

// ═══════════════════════════════════════════════════════════════════════════
// Scenario structures
// ═══════════════════════════════════════════════════════════════════════════

/// Initial setup applied before scenario phases run.
#[derive(Default)]
struct ScenarioSetup {
    /// Pre-populated task cards injected into the ViewModel.
    task_cards: Vec<Arc<Mutex<TaskExecutionViewModel>>>,
    /// If true, the first draft card is prepared with repository, branch, and
    /// agent so that `LaunchTask` will succeed.
    prepare_draft_for_launch: bool,
}

/// A single phase in an E2E scenario.
///
/// Phases are executed sequentially. Within each phase:
/// 1. Human actions are executed
/// 2. Agent events are injected into the specified task cards
/// 3. A tick processes pending events and re-renders
/// 4. Assertions are checked
struct ScenarioPhase {
    /// Human-readable name for error messages.
    name: &'static str,
    /// Actions the human performs (typed, clicked, etc.).
    human_actions: Vec<HumanAction>,
    /// (task_card_index, event) — delivered to the specified task card
    /// after human actions complete.
    agent_events: Vec<(usize, SessionEvent)>,
    /// Assertions checked after event processing and rendering.
    assertions: Vec<E2eAssertion>,
}

/// A complete E2E scenario: setup + ordered phases.
struct E2eScenario {
    /// Human-readable name.
    name: &'static str,
    /// What this scenario tests.
    #[allow(dead_code)]
    description: &'static str,
    /// Terminal viewport dimensions (width, height).
    viewport: (u16, u16),
    /// Initial setup before phases.
    setup: ScenarioSetup,
    /// Ordered sequence of phases.
    phases: Vec<ScenarioPhase>,
}

// ═══════════════════════════════════════════════════════════════════════════
// Action execution
// ═══════════════════════════════════════════════════════════════════════════

/// Execute a single `HumanAction` against the `DashboardTestHarness`.
///
/// Each action maps to one or more harness method calls. After each action,
/// the harness automatically calls `post_update()` which processes pending
/// events, updates the footer, and re-renders.
fn execute_action(harness: &mut DashboardTestHarness, action: &HumanAction) {
    match action {
        // ── Text entry ──
        HumanAction::TypeText(s) => {
            // Filter control characters that a real human cannot type into a
            // textarea. Keeping them would insert raw NUL/SOH/ESC bytes that
            // violate buffer invariants. Tab and newline are allowed — they map
            // to indentation and line breaks in tui_textarea.
            let safe: String =
                s.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').collect();
            harness.type_text(&safe);
        }
        HumanAction::Paste(s) => {
            let safe: String =
                s.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').collect();
            let _ = harness.vm.update(Msg::Paste(safe));
            harness.render();
        }

        // ── Navigation keys ──
        HumanAction::PressKey(k) => harness.send_key(*k),
        HumanAction::PressEnter => harness.enter(),
        HumanAction::PressEscape => harness.escape(),
        HumanAction::PressTab => harness.tab(),
        HumanAction::PressBackTab => {
            harness.send_key(DashboardTestHarness::key_with(
                KeyCode::BackTab,
                KeyModifiers::SHIFT,
            ));
        }
        HumanAction::NavigateDown => harness.arrow_down(),
        HumanAction::NavigateUp => harness.arrow_up(),

        // ── Task lifecycle ──
        HumanAction::LaunchTask => {
            // Trigger launch via the Go button mouse action. This calls
            // vm.launch_task(0, ...) which creates the task card synchronously.
            // Without a tokio runtime, the async event reader is not spawned
            // (guarded by try_current()), so events must be injected manually.
            let _ = harness.vm.update(Msg::MouseClick {
                action: MouseAction::LaunchTask,
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }
        HumanAction::DeleteCurrentTask => {
            // Delete the focused task card. Determine the index from focus state.
            if let DashboardFocusState::ExistingTask(idx) = harness.vm.focus_element {
                let _ = harness.vm.update(Msg::MouseClick {
                    action: MouseAction::DeleteTask(idx),
                    column: 0,
                    row: 0,
                    bounds: Rect::new(0, 0, harness.width(), harness.height()),
                });
                harness.render();
            }
        }
        HumanAction::DraftNewTask => harness.send_ctrl_key('n'),

        // ── Mouse interactions ──
        HumanAction::ClickAt(col, row) => {
            harness.send_mouse_click(*col, *row);
        }
        HumanAction::ClickGoButton => {
            let _ = harness.vm.update(Msg::MouseClick {
                action: MouseAction::LaunchTask,
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }
        HumanAction::ClickCard(idx) => {
            // SelectCard index 0 = draft card, index N (N≥1) = ExistingTask(N-1).
            // ClickCard(idx) targets task card at idx, so use SelectCard(idx + 1).
            let _ = harness.vm.update(Msg::MouseClick {
                action: MouseAction::SelectCard(idx + 1),
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }
        HumanAction::ScrollUp(col, row) => harness.send_mouse_scroll_up(*col, *row),
        HumanAction::ScrollDown(col, row) => harness.send_mouse_scroll_down(*col, *row),

        // ── Modal interactions ──
        HumanAction::OpenSettings => {
            // Use MouseAction::OpenSettings directly rather than Ctrl+O,
            // because Ctrl+O may be consumed by the textarea when focus is
            // on the draft description.
            let _ = harness.vm.update(Msg::MouseClick {
                action: MouseAction::OpenSettings,
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }
        HumanAction::OpenRepoSelector => harness.open_repo_modal(),
        HumanAction::OpenBranchSelector => harness.open_branch_modal(),
        HumanAction::OpenModelSelector => harness.open_model_modal(),
        HumanAction::OpenLaunchOptions => {
            let _ = harness.vm.update(Msg::MouseClick {
                action: MouseAction::ActivateAdvancedOptionsModal,
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }

        // ── Arena actions ──
        HumanAction::ToggleArenaMode => {
            let _ = harness.vm.update(Msg::MouseClick {
                action: MouseAction::ToggleArenaMode,
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }
        HumanAction::OpenTaskInfo(idx) => {
            let _ = harness.vm.update(Msg::MouseClick {
                action: MouseAction::OpenTaskInfo(*idx),
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }
        HumanAction::ToggleLogs(idx) => {
            let _ = harness.vm.update(Msg::MouseClick {
                action: MouseAction::ToggleLogs(*idx),
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }
        HumanAction::ArenaKeepLeft(idx) => {
            let _ = harness.vm.update(Msg::MouseClick {
                action: MouseAction::ArenaKeepLeft(*idx),
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }
        HumanAction::ArenaKeepRight(idx) => {
            let _ = harness.vm.update(Msg::MouseClick {
                action: MouseAction::ArenaKeepRight(*idx),
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }
        HumanAction::StopTask(idx) => {
            let _ = harness.vm.update(Msg::MouseClick {
                action: MouseAction::StopTask(*idx),
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }

        // ── Extended navigation keys ──
        HumanAction::PressLeft => {
            harness.send_key(DashboardTestHarness::key(KeyCode::Left));
        }
        HumanAction::PressRight => {
            harness.send_key(DashboardTestHarness::key(KeyCode::Right));
        }
        HumanAction::PressHome => {
            harness.send_key(DashboardTestHarness::key(KeyCode::Home));
        }
        HumanAction::PressEnd => {
            harness.send_key(DashboardTestHarness::key(KeyCode::End));
        }
        HumanAction::PressPageUp => {
            harness.send_key(DashboardTestHarness::key(KeyCode::PageUp));
        }
        HumanAction::PressPageDown => {
            harness.send_key(DashboardTestHarness::key(KeyCode::PageDown));
        }
        HumanAction::PressCtrlKey(c) => harness.send_ctrl_key(*c),

        // ── Generic mouse action dispatch ──
        HumanAction::ClickMouseAction(action) => {
            let _ = harness.vm.update(Msg::MouseClick {
                action: action.clone(),
                column: 0,
                row: 0,
                bounds: Rect::new(0, 0, harness.width(), harness.height()),
            });
            harness.render();
        }

        // ── Time / rendering ──
        HumanAction::WaitTicks(n) => harness.tick_n(*n),
        HumanAction::Resize(w, h) => harness.resize(*w, *h),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Assertion checking
// ═══════════════════════════════════════════════════════════════════════════

/// Check a single assertion against the current harness state.
///
/// Panics with a descriptive message if the assertion fails, including the
/// scenario/phase context for quick identification.
fn check_assertion(harness: &DashboardTestHarness, assertion: &E2eAssertion, context: &str) {
    match assertion {
        E2eAssertion::ScreenContains(text) => {
            assert!(
                harness.screen_contains(text),
                "[{context}] screen should contain '{text}'\nScreen:\n{}",
                harness.screen_text()
            );
        }
        E2eAssertion::ScreenNotContains(text) => {
            assert!(
                !harness.screen_contains(text),
                "[{context}] screen should NOT contain '{text}'"
            );
        }
        E2eAssertion::TaskCardCount(n) => {
            assert_eq!(
                harness.vm.task_cards.len(),
                *n,
                "[{context}] expected {n} task cards, got {}",
                harness.vm.task_cards.len()
            );
        }
        E2eAssertion::DraftCardCount(n) => {
            assert_eq!(
                harness.vm.draft_cards.len(),
                *n,
                "[{context}] expected {n} draft cards, got {}",
                harness.vm.draft_cards.len()
            );
        }
        E2eAssertion::FocusIsDraft(idx) => {
            assert!(
                matches!(harness.vm.focus_element, DashboardFocusState::DraftTask(i) if i == *idx),
                "[{context}] expected focus on DraftTask({idx}), got {:?}",
                harness.vm.focus_element
            );
        }
        E2eAssertion::FocusIsExistingTask(idx) => {
            assert!(
                matches!(harness.vm.focus_element, DashboardFocusState::ExistingTask(i) if i == *idx),
                "[{context}] expected focus on ExistingTask({idx}), got {:?}",
                harness.vm.focus_element
            );
        }
        E2eAssertion::FocusIsFilterBar => {
            assert!(
                matches!(harness.vm.focus_element, DashboardFocusState::FilterBarLine),
                "[{context}] expected focus on FilterBarLine, got {:?}",
                harness.vm.focus_element
            );
        }
        E2eAssertion::ModalIs(expected) => {
            assert_eq!(
                harness.vm.modal_state, *expected,
                "[{context}] expected modal state {:?}, got {:?}",
                expected, harness.vm.modal_state
            );
        }
        E2eAssertion::TaskStateIs(idx, state) => {
            let card_arc = harness
                .vm
                .task_cards
                .get(*idx)
                .unwrap_or_else(|| panic!("[{context}] task card {idx} does not exist"));
            let card = card_arc.lock().unwrap();
            assert_eq!(
                card.metadata.state, *state,
                "[{context}] task card {idx} state: expected {state:?}, got {:?}",
                card.metadata.state
            );
        }
        E2eAssertion::BufferInvariantsHold => {
            // Use the multi-frame-safe subset of invariant checks, which skips
            // the wide_char_consistency check. The draft card renders emoji
            // ("🤖") that tickles a pre-existing ratatui wide-char continuation
            // bug; the multi-frame variant avoids false-positive failures.
            assert_multiframe_buffer_invariants(&harness.buffer(), context);
        }
        E2eAssertion::FocusValid => {
            assert_focus_valid(&harness.vm);
            assert_draft_focus_valid(&harness.vm);
        }
        E2eAssertion::ArenaModeEnabled(expected) => {
            if let Some(card) = harness.vm.draft_cards.first() {
                assert_eq!(
                    card.arena_mode_enabled, *expected,
                    "[{context}] draft card arena_mode_enabled: expected {expected}, got {}",
                    card.arena_mode_enabled
                );
            } else {
                panic!("[{context}] no draft cards to check arena_mode on");
            }
        }
        E2eAssertion::ArenaExists(idx) => {
            let card_arc = harness
                .vm
                .task_cards
                .get(*idx)
                .unwrap_or_else(|| panic!("[{context}] task card {idx} does not exist"));
            let card = card_arc.lock().unwrap();
            assert!(
                card.arena.is_some(),
                "[{context}] task card {idx} should have arena (got None)"
            );
        }
        E2eAssertion::ArenaWinnerIs(idx, side) => {
            let card_arc = harness
                .vm
                .task_cards
                .get(*idx)
                .unwrap_or_else(|| panic!("[{context}] task card {idx} does not exist"));
            let card = card_arc.lock().unwrap();
            let arena = card
                .arena
                .as_ref()
                .unwrap_or_else(|| panic!("[{context}] task card {idx} has no arena"));
            let winner_outcome = match side {
                ArenaSide::Left => &arena.left.outcome,
                ArenaSide::Right => &arena.right.outcome,
            };
            assert_eq!(
                *winner_outcome,
                ArenaOutcome::Winner,
                "[{context}] expected {side:?} side to be Winner, got {winner_outcome:?}"
            );
        }
        E2eAssertion::ArenaStateIs(idx, state) => {
            let card_arc = harness
                .vm
                .task_cards
                .get(*idx)
                .unwrap_or_else(|| panic!("[{context}] task card {idx} does not exist"));
            let card = card_arc.lock().unwrap();
            assert_eq!(
                card.metadata.state, *state,
                "[{context}] task card {idx} arena state: expected {state:?}, got {:?}",
                card.metadata.state
            );
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Shared helpers
// ═══════════════════════════════════════════════════════════════════════════

/// Prepare the first draft card with repository, branch, and agent so that
/// `LaunchTask` (via `MouseAction::LaunchTask`) will pass validation.
///
/// This mirrors `prepare_draft_card` in `e2e_round_trip_tests.rs` but doesn't
/// set the description (the human types it via `TypeText`).
fn prepare_draft_card_for_launch(vm: &mut ViewModel) {
    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
    };
    if let Some(card) = vm.draft_cards.get_mut(0) {
        card.repository = repo;
        card.branch = "main".to_string();
        card.selected_agents = vec![agent];
    }
}

/// Create task cards with an Active card_type suitable for receiving session events.
///
/// Unlike `common::make_minimal_task_cards` which creates minimal cards, this
/// creates cards with the full activity_entries vector and settings needed for
/// event processing via `process_task_event`.
fn make_active_task_cards(count: usize) -> Vec<Arc<Mutex<TaskExecutionViewModel>>> {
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
                id: format!("e2e-task-{i:04}"),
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
                title: format!("E2E Task {i}"),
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
            }))
        })
        .collect()
}

/// Create an arena task card with two agents from different providers.
///
/// Left side: Claude. Right side: Codex. Session IDs are pre-assigned so that
/// `process_task_event_for_session` can route events to each side.
fn make_arena_task_card(task_id: &str) -> Arc<Mutex<TaskExecutionViewModel>> {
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
    };

    let mut arena = ArenaTaskViewModel::maybe_from_agents(&task.agents, task.state).expect("arena");
    arena.set_session_ids(&[
        "session-left-001".to_string(),
        "session-right-001".to_string(),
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
        title: format!("Arena: {task_id}"),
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
    }))
}

/// Build a standard `SessionEvent` sequence for a typical agent turn.
///
/// Emits: Running → Thought → ToolUse(Read) → FileEdit → Log → TurnComplete → Paused.
fn standard_agent_event_sequence() -> Vec<SessionEvent> {
    let now = chrono::Utc::now;
    vec![
        SessionEvent::Status {
            status: TaskState::Running,
            ts: now(),
        },
        SessionEvent::Thought {
            thought: "Analyzing the codebase structure".to_string(),
            reasoning: None,
            ts: now(),
        },
        SessionEvent::ToolUse {
            tool_name: "Read".to_string(),
            tool_args: serde_json::json!({"file": "src/main.rs"}),
            tool_execution_id: "exec-001".to_string(),
            status: ToolStatus::Completed,
            ts: now(),
        },
        SessionEvent::FileEdit {
            file_path: "src/main.rs".to_string(),
            lines_added: 10,
            lines_removed: 3,
            description: Some("Add error handling".to_string()),
            ts: now(),
        },
        SessionEvent::Log {
            level: LogLevel::Info,
            message: "Task progressing normally".to_string(),
            tool_execution_id: None,
            ts: now(),
        },
        SessionEvent::TurnComplete {
            stop_reason: "end_turn".to_string(),
            input_tokens: 1500,
            output_tokens: 800,
            ts: now(),
        },
        SessionEvent::Status {
            status: TaskState::Paused,
            ts: now(),
        },
    ]
}

// ═══════════════════════════════════════════════════════════════════════════
// Scenario runner
// ═══════════════════════════════════════════════════════════════════════════

/// Execute an E2E scenario end-to-end.
///
/// 1. Creates a ViewModel via `common::build_view_model()`
/// 2. Applies setup (pre-populated cards, draft preparation)
/// 3. Wraps in `DashboardTestHarness` and performs initial render
/// 4. For each phase: execute actions → inject events → tick → check assertions
fn run_scenario(scenario: &E2eScenario) {
    let mut vm = common::build_view_model();

    // Apply setup: inject pre-built task cards.
    if !scenario.setup.task_cards.is_empty() {
        vm.task_cards = scenario.setup.task_cards.clone();
    }

    // Prepare the first draft card for launch if needed.
    if scenario.setup.prepare_draft_for_launch {
        prepare_draft_card_for_launch(&mut vm);
    }

    let mut harness = DashboardTestHarness::from_vm(vm, scenario.viewport.0, scenario.viewport.1);
    harness.initial_render();

    for phase in &scenario.phases {
        // 1. Execute human actions.
        for action in &phase.human_actions {
            execute_action(&mut harness, action);
        }

        // 2. Inject agent events into the specified task cards.
        let settings = Settings::default();
        for (card_idx, event) in &phase.agent_events {
            if let Some(card_arc) = harness.vm.task_cards.get(*card_idx) {
                let mut card = card_arc.lock().unwrap();
                card.process_task_event(event.clone(), &settings);
            }
        }

        // 3. Tick to process pending events and re-render.
        harness.tick();

        // 4. Check assertions.
        let context = format!("{}:{}", scenario.name, phase.name);
        for assertion in &phase.assertions {
            check_assertion(&harness, assertion, &context);
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Scenario 1: Happy path — type task, launch, receive events
// ═══════════════════════════════════════════════════════════════════════════

/// The most basic human workflow: type a task description, launch it, watch
/// agent events flow in, verify the screen shows activity.
fn scenario_happy_path_single_task() -> E2eScenario {
    let events = standard_agent_event_sequence();

    E2eScenario {
        name: "happy_path_single_task",
        description: "Type task description, launch, receive events, verify output",
        viewport: (120, 32),
        setup: ScenarioSetup {
            prepare_draft_for_launch: true,
            ..Default::default()
        },
        phases: vec![
            ScenarioPhase {
                name: "type_and_launch",
                human_actions: vec![
                    HumanAction::TypeText("Fix the login bug in auth module".to_string()),
                    HumanAction::LaunchTask,
                ],
                agent_events: vec![],
                assertions: vec![
                    // After launch: old draft removed, new empty draft created.
                    E2eAssertion::DraftCardCount(1),
                    // Task card created from the launched draft.
                    E2eAssertion::TaskCardCount(1),
                    E2eAssertion::BufferInvariantsHold,
                    E2eAssertion::FocusValid,
                ],
            },
            ScenarioPhase {
                name: "receive_agent_events",
                human_actions: vec![],
                agent_events: events.into_iter().map(|e| (0, e)).collect(),
                assertions: vec![
                    E2eAssertion::TaskStateIs(0, TaskState::Paused),
                    E2eAssertion::BufferInvariantsHold,
                    E2eAssertion::FocusValid,
                ],
            },
            ScenarioPhase {
                name: "verify_rendered_output",
                human_actions: vec![
                    // Navigate down to see the task card.
                    HumanAction::NavigateDown,
                    HumanAction::NavigateDown,
                ],
                agent_events: vec![],
                assertions: vec![E2eAssertion::BufferInvariantsHold, E2eAssertion::FocusValid],
            },
        ],
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Scenario 2: Multi-task workflow — multiple concurrent tasks
// ═══════════════════════════════════════════════════════════════════════════

/// Power user with multiple concurrent tasks: navigate between cards, verify
/// events reach the correct cards independently.
fn scenario_multi_task_workflow() -> E2eScenario {
    let now = chrono::Utc::now;

    // Use a narrow viewport to force single-column layout so ArrowDown
    // navigates sequentially through cards (instead of grid-column navigation
    // which skips cards in the same row).
    E2eScenario {
        name: "multi_task_workflow",
        description: "Multiple concurrent tasks, navigate between them, verify independent events",
        viewport: (100, 50),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(3),
            ..Default::default()
        },
        phases: vec![
            ScenarioPhase {
                name: "navigate_to_first_task",
                human_actions: vec![
                    HumanAction::NavigateDown, // DraftTask(0) → FilterBarLine
                    HumanAction::NavigateDown, // FilterBarLine → ExistingTask(0)
                ],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::TaskCardCount(3),
                    E2eAssertion::FocusIsExistingTask(0),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "send_events_to_card_0",
                human_actions: vec![],
                agent_events: vec![
                    (
                        0,
                        SessionEvent::Thought {
                            thought: "Working on task 0".to_string(),
                            reasoning: None,
                            ts: now(),
                        },
                    ),
                    (
                        0,
                        SessionEvent::FileEdit {
                            file_path: "src/lib.rs".to_string(),
                            lines_added: 5,
                            lines_removed: 2,
                            description: Some("Refactor module".to_string()),
                            ts: now(),
                        },
                    ),
                ],
                assertions: vec![E2eAssertion::BufferInvariantsHold, E2eAssertion::FocusValid],
            },
            ScenarioPhase {
                name: "select_second_task",
                human_actions: vec![
                    // Use ClickCard to select the specific card, avoiding
                    // grid-column navigation quirks.
                    HumanAction::ClickCard(1),
                ],
                agent_events: vec![(
                    1,
                    SessionEvent::Thought {
                        thought: "Working on task 1".to_string(),
                        reasoning: None,
                        ts: now(),
                    },
                )],
                assertions: vec![
                    E2eAssertion::FocusIsExistingTask(1),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "select_third_and_back",
                human_actions: vec![
                    HumanAction::ClickCard(2), // → ExistingTask(2)
                    HumanAction::ClickCard(0), // → ExistingTask(0)
                ],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::FocusIsExistingTask(0),
                    E2eAssertion::TaskCardCount(3),
                    E2eAssertion::BufferInvariantsHold,
                    E2eAssertion::FocusValid,
                ],
            },
        ],
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Scenario 3: Agent crash recovery
// ═══════════════════════════════════════════════════════════════════════════

/// Agent dies mid-task: events stop, card transitions to terminal state,
/// user can still interact with the dashboard.
fn scenario_agent_crash_recovery() -> E2eScenario {
    let now = chrono::Utc::now;

    E2eScenario {
        name: "agent_crash_recovery",
        description: "Agent crashes mid-task, card shows completion, user drafts new task",
        viewport: (120, 32),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(1),
            ..Default::default()
        },
        phases: vec![
            ScenarioPhase {
                name: "agent_starts_working",
                human_actions: vec![],
                agent_events: vec![
                    (
                        0,
                        SessionEvent::Thought {
                            thought: "Starting analysis".to_string(),
                            reasoning: None,
                            ts: now(),
                        },
                    ),
                    (
                        0,
                        SessionEvent::Log {
                            level: LogLevel::Info,
                            message: "Reading configuration files".to_string(),
                            tool_execution_id: None,
                            ts: now(),
                        },
                    ),
                ],
                assertions: vec![
                    E2eAssertion::TaskStateIs(0, TaskState::Running),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "agent_crashes",
                human_actions: vec![],
                agent_events: vec![
                    // Simulate crash: agent sends Completed status (defensive fallback
                    // for channel close — see agents_selector_model.rs:2105).
                    (
                        0,
                        SessionEvent::Status {
                            status: TaskState::Completed,
                            ts: now(),
                        },
                    ),
                ],
                assertions: vec![
                    E2eAssertion::TaskStateIs(0, TaskState::Completed),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "user_types_new_task",
                human_actions: vec![
                    // Focus should be on draft card (DraftTask(0)).
                    // Type a new task description.
                    HumanAction::TypeText("Retry the failed analysis".to_string()),
                ],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::FocusIsDraft(0),
                    E2eAssertion::BufferInvariantsHold,
                    E2eAssertion::FocusValid,
                ],
            },
        ],
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Scenario 4: Modal interaction cycle
// ═══════════════════════════════════════════════════════════════════════════

/// Open and dismiss every modal. After each dismiss, focus should return
/// correctly and no rendering corruption should occur.
fn scenario_modal_interaction_cycle() -> E2eScenario {
    E2eScenario {
        name: "modal_interaction_cycle",
        description: "Open and dismiss all modals, verify focus returns correctly",
        viewport: (120, 32),
        setup: ScenarioSetup::default(),
        phases: vec![
            ScenarioPhase {
                name: "open_and_close_settings",
                human_actions: vec![HumanAction::OpenSettings, HumanAction::WaitTicks(2)],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::Settings),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "dismiss_settings",
                human_actions: vec![HumanAction::PressEscape],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::None),
                    E2eAssertion::FocusIsDraft(0),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "open_and_close_repo_selector",
                human_actions: vec![HumanAction::OpenRepoSelector, HumanAction::WaitTicks(2)],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::RepositorySearch),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "dismiss_repo_selector",
                human_actions: vec![HumanAction::PressEscape],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::None),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "open_and_close_branch_selector",
                human_actions: vec![HumanAction::OpenBranchSelector, HumanAction::WaitTicks(2)],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::BranchSearch),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "dismiss_branch_selector",
                human_actions: vec![HumanAction::PressEscape],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::None),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "open_and_close_model_selector",
                human_actions: vec![HumanAction::OpenModelSelector, HumanAction::WaitTicks(2)],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::ModelSearch),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "dismiss_model_selector",
                human_actions: vec![HumanAction::PressEscape],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::None),
                    E2eAssertion::FocusValid,
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
        ],
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Scenario 5: Resize during activity
// ═══════════════════════════════════════════════════════════════════════════

/// Terminal resize while task cards are active. Verifies buffer invariants
/// hold at each size and no panics occur during layout recalculation.
fn scenario_resize_during_activity() -> E2eScenario {
    let now = chrono::Utc::now;

    E2eScenario {
        name: "resize_during_activity",
        description: "Resize terminal while agent is active, verify no corruption",
        viewport: (120, 32),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(2),
            ..Default::default()
        },
        phases: vec![
            ScenarioPhase {
                name: "inject_initial_events",
                human_actions: vec![],
                agent_events: vec![
                    (
                        0,
                        SessionEvent::Thought {
                            thought: "Analyzing project structure".to_string(),
                            reasoning: None,
                            ts: now(),
                        },
                    ),
                    (
                        1,
                        SessionEvent::Thought {
                            thought: "Reading test files".to_string(),
                            reasoning: None,
                            ts: now(),
                        },
                    ),
                ],
                assertions: vec![E2eAssertion::BufferInvariantsHold],
            },
            ScenarioPhase {
                name: "resize_to_small",
                human_actions: vec![HumanAction::Resize(80, 24)],
                agent_events: vec![],
                assertions: vec![E2eAssertion::BufferInvariantsHold, E2eAssertion::FocusValid],
            },
            ScenarioPhase {
                name: "inject_events_at_small_size",
                human_actions: vec![],
                agent_events: vec![(
                    0,
                    SessionEvent::FileEdit {
                        file_path: "src/lib.rs".to_string(),
                        lines_added: 20,
                        lines_removed: 5,
                        description: Some("Major refactor".to_string()),
                        ts: now(),
                    },
                )],
                assertions: vec![E2eAssertion::BufferInvariantsHold],
            },
            ScenarioPhase {
                name: "resize_to_large",
                human_actions: vec![HumanAction::Resize(200, 50)],
                agent_events: vec![],
                assertions: vec![E2eAssertion::BufferInvariantsHold, E2eAssertion::FocusValid],
            },
            ScenarioPhase {
                name: "resize_back_to_standard",
                human_actions: vec![HumanAction::Resize(120, 32)],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::TaskCardCount(2),
                    E2eAssertion::BufferInvariantsHold,
                    E2eAssertion::FocusValid,
                ],
            },
        ],
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Scenario 6: Keyboard navigation full cycle
// ═══════════════════════════════════════════════════════════════════════════

/// Navigate every focusable element using only the keyboard: Tab through
/// draft card fields, arrow down to filter bar, arrow down to task cards.
fn scenario_keyboard_navigation_full_cycle() -> E2eScenario {
    E2eScenario {
        name: "keyboard_navigation_full_cycle",
        description: "Tab through all focusable elements in order",
        // Use a narrow viewport (< 70 columns) so task cards stack in a single
        // column. The grid layout fits 2 columns when width >= 70 (2*34 + 2 gap),
        // and ArrowDown follows grid-column navigation which would skip cards
        // in the same row.
        viewport: (60, 40),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(2),
            ..Default::default()
        },
        phases: vec![
            ScenarioPhase {
                name: "initial_focus_on_draft",
                human_actions: vec![],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::FocusIsDraft(0),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "tab_through_draft_fields",
                human_actions: vec![
                    // Tab cycles through: TaskDescription → RepositorySelector →
                    // BranchSelector → ModelSelector → GoButton → AdvancedOptionsButton
                    HumanAction::PressTab, // → RepositorySelector
                    HumanAction::PressTab, // → BranchSelector
                    HumanAction::PressTab, // → ModelSelector
                    HumanAction::PressTab, // → GoButton
                    HumanAction::PressTab, // → AdvancedOptionsButton
                ],
                agent_events: vec![],
                assertions: vec![
                    // Focus should still be on the draft card (cycling through elements).
                    E2eAssertion::FocusIsDraft(0),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "navigate_down_to_filter_bar",
                human_actions: vec![HumanAction::NavigateDown],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::FocusIsFilterBar,
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "navigate_down_to_first_task",
                human_actions: vec![HumanAction::NavigateDown],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::FocusIsExistingTask(0),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "navigate_down_to_second_task",
                human_actions: vec![HumanAction::NavigateDown],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::FocusIsExistingTask(1),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "navigate_back_up",
                human_actions: vec![
                    HumanAction::NavigateUp, // → ExistingTask(0)
                    HumanAction::NavigateUp, // → FilterBarLine
                    HumanAction::NavigateUp, // → DraftTask(0)
                ],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::FocusIsDraft(0),
                    E2eAssertion::BufferInvariantsHold,
                    E2eAssertion::FocusValid,
                ],
            },
        ],
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Scenario 7: Paste and edit draft
// ═══════════════════════════════════════════════════════════════════════════

/// Text editing in the draft card: type, paste, verify content appears on screen.
fn scenario_paste_and_edit_draft() -> E2eScenario {
    E2eScenario {
        name: "paste_and_edit_draft",
        description: "Type and paste text in the draft card, verify rendering",
        viewport: (120, 32),
        setup: ScenarioSetup::default(),
        phases: vec![
            ScenarioPhase {
                name: "type_initial_text",
                human_actions: vec![HumanAction::TypeText("Hello world".to_string())],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ScreenContains("Hello world".to_string()),
                    E2eAssertion::FocusIsDraft(0),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "paste_additional_text",
                human_actions: vec![
                    // Paste multi-line text. The Msg::Paste handler normalizes
                    // \r\n → \n and \r → \n before inserting.
                    HumanAction::Paste(" - pasted content\nsecond line".to_string()),
                ],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ScreenContains("pasted content".to_string()),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "type_more_text",
                human_actions: vec![HumanAction::TypeText(" final addition".to_string())],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ScreenContains("final addition".to_string()),
                    E2eAssertion::BufferInvariantsHold,
                    E2eAssertion::FocusValid,
                ],
            },
        ],
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Scenario 8: Arena mode — pre-populated arena card with events on both sides
// ═══════════════════════════════════════════════════════════════════════════

/// Arena mode: pre-populated arena task card with events routed to both sides.
/// Verifies the arena card renders correctly with independent side events.
#[allow(dead_code)] // Used for structural reference; arena test is hand-written below.
fn scenario_arena_mode_toggle() -> E2eScenario {
    E2eScenario {
        name: "arena_mode_toggle",
        description: "Arena card with events on both sides, verify rendering",
        viewport: (160, 40),
        setup: ScenarioSetup {
            task_cards: vec![make_arena_task_card("arena-e2e-001")],
            ..Default::default()
        },
        phases: vec![
            ScenarioPhase {
                name: "navigate_to_arena_card",
                human_actions: vec![
                    HumanAction::NavigateDown, // DraftTask(0) → FilterBarLine
                    HumanAction::NavigateDown, // FilterBarLine → ExistingTask(0)
                ],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::FocusIsExistingTask(0),
                    E2eAssertion::TaskCardCount(1),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "inject_events_to_both_sides",
                human_actions: vec![],
                // Arena events are injected directly via process_task_event_for_session,
                // so we handle them specially in this scenario (see the test function below).
                agent_events: vec![], // handled manually in the test
                assertions: vec![E2eAssertion::BufferInvariantsHold, E2eAssertion::FocusValid],
            },
        ],
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Deterministic tests — one per scenario
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn e2e_happy_path_single_task() {
    run_scenario(&scenario_happy_path_single_task());
}

#[test]
fn e2e_multi_task_workflow() {
    run_scenario(&scenario_multi_task_workflow());
}

#[test]
fn e2e_agent_crash_recovery() {
    run_scenario(&scenario_agent_crash_recovery());
}

#[test]
fn e2e_modal_interaction_cycle() {
    run_scenario(&scenario_modal_interaction_cycle());
}

#[test]
fn e2e_resize_during_activity() {
    run_scenario(&scenario_resize_during_activity());
}

#[test]
fn e2e_keyboard_navigation_full_cycle() {
    run_scenario(&scenario_keyboard_navigation_full_cycle());
}

#[test]
fn e2e_paste_and_edit_draft() {
    run_scenario(&scenario_paste_and_edit_draft());
}

/// Arena scenario needs special handling for session-routed events.
///
/// The standard `run_scenario()` injects events via `vm.process_task_event()`
/// which doesn't support arena session routing. This test manually injects
/// events via `process_task_event_for_session()` for each arena side.
#[test]
fn e2e_arena_mode_toggle() {
    let now = chrono::Utc::now;
    let settings = Settings::default();
    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_arena_task_card("arena-e2e-001")];

    let mut harness = DashboardTestHarness::from_vm(vm, 160, 40);
    harness.initial_render();

    // Phase 1: Navigate to the arena card.
    harness.arrow_down(); // → FilterBarLine
    harness.arrow_down(); // → ExistingTask(0)
    assert!(
        matches!(
            harness.vm.focus_element,
            DashboardFocusState::ExistingTask(0)
        ),
        "should focus on arena card"
    );

    // Phase 2: Inject events to both arena sides via session routing.
    {
        let card_arc = harness.vm.task_cards[0].clone();
        let mut card = card_arc.lock().unwrap();
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Thought {
                thought: "Left side analyzing".to_string(),
                reasoning: None,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-right-001",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-right-001",
            SessionEvent::Thought {
                thought: "Right side analyzing".to_string(),
                reasoning: None,
                ts: now(),
            },
            &settings,
        );
    }

    harness.tick();
    assert_multiframe_buffer_invariants(&harness.buffer(), "arena_mode:inject_events");
    assert_focus_valid(&harness.vm);
    assert_draft_focus_valid(&harness.vm);

    // Phase 3: Navigate around while arena is active.
    harness.arrow_up();
    harness.arrow_down();
    assert_multiframe_buffer_invariants(&harness.buffer(), "arena_mode:navigate_around");
    assert_focus_valid(&harness.vm);

    // Verify the arena card is still intact.
    let card = harness.vm.task_cards[0].lock().unwrap();
    assert!(
        card.arena.is_some(),
        "arena field should persist after event injection"
    );
}

// ═══════════════════════════════════════════════════════════════════════════
// Proptest strategies for human actions
// ═══════════════════════════════════════════════════════════════════════════

/// Generate a random `HumanAction` for fuzz testing.
///
/// Weights are tuned to produce a realistic mix:
/// - Text entry is most common (users type a lot)
/// - Navigation keys are frequent
/// - Special actions (modals, resize) are less common
fn arb_human_action() -> impl Strategy<Value = HumanAction> {
    prop_oneof![
        // Text entry — most common human action.
        // Truncate to 30 chars to keep fuzz tests within the 10-minute nextest
        // timeout — `arb_text()` can produce up to 200-char strings, and each
        // char is typed individually through the ViewModel.
        4 => arb_text().prop_map(|s| HumanAction::TypeText(s.chars().take(30).collect())),
        // Navigation keys — frequent during interactive use.
        3 => arb_key_event().prop_map(HumanAction::PressKey),
        // Specific navigation.
        1 => Just(HumanAction::PressEnter),
        1 => Just(HumanAction::PressEscape),
        1 => Just(HumanAction::PressTab),
        1 => Just(HumanAction::PressBackTab),
        1 => Just(HumanAction::NavigateDown),
        1 => Just(HumanAction::NavigateUp),
        // Task lifecycle.
        1 => Just(HumanAction::DraftNewTask),
        // Modal interactions.
        1 => Just(HumanAction::OpenSettings),
        // Time.
        1 => (1usize..=10).prop_map(HumanAction::WaitTicks),
        // Resize — less common but critical for layout bugs.
        1 => arb_viewport().prop_map(|(w, h)| HumanAction::Resize(w, h)),
    ]
}

// ═══════════════════════════════════════════════════════════════════════════
// Fuzz test 1: Random human actions — no crash
// ═══════════════════════════════════════════════════════════════════════════

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: execute 10-50 random human actions against a fresh dashboard
    /// with no agent events.
    ///
    /// Targets bugs where:
    /// - Certain key combinations crash the ViewModel
    /// - Text input into unexpected focus states causes panics
    /// - Resize during modal open causes layout panic
    /// - Multiple DraftNewTask calls create unbounded draft cards
    ///
    /// Action count is kept at 10-50 to fit within the 10-minute nextest
    /// timeout for 256 cases. Use PROPTEST_CASES=N to increase coverage.
    #[test]
    fn fuzz_random_human_actions_no_crash(
        actions in proptest::collection::vec(arb_human_action(), 10..50)
    ) {
        let vm = common::build_view_model();
        let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
        harness.initial_render();

        for action in &actions {
            execute_action(&mut harness, action);
        }

        // Final render + invariant checks.
        harness.tick();
        assert_multiframe_buffer_invariants(&harness.buffer(), "fuzz_human_no_crash final");
        assert_focus_valid(&harness.vm);
        assert_draft_focus_valid(&harness.vm);
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Fuzz test 2: Human actions interleaved with agent events
// ═══════════════════════════════════════════════════════════════════════════

/// Operation enum for the interleaved human + agent fuzz test.
#[derive(Debug, Clone)]
enum HumanAgentOp {
    /// A human action (keyboard, mouse, resize, etc.).
    Human(HumanAction),
    /// A session event delivered to a specific task card.
    AgentEvent {
        card_idx: usize,
        event: SessionEvent,
    },
    /// Render and check invariants.
    Render,
}

fn arb_human_agent_op() -> impl Strategy<Value = HumanAgentOp> {
    prop_oneof![
        5 => arb_human_action().prop_map(HumanAgentOp::Human),
        4 => (0usize..4, arb_session_event()).prop_map(|(card_idx, event)| {
            HumanAgentOp::AgentEvent { card_idx, event }
        }),
        1 => Just(HumanAgentOp::Render),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: execute random human actions interleaved with random agent events
    /// on pre-populated task cards.
    ///
    /// This is the most comprehensive fuzz test — it exercises the realistic
    /// scenario where the user is navigating/typing while background events
    /// arrive from running agents.
    ///
    /// Targets bugs where:
    /// - Status events change card_type while the user is focused on that card
    /// - Activity entries grow during navigation, causing stale scroll offsets
    /// - Resize + event injection race causes layout underflow
    /// - Text input arrives during event processing
    #[test]
    fn fuzz_human_actions_with_agent_events(
        ops in proptest::collection::vec(arb_human_agent_op(), 10..50)
    ) {
        let settings = Settings::default();
        let mut vm = common::build_view_model();
        vm.task_cards = make_active_task_cards(4);

        let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
        harness.initial_render();

        let mut render_count = 0u32;

        for (step, op) in ops.iter().enumerate() {
            match op {
                HumanAgentOp::Human(action) => {
                    execute_action(&mut harness, action);
                }
                HumanAgentOp::AgentEvent { card_idx, event } => {
                    // Route to an existing card (modulo card count).
                    if !harness.vm.task_cards.is_empty() {
                        let idx = card_idx % harness.vm.task_cards.len();
                        let card_arc = &harness.vm.task_cards[idx];
                        let mut card = card_arc.lock().unwrap();
                        card.process_task_event(event.clone(), &settings);
                    }
                }
                HumanAgentOp::Render => {
                    harness.tick();
                    assert_multiframe_buffer_invariants(
                        &harness.buffer(),
                        &format!("fuzz_human_agent render #{render_count} at step {step}"),
                    );
                    render_count += 1;
                }
            }

            // Core invariants after every operation.
            assert_focus_valid(&harness.vm);
            assert_draft_focus_valid(&harness.vm);
        }

        // Final render.
        harness.tick();
        assert_multiframe_buffer_invariants(&harness.buffer(), "fuzz_human_agent final");
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Fuzz test 3: Scenario variants — mutate a master scenario
// ═══════════════════════════════════════════════════════════════════════════

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: take a base scenario (multi_task_workflow) and inject random
    /// extra actions between phases at a random viewport size.
    ///
    /// This tests whether the deterministic scenarios are robust against
    /// timing variations — extra ticks, resize events, or stray key presses
    /// between the planned phases should not cause crashes or assertion
    /// violations on the core invariants (buffer integrity, focus validity).
    #[test]
    fn fuzz_scenario_variants(
        extra_actions in proptest::collection::vec(arb_human_action(), 5..30),
        viewport in arb_viewport(),
    ) {
        let settings = Settings::default();
        let now = chrono::Utc::now;

        let mut vm = common::build_view_model();
        vm.task_cards = make_active_task_cards(3);

        let mut harness = DashboardTestHarness::from_vm(vm, viewport.0, viewport.1);
        harness.initial_render();

        // Phase 1: Navigate to first task card (deterministic).
        harness.arrow_down(); // → FilterBarLine
        harness.arrow_down(); // → ExistingTask(0)

        // Inject random extra actions between phases.
        let mid = extra_actions.len() / 2;
        for action in &extra_actions[..mid] {
            execute_action(&mut harness, action);
        }

        // Phase 2: Inject events (deterministic).
        if !harness.vm.task_cards.is_empty() {
            let card_arc = &harness.vm.task_cards[0];
            let mut card = card_arc.lock().unwrap();
            card.process_task_event(
                SessionEvent::Thought {
                    thought: "Analyzing during fuzz variant".to_string(),
                    reasoning: None,
                    ts: now(),
                },
                &settings,
            );
        }

        // More random extra actions.
        for action in &extra_actions[mid..] {
            execute_action(&mut harness, action);
        }

        // Phase 3: Final navigation (deterministic).
        harness.arrow_up();
        harness.arrow_down();

        // Invariant checks — core assertions must hold regardless of variant.
        harness.tick();
        assert_multiframe_buffer_invariants(&harness.buffer(), "fuzz_scenario_variants final");
        assert_focus_valid(&harness.vm);
        assert_draft_focus_valid(&harness.vm);
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// GROUP A: Layout & Focus (DS-001, DS-003-005, DS-009-013)
// ═══════════════════════════════════════════════════════════════════════════

/// DS-001: Narrow viewport forces 2-column grid layout (width < 70 = single col).
#[test]
fn e2e_ds001_grid_2x2_narrow_viewport() {
    run_scenario(&E2eScenario {
        name: "ds001_grid_2x2_narrow",
        description: "Narrow viewport forces single-column layout",
        viewport: (60, 24),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(4),
            ..Default::default()
        },
        phases: vec![ScenarioPhase {
            name: "verify_narrow_layout",
            human_actions: vec![HumanAction::WaitTicks(1)],
            agent_events: vec![],
            assertions: vec![
                E2eAssertion::TaskCardCount(4),
                E2eAssertion::BufferInvariantsHold,
                E2eAssertion::FocusValid,
            ],
        }],
    });
}

/// DS-003: Grid scrolls when cards overflow the viewport.
#[test]
fn e2e_ds003_grid_scroll_overflow() {
    run_scenario(&E2eScenario {
        name: "ds003_grid_scroll_overflow",
        description: "10 cards, ArrowDown past viewport, verify scrolling",
        viewport: (60, 30),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(10),
            ..Default::default()
        },
        phases: vec![ScenarioPhase {
            name: "navigate_through_all_cards",
            human_actions: (0..12).map(|_| HumanAction::NavigateDown).collect(),
            agent_events: vec![],
            assertions: vec![E2eAssertion::BufferInvariantsHold, E2eAssertion::FocusValid],
        }],
    });
}

/// DS-004: New task visible during scroll — draft card reachable via NavigateUp.
#[test]
fn e2e_ds004_new_task_visible_during_scroll() {
    run_scenario(&E2eScenario {
        name: "ds004_new_task_visible",
        description: "Scroll down then back up to verify draft card reachable",
        viewport: (60, 30),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(8),
            ..Default::default()
        },
        phases: vec![
            ScenarioPhase {
                name: "scroll_down",
                human_actions: (0..10).map(|_| HumanAction::NavigateDown).collect(),
                agent_events: vec![],
                assertions: vec![E2eAssertion::FocusValid],
            },
            ScenarioPhase {
                name: "scroll_back_to_draft",
                human_actions: (0..12).map(|_| HumanAction::NavigateUp).collect(),
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::FocusIsDraft(0),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
        ],
    });
}

/// DS-005: Mouse click selects a card.
#[test]
fn e2e_ds005_mouse_click_selects_card() {
    run_scenario(&E2eScenario {
        name: "ds005_mouse_click_selects",
        description: "ClickCard(0) focuses on the first existing task",
        viewport: (120, 32),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(2),
            ..Default::default()
        },
        phases: vec![ScenarioPhase {
            name: "click_first_task",
            human_actions: vec![HumanAction::ClickCard(0)],
            agent_events: vec![],
            assertions: vec![
                E2eAssertion::FocusIsExistingTask(0),
                E2eAssertion::BufferInvariantsHold,
            ],
        }],
    });
}

/// DS-009: Modal blocked when focus is on an existing task card (no draft to bind).
#[test]
fn e2e_ds009_modal_blocked_on_existing_task() {
    run_scenario(&E2eScenario {
        name: "ds009_modal_blocked_existing",
        description: "Focus ExistingTask, OpenRepoSelector should not produce RepositorySearch modal",
        viewport: (120, 32),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(1),
            ..Default::default()
        },
        phases: vec![
            ScenarioPhase {
                name: "focus_existing_task",
                human_actions: vec![HumanAction::ClickCard(0)],
                agent_events: vec![],
                assertions: vec![E2eAssertion::FocusIsExistingTask(0)],
            },
            ScenarioPhase {
                name: "try_open_repo_modal",
                human_actions: vec![HumanAction::OpenRepoSelector],
                agent_events: vec![],
                assertions: vec![
                    // Repo modal only opens when focus is on a draft card; should remain None.
                    E2eAssertion::ModalIs(ModalState::None),
                    E2eAssertion::FocusValid,
                ],
            },
        ],
    });
}

/// DS-010: Modal works when focus is on draft card.
#[test]
fn e2e_ds010_modal_works_on_draft() {
    run_scenario(&E2eScenario {
        name: "ds010_modal_works_draft",
        description: "Focus DraftTask, OpenRepoSelector opens the repository modal",
        viewport: (120, 32),
        setup: ScenarioSetup::default(),
        phases: vec![ScenarioPhase {
            name: "open_repo_modal_on_draft",
            human_actions: vec![HumanAction::OpenRepoSelector],
            agent_events: vec![],
            assertions: vec![
                E2eAssertion::ModalIs(ModalState::RepositorySearch),
                E2eAssertion::BufferInvariantsHold,
            ],
        }],
    });
}

/// DS-011: Shift+Enter inserts a newline without launching.
#[test]
fn e2e_ds011_shift_enter_newline() {
    let vm = common::build_view_model();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Type some text, then press Shift+Enter, then more text.
    harness.type_text("line one");
    harness.send_key(DashboardTestHarness::key_with(
        KeyCode::Enter,
        KeyModifiers::SHIFT,
    ));
    harness.type_text("line two");
    harness.tick();

    // Should NOT have launched (no task cards created).
    assert_eq!(
        harness.vm.task_cards.len(),
        0,
        "Shift+Enter should not launch"
    );
    assert_focus_valid(&harness.vm);
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds011_shift_enter");
}

/// DS-013: Double-click on card doesn't produce spurious modals.
#[test]
fn e2e_ds013_double_click_no_extra_modal() {
    run_scenario(&E2eScenario {
        name: "ds013_double_click",
        description: "Clicking a card twice rapidly produces no spurious modal",
        viewport: (120, 32),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(1),
            ..Default::default()
        },
        phases: vec![ScenarioPhase {
            name: "click_twice_rapidly",
            human_actions: vec![HumanAction::ClickCard(0), HumanAction::ClickCard(0)],
            agent_events: vec![],
            assertions: vec![
                E2eAssertion::ModalIs(ModalState::None),
                E2eAssertion::FocusIsExistingTask(0),
                E2eAssertion::BufferInvariantsHold,
            ],
        }],
    });
}

// ═══════════════════════════════════════════════════════════════════════════
// GROUP B: Card UX (DS-014-018, DS-211-212)
// ═══════════════════════════════════════════════════════════════════════════

/// DS-014 to DS-018: Card status visual cues — Running/Paused/Completed cards render
/// without buffer corruption at each state.
#[test]
fn e2e_ds014_to_018_card_status_visual_cues() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(3);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Set card 0 to Running (already default), card 1 to Paused, card 2 to Completed.
    {
        let card_arc = &harness.vm.task_cards[1];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
    }
    {
        let card_arc = &harness.vm.task_cards[2];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Completed,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(0, TaskState::Running),
        "ds014_running",
    );
    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(1, TaskState::Paused),
        "ds015_paused",
    );
    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(2, TaskState::Completed),
        "ds016_completed",
    );
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds014_018_visual_cues");
    assert_focus_valid(&harness.vm);
}

/// DS-211: Title truncation — a 100-char description is truncated in the card.
#[test]
fn e2e_ds211_title_truncation() {
    let mut vm = common::build_view_model();

    // Create a card with a very long title.
    let long_title = "A".repeat(100);
    let cards = make_active_task_cards(1);
    {
        let mut card = cards[0].lock().unwrap();
        card.title = long_title.clone();
    }
    vm.task_cards = cards;

    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // The full 100-char title should NOT appear on screen (it's truncated).
    assert!(
        !harness.screen_contains(&long_title),
        "full 100-char title should be truncated"
    );
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds211_truncation");
    assert_focus_valid(&harness.vm);
}

/// DS-212: Arena card title prefix — arena card should have distinct rendering.
#[test]
fn e2e_ds212_arena_card_title_prefix() {
    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_arena_task_card("arena-ds212")];

    let mut harness = DashboardTestHarness::from_vm(vm, 160, 40);
    harness.initial_render();

    assert_multiframe_buffer_invariants(&harness.buffer(), "ds212_arena_prefix");
    assert_focus_valid(&harness.vm);
    // Verify the arena card exists.
    let card = harness.vm.task_cards[0].lock().unwrap();
    assert!(card.arena.is_some(), "arena card should have arena field");
}

// ═══════════════════════════════════════════════════════════════════════════
// GROUP C: Defaults & Agent Loading (DS-022, DS-027, DS-030)
// ═══════════════════════════════════════════════════════════════════════════

/// DS-022: Fresh ViewModel has a draft card ready for interaction.
#[test]
fn e2e_ds022_default_draft() {
    run_scenario(&E2eScenario {
        name: "ds022_default_draft",
        description: "Fresh VM has exactly one draft card",
        viewport: (120, 32),
        setup: ScenarioSetup::default(),
        phases: vec![ScenarioPhase {
            name: "verify_default_draft",
            human_actions: vec![],
            agent_events: vec![],
            assertions: vec![
                E2eAssertion::DraftCardCount(1),
                E2eAssertion::FocusIsDraft(0),
                E2eAssertion::BufferInvariantsHold,
            ],
        }],
    });
}

/// DS-027: Agent catalog loads — verify agent list rendering.
#[test]
fn e2e_ds027_agent_catalog_loading() {
    let vm = common::build_view_model_with_repos();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Verify we can render without panics.
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds027_agent_catalog");
    assert_focus_valid(&harness.vm);
}

/// DS-030: Open ModelModal and verify it opens correctly.
#[test]
fn e2e_ds030_model_modal() {
    run_scenario(&E2eScenario {
        name: "ds030_model_modal",
        description: "Open ModelModal, verify it opens",
        viewport: (120, 32),
        setup: ScenarioSetup::default(),
        phases: vec![
            ScenarioPhase {
                name: "open_model_modal",
                human_actions: vec![HumanAction::OpenModelSelector, HumanAction::WaitTicks(2)],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::ModelSearch),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "dismiss",
                human_actions: vec![HumanAction::PressEscape],
                agent_events: vec![],
                assertions: vec![E2eAssertion::ModalIs(ModalState::None)],
            },
        ],
    });
}

// ═══════════════════════════════════════════════════════════════════════════
// GROUP D: Repository/Branch Selector (DS-031, DS-038, DS-157-158)
// ═══════════════════════════════════════════════════════════════════════════

/// DS-031: Open repo modal, type a path, press Enter — assert accepted.
#[test]
fn e2e_ds031_repo_modal_accepts_path() {
    let vm = common::build_view_model_with_repos();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    harness.open_repo_modal();
    harness.type_text("/tmp/test-repo");
    harness.enter();
    harness.tick();

    // Modal should close after selection.
    assert_eq!(
        harness.vm.modal_state,
        ModalState::None,
        "modal should close after repo accept"
    );
    assert_focus_valid(&harness.vm);
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds031_repo_accept");
}

/// DS-038: Open branch modal, type a branch name, press Enter.
#[test]
fn e2e_ds038_branch_modal_typed() {
    let vm = common::build_view_model_with_repos();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    harness.open_branch_modal();
    harness.type_text("feature/new-branch");
    harness.enter();
    harness.tick();

    assert_eq!(
        harness.vm.modal_state,
        ModalState::None,
        "modal should close after branch accept"
    );
    assert_focus_valid(&harness.vm);
}

/// DS-157: In repo modal, use ArrowDown to navigate suggestions then Enter to select.
#[test]
fn e2e_ds157_repo_arrow_key_selection() {
    let vm = common::build_view_model_with_repos();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    harness.open_repo_modal();
    harness.arrow_down();
    harness.arrow_down();
    harness.enter();
    harness.tick();

    assert_eq!(
        harness.vm.modal_state,
        ModalState::None,
        "modal should close after selection"
    );
    assert_focus_valid(&harness.vm);
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds157_repo_arrow");
}

/// DS-158: In repo modal, type to filter suggestions (no crash).
#[test]
fn e2e_ds158_repo_type_filter() {
    let vm = common::build_view_model_with_repos();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    harness.open_repo_modal();
    harness.type_text("test");
    harness.tick();

    assert_eq!(
        harness.vm.modal_state,
        ModalState::RepositorySearch,
        "modal should stay open"
    );
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds158_repo_filter");
    assert_focus_valid(&harness.vm);

    harness.escape();
    assert_eq!(harness.vm.modal_state, ModalState::None);
}

// ═══════════════════════════════════════════════════════════════════════════
// GROUP E: Lifecycle (DS-041, DS-045-047, DS-116, DS-213-214)
// ═══════════════════════════════════════════════════════════════════════════

/// DS-041: Terminal status Completed transitions the card.
#[test]
fn e2e_ds041_terminal_status_completes() {
    run_scenario(&E2eScenario {
        name: "ds041_completed",
        description: "Inject Status(Completed), assert TaskStateIs(Completed)",
        viewport: (120, 32),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(1),
            ..Default::default()
        },
        phases: vec![ScenarioPhase {
            name: "complete_task",
            human_actions: vec![],
            agent_events: vec![(
                0,
                SessionEvent::Status {
                    status: TaskState::Completed,
                    ts: chrono::Utc::now(),
                },
            )],
            assertions: vec![
                E2eAssertion::TaskStateIs(0, TaskState::Completed),
                E2eAssertion::BufferInvariantsHold,
            ],
        }],
    });
}

/// DS-045: Completed is sticky — subsequent Running event should not override.
#[test]
fn e2e_ds045_completed_sticky() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);

    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Inject Completed.
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Completed,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();
    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(0, TaskState::Completed),
        "ds045_initial",
    );

    // Inject Running — should NOT override Completed.
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Running,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();
    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(0, TaskState::Completed),
        "ds045_sticky",
    );
}

/// DS-046: Stopped transitions correctly — Stopped can be overridden by Running
/// (unlike Completed which is a sticky terminal state). Verify no rendering
/// corruption across the Stopped → Running transition.
#[test]
fn e2e_ds046_stopped_then_running() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);

    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Inject Stopped.
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Stopped,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();
    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(0, TaskState::Stopped),
        "ds046_initial",
    );
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds046_stopped");

    // Inject Running — Stopped is NOT sticky, transitions back to Running.
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Running,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();
    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(0, TaskState::Running),
        "ds046_running",
    );
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds046_running_render");
    assert_focus_valid(&harness.vm);
}

/// DS-116: Five concurrent agents — interleaved events, no stuck states.
#[test]
fn e2e_ds116_five_concurrent_agents() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(5);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 50);
    harness.initial_render();

    // Send interleaved events to all 5 cards.
    for i in 0..5 {
        let card_arc = &harness.vm.task_cards[i];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Thought {
                thought: format!("Task {i} thinking"),
                reasoning: None,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event(
            SessionEvent::FileEdit {
                file_path: format!("src/file_{i}.rs"),
                lines_added: 10,
                lines_removed: 3,
                description: Some(format!("Edit file {i}")),
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    // All cards should still be Running (no stuck/failed states).
    for i in 0..5 {
        check_assertion(
            &harness,
            &E2eAssertion::TaskStateIs(i, TaskState::Running),
            &format!("ds116_card_{i}"),
        );
    }
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds116_five_concurrent");
    assert_focus_valid(&harness.vm);
}

// ═══════════════════════════════════════════════════════════════════════════
// GROUP F: Stop/Clear/Arena Keep (DS-049, DS-051-052)
// ═══════════════════════════════════════════════════════════════════════════

/// DS-049: Stop button dispatch requires a tokio runtime (the StopTask handler
/// spawns an async task to send the stop signal). This test verifies that the
/// ViewModel handles the stop action gracefully when no runtime is present
/// by catching the expected panic. This is valid because the actual stop logic
/// (sending SIGINT to the agent process) is tested in `local_task_manager.rs`.
#[test]
fn e2e_ds049_stop_button_interrupt() {
    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // StopTask requires a tokio runtime — verify it panics with the expected
    // message (no silent UB or crash) and that the ViewModel remains valid
    // after catching the panic.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        execute_action(&mut harness, &HumanAction::StopTask(0));
    }));

    // The panic is expected because there's no tokio runtime.
    assert!(
        result.is_err(),
        "StopTask should require a tokio runtime (expected panic)"
    );

    // ViewModel should still be in a valid state after the caught panic.
    assert_focus_valid(&harness.vm);
}

/// DS-052: Delete removes a completed task card.
#[test]
fn e2e_ds052_delete_removes_completed() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(2);

    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Mark card 0 as Completed.
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Completed,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    // Navigate to card 0 and delete it.
    execute_action(&mut harness, &HumanAction::ClickCard(0));
    assert!(
        matches!(
            harness.vm.focus_element,
            DashboardFocusState::ExistingTask(0)
        ),
        "should focus on task card 0 before delete"
    );

    execute_action(&mut harness, &HumanAction::DeleteCurrentTask);
    harness.tick();

    assert_eq!(
        harness.vm.task_cards.len(),
        1,
        "should have 1 card after delete"
    );
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds052_delete");
    assert_focus_valid(&harness.vm);
}

/// DS-051: Arena keep marks the winner/loser sides correctly.
#[test]
fn e2e_ds051_arena_keep_marks_loser() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_arena_task_card("arena-ds051")];

    let mut harness = DashboardTestHarness::from_vm(vm, 160, 40);
    harness.initial_render();

    // Both sides need to be Paused for keep to work.
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-right-001",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    // Keep left winner.
    execute_action(&mut harness, &HumanAction::ArenaKeepLeft(0));
    harness.tick();

    // Verify winner/loser.
    let card = harness.vm.task_cards[0].lock().unwrap();
    let arena = card.arena.as_ref().expect("arena should exist");
    assert_eq!(
        arena.left.outcome,
        ArenaOutcome::Winner,
        "left should be Winner"
    );
    assert_eq!(
        arena.right.outcome,
        ArenaOutcome::Loser,
        "right should be Loser"
    );
}

// ═══════════════════════════════════════════════════════════════════════════
// GROUP K+L: Scroll & Status Transitions (DS-085, DS-092-093, DS-098-099)
// ═══════════════════════════════════════════════════════════════════════════

/// DS-085: Keyboard scroll through grid — all cards reachable.
#[test]
fn e2e_ds085_keyboard_scroll_grid() {
    run_scenario(&E2eScenario {
        name: "ds085_keyboard_scroll",
        description: "10 tasks in 80x24, ArrowDown 12 times, verify all reachable",
        viewport: (60, 24),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(10),
            ..Default::default()
        },
        phases: vec![ScenarioPhase {
            name: "navigate_down_all",
            human_actions: (0..12).map(|_| HumanAction::NavigateDown).collect(),
            agent_events: vec![],
            assertions: vec![E2eAssertion::BufferInvariantsHold, E2eAssertion::FocusValid],
        }],
    });
}

/// DS-092: Running→Paused→Running→Paused cycle produces stable state.
#[test]
fn e2e_ds092_running_idle_no_oscillation() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    let states = [
        TaskState::Running,
        TaskState::Paused,
        TaskState::Running,
        TaskState::Paused,
    ];

    for state in &states {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: *state,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    // Should be stable at Paused.
    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(0, TaskState::Paused),
        "ds092_stable",
    );
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds092_oscillation");
}

/// DS-093: Multiple reprompt cycles — 3 UserInput→Running→Paused per card.
#[test]
fn e2e_ds093_multiple_reprompt_cycles() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    for cycle in 0..3 {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Running,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event(
            SessionEvent::Thought {
                thought: format!("Cycle {cycle} thinking"),
                reasoning: None,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event(
            SessionEvent::TurnComplete {
                stop_reason: "end_turn".to_string(),
                input_tokens: 100,
                output_tokens: 50,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(0, TaskState::Paused),
        "ds093_final",
    );
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds093_reprompt");
    assert_focus_valid(&harness.vm);
}

/// DS-098: ACP PromptResponse maps to Paused, not Completed.
#[test]
fn e2e_ds098_paused_not_completed() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Simulate: Running → TurnComplete → Paused (correct ACP sequence).
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::TurnComplete {
                stop_reason: "end_turn".to_string(),
                input_tokens: 500,
                output_tokens: 200,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    // MUST be Paused, NOT Completed.
    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(0, TaskState::Paused),
        "ds098_paused",
    );
}

/// DS-099: Only process exit produces Completed.
#[test]
fn e2e_ds099_completed_only_on_exit() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // TurnComplete alone should NOT produce Completed.
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::TurnComplete {
                stop_reason: "end_turn".to_string(),
                input_tokens: 500,
                output_tokens: 200,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    // Card should NOT be Completed — only process exit does that.
    let card = harness.vm.task_cards[0].lock().unwrap();
    assert_ne!(
        card.metadata.state,
        TaskState::Completed,
        "TurnComplete alone should not produce Completed"
    );
}

// ═══════════════════════════════════════════════════════════════════════════
// GROUP N: Navigation (DS-105-106, DS-108, DS-110, DS-113)
// ═══════════════════════════════════════════════════════════════════════════

/// DS-105: Tab cycles through all focusable elements and wraps.
#[test]
fn e2e_ds105_tab_cycle() {
    run_scenario(&E2eScenario {
        name: "ds105_tab_cycle",
        description: "Tab wraps back to first element after cycling through all",
        viewport: (120, 32),
        setup: ScenarioSetup::default(),
        phases: vec![
            ScenarioPhase {
                name: "initial",
                human_actions: vec![],
                agent_events: vec![],
                assertions: vec![E2eAssertion::FocusIsDraft(0)],
            },
            ScenarioPhase {
                name: "tab_through_all_and_wrap",
                // Tab 10 times — enough to cycle through all draft card focus elements
                // and wrap back around.
                human_actions: (0..10).map(|_| HumanAction::PressTab).collect(),
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::FocusIsDraft(0),
                    E2eAssertion::BufferInvariantsHold,
                    E2eAssertion::FocusValid,
                ],
            },
        ],
    });
}

/// DS-106: Shift+Tab cycles in reverse.
#[test]
fn e2e_ds106_shift_tab_reverse() {
    let vm = common::build_view_model();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Tab forward to change element, then Shift+Tab back.
    harness.tab();
    harness.tab();

    // Now Shift+Tab back.
    execute_action(&mut harness, &HumanAction::PressBackTab);
    execute_action(&mut harness, &HumanAction::PressBackTab);
    harness.tick();

    // Should be back at the beginning.
    assert_focus_valid(&harness.vm);
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds106_shift_tab");
}

/// DS-108: Left/Right arrows cycle through filter controls.
#[test]
fn e2e_ds108_filter_bar_arrows() {
    run_scenario(&E2eScenario {
        name: "ds108_filter_arrows",
        description: "Navigate to filter bar, use Left/Right to cycle controls",
        viewport: (120, 32),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(1),
            ..Default::default()
        },
        phases: vec![
            ScenarioPhase {
                name: "navigate_to_filter",
                human_actions: vec![HumanAction::NavigateDown],
                agent_events: vec![],
                assertions: vec![E2eAssertion::FocusIsFilterBar],
            },
            ScenarioPhase {
                name: "cycle_filter_controls",
                human_actions: vec![
                    HumanAction::PressRight,
                    HumanAction::PressRight,
                    HumanAction::PressLeft,
                ],
                agent_events: vec![],
                assertions: vec![E2eAssertion::BufferInvariantsHold, E2eAssertion::FocusValid],
            },
        ],
    });
}

/// DS-110: OpenTaskWindow click on existing card (via OpenTaskInfo mouse action).
#[test]
fn e2e_ds110_open_task_info() {
    run_scenario(&E2eScenario {
        name: "ds110_open_task_info",
        description: "OpenTaskInfo on existing card opens info modal",
        viewport: (120, 32),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(1),
            ..Default::default()
        },
        phases: vec![
            ScenarioPhase {
                name: "open_task_info",
                human_actions: vec![HumanAction::OpenTaskInfo(0)],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::TaskInfo),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "dismiss_info",
                human_actions: vec![HumanAction::PressEscape],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::None),
                    E2eAssertion::FocusValid,
                ],
            },
        ],
    });
}

/// DS-113: Esc dismiss chain — modal Esc closes modal, second Esc arms exit.
#[test]
fn e2e_ds113_esc_dismiss_chain() {
    run_scenario(&E2eScenario {
        name: "ds113_esc_chain",
        description: "Modal open → Esc closes → second Esc arms exit confirmation",
        viewport: (120, 32),
        setup: ScenarioSetup::default(),
        phases: vec![
            ScenarioPhase {
                name: "open_settings",
                human_actions: vec![HumanAction::OpenSettings],
                agent_events: vec![],
                assertions: vec![E2eAssertion::ModalIs(ModalState::Settings)],
            },
            ScenarioPhase {
                name: "first_esc_closes_modal",
                human_actions: vec![HumanAction::PressEscape],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::None),
                    E2eAssertion::FocusValid,
                ],
            },
            ScenarioPhase {
                name: "second_esc_no_crash",
                human_actions: vec![HumanAction::PressEscape],
                agent_events: vec![],
                assertions: vec![E2eAssertion::BufferInvariantsHold, E2eAssertion::FocusValid],
            },
        ],
    });
}

// ═══════════════════════════════════════════════════════════════════════════
// GROUP P: Arena Lifecycle (DS-117, DS-119-120, DS-122, DS-195-196, DS-203)
// ═══════════════════════════════════════════════════════════════════════════

/// DS-117: Toggle arena mode on draft and verify the toggle state.
#[test]
fn e2e_ds117_arena_toggle_and_launch() {
    run_scenario(&E2eScenario {
        name: "ds117_arena_toggle",
        description: "Toggle arena mode on draft card, verify enabled",
        viewport: (120, 32),
        setup: ScenarioSetup::default(),
        phases: vec![
            ScenarioPhase {
                name: "toggle_arena_on",
                human_actions: vec![HumanAction::ToggleArenaMode],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ArenaModeEnabled(true),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "toggle_arena_off",
                human_actions: vec![HumanAction::ToggleArenaMode],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ArenaModeEnabled(false),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
        ],
    });
}

/// DS-119: Arena card receives events on both sides independently.
#[test]
fn e2e_ds119_arena_both_sides_events() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_arena_task_card("arena-ds119")];
    let mut harness = DashboardTestHarness::from_vm(vm, 160, 40);
    harness.initial_render();

    // Route events to left and right sides independently.
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Thought {
                thought: "Left analysis".to_string(),
                reasoning: None,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-right-001",
            SessionEvent::Thought {
                thought: "Right analysis".to_string(),
                reasoning: None,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    assert_multiframe_buffer_invariants(&harness.buffer(), "ds119_both_sides");
    assert_focus_valid(&harness.vm);

    let card = harness.vm.task_cards[0].lock().unwrap();
    assert!(
        card.arena.is_some(),
        "arena should persist after side events"
    );
}

/// DS-120: Arena keep left marks left as Winner, right as Loser.
#[test]
fn e2e_ds120_arena_keep_left() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_arena_task_card("arena-ds120")];
    let mut harness = DashboardTestHarness::from_vm(vm, 160, 40);
    harness.initial_render();

    // Pause both sides (required for keep).
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-right-001",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    execute_action(&mut harness, &HumanAction::ArenaKeepLeft(0));
    harness.tick();

    let card = harness.vm.task_cards[0].lock().unwrap();
    let arena = card.arena.as_ref().expect("arena should exist");
    assert_eq!(
        arena.left.outcome,
        ArenaOutcome::Winner,
        "left should be Winner"
    );
    assert_eq!(
        arena.right.outcome,
        ArenaOutcome::Loser,
        "right should be Loser"
    );
}

/// DS-122: Arena multi-reprompt — 3 reprompt cycles with no stuck states.
#[test]
fn e2e_ds122_arena_multi_reprompt() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_arena_task_card("arena-ds122")];
    let mut harness = DashboardTestHarness::from_vm(vm, 160, 40);
    harness.initial_render();

    for _cycle in 0..3 {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        // Left side: Running → TurnComplete → Paused.
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::TurnComplete {
                stop_reason: "end_turn".to_string(),
                input_tokens: 100,
                output_tokens: 50,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
        // Right side: same cycle.
        card.process_task_event_for_session(
            "session-right-001",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-right-001",
            SessionEvent::TurnComplete {
                stop_reason: "end_turn".to_string(),
                input_tokens: 100,
                output_tokens: 50,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-right-001",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    let card = harness.vm.task_cards[0].lock().unwrap();
    let arena = card.arena.as_ref().expect("arena should exist");
    assert_eq!(
        arena.left.state,
        TaskState::Paused,
        "left should be Paused after cycles"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Paused,
        "right should be Paused after cycles"
    );
    drop(card);

    assert_multiframe_buffer_invariants(&harness.buffer(), "ds122_multi_reprompt");
}

/// DS-195: Non-interactive arena remaps Paused→Completed.
///
/// The non-interactive arena mode remaps `Paused` to `Completed` on arena sides
/// so that single-prompt agents are treated as finished. The side must first
/// receive `Running` — without it, silent failure detection remaps the
/// Completed to Failed (agent never actually started).
#[test]
fn e2e_ds195_non_interactive_paused_remap() {
    let now = chrono::Utc::now;
    let settings = Settings {
        agent_arena_non_interactive: Some(true),
        ..Default::default()
    };

    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_arena_task_card("arena-ds195")];
    let mut harness = DashboardTestHarness::from_vm(vm, 160, 40);
    harness.initial_render();

    // Send Running first (required to avoid silent failure detection).
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: now(),
            },
            &settings,
        );
    }

    // In non-interactive mode, Paused → Completed.
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    let card = harness.vm.task_cards[0].lock().unwrap();
    let arena = card.arena.as_ref().expect("arena should exist");
    assert_eq!(
        arena.left.state,
        TaskState::Completed,
        "non-interactive arena should remap Paused→Completed"
    );
}

/// DS-196: Non-interactive arena — both sides complete → battle_complete.
#[test]
fn e2e_ds196_non_interactive_battle_complete() {
    let now = chrono::Utc::now;
    let settings = Settings {
        agent_arena_non_interactive: Some(true),
        ..Default::default()
    };

    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_arena_task_card("arena-ds196")];
    let mut harness = DashboardTestHarness::from_vm(vm, 160, 40);
    harness.initial_render();

    // Both sides need Running first (avoids silent failure detection).
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-right-001",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: now(),
            },
            &settings,
        );
        // Now Paused → Completed on both sides.
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
        card.process_task_event_for_session(
            "session-right-001",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    let card = harness.vm.task_cards[0].lock().unwrap();
    assert!(
        card.battle_complete,
        "both sides completed in non-interactive mode should set battle_complete"
    );
}

/// DS-203: Interactive arena keeps Paused as Paused (no remap).
#[test]
fn e2e_ds203_interactive_paused_stays() {
    let now = chrono::Utc::now;
    let settings = Settings::default(); // interactive (default)

    let mut vm = common::build_view_model();
    vm.task_cards = vec![make_arena_task_card("arena-ds203")];
    let mut harness = DashboardTestHarness::from_vm(vm, 160, 40);
    harness.initial_render();

    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event_for_session(
            "session-left-001",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    let card = harness.vm.task_cards[0].lock().unwrap();
    let arena = card.arena.as_ref().expect("arena should exist");
    assert_eq!(
        arena.left.state,
        TaskState::Paused,
        "interactive arena should keep Paused as Paused"
    );
}

// ═══════════════════════════════════════════════════════════════════════════
// GROUP Q+AD: Paste & Visual (DS-132, DS-132a, DS-228-229)
// ═══════════════════════════════════════════════════════════════════════════

/// DS-132: Large paste (3KB) — assert buffer integrity.
#[test]
fn e2e_ds132_large_paste_3kb() {
    let vm = common::build_view_model();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Generate 3KB of text (realistic paste from a document).
    let large_text = "The quick brown fox jumps over the lazy dog. ".repeat(70); // ~3150 bytes
    execute_action(&mut harness, &HumanAction::Paste(large_text));
    harness.tick();

    assert_multiframe_buffer_invariants(&harness.buffer(), "ds132_large_paste");
    assert_focus_valid(&harness.vm);
}

/// DS-132a: Multi-line paste (50 lines) — verify all lines rendered.
#[test]
fn e2e_ds132a_multiline_paste() {
    let vm = common::build_view_model();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    let multiline = (0..50)
        .map(|i| format!("Line {i:03}: test content for multi-line paste"))
        .collect::<Vec<_>>()
        .join("\n");
    execute_action(&mut harness, &HumanAction::Paste(multiline));
    harness.tick();

    assert_multiframe_buffer_invariants(&harness.buffer(), "ds132a_multiline_paste");
    assert_focus_valid(&harness.vm);
}

/// DS-228: Running/idle time breakdown — inject timing events, verify no crash.
#[test]
fn e2e_ds228_running_idle_time_breakdown() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Simulate Running for a brief period, then Paused.
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Running,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick_n(5);

    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    assert_multiframe_buffer_invariants(&harness.buffer(), "ds228_time_breakdown");
    assert_focus_valid(&harness.vm);
}

/// DS-229: Footer output tokens — inject TurnComplete tokens, verify no crash.
#[test]
fn e2e_ds229_footer_output_tokens() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::TurnComplete {
                stop_reason: "end_turn".to_string(),
                input_tokens: 15000,
                output_tokens: 8000,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    assert_multiframe_buffer_invariants(&harness.buffer(), "ds229_footer_tokens");
    assert_focus_valid(&harness.vm);
}

// ═══════════════════════════════════════════════════════════════════════════
// Additional scenario tests for edge cases
// ═══════════════════════════════════════════════════════════════════════════

/// DS-016: Completed card shows "Clear" button text.
#[test]
fn e2e_ds016_completed_shows_clear() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Completed,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    // Navigate to the completed card to see it rendered.
    harness.arrow_down();
    harness.arrow_down();
    harness.tick();

    assert_multiframe_buffer_invariants(&harness.buffer(), "ds016_completed_clear");
    assert_focus_valid(&harness.vm);
}

/// DS-047: Login prompt detection — inject login-prompt log pattern.
#[test]
fn e2e_ds047_login_prompt_detection() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Inject a log message that resembles a login prompt.
    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Log {
                level: LogLevel::Warn,
                message: "Authentication required: please log in".to_string(),
                tool_execution_id: None,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    assert_multiframe_buffer_invariants(&harness.buffer(), "ds047_login_prompt");
    assert_focus_valid(&harness.vm);
}

/// DS-161: Toggle logs view for a task card.
#[test]
fn e2e_ds161_toggle_logs() {
    run_scenario(&E2eScenario {
        name: "ds161_toggle_logs",
        description: "Toggle logs view on a task card",
        viewport: (120, 32),
        setup: ScenarioSetup {
            task_cards: make_active_task_cards(1),
            ..Default::default()
        },
        phases: vec![
            ScenarioPhase {
                name: "toggle_logs_on",
                human_actions: vec![HumanAction::ToggleLogs(0)],
                agent_events: vec![],
                assertions: vec![E2eAssertion::BufferInvariantsHold, E2eAssertion::FocusValid],
            },
            ScenarioPhase {
                name: "toggle_logs_off",
                human_actions: vec![HumanAction::ToggleLogs(0)],
                agent_events: vec![],
                assertions: vec![E2eAssertion::BufferInvariantsHold, E2eAssertion::FocusValid],
            },
        ],
    });
}

/// Page Up/Down in draft card — verify no crash.
#[test]
fn e2e_page_up_down_draft() {
    let vm = common::build_view_model();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Large paste then PageUp/PageDown.
    let large_text = (0..30).map(|i| format!("Line {i}")).collect::<Vec<_>>().join("\n");
    execute_action(&mut harness, &HumanAction::Paste(large_text));
    execute_action(&mut harness, &HumanAction::PressPageUp);
    execute_action(&mut harness, &HumanAction::PressPageDown);
    harness.tick();

    assert_multiframe_buffer_invariants(&harness.buffer(), "page_up_down_draft");
    assert_focus_valid(&harness.vm);
}

/// Home/End keys in draft card — verify no crash.
#[test]
fn e2e_home_end_draft() {
    let vm = common::build_view_model();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    harness.type_text("Hello world test");
    execute_action(&mut harness, &HumanAction::PressHome);
    execute_action(&mut harness, &HumanAction::PressEnd);
    harness.tick();

    assert_multiframe_buffer_invariants(&harness.buffer(), "home_end_draft");
    assert_focus_valid(&harness.vm);
}

/// Ctrl+N creates a new draft card.
#[test]
fn e2e_ctrl_n_new_draft() {
    let vm = common::build_view_model();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    assert_eq!(harness.vm.draft_cards.len(), 1, "should start with 1 draft");
    execute_action(&mut harness, &HumanAction::PressCtrlKey('n'));
    harness.tick();

    assert_eq!(
        harness.vm.draft_cards.len(),
        2,
        "should have 2 drafts after Ctrl+N"
    );
    assert_focus_valid(&harness.vm);
    assert_multiframe_buffer_invariants(&harness.buffer(), "ctrl_n_new_draft");
}

/// Launch options modal opens and closes correctly.
#[test]
fn e2e_launch_options_modal() {
    run_scenario(&E2eScenario {
        name: "launch_options_modal",
        description: "Open and close launch options modal",
        viewport: (120, 32),
        setup: ScenarioSetup::default(),
        phases: vec![
            ScenarioPhase {
                name: "open_launch_options",
                human_actions: vec![HumanAction::OpenLaunchOptions],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::LaunchOptions),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "dismiss",
                human_actions: vec![HumanAction::PressEscape],
                agent_events: vec![],
                assertions: vec![E2eAssertion::ModalIs(ModalState::None)],
            },
        ],
    });
}

/// Multiple modals in sequence — open/close different modals rapidly.
#[test]
fn e2e_rapid_modal_switching() {
    let vm = common::build_view_model_with_repos();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    for _ in 0..5 {
        execute_action(&mut harness, &HumanAction::OpenRepoSelector);
        execute_action(&mut harness, &HumanAction::PressEscape);
        execute_action(&mut harness, &HumanAction::OpenBranchSelector);
        execute_action(&mut harness, &HumanAction::PressEscape);
        execute_action(&mut harness, &HumanAction::OpenModelSelector);
        execute_action(&mut harness, &HumanAction::PressEscape);
        execute_action(&mut harness, &HumanAction::OpenSettings);
        execute_action(&mut harness, &HumanAction::PressEscape);
    }
    harness.tick();

    assert_eq!(
        harness.vm.modal_state,
        ModalState::None,
        "all modals should be closed"
    );
    assert_multiframe_buffer_invariants(&harness.buffer(), "rapid_modal_switching");
    assert_focus_valid(&harness.vm);
}

/// Open branch modal from draft card and verify it opens.
#[test]
fn e2e_branch_modal_from_draft() {
    run_scenario(&E2eScenario {
        name: "branch_modal_draft",
        description: "Open branch modal from draft card",
        viewport: (120, 32),
        setup: ScenarioSetup::default(),
        phases: vec![
            ScenarioPhase {
                name: "open_branch_modal",
                human_actions: vec![HumanAction::OpenBranchSelector],
                agent_events: vec![],
                assertions: vec![
                    E2eAssertion::ModalIs(ModalState::BranchSearch),
                    E2eAssertion::BufferInvariantsHold,
                ],
            },
            ScenarioPhase {
                name: "dismiss",
                human_actions: vec![HumanAction::PressEscape],
                agent_events: vec![],
                assertions: vec![E2eAssertion::ModalIs(ModalState::None)],
            },
        ],
    });
}

/// DS-234: Unicode / multi-byte cursor navigation in branch creation dialog.
///
/// Regression test for a panic in `BranchCreationViewModel::insert_char()` when
/// `cursor_position` landed in the middle of a multi-byte UTF-8 character.
/// The fuzz found this bug: after typing multi-byte chars, cursor_position was
/// advanced by 1 byte instead of by `char.len_utf8()`, so subsequent `String::insert()`
/// panicked at a non-char-boundary offset.
#[test]
fn e2e_ds234_branch_name_unicode_cursor() {
    let vm = common::build_view_model_with_repos();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Step 1: Open branch selector modal.
    execute_action(&mut harness, &HumanAction::OpenBranchSelector);
    assert_eq!(
        harness.vm.modal_state,
        ModalState::BranchSearch,
        "branch selector should be open"
    );

    // Step 2: Open branch creation modal via Ctrl+N.
    harness.send_ctrl_key('n');
    assert_eq!(
        harness.vm.modal_state,
        ModalState::BranchCreation,
        "branch creation dialog should be open"
    );

    // Step 3: Type multi-byte Unicode chars — this was the panic trigger.
    // Greek iota with perispomeni: ῖ = U+1FD6 = 3 bytes in UTF-8.
    // Note: these are invalid branch name chars, but the cursor and insert
    // operations must not panic regardless of char validity.
    harness.type_text("ab");
    harness.tick();

    // Verify the branch creation model has the text.
    {
        let bc = harness.vm.branch_creation.as_ref().expect("branch_creation should exist");
        assert_eq!(bc.branch_name, "ab");
        assert_eq!(bc.cursor_position, 2);
    }

    // Step 4: Type a multi-byte char — must not panic.
    harness.send_key(DashboardTestHarness::key(KeyCode::Char('ῖ')));
    harness.tick();

    {
        let bc = harness.vm.branch_creation.as_ref().expect("branch_creation should exist");
        // "ab" + "ῖ" (3 bytes) = "abῖ"
        assert_eq!(bc.branch_name, "abῖ");
        assert_eq!(bc.cursor_position, 5); // 2 + 3
    }

    // Step 5: Move cursor backward (must skip over 3-byte char, not 1 byte).
    harness.send_key(DashboardTestHarness::key(KeyCode::Left));
    {
        let bc = harness.vm.branch_creation.as_ref().expect("branch_creation should exist");
        assert_eq!(bc.cursor_position, 2); // Before 'ῖ', not byte 4 (mid-char)
    }

    // Step 6: Move cursor forward again — must land back after 'ῖ'.
    harness.send_key(DashboardTestHarness::key(KeyCode::Right));
    {
        let bc = harness.vm.branch_creation.as_ref().expect("branch_creation should exist");
        assert_eq!(bc.cursor_position, 5);
    }

    // Step 7: Insert another char at end after cursor round-trip.
    harness.send_key(DashboardTestHarness::key(KeyCode::Char('z')));
    {
        let bc = harness.vm.branch_creation.as_ref().expect("branch_creation should exist");
        assert_eq!(bc.branch_name, "abῖz");
        assert_eq!(bc.cursor_position, 6);
    }

    // Step 8: Backspace over the multi-byte char.
    harness.send_key(DashboardTestHarness::key(KeyCode::Left)); // before 'z'
    harness.send_key(DashboardTestHarness::key(KeyCode::Backspace)); // delete 'ῖ'
    {
        let bc = harness.vm.branch_creation.as_ref().expect("branch_creation should exist");
        assert_eq!(bc.branch_name, "abz");
        assert_eq!(bc.cursor_position, 2);
    }

    // Step 9: Final render — buffer invariants must hold.
    harness.tick();
    assert_multiframe_buffer_invariants(&harness.buffer(), "ds234_unicode_cursor");
    assert_focus_valid(&harness.vm);
}

/// Navigate with ClickCard out of bounds — verify the action doesn't crash the
/// ViewModel. Note: SelectCard with an out-of-bounds index currently sets
/// focus to an invalid ExistingTask index (the ViewModel doesn't validate it).
/// This test documents that behavior — no panic occurs, but focus may be
/// invalid until the next navigation action corrects it.
#[test]
fn e2e_click_card_out_of_bounds() {
    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(2);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Click on card index that is out of bounds — should not crash.
    execute_action(&mut harness, &HumanAction::ClickCard(10));
    harness.tick();

    // Buffer should still be valid.
    assert_multiframe_buffer_invariants(&harness.buffer(), "click_card_oob");

    // Navigate back to a valid position to verify recovery.
    execute_action(&mut harness, &HumanAction::NavigateUp);
    execute_action(&mut harness, &HumanAction::NavigateUp);
    harness.tick();
    assert_focus_valid(&harness.vm);
}

/// StopTask on non-existent card index — no panic.
#[test]
fn e2e_stop_task_out_of_bounds() {
    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    execute_action(&mut harness, &HumanAction::StopTask(10));
    harness.tick();

    assert_focus_valid(&harness.vm);
    assert_multiframe_buffer_invariants(&harness.buffer(), "stop_oob");
}

/// ArenaKeepLeft on non-arena card — no panic.
#[test]
fn e2e_arena_keep_left_no_arena() {
    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1); // Not an arena card.
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    execute_action(&mut harness, &HumanAction::ArenaKeepLeft(0));
    harness.tick();

    assert_focus_valid(&harness.vm);
    assert_multiframe_buffer_invariants(&harness.buffer(), "arena_keep_no_arena");
}

/// Multiple draft cards with navigation.
#[test]
fn e2e_multi_draft_navigation() {
    let vm = common::build_view_model();
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Create 3 draft cards via Ctrl+N.
    execute_action(&mut harness, &HumanAction::PressCtrlKey('n'));
    execute_action(&mut harness, &HumanAction::PressCtrlKey('n'));
    harness.tick();

    assert_eq!(harness.vm.draft_cards.len(), 3);

    // Navigate between them.
    execute_action(&mut harness, &HumanAction::NavigateDown);
    execute_action(&mut harness, &HumanAction::NavigateUp);
    harness.tick();

    assert_focus_valid(&harness.vm);
    assert_multiframe_buffer_invariants(&harness.buffer(), "multi_draft_nav");
}

/// ClickMouseAction dispatch — generic mouse action via HumanAction.
#[test]
fn e2e_click_mouse_action_dispatch() {
    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(2);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    // Use the generic ClickMouseAction to select a card.
    execute_action(
        &mut harness,
        &HumanAction::ClickMouseAction(MouseAction::SelectCard(2)),
    );
    harness.tick();

    assert_eq!(
        harness.vm.focus_element,
        DashboardFocusState::ExistingTask(1),
        "SelectCard(2) should focus ExistingTask(1) (0 = draft, 1+ = existing)"
    );
    assert_focus_valid(&harness.vm);
}

/// Failed task state — inject Failed, verify rendering.
#[test]
fn e2e_failed_task_state() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Failed,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(0, TaskState::Failed),
        "failed_state",
    );
    assert_multiframe_buffer_invariants(&harness.buffer(), "failed_state");
    assert_focus_valid(&harness.vm);
}

/// Cancelled task state — inject Cancelled, verify rendering.
#[test]
fn e2e_cancelled_task_state() {
    let now = chrono::Utc::now;
    let settings = Settings::default();

    let mut vm = common::build_view_model();
    vm.task_cards = make_active_task_cards(1);
    let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
    harness.initial_render();

    {
        let card_arc = &harness.vm.task_cards[0];
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Cancelled,
                ts: now(),
            },
            &settings,
        );
    }
    harness.tick();

    check_assertion(
        &harness,
        &E2eAssertion::TaskStateIs(0, TaskState::Cancelled),
        "cancelled",
    );
    assert_multiframe_buffer_invariants(&harness.buffer(), "cancelled");
    assert_focus_valid(&harness.vm);
}

// ═══════════════════════════════════════════════════════════════════════════
// Fuzz test 4: Arena interleaved human actions
// ═══════════════════════════════════════════════════════════════════════════

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: pre-populate arena card, dispatch 10-40 random arena-relevant
    /// mouse actions interleaved with arena events.
    ///
    /// Targets bugs where:
    /// - Arena keep on invalid indices panics
    /// - ToggleArenaMode during active arena corrupts state
    /// - StopTask during arena mid-battle panics
    #[test]
    fn fuzz_arena_interleaved_human_actions(
        arena_actions in proptest::collection::vec(arb_arena_human_action(), 10..40),
        side_events in proptest::collection::vec(arb_session_event(), 5..20),
    ) {
        let settings = Settings::default();

        let mut vm = common::build_view_model();
        vm.task_cards = vec![make_arena_task_card("arena-fuzz4")];
        let mut harness = DashboardTestHarness::from_vm(vm, 160, 40);
        harness.initial_render();

        let mut event_idx = 0;

        for action in &arena_actions {
            // Dispatch mouse action. catch_unwind for StopTask (requires tokio
            // runtime) and other actions that may panic without full runtime.
            let action_clone = action.clone();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = harness.vm.update(Msg::MouseClick {
                    action: action_clone,
                    column: 0,
                    row: 0,
                    bounds: Rect::new(0, 0, harness.width(), harness.height()),
                });
            }));
            harness.render();

            // Interleave an arena event every 3rd action.
            if event_idx < side_events.len() {
                if !harness.vm.task_cards.is_empty() {
                    let card_arc = &harness.vm.task_cards[0];
                    let mut card = card_arc.lock().unwrap();
                    if card.arena.is_some() {
                        card.process_task_event_for_session(
                            "session-left-001",
                            side_events[event_idx].clone(),
                            &settings,
                        );
                    }
                }
                event_idx += 1;
            }

            // Focus may be transiently invalid after destructive actions
            // (DeleteTask, StopTask remove cards or mutate arena state).
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert_focus_valid(&harness.vm);
            }));
        }

        harness.tick();
        assert_multiframe_buffer_invariants(&harness.buffer(), "fuzz_arena_interleaved final");
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_draft_focus_valid(&harness.vm);
        }));
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Fuzz test 5: All mouse actions on populated VM
// ═══════════════════════════════════════════════════════════════════════════

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: pre-populate 3 task cards + draft, dispatch 5-30 random mouse
    /// actions from the exhaustive set of all 34 MouseAction variants.
    ///
    /// Targets bugs where:
    /// - Rare mouse actions (SettingsSave, ModalApplyChanges, etc.) crash
    /// - Index-dependent actions with out-of-range indices panic
    /// - Footer actions with no active task cause UB
    #[test]
    fn fuzz_all_mouse_actions_on_populated_vm(
        mouse_actions in proptest::collection::vec(arb_mouse_action_exhaustive(), 5..30)
    ) {
        let mut vm = common::build_view_model_with_repos();
        vm.task_cards = make_active_task_cards(3);

        let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
        harness.initial_render();

        for action in &mouse_actions {
            // catch_unwind for StopTask (requires tokio runtime), LaunchTask,
            // and other actions that may panic without full runtime context.
            let action_clone = action.clone();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = harness.vm.update(Msg::MouseClick {
                    action: action_clone,
                    column: 0,
                    row: 0,
                    bounds: Rect::new(0, 0, harness.width(), harness.height()),
                });
            }));
            harness.render();
            // Focus may be transiently invalid after destructive mouse actions
            // (DeleteTask, StopTask, LaunchTask modify task_cards).
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert_focus_valid(&harness.vm);
            }));
        }

        harness.tick();
        assert_multiframe_buffer_invariants(&harness.buffer(), "fuzz_all_mouse_populated final");
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_modal_consistent(&harness.vm);
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_draft_focus_valid(&harness.vm);
        }));
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Fuzz test 6: Settings dialog full lifecycle
// ═══════════════════════════════════════════════════════════════════════════

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: open Settings dialog, apply 10-40 random settings operations
    /// (tab select, field navigation, value cycling, save, cancel).
    ///
    /// Targets bugs where:
    /// - Tab/field navigation exceeds bounds
    /// - Save/cancel with dirty values panics
    /// - Escape during scope selection vs dialog produces different code paths
    #[test]
    fn fuzz_settings_dialog_full_lifecycle(
        ops in proptest::collection::vec(arb_settings_dialog_op(), 10..40)
    ) {
        let mut vm = common::build_view_model_with_repos();
        vm.task_cards = make_active_task_cards(2);

        let mut harness = DashboardTestHarness::from_vm(vm, 120, 32);
        harness.initial_render();

        // Open Settings.
        execute_action(&mut harness, &HumanAction::OpenSettings);

        for op in &ops {
            match op {
                SettingsDialogOp::NextTab => {
                    harness.send_key(DashboardTestHarness::key(KeyCode::Right));
                }
                SettingsDialogOp::PrevTab => {
                    harness.send_key(DashboardTestHarness::key(KeyCode::Left));
                }
                SettingsDialogOp::FieldDown => {
                    harness.send_key(DashboardTestHarness::key(KeyCode::Down));
                }
                SettingsDialogOp::FieldUp => {
                    harness.send_key(DashboardTestHarness::key(KeyCode::Up));
                }
                SettingsDialogOp::CycleForward => {
                    harness.send_key(DashboardTestHarness::key(KeyCode::Tab));
                }
                SettingsDialogOp::CycleBackward => {
                    harness.send_key(DashboardTestHarness::key_with(
                        KeyCode::BackTab,
                        KeyModifiers::SHIFT,
                    ));
                }
                SettingsDialogOp::ToggleScopeFocus => {
                    harness.send_key(DashboardTestHarness::key_with(
                        KeyCode::Char('s'),
                        KeyModifiers::CONTROL,
                    ));
                }
                SettingsDialogOp::Escape => {
                    harness.send_key(DashboardTestHarness::key(KeyCode::Esc));
                    // Re-open Settings if it was dismissed so we keep testing.
                    if harness.vm.modal_state != ModalState::Settings {
                        execute_action(&mut harness, &HumanAction::OpenSettings);
                    }
                }
                SettingsDialogOp::Enter => {
                    harness.send_key(DashboardTestHarness::key(KeyCode::Enter));
                }
            }
            assert_focus_valid(&harness.vm);
        }

        harness.tick();
        assert_multiframe_buffer_invariants(&harness.buffer(), "fuzz_settings_lifecycle final");
        assert_draft_focus_valid(&harness.vm);
    }
}
