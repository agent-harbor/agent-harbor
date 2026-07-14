// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Viewer-UI-Extensions M7 — dual-UI golden snapshot parity.
//!
//! A single scenario-driven session renders BOTH UIs from the same shared
//! [`SwitchableSession`](ah_tui::switchable::SwitchableSession) state at each
//! labeled snapshot moment, capturing two goldens per moment:
//!
//!   `__goldens__/<scenario>/<step>.native.golden`   — native vt100 SessionViewer
//!   `__goldens__/<scenario>/<step>.activity.golden`  — Agent Activity timeline
//!
//! One event stream drives both views: every `SessionEvent` folds into the
//! Agent Activity model, and its terminal-transcript bytes are appended to the
//! native `TerminalState` (the RecData + RecAgentEvent pair a real recorder
//! produces). Because neither model is advanced between a moment's two renders,
//! the paired goldens are guaranteed to reflect the identical event/terminal
//! prefix — enabling review of whether the richer Activity UI omits information
//! shown natively.

use crate::scenario_runner::{
    DualScenarioRunner, command_chunk_event, command_end_event, command_start_event, thought_event,
    user_input_event,
};
use ah_tui::golden::DualView;

const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;

/// A scenario snapshot step produces BOTH a native-view golden and an
/// activity-view golden from the same session moment.
///
/// Proves the dual capture is REAL — two distinct renders of the same shared
/// state, not one golden copied to the other: both files are written, they
/// differ, and each carries the content characteristic of its own UI (raw
/// terminal transcript vs. structured activity cards) while the shared moment's
/// command output appears in both.
#[test]
fn test_dual_ui_golden_capture_emits_both_snapshots() {
    let mut runner = DualScenarioRunner::new("dual_ui_capture", WIDTH, HEIGHT);

    // One shared event stream feeds both views.
    runner.feed_event(&user_input_event("you", "Run the test suite"));
    runner.feed_event(&command_start_event(
        "cmd-001",
        "cargo",
        &["test", "--workspace"],
        1234,
    ));
    runner.feed_event(&command_chunk_event(
        "cmd-001",
        b"test result: ok. 42 passed; 0 failed\n",
        false,
    ));
    runner.feed_event(&command_end_event("cmd-001", Some(0), None));

    // Capture BOTH views from the same moment.
    let snap = runner.snapshot("after_command");

    // Both golden files were materialized on disk, side by side.
    let native_path = runner.golden_path("after_command", DualView::Native);
    let activity_path = runner.golden_path("after_command", DualView::Activity);
    assert!(
        native_path.exists(),
        "native golden must be written at {}",
        native_path.display()
    );
    assert!(
        activity_path.exists(),
        "activity golden must be written at {}",
        activity_path.display()
    );

    // The two captures are genuinely different renders (not a stub that writes
    // one and copies it to the other).
    assert_ne!(
        snap.native, snap.activity,
        "native and activity goldens must be distinct real renders"
    );

    // Native shows the raw terminal transcript (command prompt + output + exit).
    assert!(
        snap.native.contains("test result: ok. 42 passed"),
        "native view shows raw command output\n{}",
        snap.native
    );
    assert!(
        snap.native.contains("$ cargo"),
        "native view shows the raw command prompt line\n{}",
        snap.native
    );

    // Activity shows the structured cards for the SAME moment.
    assert!(
        snap.activity.contains("YOU WROTE"),
        "activity view shows the structured user-input card\n{}",
        snap.activity
    );
    assert!(
        snap.activity.contains("RAN"),
        "activity view shows the structured command card\n{}",
        snap.activity
    );
    // The shared moment's command output is present in BOTH captures — same
    // moment, two UIs.
    assert!(
        snap.activity.contains("test result: ok. 42 passed"),
        "activity view shows the same command output as native\n{}",
        snap.activity
    );
}

