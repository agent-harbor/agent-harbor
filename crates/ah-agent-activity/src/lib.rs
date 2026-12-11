// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The agent activity record and the restart capture of Live Upgrades (LU-M5).
//!
//! - [`ActivityRecord`]: what the agent is doing now, built from the generic
//!   signals (command relay, keepers, process tree, PTY screen, hook events)
//!   and the agent's own report (Live-Upgrades.md § The activity model).
//! - [`checkpoint_blockers`] / [`is_safe_checkpoint`]: the safe-checkpoint
//!   predicate of LU-AREQ8, with the three readings of OD-19, and
//!   [`QuietPeriod`] for the 5 s condition of OD-19 (a).
//! - [`RestartCapture`]: the `session.restart.capture` event written before a
//!   restart, redacted through the secret shielding of
//!   `ah-credentials::secret_patterns` (LU-AREQ9).
//! - [`CheckpointPublisher`] / [`CheckpointReport`]: the checkpoint the daemon
//!   can query, published for every agent as `session.activity.checkpoint`.
//! - [`reconcile_running`]: an activity discrepancy between the generic
//!   signals and the agent's report, logged and resolved conservatively.
//!
//! - [`SessionState`] / [`session_state`]: the session activity state whose
//!   `waiting_on_operator` is "needs input" (Session-Activity-States.md,
//!   NI-AREQ1), read from the same record as the checkpoint.
//! - [`ClaudeTaskLedger`]: Claude Code's sub-agents and background work, read
//!   from its transcripts (rules T1 to T9).
//! - [`ProcessTreeObserver`]: tool executions and background work from the
//!   session's process tree (the command relays and the supervisor's adopted
//!   children), for every agent.
//!
//! This crate holds the rules, and one reader the runner uses: the Linux listing
//! of the session's process tree (`list_descendants`). The runner feeds it the
//! signals and writes the events it produces.
//!
//! Spec: `specs/Live-Upgrades.md` § Session Activity, Checkpoints and Restart
//! Capture; decisions OD-4, OD-15, OD-19.

mod capture;
mod checkpoint;
mod checkpoint_publisher;
mod claude_ledger;
mod claude_replay;
mod declaration;
mod discrepancy;
mod draft;
mod probe;
#[cfg(unix)]
mod probe_agents;
#[cfg(unix)]
mod probe_driver;
mod probe_exec;
#[cfg(unix)]
mod probe_mock;
#[cfg(unix)]
mod probe_screen;
#[cfg(unix)]
mod probe_tmux;
mod process_tree;
mod record;
mod screen;
mod snapshot;
mod state;
mod subagent;
mod tracker;

pub use capture::{
    AgentIdentity, AgentReportCapture, CaptureInput, CaptureSources, Captured, RestartCapture,
    RestartCause, redact_text,
};
pub use checkpoint::{
    Blocker, QUIET_PERIOD_MS, QuietPeriod, checkpoint_blockers, is_resume_confirmed,
    is_safe_checkpoint,
};
pub use checkpoint_publisher::{
    CHECKPOINT_EVENT, CheckpointPublisher, CheckpointReport, HEARTBEAT_MS, STALE_AFTER_MS,
};
pub use claude_ledger::{
    ClaudeTaskLedger, LEDGER_LINE_EVENT, LEDGER_REBUILT_EVENT, ledger_projection, parse_rfc3339_ms,
    reduce_queued_text,
};
pub use claude_replay::{
    line_ended_task_ids, line_time_ms, notified_task_ids, read_only_session_lines,
    read_session_lines, replay_lines, session_transcripts,
};
pub use declaration::declaration_for_software;
pub use declaration::{
    DECLARATIONS, DraftSource, LiveUpgradeDeclaration, Measured, QuitCommand, ResumeBehavior,
    declaration_for,
};
pub use discrepancy::{ActivityDiscrepancy, reconcile_running};
pub use draft::{DraftStore, bracketed_paste, read_draft, read_draft_undimmed, read_screen_draft};
pub use probe::{
    ProbeCache, ProbeCheck, ProbeObservation, ProbeOutcome, ProbeRunner, ProbeUnavailable, evaluate,
};
#[cfg(unix)]
pub use probe_agents::{LAB_REPLY, PreparedLab, prepare_agent_lab};
#[cfg(unix)]
pub use probe_driver::{LabScreenDriver, join_checks};
pub use probe_exec::{
    ExecutableIdentity, ExecutableProbeRunner, ProbeStore, ScenarioDriver, ScenarioObservation,
    VersionError, run_version,
};
#[cfg(unix)]
pub use probe_mock::{RequestLog, ScenarioMock, free_port, log_bodies_mention};
#[cfg(unix)]
pub use probe_screen::{
    LabSession, QuitSteps, ScreenObservation, TurnEndMarker, run_screen_checks,
};
#[cfg(unix)]
pub use probe_tmux::PrivateTmux;
#[cfg(target_os = "linux")]
pub use process_tree::list_descendants;
pub use process_tree::{
    IN_PLACE_ENV, ProcessTreeObserver, RELAY_BINARY, TreeProcess, is_relay_argv,
};
pub use record::{ActivityItem, ActivityRecord, Draft, Observed, Turn, Ui};
pub use screen::{PromptFrame, classify_screen};
pub use snapshot::{
    CAPTURE_EVENT, DISCREPANCY_EVENT, SNAPSHOT_EVENT, SNAPSHOT_HEARTBEAT_MS, SnapshotPublisher,
    record_from_snapshot, recovery_capture, snapshot_json,
};
pub use state::{
    LOGIN_EXPIRED_REASON, NATIVE_QUESTION_SOURCE, STATE_EVENT, SessionState, StatePublisher,
    StateSource, StateUpdate, has_self_resuming_work, session_state,
};
pub use subagent::{AGENT_TOOL, tool_use_id_for_agent};
pub use tracker::{
    ActivityTracker, BACKGROUND_PRESUMED_ENDED_AFTER_MS, Observability, ParkKind,
    QUEUED_INPUT_TAKEN_AFTER_STOP_MS, Signal,
};
