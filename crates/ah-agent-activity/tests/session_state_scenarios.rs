// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NI-M2: the session-state scenarios of `tests/scenarios/session-state`
//! played against the detector, with the expected state checked after every
//! step (NI-AREQ2; specs/Session-Activity-States.md § Scenario Files).
//!
//! No mocks: the transcript steps are rendered as the Claude Code transcript
//! lines the recorder reads (`ClaudeTranscript`) and fed through the same
//! `ClaudeTaskLedger` the recorder uses; hooks, screens, the clock and the
//! agent's exit become the signals the recorder applies for them. The
//! shipped classifier is replayed on the same files in
//! `crates/ah-rest-server/tests/needs_input_todays_classifier_ni_m1.rs`; the
//! end-to-end play under the real recorder and daemon is NI-M3's test.

use std::path::PathBuf;

use ah_agent_activity::{
    ActivityTracker, ClaudeTaskLedger, ParkKind, SessionState, Signal, Ui, is_safe_checkpoint,
    ledger_projection, reduce_queued_text, session_state,
};
use ah_scenario_format::session_state::{
    ClaudeTranscript, Expectation, ExpectedState, HookEvent, ScreenState, SessionStateScenario,
    StepAction, parse_duration_ms,
};

/// 2026-11-05T00:00:00Z: an arbitrary fixed start, so every run is the same.
const START_MS: u64 = 1_793_836_800_000;

/// The clock advances this much before every step (Scenario-Format.md
/// § Session-state scenarios), so the steps happen in order in time.
const STEP_MS: u64 = 1_000;

fn scenarios() -> Vec<(String, SessionStateScenario)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/scenarios/session-state");
    SessionStateScenario::load_dir(&dir).expect("the session-state scenarios load")
}

/// What one classifier reports after a step.
#[derive(Debug, PartialEq, Eq)]
struct Reported {
    state: SessionState,
    needs_input: bool,
    checkpoint: bool,
    sub_agents: usize,
    tool_executions: usize,
    background: usize,
    watchers: usize,
    schedules: usize,
    queued_input: usize,
}

/// The detector: the session's activity tracker, fed as the recorder feeds it.
struct Detector {
    tracker: ActivityTracker,
    ledger: ClaudeTaskLedger,
    transcript: ClaudeTranscript,
    now_ms: u64,
    /// Set to read each transcript line's ledger projection instead of the
    /// line (`specs/Session-Activity-States.md` § The ledger projection),
    /// with a second ledger reading the lines themselves beside it.
    projection: Option<Projection>,
}

/// A detector that reads ledger projections, and what it found when the
/// ledger reading the lines themselves gave other signals.
struct Projection {
    lines_ledger: ClaudeTaskLedger,
    differences: Vec<String>,
}

/// `signals` as they can be compared between a line and its projection: a
/// queued item's text reduced, a task's command left out (the projection keeps
/// none). Neither changes what is counted.
fn comparable(signals: Vec<Signal>) -> Vec<Signal> {
    signals
        .into_iter()
        .map(|signal| match signal {
            Signal::QueuedInput { text } => Signal::QueuedInput {
                text: reduce_queued_text(&text),
            },
            Signal::QueuedInputTaken { text } => Signal::QueuedInputTaken {
                text: reduce_queued_text(&text),
            },
            Signal::BackgroundTaskStarted { id, now_ms, .. } => Signal::BackgroundTaskStarted {
                id,
                command: String::new(),
                now_ms,
            },
            Signal::WatcherStarted { id, kind, .. } => Signal::WatcherStarted {
                id,
                kind,
                command: String::new(),
            },
            other => other,
        })
        .collect()
}

impl Detector {
    /// A detector whose ledger reads the projections of the transcript lines.
    fn reading_projections() -> Self {
        Self {
            projection: Some(Projection {
                lines_ledger: ClaudeTaskLedger::default(),
                differences: Vec::new(),
            }),
            ..Self::new()
        }
    }

