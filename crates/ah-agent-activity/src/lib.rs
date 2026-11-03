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
//! - [`reconcile_running`]: an activity discrepancy between the generic
//!   signals and the agent's report, logged and resolved conservatively.
//!
//! This crate holds only the rules. The runner feeds it the signals and writes
//! the events it produces.
//!
//! Spec: `specs/Live-Upgrades.md` § Session Activity, Checkpoints and Restart
//! Capture; decisions OD-4, OD-15, OD-19.

mod capture;
mod checkpoint;
mod discrepancy;
mod draft;
mod record;

pub use capture::{
    AgentIdentity, CaptureInput, CaptureSources, Captured, RestartCapture, RestartCause,
    redact_text,
};
pub use checkpoint::{
    Blocker, QUIET_PERIOD_MS, QuietPeriod, checkpoint_blockers, is_safe_checkpoint,
};
pub use discrepancy::{ActivityDiscrepancy, reconcile_running};
pub use draft::{DraftStore, bracketed_paste, read_screen_draft};
pub use record::{ActivityItem, ActivityRecord, Draft, Observed, Turn, Ui};
