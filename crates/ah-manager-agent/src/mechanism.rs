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

use ah_domain_types::AgentSoftware;

use Mechanism::{
    ForkConversationNormalized, NativeFork, ProxyFed, ReconstructFromSeed, Rewind, SpawnPerEvent,
};

/// A way of making a Manager session that holds the seed (§ How a Manager
/// Session Is Made, options A to E and technique G).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mechanism {
    /// A: a fresh session per event, given the whole seed as its prompt.
    SpawnPerEvent,
    /// B: a native fork of a seed session, as a process or over the agent's
    /// control protocol.
    NativeFork,
    /// C-seed: a session reconstructed in the agent's own session format
    /// from a preamble-only baseline, then resumed.
    ReconstructFromSeed,
    /// D: an agent-RPC fork (agy's `ForkConversation`), with the proxy's
    /// prefix normalization (G).
    ForkConversationNormalized,
    /// D: an agent-RPC rewind of the baseline (agy's
    /// `RevertToCascadeStep`), one event at a time.
    Rewind,
    /// E: a baseline whose feed turns the LLM proxy answers, forked per
    /// event.
    ProxyFed,
}

impl Mechanism {
    /// The spec's name for it.
    pub fn name(self) -> &'static str {
        match self {
            Self::SpawnPerEvent => "A (spawn per event)",
            Self::NativeFork => "B (native fork)",
            Self::ReconstructFromSeed => "C-seed (reconstruction)",
            Self::ForkConversationNormalized => "D (ForkConversation) with G",
            Self::Rewind => "D (rewind)",
            Self::ProxyFed => "E (proxy-fed baseline)",
        }
    }
}

impl std::fmt::Display for Mechanism {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// An agent as the per-agent table tells agents apart: Claude Code apart
/// from claude-code-acp, and agy by its model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagerAgent {
    /// Claude Code, launched directly.
    ClaudeCode,
    /// Claude Code over ACP (claude-code-acp).
    ClaudeCodeAcp,
    /// Codex.
    Codex,
    /// agy on a Gemini model.
    AgyGemini,
    /// agy on a Claude model.
    AgyClaude,
    /// goose.
    Goose,
    /// opencode.
    Opencode,
    /// An agent the table does not list.
    Other(AgentSoftware),
}

impl ManagerAgent {
    /// The table's row for `software` on `model`, launched over ACP when
    /// `acp` is set.
    pub fn of(software: AgentSoftware, model: &str, acp: bool) -> Self {
        match software {
            AgentSoftware::Claude if acp => Self::ClaudeCodeAcp,
            AgentSoftware::Claude => Self::ClaudeCode,
            AgentSoftware::Codex => Self::Codex,
            // agy names its Claude models `claude-…`; anything else, its
            // default included, is Gemini.
            AgentSoftware::AntiGravity if model.to_ascii_lowercase().starts_with("claude") => {
                Self::AgyClaude
            }
            AgentSoftware::AntiGravity => Self::AgyGemini,
            AgentSoftware::Goose => Self::Goose,
            AgentSoftware::Opencode => Self::Opencode,
            other => Self::Other(other),
        }
    }

    /// Its mechanisms, most preferred first.
    pub fn declared(self) -> &'static [Mechanism] {
        match self {
            // C-seed and E are equal on tokens; the table names C-seed first.
            Self::ClaudeCode => &[ReconstructFromSeed, ProxyFed, NativeFork, SpawnPerEvent],
            Self::ClaudeCodeAcp => &[ProxyFed, NativeFork, SpawnPerEvent],
            Self::Codex | Self::Goose | Self::Opencode => &[NativeFork, SpawnPerEvent],
            Self::AgyGemini | Self::AgyClaude => {
                &[ForkConversationNormalized, Rewind, SpawnPerEvent]
            }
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
            Self::AgyGemini => f.write_str("agy on Gemini"),
            Self::AgyClaude => f.write_str("agy on Claude"),
            Self::Goose => f.write_str("goose"),
            Self::Opencode => f.write_str("opencode"),
            Self::Other(software) => write!(f, "{software}"),
        }
    }
}
