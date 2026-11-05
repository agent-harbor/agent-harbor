// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 version probe, the lab's output (`probe-claude.sh` in the lab): the
//! observation the lab writes for claude-code 2.1.312 parses into a
//! `ProbeObservation` and evaluates to `Tested` for that declared version.

use ah_agent_activity::{ProbeObservation, ProbeOutcome, declaration_for, evaluate};

/// The observation the lab wrote through `ah claude` on 2026-11-04, with the
/// sub-agent check measured on 2026-11-05 by `probe-subagent.sh` (a SubagentStop
/// after the Agent call's PreToolUse, on 2.1.312). Every check measured, none assumed.
const LAB_OBSERVATION: &str = r#"{"version_answers": true, "turn_end_fired": true, "tool_is_relay_child": true, "sub_agent_reported": true, "background_seen": true, "watcher_seen": true, "quit_exits": true, "resume_restores_history": true}"#;

#[test]
fn lab_observation_evaluates_tested_for_claude_2_1_312() {
    let observation: ProbeObservation =
        serde_json::from_str(LAB_OBSERVATION).expect("the lab's output is a ProbeObservation");
    let claude = declaration_for("claude-code").expect("claude-code is declared");
    assert_eq!(
        evaluate(claude, "2.1.312", &observation),
        ProbeOutcome::Tested
    );
}
