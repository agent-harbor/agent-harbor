// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Triggering and observing an agent's **context compaction** (Enabled
//! Practices EP16).
//!
//! An accumulating persistent agent is bounded by compacting, with
//! instructions, whenever its context reaches a token budget
//! (`specs/Persistent-Agents.md` § "Bounding an Accumulating Agent:
//! Compaction"). Compaction is a client-side operation on the client's own
//! context: the proxy cannot cause one, and no surveyed agent offers it to its
//! model as a tool. So the substrate triggers it per agent, and observes it per
//! agent, and that is what this module provides:
//!
//! | Agent       | Trigger ([`trigger`])                                         | Instructions                         | Observer ([`observer`])                                |
//! | ----------- | ------------------------------------------------------------- | ------------------------------------ | ------------------------------------------------------ |
//! | Claude Code | `/compact <instructions>` typed into the session's pty        | per call, the command's argument     | `PreCompact` / `PostCompact` hooks                     |
//! | Codex       | `/compact` in the pty, or app-server `thread/compact/start`   | at launch, `compact_prompt` (local only) | `PreCompact` / `PostCompact` hooks; `contextCompaction` item |
//! | Gemini CLI  | `/compress` typed into the session's pty                      | none                                 | `PreCompress` hook (start); the TUI's compression notice (end) |
//!
//! - [`capability`] is the per-agent, per-provider record of the table — what
//!   triggers a compaction, whether the instructions are carried, what observes
//!   it — and the creation-time refusal of an agent that cannot host a
//!   budgeted accumulating agent.
//! - [`launch`] is what an agent must be launched with for the substrate to
//!   observe its compactions (hook settings writing to an observer log) and,
//!   for Codex, to carry the instructions (`compact_prompt`).
//! - [`trigger`] turns "compact with these instructions" into the keystrokes
//!   for the session's pty, and drives them through any
//!   [`ah_running_agent::RunningAgent`].
//! - [`observer`] reads what the agent reports (hook payloads, the Gemini
//!   CLI's screen, Codex app-server items), pairs each start with its end, and
//!   produces one [`CompactionRecord`] per compaction, with the context tokens
//!   before and after from EP14's typed usage
//!   ([`observer::attach_context_tokens`]); `ah_local_db::compaction_events`
//!   records it as a session event.
//!
//! The rows were established against the versions the dev shell pins
//! ([`capability::VERIFIED_VERSIONS`]) by the `agent_compaction` end-to-end
//! tests (real agent binaries against the scenario LLM mock).

pub mod capability;
pub mod launch;
pub mod observer;
pub mod trigger;

pub use ah_domain_types::compaction::{
    COMPACTION_SESSION_EVENT_KIND, CompactionRecord, CompactionTrigger,
};
pub use capability::{
    CompactionCapability, CompactionObserverMechanism, CompactionProvider, CompactionRefusal,
    CompactionTriggerMechanism, InstructionCarriage, MissingCompactionCapability,
    compaction_capability,
};
pub use launch::CompactionLaunch;
pub use observer::{CompactionObserver, CompactionSignal, HookLogTailer, ScreenSignalScanner};
pub use trigger::{CompactionTriggerError, compaction_command, trigger_compaction};
