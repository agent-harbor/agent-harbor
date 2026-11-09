// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version probe (Live-Upgrades.md § Versions no declaration covers, OD-20).
//!
//! An agent release outside a declaration's `tested_versions` is probed before
//! an upgrade moves a session to it. The probe runs the new executable through
//! the scenario mock and checks every declared signal it can exercise. A pass
//! records the version as `probed`, and a failure names the check that broke.
//! The results are cached per executable identity, so one probe serves every
//! session on the host.
//!
//! This module holds the decision. Running an executable is the job of a
//! [`ProbeRunner`], which the lab implements.

use std::collections::HashMap;
use std::path::Path;

use crate::declaration::LiveUpgradeDeclaration;

/// A check the probe makes, in the order the spec lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeCheck {
    VersionAnswers,
    TurnEndReport,
    ToolRelayChild,
    SubAgentReport,
    BackgroundCommand,
    WatcherClass,
    QuitExits,
    ResumeRestoresHistory,
    /// The host cannot run the scenario at all (no driver): not a verdict on
    /// the executable.
    ScenarioRun,
}

impl ProbeCheck {
    /// Every check, in the spec's order.
    pub const ALL: [ProbeCheck; 9] = [
        ProbeCheck::VersionAnswers,
        ProbeCheck::TurnEndReport,
        ProbeCheck::ToolRelayChild,
        ProbeCheck::SubAgentReport,
        ProbeCheck::BackgroundCommand,
        ProbeCheck::WatcherClass,
        ProbeCheck::QuitExits,
        ProbeCheck::ResumeRestoresHistory,
        ProbeCheck::ScenarioRun,
    ];

    /// The name the spec and the failure message use.
    pub fn name(self) -> &'static str {
        match self {
            ProbeCheck::VersionAnswers => "version_answers",
            ProbeCheck::TurnEndReport => "turn_end_report",
            ProbeCheck::ToolRelayChild => "tool_relay_child",
            ProbeCheck::SubAgentReport => "sub_agent_report",
            ProbeCheck::BackgroundCommand => "background_command",
            ProbeCheck::WatcherClass => "watcher_class",
            ProbeCheck::QuitExits => "quit_exits",
            ProbeCheck::ResumeRestoresHistory => "resume_restores_history",
            ProbeCheck::ScenarioRun => "scenario_run",
        }
    }
}

/// What one run of the new executable through the scenario showed.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct ProbeObservation {
    pub version_answers: bool,
    pub turn_end_fired: bool,
    pub tool_is_relay_child: bool,
    /// `None` when the scenario had no sub-agent to report.
    pub sub_agent_reported: Option<bool>,
    pub background_seen: bool,
    pub watcher_seen: bool,
    pub quit_exits: bool,
    pub resume_restores_history: bool,
    /// The checks the driver could not exercise for this agent. The reading a
    /// field above holds for such a check means nothing and is not looked at:
    /// the check is unavailable, never `false` and never skipped (Live-Upgrades.md
    /// § Versions no declaration covers, "Unavailable per check").
    #[serde(default)]
    pub unavailable: Vec<ProbeUnavailable>,
}

/// The outcome for one executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The version is in the declaration's `tested_versions`.
    Tested,
    /// Not tested, but every declared signal passed. Recorded as `probed`.
    Probed,
    /// A declared signal failed. The session stays on its version.
    Failed { check: ProbeCheck },
    /// The host could not exercise `check` (it has no scenario driver, or its
    /// driver cannot exercise that check for this agent). Not a pass, and not a failure of the executable either: the session stays on
    /// its version, `ah upgrade status` says the probe was unavailable, and the
    /// answer is never cached, so a host that gains a driver probes again.
    Unavailable { check: ProbeCheck },
}

/// Why a runner could not exercise a check.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct ProbeUnavailable {
    pub check: ProbeCheck,
    pub reason: String,
}

/// Runs an executable through the scenario and reports what it showed.
pub trait ProbeRunner {
    /// Runs `executable` (which reports `version`) through the scenario. An
    /// `Err` is a host that cannot exercise a check, never a failing build.
    fn observe(
        &self,
        executable: &Path,
        declaration: &LiveUpgradeDeclaration,
        version: &str,
    ) -> Result<ProbeObservation, ProbeUnavailable>;
}

