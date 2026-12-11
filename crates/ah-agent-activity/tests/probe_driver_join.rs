// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 version probe: how the lab driver joins the screen checks, the relay
//! check and the sub-agent check (NI-M5) into the probe's observation (Live-Upgrades.md § Versions no declaration
//! covers, "Unavailable per check"). The join is a pure function of what the
//! checks showed, so it is tested on `ScreenObservation` values; the real agents
//! run through it in `probe_lab_agents.rs`. The last test runs the driver's
//! sub-agent check as far as it gets without a turn to judge, which starts no
//! agent.

#![cfg(unix)]

use std::path::Path;

use ah_agent_activity::{
    LabScreenDriver, ProbeCheck, ProbeOutcome, ProbeUnavailable, ScreenObservation,
    declaration_for, evaluate, join_checks,
};

/// A scenario run in which every screen check passed and the hook fired.
fn clean() -> ScreenObservation {
    ScreenObservation {
        turn_ends_at_idle: true,
        quit_exits: true,
        resume_shows_reply: true,
        resume_history_sent: Some(true),
        turn_end_fired: Some(true),
    }
}

/// The lab's reason for an agent it drives no sub-agent for.
fn no_sub_agent() -> Result<bool, String> {
    Err("the lab drives no sub-agent for this agent".into())
}

fn outcome(agent: &str, screen: &ScreenObservation, relay: Result<bool, String>) -> ProbeOutcome {
    outcome_with(agent, screen, relay, no_sub_agent())
}

fn outcome_with(
    agent: &str,
    screen: &ScreenObservation,
    relay: Result<bool, String>,
    sub_agent: Result<bool, String>,
) -> ProbeOutcome {
    let declaration = declaration_for(agent).unwrap();
    let version = declaration.tested_versions[0];
    let shown = join_checks(declaration, screen, relay, sub_agent);
    // The runner adds the `--version` reading, which passed.
    let observation = ah_agent_activity::ProbeObservation {
        version_answers: true,
        turn_end_fired: shown.turn_end_fired,
        tool_is_relay_child: shown.tool_is_relay_child,
        sub_agent_reported: shown.sub_agent_reported,
        background_seen: shown.background_seen,
        watcher_seen: shown.watcher_seen,
        quit_exits: shown.quit_exits,
        resume_restores_history: shown.resume_restores_history,
        unavailable: shown.unavailable,
    };
    evaluate(declaration, version, &observation)
}

fn unavailable_checks(
    agent: &str,
    screen: &ScreenObservation,
    sub_agent: Result<bool, String>,
) -> Vec<ProbeCheck> {
    join_checks(declaration_for(agent).unwrap(), screen, Ok(true), sub_agent)
        .unavailable
        .iter()
        .map(|ProbeUnavailable { check, .. }| *check)
        .collect()
}

/// codex declares nothing the scenario does not exercise: the five checks pass
/// and the tested version stays tested.
#[test]
fn a_clean_run_of_codex_passes() {
    assert_eq!(outcome("codex", &clean(), Ok(true)), ProbeOutcome::Tested);
}

/// agy loads its hooks and runs none against the mock: no turn-end reading,
/// which is unavailable for that check, not `false`, and not a pass.
#[test]
fn agy_without_a_turn_end_reading_is_unavailable_for_that_check() {
    let mut screen = clean();
    screen.turn_end_fired = None;
    assert_eq!(
        outcome("agy", &screen, Ok(true)),
        ProbeOutcome::Unavailable {
            check: ProbeCheck::TurnEndReport
        }
    );
}

/// What nothing here exercises is unavailable for Claude Code: its
/// background command and its watcher class, and its sub-agent report when
/// the sub-agent check gave no reading.
#[test]
fn claude_code_declared_checks_nothing_exercises_are_unavailable() {
    assert_eq!(
        unavailable_checks("claude-code", &clean(), Ok(true)),
        [ProbeCheck::BackgroundCommand, ProbeCheck::WatcherClass]
    );
    assert_eq!(
        unavailable_checks("claude-code", &clean(), Err("no mock".into())),
        [
            ProbeCheck::SubAgentReport,
            ProbeCheck::BackgroundCommand,
            ProbeCheck::WatcherClass
        ]
    );
    assert_eq!(
        outcome_with("claude-code", &clean(), Ok(true), Ok(true)),
        ProbeOutcome::Unavailable {
            check: ProbeCheck::BackgroundCommand
        }
    );
}

/// NI-M5: Claude Code's sub-agent report is the task ledger, which the
/// sub-agent check reads. A sub-agent the ledger did not report is a failure
/// of the build, named before the checks the lab cannot make; no reading is
/// unavailable for that check, with the lab's reason.
#[test]
fn claude_code_sub_agent_reading_fails_or_is_unavailable() {
    assert_eq!(
        outcome_with("claude-code", &clean(), Ok(true), Ok(false)),
        ProbeOutcome::Failed {
            check: ProbeCheck::SubAgentReport
        }
    );
    let join = join_checks(
        declaration_for("claude-code").unwrap(),
        &clean(),
        Ok(true),
        Err("no mock".into()),
    );
    assert_eq!(join.sub_agent_reported, None);
    assert!(join.unavailable.contains(&ProbeUnavailable {
        check: ProbeCheck::SubAgentReport,
        reason: "no mock".into()
    }));
}

