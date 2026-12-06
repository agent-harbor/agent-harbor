// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NI-M1: the session-state scenarios of `tests/scenarios/session-state`
//! replayed through the classifier that shipped before NI-AREQ1, to show
//! that it calls a session "needs input" while its sub-agents and background
//! work run (specs/Session-Activity-States.md § Scenario Files).
//!
//! No mocks: each step becomes the `SessionEvent`s the shipped pieces emit
//! for it, and the shipped inbox fold (`WaitFold`) decides whether the session
//! waits:
//!
//! - the recorder's hook task (`crates/ah-tui/src/record.rs`) emits the
//!   `claude-stop-hook` park pair on `Stop` and `SessionResumed` on
//!   `UserPromptSubmit`;
//! - the native question pipe (`crates/ah-tui/src/native_tui_question_pipe.rs`)
//!   parks a question with the `QuestionPending` kind and emits
//!   `SessionResumed` when it is answered;
//! - the native session-file projector (`NativeSessionApiProjector` in
//!   `crates/ah-agents/src/session_watchers/recorder_ingest.rs`) turns the
//!   main transcript's user text lines (prompts, but also local commands,
//!   interrupts and compaction summaries) into `UserInput` and its tool
//!   calls into `ToolUse`;
//! - nothing else in a Claude Code session reaches the fold.

use std::path::PathBuf;

use ah_rest_api_contract::{AwaitingInputKind, SessionDeliverer, SessionEvent, SessionToolStatus};
use ah_rest_server::inbox::WaitFold;
use ah_scenario_format::session_state::{
    ExpectedState, HookEvent, ScreenState, SessionStateScenario, StepAction, TranscriptEntry,
    parse_duration_ms,
};

/// Seconds since the epoch at the scenario's start (2026-11-05T00:00:00Z).
const START_S: u64 = 1_793_836_800;

/// The events the shipped recorder emits for one step, at `now_s`.
fn shipped_events(action: &StepAction, now_s: u64) -> Vec<SessionEvent> {
    let tool_use = |name: &str| {
        vec![SessionEvent::tool_use(
            name.to_owned(),
            String::new(),
            format!("toolu-{now_s}"),
            SessionToolStatus::Started,
            now_s,
        )]
    };
    match action {
        StepAction::Hook(HookEvent::Stop) => SessionEvent::awaiting_input_pair(
            "claude-stop-hook",
            AwaitingInputKind::TurnEnded,
            now_s,
        ),
        StepAction::Hook(HookEvent::UserPromptSubmit) => {
            vec![SessionEvent::session_resumed(
                SessionDeliverer::Human,
                now_s,
            )]
        }
        StepAction::Hook(HookEvent::SubagentStop | HookEvent::Notification) => Vec::new(),
        StepAction::Screen(ScreenState::Question | ScreenState::Permission) => {
            SessionEvent::awaiting_input_pair(
                "scenario:native-question:1",
                AwaitingInputKind::QuestionPending,
                now_s,
            )
        }
        StepAction::Screen(ScreenState::IdlePrompt) => {
            vec![SessionEvent::session_resumed(
                SessionDeliverer::System,
                now_s,
            )]
        }
        // The projector reads the main transcript only.
        StepAction::Transcript(step) if step.in_agent.is_some() => Vec::new(),
        StepAction::Transcript(step) => match &step.entry {
            // Every user text line becomes `UserInput`: prompts of any
            // origin, meta prompts, local commands, interrupts, compaction
            // summaries and a wakeup's prompt (`claude_code.rs`).
            TranscriptEntry::UserPrompt { .. }
            | TranscriptEntry::MetaPrompt { .. }
            | TranscriptEntry::LocalCommand { .. }
            | TranscriptEntry::Interrupt {}
            | TranscriptEntry::CompactSummary {}
            | TranscriptEntry::WakeupFires {} => vec![SessionEvent::user_input(
                "scenario prompt".to_owned(),
                "text",
                None,
                None,
                now_s,
            )],
            TranscriptEntry::AsyncAgentLaunched { .. } => tool_use("Agent"),
            TranscriptEntry::ToolCall { name, .. } => tool_use(name),
            TranscriptEntry::BackgroundCommand { .. } => tool_use("Bash"),
            TranscriptEntry::Monitor { .. } => tool_use("Monitor"),
            TranscriptEntry::ScheduleWakeup { .. } => tool_use("ScheduleWakeup"),
            TranscriptEntry::TaskStop { .. } => tool_use("TaskStop"),
            TranscriptEntry::SendMessageResumed { .. } => tool_use("SendMessage"),
            // Queue operations, notifications, tool results (also an
            // interrupted one), the agent's text and API errors release
            // nothing: `WaitFold` reads no such event.
            _ => Vec::new(),
        },
        StepAction::Advance(_) | StepAction::AgentExit(_) => Vec::new(),
    }
}

#[test]
fn test_ni_m1_todays_classifier_misreports_self_resuming_sessions() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/scenarios/session-state");
    let scenarios = SessionStateScenario::load_dir(&dir).expect("the session-state scenarios load");
    let mut misreported = Vec::new();
    let mut controls = Vec::new();
    for (name, scenario) in scenarios {
        let mut events = Vec::new();
        let mut now_s = START_S;
        let mut wrong = false;
        let mut self_resuming = false;
        for step in &scenario.steps {
            now_s += 1;
            if let StepAction::Advance(duration) = &step.action {
                now_s += parse_duration_ms(duration).expect("validated duration") / 1_000;
            }
            events.extend(shipped_events(&step.action, now_s));
            let waits = WaitFold::of(&events).waiting().is_some();
            if step.expect.state == ExpectedState::WaitingOnBackground {
                self_resuming = true;
                if waits {
                    wrong = true;
                }
            }
        }
        match (self_resuming, wrong) {
            (true, true) => misreported.push(name),
            (true, false) => panic!("{name}: today's classifier gets its background waits right"),
            (false, _) => controls.push(name),
        }
    }
    // Every scenario with self-resuming work is misreported; the remaining
    // ones are the controls, which have none.
    assert_eq!(
        controls,
        [
            "compaction_api_error_and_tool_interrupt",
            "fresh_session_is_idle",
            "late_transcript_line_after_stop",
            "local_command_and_interrupt",
            "stop_hook_block_cap_ends_the_turn",
            "stop_hook_feedback_continues_the_turn",
            "turn_end_with_nothing_running",
        ]
    );
    // 13 since `subagent_tool_use_during_a_question` (2026-11-08): today's
    // classifier lets the sub-agent's tool call release the main agent's
    // open question.
    assert_eq!(misreported.len(), 13, "{misreported:?}");
}
