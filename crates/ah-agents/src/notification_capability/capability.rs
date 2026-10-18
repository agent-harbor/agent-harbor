// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The notification capability of each agent, pinned to the agent versions
//! it was verified against.
//!
//! [`notification_capability`] answers, for an agent at a reported version:
//! which delivery tier of `specs/Agent-Notification-Channel.md` § "Tiers" the
//! session can use, and why. It follows the version-pinning discipline of
//! [`crate::agent_compaction::capability`] and of
//! `specs/3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md`: a
//! claim about a third-party agent's behaviour holds for the versions it was
//! checked against, and **a version outside that range degrades** — the tier
//! is not used and the session falls back — rather than assuming the claim
//! still holds. Failing closed costs a missed notification; failing open would
//! install a hook whose output contract was never confirmed for that version,
//! which at best is ignored and at worst is parsed as something else (Codex
//! rejects the whole hook output on one unknown field; Gemini CLI treats
//! unparseable output as a `systemMessage` or a block decision).
//!
//! ## What this record holds
//!
//! - The `native-hook` tier ([`HookTier`], milestone M4): the hook contract
//!   Agent Harbor installs into the agent, per [`VERIFIED_VERSIONS`].
//! - The `native-stream` tier ([`StreamTier`], milestone M9): the agent
//!   harness's **background stream-watching tool** — a tool the model calls
//!   to start a long-running command whose stdout lines reach the
//!   conversation *as they arrive* while the agent keeps working — per
//!   [`VERIFIED_STREAM_WATCH_TOOLS`]. It is what the LLM API proxy's
//!   first-response monitor bootstrap calls `ah agent monitor` under
//!   (`specs/Agent-Notification-Channel.md` § "Proxy first-response monitor
//!   bootstrap"), and each verified row also records **whether the agent can
//!   receive and act on that output while a foreground command is in
//!   flight** — the fact `[anti_halting.process_timeouts] mode = "auto"`
//!   resolves against (`specs/Agent-Anti-Halting.md` § "Process Timeout
//!   Delivery and Periodic Backoff").
//!   [`NotificationCapability::delivery_tier`] prefers it ahead of
//!   `native-hook`.
//!
//! A background facility qualifies only when its output reaches the model
//! as it arrives. Most harnesses have a "run in the background" switch that
//! notifies only when the command **exits**, or not at all, leaving interim
//! output to polling — useless for a session-length channel whose healthy
//! state is silence. [`UNQUALIFIED_STREAM_WATCH_TOOLS`] records each surveyed
//! facility that fails that test and why, so a reader of the degradation log
//! sees the reason rather than "unknown".
//!
//! Agents are keyed by [`AgentType`]'s snake-case name, the same key
//! [`crate::agent_compaction::capability::agent_key`] produces, so the two
//! records agree about which agent a row describes.

use std::fmt;

use serde::{Deserialize, Serialize};

use ah_core::AgentType;
use ah_domain_types::agent_version::{check_version_in_range, parse_agent_version};
use ah_domain_types::monitor_bootstrap::{
    DeferredToolAnnouncement, HarnessConversation, StreamWatchToolContract,
};

use super::hook::HookFormat;

/// The key Cline is recorded under. Cline has no [`AgentType`] variant (Agent
/// Harbor does not launch it); a caller names it as
/// `AgentType::Unknown("cline".into())` or through
/// [`notification_capability_for_key`].
pub const CLINE_AGENT_KEY: &str = "cline";

/// One agent's hook contract and the version range it was verified against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedHookContract {
    /// The agent key ([`AgentType`]'s snake-case name, or [`CLINE_AGENT_KEY`]).
    pub agent: &'static str,
    /// The hook contract.
    pub format: HookFormat,
    /// The lowest verified version, inclusive.
    pub first: &'static str,
    /// The highest verified version, inclusive.
    pub last: &'static str,
    /// What the claim was checked against, so a reviewer bumping the range
    /// knows what to re-check.
    pub evidence: &'static str,
}

