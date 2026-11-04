// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 per-agent declarations (Live-Upgrades.md § Per-agent declarations):
//! every agent the spec names has one, and what no test has measured stays
//! unmeasured rather than false.

use ah_agent_activity::{DECLARATIONS, Measured, declaration_for};

#[test]
fn every_agent_the_spec_names_has_one_declaration() {
    for agent in ["claude-code", "codex", "grok", "opencode", "agy", "amp"] {
        let found = DECLARATIONS.iter().filter(|d| d.agent == agent).count();
        assert_eq!(found, 1, "{agent} has exactly one declaration");
    }
}

/// The measured agents do not start a turn by themselves after a checkpoint or
/// a mid-turn stop, as the lab measured them (results-*.md).
#[test]
fn measured_agents_do_not_start_a_turn_by_themselves() {
    for declaration in DECLARATIONS {
        if let Measured::Measured(behavior) = declaration.resume_behavior {
            assert!(
                !behavior.turn_after_checkpoint && !behavior.turn_after_midturn,
                "{} was measured to start a turn by itself",
                declaration.agent
            );
        }
    }
}

/// AntiGravity and Amp are not measured yet: their behaviour is `Unmeasured`,
/// never a `false` that a reader could take for a fact.
#[test]
fn unmeasured_agents_are_not_recorded_as_false() {
    for agent in ["agy", "amp"] {
        let declaration = declaration_for(agent).expect("declared");
        assert_eq!(declaration.resume_behavior, Measured::Unmeasured, "{agent}");
        assert!(
            declaration.tested_versions.is_empty(),
            "{agent} has no tested version"
        );
    }
}