    fn new() -> Self {
        // The recorder runs the ledger, so the classes it reads are observed.
        let observability = ClaudeTaskLedger::observability();
        let mut tracker = ActivityTracker::new(observability);
        tracker.apply(Signal::Tick { now_ms: START_MS });
        Self {
            tracker,
            ledger: ClaudeTaskLedger::default(),
            transcript: ClaudeTranscript::default(),
            now_ms: START_MS,
            projection: None,
        }
    }

    fn apply(&mut self, action: &StepAction) {
        self.now_ms += STEP_MS;
        self.tracker.apply(Signal::Tick {
            now_ms: self.now_ms,
        });
        match action {
            StepAction::Hook(HookEvent::UserPromptSubmit) => {
                self.tracker.apply(Signal::TurnStarted)
            }
            StepAction::Hook(HookEvent::Stop) => {
                self.tracker.apply(Signal::ParkedAt {
                    kind: ParkKind::TurnEnded,
                    at_ms: self.now_ms,
                });
                // At a Stop the screen returns to the idle prompt, unless a
                // question is still open on it.
                if !matches!(self.tracker.record().ui, Ui::Question | Ui::Permission) {
                    self.tracker.apply(Signal::Screen(Ui::IdlePrompt));
                }
            }
            // Neither carries a task id, so neither changes the ledger; the
            // question itself is read from the screen.
            StepAction::Hook(HookEvent::SubagentStop | HookEvent::Notification) => {}
            StepAction::Transcript(step) => {
                let written_at = self.now_ms
                    - step.written_before.as_deref().and_then(parse_duration_ms).unwrap_or(0);
                for line in self.transcript.lines(&step.entry, step.in_agent.as_deref(), written_at)
                {
                    let sidechain = step.in_agent.is_some();
                    let signals = match self.projection.as_mut() {
                        None => self.ledger.signals(&line, sidechain, self.now_ms),
                        Some(projection) => {
                            let from_line = comparable(projection.lines_ledger.signals(
                                &line,
                                sidechain,
                                self.now_ms,
                            ));
                            // Applied as a replay reads it: the projection
                            // says itself whether it is a sub-agent's line.
                            let from_projection = ledger_projection(&line)
                                .map(|projected| {
                                    let projected_sidechain = projected
                                        .get("isSidechain")
                                        .and_then(serde_json::Value::as_bool)
                                        .unwrap_or(false);
                                    self.ledger.signals(
                                        &projected,
                                        projected_sidechain,
                                        self.now_ms,
                                    )
                                })
                                .unwrap_or_default();
                            if comparable(from_projection.clone()) != from_line {
                                projection.differences.push(format!(
                                    "{line}: the line gives {from_line:?}, its projection \
                                     {from_projection:?}"
                                ));
                            }
                            from_projection
                        }
                    };
                    for signal in signals {
                        self.tracker.apply(signal);
                    }
                }
            }
            StepAction::Screen(screen) => self.tracker.apply(Signal::Screen(match screen {
                ScreenState::IdlePrompt => Ui::IdlePrompt,
                ScreenState::Question => Ui::Question,
                ScreenState::Permission => Ui::Permission,
            })),
            StepAction::Advance(duration) => {
                self.now_ms += parse_duration_ms(duration).expect("validated duration");
                self.tracker.apply(Signal::Tick {
                    now_ms: self.now_ms,
                });
            }
            StepAction::AgentExit(_) => self.tracker.apply(Signal::AgentExited),
        }
    }

    fn reported(&self) -> Reported {
        let record = self.tracker.record();
        let state = session_state(&self.tracker);
        Reported {
            state,
            needs_input: state.needs_input(),
            checkpoint: is_safe_checkpoint(record),
            sub_agents: record.sub_agents.items().len(),
            tool_executions: record.tool_executions.items().len(),
            background: record.background.items().len(),
            watchers: record.watchers.items().len(),
            schedules: record.schedules.items().len(),
            queued_input: record.queued_input.items().len(),
        }
    }
}