/// The hook contracts of `specs/Agent-Notification-Channel.md` § "Survey
/// results", each with the versions it was verified against.
///
/// A range is bounded by versions that were each checked, and is only as wide
/// as the evidence: widening it is a re-verification against the new version's
/// source (the files named in [`super::hook`]'s per-agent docs), not an edit
/// of this table alone.
pub const VERIFIED_VERSIONS: &[VerifiedHookContract] = &[
    VerifiedHookContract {
        agent: "codex",
        format: HookFormat::Codex,
        first: "0.162.1",
        last: "0.162.1",
        evidence: "codex-rs hooks engine read at commit 6b991972c5 (hooks/src/schema.rs, \
                   hooks/src/events/post_tool_use.rs, user_prompt_submit.rs, \
                   core/src/hook_runtime.rs record_additional_contexts); the codex-cli 0.162.1 \
                   binary the dev shell ships carries the same `hookSpecificOutput` wire and \
                   `hooks.additional_context` fragment",
    },
    VerifiedHookContract {
        agent: "gemini",
        format: HookFormat::Gemini,
        first: "0.64.0",
        last: "0.66.0-nightly.20261013.g204db94ae",
        evidence: "packages/core/src/core/coreToolHookTriggers.ts (AfterTool additionalContext \
                   appended to the tool result inside <hook_context>) and \
                   packages/core/src/hooks/types.ts at 0.66.0-nightly.20261013 (commit \
                   21976e977); the same code is in the 0.64.0 bundle the dev shell ships",
    },
    VerifiedHookContract {
        agent: CLINE_AGENT_KEY,
        format: HookFormat::Cline,
        first: "3.0.71",
        last: "3.0.71",
        evidence: "sdk/packages/core/src/hooks/subprocess.ts (output schema), \
                   hook-file-hooks.ts (PostToolUse discovery and payload) and \
                   sdk/packages/agents/src/agent-runtime.ts (<hook_context> injection) at \
                   @cline/cli 3.0.71 (commit 23791b9323)",
    },
];

/// A background stream-watching tool as the agent declares it: which tool,
/// and which of its input fields a call fills (the owned, wire form is
/// [`StreamWatchToolContract`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamWatchTool {
    /// The tool's name in the request's `tools`.
    pub name: &'static str,
    /// The string field carrying the shell command.
    pub command_field: &'static str,
    /// The string field carrying the human-readable description.
    pub description_field: &'static str,
    /// The boolean field that keeps the watch alive for the whole session, in
    /// the versions that declare it.
    pub persistent_field: Option<&'static str>,
    /// The numeric deadline field, in milliseconds.
    pub deadline_field: Option<&'static str>,
    /// The longest deadline the contract was verified to accept.
    pub deadline_max_ms: u64,
}

impl StreamWatchTool {
    /// The wire form handed to the LLM API proxy.
    pub fn contract(&self) -> StreamWatchToolContract {
        StreamWatchToolContract {
            name: self.name.to_string(),
            command_field: self.command_field.to_string(),
            description_field: self.description_field.to_string(),
            persistent_field: self.persistent_field.map(str::to_string),
            deadline_field: self.deadline_field.map(str::to_string),
            deadline_max_ms: self.deadline_max_ms,
        }
    }
}

/// How the harness announces the tool when it defers it behind tool search
/// (the static form of [`DeferredToolAnnouncement`]).
///
/// A row that carries one claims, for its whole verified range, that the
/// harness runs a call of the **announced but not loaded** tool when the input
/// validates against the tool's own schema, and that the input the contract
/// fills (`command`, `description`, `persistent: true`, `timeout_ms` at
/// [`StreamWatchTool::deadline_max_ms`]) validates against every schema
/// variant the range has — so the proxy may synthesize the call without the
/// schema in the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeferredToolRecord {
    /// The harness's tool-search tool, declared whenever deferral is on.
    pub search_tool: &'static str,
    /// The text that opens the list of deferred tool names.
    pub heading: &'static str,
}

impl DeferredToolRecord {
    /// The wire form handed to the LLM API proxy.
    pub fn announcement(&self) -> DeferredToolAnnouncement {
        DeferredToolAnnouncement {
            search_tool: self.search_tool.to_string(),
            heading: self.heading.to_string(),
        }
    }
}

/// How the harness's requests name the conversation they belong to (the
/// static form of [`HarnessConversation`]): which header carries the
/// conversation id, and which header only a sub-agent's request carries.
///
/// A row that carries one also claims that the launcher can **pin** the
/// conversation id at launch (Claude Code: `--session-id <uuid>`), so the proxy
/// knows the session's own conversation before its first request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConversationRecord {
    /// The request header carrying the conversation id, lower case.
    pub session_header: &'static str,
    /// The request header set only on a sub-agent's requests, lower case.
    pub subagent_header: &'static str,
}

impl ConversationRecord {
    /// The wire form handed to the LLM API proxy, with no id pinned yet.
    pub fn conversation(&self) -> HarnessConversation {
        HarnessConversation {
            session_header: self.session_header.to_string(),
            subagent_header: self.subagent_header.to_string(),
            pinned_id: None,
        }
    }
}

