// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interleaved task-event + UI-input fuzz tests.
//!
//! In production, background task events (status transitions, log messages,
//! thought updates) arrive concurrently with user keyboard/mouse input. The
//! existing fuzz tests exercise these axes independently:
//!
//! - `fuzz_viewmodel_tests.rs` — keyboard/mouse input only (no task events)
//! - `concurrent_render_tests.rs` — task events only (no keyboard input)
//!
//! This file fills the gap by **interleaving** both: random `SessionEvent`
//! processing on task cards alongside keyboard/mouse input on the ViewModel,
//! with periodic renders and invariant checks. This catches bugs where:
//!
//! 1. Focus references a card whose `card_type` changed (Active → Completed)
//!    mid-navigation, leaving stale activity entries
//! 2. Scroll offset becomes stale after task events grow/shrink card heights
//!    between renders
//! 3. Arena state mutations race with Tab-navigation through card elements

mod common;
mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_core::SessionEvent;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::DashboardFocusState;
use ah_tui::view_model::task_execution::{
    ArenaSide, ArenaTaskViewModel, TaskCardType, TaskExecutionFocusState, TaskExecutionViewModel,
    TaskMetadataViewModel,
};
use crossterm::event::KeyEvent;
use proptest::prelude::*;

use support::buffer_invariants::assert_buffer_invariants;
use support::dashboard_render::{PersistentTerminal, render_dashboard_buffer};
use support::proptest_strategies::{
    arb_key_event, arb_session_event, assert_draft_focus_valid, assert_focus_valid,
};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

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
/// The left side is Claude, the right side is Codex — satisfying the arena
/// requirement of different `AgentSoftware` types. Session IDs are pre-assigned
/// so that `process_task_event_for_session` can route events to each side.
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
    // Pre-assign session IDs so events can be routed to each side.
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
        title: format!("Arena: {}", task_id),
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