/// Undeclared signals are not marked: codex has no sub-agent report, and agy
/// reports no tool executions, so the relay check is no business of agy's.
#[test]
fn only_declared_checks_are_marked_unavailable() {
    assert!(unavailable_checks("codex", &clean(), no_sub_agent()).is_empty());
    let join = join_checks(
        declaration_for("agy").unwrap(),
        &clean(),
        Err("no relay".into()),
        no_sub_agent(),
    );
    assert!(join.unavailable.is_empty(), "{:?}", join.unavailable);
}

/// A relay check the lab could not make is unavailable for that check, with the
/// reason it gave.
#[test]
fn an_unmade_relay_check_is_unavailable_with_its_reason() {
    let join = join_checks(
        declaration_for("codex").unwrap(),
        &clean(),
        Err("no supervisor".into()),
        no_sub_agent(),
    );
    assert_eq!(
        join.unavailable,
        [ProbeUnavailable {
            check: ProbeCheck::ToolRelayChild,
            reason: "no supervisor".into()
        }]
    );
    assert_eq!(
        outcome("codex", &clean(), Err("no supervisor".into())),
        ProbeOutcome::Unavailable {
            check: ProbeCheck::ToolRelayChild
        }
    );
}

/// A tool that was not a relay child is a failure of the build, not of the lab.
#[test]
fn a_tool_that_is_not_a_relay_child_fails() {
    assert_eq!(
        outcome("codex", &clean(), Ok(false)),
        ProbeOutcome::Failed {
            check: ProbeCheck::ToolRelayChild
        }
    );
}

/// A turn-end reading counts only when the turn reached the idle prompt: a hook
/// that fired on a turn the screen never saw end is no reading.
#[test]
fn a_turn_end_reading_counts_only_at_the_idle_prompt() {
    let mut screen = clean();
    screen.turn_ends_at_idle = false;
    screen.quit_exits = false;
    screen.resume_shows_reply = false;
    screen.resume_history_sent = None;
    assert_eq!(
        outcome("codex", &screen, Ok(true)),
        ProbeOutcome::Failed {
            check: ProbeCheck::TurnEndReport
        }
    );
}

#[test]
fn a_hook_that_did_not_fire_fails() {
    let mut screen = clean();
    screen.turn_end_fired = Some(false);
    assert_eq!(
        outcome("codex", &screen, Ok(true)),
        ProbeOutcome::Failed {
            check: ProbeCheck::TurnEndReport
        }
    );
}

/// An agy that never reaches the idle prompt is not "unavailable" about its
/// hook: the quit it could not make is a failure and is named.
#[test]
fn agy_that_never_reaches_idle_fails_instead_of_hiding_behind_its_hook() {
    let screen = ScreenObservation {
        turn_ends_at_idle: false,
        quit_exits: false,
        resume_shows_reply: false,
        resume_history_sent: None,
        turn_end_fired: None,
    };
    assert_eq!(
        outcome("agy", &screen, Ok(true)),
        ProbeOutcome::Failed {
            check: ProbeCheck::QuitExits
        }
    );
}

/// The mock check: no request log is a lab that could not make it
/// (unavailable), while a resume that did not show the reply is a failure.
#[test]
fn the_history_check_unmade_is_unavailable_and_a_bad_resume_fails() {
    let mut screen = clean();
    screen.resume_history_sent = None;
    assert_eq!(
        outcome("codex", &screen, Ok(true)),
        ProbeOutcome::Unavailable {
            check: ProbeCheck::ResumeRestoresHistory
        }
    );
    screen.resume_shows_reply = false;
    assert_eq!(
        outcome("codex", &screen, Ok(true)),
        ProbeOutcome::Failed {
            check: ProbeCheck::ResumeRestoresHistory
        }
    );
    let mut sent_apart = clean();
    sent_apart.resume_history_sent = Some(false);
    assert_eq!(
        outcome("codex", &sent_apart, Ok(true)),
        ProbeOutcome::Failed {
            check: ProbeCheck::ResumeRestoresHistory
        }
    );
}

/// The sub-agent check (`LabScreenDriver::sub_agent_check`) gives a verdict
/// only on a turn that ran through. Without one it gives the reason there is
/// none, which the join makes an unavailable check; a verdict of `false`
/// would fail the build instead (above). For an agent the lab drives no
/// sub-agent for, the reason is the one these tests join (`no_sub_agent`).
/// For Claude Code on a host whose scenario mock cannot start, it is a reason
/// too. Neither case starts an agent.
#[test]
fn the_sub_agent_check_gives_a_reason_and_no_verdict_without_a_turn() {
    let driver = LabScreenDriver::new("/nonexistent/llm-api-proxy");
    let executable = Path::new("/nonexistent/agent");
    for agent in ["codex", "grok", "opencode", "agy"] {
        let declaration = declaration_for(agent).unwrap();
        assert_eq!(
            driver.sub_agent_check(executable, declaration, "1.0.0"),
            no_sub_agent(),
            "{agent}"
        );
    }
    let claude = declaration_for("claude-code").unwrap();
    let result = driver.sub_agent_check(executable, claude, "1.0.0");
    assert!(
        result.is_err(),
        "a mock that cannot start gives no verdict: {result:?}"
    );
}