/// One agent's background stream-watching tool and the version range it was
/// verified against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedStreamWatchContract {
    /// The agent key ([`AgentType`]'s snake-case name).
    pub agent: &'static str,
    /// The tool.
    pub tool: StreamWatchTool,
    /// The `User-Agent` product token naming the agent and its version on its
    /// LLM requests, which the proxy re-checks per request.
    pub user_agent_product: &'static str,
    /// The lowest verified version, inclusive.
    pub first: &'static str,
    /// The highest verified version, inclusive.
    pub last: &'static str,
    /// Whether the agent receives and can act on the tool's output **while a
    /// foreground command is in flight**. `false` means output that arrives
    /// during a foreground tool call waits until that call returns.
    pub acts_during_foreground_command: bool,
    /// How the harness announces the tool when it defers it behind tool
    /// search, if it ever does.
    pub deferral: Option<DeferredToolRecord>,
    /// How the harness's requests name their conversation, if they do.
    pub conversation: Option<ConversationRecord>,
    /// The tool the harness checks the stream-watching command's permission
    /// against, when it applies a shell tool's permission rules to it: the
    /// launch then allows exactly the bootstrapped command under that tool's
    /// rules (Claude Code: an exact `Bash(<command>)` allow rule).
    pub permission_tool: Option<&'static str>,
    /// What the claim was checked against.
    pub evidence: &'static str,
}

/// The background stream-watching tools that qualify for the `native-stream`
/// tier, each with the versions it was verified against.
///
/// Claude Code's `Monitor` is the only surveyed facility whose output reaches
/// the model line by line as it arrives. It is gated server-side
/// (`tengu_amber_sentinel`), so a verified version does not guarantee the tool
/// is offered: the proxy synthesizes the call only when the request offers it —
/// declared in `tools` (with a schema the contract fills, also when marked
/// `defer_loading` after the model loaded it), or announced in the deferred-tool
/// list when tool search defers it ([`DeferredToolRecord`]).
pub const VERIFIED_STREAM_WATCH_TOOLS: &[VerifiedStreamWatchContract] =
    &[VerifiedStreamWatchContract {
        agent: "claude_code",
        tool: StreamWatchTool {
            name: "Monitor",
            command_field: "command",
            description_field: "description",
            persistent_field: Some("persistent"),
            deadline_field: Some("timeout_ms"),
            deadline_max_ms: 3_600_000,
        },
        user_agent_product: "claude-cli",
        first: "2.1.140",
        last: "2.1.300",
        acts_during_foreground_command: false,
        deferral: Some(DeferredToolRecord {
            search_tool: "ToolSearch",
            heading: "The following deferred tools are now available via ToolSearch.",
        }),
        conversation: Some(ConversationRecord {
            session_header: "x-claude-code-session-id",
            subagent_header: "x-claude-code-agent-id",
        }),
        permission_tool: Some("Bash"),
        evidence: "the Monitor tool module of the claude-code 2.1.272 binary the dev shell pins \
                   (nix/agent-versions.nix claude-code-default), read from its embedded JS: \
                   name \"Monitor\"; input `description` (string, required), `command` \
                   (string: \"Each stdout line is an event; exit ends the watch.\"), \
                   `timeout_ms` (number, 1000..=3600000, default 300000, required in the \
                   emitted JSON schema because it has a default) and, when the \
                   tengu_breezy_crescent flag is off, `persistent` (boolean: \"Run for the \
                   lifetime of the session\"); each stdout line (200 ms batches) is queued \
                   as a <task-notification> with priority \"next\", folded into the \
                   conversation after the current tool batch (PostToolBatch) or at turn \
                   start, or starting a turn when idle — only priority \"now\" interrupts a \
                   turn, so output arriving during a foreground tool call waits for it (also \
                   read at 2.1.300); the five contract strings are present in every \
                   claude-code build 2.1.140..=2.1.300 in the Nix store (115 builds scanned). \
                   Deferral: the tool is `shouldDefer: true`, so with tool search on it is \
                   left out of `tools` until loaded and its name is listed after \"The \
                   following deferred tools are now available via ToolSearch.\" in a \
                   conversation text block; runToolUse finds a tool_use's tool in the whole \
                   tool pool and validates the input with the tool's own zod schema, and \
                   deferral only appends \"This tool's schema was not sent to the API\" \
                   when that validation fails; the session-length variant is a strict \
                   object, the bounded variant (tengu_breezy_crescent, default on) a plain \
                   one that strips `persistent`, so {command, description, persistent: true, \
                   timeout_ms: 3600000} validates in both — observed by running the real \
                   binaries offline against a fake provider with tool search on (Monitor \
                   absent from `tools`, only announced) and off: 2.1.272 and 2.1.300 in both \
                   variants (\"Monitor started (task …, expires in 10m …)\" and \"(task …, \
                   persistent — runs until TaskStop or session end)\"), 2.1.140, 2.1.200 and \
                   2.1.240, which have only the session-length schema, likewise; the \
                   heading and the hint strings are in all 115 builds. Permission: \
                   checkPermissions runs the Bash permission checker on `command`, so in \
                   the default mode the call is denied (\"This command requires approval\" \
                   under --print) unless a Bash rule allows it; an exact \
                   `Bash(<command>)` allow rule in settings admits it (rule content escaped \
                   with `\\` `\\(` `\\)`), a `Monitor(<command>)` rule does not, and \
                   --allowedTools splits a rule at a `)` inside its content — observed with \
                   the real 2.1.140, 2.1.200, 2.1.272 and 2.1.300 binaries. Conversation: \
                   every request carries \
                   X-Claude-Code-Session-Id (the process session id, which --session-id \
                   pins) and the same id in metadata.user_id; an Agent/Task sub-agent's \
                   request adds x-claude-code-agent-id; a nested claude process mints its \
                   own session id — observed with the real 2.1.272 binary; both header \
                   names and --session-id are in all 115 builds",
    }];