/// A scenario-driven session records paired native/activity goldens at each
/// labeled moment, across an agent matrix, for parity review.
///
/// The matrix runs the same scenario shape for multiple agents (each producing
/// its own side-by-side golden set). Each moment embeds a unique marker in the
/// fed event; the moment's two captures BOTH contain that marker AND lack the
/// next moment's marker — proving both goldens are of the identical moment's
/// prefix (not the whole run and not each other's moment).
#[test]
fn e2e_dual_ui_parity_scenario_captures_match_moment() {
    // Cross-agent matrix: the same dual-capture scenario driven for two distinct
    // agents, each with its own golden set laid out side by side.
    let agents = ["claude", "codex"];

    // Collected first-moment native captures, to prove the matrix is genuinely
    // cross-agent (per-agent content differs).
    let mut first_moment_native: Vec<(String, String)> = Vec::new();

    for agent in agents {
        let scenario = format!("dual_ui_parity_{agent}");
        let mut runner = DualScenarioRunner::new(&scenario, WIDTH, HEIGHT);

        // ── Moment 1: the user prompt (MARKER_START) ──
        runner.feed_event(&user_input_event(
            "you",
            &format!("[{agent}] MARKER_START please build the project"),
        ));
        let m1 = runner.snapshot("moment1_start");
        assert_paired_files_exist(&runner, "moment1_start");
        assert_both_contain(&m1, "MARKER_START", "moment1");
        assert_neither_contains(&m1, "MARKER_MID", "moment1");
        assert_neither_contains(&m1, "MARKER_END", "moment1");
        first_moment_native.push((agent.to_string(), m1.native.clone()));

        // ── Moment 2: a command runs and emits output (MARKER_MID) ──
        runner.feed_event(&command_start_event("c1", "cargo", &["build"], 4321));
        runner.feed_event(&command_chunk_event(
            "c1",
            b"MARKER_MID compiling crates\n",
            false,
        ));
        let m2 = runner.snapshot("moment2_mid");
        assert_paired_files_exist(&runner, "moment2_mid");
        assert_both_contain(&m2, "MARKER_MID", "moment2");
        // Monotone progression of the same session: the earlier marker is still
        // present in both views at this later moment.
        assert_both_contain(&m2, "MARKER_START", "moment2");
        assert_neither_contains(&m2, "MARKER_END", "moment2");

        // ── Moment 3: command completes and the agent reflects (MARKER_END) ──
        runner.feed_event(&command_end_event("c1", Some(0), None));
        runner.feed_event(&thought_event(&format!(
            "[{agent}] MARKER_END build finished successfully"
        )));
        let m3 = runner.snapshot("moment3_end");
        assert_paired_files_exist(&runner, "moment3_end");
        assert_both_contain(&m3, "MARKER_END", "moment3");
        assert_both_contain(&m3, "MARKER_MID", "moment3");

        // Sanity: the two views are always distinct real renders at every moment.
        for (label, snap) in [("moment1", &m1), ("moment2", &m2), ("moment3", &m3)] {
            assert_ne!(
                snap.native, snap.activity,
                "{agent}/{label}: native and activity captures must be distinct renders"
            );
        }
    }

    // The matrix is genuinely cross-agent: each agent's first-moment native
    // capture embeds its own identity and so differs from the other agent's.
    assert_eq!(first_moment_native.len(), 2);
    assert_ne!(
        first_moment_native[0].1, first_moment_native[1].1,
        "cross-agent captures must differ ({} vs {})",
        first_moment_native[0].0, first_moment_native[1].0
    );
}

// --- helpers ---

fn assert_paired_files_exist(runner: &DualScenarioRunner, step: &str) {
    let native = runner.golden_path(step, DualView::Native);
    let activity = runner.golden_path(step, DualView::Activity);
    assert!(
        native.exists(),
        "native golden missing for {step}: {}",
        native.display()
    );
    assert!(
        activity.exists(),
        "activity golden missing for {step}: {}",
        activity.display()
    );
}

fn assert_both_contain(snap: &crate::scenario_runner::DualSnapshot, needle: &str, label: &str) {
    assert!(
        snap.native.contains(needle),
        "{label}: native capture must contain '{needle}'\n{}",
        snap.native
    );
    assert!(
        snap.activity.contains(needle),
        "{label}: activity capture must contain '{needle}'\n{}",
        snap.activity
    );
}

fn assert_neither_contains(snap: &crate::scenario_runner::DualSnapshot, needle: &str, label: &str) {
    assert!(
        !snap.native.contains(needle),
        "{label}: native capture must NOT yet contain '{needle}' (same-moment proof)\n{}",
        snap.native
    );
    assert!(
        !snap.activity.contains(needle),
        "{label}: activity capture must NOT yet contain '{needle}' (same-moment proof)\n{}",
        snap.activity
    );
}
