// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A runner's report to its daemon: a heartbeat, or the end record of its
//! execution (Agent Session Supervision §3.3, operator decision 2026-11-25;
//! milestone M4, deliverable 6).
//!
//! The runner sends one every [`RUNNER_HEARTBEAT_INTERVAL`], carrying its
//! execution epoch and the state of its session cgroup. The daemon stores
//! the latest in the obligation (`session_obligations.latest_heartbeat_json`)
//! when its epoch is the obligation's. A runner whose last stored heartbeat
//! is older than [`RUNNER_STALE_AFTER`] (three missed heartbeats) is stale
//! ([`runner_is_stale`]); 15 seconds is inside the salvage window, so a
//! stale runner may still reconnect and is never replaced on that ground
//! alone (§4 step 3).
//!
//! On the wire a report is JSON inside a never-published carrier frame
//! (`SessionEvent::RunnerReport`, `SessionEventSeq` number 0;
//! `specs/Daemon-Hot-Upgrades.md` § Daemon Recording Aggregator). It holds
//! no secret: PIDs, a cgroup path, counters and the classified end.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// How often a runner sends a heartbeat (§3.3 rule 1).
pub const RUNNER_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// How many heartbeats may be missed before a runner is stale (§3.3 rule 2).
pub const RUNNER_MISSED_HEARTBEATS_BEFORE_STALE: u32 = 3;

/// How long after its last stored heartbeat a runner is stale: three missed
/// heartbeats (§3.3 rule 2).
pub const RUNNER_STALE_AFTER: Duration =
    Duration::from_secs(5 * RUNNER_MISSED_HEARTBEATS_BEFORE_STALE as u64);

/// The schema of [`RunnerReport`].
pub const RUNNER_REPORT_SCHEMA: u32 = 1;

/// The largest encoded report accepted. A report is a few hundred bytes; the
/// end record makes it a few KiB. The bound keeps a malformed or hostile
/// frame from being stored.
pub const RUNNER_REPORT_MAX_BYTES: usize = 64 * 1024;

/// What a [`RunnerReport`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerReportKind {
    /// The runner is alive; sent every [`RUNNER_HEARTBEAT_INTERVAL`].
    Heartbeat,
    /// The runner's execution ended; [`RunnerReport::end`] holds its end
    /// record. Never replaced by a heartbeat of the same epoch.
    Ended,
}

/// The runner's session cgroup as last read, for a report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerContainmentState {
    /// The session cgroup, when the runner has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup: Option<String>,
    /// Whether it holds a process (`cgroup.events` `populated`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub populated: Option<bool>,
    /// `memory.events` `oom_kill`, as last read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oom_kill: Option<u64>,
    /// `memory.events` `oom_group_kill`, as last read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oom_group_kill: Option<u64>,
    /// Why there is no session cgroup, or why it could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

/// A runner's report: a heartbeat or the end record of its execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerReport {
    /// [`RUNNER_REPORT_SCHEMA`].
    pub schema: u32,
    pub kind: RunnerReportKind,
    /// The session the runner records.
    pub session_id: String,
    /// The session execution epoch the runner was launched under, when the
    /// launch gave it one (`ah agent record --execution-epoch`). A report without
    /// one is never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_epoch: Option<u64>,
    /// The runner's PID.
    pub runner_pid: u32,
    /// The host boot the runner runs in.
    pub host_boot_id: String,
    /// When the runner made the report, in milliseconds since the Unix epoch.
    pub sent_at_ms: u64,
    pub containment: RunnerContainmentState,
    /// The end record of the execution (`ExecutionEndRecord`), for
    /// [`RunnerReportKind::Ended`] only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<serde_json::Value>,
}

/// Why a [`RunnerReport`] is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerReportError(pub String);

impl std::fmt::Display for RunnerReportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid runner report: {}", self.0)
    }
}

impl std::error::Error for RunnerReportError {}

impl RunnerReport {
    /// Check the report's shape: the schema, a session id, a runner PID, a
    /// boot id, and an end record exactly when it is [`RunnerReportKind::Ended`].
    ///
    /// # Errors
    ///
    /// [`RunnerReportError`] naming the first violation.
    pub fn validate(&self) -> Result<(), RunnerReportError> {
        let refuse = |why: &str| Err(RunnerReportError(why.to_string()));
        if self.schema != RUNNER_REPORT_SCHEMA {
            return refuse("unknown schema");
        }
        if self.session_id.trim().is_empty() {
            return refuse("no session id");
        }
        if self.runner_pid == 0 {
            return refuse("no runner pid");
        }
        if self.host_boot_id.trim().is_empty() {
            return refuse("no host boot id");
        }
        match (self.kind, self.end.is_some()) {
            (RunnerReportKind::Ended, false) => refuse("an ended report without its end record"),
            (RunnerReportKind::Heartbeat, true) => refuse("a heartbeat with an end record"),
            _ => Ok(()),
        }
    }

