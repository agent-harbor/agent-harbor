// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What each agent's **own** tools do with a command that runs long, pinned
//! to the agent versions it was **probed** on (ACM-AREQ3,
//! `specs/Agent-Capability-Model.md`; plan BG1 of
//! `milestones/2026-12-18-Agent-Backgrounding.milestones.org`).
//!
//! Agent Harbor uses an agent's own background path and takes a command over
//! only where that path is missing (AAH-AREQ2,
//! `specs/Agent-Anti-Halting.md`). Whether the path exists, after how long the
//! agent uses it on its own, and how the agent tells its model, change between
//! releases, so each row holds for the versions `first..=last` and **a version
//! outside every row has no native path**: [`background_support`] answers
//! `Err`, and the caller treats the agent as one Agent Harbor must take over
//! for.
//!
//! Every fact is the observation of a probe scenario run against the real
//! binary (`tests/scenarios/agent-background/<agent>/`, run by
//! `tests/e2e-tests/acp-client-runs-scenario/tests/agent_background_probes.rs`),
//! never a value read from documentation; a release gets a row, or has its
//! version added to one, by passing the probes. The source study behind each
//! probe is `docs/research/Agent-Background-Commands.md`.
//!
//! Whether the agent acts on a notification while a foreground command runs is
//! not repeated here: it is
//! [`crate::notification_capability::capability::VerifiedStreamWatchContract::acts_during_foreground_command`].
//!
//! Agents are keyed by [`ah_core::AgentType`]'s snake-case name, the key
//! [`crate::agent_compaction::capability::agent_key`] produces.

use ah_domain_types::agent_version::{check_version_in_range, parse_agent_version};

/// How an agent bounds a foreground command, and what it does at the bound.
/// The anti-halting resolver reads it as the agent's native foreground
/// timeout (AAH-AREQ2, § "Interrupt only as a last resort").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForegroundBound {
    /// The bound when the model names none, ms.
    pub default_ms: u64,
    /// The longest bound the model may name, ms.
    pub max_ms: u64,
    /// `true`: a command still running at the bound is moved to the
    /// background and keeps running. `false`: it is killed.
    pub moves_to_background: bool,
}

/// What the agent's report that a command went to the background names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportNames {
    /// A file the command's standard output and standard error go to.
    OutputFile,
    /// A process id.
    Pid,
    /// An agent-internal session number (not a process id); the command is
    /// the call's own command string.
    Session,
}

/// How the agent tells its model that a command went to the background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackgroundReport {
    /// A phrase every such report holds, whichever way the command got
    /// there, and that the agent's other results do not.
    pub anchor: &'static str,
    /// What the text after the anchor names.
    pub names: ReportNames,
}

/// What a command's standard streams are under the agent's shell tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandTerminal {
    /// No terminal: standard output and standard error are one regular file.
    OutputFile,
    /// No terminal: pipes.
    Pipes,
    /// A pseudo-terminal.
    Pty,
}

/// One agent's own background support, probed for the versions
/// `first..=last`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedBackgroundSupport {
    /// The agent key ([`ah_core::AgentType`]'s snake-case name).
    pub agent: &'static str,
    /// The lowest probed version, inclusive.
    pub first: &'static str,
    /// The highest probed version, inclusive.
    pub last: &'static str,
    /// The shell tool's parameter that runs a command in the background on
    /// request, if it has one.
    pub explicit_background: Option<&'static str>,
    /// The bound on a foreground command, if the agent has one.
    pub native_foreground_timeout: Option<ForegroundBound>,
    /// A command whose first word is `sleep` is killed at the bound even
    /// where others are moved (Claude Code).
    pub sleep_killed_at_bound: bool,
    /// The report that a command went to the background.
    pub report: Option<BackgroundReport>,
    /// The model is told, without asking, when a background command prints.
    pub output_notice: bool,
    /// The model is told, without asking, when a background command ends.
    pub completion_notice: bool,
    /// What a command's standard streams are.
    pub terminal: CommandTerminal,
    /// Which probes established the row, and on what.
    pub evidence: &'static str,
}