/// Decides the outcome from a declaration and an observation. The checks run in
/// the spec's order and the first failure is named. A check runs only when the
/// declaration declares the signal it exercises.
///
/// A required check the driver could not exercise
/// ([`ProbeObservation::unavailable`]) makes the outcome
/// [`ProbeOutcome::Unavailable`] naming the first such check, unless a check
/// fails: a build known to be broken is never reported as merely unexercised.
pub fn evaluate(
    declaration: &LiveUpgradeDeclaration,
    version: &str,
    observation: &ProbeObservation,
) -> ProbeOutcome {
    let mut first_unavailable = None;
    // The failure of a required check that was exercised and did not pass. A
    // required check that was not exercised is remembered and not judged.
    let mut judge = |check: ProbeCheck, required: bool, passed: bool| -> Option<ProbeOutcome> {
        if !required {
            return None;
        }
        if observation.unavailable.iter().any(|unavailable| unavailable.check == check) {
            first_unavailable.get_or_insert(check);
            return None;
        }
        (!passed).then(|| failed(check))
    };
    let observed = declaration.observability;
    let checks = [
        (
            ProbeCheck::VersionAnswers,
            true,
            observation.version_answers,
        ),
        (
            ProbeCheck::TurnEndReport,
            declaration.turn_end_report.is_some(),
            observation.turn_end_fired,
        ),
        (
            ProbeCheck::ToolRelayChild,
            observed.tool_executions,
            observation.tool_is_relay_child,
        ),
        (
            ProbeCheck::SubAgentReport,
            declaration.sub_agent_report.is_some(),
            observation.sub_agent_reported == Some(true),
        ),
        (
            ProbeCheck::BackgroundCommand,
            observed.background,
            observation.background_seen,
        ),
        (
            ProbeCheck::WatcherClass,
            observed.watchers,
            observation.watcher_seen,
        ),
        (ProbeCheck::QuitExits, true, observation.quit_exits),
        (
            ProbeCheck::ResumeRestoresHistory,
            true,
            observation.resume_restores_history,
        ),
    ];
    for (check, required, passed) in checks {
        if let Some(failure) = judge(check, required, passed) {
            return failure;
        }
    }
    if let Some(check) = first_unavailable {
        return ProbeOutcome::Unavailable { check };
    }
    if declaration.is_tested(version) {
        ProbeOutcome::Tested
    } else {
        ProbeOutcome::Probed
    }
}

fn failed(check: ProbeCheck) -> ProbeOutcome {
    ProbeOutcome::Failed { check }
}

/// Probe results keyed by executable identity (see
/// [`crate::ExecutableIdentity`]), so an executable is probed once per host:
/// in memory, and in the host's [`ProbeStore`] when it has one, so a restart
/// does not probe again.
#[derive(Debug, Default)]
pub struct ProbeCache {
    outcomes: HashMap<String, ProbeOutcome>,
    store: Option<crate::probe_exec::ProbeStore>,
}

impl ProbeCache {
    /// A cache that also reads and writes `store`.
    pub fn with_store(store: crate::probe_exec::ProbeStore) -> Self {
        Self {
            outcomes: HashMap::new(),
            store: Some(store),
        }
    }

    /// The outcome for `identity`: cached when probed before, otherwise probed
    /// with `runner` and cached. A probe the host could not run
    /// ([`ProbeOutcome::Unavailable`]) is returned and not cached.
    pub fn outcome(
        &mut self,
        identity: &str,
        executable: &Path,
        declaration: &LiveUpgradeDeclaration,
        version: &str,
        runner: &dyn ProbeRunner,
    ) -> ProbeOutcome {
        // A result holds for what was checked: another version, or a declaration
        // that checks more, is another result.
        let key = format!("{identity}|{}", fingerprint(declaration, version));
        let identity = key.as_str();
        if let Some(outcome) = self.outcomes.get(identity) {
            return outcome.clone();
        }
        if let Some(outcome) = self.store.as_ref().and_then(|store| store.get(identity)) {
            self.outcomes.insert(identity.to_string(), outcome.clone());
            return outcome;
        }
        let outcome = match runner.observe(executable, declaration, version) {
            Ok(observation) => evaluate(declaration, version, &observation),
            Err(unavailable) => {
                return ProbeOutcome::Unavailable {
                    check: unavailable.check,
                };
            }
        };
        // No verdict: not remembered, so a host that gains the reading probes again.
        if matches!(outcome, ProbeOutcome::Unavailable { .. }) {
            return outcome;
        }
        if let Some(store) = self.store.as_mut() {
            store.put(identity, &outcome);
        }
        self.outcomes.insert(identity.to_string(), outcome.clone());
        outcome
    }
}

/// What a probe result depends on besides the executable: the agent and the
/// version it claims, the signals its declaration checks, and whether the
/// version is one the declaration lists as tested.
fn fingerprint(declaration: &LiveUpgradeDeclaration, version: &str) -> String {
    let observed = declaration.observability;
    format!(
        "v1:{}:{version}:{}{}{}{}{}{}{}:{}",
        declaration.agent,
        u8::from(declaration.turn_end_report.is_some()),
        u8::from(declaration.sub_agent_report.is_some()),
        u8::from(observed.tool_executions),
        u8::from(observed.background),
        u8::from(observed.watchers),
        u8::from(observed.sub_agents),
        u8::from(observed.schedules),
        u8::from(declaration.is_tested(version)),
    )
}
