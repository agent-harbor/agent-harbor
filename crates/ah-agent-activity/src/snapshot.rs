// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The activity snapshot a runner persists, and the capture a restart builds
//! from it (Live-Upgrades.md § The restart capture: "the runner keeps the
//! activity record in its manifest … and the recovery uses the last one written,
//! marked `"stale": true` with its age").
//!
//! The snapshot is the record without the draft: the draft is the person's own
//! text and never leaves its own file (OD-4).

use crate::capture::{AgentIdentity, CaptureInput, RestartCapture, RestartCause};
use crate::capture::{redact_item, redact_text};
use crate::declaration::LiveUpgradeDeclaration;
use crate::record::{ActivityRecord, Draft, Observed, Ui};
use crate::tracker::{ActivityTracker, Observability};

/// The event a runner writes for each snapshot: its name, and the record as JSON.
pub const SNAPSHOT_EVENT: &str = "session.activity.record";
/// The event a restart writes with its capture (`specs/Live-Upgrades.md`).
pub const CAPTURE_EVENT: &str = "session.restart.capture";
/// The event a runner writes when an agent's report disagrees with the signals.
pub const DISCREPANCY_EVENT: &str = "session.activity.discrepancy";

/// The record as JSON, without the draft and redacted: the snapshot is a
/// durable event in the session's stream, so a command, a queued prompt or a
/// menu title that holds a secret never reaches it as typed (Live-Upgrades.md
/// § The restart capture, Redaction). A recovery redacts again, which changes
/// nothing already redacted.
pub fn snapshot_json(record: &ActivityRecord) -> String {
    serde_json::to_string(&redacted(record)).expect("an activity record serializes")
}

fn redacted(record: &ActivityRecord) -> ActivityRecord {
    let class = |field: &Observed| match field {
        Observed::Known(items) => Observed::Known(items.iter().map(redact_item).collect()),
        Observed::Unobservable => Observed::Unobservable,
    };
    ActivityRecord {
        turn: record.turn,
        tool_executions: class(&record.tool_executions),
        sub_agents: class(&record.sub_agents),
        watchers: class(&record.watchers),
        background: class(&record.background),
        schedules: class(&record.schedules),
        ui: match &record.ui {
            Ui::Menu(title) => Ui::Menu(redact_text(title)),
            Ui::Dialog(title) => Ui::Dialog(redact_text(title)),
            other => other.clone(),
        },
        queued_input: class(&record.queued_input),
        // The draft never leaves its own file.
        draft: Draft::Empty,
    }
}

/// The record a snapshot holds.
pub fn record_from_snapshot(json: &str) -> Result<ActivityRecord, serde_json::Error> {
    serde_json::from_str(json)
}

/// The capture of a restart after the process died, built from the last snapshot
/// the runner wrote. `snapshot` is `None` when the session never wrote one: the
/// capture then says every class is unobservable, rather than empty.
///
/// `software` and `version` identify the agent the session ran.
pub fn recovery_capture(
    snapshot: Option<(&str, u64)>,
    declaration: Option<&LiveUpgradeDeclaration>,
    captured_at: &str,
    runner_generation: u64,
    software: &str,
    version: &str,
) -> RestartCapture {
    let sources =
        declaration.map_or_else(Default::default, LiveUpgradeDeclaration::capture_sources);
    let (record, stale_age_ms) = match snapshot
        .and_then(|(json, age)| record_from_snapshot(json).ok().map(|record| (record, age)))
    {
        Some((record, age)) => (record, Some(age)),
        // Nothing was written, so nothing is known: every class is unobservable, not empty.
        None => (
            ActivityTracker::new(Observability::none()).record().clone(),
            None,
        ),
    };
    RestartCapture::capture(
        &record,
        &CaptureInput {
            cause: RestartCause::Recovery,
            captured_at: captured_at.to_string(),
            runner_generation,
            agent: AgentIdentity {
                software: software.to_string(),
                version: version.to_string(),
            },
            sources,
            agent_report: crate::capture::AgentReportCapture {
                available: false,
                detail: "the restart has no live agent report".into(),
            },
            discrepancies: 0,
            stale_age_ms,
        },
    )
}

/// How often an unchanged snapshot is repeated: each one is a durable event in
/// the session's stream, so the age a recovery reports for the last snapshot is
/// true only to within this (five minutes).
pub const SNAPSHOT_HEARTBEAT_MS: u64 = 5 * 60 * 1_000;

/// Decides when a runner writes its activity snapshot (`session.activity.record`):
/// when the record changed, and again every [`SNAPSHOT_HEARTBEAT_MS`] while it
/// has not.
#[derive(Clone, Debug, Default)]
pub struct SnapshotPublisher {
    /// The last snapshot written and when.
    last: Option<(String, u64)>,
}

impl SnapshotPublisher {
    pub fn new() -> Self {
        Self::default()
    }

    /// The snapshot to write for `tracker` at `now_ms`, if one is due.
    pub fn observe(&mut self, tracker: &ActivityTracker, now_ms: u64) -> Option<String> {
        let json = snapshot_json(tracker.record());
        if let Some((last, at)) = &self.last {
            if *last == json && now_ms.saturating_sub(*at) < SNAPSHOT_HEARTBEAT_MS {
                return None;
            }
        }
        self.last = Some((json.clone(), now_ms));
        Some(json)
    }
}