fn expected_state(state: ExpectedState) -> SessionState {
    match state {
        ExpectedState::Idle => SessionState::Idle,
        ExpectedState::Working => SessionState::Working,
        ExpectedState::WaitingOnBackground => SessionState::WaitingOnBackground,
        ExpectedState::WaitingOnOperator => SessionState::WaitingOnOperator,
        ExpectedState::Ended => SessionState::Ended,
    }
}

/// Every field the step's expectation names that `reported` contradicts.
fn mismatches(expect: &Expectation, reported: &Reported) -> Vec<String> {
    let mut out = Vec::new();
    let mut check = |name: &str, expected: Option<String>, actual: String| {
        if let Some(expected) = expected.filter(|expected| *expected != actual) {
            out.push(format!("{name}: expected {expected}, reported {actual}"));
        }
    };
    check(
        "state",
        Some(format!("{:?}", expected_state(expect.state))),
        format!("{:?}", reported.state),
    );
    check(
        "needsInput",
        Some(expect.needs_input.unwrap_or(expect.state.needs_input()).to_string()),
        reported.needs_input.to_string(),
    );
    let counts = [
        (
            "checkpoint",
            expect.checkpoint.map(|b| b.to_string()),
            reported.checkpoint.to_string(),
        ),
        (
            "subAgents",
            expect.sub_agents.map(|n| n.to_string()),
            reported.sub_agents.to_string(),
        ),
        (
            "toolExecutions",
            expect.tool_executions.map(|n| n.to_string()),
            reported.tool_executions.to_string(),
        ),
        (
            "background",
            expect.background.map(|n| n.to_string()),
            reported.background.to_string(),
        ),
        (
            "watchers",
            expect.watchers.map(|n| n.to_string()),
            reported.watchers.to_string(),
        ),
        (
            "schedules",
            expect.schedules.map(|n| n.to_string()),
            reported.schedules.to_string(),
        ),
        (
            "queuedInput",
            expect.queued_input.map(|n| n.to_string()),
            reported.queued_input.to_string(),
        ),
    ];
    for (name, expected, actual) in counts {
        check(name, expected, actual);
    }
    out
}

#[test]
fn test_ni_m2_every_session_state_scenario_matches_at_every_step() {
    let mut failures = Vec::new();
    for (name, scenario) in scenarios() {
        let mut detector = Detector::new();
        for (index, step) in scenario.steps.iter().enumerate() {
            detector.apply(&step.action);
            let wrong = mismatches(&step.expect, &detector.reported());
            if !wrong.is_empty() {
                failures.push(format!(
                    "{name} step {} ({:?}): {}",
                    index + 1,
                    step.action,
                    wrong.join("; ")
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "detector mismatches:\n{}",
        failures.join("\n")
    );
}

/// T10 (`specs/Session-Activity-States.md` § The ledger projection): the
/// ledger reading each line's projection gives the signals it gives the line
/// itself (a queued item's text reduced), so every scenario still matches
/// at every step when the ledger reads only what the AHR records of it.
#[test]
fn test_ni_d2_every_scenario_matches_on_the_ledger_projection() {
    let mut failures = Vec::new();
    let mut differences = Vec::new();
    for (name, scenario) in scenarios() {
        let mut detector = Detector::reading_projections();
        for (index, step) in scenario.steps.iter().enumerate() {
            detector.apply(&step.action);
            let wrong = mismatches(&step.expect, &detector.reported());
            if !wrong.is_empty() {
                failures.push(format!("{name} step {}: {}", index + 1, wrong.join("; ")));
            }
        }
        let projection = detector.projection.expect("a projecting detector");
        differences.extend(projection.differences.into_iter().map(|d| format!("{name}: {d}")));
    }
    assert!(
        differences.is_empty() && failures.is_empty(),
        "projection differences:\n{}\nmismatches:\n{}",
        differences.join("\n"),
        failures.join("\n")
    );
}