/// Every probed row.
pub const VERIFIED_BACKGROUND_SUPPORT: &[VerifiedBackgroundSupport] = &[
    VerifiedBackgroundSupport {
        agent: "claude_code",
        first: "2.1.322",
        last: "2.1.322",
        explicit_background: Some("run_in_background"),
        native_foreground_timeout: Some(ForegroundBound {
            default_ms: 120_000,
            max_ms: 600_000,
            moves_to_background: true,
        }),
        sleep_killed_at_bound: true,
        report: Some(BackgroundReport {
            anchor: "Output is being written to:",
            names: ReportNames::OutputFile,
        }),
        output_notice: false,
        completion_notice: true,
        terminal: CommandTerminal::OutputFile,
        evidence: "tests/scenarios/agent-background/claude-code/cc_background_default.yaml (probes \
               CC0, CC1, CC2, CC4, CC5, CC7) and cc_background_longest_bound.yaml (CC8) on the \
               claude-code 2.1.322 binary the dev shell pins",
    },
    VerifiedBackgroundSupport {
        // Codex has no background parameter: every `exec_command` call yields
        // after `yield_time_ms` (10 s by default, clamped to 30 s) and leaves the
        // command running in a session the model can poll, `sleep` included.
        agent: "codex",
        first: "0.154.0",
        last: "0.154.0",
        explicit_background: None,
        native_foreground_timeout: Some(ForegroundBound {
            default_ms: 10_000,
            max_ms: 30_000,
            moves_to_background: true,
        }),
        sleep_killed_at_bound: false,
        report: Some(BackgroundReport {
            anchor: "Process running with session ID",
            names: ReportNames::Session,
        }),
        output_notice: false,
        completion_notice: false,
        terminal: CommandTerminal::Pipes,
        evidence: "tests/scenarios/agent-background/codex/cx_background_default.yaml (probes CX0-CX4) \
               on the codex 0.154.0 binary the dev shell pins",
    },
    VerifiedBackgroundSupport {
        // Gemini CLI never moves a foreground command to the background: its
        // bound is an inactivity timeout that cancels a silent command, which is
        // not a foreground bound the resolver may wait on.
        agent: "gemini",
        first: "0.40.1",
        last: "0.40.1",
        explicit_background: Some("is_background"),
        native_foreground_timeout: None,
        sleep_killed_at_bound: false,
        report: Some(BackgroundReport {
            anchor: "Command moved to background (PID:",
            names: ReportNames::Pid,
        }),
        output_notice: false,
        completion_notice: false,
        terminal: CommandTerminal::Pty,
        evidence: "tests/scenarios/agent-background/gemini-cli/gm_background_default.yaml (probes G2, \
               G2X, G4, G5, G5B) on the gemini-cli 0.40.1 the dev shell puts on PATH \
               (nixpkgs' build, not gemini-default: see issues/2026-12-20-the-dev-shells-\
               gemini-is-nixpkgs-0-40-1-not-the-pinned-gemini-default-0-59-0.org)",
    },
];

/// The row for `agent` (a capability-record key) at `reported_version`, or why
/// none applies: the agent has no row, it reported no version or one that does
/// not parse, or no row's range holds it. Every `Err` means "no native
/// background path".
pub fn background_support(
    agent: &str,
    reported_version: Option<&str>,
) -> Result<&'static VerifiedBackgroundSupport, String> {
    let rows: Vec<_> =
        VERIFIED_BACKGROUND_SUPPORT.iter().filter(|row| row.agent == agent).collect();
    if rows.is_empty() {
        return Err(format!("{agent}: no background support was probed"));
    }
    let Some(reported) = reported_version else {
        return Err(format!("{agent} reported no version"));
    };
    let Some(version) = parse_agent_version(reported) else {
        return Err(format!("{agent}'s version `{reported}` does not parse"));
    };
    let mut outside = Vec::new();
    for row in rows {
        match check_version_in_range(&version, row.first, row.last) {
            Ok(()) => return Ok(row),
            Err(why) => outside.push(why),
        }
    }
    Err(format!(
        "{agent} {version}: its background support was not probed ({})",
        outside.join("; ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BG1: a version no probe covered has no native path, so the resolver
    /// falls back to the takeover. The neighbours of the probed 2.1.322, the
    /// dev shell's floor and an agent with no row are all uncovered.
    #[test]
    fn a_version_outside_every_row_has_no_native_path() {
        let probed = background_support("claude_code", Some("2.1.322"))
            .expect("the probed version has a row");
        assert_eq!(probed.agent, "claude_code");
        for unprobed in ["2.1.321", "2.1.323", "2.1.280", "3.0.0"] {
            let answer = background_support("claude_code", Some(unprobed));
            assert!(
                answer.is_err(),
                "claude_code {unprobed} was not probed, yet resolved to {answer:?}"
            );
        }
        for (agent, probed, unprobed) in [
            ("codex", "0.154.0", ["0.153.0", "0.154.1", "0.155.0"]),
            ("gemini", "0.40.1", ["0.40.0", "0.40.2", "0.59.0"]),
        ] {
            let row =
                background_support(agent, Some(probed)).expect("the probed version has a row");
            assert_eq!(row.agent, agent);
            for version in unprobed {
                let answer = background_support(agent, Some(version));
                assert!(
                    answer.is_err(),
                    "{agent} {version} was not probed, yet resolved to {answer:?}"
                );
            }
        }
        assert!(background_support("claude_code", None).is_err());
        assert!(background_support("claude_code", Some("not a version")).is_err());
        assert!(background_support("goose", Some("1.50.1")).is_err());
    }
}