    /// The report as JSON, as it travels and is stored.
    ///
    /// # Errors
    ///
    /// [`RunnerReportError`] when it is invalid or encodes larger than
    /// [`RUNNER_REPORT_MAX_BYTES`].
    pub fn to_json(&self) -> Result<String, RunnerReportError> {
        self.validate()?;
        let text = serde_json::to_string(self)
            .map_err(|error| RunnerReportError(format!("cannot encode: {error}")))?;
        if text.len() > RUNNER_REPORT_MAX_BYTES {
            return Err(RunnerReportError(format!(
                "{} bytes, more than {RUNNER_REPORT_MAX_BYTES}",
                text.len()
            )));
        }
        Ok(text)
    }

    /// Read a report from its JSON, refusing one larger than
    /// [`RUNNER_REPORT_MAX_BYTES`] or invalid.
    ///
    /// # Errors
    ///
    /// [`RunnerReportError`] for oversized, malformed or invalid input.
    pub fn from_json(bytes: &[u8]) -> Result<Self, RunnerReportError> {
        if bytes.len() > RUNNER_REPORT_MAX_BYTES {
            return Err(RunnerReportError(format!(
                "{} bytes, more than {RUNNER_REPORT_MAX_BYTES}",
                bytes.len()
            )));
        }
        let report: Self = serde_json::from_slice(bytes)
            .map_err(|error| RunnerReportError(format!("cannot decode: {error}")))?;
        report.validate()?;
        Ok(report)
    }

    /// Whether `self` may replace `stored`, the report already kept for the
    /// same session: an `ended` report is never replaced by a heartbeat of
    /// the same epoch (§3.3), and anything else is replaced by the newer.
    #[must_use]
    pub fn may_replace(&self, stored: &RunnerReport) -> bool {
        !(stored.kind == RunnerReportKind::Ended
            && self.kind == RunnerReportKind::Heartbeat
            && stored.execution_epoch == self.execution_epoch)
    }
}

/// Whether a runner whose last stored heartbeat arrived `since_last` ago is
/// stale (§3.3 rule 2) under the default threshold, [`RUNNER_STALE_AFTER`].
/// Staleness is not absence; a stale runner may still reconnect during
/// salvage.
#[must_use]
pub fn runner_is_stale(since_last: Duration) -> bool {
    runner_is_stale_after(since_last, RUNNER_STALE_AFTER)
}

/// [`runner_is_stale`] under the configured threshold `stale_after`
/// (`supervision.stale-after`, which defaults to three missed heartbeats of
/// the configured interval).
#[must_use]
pub fn runner_is_stale_after(since_last: Duration, stale_after: Duration) -> bool {
    since_last > stale_after
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heartbeat(epoch: Option<u64>) -> RunnerReport {
        RunnerReport {
            schema: RUNNER_REPORT_SCHEMA,
            kind: RunnerReportKind::Heartbeat,
            session_id: "s-1".into(),
            execution_epoch: epoch,
            runner_pid: 42,
            host_boot_id: "boot".into(),
            sent_at_ms: 1,
            containment: RunnerContainmentState::default(),
            end: None,
        }
    }

    fn ended(epoch: Option<u64>) -> RunnerReport {
        RunnerReport {
            kind: RunnerReportKind::Ended,
            end: Some(serde_json::json!({"evidence": "x"})),
            ..heartbeat(epoch)
        }
    }

    /// §3.3: five-second heartbeats, stale after three missed (15 s).
    #[test]
    fn a_runner_is_stale_after_three_missed_heartbeats() {
        assert_eq!(RUNNER_HEARTBEAT_INTERVAL, Duration::from_secs(5));
        assert_eq!(RUNNER_STALE_AFTER, Duration::from_secs(15));
        assert!(!runner_is_stale(Duration::from_secs(15)));
        assert!(runner_is_stale(Duration::from_millis(15_001)));
        assert!(!runner_is_stale(Duration::from_secs(4)));
    }

    #[test]
    fn a_report_round_trips_and_malformed_ones_are_refused() {
        let report = ended(Some(3));
        let text = report.to_json().expect("encodes");
        assert_eq!(RunnerReport::from_json(text.as_bytes()), Ok(report));
        let mut no_end = ended(Some(3));
        no_end.end = None;
        assert!(no_end.to_json().is_err());
        let mut with_end = heartbeat(Some(3));
        with_end.end = Some(serde_json::json!({}));
        assert!(with_end.validate().is_err());
        let mut nameless = heartbeat(None);
        nameless.session_id = " ".into();
        assert!(nameless.validate().is_err());
        assert!(RunnerReport::from_json(&vec![b' '; RUNNER_REPORT_MAX_BYTES + 1]).is_err());
        assert!(RunnerReport::from_json(b"{}").is_err());
    }

    /// An end record is never replaced by a heartbeat of its epoch, and is
    /// by anything of another epoch.
    #[test]
    fn an_end_record_is_not_replaced_by_a_heartbeat_of_its_epoch() {
        assert!(!heartbeat(Some(3)).may_replace(&ended(Some(3))));
        assert!(heartbeat(Some(4)).may_replace(&ended(Some(3))));
        assert!(ended(Some(3)).may_replace(&heartbeat(Some(3))));
        assert!(heartbeat(Some(3)).may_replace(&heartbeat(Some(3))));
    }
}
