// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which mechanisms each agent declares for making its Manager sessions, in
//! order of preference (`specs/Manager-Agent.md` § The seed, "which
//! mechanism an agent uses"; `FM-AREQ34`).
//!
//! The order is the recommendation, then the fallback, of the latest
//! per-agent table in § How a Manager Session Is Made (2026-11-14, part 2),
//! then spawn per event as the last resort for every agent (operator,
//! 2026-11-14). The server uses the first mechanism built for the agent. A
//! declaration names mechanisms, not implementations: a native fork is a
//! process fork for one agent and an ACP `session/fork` for another, each
//! built and registered for its own agent.

use ah_domain_types::model_defaults::acp_agent;
use ah_domain_types::{AcpLaunchCommand, AgentSoftware};

use Mechanism::{
    ForkConversationNormalized, NativeFork, ProxyFed, ReconstructFromSeed, Rewind, SpawnPerEvent,
};

/// A way of making a Manager session that holds the seed (§ How a Manager
/// Session Is Made: fresh spawn, native fork, session-file seeding, agy's
/// in-process fork and rewind, proxy-fed baseline, prefix normalization).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mechanism {
    /// Fresh spawn: a fresh session per event, given the whole seed as its prompt.
    SpawnPerEvent,
    /// Native fork: a fork of a seed session, as a process or over the agent's
    /// control protocol.
    NativeFork,
    /// Session-file seeding: a session reconstructed in the agent's own session format
    /// from a preamble-only baseline, then resumed.
    ReconstructFromSeed,
    /// agy in-process fork: an agent-RPC fork (agy's `ForkConversation`),
    /// with the proxy's prefix normalization.
    ForkConversationNormalized,
    /// agy rewind: an agent-RPC rewind of the baseline (agy's
    /// `RevertToCascadeStep`), one event at a time.
    Rewind,
    /// Proxy-fed baseline: a baseline whose feed turns the LLM proxy answers, forked per
    /// event.
    ProxyFed,
}

impl Mechanism {
    /// The spec's name for it.
    pub fn name(self) -> &'static str {
        match self {
            Self::SpawnPerEvent => "fresh spawn",
            Self::NativeFork => "native fork",
            Self::ReconstructFromSeed => "session-file seeding",
            Self::ForkConversationNormalized => "agy in-process fork with prefix normalization",
            Self::Rewind => "agy rewind",
            Self::ProxyFed => "proxy-fed baseline",
        }
    }
}

impl std::fmt::Display for Mechanism {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// An agent as the per-agent table tells agents apart: Claude Code
/// launched directly apart from claude-code-acp. agy's two rows (Gemini,
/// Claude) declare the same order, so they are one agent here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagerAgent {
    /// Claude Code, launched directly.
    ClaudeCode,
    /// Claude Code through an ACP adapter (claude-code-acp,
    /// claude-agent-acp).
    ClaudeCodeAcp,
    /// Codex.
    Codex,
    /// agy, on a Gemini or a Claude model.
    Agy,
    /// goose.
    Goose,
    /// opencode.
    Opencode,
    /// An agent the table does not list: the launch's agent, or, for an ACP
    /// launch, the agent its command bridges (`AgentSoftware::Acp` when it
    /// names none Agent Harbor knows).
    Other(AgentSoftware),
}

impl ManagerAgent {
    /// The table's row for a launch of `software`. An ACP launch
    /// (`AgentSoftware::Acp`) is the agent its `acp_agent_cmd` bridges, as
    /// Agent Harbor launches claude-code-acp (`--acp` on Claude) or
    /// `opencode acp`.
    pub fn of(software: AgentSoftware, acp_agent_cmd: Option<&str>) -> Self {
        if software != AgentSoftware::Acp {
            return Self::of_agent(software, false);
        }
        acp_agent_cmd
            .and_then(|command| AcpLaunchCommand::from_command_string(command.trim()).ok())
            .and_then(|command| acp_agent(&command))
            .map_or(Self::Other(AgentSoftware::Acp), |agent| {
                Self::of_agent(agent, true)
            })
    }

    fn of_agent(software: AgentSoftware, over_acp: bool) -> Self {
        match software {
            AgentSoftware::Claude if over_acp => Self::ClaudeCodeAcp,
            AgentSoftware::Claude => Self::ClaudeCode,
            AgentSoftware::Codex => Self::Codex,
            AgentSoftware::AntiGravity => Self::Agy,
            AgentSoftware::Goose => Self::Goose,
            AgentSoftware::Opencode => Self::Opencode,
            other => Self::Other(other),
        }
    }

    /// Its mechanisms, most preferred first.
    pub fn declared(self) -> &'static [Mechanism] {
        match self {
            // Session-file seeding and the proxy-fed baseline are equal on
            // tokens; the table names session-file seeding first.
            Self::ClaudeCode => &[ReconstructFromSeed, ProxyFed, NativeFork, SpawnPerEvent],
            Self::ClaudeCodeAcp => &[ProxyFed, NativeFork, SpawnPerEvent],
            Self::Codex | Self::Goose | Self::Opencode => &[NativeFork, SpawnPerEvent],
            // Recommended on Claude, and named first on Gemini, where rewind
            // measured about 6% cheaper: a ForkConversation fork allows
            // concurrent forks, a rewind one event at a time.
            Self::Agy => &[ForkConversationNormalized, Rewind, SpawnPerEvent],
            Self::Other(_) => &[SpawnPerEvent],
        }
    }
}

impl std::fmt::Display for ManagerAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ClaudeCode => f.write_str("Claude Code"),
            Self::ClaudeCodeAcp => f.write_str("claude-code-acp"),
            Self::Codex => f.write_str("Codex"),
            Self::Agy => f.write_str("agy"),
            Self::Goose => f.write_str("goose"),
            Self::Opencode => f.write_str("opencode"),
            Self::Other(software) => write!(f, "{software}"),
        }
    }
}
