// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A context compaction an agent performed, as Agent Harbor records it
//! (Enabled Practices EP16).
//!
//! `specs/Persistent-Agents.md` § "Bounding an Accumulating Agent:
//! Compaction" is the governing spec: an accumulating persistent agent
//! compacts, with instructions, when its context reaches a token budget. The
//! substrate triggers the compaction per agent and observes it; every
//! compaction it observes — the ones it triggered (`manual`) and the ones the
//! agent started itself at its own threshold (`auto`) — is recorded as one
//! session event of kind [`COMPACTION_SESSION_EVENT_KIND`] carrying a
//! [`CompactionRecord`].

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The `session_events.kind` a compaction is recorded under.
pub const COMPACTION_SESSION_EVENT_KIND: &str = "compaction";

/// Who started a compaction.
///
/// The agents' own hook payloads use the same two words (Claude Code and
/// Codex `PreCompact.trigger`, Gemini CLI `PreCompress.trigger`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionTrigger {
    /// Requested: the substrate (or a user) asked for it.
    Manual,
    /// The agent started it itself, at its own context threshold.
    Auto,
}

impl CompactionTrigger {
    /// Parse the agents' own spelling (`"manual"` / `"auto"`).
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "manual" => Some(Self::Manual),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    /// The stable spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Auto => "auto",
        }
    }
}

/// One observed compaction, with its start and end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionRecord {
    /// The agent that compacted (`ah_core::AgentType`'s snake-case name, e.g.
    /// `claude_code`).
    pub agent: String,
    /// Who started it.
    pub trigger: CompactionTrigger,
    /// The instructions the compaction carried, as the agent reported them
    /// (Claude Code's `custom_instructions`) or as the substrate configured
    /// them where the agent reads them (Codex's `compact_prompt`, local
    /// compaction only). `None` when the compaction carried none — an `auto`
    /// compaction of an agent whose instructions are per call, every Gemini
    /// CLI compaction, and every remote compaction.
    pub instructions: Option<String>,
    /// When the agent reported the compaction starting.
    pub started_at: DateTime<Utc>,
    /// When the agent reported it complete.
    pub ended_at: DateTime<Utc>,
    /// The session's context, in prompt tokens (uncached input plus cache
    /// reads and writes), on the last provider request before the compaction,
    /// from the typed usage the proxy records (EP14). `None` when no such
    /// request was observed.
    pub context_tokens_before: Option<u64>,
    /// The same, on the first provider request after the compaction: the
    /// compacted context. `None` until the agent's next request.
    pub context_tokens_after: Option<u64>,
    /// The compaction ran at the provider (Codex with a remote-compaction
    /// provider), which does not read the substrate's instructions.
    #[serde(default)]
    pub remote: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_round_trips_the_agents_spelling() {
        for trigger in [CompactionTrigger::Manual, CompactionTrigger::Auto] {
            assert_eq!(CompactionTrigger::parse(trigger.as_str()), Some(trigger));
            assert_eq!(
                serde_json::to_string(&trigger).unwrap(),
                format!("\"{}\"", trigger.as_str())
            );
        }
        assert_eq!(CompactionTrigger::parse("forced"), None);
    }

    #[test]
    fn a_record_without_remote_reads_as_local() {
        let json = r#"{"agent":"codex","trigger":"auto","instructions":null,
            "started_at":"2026-10-13T00:00:00Z","ended_at":"2026-10-13T00:00:01Z",
            "context_tokens_before":50000,"context_tokens_after":null}"#;
        let record: CompactionRecord = serde_json::from_str(json).unwrap();
        assert!(!record.remote);
        assert_eq!(record.trigger, CompactionTrigger::Auto);
        assert_eq!(record.context_tokens_before, Some(50000));
    }
}
