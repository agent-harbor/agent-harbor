// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version probe's scenario driver on a host with a terminal multiplexer
//! and the scenario mock (Live-Upgrades.md § Versions no declaration covers,
//! OD-20): it sets an agent up in a scratch home, starts the mock for it, and
//! runs the checks against the real executable.
//!
//! This part holds the checks the screen alone decides ([`run_screen_checks`]),
//! and [`join_checks`], which joins them with the relay check into the
//! [`ScenarioObservation`] the probe evaluates. A check the lab cannot exercise
//! for an agent is unavailable for that check (Live-Upgrades.md § Versions no
//! declaration covers, "Unavailable per check"), never `false` and never skipped.

use std::path::{Path, PathBuf};

use crate::declaration::LiveUpgradeDeclaration;
use crate::probe::{ProbeCheck, ProbeUnavailable};
use crate::probe_agents::{end_leftovers, prepare_agent_lab};
use crate::probe_exec::{ScenarioDriver, ScenarioObservation, ScratchHome};
use crate::probe_mock::{RequestLog, ScenarioMock, free_port};
use crate::probe_screen::{ScreenObservation, run_screen_checks};

/// Runs executables through the scenario against the mock binary at
/// `mock_binary` (`llm-api-proxy`).
#[derive(Clone, Debug)]
pub struct LabScreenDriver {
    mock_binary: PathBuf,
}

impl LabScreenDriver {
    pub fn new(mock_binary: impl Into<PathBuf>) -> Self {
        Self {
            mock_binary: mock_binary.into(),
        }
    }

    /// The screen-only checks for `executable`, which reports `version`. An
    /// `Err` is a host that could not run them, never a verdict on the agent.
    pub fn screen_checks(
        &self,
        executable: &Path,
        declaration: &LiveUpgradeDeclaration,
        version: &str,
    ) -> Result<ScreenObservation, ProbeUnavailable> {
        let unavailable = |reason: String| ProbeUnavailable {
            check: ProbeCheck::ScenarioRun,
            reason,
        };
        let root = ScratchHome::create()
            .map_err(|error| unavailable(format!("no scratch space: {error}")))?;
        let port = free_port().map_err(|error| unavailable(format!("no port: {error}")))?;
        let lab = prepare_agent_lab(declaration, executable, root.path(), port)?;
        // Ends what the agent left running (and waits for it) however this
        // function returns, a panic included, before the scratch home goes.
        let _leftovers = Leftovers(lab.leftover_marker.clone());
        let _mock = ScenarioMock::start(
            &self.mock_binary,
            port,
            &lab.scenario_file,
            lab.mock_agent_type,
            version,
            &root.path().join("mock.log"),
            lab.session.request_log.as_ref().map(RequestLog::path),
        )
        .map_err(|error| unavailable(format!("could not start the scenario mock: {error}")))?;
        run_screen_checks(&lab.session)
            .map_err(|error| unavailable(format!("the terminal failed: {error}")))
    }
}

/// Ends the processes an agent left behind when dropped. It is declared after
/// the scratch home, so on every exit (a panic included) the leftovers, which hold
/// files in the home, are ended and waited for before the home is removed.
struct Leftovers(Option<String>);

impl Drop for Leftovers {
    fn drop(&mut self) {
        if let Some(marker) = &self.0 {
            end_leftovers(marker);
        }
    }
}

/// Why the lab's driver has no relay reading (decided in LU-M5, see the
/// milestone): the shim relays only shell commands an agent spawns itself, and
/// a reading needs the recorder's command-tree supervisor or a takeover server
/// in the driver, plus a scripted tool call each agent accepts without a dialog.
/// codex runs its tools in an app-server daemon that does not use the relay, and
/// Claude Code's classifier blocks the scripted call.
const NO_RELAY_READING: &str = "the lab has no supervisor or takeover server to read a tool's relay from, and the agents' scripted tool calls are not exercisable here";

impl ScenarioDriver for LabScreenDriver {
    fn run(
        &self,
        executable: &Path,
        declaration: &LiveUpgradeDeclaration,
        version: &str,
    ) -> Result<ScenarioObservation, ProbeUnavailable> {
        let screen = self.screen_checks(executable, declaration, version)?;
        Ok(join_checks(
            declaration,
            &screen,
            Err(NO_RELAY_READING.to_string()),
        ))
    }
}

/// Joins what the screen checks showed and the relay check's reading (`Err`
/// with the reason when the lab could not make it) into the probe's observation.
///
/// - A turn-end reading counts only when the turn reached the idle prompt: a
///   hook that fired on a turn the screen never saw end is not a reading, so
///   it is `false`. No reading at all (agy's hooks run none against the mock)
///   is unavailable.
/// - A declared check that nothing here exercises (`sub_agent_report`,
///   `background_command`, `watcher_class`) is unavailable, because the probe
///   would otherwise fail a signal nobody observed or pass one it did not
///   check.
/// - A history check the lab could not make (no request log) is unavailable;
///   a resume that did not show the earlier reply is a failure.
///
/// Only checks the declaration requires are marked: the probe ignores the rest.
pub fn join_checks(
    declaration: &LiveUpgradeDeclaration,
    screen: &ScreenObservation,
    relay: Result<bool, String>,
) -> ScenarioObservation {
    let mut unavailable = Vec::new();
    let mut mark = |check: ProbeCheck, required: bool, reason: &str| {
        if required {
            unavailable.push(ProbeUnavailable {
                check,
                reason: reason.to_string(),
            });
        }
    };

    let turn_end_fired = match screen.turn_end_fired {
        Some(fired) => fired && screen.turn_ends_at_idle,
        None => {
            mark(
                ProbeCheck::TurnEndReport,
                declaration.turn_end_report.is_some(),
                "the agent's turn-end hook runs none against the scenario mock",
            );
            false
        }
    };
    let tool_is_relay_child = match relay {
        Ok(is_child) => is_child,
        Err(reason) => {
            mark(
                ProbeCheck::ToolRelayChild,
                declaration.observability.tool_executions,
                &reason,
            );
            false
        }
    };
    mark(
        ProbeCheck::SubAgentReport,
        declaration.sub_agent_report.is_some(),
        "the scenario drives no sub-agent",
    );
    mark(
        ProbeCheck::BackgroundCommand,
        declaration.observability.background,
        "the scenario starts no background command",
    );
    mark(
        ProbeCheck::WatcherClass,
        declaration.observability.watchers,
        "the scenario starts no watcher",
    );
    let resume_restores_history = match screen.resume_history_sent {
        Some(sent) => screen.resume_shows_reply && sent,
        None => {
            // Not made because the resume showed no earlier reply: a failure.
            // Not made because the session has no request log: the lab's gap.
            if screen.resume_shows_reply {
                mark(
                    ProbeCheck::ResumeRestoresHistory,
                    true,
                    "the session has no request log to read the history from",
                );
            }
            false
        }
    };

    ScenarioObservation {
        turn_end_fired,
        tool_is_relay_child,
        sub_agent_reported: None,
        background_seen: false,
        watcher_seen: false,
        quit_exits: screen.quit_exits,
        resume_restores_history,
        unavailable,
    }
}
