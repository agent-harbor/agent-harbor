// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Activity discrepancies (Live-Upgrades.md § The agent's own report, and
//! discrepancies). When the generic signals and the agent's own report
//! disagree, the runner records `session.activity.discrepancy` and uses the
//! more conservative value: a running item in either source is running.

use serde::Serialize;

use crate::capture::redact_text;

/// The event written for a disagreement. Its `kind` is the event's wire name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ActivityDiscrepancy {
    pub kind: &'static str,
    /// The activity class the sources disagree on (`background`, ...).
    pub field: String,
    /// What the generic signals say: `running` or `ended`.
    pub generic: &'static str,
    /// What the agent's report says: `running` or `ended`.
    pub agent_report: &'static str,
    /// The evidence, for the person reading the event.
    pub detail: String,
}

/// Resolves a running-or-ended question between the generic signals and the
/// agent's report. Returns the conservative answer (`running` when either
/// source says so), and the discrepancy to log when the two disagree.
pub fn reconcile_running(
    field: &str,
    generic_running: bool,
    agent_running: bool,
    detail: &str,
) -> (bool, Option<ActivityDiscrepancy>) {
    let running = generic_running || agent_running;
    if generic_running == agent_running {
        return (running, None);
    }
    let discrepancy = ActivityDiscrepancy {
        kind: "session.activity.discrepancy",
        field: field.to_string(),
        generic: label(generic_running),
        agent_report: label(agent_running),
        // The detail names commands and paths, so it passes the same shielding
        // as the capture before it is logged.
        detail: redact_text(detail),
    };
    (running, Some(discrepancy))
}

fn label(running: bool) -> &'static str {
    if running { "running" } else { "ended" }
}