/// Surveyed background facilities that do **not** qualify for the
/// `native-stream` tier, with why — the reason a degraded session logs.
pub const UNQUALIFIED_STREAM_WATCH_TOOLS: &[(&str, &str)] = &[
    (
        "codex",
        "Codex (0.154.0, codex-rs at 6b991972) has no stream-watching tool: unified exec \
         streams background output to the UI only (core/src/unified_exec/async_watcher.rs), \
         and the model sees it only by polling write_stdin",
    ),
    (
        "gemini",
        "Gemini CLI (v0.59.0) run_shell_command is_background output is read only by polling \
         read_background_output; completion is injected only under the opt-in \
         tools.shell.backgroundCompletionBehavior setting (packages/core/src/tools/shell.ts, \
         shellBackgroundTools.ts)",
    ),
    (
        "qwen",
        "Qwen Code's monitor tool (0.23.4, packages/core/src/tools/monitor.ts) stops after at \
         most 600000 ms of silence (idle_timeout_ms), so it cannot carry a session-length \
         monitor whose healthy state is silence, and it turns stderr into events as well",
    ),
    (
        "opencode",
        "opencode (1.18.x) bash takes command, timeout and workdir only; there is no \
         background tool",
    ),
    (
        "copilot",
        "Copilot CLI (1.0.78) bash mode \"async\" notifies only on completion; interim output \
         is read by polling read_bash",
    ),
];

/// The delivery tiers of `specs/Agent-Notification-Channel.md` § "Tiers", in
/// the order the spec lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationTier {
    /// The agent tails `ah agent monitor` continuously.
    NativeStream,
    /// An Agent-Harbor-installed hook drains the queue at the agent's next
    /// tool call or model step.
    NativeHook,
    /// A typed agent API injects immediately into a running turn.
    InjectMidTurn,
    /// The Active Proxy adds a note to the next upstream response.
    ProxyInject,
    /// Agent Harbor's TUI automation types at the agent's next turn boundary.
    InjectNextTurn,
    /// Not delivered to the agent; human sinks only.
    None,
}

impl NotificationTier {
    /// The spec's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NativeStream => "native-stream",
            Self::NativeHook => "native-hook",
            Self::InjectMidTurn => "inject-mid-turn",
            Self::ProxyInject => "proxy-inject",
            Self::InjectNextTurn => "inject-next-turn",
            Self::None => "none",
        }
    }
}

impl fmt::Display for NotificationTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether, and how, the `native-hook` tier applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HookTier {
    /// The agent's reported version is inside the verified range: the hook is
    /// installed and drains the queue in `format`.
    Verified {
        /// The contract the hook speaks.
        format: HookFormat,
        /// The verified range, inclusive.
        verified_first: String,
        /// The verified range, inclusive.
        verified_last: String,
    },
    /// The agent has a known hook contract, but the reported version is not
    /// one it was verified for (outside the range, unparseable, or not
    /// reported at all). The hook is **not** installed.
    Unverified {
        /// The contract that was verified for other versions.
        format: HookFormat,
        /// What the agent reported, verbatim.
        reported_version: Option<String>,
        /// The verified range, inclusive.
        verified_first: String,
        /// The verified range, inclusive.
        verified_last: String,
        /// Why the reported version does not qualify.
        reason: String,
    },
    /// No hook contract is known for this agent.
    Absent,
}

