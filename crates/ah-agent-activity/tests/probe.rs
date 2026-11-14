// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 version probe (Live-Upgrades.md § Versions no declaration covers,
//! OD-20). The decision is tested here; the lab supplies the runner that really
//! starts an executable.

use std::cell::Cell;
use std::path::Path;

use ah_agent_activity::{
    LiveUpgradeDeclaration, ProbeCache, ProbeCheck, ProbeObservation, ProbeOutcome, ProbeRunner,
    ProbeUnavailable, declaration_for, evaluate,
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
        unavailable: Vec::new(),
    }
}

/// `observation` with `check` marked as one the driver could not exercise.
fn unavailable(mut observation: ProbeObservation, check: ProbeCheck) -> ProbeObservation {
    observation.unavailable.push(ProbeUnavailable {
        check,
        reason: "the lab cannot exercise it".into(),
    });
    observation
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

/// A check the driver could not exercise is unavailable for that check: not
/// `false` (the build did not fail it) and not skipped (a declared signal that
/// nothing observed must not pass). The reading the observation holds for it is
/// not looked at (Live-Upgrades.md § Versions no declaration covers,
/// "Unavailable per check").
#[test]
fn an_unavailable_check_is_neither_failed_nor_passed() {
    for reading in [true, false] {
        let mut observation = unavailable(healthy(), ProbeCheck::TurnEndReport);
        observation.turn_end_fired = reading;
        assert_eq!(
            evaluate(claude(), "2.1.400", &observation),
            ProbeOutcome::Unavailable {
                check: ProbeCheck::TurnEndReport
            },
            "reading {reading}"
        );
    }
    // The tested version too: the declaration's own list does not excuse a
    // check nothing exercised.
    assert_eq!(
        evaluate(
            claude(),
            "2.1.312",
            &unavailable(healthy(), ProbeCheck::WatcherClass)
        ),
        ProbeOutcome::Unavailable {
            check: ProbeCheck::WatcherClass
        }
    );
}

/// The first unavailable check in the spec's order is named.
#[test]
fn the_first_unavailable_check_is_named() {
    let observation = unavailable(
        unavailable(healthy(), ProbeCheck::WatcherClass),
        ProbeCheck::ToolRelayChild,
    );
    assert_eq!(
        evaluate(claude(), "2.1.400", &observation),
        ProbeOutcome::Unavailable {
            check: ProbeCheck::ToolRelayChild
        }
    );
}

/// One unavailable check does not hide a failure of a later one: the session
/// must not be told "unavailable" about a build that is known to be broken.
#[test]
fn an_unavailable_check_does_not_hide_a_later_failure() {
    let mut observation = unavailable(healthy(), ProbeCheck::TurnEndReport);
    observation.quit_exits = false;
    assert_eq!(
        evaluate(claude(), "2.1.400", &observation),
        ProbeOutcome::Failed {
            check: ProbeCheck::QuitExits
        }
    );
}

/// A check the declaration does not declare is not required, so a driver that
/// cannot exercise it does not make the probe unavailable.
#[test]
fn an_unavailable_check_nobody_requires_is_ignored() {
    let codex = declaration_for("codex").expect("codex is declared");
    let observation = unavailable(healthy(), ProbeCheck::WatcherClass);
    assert_eq!(
        evaluate(codex, "0.166.0", &observation),
        ProbeOutcome::Probed
    );
}

/// An unavailable answer is no verdict: it is not remembered, in memory or in
/// the store, so a host that gains the reading probes again.
#[test]
fn a_per_check_unavailable_answer_is_not_cached() {
    let dir = tempfile::tempdir().unwrap();
    let store = ah_agent_activity::ProbeStore::open(&dir.path().join("results.json"));
    let runner = CountingRunner {
        calls: Cell::new(0),
        observation: unavailable(healthy(), ProbeCheck::SubAgentReport),
    };
    let mut cache = ProbeCache::with_store(store);
    let path = Path::new("/nix/store/claude-2.1.400/bin/claude");
    for _ in 0..2 {
        assert_eq!(
            cache.outcome("sha256:abc", path, claude(), "2.1.400", &runner),
            ProbeOutcome::Unavailable {
                check: ProbeCheck::SubAgentReport
            }
        );
    }
    assert_eq!(runner.calls.get(), 2, "probed again, not served from cache");
}
