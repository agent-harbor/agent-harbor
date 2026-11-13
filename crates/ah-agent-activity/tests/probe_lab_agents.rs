// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 version probe, the screen-only checks on the real agents: each agent
//! the declarations name, started from its own executable in a scratch home,
//! answers one scripted turn from the scenario mock, quits, and resumes.
//!
//! Only the model is mocked (`llm-api-proxy test-server`, the repository's
//! scenario mock, which is what the probe itself runs against); the agent, its
//! terminal drawing, its quit and its resume are real. The tests are `#[ignore]`d
//! because they need the agents installed and the mock built: run them with
//! `--run-ignored all` on a lab host, with `AH_PROBE_LAB_MOCK` naming the
//! `llm-api-proxy` binary and `AH_PROBE_LAB_AGENT_DIR` the directory the agents
//! are installed in when it is not on `PATH`. A test that is asked for and finds
//! no mock, no agent or another version fails: a skip would read as a pass.

#![cfg(unix)]

use std::path::PathBuf;

use ah_agent_activity::{LabScreenDriver, ScreenObservation, declaration_for};

/// The executable called `name` on `PATH`, if it reports the declared tested
/// version.
fn declared_executable(name: &str, agent: &str) -> Option<(PathBuf, String)> {
    let declaration = declaration_for(agent)?;
    let version = declaration.tested_versions.first()?.to_string();
    let path = std::env::var("PATH").ok()?;
    let extra = std::env::var("AH_PROBE_LAB_AGENT_DIR").unwrap_or_default();
    let executable = extra
        .split(':')
        .chain(path.split(':'))
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join(name))
        .find(|candidate| candidate.is_file())?;
    let said =
        ah_agent_activity::run_version(&executable, &version, std::time::Duration::from_secs(20));
    said.ok().map(|_| (executable, version))
}

/// agy loads its hooks and runs none against the mock, so it has no check.
fn expected_turn_end(agent: &str) -> Option<bool> {
    (agent != "agy").then_some(true)
}

fn check(name: &str, agent: &str) {
    let mock = std::env::var_os("AH_PROBE_LAB_MOCK")
        .expect("AH_PROBE_LAB_MOCK names the llm-api-proxy binary");
    let (executable, version) = declared_executable(name, agent).unwrap_or_else(|| {
        panic!("no {name} at its declared version on PATH or in AH_PROBE_LAB_AGENT_DIR")
    });
    let declaration = declaration_for(agent).unwrap();
    let observed = LabScreenDriver::new(mock)
        .screen_checks(&executable, declaration, &version)
        .expect("the lab runs");
    assert_eq!(
        observed,
        ScreenObservation {
            turn_ends_at_idle: true,
            quit_exits: true,
            resume_shows_reply: true,
            resume_history_sent: Some(true),
            turn_end_fired: expected_turn_end(agent),
        },
        "{agent} {version}"
    );
}

#[test]
#[ignore = "needs the agent installed and the scenario mock built (AH_PROBE_LAB_MOCK)"]
fn claude_code_passes_the_screen_checks() {
    check("claude", "claude-code");
}

/// NI-M5: Claude Code's sub-agent report is the task ledger. The probe's
/// sub-agent check starts a background sub-agent in the real agent, and the
/// ledger, reading the transcripts it wrote, counts it while it runs and ends
/// it at its notification.
#[test]
#[ignore = "needs the agent installed and the scenario mock built (AH_PROBE_LAB_MOCK)"]
fn claude_code_reports_its_sub_agent_through_the_ledger() {
    let mock = std::env::var_os("AH_PROBE_LAB_MOCK")
        .expect("AH_PROBE_LAB_MOCK names the llm-api-proxy binary");
    let (executable, version) = declared_executable("claude", "claude-code")
        .expect("no claude at its declared version on PATH or in AH_PROBE_LAB_AGENT_DIR");
    let declaration = declaration_for("claude-code").unwrap();
    assert_eq!(
        LabScreenDriver::new(mock).sub_agent_check(&executable, declaration, &version),
        Ok(true),
        "claude-code {version}"
    );
}

#[test]
#[ignore = "needs the agent installed and the scenario mock built (AH_PROBE_LAB_MOCK)"]
fn codex_passes_the_screen_checks() {
    check("codex", "codex");
}

#[test]
#[ignore = "needs the agent installed and the scenario mock built (AH_PROBE_LAB_MOCK)"]
fn grok_passes_the_screen_checks() {
    check("grok", "grok");
}

#[test]
#[ignore = "needs the agent installed and the scenario mock built (AH_PROBE_LAB_MOCK)"]
fn opencode_passes_the_screen_checks() {
    check("opencode", "opencode");
}

#[test]
#[ignore = "needs the agent installed and the scenario mock built (AH_PROBE_LAB_MOCK)"]
fn agy_passes_the_screen_checks() {
    check("agy", "agy");
}

/// The whole probe on the real agents: `--version`, the screen checks and the
/// joined observation, evaluated against the declaration. What the lab cannot
/// exercise is unavailable for that check, so no agent is `Probed` or `Tested`
/// until the relay check has a reading: agy's missing turn-end reading and the
/// relay are the first unavailable checks.
fn probe(name: &str, agent: &str) -> ah_agent_activity::ProbeOutcome {
    use ah_agent_activity::{ExecutableProbeRunner, ProbeCache};
    let mock = std::env::var_os("AH_PROBE_LAB_MOCK")
        .expect("AH_PROBE_LAB_MOCK names the llm-api-proxy binary");
    let (executable, version) = declared_executable(name, agent).unwrap_or_else(|| {
        panic!("no {name} at its declared version on PATH or in AH_PROBE_LAB_AGENT_DIR")
    });
    let runner = ExecutableProbeRunner::with_driver(
        LabScreenDriver::new(mock),
        std::time::Duration::from_secs(20),
    );
    ProbeCache::default().outcome(
        "lab",
        &executable,
        declaration_for(agent).unwrap(),
        &version,
        &runner,
    )
}

#[test]
#[ignore = "needs the agent installed and the scenario mock built (AH_PROBE_LAB_MOCK)"]
fn the_real_agents_are_unavailable_for_the_checks_the_lab_cannot_make() {
    use ah_agent_activity::{ProbeCheck::*, ProbeOutcome::Unavailable};
    for (name, agent, first_unavailable) in [
        ("claude", "claude-code", ToolRelayChild),
        ("codex", "codex", ToolRelayChild),
        ("grok", "grok", ToolRelayChild),
        ("opencode", "opencode", ToolRelayChild),
        // agy reports no tool executions, so its first unavailable check is the
        // turn end its hooks never reported.
        ("agy", "agy", TurnEndReport),
    ] {
        assert_eq!(
            probe(name, agent),
            Unavailable {
                check: first_unavailable
            },
            "{agent}"
        );
    }
}
