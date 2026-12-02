// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Arena mode lifecycle tests (DS-117 through DS-131).
//!
//! These tests exercise the ViewModel-level arena lifecycle: launching arena
//! tasks with different agent combinations, per-side status transitions,
//! reprompt isolation, winner selection, stop/clear, and multi-cycle stability.
//!
//! Arena task cards use `process_task_event_for_session()` to route events to
//! the correct arena side (left/right) based on session ID. This mirrors the
//! production flow where the broadcast event loop calls the same method.

mod common;

use ah_core::SessionEvent;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::settings::Settings;
use ah_tui::view_model::task_execution::{
    ArenaOutcome, ArenaSide, ArenaTaskViewModel, TaskCardType, TaskExecutionFocusState,
    TaskExecutionViewModel, TaskMetadataViewModel,
};
use chrono::Utc;
use std::collections::HashMap;
use std::io::Write;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_agent(software: AgentSoftware, model: &str, display: &str) -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software,
            version: "latest".to_string(),
        },
        model: model.to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some(display.to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    }
}

/// Build an arena task card with two agents (left=agents[0], right=agents[1]).
/// Session IDs are bound immediately so per-side event routing works.
fn make_arena_card(
    task_id: &str,
    left: AgentChoice,
    right: AgentChoice,
    state: TaskState,
) -> TaskExecutionViewModel {
    let task = TaskExecution {
        id: task_id.to_string(),
        repository: "repo".to_string(),
        branch: "main".to_string(),
        agents: vec![left, right],
        state,
        timestamp: "2025-01-01T00:00:00Z".to_string(),
        activity: Vec::new(),
        delivery_status: Vec::new(),
        working_dir: None,
        handle: None,
    };

    let mut card = TaskExecutionViewModel {
        id: task_id.to_string(),
        task: task.clone(),
        title: task_id.to_string(),
        metadata: TaskMetadataViewModel {
            repository: task.repository.clone(),
            branch: task.branch.clone(),
            models: task.agents.clone(),
            state: task.state,
            timestamp: task.timestamp.clone(),
            delivery_indicators: String::new(),
        },
        info: Default::default(),
        height: 1,
        card_type: TaskCardType::Active {
            activity_entries: Vec::new(),
            pause_delete_buttons: "Pause | Delete".to_string(),
        },
        recent_output: std::collections::VecDeque::new(),
        arena_originated: true,
        battle_complete: false,
        arena: ArenaTaskViewModel::maybe_from_agents(&task.agents, state),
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
    };

    // Bind session IDs immediately so per-side event routing works.
    card.set_arena_session_ids(&[format!("{}-left", task_id), format!("{}-right", task_id)]);

    card
}

fn default_settings() -> Settings {
    Settings::default()
}

/// Send a Status event to a specific session on the card.
fn send_status(
    card: &mut TaskExecutionViewModel,
    session_id: &str,
    status: TaskState,
    settings: &Settings,
) {
    card.process_task_event_for_session(
        session_id,
        SessionEvent::Status {
            status,
            ts: Utc::now(),
        },
        settings,
    );
}

/// Send a UserInput event (simulates reprompt) to a specific session.
fn send_user_input(
    card: &mut TaskExecutionViewModel,
    session_id: &str,
    content: &str,
    settings: &Settings,
) {
    card.process_task_event_for_session(
        session_id,
        SessionEvent::UserInput {
            author: "User".to_string(),
            content: content.to_string(),
            ts: Utc::now(),
        },
        settings,
    );
}

// ---------------------------------------------------------------------------
// DS-117: Arena launch with Claude primary + Codex opponent — both Running
// ---------------------------------------------------------------------------

