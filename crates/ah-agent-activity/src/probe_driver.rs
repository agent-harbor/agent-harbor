// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version probe's scenario driver on a host with a terminal multiplexer
//! and the scenario mock (Live-Upgrades.md § Versions no declaration covers,
//! OD-20): it sets an agent up in a scratch home, starts the mock for it, and
//! runs the checks against the real executable.
//!
//! This part holds the checks the screen alone decides ([`run_screen_checks`]).

use std::path::{Path, PathBuf};

use crate::declaration::LiveUpgradeDeclaration;
use crate::probe::{ProbeCheck, ProbeUnavailable};
use crate::probe_agents::{end_leftovers, prepare_agent_lab};
use crate::probe_exec::ScratchHome;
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
