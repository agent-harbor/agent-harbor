// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Activity-view information preservation against real recorded native TUIs
//! (milestone AF-M1 of `milestones/Activity-View-Fidelity.milestones.org`,
//! AFID-AREQ1/4/5 in `specs/Activity-View-Fidelity.md`).
//!
//! The recordings are the committed Claude Code and Codex `.ahr` captures. At
//! the same three moments `dual_ui_parity` uses, each test renders the native
//! screen and the activity view from one replayed prefix and asserts the
//! checklist in `fixtures/activity_fidelity/<agent>.momentN.checklist.yaml`.
//! Nothing here is mocked: the native side is the agent's real recorded
//! terminal output, the activity side is the production view hydrated from the
//! same recording. No golden is read or written, so a golden cannot be the
//! oracle.
//!
//! Items marked `known_gap` document defects that exist today and are expected
//! to fail until the named milestone lands; see [`super::preservation`].

use super::preservation::{Verdict, assert_preserved, evaluate, load};
use crate::scenario_runner::{DualScenarioRunner, DualSnapshot, dual_ui_fixture_dir};
use std::path::PathBuf;

const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;

fn checklist_path(agent: &str, moment: u8) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/activity_fidelity")
        .join(format!("{agent}.moment{moment}.checklist.yaml"))
}

fn display_name(agent: &str) -> Option<String> {
    Some(if agent == "claude" { "Claude" } else { "Codex" }.to_string())
}

/// Replays `agent`'s recording to the three moments `dual_ui_parity` captures
/// (one third, two thirds, end) and returns the paired renders.
fn moments(agent: &str) -> [DualSnapshot; 3] {
    let path = dual_ui_fixture_dir().join(format!("{agent}.ahr"));
    let mut runner = DualScenarioRunner::from_fixture(
        format!("activity_fidelity_{agent}"),
        &path,
        WIDTH,
        HEIGHT,
        display_name(agent),
    );
    let total = runner.total_events();
    [
        runner.peek((total / 3).max(1)),
        runner.peek((2 * total / 3).max(2)),
        runner.peek_final(),
    ]
}

fn check(agent: &str, moment: u8) {
    let snaps = moments(agent);
    let checklist = load(&checklist_path(agent, moment));
    let snap = &snaps[usize::from(moment) - 1];
    // Surface the acknowledged gaps in test output so they stay visible.
    let report = evaluate(&checklist, snap);
    let gaps: Vec<_> = report
        .rows
        .iter()
        .filter(|(_, v)| matches!(v, Verdict::KnownGap(_)))
        .map(|(id, v)| format!("{id} -> {v:?}"))
        .collect();
    if !gaps.is_empty() {
        tracing::info!(
            "{agent}/moment{moment}: {} known gap(s): {}",
            gaps.len(),
            gaps.join(", ")
        );
    }
    assert_preserved(&format!("{agent}/moment{moment}"), &checklist, snap);
}

#[test]
fn claude_moment1_preserves() {
    check("claude", 1);
}

#[test]
fn claude_moment2_preserves() {
    check("claude", 2);
}

#[test]
fn claude_moment3_preserves() {
    check("claude", 3);
}

#[test]
fn codex_moment1_preserves() {
    check("codex", 1);
}

#[test]
fn codex_moment2_preserves() {
    check("codex", 2);
}

#[test]
fn codex_moment3_preserves() {
    check("codex", 3);
}
