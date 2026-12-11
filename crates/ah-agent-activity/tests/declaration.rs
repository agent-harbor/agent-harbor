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

/// `quit` is how the runner asks an agent to exit at a checkpoint (LU-M6): for
/// Claude Code the line `/exit`, typed at the idle prompt and submitted with
/// Enter in one write. An agent whose quit no test has measured declares none,
/// so an upgrade of it is refused rather than guessed.
#[test]
fn claude_quits_with_exit_typed_and_submitted_in_one_write() {
    let declaration = declaration_for("claude-code").expect("declared");
    let quit = declaration.quit.expect("claude declares its quit");
    assert_eq!(quit.line, "/exit");
    assert_eq!(quit.keystrokes(), b"/exit\r".to_vec());
    assert!(
        !quit.clear_input.is_empty(),
        "the quit is typed on an emptied input line"
    );
}

#[test]
fn an_agent_with_no_measured_quit_declares_none() {
    for agent in ["codex", "grok", "opencode", "agy", "amp", "cursor-cli"] {
        assert!(
            declaration_for(agent).expect("declared").quit.is_none(),
            "{agent}: a quit nobody measured must not be declared"
        );
    }
}

/// A declared quit is a plain line: no control byte of its own, so the only
/// key in the write is the submitting Enter.
#[test]
fn a_declared_quit_line_holds_no_control_byte() {
    for declaration in DECLARATIONS {
        if let Some(quit) = declaration.quit {
            assert!(!quit.line.is_empty());
            assert!(
                quit.line.bytes().all(|byte| byte >= 0x20 && byte != 0x7f),
                "{}: {:?}",
                declaration.agent,
                quit.line
            );
        }
    }
}

/// Cursor CLI's declaration holds only what the SAC-M8 harness measured, its
/// composer's screen: its resume behaviour is `Unmeasured` and no version is
/// verified for a live upgrade. Its launcher's name (`cursor-cli`), its
/// binary's (`cursor-agent`) and `cursor` find it; the Cursor editor
/// (`cursor-gui`) is another agent.
#[test]
fn cursor_cli_declares_only_its_measured_composer() {
    let declaration = declaration_for("cursor-cli").expect("declared");
    assert_eq!(declaration.resume_behavior, Measured::Unmeasured);
    assert!(declaration.tested_versions.is_empty());
    assert_eq!(declaration.idle_prompt, "→ ");
    for software in ["cursor-cli", "cursor-agent", "cursor", "Cursor-CLI"] {
        assert_eq!(
            ah_agent_activity::declaration_for_software(software).map(|d| d.agent),
            Some("cursor-cli"),
            "{software}"
        );
    }
    assert!(ah_agent_activity::declaration_for_software("cursor-gui").is_none());
}

/// A launch names its agent by the software name the launcher passes
/// (`--agent-software`), which is not always the declaration's name: every
/// name the launcher or the agent's binary uses finds its agent's declaration,
/// whatever its case and surrounding blanks, and a name the spec does not
/// name finds none.
#[test]
fn every_software_name_a_launch_uses_finds_its_agents_declaration() {
    for (software, agent) in [
        ("claude", "claude-code"),
        ("claude-code", "claude-code"),
        ("claude code", "claude-code"),
        ("codex", "codex"),
        ("grok", "grok"),
        ("cursor-cli", "cursor-cli"),
        ("cursor-agent", "cursor-cli"),
        ("cursor", "cursor-cli"),
        ("opencode", "opencode"),
        ("open-code", "opencode"),
        ("agy", "agy"),
        ("antigravity", "agy"),
        ("anti-gravity", "agy"),
        ("amp", "amp"),
        (" OpenCode\n", "opencode"),
        ("GROK", "grok"),
        ("Amp", "amp"),
    ] {
        assert_eq!(
            ah_agent_activity::declaration_for_software(software).map(|d| d.agent),
            Some(agent),
            "{software:?}"
        );
    }
    for unknown in ["", "gemini", "open code", "ampere", "claude-desktop"] {
        assert!(
            ah_agent_activity::declaration_for_software(unknown).is_none(),
            "{unknown:?}"
        );
    }
}
