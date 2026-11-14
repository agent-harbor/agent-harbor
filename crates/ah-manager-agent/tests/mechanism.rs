// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which mechanisms each agent declares for making its Manager sessions, in
//! order of preference (`specs/Manager-Agent.md` § The seed, "which
//! mechanism an agent uses"). Pure data, no mocks: the declarations are
//! compared with the spec's table.

use ah_domain_types::AgentSoftware;
use ah_manager_agent::mechanism::{ManagerAgent, Mechanism};

use Mechanism::{
    ForkConversationNormalized, NativeFork, ProxyFed, ReconstructFromSeed, Rewind, SpawnPerEvent,
};

#[test]
fn each_agent_declares_the_tables_order_then_spawn_per_event() {
    let table: [(ManagerAgent, &[Mechanism]); 8] = [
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
            ManagerAgent::AgyGemini,
            &[ForkConversationNormalized, Rewind, SpawnPerEvent],
        ),
        (
            ManagerAgent::AgyClaude,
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

#[test]
fn the_launch_names_the_tables_row() {
    let cases = [
        (
            AgentSoftware::Claude,
            "opus",
            false,
            ManagerAgent::ClaudeCode,
        ),
        (
            AgentSoftware::Claude,
            "opus",
            true,
            ManagerAgent::ClaudeCodeAcp,
        ),
        (AgentSoftware::Codex, "", false, ManagerAgent::Codex),
        (AgentSoftware::Codex, "", true, ManagerAgent::Codex),
        // agy's row depends on its model.
        (
            AgentSoftware::AntiGravity,
            "gemini-3-pro",
            false,
            ManagerAgent::AgyGemini,
        ),
        (
            AgentSoftware::AntiGravity,
            "",
            false,
            ManagerAgent::AgyGemini,
        ),
        (
            AgentSoftware::AntiGravity,
            "claude-sonnet-5-5-medium",
            true,
            ManagerAgent::AgyClaude,
        ),
        (
            AgentSoftware::AntiGravity,
            "Claude-Opus-5-5",
            false,
            ManagerAgent::AgyClaude,
        ),
        (AgentSoftware::Goose, "", true, ManagerAgent::Goose),
        (AgentSoftware::Opencode, "", true, ManagerAgent::Opencode),
        (
            AgentSoftware::Qwen,
            "",
            false,
            ManagerAgent::Other(AgentSoftware::Qwen),
        ),
    ];
    for (software, model, acp, row) in cases {
        assert_eq!(
            ManagerAgent::of(software, model, acp),
            row,
            "{software} {model:?} acp={acp}"
        );
    }
}

#[test]
fn every_agent_can_fall_back_to_spawn_per_event() {
    for software in [
        AgentSoftware::Claude,
        AgentSoftware::Codex,
        AgentSoftware::AntiGravity,
        AgentSoftware::Goose,
        AgentSoftware::Opencode,
        AgentSoftware::Copilot,
        AgentSoftware::CursorCli,
    ] {
        for acp in [false, true] {
            let agent = ManagerAgent::of(software, "claude-x", acp);
            assert_eq!(agent.declared().last(), Some(&SpawnPerEvent), "{agent}");
        }
    }
}
