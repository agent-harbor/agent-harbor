// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The checkpoint the daemon can query (Live-Upgrades.md § Safe checkpoint).
//!
//! The runner owns the activity record; the daemon that decides an upgrade
//! reads only the runner's events. [`CheckpointPublisher`] turns the record's
//! blockers ([`crate::checkpoint_blockers`]) into a `session.activity.checkpoint`
//! payload whenever they change, for every agent (the `session.activity.state`
//! of the Claude Code ledger exists for one agent only). [`CheckpointReport`]
//! is the daemon's reading of the latest payload.
//!
//! The payload carries when the condition began to hold, not whether the
//! quiet period of OD-19 (a) has passed: that depends on the reader's clock, so
//! [`CheckpointReport::reached`] decides it at query time and the runner
//! publishes only on a change, never on a timer.

use serde::Deserialize;

use crate::checkpoint::{QUIET_PERIOD_MS, checkpoint_blockers};
use crate::tracker::ActivityTracker;

/// How often an unchanged report is repeated: the reader treats a report older
/// than [`STALE_AFTER_MS`] as unknown, so a silent runner is told from a quiet
/// one.
pub const HEARTBEAT_MS: u64 = 15_000;

/// How old the latest report may be before the reader no longer trusts it: the
/// runner died, was replaced by one that publishes none, or lost the report.
/// Longer than two heartbeats, so one lost beat is tolerated.
pub const STALE_AFTER_MS: u64 = 45_000;

/// The observation name of a published checkpoint report.
pub const CHECKPOINT_EVENT: &str = "session.activity.checkpoint";

/// Publishes the checkpoint report of one session's tracker when it changes.
#[derive(Clone, Debug, Default)]
pub struct CheckpointPublisher {
    /// The blockers last published, and since when the condition has held
    /// (`None` while a blocker stands). `None` before the first observation.
    last: Option<(Vec<String>, Option<u64>)>,
    /// When the last report was published.
    published_at: u64,
}

impl CheckpointPublisher {
    pub fn new() -> Self {
        Self::default()
    }

    /// When the next heartbeat is due (epoch milliseconds), if an unchanged
    /// report is to be repeated; `0` before the first report, which is due
    /// at once. The runner sleeps to this instead of looking on a timer.
    pub fn heartbeat_due_ms(&self) -> u64 {
        match &self.last {
            Some(_) => self.published_at.saturating_add(HEARTBEAT_MS),
            None => 0,
        }
    }

    /// Observes `tracker` at `now_ms` (the runner's clock, epoch milliseconds).
    /// Returns the payload to publish when the blockers changed, else `None`.
    pub fn observe(&mut self, tracker: &ActivityTracker, now_ms: u64) -> Option<serde_json::Value> {
        let blockers: Vec<String> = checkpoint_blockers(tracker.record())
            .iter()
            .map(|blocker| blocker.label())
            .collect();
        if let Some((last, holds_since)) = &self.last {
            if *last == blockers {
                // Unchanged: repeat it only as a heartbeat, with the quiet
                // period's start kept.
                if now_ms.saturating_sub(self.published_at) < HEARTBEAT_MS {
                    return None;
                }
                self.published_at = now_ms;
                return Some(payload(last, *holds_since));
            }
        }
        // The condition begins to hold when the blockers become empty; a
        // change between two non-empty sets starts nothing.
        let holds_since = blockers.is_empty().then_some(now_ms);
        let report = payload(&blockers, holds_since);
        self.last = Some((blockers, holds_since));
        self.published_at = now_ms;
        Some(report)
    }
}

fn payload(blockers: &[String], holds_since: Option<u64>) -> serde_json::Value {
    serde_json::json!({
        "safe": blockers.is_empty(),
        "blockers": blockers,
        "holds_since": holds_since,
    })
}

/// The latest `session.activity.checkpoint` a runner published.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CheckpointReport {
    safe: bool,
    /// Why the record is not a checkpoint; empty when it is one.
    pub blockers: Vec<String>,
    /// When the condition began to hold, in the runner's epoch milliseconds.
    pub holds_since: Option<u64>,
    /// When the runner published it (the event's time), set by the reader with
    /// [`CheckpointReport::at`]; a report without it is not trusted.
    #[serde(skip)]
    reported_at: Option<u64>,
}

impl CheckpointReport {
    /// Reads a published payload. A payload that does not parse, or lacks a
    /// field, is `None`: the daemon then treats the checkpoint as unknown,
    /// never as reached.
    pub fn from_payload(payload: &[u8]) -> Option<Self> {
        serde_json::from_slice(payload).ok()
    }

    /// A report from the parts a session view keeps (`blockers` and
    /// `holds_since` as published).
    pub fn from_parts(blockers: Vec<String>, holds_since: Option<u64>) -> Self {
        Self {
            safe: blockers.is_empty(),
            blockers,
            holds_since,
            reported_at: None,
        }
    }

    /// The report as published at `reported_at` (epoch milliseconds).
    pub fn at(mut self, reported_at: u64) -> Self {
        self.reported_at = Some(reported_at);
        self
    }

    /// Whether the record is a safe checkpoint, before the quiet period.
    pub fn is_safe(&self) -> bool {
        self.safe && self.blockers.is_empty()
    }

    /// Whether an upgrade may act: the condition has held for
    /// [`QUIET_PERIOD_MS`] by `now_ms`. A clock earlier than the start (the
    /// runner's clock is ahead of the reader's) is not reached.
    pub fn reached(&self, now_ms: u64) -> bool {
        // A runner that stopped reporting (or one that never stamped) is not
        // evidence of anything.
        let fresh = self.reported_at.is_some_and(|at| now_ms.saturating_sub(at) <= STALE_AFTER_MS);
        match self.holds_since {
            Some(since) if fresh && self.is_safe() => {
                now_ms >= since && now_ms - since >= QUIET_PERIOD_MS
            }
            _ => false,
        }
    }
}
