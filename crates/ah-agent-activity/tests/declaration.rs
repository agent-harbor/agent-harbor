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
/// a mid-turn stop, as the lab measured them
/// (`specs/evidence/live-upgrades-lu-m5/resume-behavior.md`).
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

/// Amp is not measured yet: its behaviour is `Unmeasured`, never a `false`
/// that a reader could take for a fact. Its resume (`amp threads continue`)
/// reads the thread back from the server, which the scenario mock does not
/// keep.
#[test]
fn unmeasured_agents_are_not_recorded_as_false() {
    let declaration = declaration_for("amp").expect("declared");
    assert_eq!(declaration.resume_behavior, Measured::Unmeasured);
    assert!(
        declaration.tested_versions.is_empty(),
        "amp has no tested version"
    );
}

/// AntiGravity 1.3.5 was measured on 2026-11-08
/// (`specs/evidence/live-upgrades-lu-m5/resume-behavior.md`): after a
/// checkpoint stop and after a SIGKILL during a `run_command`, the resumed
/// agent starts no turn by itself, and the killed command does not survive.
#[test]
fn agy_1_3_5_resume_behavior_is_measured() {
    let declaration = declaration_for("agy").expect("declared");
    assert!(
        declaration.is_tested("1.3.5"),
        "agy 1.3.5 is a tested version"
    );
    match declaration.resume_behavior {
        Measured::Measured(behavior) => {
            assert!(!behavior.turn_after_checkpoint);
            assert!(!behavior.turn_after_midturn);
            assert!(!behavior.rearms_background);
        }
        Measured::Unmeasured => panic!("agy 1.3.5 was measured"),
    }
}
