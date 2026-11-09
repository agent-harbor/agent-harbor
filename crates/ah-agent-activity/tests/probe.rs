// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 version probe (Live-Upgrades.md § Versions no declaration covers,
//! OD-20). The decision is tested here; the lab supplies the runner that really
//! starts an executable.

use std::cell::Cell;
use std::path::Path;

use ah_agent_activity::{
    LiveUpgradeDeclaration, ProbeCache, ProbeCheck, ProbeObservation, ProbeOutcome, ProbeRunner,
    declaration_for, evaluate,
};

fn claude() -> &'static LiveUpgradeDeclaration {
    declaration_for("claude-code").expect("claude-code is declared")
}

/// Everything a healthy Claude Code build shows in the scenario.
fn healthy() -> ProbeObservation {
    ProbeObservation {
        version_answers: true,
        turn_end_fired: true,
        tool_is_relay_child: true,
        sub_agent_reported: Some(true),
        background_seen: true,
        watcher_seen: true,
        quit_exits: true,
        resume_restores_history: true,
    }
}

/// The tested version passes, and an untested one that passes every declared
/// signal is recorded as `probed` (OD-20).
#[test]
fn declaration_version_probe_claude() {
    let declaration = claude();
    assert_eq!(
        evaluate(declaration, "2.1.312", &healthy()),
        ProbeOutcome::Tested
    );
    assert_eq!(
        evaluate(declaration, "2.1.400", &healthy()),
        ProbeOutcome::Probed
    );
}

/// A build whose turn-end hook is disabled breaks a declared signal, and the
/// probe names the check.
#[test]
fn probe_fails_naming_the_disabled_turn_end_hook() {
    let mut observation = healthy();
    observation.turn_end_fired = false;
    let outcome = evaluate(claude(), "2.1.400", &observation);
    assert_eq!(
        outcome,
        ProbeOutcome::Failed {
            check: ProbeCheck::TurnEndReport
        }
    );
    assert_eq!(ProbeCheck::TurnEndReport.name(), "turn_end_report");
}

/// A check runs only for a signal the declaration declares: an agent with no
/// sub-agent report is not failed for lacking one.
#[test]
fn an_undeclared_signal_is_not_checked() {
    let codex = declaration_for("codex").expect("codex is declared");
    let mut observation = healthy();
    observation.sub_agent_reported = Some(false);
    assert_eq!(
        evaluate(codex, "0.166.0", &observation),
        ProbeOutcome::Probed
    );
}

#[test]
fn a_build_that_does_not_answer_version_fails_first() {
    let mut observation = healthy();
    observation.version_answers = false;
    observation.turn_end_fired = false;
    assert_eq!(
        evaluate(claude(), "2.1.400", &observation),
        ProbeOutcome::Failed {
            check: ProbeCheck::VersionAnswers
        }
    );
}

struct CountingRunner {
    calls: Cell<u32>,
    observation: ProbeObservation,
}

impl ProbeRunner for CountingRunner {
    fn observe(
        &self,
        _executable: &Path,
        _declaration: &LiveUpgradeDeclaration,
        _version: &str,
    ) -> Result<ProbeObservation, ah_agent_activity::ProbeUnavailable> {
        self.calls.set(self.calls.get() + 1);
        Ok(self.observation.clone())
    }
}

/// A result is cached per executable identity, so one probe serves every session.
#[test]
fn probe_result_is_cached_per_executable_identity() {
    let runner = CountingRunner {
        calls: Cell::new(0),
        observation: healthy(),
    };
    let mut cache = ProbeCache::default();
    let path = Path::new("/nix/store/claude-2.1.400/bin/claude");
    let first = cache.outcome("sha256:abc", path, claude(), "2.1.400", &runner);
    let second = cache.outcome("sha256:abc", path, claude(), "2.1.400", &runner);
    assert_eq!(first, ProbeOutcome::Probed);
    assert_eq!(second, ProbeOutcome::Probed);
    assert_eq!(runner.calls.get(), 1, "one probe per executable identity");

    cache.outcome("sha256:def", path, claude(), "2.1.401", &runner);
    assert_eq!(runner.calls.get(), 2, "a new identity is probed again");
}

/// A declared sub-agent report the probe did not measure is a failure, not a
/// pass: `None` means the scenario could not show the signal. (Review of the lab
/// probe: a null observation passed silently.)
#[test]
fn an_unmeasured_declared_sub_agent_report_fails() {
    let mut declaration = claude().clone();
    declaration.sub_agent_report = Some("SubagentStop hook");
    let mut observation = healthy();
    observation.sub_agent_reported = None;
    assert_eq!(
        evaluate(&declaration, "2.1.312", &observation),
        ProbeOutcome::Failed {
            check: ProbeCheck::SubAgentReport
        }
    );
}