/// Whether, and how, the `native-stream` tier applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamTier {
    /// The agent's reported version is inside the verified range of its
    /// background stream-watching tool.
    Verified {
        /// The tool, in the form the proxy is handed.
        tool: StreamWatchToolContract,
        /// The `User-Agent` product token naming the agent.
        user_agent_product: String,
        /// The verified range, inclusive.
        verified_first: String,
        /// The verified range, inclusive.
        verified_last: String,
        /// Whether output reaches the agent while a foreground command runs.
        acts_during_foreground_command: bool,
        /// How the harness announces the tool when it defers it. Boxed, as
        /// is `conversation`, to keep this variant near the others' size.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deferral: Option<Box<DeferredToolAnnouncement>>,
        /// How the harness's requests name their conversation (no id pinned).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation: Option<Box<HarnessConversation>>,
        /// The shell tool whose permission rules the harness applies to the
        /// stream-watching command, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_tool: Option<String>,
    },
    /// The agent has a verified tool contract, but the reported version is
    /// not one it was verified for. The tier is **not** used.
    Unverified {
        /// The tool verified for other versions.
        tool: String,
        /// What the agent reported, verbatim.
        reported_version: Option<String>,
        /// The verified range, inclusive.
        verified_first: String,
        /// The verified range, inclusive.
        verified_last: String,
        /// Why the reported version does not qualify.
        reason: String,
    },
    /// No qualifying tool is known for this agent.
    Absent {
        /// Why: the surveyed facility that does not qualify, or that none
        /// was surveyed.
        reason: String,
    },
}

/// The notification capability of one agent at one reported version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationCapability {
    /// The agent key.
    pub agent: String,
    /// The version the agent reported, verbatim, if it reported one.
    pub reported_version: Option<String>,
    /// The `native-hook` tier.
    pub hook: HookTier,
    /// The `native-stream` tier.
    pub stream: StreamTier,
}

impl NotificationCapability {
    /// The hook contract to install, only when it was verified for this
    /// version.
    pub fn verified_hook(&self) -> Option<HookFormat> {
        match &self.hook {
            HookTier::Verified { format, .. } => Some(*format),
            _ => None,
        }
    }

    /// Why the hook tier is not used, for a log line; `None` when it is.
    pub fn hook_degradation(&self) -> Option<String> {
        match &self.hook {
            HookTier::Verified { .. } => None,
            HookTier::Unverified { reason, .. } => Some(reason.clone()),
            HookTier::Absent => Some(format!("no hook contract is known for {}", self.agent)),
        }
    }

    /// The background stream-watching tool, only when it was verified for
    /// this version.
    pub fn verified_stream_tool(&self) -> Option<&StreamWatchToolContract> {
        match &self.stream {
            StreamTier::Verified { tool, .. } => Some(tool),
            _ => None,
        }
    }

    /// Why the `native-stream` tier is not used, for a log line; `None` when
    /// it is.
    pub fn stream_degradation(&self) -> Option<String> {
        match &self.stream {
            StreamTier::Verified { .. } => None,
            StreamTier::Unverified { reason, .. } | StreamTier::Absent { reason } => {
                Some(reason.clone())
            }
        }
    }

    /// Whether the agent receives and can act on `ah agent monitor` output
    /// while a foreground command is in flight. `false` unless a verified
    /// stream contract says so: an agent whose tool was not verified for
    /// this version, or that has none, is assumed to be blocked by a
    /// foreground command — the safe answer for
    /// `[anti_halting.process_timeouts] mode = "auto"`, which then takes the
    /// in-band `auto_background` path rather than waiting on a notification
    /// the agent cannot read.
    pub fn acts_during_foreground_command(&self) -> bool {
        matches!(
            self.stream,
            StreamTier::Verified {
                acts_during_foreground_command: true,
                ..
            }
        )
    }

    /// What `[anti_halting.process_timeouts] mode = "auto"` resolves a
    /// foreground command's stall against
    /// (`ah_command_trace_server::anti_halting::ProcessTimeouts::resolve`):
    /// [`Self::acts_during_foreground_command`], and — for the log — the row
    /// and version it rests on, or why there is none.
    pub fn foreground_delivery(
        &self,
    ) -> ah_command_trace_server::anti_halting::ForegroundDeliveryCapability {
        let version = self.reported_version.as_deref().unwrap_or("(no version reported)");
        let basis = match &self.stream {
            StreamTier::Verified {
                tool,
                acts_during_foreground_command: true,
                ..
            } => format!(
                "{} {version}: its verified `{}` stream tool delivers output while a foreground \
                 command runs",
                self.agent, tool.name
            ),
            StreamTier::Verified { tool, .. } => format!(
                "{} {version}: output of its `{}` stream tool waits until a foreground tool call \
                 returns",
                self.agent, tool.name
            ),
            StreamTier::Unverified { reason, .. } | StreamTier::Absent { reason } => {
                format!("{reason}, so it is treated as blocked by a foreground command")
            }
        };
        ah_command_trace_server::anti_halting::ForegroundDeliveryCapability {
            acts_during_foreground_command: self.acts_during_foreground_command(),
            basis,
        }
    }