/// DS-117: After constructing an arena card with Claude (left) + Codex (right)
/// and sending Running status to both, both sides must be Running with
/// `ArenaOutcome::Running`.
#[test]
fn arena_launch_claude_primary_codex_opponent_both_running() {
    let (mut log, log_path) =
        common::create_test_log("arena_launch_claude_primary_codex_opponent_both_running");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = default_settings();

    let mut card = make_arena_card("ds117", claude, codex, TaskState::Queued);
    let arena = card.arena.as_ref().expect("arena must exist");
    let _ = writeln!(log, "initial left.state={:?}", arena.left.state);
    let _ = writeln!(log, "initial right.state={:?}", arena.right.state);

    // Both agents start Running
    send_status(&mut card, "ds117-left", TaskState::Running, &settings);
    send_status(&mut card, "ds117-right", TaskState::Running, &settings);

    let arena = card.arena.as_ref().expect("arena must exist after events");
    let _ = writeln!(log, "left.state={:?}", arena.left.state);
    let _ = writeln!(log, "right.state={:?}", arena.right.state);
    let _ = writeln!(log, "left.agent={:?}", arena.left.agent.agent.software);
    let _ = writeln!(log, "right.agent={:?}", arena.right.agent.agent.software);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Running,
        "left (Claude) should be Running; log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Running,
        "right (Codex) should be Running; log={log_hint}"
    );
    assert_eq!(
        arena.left.agent.agent.software,
        AgentSoftware::Claude,
        "left should be Claude; log={log_hint}"
    );
    assert_eq!(
        arena.right.agent.agent.software,
        AgentSoftware::Codex,
        "right should be Codex; log={log_hint}"
    );
    assert_eq!(arena.left.outcome, ArenaOutcome::Running);
    assert_eq!(arena.right.outcome, ArenaOutcome::Running);
    assert_eq!(
        card.task.state,
        TaskState::Running,
        "overall card state should be Running; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// DS-118: Arena launch with Codex primary + Claude opponent — both Running
// ---------------------------------------------------------------------------

/// DS-118: Reversed agent order — Codex (left) + Claude (right). Both start
/// Running after status events.
#[test]
fn arena_launch_codex_primary_claude_opponent_both_running() {
    let (mut log, log_path) =
        common::create_test_log("arena_launch_codex_primary_claude_opponent_both_running");

    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let settings = default_settings();

    let mut card = make_arena_card("ds118", codex, claude, TaskState::Queued);

    send_status(&mut card, "ds118-left", TaskState::Running, &settings);
    send_status(&mut card, "ds118-right", TaskState::Running, &settings);

    let arena = card.arena.as_ref().expect("arena must exist");
    let _ = writeln!(
        log,
        "left={:?}/{:?}, right={:?}/{:?}",
        arena.left.agent.agent.software,
        arena.left.state,
        arena.right.agent.agent.software,
        arena.right.state,
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.agent.agent.software,
        AgentSoftware::Codex,
        "left should be Codex (reversed order); log={log_hint}"
    );
    assert_eq!(
        arena.right.agent.agent.software,
        AgentSoftware::Claude,
        "right should be Claude (reversed order); log={log_hint}"
    );
    assert_eq!(arena.left.state, TaskState::Running, "log={log_hint}");
    assert_eq!(arena.right.state, TaskState::Running, "log={log_hint}");
    assert_eq!(
        card.task.state,
        TaskState::Running,
        "overall card Running; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// DS-119: Both arena agents transition Running→Idle independently
// ---------------------------------------------------------------------------

/// DS-119: Each side transitions to Paused (idle) independently. When one side
/// goes Paused while the other is still Running, the combined card state stays
/// Running. When both are Paused, combined state is Paused.
#[test]
fn arena_both_agents_transition_running_to_idle_independently() {
    let (mut log, log_path) =
        common::create_test_log("arena_both_agents_transition_running_to_idle_independently");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false), // interactive mode for reprompt tests
        ..Default::default()
    };

    let mut card = make_arena_card("ds119", claude, codex, TaskState::Running);

    // Both start Running
    send_status(&mut card, "ds119-left", TaskState::Running, &settings);
    send_status(&mut card, "ds119-right", TaskState::Running, &settings);

    // Left (Claude) finishes its turn → Paused
    send_status(&mut card, "ds119-left", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "after left paused: left={:?}, right={:?}, card={:?}",
        arena.left.state, arena.right.state, card.task.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Paused,
        "left should be Paused (idle); log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Running,
        "right should still be Running; log={log_hint}"
    );
    assert_eq!(
        card.task.state,
        TaskState::Running,
        "combined state should be Running while right is active; log={log_hint}"
    );

    // Right (Codex) finishes its turn → Paused
    send_status(&mut card, "ds119-right", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "after both paused: left={:?}, right={:?}, card={:?}",
        arena.left.state, arena.right.state, card.task.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Paused,
        "left still Paused; log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Paused,
        "right now Paused; log={log_hint}"
    );
    assert_eq!(
        card.task.state,
        TaskState::Paused,
        "combined state should be Paused when both idle; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// DS-120: Reprompt left agent while right is Idle
// ---------------------------------------------------------------------------

/// DS-120: Both agents Paused. Reprompt left → left goes Running, right stays
/// Paused. Combined card state is Running.
#[test]
fn arena_reprompt_left_while_right_idle() {
    let (mut log, log_path) = common::create_test_log("arena_reprompt_left_while_right_idle");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("ds120", claude, codex, TaskState::Running);

    // Both Running → both Paused
    send_status(&mut card, "ds120-left", TaskState::Running, &settings);
    send_status(&mut card, "ds120-right", TaskState::Running, &settings);
    send_status(&mut card, "ds120-left", TaskState::Paused, &settings);
    send_status(&mut card, "ds120-right", TaskState::Paused, &settings);

    // Reprompt left: UserInput resumes the paused side to Running
    send_user_input(&mut card, "ds120-left", "followup prompt", &settings);
    send_status(&mut card, "ds120-left", TaskState::Running, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "after reprompt left: left={:?}, right={:?}, card={:?}",
        arena.left.state, arena.right.state, card.task.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Running,
        "left should resume Running after reprompt; log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Paused,
        "right should stay Paused (untouched); log={log_hint}"
    );
    assert_eq!(
        card.task.state,
        TaskState::Running,
        "combined state Running (left active); log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// DS-121: Reprompt right agent while left is Idle
// ---------------------------------------------------------------------------

/// DS-121: Mirror of DS-120. Both Paused → reprompt right → right Running,
/// left stays Paused.
#[test]
fn arena_reprompt_right_while_left_idle() {
    let (mut log, log_path) = common::create_test_log("arena_reprompt_right_while_left_idle");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("ds121", claude, codex, TaskState::Running);

    send_status(&mut card, "ds121-left", TaskState::Running, &settings);
    send_status(&mut card, "ds121-right", TaskState::Running, &settings);
    send_status(&mut card, "ds121-left", TaskState::Paused, &settings);
    send_status(&mut card, "ds121-right", TaskState::Paused, &settings);

    // Reprompt right
    send_user_input(&mut card, "ds121-right", "followup prompt", &settings);
    send_status(&mut card, "ds121-right", TaskState::Running, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "after reprompt right: left={:?}, right={:?}, card={:?}",
        arena.left.state, arena.right.state, card.task.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Paused,
        "left should stay Paused; log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Running,
        "right should resume Running after reprompt; log={log_hint}"
    );
    assert_eq!(
        card.task.state,
        TaskState::Running,
        "combined state Running (right active); log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// DS-122: Multiple reprompt cycles without stuck states or oscillation
// ---------------------------------------------------------------------------

/// DS-122: Alternating reprompt 3x each side. After each cycle, both sides
/// reach Paused cleanly. No stuck Running, no Completed leakage.
#[test]
fn arena_multiple_reprompt_cycles_no_stuck_states() {
    let (mut log, log_path) =
        common::create_test_log("arena_multiple_reprompt_cycles_no_stuck_states");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("ds122", claude, codex, TaskState::Running);

    // Initial Running
    send_status(&mut card, "ds122-left", TaskState::Running, &settings);
    send_status(&mut card, "ds122-right", TaskState::Running, &settings);

    for cycle in 0..3 {
        // Both → Paused
        send_status(&mut card, "ds122-left", TaskState::Paused, &settings);
        send_status(&mut card, "ds122-right", TaskState::Paused, &settings);

        let arena = card.arena.as_ref().unwrap();
        let _ = writeln!(
            log,
            "cycle {} paused: left={:?}, right={:?}, card={:?}",
            cycle, arena.left.state, arena.right.state, card.task.state
        );
        assert_eq!(arena.left.state, TaskState::Paused);
        assert_eq!(arena.right.state, TaskState::Paused);
        assert_eq!(card.task.state, TaskState::Paused);

        // Reprompt left
        send_user_input(
            &mut card,
            "ds122-left",
            &format!("cycle {cycle} left"),
            &settings,
        );
        send_status(&mut card, "ds122-left", TaskState::Running, &settings);

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.state, TaskState::Running);
        assert_eq!(arena.right.state, TaskState::Paused);

        // Reprompt right
        send_user_input(
            &mut card,
            "ds122-right",
            &format!("cycle {cycle} right"),
            &settings,
        );
        send_status(&mut card, "ds122-right", TaskState::Running, &settings);

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.state, TaskState::Running);
        assert_eq!(arena.right.state, TaskState::Running);
        assert_eq!(card.task.state, TaskState::Running);
    }

    // Final idle
    send_status(&mut card, "ds122-left", TaskState::Paused, &settings);
    send_status(&mut card, "ds122-right", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "final: left={:?}, right={:?}, card={:?}",
        arena.left.state, arena.right.state, card.task.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Paused,
        "left clean after 3 cycles; log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Paused,
        "right clean after 3 cycles; log={log_hint}"
    );
    assert_eq!(
        card.task.state,
        TaskState::Paused,
        "combined clean after 3 cycles; log={log_hint}"
    );
    // No Completed leakage
    assert!(
        !card.battle_complete,
        "no battle_complete in interactive mode; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// DS-123: Select winner (Keep Left)
// ---------------------------------------------------------------------------

/// DS-123: Both Paused. Keep Left → left=Winner, right=Loser. Both sides
/// persist (no stop/clear). Arena is NOT collapsed.
#[test]
fn arena_keep_left_marks_winner_and_loser() {
    let (mut log, log_path) = common::create_test_log("arena_keep_left_marks_winner_and_loser");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = default_settings();

    let mut card = make_arena_card("ds123", claude, codex, TaskState::Running);

    send_status(&mut card, "ds123-left", TaskState::Running, &settings);
    send_status(&mut card, "ds123-right", TaskState::Running, &settings);
    send_status(&mut card, "ds123-left", TaskState::Paused, &settings);
    send_status(&mut card, "ds123-right", TaskState::Paused, &settings);

    // Keep Left
    card.mark_arena_winner(ArenaSide::Left);

    let arena = card.arena.as_ref().expect("arena must persist after keep");
    let _ = writeln!(
        log,
        "left.outcome={:?}, right.outcome={:?}",
        arena.left.outcome, arena.right.outcome
    );
    let _ = writeln!(
        log,
        "left.session_id={:?}, right.session_id={:?}",
        arena.left.session_id, arena.right.session_id
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.outcome,
        ArenaOutcome::Winner,
        "left should be Winner; log={log_hint}"
    );
    assert_eq!(
        arena.right.outcome,
        ArenaOutcome::Loser,
        "right should be Loser; log={log_hint}"
    );
    // Both sessions must remain bound
    assert!(
        arena.left.session_id.is_some(),
        "winner session_id must remain; log={log_hint}"
    );
    assert!(
        arena.right.session_id.is_some(),
        "loser session_id must remain; log={log_hint}"
    );
    assert!(
        arena.is_finalized(),
        "arena should be finalized; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// DS-124: Select winner (Keep Right)
// ---------------------------------------------------------------------------

/// DS-124: Mirror of DS-123. Keep Right → right=Winner, left=Loser.
#[test]
fn arena_keep_right_marks_winner_and_loser() {
    let (mut log, log_path) = common::create_test_log("arena_keep_right_marks_winner_and_loser");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = default_settings();

    let mut card = make_arena_card("ds124", claude, codex, TaskState::Running);

    send_status(&mut card, "ds124-left", TaskState::Running, &settings);
    send_status(&mut card, "ds124-right", TaskState::Running, &settings);
    send_status(&mut card, "ds124-left", TaskState::Paused, &settings);
    send_status(&mut card, "ds124-right", TaskState::Paused, &settings);

    // Keep Right
    card.mark_arena_winner(ArenaSide::Right);

    let arena = card.arena.as_ref().expect("arena must persist");
    let _ = writeln!(
        log,
        "left.outcome={:?}, right.outcome={:?}",
        arena.left.outcome, arena.right.outcome
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.outcome,
        ArenaOutcome::Loser,
        "left should be Loser; log={log_hint}"
    );
    assert_eq!(
        arena.right.outcome,
        ArenaOutcome::Winner,
        "right should be Winner; log={log_hint}"
    );
    assert!(arena.is_finalized(), "arena finalized; log={log_hint}");
}

// ---------------------------------------------------------------------------
// DS-125: Stop arena task — both agents receive interrupt
// ---------------------------------------------------------------------------

/// DS-125: Stopping an arena card transitions both sides toward Stopped.
/// After both sides reach terminal state, the combined card state is terminal.
#[test]
fn arena_stop_transitions_both_sides_to_stopped() {
    let (mut log, log_path) =
        common::create_test_log("arena_stop_transitions_both_sides_to_stopped");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = default_settings();

    let mut card = make_arena_card("ds125", claude, codex, TaskState::Running);

    send_status(&mut card, "ds125-left", TaskState::Running, &settings);
    send_status(&mut card, "ds125-right", TaskState::Running, &settings);

    // Simulate interrupt propagation: both sides → Stopping → Stopped
    send_status(&mut card, "ds125-left", TaskState::Stopping, &settings);
    send_status(&mut card, "ds125-right", TaskState::Stopping, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "stopping: left={:?}, right={:?}, card={:?}",
        arena.left.state, arena.right.state, card.task.state
    );

    // Both reach Stopped
    send_status(&mut card, "ds125-left", TaskState::Stopped, &settings);
    send_status(&mut card, "ds125-right", TaskState::Stopped, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "stopped: left={:?}, right={:?}, card={:?}",
        arena.left.state, arena.right.state, card.task.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Stopped,
        "left should be Stopped; log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Stopped,
        "right should be Stopped; log={log_hint}"
    );
    // Combined state: both Stopped → Stopped
    assert_eq!(
        card.task.state,
        TaskState::Stopped,
        "combined state Stopped; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// DS-126: Clear arena task — both agents terminated, card state terminal
// ---------------------------------------------------------------------------

/// DS-126: Clearing an arena card transitions both sides to Cancelled (or
/// Completed via process exit). Card reaches terminal state.
#[test]
fn arena_clear_transitions_both_sides_to_cancelled() {
    let (mut log, log_path) =
        common::create_test_log("arena_clear_transitions_both_sides_to_cancelled");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = default_settings();

    let mut card = make_arena_card("ds126", claude, codex, TaskState::Running);

    send_status(&mut card, "ds126-left", TaskState::Running, &settings);
    send_status(&mut card, "ds126-right", TaskState::Running, &settings);

    // Both agents killed → Cancelled
    send_status(&mut card, "ds126-left", TaskState::Cancelled, &settings);
    send_status(&mut card, "ds126-right", TaskState::Cancelled, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "cancelled: left={:?}, right={:?}, card={:?}",
        arena.left.state, arena.right.state, card.task.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Cancelled,
        "left Cancelled; log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Cancelled,
        "right Cancelled; log={log_hint}"
    );
    assert!(
        matches!(
            card.task.state,
            TaskState::Cancelled | TaskState::Completed | TaskState::Merged
        ),
        "combined state should be terminal; got {:?}; log={log_hint}",
        card.task.state
    );
}

// ---------------------------------------------------------------------------
// DS-127: Arena with Claude Sonnet primary + Codex opponent
// ---------------------------------------------------------------------------

/// DS-127: Agent variant combination A — Claude Sonnet + Codex. Both start
/// Running, complete turns (Paused in interactive mode).
#[test]
fn arena_claude_sonnet_primary_codex_opponent() {
    let (mut log, log_path) = common::create_test_log("arena_claude_sonnet_primary_codex_opponent");

    let sonnet = make_agent(AgentSoftware::Claude, "sonnet", "Claude Sonnet 4.5");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("ds127", sonnet, codex, TaskState::Running);

    send_status(&mut card, "ds127-left", TaskState::Running, &settings);
    send_status(&mut card, "ds127-right", TaskState::Running, &settings);
    send_status(&mut card, "ds127-left", TaskState::Paused, &settings);
    send_status(&mut card, "ds127-right", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "left=({:?}, {:?}), right=({:?}, {:?})",
        arena.left.agent.agent.software,
        arena.left.state,
        arena.right.agent.agent.software,
        arena.right.state,
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.agent.agent.software,
        AgentSoftware::Claude,
        "left is Claude Sonnet; log={log_hint}"
    );
    assert_eq!(
        arena.left.agent.model, "sonnet",
        "left model is sonnet; log={log_hint}"
    );
    assert_eq!(arena.left.state, TaskState::Paused, "log={log_hint}");
    assert_eq!(arena.right.state, TaskState::Paused, "log={log_hint}");
    assert_eq!(card.task.state, TaskState::Paused, "log={log_hint}");
}

// ---------------------------------------------------------------------------
// DS-128: Arena with Claude Opus primary + Codex opponent
// ---------------------------------------------------------------------------

/// DS-128: Agent variant combination B — Claude Opus + Codex.
#[test]
fn arena_claude_opus_primary_codex_opponent() {
    let (mut log, log_path) = common::create_test_log("arena_claude_opus_primary_codex_opponent");

    let opus = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("ds128", opus, codex, TaskState::Running);

    send_status(&mut card, "ds128-left", TaskState::Running, &settings);
    send_status(&mut card, "ds128-right", TaskState::Running, &settings);
    send_status(&mut card, "ds128-left", TaskState::Paused, &settings);
    send_status(&mut card, "ds128-right", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "left=({:?}, {:?}, model={}), right=({:?}, {:?})",
        arena.left.agent.agent.software,
        arena.left.state,
        arena.left.agent.model,
        arena.right.agent.agent.software,
        arena.right.state,
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(arena.left.agent.model, "opus", "log={log_hint}");
    assert_eq!(arena.left.state, TaskState::Paused, "log={log_hint}");
    assert_eq!(arena.right.state, TaskState::Paused, "log={log_hint}");
}

// ---------------------------------------------------------------------------
// DS-129: Arena with Codex primary + Claude Haiku opponent
// ---------------------------------------------------------------------------

/// DS-129: Agent variant combination C — Codex + Claude Haiku (manual override).
#[test]
fn arena_codex_primary_claude_haiku_opponent() {
    let (mut log, log_path) = common::create_test_log("arena_codex_primary_claude_haiku_opponent");

    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let haiku = make_agent(AgentSoftware::Claude, "haiku", "Claude Haiku 4.5");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("ds129", codex, haiku, TaskState::Running);

    send_status(&mut card, "ds129-left", TaskState::Running, &settings);
    send_status(&mut card, "ds129-right", TaskState::Running, &settings);
    send_status(&mut card, "ds129-left", TaskState::Paused, &settings);
    send_status(&mut card, "ds129-right", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "left=({:?}, model={}), right=({:?}, model={})",
        arena.left.agent.agent.software,
        arena.left.agent.model,
        arena.right.agent.agent.software,
        arena.right.agent.model,
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.agent.agent.software,
        AgentSoftware::Codex,
        "left is Codex; log={log_hint}"
    );
    assert_eq!(
        arena.right.agent.agent.software,
        AgentSoftware::Claude,
        "right is Claude Haiku; log={log_hint}"
    );
    assert_eq!(arena.right.agent.model, "haiku", "log={log_hint}");
    assert_eq!(arena.left.state, TaskState::Paused, "log={log_hint}");
    assert_eq!(arena.right.state, TaskState::Paused, "log={log_hint}");
}

// ---------------------------------------------------------------------------
// DS-130: Fuzz — random reprompt order, no stuck states
// ---------------------------------------------------------------------------

/// DS-130: Simulate 5 reprompt cycles with alternating/randomized order.
/// All transitions must complete cleanly with no stuck Running or Completed
/// leakage. (Deterministic variant: alternating left-first and right-first.)
#[test]
fn arena_fuzz_alternating_reprompt_order_no_stuck_states() {
    let (mut log, log_path) =
        common::create_test_log("arena_fuzz_alternating_reprompt_order_no_stuck_states");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("ds130", claude, codex, TaskState::Running);

    send_status(&mut card, "ds130-left", TaskState::Running, &settings);
    send_status(&mut card, "ds130-right", TaskState::Running, &settings);

    for cycle in 0..5 {
        // Both → Paused
        send_status(&mut card, "ds130-left", TaskState::Paused, &settings);
        send_status(&mut card, "ds130-right", TaskState::Paused, &settings);

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Paused,
            "cycle {cycle} left not Paused"
        );
        assert_eq!(
            arena.right.state,
            TaskState::Paused,
            "cycle {cycle} right not Paused"
        );
        assert_eq!(
            card.task.state,
            TaskState::Paused,
            "cycle {cycle} card not Paused"
        );

        // Alternate reprompt order: even=left first, odd=right first
        let (first, second) = if cycle % 2 == 0 {
            ("ds130-left", "ds130-right")
        } else {
            ("ds130-right", "ds130-left")
        };

        send_user_input(&mut card, first, &format!("cycle {cycle} first"), &settings);
        send_status(&mut card, first, TaskState::Running, &settings);

        // Verify isolation: only the reprompted side is Running
        let arena = card.arena.as_ref().unwrap();
        let first_side = arena.side_for_session_id(first).unwrap();
        let second_side = arena.side_for_session_id(second).unwrap();
        let first_state = match first_side {
            ArenaSide::Left => arena.left.state,
            ArenaSide::Right => arena.right.state,
        };
        let second_state = match second_side {
            ArenaSide::Left => arena.left.state,
            ArenaSide::Right => arena.right.state,
        };
        assert_eq!(
            first_state,
            TaskState::Running,
            "cycle {cycle} reprompted side not Running"
        );
        assert_eq!(
            second_state,
            TaskState::Paused,
            "cycle {cycle} other side not Paused"
        );
        assert_eq!(
            card.task.state,
            TaskState::Running,
            "cycle {cycle} card not Running"
        );

        // Reprompt second
        send_user_input(
            &mut card,
            second,
            &format!("cycle {cycle} second"),
            &settings,
        );
        send_status(&mut card, second, TaskState::Running, &settings);

        let _ = writeln!(log, "cycle {cycle}: both Running again");
    }

    // Final idle
    send_status(&mut card, "ds130-left", TaskState::Paused, &settings);
    send_status(&mut card, "ds130-right", TaskState::Paused, &settings);

    let log_hint = common::format_log_hint(&log_path, &mut log);
    let arena = card.arena.as_ref().unwrap();
    assert_eq!(
        arena.left.state,
        TaskState::Paused,
        "final left; log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Paused,
        "final right; log={log_hint}"
    );
    assert!(!card.battle_complete, "no battle_complete; log={log_hint}");
    assert!(!arena.is_finalized(), "no winner selected; log={log_hint}");
}

// ---------------------------------------------------------------------------
// DS-131: Full lifecycle cycle — launch, reprompt, winner, clear, repeat
// ---------------------------------------------------------------------------

/// DS-131: Cycle 3 times: launch arena → reprompt each twice → select winner →
/// both sides reach terminal. Verify no stale state between cycles.
#[test]
fn arena_full_lifecycle_cycle_three_times() {
    let (mut log, log_path) = common::create_test_log("arena_full_lifecycle_cycle_three_times");

    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    for iteration in 0..3 {
        let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
        let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");

        let task_id = format!("ds131-iter{iteration}");
        let left_sid = format!("{task_id}-left");
        let right_sid = format!("{task_id}-right");

        let mut card = make_arena_card(&task_id, claude, codex, TaskState::Running);

        // Phase 1: Both start Running
        send_status(&mut card, &left_sid, TaskState::Running, &settings);
        send_status(&mut card, &right_sid, TaskState::Running, &settings);

        // Phase 2: Reprompt each agent twice
        for reprompt in 0..2 {
            send_status(&mut card, &left_sid, TaskState::Paused, &settings);
            send_status(&mut card, &right_sid, TaskState::Paused, &settings);

            send_user_input(&mut card, &left_sid, &format!("r{reprompt}"), &settings);
            send_status(&mut card, &left_sid, TaskState::Running, &settings);
            send_user_input(&mut card, &right_sid, &format!("r{reprompt}"), &settings);
            send_status(&mut card, &right_sid, TaskState::Running, &settings);
        }

        // Both idle
        send_status(&mut card, &left_sid, TaskState::Paused, &settings);
        send_status(&mut card, &right_sid, TaskState::Paused, &settings);

        // Phase 3: Select winner (alternate sides each iteration)
        let winner_side = if iteration % 2 == 0 {
            ArenaSide::Left
        } else {
            ArenaSide::Right
        };
        card.mark_arena_winner(winner_side);

        let arena = card.arena.as_ref().unwrap();
        assert!(arena.is_finalized(), "iter {iteration}: finalized");

        // Phase 4: Both sides reach terminal (simulating cleanup)
        send_status(&mut card, &left_sid, TaskState::Cancelled, &settings);
        send_status(&mut card, &right_sid, TaskState::Cancelled, &settings);

        let arena = card.arena.as_ref().unwrap();
        let _ = writeln!(
            log,
            "iter {}: left={:?}/{:?}, right={:?}/{:?}, card={:?}",
            iteration,
            arena.left.state,
            arena.left.outcome,
            arena.right.state,
            arena.right.outcome,
            card.task.state,
        );

        // Verify terminal state
        assert!(
            matches!(
                card.task.state,
                TaskState::Cancelled
                    | TaskState::Completed
                    | TaskState::Merged
                    | TaskState::Stopped
            ),
            "iter {iteration}: card should be terminal; got {:?}",
            card.task.state
        );
    }

    let log_hint = common::format_log_hint(&log_path, &mut log);
    let _ = writeln!(log, "All 3 lifecycle cycles completed successfully");
    // If we got here, all 3 cycles completed without panics or stuck states
    let _ = writeln!(log, "PASS");
    drop(log);
    // Suppress log output on success per test guidelines
    let _ = log_hint;
}

// ===========================================================================
//
//  NON-INTERACTIVE ARENA SCENARIOS
//
// ===========================================================================

// ---------------------------------------------------------------------------
// Non-interactive: Paused is remapped to Completed (one-shot agents)
// ---------------------------------------------------------------------------

/// Non-interactive arena: when an agent finishes its turn (Paused), the status
/// is remapped to Completed because agents only get one prompt. Both sides
/// must independently transition Running → Completed.
#[test]
fn non_interactive_arena_paused_remapped_to_completed() {
    let (mut log, log_path) =
        common::create_test_log("non_interactive_arena_paused_remapped_to_completed");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(true),
        ..Default::default()
    };

    let mut card = make_arena_card("ni-paused", claude, codex, TaskState::Running);

    // Both start Running
    send_status(&mut card, "ni-paused-left", TaskState::Running, &settings);
    send_status(&mut card, "ni-paused-right", TaskState::Running, &settings);

    // Left finishes turn → Paused → remapped to Completed
    send_status(&mut card, "ni-paused-left", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "after left paused: left={:?}, right={:?}",
        arena.left.state, arena.right.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Completed,
        "non-interactive: Paused should remap to Completed; log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Running,
        "right still Running; log={log_hint}"
    );

    // Right finishes turn → Paused → remapped to Completed
    send_status(&mut card, "ni-paused-right", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "after both paused: left={:?}, right={:?}, card={:?}",
        arena.left.state, arena.right.state, card.task.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Completed,
        "left Completed; log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Completed,
        "right Completed (Paused remap); log={log_hint}"
    );
    assert_eq!(
        card.task.state,
        TaskState::Completed,
        "combined state Completed; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Non-interactive: battle_complete flag set when both sides finish
// ---------------------------------------------------------------------------

/// Non-interactive arena: when both sides reach terminal state, the
/// `battle_complete` flag must be set. This drives the distinct "⚔ Battle
/// Complete" visual (primary color border, ⚔ emoji) instead of normal
/// "✓ Completed".
#[test]
fn non_interactive_arena_battle_complete_flag_set() {
    let (mut log, log_path) =
        common::create_test_log("non_interactive_arena_battle_complete_flag_set");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(true),
        ..Default::default()
    };

    let mut card = make_arena_card("ni-battle", claude, codex, TaskState::Running);

    send_status(&mut card, "ni-battle-left", TaskState::Running, &settings);
    send_status(&mut card, "ni-battle-right", TaskState::Running, &settings);

    // One side done — battle NOT complete yet
    send_status(&mut card, "ni-battle-left", TaskState::Paused, &settings);

    let _ = writeln!(
        log,
        "after left done: battle_complete={}",
        card.battle_complete
    );
    assert!(
        !card.battle_complete,
        "battle_complete should NOT be set with only one side done"
    );

    // Both sides done → battle complete
    send_status(&mut card, "ni-battle-right", TaskState::Paused, &settings);

    let _ = writeln!(
        log,
        "after both done: battle_complete={}",
        card.battle_complete
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        card.battle_complete,
        "battle_complete must be set when both sides terminal; log={log_hint}"
    );
    assert!(
        card.arena.is_some(),
        "arena must persist (no collapse); log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Non-interactive: battle_complete NOT set in interactive mode
// ---------------------------------------------------------------------------

/// Interactive arena: `battle_complete` must NEVER be set, even when both
/// sides reach terminal state. Interactive cards use the normal Completed
/// visual.
#[test]
fn interactive_arena_battle_complete_never_set() {
    let (mut log, log_path) =
        common::create_test_log("interactive_arena_battle_complete_never_set");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("int-bc", claude, codex, TaskState::Running);

    send_status(&mut card, "int-bc-left", TaskState::Running, &settings);
    send_status(&mut card, "int-bc-right", TaskState::Running, &settings);
    send_status(&mut card, "int-bc-left", TaskState::Completed, &settings);
    send_status(&mut card, "int-bc-right", TaskState::Completed, &settings);

    let _ = writeln!(log, "battle_complete={}", card.battle_complete);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        !card.battle_complete,
        "battle_complete must NOT be set in interactive mode; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Non-interactive: UserInput does NOT resume completed agents
// ---------------------------------------------------------------------------

/// Non-interactive arena: after an agent finishes (Paused→Completed), a
/// UserInput event must NOT resume it back to Running. Agents are one-shot.
#[test]
fn non_interactive_arena_user_input_does_not_resume_completed() {
    let (mut log, log_path) =
        common::create_test_log("non_interactive_arena_user_input_does_not_resume_completed");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(true),
        ..Default::default()
    };

    let mut card = make_arena_card("ni-input", claude, codex, TaskState::Running);

    send_status(&mut card, "ni-input-left", TaskState::Running, &settings);
    send_status(&mut card, "ni-input-left", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    assert_eq!(
        arena.left.state,
        TaskState::Completed,
        "Paused→Completed remap"
    );

    // Attempt to resume with UserInput — should be ignored
    send_user_input(&mut card, "ni-input-left", "attempt reprompt", &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(log, "after user_input: left.state={:?}", arena.left.state);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Completed,
        "non-interactive: UserInput must NOT resume completed agent; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Non-interactive: per-side output captured in recent_output
// ---------------------------------------------------------------------------

/// Non-interactive arena: Log events from each session accumulate in the
/// corresponding side's `recent_output`, making each pane's content separately
/// accessible (scrollable in the rendered card).
#[test]
fn non_interactive_arena_per_side_output_captured() {
    let (mut log, log_path) =
        common::create_test_log("non_interactive_arena_per_side_output_captured");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(true),
        ..Default::default()
    };

    let mut card = make_arena_card("ni-output", claude, codex, TaskState::Running);

    send_status(&mut card, "ni-output-left", TaskState::Running, &settings);
    send_status(&mut card, "ni-output-right", TaskState::Running, &settings);

    // Send Thought events (these generate per-side output summaries)
    card.process_task_event_for_session(
        "ni-output-left",
        SessionEvent::Thought {
            thought: "Claude analyzing repository structure".to_string(),
            reasoning: None,
            ts: Utc::now(),
        },
        &settings,
    );
    card.process_task_event_for_session(
        "ni-output-right",
        SessionEvent::Thought {
            thought: "Codex examining test files".to_string(),
            reasoning: None,
            ts: Utc::now(),
        },
        &settings,
    );

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(log, "left.recent_output={:?}", arena.left.recent_output);
    let _ = writeln!(log, "right.recent_output={:?}", arena.right.recent_output);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    // Each side must have captured its own output
    assert!(
        !arena.left.recent_output.is_empty(),
        "left side must capture output; log={log_hint}"
    );
    assert!(
        !arena.right.recent_output.is_empty(),
        "right side must capture output; log={log_hint}"
    );

    // Output must NOT leak between sides
    let left_has_codex = arena.left.recent_output.iter().any(|l| l.contains("Codex"));
    let right_has_claude = arena.right.recent_output.iter().any(|l| l.contains("Claude"));
    assert!(
        !left_has_codex,
        "left side must NOT contain Codex output; log={log_hint}"
    );
    assert!(
        !right_has_claude,
        "right side must NOT contain Claude output; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Non-interactive: mixed terminal states (Completed + Failed) → battle_complete
// ---------------------------------------------------------------------------

/// Non-interactive arena: one side completes, the other fails. Both are
/// terminal, so `battle_complete` is set and the combined card state is Failed
/// (strongest-final-state rule).
#[test]
fn non_interactive_arena_mixed_terminal_states_battle_complete() {
    let (mut log, log_path) =
        common::create_test_log("non_interactive_arena_mixed_terminal_states_battle_complete");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(true),
        ..Default::default()
    };

    let mut card = make_arena_card("ni-mixed", claude, codex, TaskState::Running);

    send_status(&mut card, "ni-mixed-left", TaskState::Running, &settings);
    send_status(&mut card, "ni-mixed-right", TaskState::Running, &settings);

    // Left completes normally (Paused→Completed)
    send_status(&mut card, "ni-mixed-left", TaskState::Paused, &settings);
    // Right fails
    send_status(&mut card, "ni-mixed-right", TaskState::Failed, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "left={:?}, right={:?}, card={:?}, battle_complete={}",
        arena.left.state, arena.right.state, card.task.state, card.battle_complete
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(arena.left.state, TaskState::Completed, "log={log_hint}");
    assert_eq!(arena.right.state, TaskState::Failed, "log={log_hint}");
    assert!(
        card.battle_complete,
        "battle_complete with mixed terminals; log={log_hint}"
    );
    // Failed takes precedence over Completed
    assert_eq!(
        card.task.state,
        TaskState::Failed,
        "combined state=Failed (strongest terminal); log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Non-interactive: silent failure detection
// ---------------------------------------------------------------------------

/// Non-interactive arena: if an agent completes without ever starting (no
/// Running event, no output), it is remapped to Failed with a diagnostic
/// message. This catches auth/config errors.
#[test]
fn non_interactive_arena_silent_failure_detection() {
    let (mut log, log_path) =
        common::create_test_log("non_interactive_arena_silent_failure_detection");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(true),
        ..Default::default()
    };

    let mut card = make_arena_card("ni-silent", claude, codex, TaskState::Running);

    // Left agent never starts — goes directly to Paused without Running first
    // and without any output. This triggers the silent failure detection.
    send_status(&mut card, "ni-silent-left", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "left.state={:?}, left.started_at={:?}, left.recent_output={:?}",
        arena.left.state, arena.left.started_at, arena.left.recent_output
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Failed,
        "silent failure: never-started agent should be Failed; log={log_hint}"
    );
    assert!(
        arena.left.recent_output.iter().any(|l| l.contains("never responded")),
        "should have diagnostic message about never responding; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Non-interactive: arena_originated blocks show_logs toggle
// ---------------------------------------------------------------------------

/// Arena-originated cards always show metrics. The `toggle_show_logs()` call
/// must be a no-op. This ensures dead arena panes keep their metrics visible.
#[test]
fn arena_originated_blocks_show_logs_toggle() {
    let (mut log, log_path) = common::create_test_log("arena_originated_blocks_show_logs_toggle");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");

    let mut card = make_arena_card("arena-logs", claude, codex, TaskState::Running);
    assert!(card.arena_originated, "arena card must be arena_originated");
    assert!(!card.show_logs, "default show_logs=false");

    card.toggle_show_logs();

    let _ = writeln!(log, "show_logs after toggle={}", card.show_logs);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        !card.show_logs,
        "toggle_show_logs must be no-op for arena_originated cards; log={log_hint}"
    );
}

// ===========================================================================
//
//  INTERACTIVE ARENA SCENARIOS
//
// ===========================================================================

// ---------------------------------------------------------------------------
// Interactive: Paused stays Paused (no Completed remap)
// ---------------------------------------------------------------------------

/// Interactive arena: when an agent finishes its turn, Paused stays Paused
/// (not remapped to Completed). This allows reprompting.
#[test]
fn interactive_arena_paused_stays_paused() {
    let (mut log, log_path) = common::create_test_log("interactive_arena_paused_stays_paused");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("int-paused", claude, codex, TaskState::Running);

    send_status(&mut card, "int-paused-left", TaskState::Running, &settings);
    send_status(&mut card, "int-paused-right", TaskState::Running, &settings);
    send_status(&mut card, "int-paused-left", TaskState::Paused, &settings);
    send_status(&mut card, "int-paused-right", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "left={:?}, right={:?}, card={:?}",
        arena.left.state, arena.right.state, card.task.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.state,
        TaskState::Paused,
        "interactive: Paused must stay Paused; log={log_hint}"
    );
    assert_eq!(
        arena.right.state,
        TaskState::Paused,
        "interactive: right Paused; log={log_hint}"
    );
    assert_eq!(
        card.task.state,
        TaskState::Paused,
        "combined idle; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Interactive: both agents kept after winner selection
// ---------------------------------------------------------------------------

/// Interactive arena: after selecting a winner, BOTH agents persist. The arena
/// field remains `Some`, both session_ids remain bound, both sides continue to
/// receive events. Neither side is killed.
#[test]
fn interactive_arena_both_agents_persist_after_winner() {
    let (mut log, log_path) =
        common::create_test_log("interactive_arena_both_agents_persist_after_winner");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("int-persist", claude, codex, TaskState::Running);

    send_status(&mut card, "int-persist-left", TaskState::Running, &settings);
    send_status(
        &mut card,
        "int-persist-right",
        TaskState::Running,
        &settings,
    );
    send_status(&mut card, "int-persist-left", TaskState::Paused, &settings);
    send_status(&mut card, "int-persist-right", TaskState::Paused, &settings);

    // Select winner
    card.mark_arena_winner(ArenaSide::Left);

    let arena = card.arena.as_ref().expect("arena must persist after winner");
    let _ = writeln!(
        log,
        "left: outcome={:?}, session={:?}, state={:?}",
        arena.left.outcome, arena.left.session_id, arena.left.state
    );
    let _ = writeln!(
        log,
        "right: outcome={:?}, session={:?}, state={:?}",
        arena.right.outcome, arena.right.session_id, arena.right.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    // Arena still present
    assert!(
        card.arena.is_some(),
        "arena must NOT be collapsed; log={log_hint}"
    );

    // Both sessions remain
    assert!(
        arena.left.session_id.is_some(),
        "winner session_id present; log={log_hint}"
    );
    assert!(
        arena.right.session_id.is_some(),
        "loser session_id present; log={log_hint}"
    );

    // Outcomes correct
    assert_eq!(arena.left.outcome, ArenaOutcome::Winner, "log={log_hint}");
    assert_eq!(arena.right.outcome, ArenaOutcome::Loser, "log={log_hint}");

    // Loser is still in a valid state (not killed)
    assert_eq!(
        arena.right.state,
        TaskState::Paused,
        "loser still Paused (not killed); log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Interactive: user can reprompt both agents BEFORE winner selection
// ---------------------------------------------------------------------------

/// Interactive arena: before a winner is selected, the user can reprompt either
/// agent independently.
#[test]
fn interactive_arena_reprompt_both_before_winner() {
    let (mut log, log_path) =
        common::create_test_log("interactive_arena_reprompt_both_before_winner");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("int-before", claude, codex, TaskState::Running);

    send_status(&mut card, "int-before-left", TaskState::Running, &settings);
    send_status(&mut card, "int-before-right", TaskState::Running, &settings);
    send_status(&mut card, "int-before-left", TaskState::Paused, &settings);
    send_status(&mut card, "int-before-right", TaskState::Paused, &settings);

    // Reprompt left
    send_user_input(&mut card, "int-before-left", "follow up left", &settings);
    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(log, "after left reprompt: left={:?}", arena.left.state);
    assert_eq!(arena.left.state, TaskState::Running, "left resumed");

    send_status(&mut card, "int-before-left", TaskState::Paused, &settings);

    // Reprompt right
    send_user_input(&mut card, "int-before-right", "follow up right", &settings);
    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(log, "after right reprompt: right={:?}", arena.right.state);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.right.state,
        TaskState::Running,
        "right resumed; log={log_hint}"
    );
    assert!(!arena.is_finalized(), "no winner yet; log={log_hint}");
}

// ---------------------------------------------------------------------------
// Interactive: user can reprompt both agents AFTER winner selection
// ---------------------------------------------------------------------------

/// Interactive arena: after a winner is selected, the user can STILL reprompt
/// both the winner and the loser. The loser is not killed — it continues to
/// process events. This supports the "explore both approaches" workflow.
#[test]
fn interactive_arena_reprompt_both_after_winner() {
    let (mut log, log_path) =
        common::create_test_log("interactive_arena_reprompt_both_after_winner");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("int-after", claude, codex, TaskState::Running);

    send_status(&mut card, "int-after-left", TaskState::Running, &settings);
    send_status(&mut card, "int-after-right", TaskState::Running, &settings);
    send_status(&mut card, "int-after-left", TaskState::Paused, &settings);
    send_status(&mut card, "int-after-right", TaskState::Paused, &settings);

    // Select winner
    card.mark_arena_winner(ArenaSide::Left);
    let arena = card.arena.as_ref().unwrap();
    assert!(arena.is_finalized(), "winner selected");

    // Reprompt the WINNER (left)
    send_user_input(&mut card, "int-after-left", "winner continues", &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "after winner reprompt: left={:?}, right={:?}",
        arena.left.state, arena.right.state
    );
    assert_eq!(
        arena.left.state,
        TaskState::Running,
        "winner can be reprompted"
    );

    send_status(&mut card, "int-after-left", TaskState::Paused, &settings);

    // Reprompt the LOSER (right)
    send_user_input(&mut card, "int-after-right", "loser continues", &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "after loser reprompt: left={:?}, right={:?}",
        arena.left.state, arena.right.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.right.state,
        TaskState::Running,
        "loser can be reprompted after winner selection; log={log_hint}"
    );

    // Outcomes unchanged
    assert_eq!(arena.left.outcome, ArenaOutcome::Winner, "log={log_hint}");
    assert_eq!(arena.right.outcome, ArenaOutcome::Loser, "log={log_hint}");
}

// ---------------------------------------------------------------------------
// Interactive: loser keeps running and updating after winner selection
// ---------------------------------------------------------------------------

/// Interactive arena: after a winner is selected, the loser side continues to
/// receive status events and transitions independently. It is NOT force-stopped.
#[test]
fn interactive_arena_loser_keeps_running_after_winner() {
    let (mut log, log_path) =
        common::create_test_log("interactive_arena_loser_keeps_running_after_winner");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("int-loser", claude, codex, TaskState::Running);

    send_status(&mut card, "int-loser-left", TaskState::Running, &settings);
    send_status(&mut card, "int-loser-right", TaskState::Running, &settings);

    // Keep left while right is STILL RUNNING
    card.mark_arena_winner(ArenaSide::Left);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "right still running: right.state={:?}, card.state={:?}",
        arena.right.state, card.task.state
    );

    // Card stays Running because loser is still active
    assert_eq!(
        arena.right.state,
        TaskState::Running,
        "loser still Running (not killed)"
    );
    assert_eq!(
        card.task.state,
        TaskState::Running,
        "card Running while loser active"
    );

    // Loser finishes naturally
    send_status(&mut card, "int-loser-right", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "loser paused: right.state={:?}, card.state={:?}",
        arena.right.state, card.task.state
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.right.state,
        TaskState::Paused,
        "loser reaches Paused naturally; log={log_hint}"
    );
    // Once loser is terminal/idle, card derives from winner
    // Winner (left) is Running, so card is still Running
    // Actually left is still Running (we didn't pause it)
    // Card state derived from winner while loser is Paused (non-terminal in interactive)
    // derive_arena_card_state: loser NOT terminal (Paused isn't terminal) → card Running
    assert_eq!(
        card.task.state,
        TaskState::Running,
        "card Running (loser Paused isn't terminal in interactive mode); log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Interactive: per-side output isolation (no cross-contamination)
// ---------------------------------------------------------------------------

/// Interactive arena: output from each agent's session goes to its own
/// `recent_output` vec, not the other side's. This ensures the rendered
/// arena card shows correct per-pane content.
#[test]
fn interactive_arena_per_side_output_isolation() {
    let (mut log, log_path) =
        common::create_test_log("interactive_arena_per_side_output_isolation");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(false),
        ..Default::default()
    };

    let mut card = make_arena_card("int-iso", claude, codex, TaskState::Running);

    send_status(&mut card, "int-iso-left", TaskState::Running, &settings);
    send_status(&mut card, "int-iso-right", TaskState::Running, &settings);

    // Send distinct Log events to each side
    card.process_task_event_for_session(
        "int-iso-left",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "Claude: editing src/main.rs".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
        &settings,
    );
    card.process_task_event_for_session(
        "int-iso-right",
        SessionEvent::Log {
            level: ah_core::LogLevel::Info,
            message: "Codex: running tests".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        },
        &settings,
    );

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(log, "left.recent_output={:?}", arena.left.recent_output);
    let _ = writeln!(log, "right.recent_output={:?}", arena.right.recent_output);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        !arena.left.recent_output.is_empty(),
        "left captured output; log={log_hint}"
    );
    assert!(
        !arena.right.recent_output.is_empty(),
        "right captured output; log={log_hint}"
    );

    // Cross-contamination check
    let left_has_codex_content =
        arena.left.recent_output.iter().any(|l| l.contains("running tests"));
    let right_has_claude_content =
        arena.right.recent_output.iter().any(|l| l.contains("editing src/main.rs"));
    assert!(
        !left_has_codex_content,
        "left must not have right's output; log={log_hint}"
    );
    assert!(
        !right_has_claude_content,
        "right must not have left's output; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Non-interactive: card highlighting and state progression
// ---------------------------------------------------------------------------

/// Non-interactive arena: the full state progression from launch to
/// battle_complete. Card state goes Queued → Running → Completed, with
/// battle_complete flag driving distinct visual treatment (⚔ emoji, primary
/// border, "Battle Complete" label — verified at ViewModel level).
#[test]
fn non_interactive_arena_full_state_progression() {
    let (mut log, log_path) =
        common::create_test_log("non_interactive_arena_full_state_progression");

    let claude = make_agent(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex = make_agent(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let settings = Settings {
        agent_arena_non_interactive: Some(true),
        ..Default::default()
    };

    let mut card = make_arena_card("ni-prog", claude, codex, TaskState::Queued);

    // Phase 1: Queued
    assert_eq!(card.task.state, TaskState::Queued);
    assert!(!card.battle_complete);

    // Phase 2: Both Running
    send_status(&mut card, "ni-prog-left", TaskState::Running, &settings);
    send_status(&mut card, "ni-prog-right", TaskState::Running, &settings);

    let _ = writeln!(log, "running: card.state={:?}", card.task.state);
    assert_eq!(card.task.state, TaskState::Running);
    assert!(!card.battle_complete);

    // Phase 3: Left finishes (Paused→Completed remap), right still Running
    send_status(&mut card, "ni-prog-left", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "left done: left={:?}, card={:?}",
        arena.left.state, card.task.state
    );
    assert_eq!(arena.left.state, TaskState::Completed);
    // Card still Running because right is active
    assert_eq!(card.task.state, TaskState::Running);
    assert!(!card.battle_complete);

    // Phase 4: Right finishes → both Completed → battle_complete
    send_status(&mut card, "ni-prog-right", TaskState::Paused, &settings);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "both done: left={:?}, right={:?}, card={:?}, battle_complete={}",
        arena.left.state, arena.right.state, card.task.state, card.battle_complete
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(arena.left.state, TaskState::Completed, "log={log_hint}");
    assert_eq!(arena.right.state, TaskState::Completed, "log={log_hint}");
    assert_eq!(card.task.state, TaskState::Completed, "log={log_hint}");
    assert!(card.battle_complete, "battle_complete set; log={log_hint}");
    assert!(card.arena.is_some(), "arena preserved; log={log_hint}");
    assert!(
        card.arena_originated,
        "arena_originated preserved; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Default settings are non-interactive
// ---------------------------------------------------------------------------

/// The default Settings must be interactive arena mode. Users can reprompt
/// agents and picking a winner kills the loser and collapses the card.
#[test]
fn default_settings_are_interactive_arena() {
    let (mut log, log_path) = common::create_test_log("default_settings_are_interactive_arena");

    let settings = Settings::default();
    let _ = writeln!(
        log,
        "arena_non_interactive={}",
        settings.arena_non_interactive()
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        !settings.arena_non_interactive(),
        "default settings must be interactive arena; log={log_hint}"
    );
}

// ---------------------------------------------------------------------------
// Arena output pane scrolling (DS-234 through DS-239)
// ---------------------------------------------------------------------------

/// Helper: create an arena card with N output lines on the left side.
fn make_arena_card_with_output(n_lines: usize) -> TaskExecutionViewModel {
    let claude = make_agent(
        AgentSoftware::Claude,
        "claude-sonnet-4-5-20250929",
        "Claude",
    );
    let codex = make_agent(AgentSoftware::Codex, "codex-1", "Codex");
    let settings = default_settings();
    let mut card = make_arena_card("scroll-test", claude, codex, TaskState::Running);
    send_status(&mut card, "scroll-test-left", TaskState::Running, &settings);
    send_status(
        &mut card,
        "scroll-test-right",
        TaskState::Running,
        &settings,
    );

    // Pump N log events into the left side so recent_output fills up.
    for i in 0..n_lines {
        card.process_task_event_for_session(
            "scroll-test-left",
            SessionEvent::Log {
                level: ah_core::LogLevel::Info,
                message: format!("line {i}"),
                tool_execution_id: None,
                ts: Utc::now(),
            },
            &settings,
        );
    }
    card
}

/// DS-234: scroll_arena_output scrolls back from the tail.
#[test]
fn arena_scroll_output_scrolls_back_from_tail() {
    let (mut log, log_path) = common::create_test_log("arena_scroll_output_scrolls_back_from_tail");

    let mut card = make_arena_card_with_output(50);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(log, "initial scroll_offset={}", arena.left.scroll_offset);
    assert_eq!(arena.left.scroll_offset, 0, "initial offset must be 0");

    // Scroll up by 5 lines (positive = back in history).
    card.scroll_arena_output(ArenaSide::Left, 5);
    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "after scroll up 5: offset={}",
        arena.left.scroll_offset
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.scroll_offset, 5,
        "scroll up 5 lines must set offset=5; log={log_hint}"
    );
    assert!(
        card.needs_redraw,
        "scroll must set needs_redraw; log={log_hint}"
    );
}

/// DS-235: scroll_arena_output scrolls forward (towards tail).
#[test]
fn arena_scroll_output_scrolls_forward_towards_tail() {
    let (mut log, log_path) =
        common::create_test_log("arena_scroll_output_scrolls_forward_towards_tail");

    let mut card = make_arena_card_with_output(50);

    // Scroll up 10, then back down 3.
    card.scroll_arena_output(ArenaSide::Left, 10);
    card.needs_redraw = false;
    card.scroll_arena_output(ArenaSide::Left, -3);
    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "after +10 then -3: offset={}",
        arena.left.scroll_offset
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.scroll_offset, 7,
        "scroll up 10 then down 3 must yield offset=7; log={log_hint}"
    );
    assert!(
        card.needs_redraw,
        "scroll must set needs_redraw; log={log_hint}"
    );
}

/// DS-236: scrolling down past tail clamps to zero.
#[test]
fn arena_scroll_output_clamps_at_zero() {
    let (mut log, log_path) = common::create_test_log("arena_scroll_output_clamps_at_zero");

    let mut card = make_arena_card_with_output(50);

    // Scroll up 5 then down 10 — should clamp to 0, not underflow.
    card.scroll_arena_output(ArenaSide::Left, 5);
    card.scroll_arena_output(ArenaSide::Left, -10);
    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(log, "after +5 -10: offset={}", arena.left.scroll_offset);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.scroll_offset, 0,
        "scroll past tail must clamp to 0; log={log_hint}"
    );
}

/// DS-237: scrolling up past the beginning clamps to max_offset.
#[test]
fn arena_scroll_output_clamps_at_max() {
    let (mut log, log_path) = common::create_test_log("arena_scroll_output_clamps_at_max");

    let mut card = make_arena_card_with_output(10);

    // Try to scroll way back — should clamp to (len - 1).
    card.scroll_arena_output(ArenaSide::Left, 9999);
    let arena = card.arena.as_ref().unwrap();
    let total = arena.left.recent_output.len();
    let expected_max = total.saturating_sub(1);
    let _ = writeln!(
        log,
        "total_lines={} expected_max={} offset={}",
        total, expected_max, arena.left.scroll_offset
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.scroll_offset, expected_max,
        "scroll past beginning must clamp to max; log={log_hint}"
    );
}

/// DS-238: scroll left vs right sides are independent.
#[test]
fn arena_scroll_output_left_right_independent() {
    let (mut log, log_path) = common::create_test_log("arena_scroll_output_left_right_independent");

    let mut card = make_arena_card_with_output(50);

    // Also add output to the right side.
    let settings = default_settings();
    for i in 0..30 {
        card.process_task_event_for_session(
            "scroll-test-right",
            SessionEvent::Log {
                level: ah_core::LogLevel::Info,
                message: format!("right line {i}"),
                tool_execution_id: None,
                ts: Utc::now(),
            },
            &settings,
        );
    }

    // Scroll left up 7, right up 3.
    card.scroll_arena_output(ArenaSide::Left, 7);
    card.scroll_arena_output(ArenaSide::Right, 3);

    let arena = card.arena.as_ref().unwrap();
    let _ = writeln!(
        log,
        "left={} right={}",
        arena.left.scroll_offset, arena.right.scroll_offset
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        arena.left.scroll_offset, 7,
        "left offset must be 7; log={log_hint}"
    );
    assert_eq!(
        arena.right.scroll_offset, 3,
        "right offset must be 3; log={log_hint}"
    );
}

/// DS-239: scroll on a non-arena card is a no-op (no panic).
#[test]
fn arena_scroll_output_noop_on_non_arena_card() {
    let (mut log, log_path) = common::create_test_log("arena_scroll_output_noop_on_non_arena_card");

    let task = TaskExecution {
        id: "non-arena".to_string(),
        repository: "repo".to_string(),
        branch: "main".to_string(),
        agents: vec![make_agent(AgentSoftware::Claude, "opus", "Claude")],
        state: TaskState::Running,
        timestamp: "2025-01-01T00:00:00Z".to_string(),
        activity: Vec::new(),
        delivery_status: Vec::new(),
        working_dir: None,
        handle: None,
    };
    let mut card = TaskExecutionViewModel {
        id: "non-arena".to_string(),
        task: task.clone(),
        title: "non-arena".to_string(),
        metadata: TaskMetadataViewModel {
            repository: task.repository.clone(),
            branch: task.branch.clone(),
            models: task.agents.clone(),
            state: task.state,
            timestamp: task.timestamp.clone(),
            delivery_indicators: String::new(),
        },
        info: Default::default(),
        height: 1,
        card_type: TaskCardType::Active {
            activity_entries: Vec::new(),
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
    };

    // Must not panic.
    card.scroll_arena_output(ArenaSide::Left, 5);
    let _ = writeln!(log, "no-op scroll completed without panic");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        !card.needs_redraw,
        "no-op scroll must not set needs_redraw; log={log_hint}"
    );
}