/// Assert that task cards are internally consistent after event processing.
///
/// Checks that each card's mutex is not poisoned, and that the card_type
/// and state are coherent (e.g., Completed cards have Completed state).
fn assert_task_cards_consistent(cards: &[Arc<Mutex<TaskExecutionViewModel>>], context: &str) {
    for (i, card_arc) in cards.iter().enumerate() {
        let card = card_arc.lock().unwrap_or_else(|e| {
            panic!(
                "task card {} mutex poisoned in context '{}': {}",
                i, context, e
            )
        });
        // Verify state/card_type coherence: Completed state should have
        // Completed card_type, and Active card_type should not have a
        // terminal state (unless it's a transitional state like Stopping).
        match &card.card_type {
            TaskCardType::Completed { .. } | TaskCardType::Merged { .. } => {
                assert!(
                    matches!(
                        card.task.state,
                        TaskState::Completed
                            | TaskState::Failed
                            | TaskState::Cancelled
                            | TaskState::Merged
                    ),
                    "card {} has terminal card_type but state {:?} in context '{}'",
                    i,
                    card.task.state,
                    context,
                );
            }
            TaskCardType::Active { .. } => {
                // Active cards may have any non-terminal state, or terminal
                // states that haven't been promoted yet (race between event
                // processing and card_type promotion). We just verify the
                // card is accessible.
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Interleaved operation enum for proptest
// ---------------------------------------------------------------------------

/// An operation that can be performed during interleaved fuzz testing.
///
/// Using an explicit enum instead of tuples makes proptest shrinking more
/// effective — it can remove entire operations rather than trying to shrink
/// their fields independently.
#[derive(Debug, Clone)]
enum InterleavedOp {
    /// Send a key event to the ViewModel's input handler.
    KeyEvent(KeyEvent),
    /// Process a session event on a specific task card (by index modulo card count).
    TaskEvent {
        card_idx: usize,
        event: SessionEvent,
    },
    /// Call handle_tick() to exercise auto-save timers.
    Tick,
    /// Render the dashboard and check buffer invariants.
    Render,
}

/// Proptest strategy for generating interleaved operations.
///
/// The weights are tuned to produce a realistic mix:
/// - 40% key events (user is actively navigating)
/// - 40% task events (background events arrive frequently)
/// - 10% ticks (periodic timer)
/// - 10% renders (UI refresh)
fn arb_interleaved_op() -> impl Strategy<Value = InterleavedOp> {
    prop_oneof![
        4 => arb_key_event().prop_map(InterleavedOp::KeyEvent),
        4 => (0usize..10, arb_session_event()).prop_map(|(card_idx, event)| {
            InterleavedOp::TaskEvent { card_idx, event }
        }),
        1 => Just(InterleavedOp::Tick),
        1 => Just(InterleavedOp::Render),
    ]
}

/// Proptest strategy for arena-specific interleaved operations.
///
/// Like `arb_interleaved_op` but replaces `TaskEvent` with session-routed
/// arena events that target specific sides (left/right).
#[derive(Debug, Clone)]
enum ArenaInterleavedOp {
    KeyEvent(KeyEvent),
    /// Process a session event routed to a specific arena side via session_id.
    ArenaEvent {
        /// Which side to target: 0 = left, 1 = right.
        side: u8,
        event: SessionEvent,
    },
    Tick,
    Render,
}

fn arb_arena_interleaved_op() -> impl Strategy<Value = ArenaInterleavedOp> {
    prop_oneof![
        4 => arb_key_event().prop_map(ArenaInterleavedOp::KeyEvent),
        4 => (0u8..2, arb_session_event()).prop_map(|(side, event)| {
            ArenaInterleavedOp::ArenaEvent { side, event }
        }),
        1 => Just(ArenaInterleavedOp::Tick),
        1 => Just(ArenaInterleavedOp::Render),
    ]
}

// ---------------------------------------------------------------------------
// Test 1: Interleaved task events and key input
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: interleave SessionEvent processing on task cards with keyboard
    /// input on the ViewModel, then render and check invariants.
    ///
    /// This simulates real dashboard usage where background task events arrive
    /// while the user navigates. After each operation, ViewModel focus
    /// invariants are verified. Every few operations, the dashboard is rendered
    /// and buffer invariants are checked.
    ///
    /// Targets bugs where:
    /// - A Status{Completed} event changes card_type while the user navigates
    /// - Log/Thought events grow activity_entries, changing card heights
    /// - Scroll offset goes stale between renders
    #[test]
    fn fuzz_interleaved_task_events_and_keys(
        ops in proptest::collection::vec(arb_interleaved_op(), 20..80)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        // Populate with 3 active task cards that can receive events.
        vm.task_cards = make_active_task_cards(3);

        let card_ids: Vec<String> = vm
            .task_cards
            .iter()
            .map(|c| c.lock().unwrap().id.clone())
            .collect();

        let mut render_count = 0u32;

        for (step, op) in ops.iter().enumerate() {
            match op {
                InterleavedOp::KeyEvent(key) => {
                    let _ = vm.handle_key_event(*key);
                }
                InterleavedOp::TaskEvent { card_idx, event } => {
                    // Route to an existing card (modulo card count, since cards
                    // may have been removed by prior operations).
                    if !card_ids.is_empty() {
                        let idx = card_idx % card_ids.len();
                        vm.process_task_event(&card_ids[idx], event.clone());
                    }
                }
                InterleavedOp::Tick => {
                    let _ = vm.handle_tick();
                }
                InterleavedOp::Render => {
                    let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
                    assert_buffer_invariants(
                        &buffer,
                        &format!("interleaved render #{} at step {}", render_count, step),
                    );
                    render_count += 1;
                }
            }

            // Core invariants after every operation.
            assert_focus_valid(&vm);
            assert_draft_focus_valid(&vm);
        }

        // Final render + task card consistency check.
        let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
        assert_buffer_invariants(&buffer, "interleaved final render");
        assert_task_cards_consistent(&vm.task_cards, "interleaved final");
    }
}

// ---------------------------------------------------------------------------
// Test 2: Interleaved events with multi-frame persistent terminal
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: same interleaving as Test 1, but uses PersistentTerminal (multi-frame
    /// diff path) to catch stale cells that survive partial frame updates when
    /// task card content changes between renders.
    ///
    /// The real dashboard uses a single Terminal for its entire lifetime — every
    /// draw() after the first only re-sends cells that changed between frames.
    /// Creating a fresh Terminal per render bypasses this diff logic, so bugs
    /// where stale cells persist are invisible without PersistentTerminal.
    #[test]
    fn fuzz_interleaved_events_multiframe(
        ops in proptest::collection::vec(arb_interleaved_op(), 20..60)
    ) {
        use support::buffer_invariants::assert_multiframe_buffer_invariants;

        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut term = PersistentTerminal::new(120, 32);

        // Populate with 3 active task cards.
        vm.task_cards = make_active_task_cards(3);

        let card_ids: Vec<String> = vm
            .task_cards
            .iter()
            .map(|c| c.lock().unwrap().id.clone())
            .collect();

        // Initial render to prime the double-buffer.
        term.draw(&mut vm, &theme);

        let mut render_count = 0u32;

        for (step, op) in ops.iter().enumerate() {
            match op {
                InterleavedOp::KeyEvent(key) => {
                    let _ = vm.handle_key_event(*key);
                }
                InterleavedOp::TaskEvent { card_idx, event } => {
                    if !card_ids.is_empty() {
                        let idx = card_idx % card_ids.len();
                        vm.process_task_event(&card_ids[idx], event.clone());
                    }
                }
                InterleavedOp::Tick => {
                    let _ = vm.handle_tick();
                }
                InterleavedOp::Render => {
                    term.draw(&mut vm, &theme);
                    let buffer = term.buffer();
                    assert_multiframe_buffer_invariants(
                        &buffer,
                        &format!("multiframe render #{} at step {}", render_count, step),
                    );
                    render_count += 1;
                }
            }

            assert_focus_valid(&vm);
            assert_draft_focus_valid(&vm);
        }

        // Final multi-frame render.
        term.draw(&mut vm, &theme);
        let buffer = term.buffer();
        assert_multiframe_buffer_invariants(&buffer, "multiframe final render");
        assert_task_cards_consistent(&vm.task_cards, "multiframe final");
    }
}

// ---------------------------------------------------------------------------
// Test 3: Interleaved arena events and key input
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: create an arena task card, then interleave key events with
    /// session events routed to left/right arena sides.
    ///
    /// This targets the arena-specific event processing path where:
    /// - Events are routed by session_id to left or right side
    /// - Status transitions on individual sides update combined_arena_state
    /// - Tab/Enter/Esc navigation through the card may reference stale arena state
    ///
    /// After each render, arena gap cleanliness is checked to catch stale
    /// cells in the 1-column gap between left and right arena panes.
    #[test]
    fn fuzz_interleaved_arena_events_and_keys(
        ops in proptest::collection::vec(arb_arena_interleaved_op(), 20..60)
    ) {
        use support::buffer_invariants::assert_buffer_invariants;

        let theme = Theme::default();
        let settings = Settings::default();
        let mut vm = common::build_view_model();

        // Add an arena task card.
        let arena_card = make_arena_task_card("arena-task-001");
        vm.task_cards.push(arena_card);

        // Focus on the existing task card area to exercise card navigation.
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let session_ids = ["session-left-001", "session-right-001"];

        let mut render_count = 0u32;

        for (step, op) in ops.iter().enumerate() {
            match op {
                ArenaInterleavedOp::KeyEvent(key) => {
                    let _ = vm.handle_key_event(*key);
                }
                ArenaInterleavedOp::ArenaEvent { side, event } => {
                    let session_id = session_ids[(*side as usize) % 2];
                    // Route the event through the arena's session-based path.
                    // We lock the card directly to call process_task_event_for_session,
                    // which is how the real event loop works.
                    if let Some(card_arc) = vm.task_cards.first() {
                        let mut card = card_arc.lock().unwrap();
                        card.process_task_event_for_session(
                            session_id,
                            event.clone(),
                            &settings,
                        );
                    }
                }
                ArenaInterleavedOp::Tick => {
                    let _ = vm.handle_tick();
                }
                ArenaInterleavedOp::Render => {
                    let buffer = render_dashboard_buffer(&mut vm, 160, 40, &theme);
                    assert_buffer_invariants(
                        &buffer,
                        &format!("arena render #{} at step {}", render_count, step),
                    );
                    render_count += 1;
                }
            }

            assert_focus_valid(&vm);
            assert_draft_focus_valid(&vm);
        }

        // Final render.
        let buffer = render_dashboard_buffer(&mut vm, 160, 40, &theme);
        assert_buffer_invariants(&buffer, "arena final render");

        // Verify the arena card is still accessible and internally consistent.
        if let Some(card_arc) = vm.task_cards.first() {
            let card = card_arc.lock().expect("arena card not poisoned");
            assert!(
                card.arena.is_some(),
                "arena field should still be present after event processing"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Test 4: Arena collapse after keep — fuzz events then collapse
// ---------------------------------------------------------------------------

/// Operations for the arena collapse fuzz test. These include events before
/// and after the keep/collapse transition, ensuring the card remains
/// consistent whether it's in arena or collapsed (single-agent) mode.
#[derive(Debug, Clone)]
enum ArenaCollapseOp {
    /// Send a session event to a specific arena side.
    ArenaEvent {
        side: u8,
        event: SessionEvent,
    },
    /// Mark a winner and attempt collapse (simulates the "keep" action).
    MarkWinnerAndCollapse {
        winner_side: u8,
    },
    /// Send a terminal status to the loser side (triggers collapse).
    StopLoser,
    KeyEvent(KeyEvent),
    Render,
}

fn arb_arena_collapse_op() -> impl Strategy<Value = ArenaCollapseOp> {
    prop_oneof![
        5 => (0u8..2, arb_session_event()).prop_map(|(side, event)| {
            ArenaCollapseOp::ArenaEvent { side, event }
        }),
        2 => arb_key_event().prop_map(ArenaCollapseOp::KeyEvent),
        1 => (0u8..2).prop_map(|winner_side| {
            ArenaCollapseOp::MarkWinnerAndCollapse { winner_side }
        }),
        1 => Just(ArenaCollapseOp::StopLoser),
        1 => Just(ArenaCollapseOp::Render),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: exercise the arena winner marking flow.
    ///
    /// This test creates an arena card, interleaves events, then triggers
    /// the "keep" flow (mark winner). Arena persists (no collapse), and the
    /// test continues to send events and render, verifying that:
    ///
    /// 1. The card is always renderable (no panic in render_arena_side).
    /// 2. Arena persists after winner is marked — `card.arena` is always Some.
    /// 3. Focus invariants hold throughout the entire sequence.
    #[test]
    fn fuzz_arena_collapse_events_and_keys(
        ops in proptest::collection::vec(arb_arena_collapse_op(), 20..80)
    ) {
        let theme = Theme::default();
        let settings = Settings::default();
        let mut vm = common::build_view_model();

        let arena_card = make_arena_task_card("arena-collapse-001");
        vm.task_cards.push(arena_card);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let session_ids = ["session-left-001", "session-right-001"];

        // Track which side is the winner (if any).
        let mut winner_side: Option<ArenaSide> = None;
        let mut render_count = 0u32;

        for (step, op) in ops.iter().enumerate() {
            match op {
                ArenaCollapseOp::ArenaEvent { side, event } => {
                    let session_id = session_ids[(*side as usize) % 2];
                    if let Some(card_arc) = vm.task_cards.first() {
                        let mut card = card_arc.lock().unwrap();
                        card.process_task_event_for_session(
                            session_id,
                            event.clone(),
                            &settings,
                        );
                    }
                }
                ArenaCollapseOp::MarkWinnerAndCollapse { winner_side: ws } => {
                    if let Some(card_arc) = vm.task_cards.first() {
                        let mut card = card_arc.lock().unwrap();
                        // Only mark winner if arena is still present and not yet finalized.
                        if let Some(arena) = card.arena.as_ref() {
                            if !arena.is_finalized() {
                                let side = if *ws == 0 {
                                    ArenaSide::Left
                                } else {
                                    ArenaSide::Right
                                };
                                card.mark_arena_winner(side);
                                winner_side = Some(side);
                                // Arena no longer collapses — both sides persist.
                            }
                        }
                    }
                }
                ArenaCollapseOp::StopLoser => {
                    if let Some(card_arc) = vm.task_cards.first() {
                        let mut card = card_arc.lock().unwrap();
                        if card.arena.is_some() {
                            // Stop the loser side (opposite of winner, or right by default).
                            let loser_session = match winner_side {
                                Some(ArenaSide::Left) => "session-right-001",
                                Some(ArenaSide::Right) => "session-left-001",
                                None => "session-right-001", // no winner yet
                            };
                            card.process_task_event_for_session(
                                loser_session,
                                SessionEvent::Status {
                                    status: TaskState::Stopped,
                                    ts: chrono::Utc::now(),
                                },
                                &settings,
                            );
                        }
                    }
                }
                ArenaCollapseOp::KeyEvent(key) => {
                    let _ = vm.handle_key_event(*key);
                }
                ArenaCollapseOp::Render => {
                    let buffer = render_dashboard_buffer(&mut vm, 160, 40, &theme);
                    assert_buffer_invariants(
                        &buffer,
                        &format!(
                            "arena-collapse render #{} at step {}",
                            render_count, step
                        ),
                    );
                    render_count += 1;
                }
            }

            // Focus invariants must hold regardless of arena/collapsed state.
            assert_focus_valid(&vm);
            assert_draft_focus_valid(&vm);

            // Arena no longer collapses — it should always be Some if the card
            // exists and wasn't deleted by a key event.
            if let Some(card_arc) = vm.task_cards.first() {
                let card = card_arc.lock().unwrap();
                assert!(
                    card.arena.is_some(),
                    "arena should persist (no collapse) at step {}",
                    step,
                );
            }
        }

        // Final render — card should be renderable in whatever state it ended up in.
        let buffer = render_dashboard_buffer(&mut vm, 160, 40, &theme);
        assert_buffer_invariants(&buffer, "arena-collapse final render");

        // Arena should always persist — no collapse.
        if let Some(card_arc) = vm.task_cards.first() {
            let card = card_arc.lock().expect("card not poisoned after collapse fuzz");
            assert!(card.arena.is_some(), "arena should persist after fuzz");
        }
    }
}

// ---------------------------------------------------------------------------
// Test 5: Multiple arena cards with navigation
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: create multiple arena task cards and a non-arena card, then
    /// interleave key navigation with session events on all cards.
    ///
    /// This targets bugs where:
    /// - Navigation between arena cards (Up/Down/Tab) references stale indices
    ///   after one card collapses or changes card_type
    /// - Focus on ExistingTask(N) becomes invalid when earlier cards are removed
    /// - Events on one arena card interfere with another's state
    #[test]
    fn fuzz_multiple_arena_cards_with_navigation(
        ops in proptest::collection::vec(arb_arena_interleaved_op(), 20..60)
    ) {
        let theme = Theme::default();
        let settings = Settings::default();
        let mut vm = common::build_view_model();

        // Add 2 arena cards and 1 non-arena card.
        let arena1 = make_arena_task_card("multi-arena-001");
        let arena2 = make_arena_task_card("multi-arena-002");
        let non_arena = make_active_task_cards(1);

        vm.task_cards.push(arena1);
        vm.task_cards.push(arena2);
        vm.task_cards.extend(non_arena);

        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Session IDs for each arena card. Both arena cards use the same IDs
        // because make_arena_task_card pre-assigns "session-left-001"/"session-right-001".
        let arena_session_ids = ["session-left-001", "session-right-001"];

        let mut render_count = 0u32;

        for (step, op) in ops.iter().enumerate() {
            match op {
                ArenaInterleavedOp::KeyEvent(key) => {
                    let _ = vm.handle_key_event(*key);
                }
                ArenaInterleavedOp::ArenaEvent { side, event } => {
                    // Route to one of the two arena cards alternately.
                    let card_idx = step % 2; // Alternate between card 0 and 1
                    let session_id = arena_session_ids[(*side as usize) % 2];

                    if let Some(card_arc) = vm.task_cards.get(card_idx) {
                        let mut card = card_arc.lock().unwrap();
                        card.process_task_event_for_session(
                            session_id,
                            event.clone(),
                            &settings,
                        );
                    }
                }
                ArenaInterleavedOp::Tick => {
                    let _ = vm.handle_tick();
                }
                ArenaInterleavedOp::Render => {
                    let buffer = render_dashboard_buffer(&mut vm, 160, 50, &theme);
                    assert_buffer_invariants(
                        &buffer,
                        &format!(
                            "multi-arena render #{} at step {}",
                            render_count, step
                        ),
                    );
                    render_count += 1;
                }
            }

            assert_focus_valid(&vm);
            assert_draft_focus_valid(&vm);
        }

        // Final render.
        let buffer = render_dashboard_buffer(&mut vm, 160, 50, &theme);
        assert_buffer_invariants(&buffer, "multi-arena final render");

        // All 3 cards should be accessible.
        for (i, card_arc) in vm.task_cards.iter().enumerate() {
            let _card = card_arc
                .lock()
                .unwrap_or_else(|e| panic!("card {} poisoned: {}", i, e));
        }
    }
}

// ---------------------------------------------------------------------------
// Test 6: Post-collapse event filtering fuzz
// ---------------------------------------------------------------------------

/// Operations for the post-collapse event filtering fuzz test.
///
/// This test focuses specifically on the phase AFTER arena collapse, sending
/// events from both winner and loser session IDs to verify that the
/// `collapsed_winner_session_id` filtering correctly drops loser events.
#[derive(Debug, Clone)]
enum PostCollapseOp {
    /// Send an event using the winner's session_id (should be processed).
    WinnerEvent(SessionEvent),
    /// Send an event using the loser's session_id (should be dropped).
    LoserEvent(SessionEvent),
    /// Send a key event.
    KeyEvent(KeyEvent),
    /// Render and check invariants.
    Render,
}

fn arb_post_collapse_op() -> impl Strategy<Value = PostCollapseOp> {
    prop_oneof![
        3 => arb_session_event().prop_map(PostCollapseOp::WinnerEvent),
        3 => arb_session_event().prop_map(PostCollapseOp::LoserEvent),
        2 => arb_key_event().prop_map(PostCollapseOp::KeyEvent),
        1 => Just(PostCollapseOp::Render),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: exercise the post-collapse phase where the loser's broadcast
    /// channel may still deliver stale events.
    ///
    /// This tests the `try_collapse_arena_to_winner()` utility function path,
    /// not the normal flow (which no longer collapses). Sets up an arena,
    /// marks a winner, forces collapse via the utility function, then sends a
    /// random mix of winner and loser events. Verifies that:
    ///
    /// 1. Winner events are processed normally (tokens accumulate, state changes).
    /// 2. Loser events are silently dropped (no state corruption, no panic).
    /// 3. The card remains renderable throughout.
    /// 4. Focus invariants hold.
    #[test]
    fn fuzz_post_collapse_event_filtering(
        ops in proptest::collection::vec(arb_post_collapse_op(), 20..60)
    ) {
        let theme = Theme::default();
        let settings = Settings::default();
        let mut vm = common::build_view_model();

        let arena_card = make_arena_task_card("post-collapse-fuzz-001");
        vm.task_cards.push(arena_card);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Start both sides running.
        {
            let mut card = vm.task_cards[0].lock().unwrap();
            card.process_task_event_for_session(
                "session-left-001",
                SessionEvent::Status { status: TaskState::Running, ts: chrono::Utc::now() },
                &settings,
            );
            card.process_task_event_for_session(
                "session-right-001",
                SessionEvent::Status { status: TaskState::Running, ts: chrono::Utc::now() },
                &settings,
            );

            // Mark left as winner, cancel right, then force collapse via the
            // utility function (normal flow no longer collapses).
            card.mark_arena_winner(ArenaSide::Left);
            card.process_task_event_for_session(
                "session-right-001",
                SessionEvent::Status { status: TaskState::Cancelled, ts: chrono::Utc::now() },
                &settings,
            );
            let _ = card.try_collapse_arena_to_winner();
            assert!(card.arena.is_none(), "arena should be collapsed before fuzz phase");
            assert_eq!(
                card.collapsed_winner_session_id.as_deref(),
                Some("session-left-001"),
            );
        }

        let mut render_count = 0u32;

        for (step, op) in ops.iter().enumerate() {
            match op {
                PostCollapseOp::WinnerEvent(event) => {
                    // Guard: key events may have deleted the card.
                    if let Some(card_arc) = vm.task_cards.first() {
                        let mut card = card_arc.lock().unwrap();
                        card.process_task_event_for_session(
                            "session-left-001",
                            event.clone(),
                            &settings,
                        );
                    }
                }
                PostCollapseOp::LoserEvent(event) => {
                    if let Some(card_arc) = vm.task_cards.first() {
                        let mut card = card_arc.lock().unwrap();
                        card.process_task_event_for_session(
                            "session-right-001",
                            event.clone(),
                            &settings,
                        );
                    }
                }
                PostCollapseOp::KeyEvent(key) => {
                    let _ = vm.handle_key_event(*key);
                }
                PostCollapseOp::Render => {
                    let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
                    assert_buffer_invariants(
                        &buffer,
                        &format!(
                            "post-collapse render #{} at step {}",
                            render_count, step
                        ),
                    );
                    render_count += 1;
                }
            }

            assert_focus_valid(&vm);
            assert_draft_focus_valid(&vm);
        }

        // Final render.
        let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
        assert_buffer_invariants(&buffer, "post-collapse final render");

        // Card should still be accessible (if it wasn't deleted by key events).
        if let Some(card_arc) = vm.task_cards.first() {
            let card = card_arc.lock().expect("card not poisoned");
            assert!(card.arena.is_none(), "arena must remain collapsed");
        }
    }
}

// ---------------------------------------------------------------------------
// Test 7: Mixed arena + non-arena cards with concurrent events
// ---------------------------------------------------------------------------

/// Operations for the mixed card type fuzz test.
#[derive(Debug, Clone)]
enum MixedCardOp {
    /// Send a key event.
    KeyEvent(KeyEvent),
    /// Send a session event to a specific card (by index modulo card count).
    /// For arena cards, it's routed through process_task_event_for_session.
    /// For non-arena cards, it's routed through process_task_event.
    CardEvent {
        card_idx: usize,
        /// 0 = left, 1 = right (only used for arena cards).
        side: u8,
        event: SessionEvent,
    },
    /// Trigger a tick.
    Tick,
    /// Render.
    Render,
}

fn arb_mixed_card_op() -> impl Strategy<Value = MixedCardOp> {
    prop_oneof![
        3 => arb_key_event().prop_map(MixedCardOp::KeyEvent),
        5 => (0usize..4, 0u8..2, arb_session_event()).prop_map(|(card_idx, side, event)| {
            MixedCardOp::CardEvent { card_idx, side, event }
        }),
        1 => Just(MixedCardOp::Tick),
        1 => Just(MixedCardOp::Render),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: create a mix of arena and non-arena cards, then interleave
    /// events on all of them with keyboard navigation.
    ///
    /// This targets bugs where:
    /// - Arena-specific event routing (session_id-based) interferes with
    ///   non-arena cards that use the simpler process_task_event path
    /// - Navigation between arena and non-arena cards produces invalid focus
    /// - Rendering a mix of arena (split-screen) and non-arena (single) cards
    ///   produces buffer corruption
    #[test]
    fn fuzz_mixed_arena_and_non_arena_cards(
        ops in proptest::collection::vec(arb_mixed_card_op(), 20..60)
    ) {
        let theme = Theme::default();
        let settings = Settings::default();
        let mut vm = common::build_view_model();

        // Card 0: arena
        let arena = make_arena_task_card("mixed-arena-001");
        // Cards 1-2: non-arena
        let non_arena = make_active_task_cards(2);
        // Card 3: another arena
        let arena2 = make_arena_task_card("mixed-arena-002");

        vm.task_cards.push(arena);
        vm.task_cards.extend(non_arena);
        vm.task_cards.push(arena2);

        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Arena cards use pre-assigned session IDs.
        let arena_session_ids = ["session-left-001", "session-right-001"];

        let _card_ids: Vec<String> = vm
            .task_cards
            .iter()
            .map(|c| c.lock().unwrap().id.clone())
            .collect();

        let mut render_count = 0u32;

        for (step, op) in ops.iter().enumerate() {
            match op {
                MixedCardOp::KeyEvent(key) => {
                    let _ = vm.handle_key_event(*key);
                }
                MixedCardOp::CardEvent { card_idx, side, event } => {
                    // Use live task_cards.len() (not the pre-computed card_ids.len())
                    // because key events like Ctrl+K can remove cards mid-sequence.
                    if vm.task_cards.is_empty() {
                        continue;
                    }
                    let idx = card_idx % vm.task_cards.len();
                    let card_arc = &vm.task_cards[idx];
                    let mut card = card_arc.lock().unwrap();

                    if card.arena.is_some() || card.collapsed_winner_session_id.is_some() {
                        // Arena or post-collapse card: route via session_id.
                        let session_id = arena_session_ids[(*side as usize) % 2];
                        card.process_task_event_for_session(
                            session_id,
                            event.clone(),
                            &settings,
                        );
                    } else {
                        // Non-arena card: direct event processing.
                        card.process_task_event(event.clone(), &settings);
                    }
                }
                MixedCardOp::Tick => {
                    let _ = vm.handle_tick();
                }
                MixedCardOp::Render => {
                    let buffer = render_dashboard_buffer(&mut vm, 160, 45, &theme);
                    assert_buffer_invariants(
                        &buffer,
                        &format!(
                            "mixed-cards render #{} at step {}",
                            render_count, step
                        ),
                    );
                    render_count += 1;
                }
            }

            assert_focus_valid(&vm);
            assert_draft_focus_valid(&vm);
        }

        // Final render.
        let buffer = render_dashboard_buffer(&mut vm, 160, 45, &theme);
        assert_buffer_invariants(&buffer, "mixed-cards final render");

        // All cards should be accessible.
        for (i, card_arc) in vm.task_cards.iter().enumerate() {
            let _card = card_arc
                .lock()
                .unwrap_or_else(|e| panic!("card {} poisoned: {}", i, e));
        }
    }
}

// ===========================================================================
// Extended interleaved tests: tool-correlated events, high-frequency storms
// ===========================================================================

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: send correlated ToolUse/ToolResult event pairs (matching
    /// tool_execution_id) to task cards, interleaved with keyboard navigation.
    ///
    /// The existing arb_session_event() intentionally excludes tool events
    /// because they require correlated IDs. This test fills that gap by
    /// using arb_tool_correlated_events() to generate matched pairs.
    ///
    /// Targets bugs where:
    /// - ToolUse starts a spinner/progress indicator that is never cleared
    ///   by the matching ToolResult
    /// - Mismatched tool_execution_ids cause activity entries to accumulate
    ///   without bound
    /// - last_tool_use_event tracking breaks when multiple tool pairs overlap
    #[test]
    fn fuzz_interleaved_tool_correlated_events(
        tool_pairs in proptest::collection::vec(
            support::proptest_strategies::arb_tool_correlated_events(),
            5..20
        ),
        keys in proptest::collection::vec(arb_key_event(), 10..40)
    ) {
        let theme = Theme::default();
        let settings = Settings::default();
        let mut vm = common::build_view_model();

        let cards = make_active_task_cards(4);
        vm.task_cards = cards;
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let mut key_idx = 0;

        for (pair_idx, events) in tool_pairs.iter().enumerate() {
            // Key events (e.g. Ctrl+K = delete) may remove cards, so use
            // the current task_cards length rather than the initial snapshot.
            if vm.task_cards.is_empty() {
                break;
            }
            let target_card = pair_idx % vm.task_cards.len();

            // Send the correlated events to the target card.
            for event in events {
                let card_arc = &vm.task_cards[target_card];
                let mut card = card_arc.lock().unwrap();
                card.process_task_event(event.clone(), &settings);
            }

            // Interleave with navigation keys.
            for _ in 0..2 {
                if key_idx < keys.len() {
                    let _ = vm.handle_key_event(keys[key_idx]);
                    key_idx += 1;
                }
            }

            assert_focus_valid(&vm);
        }

        // Final render.
        let buffer = render_dashboard_buffer(&mut vm, 160, 40, &theme);
        assert_buffer_invariants(&buffer, "tool_correlated_events final");
        assert_draft_focus_valid(&vm);
    }

    /// Fuzz: event storm — deliver 10x the normal event rate per operation
    /// round. Each step sends 10 session events to random cards before a
    /// single key event. This exercises the scenario where the event bus
    /// delivers a burst of queued events between UI frames.
    ///
    /// Targets bugs where:
    /// - Activity entry vectors grow unboundedly during event bursts
    /// - Rapid state transitions (Running→Paused→Running×10) leave stale
    ///   status indicators
    /// - Card heights change multiple times between renders, causing stale
    ///   grid layout
    #[test]
    fn fuzz_interleaved_high_frequency_events(
        events_per_round in proptest::collection::vec(
            proptest::collection::vec(arb_session_event(), 5..15),
            20..60
        ),
        keys in proptest::collection::vec(arb_key_event(), 20..60)
    ) {
        let theme = Theme::default();
        let settings = Settings::default();
        let mut vm = common::build_view_model();

        let cards = make_active_task_cards(6);
        vm.task_cards = cards;
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        for (round, (events_batch, key)) in
            events_per_round.iter().zip(keys.iter()).enumerate()
        {
            // Deliver the event burst to random cards.
            for (ei, event) in events_batch.iter().enumerate() {
                let target = (round * 3 + ei) % vm.task_cards.len();
                let card_arc = &vm.task_cards[target];
                let mut card = card_arc.lock().unwrap();
                card.process_task_event(event.clone(), &settings);
            }

            // Single key event.
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);

            // Render every 10 rounds.
            if (round + 1) % 10 == 0 {
                let buffer = render_dashboard_buffer(&mut vm, 160, 40, &theme);
                assert_buffer_invariants(
                    &buffer,
                    &format!("high_freq_events render round #{}", round + 1),
                );
            }
        }

        // Final render.
        let buffer = render_dashboard_buffer(&mut vm, 160, 40, &theme);
        assert_buffer_invariants(&buffer, "high_freq_events final");
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Batch 4: Focus invalidation after card deletion via delete_task_by_index
// ---------------------------------------------------------------------------

/// Targeted (non-proptest) test for `delete_task_by_index` focus repair.
///
/// This tests the specific scenario where cards are deleted programmatically
/// and verifies the focus element is repaired to point at a valid index.
/// Using a deterministic test avoids proptest regression seed pollution from
/// pre-existing unrelated failures in this file.
#[test]
fn focus_invalidation_after_card_deletion() {
    let theme = Theme::default();
    let settings = Settings::default();
    let mut vm = common::build_view_model();

    // Clear default draft cards — our test focuses on task card deletion
    vm.draft_cards.clear();

    // Start with 5 active task cards
    vm.task_cards = make_active_task_cards(5);
    vm.change_focus(DashboardFocusState::ExistingTask(4)); // Focus on last card

    // Delete the focused card (index 4) — focus should move to new last (3)
    vm.delete_task_by_index(4);
    assert_eq!(vm.task_cards.len(), 4);
    if let DashboardFocusState::ExistingTask(idx) = vm.focus_element {
        assert!(
            idx < vm.task_cards.len(),
            "after deleting focused card, focus should be valid: idx={idx}, len={}",
            vm.task_cards.len()
        );
    }
    // else: focus moved to filter bar or other element — also valid

    // Delete card before the focused one (index 1) — focus should stay valid
    vm.delete_task_by_index(1);
    assert_eq!(vm.task_cards.len(), 3);
    if let DashboardFocusState::ExistingTask(idx) = vm.focus_element {
        assert!(
            idx < vm.task_cards.len(),
            "after deleting card before focus, focus should be valid: idx={idx}, len={}",
            vm.task_cards.len()
        );
    }

    // Delete all remaining cards one by one
    while !vm.task_cards.is_empty() {
        vm.delete_task_by_index(vm.draft_cards.len()); // First task card
        match vm.focus_element {
            DashboardFocusState::ExistingTask(idx) => {
                assert!(
                    idx < vm.task_cards.len(),
                    "focus should be valid after delete: idx={idx}, len={}",
                    vm.task_cards.len()
                );
            }
            DashboardFocusState::DraftTask(idx) => {
                assert!(
                    idx < vm.draft_cards.len(),
                    "draft focus should be valid: idx={idx}, len={}",
                    vm.draft_cards.len()
                );
            }
            _ => {} // FilterBar etc is always valid
        }
    }

    // Render after deleting all cards — should not panic
    let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
    assert_buffer_invariants(&buffer, "focus_deletion all cards removed");

    // Add cards back — process events and keys to verify state is functional
    vm.task_cards = make_active_task_cards(3);
    vm.change_focus(DashboardFocusState::ExistingTask(0));
    if let Some(card_arc) = vm.task_cards.first() {
        let mut card = card_arc.lock().unwrap();
        card.process_task_event(
            SessionEvent::Status {
                status: TaskState::Running,
                ts: chrono::Utc::now(),
            },
            &settings,
        );
    }
    let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
    assert_buffer_invariants(&buffer, "focus_deletion after re-add");
}

// ---------------------------------------------------------------------------
// Batch 4: Activity index overflow under event pruning
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(64),
        max_shrink_iters: 2048,
        .. ProptestConfig::default()
    })]

    /// Generate many activity entries via session events, then verify that
    /// scroll indices and card heights stay valid as activity rows are pruned
    /// to the configured limit.
    #[test]
    fn fuzz_activity_index_overflow_under_pruning(
        events in proptest::collection::vec(arb_session_event(), 50..200),
        keys in proptest::collection::vec(arb_key_event(), 10..40),
    ) {
        let theme = Theme::default();
        let settings = Settings::default();
        let mut vm = common::build_view_model();

        // Single card to receive all events — maximizes activity growth
        vm.task_cards = make_active_task_cards(1);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Phase 1: Pump many events into the card to grow activity
        for event in &events {
            if let Some(card_arc) = vm.task_cards.first() {
                let mut card = card_arc.lock().unwrap();
                card.process_task_event(event.clone(), &settings);
            }
        }

        // Verify card is still consistent after bulk events
        assert_focus_valid(&vm);

        // Phase 2: Render — this exercises height calculation and layout
        let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
        assert_buffer_invariants(&buffer, "activity_overflow after events");

        // Phase 3: Interleave key events with more session events
        for (i, key) in keys.iter().enumerate() {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);

            // Add another event every 3 keys
            if i % 3 == 0 {
                if let Some(event) = events.get(i % events.len()) {
                    if let Some(card_arc) = vm.task_cards.first() {
                        let mut card = card_arc.lock().unwrap();
                        card.process_task_event(event.clone(), &settings);
                    }
                }
            }
        }

        // Final render
        let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
        assert_buffer_invariants(&buffer, "activity_overflow final");
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Batch 4: Resize during arena events
// ---------------------------------------------------------------------------

/// An operation for resize-interleaving tests.
#[derive(Debug, Clone)]
enum ResizeArenaOp {
    KeyEvent(KeyEvent),
    ArenaEvent {
        side: u8,
        event: SessionEvent,
    },
    /// Render at a different terminal size.
    RenderAtSize {
        width: u16,
        height: u16,
    },
    Tick,
}

fn arb_resize_arena_op() -> impl Strategy<Value = ResizeArenaOp> {
    prop_oneof![
        4 => arb_key_event().prop_map(ResizeArenaOp::KeyEvent),
        4 => (0u8..2, arb_session_event()).prop_map(|(side, event)| {
            ResizeArenaOp::ArenaEvent { side, event }
        }),
        // Random sizes from small to large. Minimum height 24 ensures the
        // dashboard can render at least the status bar, footer, and one card
        // row — smaller heights produce a blank screen which trips the
        // `non_blank_screen` buffer invariant.
        1 => (40u16..200, 24u16..60).prop_map(|(width, height)| {
            ResizeArenaOp::RenderAtSize { width, height }
        }),
        1 => Just(ResizeArenaOp::Tick),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 2048,
        .. ProptestConfig::default()
    })]

    /// Interleave resize events with arena session events and key navigation.
    /// Changing terminal dimensions mid-render can cause layout calculations to
    /// use stale cached heights or widths, potentially panicking on underflow
    /// in the arena split layout.
    #[test]
    fn fuzz_resize_during_arena_events(
        ops in proptest::collection::vec(arb_resize_arena_op(), 20..80)
    ) {
        let theme = Theme::default();
        let settings = Settings::default();
        let mut vm = common::build_view_model();

        // Arena card + regular card — tests both layout paths
        let arena_card = make_arena_task_card("arena-resize-001");
        let regular_cards = make_active_task_cards(1);
        vm.task_cards = regular_cards;
        vm.task_cards.push(arena_card);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let session_ids = ["session-left-001", "session-right-001"];
        let mut render_count = 0u32;

        for (step, op) in ops.iter().enumerate() {
            match op {
                ResizeArenaOp::KeyEvent(key) => {
                    let _ = vm.handle_key_event(*key);
                }
                ResizeArenaOp::ArenaEvent { side, event } => {
                    // Route to the arena card (index 1)
                    if vm.task_cards.len() > 1 {
                        let session_id = session_ids[(*side as usize) % 2];
                        let mut card = vm.task_cards[1].lock().unwrap();
                        card.process_task_event_for_session(
                            session_id,
                            event.clone(),
                            &settings,
                        );
                    }
                }
                ResizeArenaOp::RenderAtSize { width, height } => {
                    let buffer = render_dashboard_buffer(&mut vm, *width, *height, &theme);
                    assert_buffer_invariants(
                        &buffer,
                        &format!(
                            "resize_arena render #{} at step {} ({}x{})",
                            render_count, step, width, height
                        ),
                    );
                    render_count += 1;
                }
                ResizeArenaOp::Tick => {
                    let _ = vm.handle_tick();
                }
            }

            assert_focus_valid(&vm);
            assert_draft_focus_valid(&vm);
        }

        // Final render at standard size
        let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
        assert_buffer_invariants(&buffer, "resize_arena final");
    }
}
