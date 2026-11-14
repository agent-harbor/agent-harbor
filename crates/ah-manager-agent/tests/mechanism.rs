// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which mechanisms each agent declares for making its Manager sessions, in
//! order of preference (`specs/Manager-Agent.md` § The seed, "which
//! mechanism an agent uses"). Pure data, no mocks: each expectation below is
//! a row of that section's table, copied by hand, so a change to either
//! must be made to both.

use ah_domain_types::AgentSoftware;
use ah_manager_agent::mechanism::{ManagerAgent, Mechanism};

use Mechanism::{
    ForkConversationNormalized, NativeFork, ProxyFed, ReconstructFromSeed, Rewind, SpawnPerEvent,
};

#[test]
fn each_agent_declares_the_tables_order_then_spawn_per_event() {
    let table: [(ManagerAgent, &[Mechanism]); 7] = [
        (
            ManagerAgent::ClaudeCode,
            &[ReconstructFromSeed, ProxyFed, NativeFork, SpawnPerEvent],
        ),
        (
            ManagerAgent::ClaudeCodeAcp,
            &[ProxyFed, NativeFork, SpawnPerEvent],
        ),
        (ManagerAgent::Codex, &[NativeFork, SpawnPerEvent]),
        (
            ManagerAgent::Agy,
            &[ForkConversationNormalized, Rewind, SpawnPerEvent],
        ),
        (ManagerAgent::Goose, &[NativeFork, SpawnPerEvent]),
        (ManagerAgent::Opencode, &[NativeFork, SpawnPerEvent]),
        (ManagerAgent::Other(AgentSoftware::Gemini), &[SpawnPerEvent]),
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
fn every_agent_can_fall_back_to_spawn_per_event() {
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
        assert_eq!(agent.declared().last(), Some(&SpawnPerEvent), "{agent}");
    }
}