    /// The tier a session of this agent is delivered through.
    ///
    /// A verified background stream-watching tool is `native-stream` when the
    /// agent's traffic passes the LLM API proxy: the proxy's first-response
    /// bootstrap starts `ah agent monitor` under that tool. Unproxied, nothing
    /// starts the monitor for the agent, and the tier falls through to the
    /// rest of the chain.
    ///
    /// This is the tier the launch plans for, decided before any request is
    /// seen. The bootstrap itself fires only when the session's first
    /// main-loop request offers the tool — declared, or announced as deferred
    /// behind tool search — and the provider can withhold it (Claude Code's
    /// `Monitor` is gated server-side). Whether a monitor
    /// actually attached is a runtime fact: the session's presence record
    /// (`ah_notification_routing::MonitorPresence`). A reader that must not
    /// leave events undelivered should consult that rather than this answer.
    ///
    /// A verified hook is `native-hook`. Otherwise the spec's fallback
    /// applies (§ "Survey results"): `proxy-inject` when the agent's traffic
    /// passes the Active Proxy, and `none` — human sinks only — when it does
    /// not.
    pub fn delivery_tier(&self, proxied: bool) -> NotificationTier {
        if proxied && self.verified_stream_tool().is_some() {
            NotificationTier::NativeStream
        } else if self.verified_hook().is_some() {
            NotificationTier::NativeHook
        } else if proxied {
            NotificationTier::ProxyInject
        } else {
            NotificationTier::None
        }
    }
}

/// The notification capability of `agent` at `reported_version`.
pub fn notification_capability(
    agent: &AgentType,
    reported_version: Option<&str>,
) -> NotificationCapability {
    notification_capability_for_key(
        &crate::agent_compaction::capability::agent_key(agent),
        reported_version,
    )
}

/// [`notification_capability`] by agent key, for agents without an
/// [`AgentType`] variant (Cline).
pub fn notification_capability_for_key(
    agent: &str,
    reported_version: Option<&str>,
) -> NotificationCapability {
    let hook = match VERIFIED_VERSIONS.iter().find(|row| row.agent == agent) {
        None => HookTier::Absent,
        Some(row) => match qualifies(row, reported_version) {
            Ok(()) => HookTier::Verified {
                format: row.format,
                verified_first: row.first.to_string(),
                verified_last: row.last.to_string(),
            },
            Err(reason) => HookTier::Unverified {
                format: row.format,
                reported_version: reported_version.map(str::to_string),
                verified_first: row.first.to_string(),
                verified_last: row.last.to_string(),
                reason,
            },
        },
    };
    NotificationCapability {
        agent: agent.to_string(),
        reported_version: reported_version.map(str::to_string),
        hook,
        stream: stream_tier(agent, reported_version),
    }
}

/// The `native-stream` tier of `agent` at `reported_version`.
fn stream_tier(agent: &str, reported_version: Option<&str>) -> StreamTier {
    let Some(row) = VERIFIED_STREAM_WATCH_TOOLS.iter().find(|row| row.agent == agent) else {
        let reason = UNQUALIFIED_STREAM_WATCH_TOOLS
            .iter()
            .find(|(unqualified, _)| *unqualified == agent)
            .map(|(_, reason)| (*reason).to_string())
            .unwrap_or_else(|| format!("no background stream-watching tool is known for {agent}"));
        return StreamTier::Absent { reason };
    };
    match qualifies_range(
        row.agent,
        &format!("{} stream-watching tool", row.tool.name),
        row.first,
        row.last,
        reported_version,
    ) {
        Ok(()) => StreamTier::Verified {
            tool: row.tool.contract(),
            user_agent_product: row.user_agent_product.to_string(),
            verified_first: row.first.to_string(),
            verified_last: row.last.to_string(),
            acts_during_foreground_command: row.acts_during_foreground_command,
            deferral: row.deferral.as_ref().map(|record| Box::new(record.announcement())),
            conversation: row.conversation.as_ref().map(|record| Box::new(record.conversation())),
            permission_tool: row.permission_tool.map(str::to_string),
        },
        Err(reason) => StreamTier::Unverified {
            tool: row.tool.name.to_string(),
            reported_version: reported_version.map(str::to_string),
            verified_first: row.first.to_string(),
            verified_last: row.last.to_string(),
            reason,
        },
    }
}

/// Whether `reported` lies inside `row`'s verified range; the error is a
/// sentence saying why not.
fn qualifies(row: &VerifiedHookContract, reported: Option<&str>) -> Result<(), String> {
    qualifies_range(
        row.agent,
        &format!("{} hook contract", row.format.as_str()),
        row.first,
        row.last,
        reported,
    )
}

