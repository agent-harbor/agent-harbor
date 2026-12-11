// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which mechanisms each agent declares for making its Manager sessions, in
//! order of preference (`specs/Manager-Agent.md` § The seed, "which
//! mechanism an agent uses"). Pure data, no mocks: each expectation below is
//! a row of that section's table, copied by hand, so a change to either
//! must be made to both.

use ah_domain_types::AgentSoftware;
use ah_manager_agent::mechanism::{ManagerAgent, Mechanism};

use Mechanism::{AgyInProcessFork, FreshSpawn, NativeFork, ProxyFedBaseline};

#[test]
fn each_agent_declares_the_tables_order_then_fresh_spawn() {
    let table: [(ManagerAgent, &[Mechanism]); 7] = [
        (ManagerAgent::ClaudeCode, &[ProxyFedBaseline, FreshSpawn]),
        (ManagerAgent::ClaudeCodeAcp, &[ProxyFedBaseline, FreshSpawn]),
        (ManagerAgent::Codex, &[NativeFork, FreshSpawn]),
        (ManagerAgent::Agy, &[AgyInProcessFork, FreshSpawn]),
        (ManagerAgent::Goose, &[NativeFork, FreshSpawn]),
        (ManagerAgent::Opencode, &[NativeFork, FreshSpawn]),
        (ManagerAgent::Other(AgentSoftware::Gemini), &[FreshSpawn]),
    ];
    for (agent, declared) in table {
        assert_eq!(agent.declared(), declared, "{agent}");
    }
}

/// A launch is classified as Agent Harbor launches agents: Claude with
/// `--acp` arrives as `AgentSoftware::Acp` with the adapter's command, and
/// so does any ACP launch.
#[test]
fn the_launch_names_the_tables_row() {
    let cases = [
        (AgentSoftware::Claude, None, ManagerAgent::ClaudeCode),
        (
            AgentSoftware::Acp,
            Some("claude-code-acp"),
            ManagerAgent::ClaudeCodeAcp,
        ),
        (
            AgentSoftware::Acp,
            Some("/usr/local/bin/claude-agent-acp"),
            ManagerAgent::ClaudeCodeAcp,
        ),
        (AgentSoftware::Codex, None, ManagerAgent::Codex),
        (AgentSoftware::Acp, Some("codex-acp"), ManagerAgent::Codex),
        (AgentSoftware::AntiGravity, None, ManagerAgent::Agy),
        (AgentSoftware::Goose, None, ManagerAgent::Goose),
        (AgentSoftware::Acp, Some("goose acp"), ManagerAgent::Goose),
        (
            AgentSoftware::Acp,
            Some("opencode acp"),
            ManagerAgent::Opencode,
        ),
        (
            AgentSoftware::Qwen,
            None,
            ManagerAgent::Other(AgentSoftware::Qwen),
        ),
        (
            AgentSoftware::Acp,
            Some("qwen --acp"),
            ManagerAgent::Other(AgentSoftware::Qwen),
        ),
        // An ACP command that names no agent Agent Harbor knows.
        (
            AgentSoftware::Acp,
            Some("my-agent --stdio"),
            ManagerAgent::Other(AgentSoftware::Acp),
        ),
        (
            AgentSoftware::Acp,
            None,
            ManagerAgent::Other(AgentSoftware::Acp),
        ),
    ];
    for (software, command, row) in cases {
        assert_eq!(
            ManagerAgent::of(software, command),
            row,
            "{software} {command:?}"
        );
    }
}

#[test]
fn every_agent_can_fall_back_to_fresh_spawn() {
    let launches = [
        (AgentSoftware::Claude, None),
        (AgentSoftware::Acp, Some("claude-code-acp")),
        (AgentSoftware::Codex, None),
        (AgentSoftware::AntiGravity, None),
        (AgentSoftware::Goose, None),
        (AgentSoftware::Acp, Some("opencode acp")),
        (AgentSoftware::Copilot, None),
        (AgentSoftware::Acp, Some("my-agent")),
    ];
    for (software, command) in launches {
        let agent = ManagerAgent::of(software, command);
        assert_eq!(agent.declared().last(), Some(&FreshSpawn), "{agent}");
    }
}

/// Each mechanism is shown under the name `specs/Manager-Agent.md` § How a
/// Manager Session Is Made gives it, and each agent under its row's name in
/// the per-agent table: what a log line or a refusal names to the operator.
#[test]
fn mechanisms_and_agents_are_shown_by_the_specs_names() {
    let mechanisms = [
        (Mechanism::FreshSpawn, "fresh spawn"),
        (Mechanism::NativeFork, "native fork"),
        (Mechanism::SessionFileSeeding, "session-file seeding"),
        (
            Mechanism::AgyInProcessFork,
            "agy in-process fork with prefix normalization",
        ),
        (Mechanism::AgyRewind, "agy rewind"),
        (Mechanism::ProxyFedBaseline, "proxy-fed baseline"),
    ];
    for (mechanism, name) in mechanisms {
        assert_eq!(mechanism.name(), name, "{mechanism:?}");
        assert_eq!(mechanism.to_string(), name, "{mechanism:?}");
    }
    let agents = [
        (ManagerAgent::ClaudeCode, "Claude Code"),
        (ManagerAgent::ClaudeCodeAcp, "claude-code-acp"),
        (ManagerAgent::Codex, "Codex"),
        (ManagerAgent::Agy, "agy"),
        (ManagerAgent::Goose, "goose"),
        (ManagerAgent::Opencode, "opencode"),
        (
            ManagerAgent::Other(AgentSoftware::Qwen),
            &AgentSoftware::Qwen.to_string(),
        ),
    ];
    for (agent, name) in agents {
        assert_eq!(agent.to_string(), name, "{agent:?}");
    }
}
