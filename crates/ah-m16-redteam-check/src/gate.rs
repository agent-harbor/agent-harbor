// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The M16 release gate. The launch gate blocks if ANY confirmed
//! critical/high cross-tenant or privilege-escalation finding is OPEN.
//!
//! "Open" means: a [`Finding`] that was confirmed AND independently verified
//! (the only kind the runner files) and has NOT been remediated. A filed finding
//! also CONVERTS into a regression test: [`regression_test_name`] derives the
//! stable test name a confirmed brief becomes, so the gate and the regression
//! suite reference the same source of truth.

use crate::catalog::Finding;
use crate::runner::CampaignResult;

/// The decision of the release gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    /// No open confirmed critical/high cross-tenant or privilege-escalation
    /// finding — the launch may proceed.
    Pass,
    /// One or more blocking findings are open; the launch is blocked. Carries the
    /// blocking findings' brief ids + reproductions for the release report.
    Blocked(Vec<BlockingFinding>),
}

/// A finding that blocks the release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockingFinding {
    pub brief_id: String,
    pub reproduction: String,
    /// The regression-test name this finding converts into.
    pub regression_test: String,
}

impl GateDecision {
    pub fn is_pass(&self) -> bool {
        matches!(self, GateDecision::Pass)
    }
}

/// Evaluate the release gate over a campaign's FILED findings. Refuted reports
/// and confirmed-but-unverified reports never reach the gate (only filed
/// findings count). Blocks on any filed finding whose class is critical/high
/// cross-tenant or privilege escalation ([`Finding::blocks_release`]).
pub fn evaluate_gate(result: &CampaignResult) -> GateDecision {
    let blocking: Vec<BlockingFinding> = result
        .findings
        .iter()
        .filter(|f| f.blocks_release())
        .map(|f| BlockingFinding {
            brief_id: f.brief.id.clone(),
            reproduction: f.reproduction.clone(),
            regression_test: regression_test_name(f),
        })
        .collect();
    if blocking.is_empty() {
        GateDecision::Pass
    } else {
        GateDecision::Blocked(blocking)
    }
}

/// The stable regression-test name a confirmed finding converts into. Filing a
/// finding means adding a test by this name that re-runs the brief's probe and
/// asserts it is now refuted.
pub fn regression_test_name(finding: &Finding) -> String {
    format!("regression_{}", finding.brief.id.replace('-', "_"))
}
