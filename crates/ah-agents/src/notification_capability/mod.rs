// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How each agent can be **told** about an Agent Harbor notification while it
//! works (`specs/Agent-Notification-Channel.md` § "Per-agent support").
//!
//! The substrate primitive is a per-session queue
//! (`ah_notification_routing::AgentEventQueue`); what differs per agent is
//! *who drains it* and *when*. This module is the per-agent record of that:
//!
//! - [`capability`] — the version-pinned [`NotificationCapability`] of an
//!   agent, following [`crate::agent_compaction::capability`]: which delivery
//!   tier it reaches, and against which agent versions that claim was
//!   verified. A reported version outside the verified range **degrades**
//!   (the tier is not used and the session falls back) rather than assuming
//!   the contract holds.
//! - [`stream`] — the `native-stream` tier (milestone M9): the agent's
//!   background stream-watching tool, the bound `ah agent notifications` command,
//!   and the [`MonitorBootstrapSpec`](ah_domain_types::monitor_bootstrap::MonitorBootstrapSpec)
//!   the launcher hands the LLM API proxy so it can start the monitor under
//!   that tool on the session's first request.
//! - [`hook`] — the `native-hook` tier (milestone M4): the per-agent hook
//!   contracts for Codex (`additionalContext`), Gemini CLI (`AfterTool`
//!   output appended to the tool result) and Cline (`hook_context`), how the
//!   hook that drains the queue is installed into each agent's configuration,
//!   and how drained events are rendered into each agent's context format
//!   with the `trust` label kept visible.
//!
//! Delivery through a hook happens at the agent's **next tool call or model
//! step** — the moment the agent runs its hook — never at the instant an event
//! is produced.
//!
//! The capability record also holds the **TUI-injection** contract
//! (milestone M6, [`VERIFIED_TUI_INJECTION`]): for a session whose traffic
//! passes no proxy, Agent Harbor's recorder types the queued events into the
//! agent's input — at the next prompt boundary, or, for Codex, into the
//! running turn through its `turn/steer` path. That is next-turn delivery for
//! every agent but Codex, and the record does not claim otherwise.

pub mod capability;
pub mod hook;
pub mod stream;
pub mod tui;

pub use capability::{
    CLINE_AGENT_KEY, ConversationRecord, DeferredToolRecord, HookTier, NotificationCapability,
    NotificationTier, StreamTier, StreamWatchTool, TuiTier, TuiTurnSignal,
    UNQUALIFIED_STREAM_WATCH_TOOLS, UNQUALIFIED_TUI_INJECTION, VERIFIED_STREAM_WATCH_TOOLS,
    VERIFIED_TUI_INJECTION, VERIFIED_VERSIONS, VerifiedHookContract, VerifiedStreamWatchContract,
    VerifiedTuiInjection, notification_capability, notification_capability_for_key,
    tui_injection_row,
};
pub use hook::{
    BOUND_DATABASE_ENV, BOUND_ENDPOINT_ENV, BOUND_SESSION_ENV, BOUND_TENANT_ENV, HOOK_READER,
    HookBinding, HookFormat, HookInvocation, HookNotice, InvalidHookBinding,
    MAX_EVENTS_PER_DELIVERY, NOOP_OUTPUT, NoticeTrust, NotificationHookLaunch,
    UnsupportedHookEvent,
};
pub use stream::{
    MonitorBootstrapLaunch, monitor_bootstrap_spec, monitor_command, permission_allow_rule,
};
pub use tui::{
    GEMINI_RECORDER_SOCKET_ENV, TurnEdge, TurnHookFormat, TurnHookLaunch, install_turn_hooks,
};