/// Whether `reported` lies inside `first..=last`, the range `contract` of
/// `agent` was verified for; the error is a sentence saying why not. Shared by
/// every version-pinned row of this record, so a hook contract and a stream
/// tool degrade for exactly the same reasons.
fn qualifies_range(
    agent: &str,
    contract: &str,
    first: &str,
    last: &str,
    reported: Option<&str>,
) -> Result<(), String> {
    let range = format!("{first}..={last}");
    let Some(raw) = reported else {
        return Err(format!(
            "{agent} reported no version, and its {contract} is verified only for {range}"
        ));
    };
    let Some(version) = parse_agent_version(raw) else {
        return Err(format!(
            "{agent} reported version {raw:?}, which is not a version this record can compare \
             against the verified range {range}"
        ));
    };
    check_version_in_range(&version, first, last)
        .map_err(|reason| format!("{agent} {reason} of its {contract}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_verified_range_parses_and_is_ordered() {
        for row in VERIFIED_VERSIONS {
            let first = parse_agent_version(row.first).expect("first parses");
            let last = parse_agent_version(row.last).expect("last parses");
            assert!(first <= last, "{}: {} > {}", row.agent, row.first, row.last);
            assert_eq!(row.format.agent_key(), row.agent);
        }
    }

    #[test]
    fn versions_are_read_out_of_version_banners() {
        assert_eq!(
            parse_agent_version("codex-cli 0.162.1"),
            Some(semver::Version::new(0, 162, 1))
        );
        assert_eq!(
            parse_agent_version("v3.0.71"),
            Some(semver::Version::new(3, 0, 71))
        );
        assert_eq!(parse_agent_version("0.64"), None);
        assert_eq!(parse_agent_version(""), None);
    }

    #[test]
    fn a_nightly_sorts_below_its_release() {
        let capability = notification_capability(&AgentType::Gemini, Some("0.66.0"));
        assert!(
            matches!(capability.hook, HookTier::Unverified { .. }),
            "0.66.0 is above the verified 0.66.0 nightly: {capability:?}"
        );
        let capability = notification_capability(&AgentType::Gemini, Some("0.65.2"));
        assert_eq!(capability.verified_hook(), Some(HookFormat::Gemini));
    }

    #[test]
    fn agents_without_a_contract_have_no_hook_tier() {
        let claude = notification_capability(&AgentType::ClaudeCode, Some("2.1.272"));
        assert_eq!(claude.hook, HookTier::Absent);
        // Claude Code has no hook contract, but its Monitor tool is the
        // `native-stream` tier once the proxy can bootstrap it (M9).
        assert_eq!(claude.delivery_tier(false), NotificationTier::None);
        assert_eq!(claude.delivery_tier(true), NotificationTier::NativeStream);
        let goose = notification_capability(&AgentType::Goose, Some("1.46.0"));
        assert_eq!(goose.hook, HookTier::Absent);
        assert_eq!(goose.delivery_tier(false), NotificationTier::None);
        assert_eq!(goose.delivery_tier(true), NotificationTier::ProxyInject);
        let cline = notification_capability(&AgentType::Unknown("cline".into()), Some("3.0.71"));
        assert_eq!(cline.verified_hook(), Some(HookFormat::Cline));
    }

    #[test]
    fn every_verified_stream_range_parses_and_is_ordered() {
        for row in VERIFIED_STREAM_WATCH_TOOLS {
            let first = parse_agent_version(row.first).expect("first parses");
            let last = parse_agent_version(row.last).expect("last parses");
            assert!(first <= last, "{}: {} > {}", row.agent, row.first, row.last);
            assert!(
                row.tool.persistent_field.is_some() || row.tool.deadline_field.is_some(),
                "{}: a stream tool the bootstrap cannot keep alive is not a session monitor",
                row.agent
            );
            assert!(
                !UNQUALIFIED_STREAM_WATCH_TOOLS.iter().any(|(agent, _)| *agent == row.agent),
                "{} is recorded both as verified and as not qualifying",
                row.agent
            );
            // The managed proxy keeps only the conversation headers it knows
            // of; a row naming another one would never be seen there.
            if let Some(conversation) = &row.conversation {
                for header in [conversation.session_header, conversation.subagent_header] {
                    assert!(
                        ah_domain_types::monitor_bootstrap::CONVERSATION_IDENTITY_HEADERS
                            .contains(&header),
                        "{}: {header} is not in CONVERSATION_IDENTITY_HEADERS",
                        row.agent
                    );
                }
            }
            if let Some(deferral) = &row.deferral {
                assert!(
                    !deferral.search_tool.is_empty() && !deferral.heading.trim().is_empty(),
                    "{}: an empty deferral contract",
                    row.agent
                );
            }
        }
    }

    #[test]
    fn a_stream_tool_degrades_outside_its_verified_range() {
        let verified =
            notification_capability(&AgentType::ClaudeCode, Some("2.1.272 (Claude Code)"));
        let tool = verified.verified_stream_tool().expect("2.1.272 is verified");
        assert_eq!(tool.name, "Monitor");
        assert_eq!(verified.stream_degradation(), None);
        assert!(!verified.acts_during_foreground_command());

        for reported in [
            Some("2.1.139"),
            Some("2.1.301"),
            Some("not a version"),
            None,
        ] {
            let degraded = notification_capability(&AgentType::ClaudeCode, reported);
            assert!(
                matches!(degraded.stream, StreamTier::Unverified { .. }),
                "{reported:?}: {degraded:?}"
            );
            assert_eq!(degraded.verified_stream_tool(), None);
            assert!(degraded.stream_degradation().is_some());
            assert_eq!(degraded.delivery_tier(true), NotificationTier::ProxyInject);
        }
    }

    /// The record's answer for `[anti_halting.process_timeouts] mode = "auto"`
    /// (Agent Notification Channel M11): Claude Code at a verified version
    /// cannot act on `ah agent monitor` output during a foreground command, so
    /// its foreground stalls resolve to `auto_background`; neither can an
    /// unverified version or an agent with no verified stream tool; a verified
    /// row that can resolves to `monitor`. Pins the record → resolution path
    /// end to end, through the production `ProcessTimeouts::resolve`.
    #[test]
    fn test_the_capability_record_selects_the_process_timeout_delivery() {
        use ah_command_trace_server::anti_halting::{
            CommandLaunch, ProcessTimeoutMode, ProcessTimeouts,
        };
        use ah_hang_diag::StallDelivery;

        let auto = ProcessTimeouts::default();
        assert_eq!(auto.mode, ProcessTimeoutMode::Auto);
        let resolve = |capability: &NotificationCapability, launch: &CommandLaunch| {
            auto.resolve(launch, &capability.foreground_delivery())
        };
        let foreground = CommandLaunch::Foreground;
        let background = CommandLaunch::Background {
            evidence: "left running".into(),
        };

        let claude = notification_capability(&AgentType::ClaudeCode, Some("2.1.272"));
        let resolved = resolve(&claude, &foreground);
        assert_eq!(resolved.delivery, StallDelivery::InBand, "{resolved:?}");
        assert_eq!(resolved.mode, ProcessTimeoutMode::AutoBackground);
        assert!(
            resolved.reason.contains("claude_code 2.1.272") && resolved.reason.contains("Monitor"),
            "{}",
            resolved.reason
        );
        assert_eq!(
            resolve(&claude, &background).delivery,
            StallDelivery::Monitor,
            "a background command never blocks the agent"
        );

        for (agent, version) in [
            (AgentType::ClaudeCode, Some("2.1.139")),
            (AgentType::ClaudeCode, None),
            (AgentType::Codex, Some("0.162.1")),
            (AgentType::Unknown("frobnicator".into()), None),
        ] {
            let capability = notification_capability(&agent, version);
            let resolved = resolve(&capability, &foreground);
            assert_eq!(
                resolved.delivery,
                StallDelivery::InBand,
                "{agent:?} {version:?}: no verified stream tool — treated like Claude Code: {}",
                resolved.reason
            );
        }

        // A verified row that acts during a foreground command (none is
        // recorded yet) is delivered on the queue.
        let mut acting = claude.clone();
        if let StreamTier::Verified {
            acts_during_foreground_command,
            ..
        } = &mut acting.stream
        {
            *acts_during_foreground_command = true;
        }
        let resolved = resolve(&acting, &foreground);
        assert_eq!(resolved.delivery, StallDelivery::Monitor, "{resolved:?}");
        assert!(resolved.reason.contains("delivers output while a foreground command runs"));
    }

    #[test]
    fn surveyed_facilities_that_do_not_qualify_say_why() {
        let codex = notification_capability(&AgentType::Codex, Some("0.162.1"));
        assert!(matches!(codex.stream, StreamTier::Absent { .. }));
        assert!(
            codex.stream_degradation().is_some_and(|reason| reason.contains("polling")),
            "{codex:?}"
        );
        // The hook tier still applies where the stream tier does not.
        assert_eq!(codex.delivery_tier(true), NotificationTier::NativeHook);
        let unknown = notification_capability(&AgentType::Unknown("frobnicator".into()), None);
        assert_eq!(
            unknown.stream_degradation().as_deref(),
            Some("no background stream-watching tool is known for frobnicator")
        );
    }
}
