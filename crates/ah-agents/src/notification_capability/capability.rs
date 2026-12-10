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
//!   first-response monitor bootstrap calls `ah agent notifications` under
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
use ah_domain_types::tui_inject::InjectionBoundary;

use super::hook::HookFormat;
use super::tui::TurnHookFormat;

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
    /// launch then allows the bootstrapped command, alone or with further
    /// arguments, under that tool's rules (Claude Code: a `Bash(<command>:*)`
    /// prefix allow rule).
    pub permission_tool: Option<&'static str>,
    /// What the claim was checked against.
    pub evidence: &'static str,
}

/// The background stream-watching tools that qualify for the `native-stream`
/// tier, each with the versions it was verified against.
///
/// Claude Code's `Monitor` is the only surveyed facility whose output reaches
/// the model line by line as it arrives. Through 2.1.309 it is gated
/// server-side (`tengu_amber_sentinel`); from 2.1.310 it is enabled wherever a
/// shell is available. Either way a verified version does not guarantee the
/// tool is offered: the proxy synthesizes the call only when the request
/// offers it — declared in `tools` (with a schema the contract fills, also when marked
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
        last: "2.1.332",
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
                   names and --session-id are in all 115 builds. Extended to 2.1.312 (the \
                   pin since 2d43bf72): read from the 2.1.312 bundle, the Monitor module \
                   keeps the same input fields, defaults and two schema variants (strict \
                   session-length with `persistent`, plain bounded one that strips it; \
                   `command` optional beside the `ws` source, exactly one of them \
                   required, as in 2.1.300), the deferred-tool heading, \
                   X-Claude-Code-Session-Id, x-claude-code-agent-id (2.1.312 adds \
                   x-claude-code-parent-agent-id beside it) and --session-id; the \
                   tengu_amber_sentinel gate is gone from 2.1.310 on (isEnabled checks \
                   only that a shell is available); the contract strings are in every \
                   build 2.1.300..=2.1.312 in the Nix store (2.1.313 not installed). \
                   Observed with the real 2.1.312 binary offline against a fake provider \
                   (ah-cli monitor_bootstrap_harness \
                   test_real_claude_code_runs_the_bootstrapped_monitor): tool search on \
                   and off, the exact Bash allow rule admits the call in the default \
                   mode, the queued event reaches the model as a <task-notification>, \
                   every request carries the pinned session id; likewise with only \
                   tengu_breezy_crescent=false cached (session-length variant, \
                   tengu_amber_sentinel unset). Extended to 2.1.332 (2.1.322 is the pin since \
                   cffd334524; 2.1.332 the newest release on 2026-11-29): the Monitor module \
                   of the 2.1.322 and 2.1.332 bundles keeps the input fields, defaults, \
                   deadline bounds (1000..=3600000), the `persistent || timeout_ms <= max` \
                   refinement and both schema variants of 2.1.312, the two releases' modules \
                   differing only in minified names; the deferred-tool heading, both \
                   conversation headers, --session-id, tengu_breezy_crescent and the \
                   \"runs until TaskStop or session end\" result text are in \
                   every published linux-x64 build 2.1.312..=2.1.332 (2.1.313 and 2.1.320 \
                   were never published), each downloaded from the vendor's release \
                   manifest and checked against its sha256. 2.1.314 adds a host mode that \
                   stops every process left running a few minutes after each reply \
                   (stopsAfterReply), set only by a host that says so; the command-line \
                   Claude Code is not one. Observed with the real 2.1.322 (the dev shell's) \
                   and 2.1.332 (AH_TEST_CLAUDE) binaries offline against a fake provider \
                   (test_real_claude_code_runs_the_bootstrapped_monitor), tool search on and \
                   off, as for 2.1.312; and a real `ah claude` session on 2.1.322 was \
                   bootstrapped (milestones/harness-messages.milestones.org HMSG6)",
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

/// One agent's TUI-injection contract (milestone M6) and the version range it
/// was verified against: where in the agent's work text typed into its input
/// lands, and that the recorder can tell that moment apart.
///
/// The recorder types the session's events as a bracketed paste followed by
/// the submit key (`ah_domain_types::tui_inject`). A row claims, for its whole
/// range, three things: the agent enables bracketed-paste mode (so a
/// multi-line notice is one paste, not a sequence of submits); a carriage
/// return after the paste submits it; and the boundary is observable — for
/// [`InjectionBoundary::NextTurn`] the recorder receives the agent's turn end
/// and turn start (Claude Code's `Stop` / `UserPromptSubmit` hooks, which
/// Agent Harbor's launcher installs as `ah agent fs snapshot --activity`), for
/// [`InjectionBoundary::MidTurnSteer`] the agent submits text entered during
/// a running turn into that turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedTuiInjection {
    /// The agent key ([`AgentType`]'s snake-case name).
    pub agent: &'static str,
    /// Where an injection lands.
    pub boundary: InjectionBoundary,
    /// The lowest verified version, inclusive.
    pub first: &'static str,
    /// The highest verified version, inclusive.
    pub last: &'static str,
    /// How the recorder learns the agent's turn boundaries.
    pub hooks: TuiTurnSignal,
    /// What the claim was checked against.
    pub evidence: &'static str,
}

/// How the recorder learns a next-turn agent's turn boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiTurnSignal {
    /// Claude Code's `Stop` / `UserPromptSubmit` hooks, which its launcher
    /// installs with the snapshot hooks (`ah agent fs snapshot --activity`).
    ClaudeSnapshotHooks,
    /// Hooks the launcher installs in the agent's own format
    /// ([`super::tui::install_turn_hooks`], `ah agent turn-boundary`).
    Install(TurnHookFormat),
    /// None needed: a steering agent is typed into whenever its composer is
    /// free.
    NotNeeded,
}

/// The agents whose input Agent Harbor's recorder may type a session's events
/// into (the `inject-next-turn` and `inject-mid-turn` tiers), each with the
/// versions it was verified against.
///
/// An agent absent from this table is never typed into: without an observable
/// boundary, text typed at an unknown moment can land inside the operator's
/// composition, or answer a prompt the agent is showing.
pub const VERIFIED_TUI_INJECTION: &[VerifiedTuiInjection] = &[
    VerifiedTuiInjection {
        agent: "claude_code",
        boundary: InjectionBoundary::NextTurn,
        first: "2.1.140",
        last: "2.1.312",
        evidence: "the real claude-code 2.1.140, 2.1.200, 2.1.272 and 2.1.300 binaries enable \
                   bracketed-paste mode (ESC [ ? 2004 h) as soon as their TUI starts, observed \
                   under a PTY; the `Stop` and `UserPromptSubmit` hook events Agent Harbor's \
                   launcher installs (crates/ah-agents/src/claude.rs snapshot_hook_settings, \
                   `ah agent fs snapshot --activity awaiting-input|resumed`, which reach the \
                   recorder's IPC socket as `Activity`) are named in every claude-code build \
                   2.1.140..=2.1.300 in the Nix store (124 builds scanned); Claude Code holds \
                   text typed during a turn until that turn's tool batch returns, so the turn \
                   end the `Stop` hook reports is the boundary. Extended to 2.1.312 (the pin \
                   since 2d43bf72): both hook event names are in every build \
                   2.1.300..=2.1.312 in the Nix store (2.1.313 not installed), and the real \
                   2.1.312 and 2.1.300 binaries, each run in its TUI under a PTY offline \
                   against the llm-api-proxy scenario server with these two hooks installed, \
                   behave alike: ESC [ ? 2004 h within 0.5 s of start; a two-line bracketed \
                   paste followed by CR is one prompt (one `UserPromptSubmit` carrying both \
                   lines); text typed while a Bash call runs is queued and reaches the model \
                   only after that call returns, in the same turn (its `UserPromptSubmit` \
                   fires when it is queued, inside the running turn, as background-task \
                   notifications' do); `Stop` fires once at the turn's end, and a paste typed \
                   after it starts a new turn with `UserPromptSubmit` and ends with `Stop`",
        hooks: TuiTurnSignal::ClaudeSnapshotHooks,
    },
    VerifiedTuiInjection {
        agent: "codex",
        boundary: InjectionBoundary::MidTurnSteer,
        first: "0.154.0",
        last: "0.162.1",
        evidence: "codex-rs/tui read at every release tag rust-v0.154.0..=rust-v0.162.1: the \
                   composer's submit key returns InputResult::Submitted while a task runs \
                   (bottom_pane/chat_composer.rs `handle_submission(self.queue_submissions)`), \
                   chatwidget/input_flow.rs submits it at once (`submit_user_message`), and \
                   app/thread_routing.rs sends AppCommand::UserTurn for a thread with an \
                   active turn as `turn/steer` into that turn; tui.rs enables bracketed paste \
                   (EnableBracketedPaste), observed as ESC [ ? 2004 h from the real 0.154.0 and \
                   0.162.1 binaries under a PTY; the `turn/steer` method is in every codex \
                   build 0.137.0..=0.162.1 in the Nix store",
        hooks: TuiTurnSignal::NotNeeded,
    },
    VerifiedTuiInjection {
        agent: "gemini",
        boundary: InjectionBoundary::NextTurn,
        first: "0.40.1",
        last: "0.68.0",
        evidence: "packages/core/src/core/client.ts: `BeforeAgent` fires once per user prompt \
                   (`hasFiredBeforeAgent`), `AfterAgent` once at the end of the turn — only on \
                   the outermost call with no pending tool calls — and the TUI returns to idle \
                   only after it (`fireAfterAgentHookSafe`); identical at tags v0.35.0, v0.54.0, \
                   v0.59.0, v0.62.0, v0.64.0 and HEAD 21976e977 (v0.19–v0.23 fired AfterAgent \
                   per tool round, so they are excluded), present in the installed 0.40.1, \
                   0.43.0, 0.47.0 and 0.64.0 bundles; hooks are on by default \
                   (`hooksConfig.enabled`, v0.28.0+), load only in a trusted folder, and their \
                   environment keeps `GEMINI_CLI_` names; terminalCapabilityManager.ts always \
                   enables bracketed paste (ESC [ ? 2004 h, observed from the real 0.64.0 under \
                   a PTY); a CR within 40 ms of a paste becomes a newline (InputPrompt.tsx), so \
                   the recorder's 500 ms submit gap is required; Enter during a turn queues the \
                   text for the next turn (useMessageQueue.ts). The verified hook (0.64.0+) \
                   outranks this row. Extended to 0.68.0 (SAC-M8, 2026-12-09): the real \
                   0.68.0 in its TUI under Agent Harbor's recorder, launched with a command \
                   line as its interactive prompt against the llm-api-proxy scenario stand-in \
                   (milestones/2026-12-04-Shared-Agent-Configuration.milestones.org, SAC-M8 \
                   Verification): the first turn carried the session preamble alone, the \
                   recorder saw it end through the installed `BeforeAgent` / `AfterAgent` \
                   hooks and typed the line as a turn of its own, which Gemini CLI expanded",
        hooks: TuiTurnSignal::Install(TurnHookFormat::Gemini),
    },
    VerifiedTuiInjection {
        agent: "qwen",
        boundary: InjectionBoundary::NextTurn,
        first: "0.14.5",
        last: "0.23.4",
        evidence: "the installed qwen-code 0.14.5 and 0.23.4 bundles: Claude-style hooks \
                   (`UserPromptSubmit`, `Stop`, `StopFailure`) read from settings.json, on \
                   unless `disableAllHooks`; `Stop` fires when the model asked for no more \
                   tools and the turn was not aborted, `StopFailure` on an API error or loop \
                   (chunk-DCRVSIK6.js); the hook environment is the process environment minus \
                   Qwen's own daemon secrets (sanitizeChildEnv); `useBracketedPaste` enables \
                   bracketed paste (ESC [ ? 2004 h, observed from the real 0.23.4 under a \
                   PTY); 0.4.0 has no hooks",
        hooks: TuiTurnSignal::Install(TurnHookFormat::Qwen),
    },
    VerifiedTuiInjection {
        agent: "goose",
        boundary: InjectionBoundary::NextTurn,
        first: "1.50.1",
        last: "1.50.1",
        evidence: "goose crates/goose/src/hooks/mod.rs and agent.rs at tag v1.50.1 (hooks \
                   arrived in v1.34.0, commit 40d4b118b): `UserPromptSubmit` fires in `reply()` \
                   for every agent-visible user message and `Stop` when the reply stream \
                   finishes, before the CLI prompt returns; hooks load from \
                   `$HOME/.agents/plugins/<name>/hooks/hooks.json` with no manifest; the \
                   installed 1.50.1 binary carries `UserPromptSubmit` and `hooks.json`; the \
                   CLI does not read input during a turn, and rustyline enables bracketed paste \
                   at each prompt (ESC [ ? 2004 h observed from the real 1.50.1 under a PTY)",
        hooks: TuiTurnSignal::Install(TurnHookFormat::Goose),
    },
    VerifiedTuiInjection {
        agent: "grok",
        boundary: InjectionBoundary::NextTurn,
        first: "1.0.40",
        last: "1.0.77",
        evidence: "the hook documentation embedded in the installed grok 1.0.40, 1.0.41 and \
                   1.0.52 binaries: Claude-compatible hooks in `~/.grok/hooks/*.json`, global \
                   hooks always trusted, and the documented busy/idle recipe — \
                   `UserPromptSubmit` busy, `Stop` / `StopFailure` / `StopCancelled` idle; \
                   bracketed paste observed (ESC [ ? 2004 h) from the real 1.0.41 and 1.0.52 \
                   under a PTY; Enter during a turn queues the text by default \
                   (`follow_up_behavior = \"queue\"`). Extended to 1.0.77 (SAC-M8, \
                   2026-12-09): its embedded hook guide (docs/user-guide/10-hooks.md) keeps \
                   the same events, file location and handler fields, and the same \
                   five-registration busy/idle recipe, but global hooks now load only in a \
                   trusted folder (`~/.grok/trusted_folders.toml`); the real 1.0.77 in its TUI \
                   under Agent Harbor's recorder, launched with a command line as its \
                   interactive prompt against the llm-api-proxy scenario stand-in in a \
                   trusted workspace: its first turn carried the session preamble alone, the \
                   recorder saw it end through the installed hooks and typed the line as a \
                   turn of its own, which Grok Build expanded (milestones/\
                   2026-12-04-Shared-Agent-Configuration.milestones.org, SAC-M8 \
                   Verification). An earlier measurement that saw no typed line was held by \
                   the trust dialog's answer key, which the recorder's composer model counted \
                   as unsent text, not by a missed turn end. The builds between 1.0.52 and \
                   1.0.77 were not inspected",
        hooks: TuiTurnSignal::Install(TurnHookFormat::Grok),
    },
    VerifiedTuiInjection {
        agent: "copilot",
        boundary: InjectionBoundary::NextTurn,
        first: "1.0.40",
        last: "1.0.105",
        evidence: "the app.js the installed github-copilot-cli 1.0.40 (the dev shell's \
                   `copilot`) unpacks: hooks from `$COPILOT_HOME/hooks/**/*.json` run as \
                   `bash --norc --noprofile -c`; `userPromptSubmitted` fires at the start of \
                   `runAgenticLoop`, `agentStop` at its end after every tool call (skipped on \
                   abort, rejection or error, which leaves the session without a boundary \
                   until its next turn end); the input hook writes ESC [ ? 2004 h on mount \
                   (observed under a PTY). Extended to 1.0.105 (SAC-M8, 2026-12-09): the \
                   package the real 1.0.105 unpacks names `userPromptSubmitted` and \
                   `agentStop` (changelog.json, copilot-sdk) and writes ESC [ ? 2004 h \
                   (cli-main.js); run in its TUI under Agent Harbor's recorder with a command \
                   line as its interactive prompt, against the llm-api-proxy scenario \
                   stand-in, its first turn carried the session preamble alone, the recorder \
                   saw it end through the installed hooks and typed the line as a turn of its \
                   own, which Copilot CLI expanded (SAC-M8 Verification). The builds between \
                   1.0.40 and 1.0.105 were not inspected",
        hooks: TuiTurnSignal::Install(TurnHookFormat::Copilot),
    },
    VerifiedTuiInjection {
        agent: "cursor-cli",
        boundary: InjectionBoundary::NextTurn,
        first: "2026.01.17",
        last: "2026.11.10-731fb78",
        evidence: "the cursor-agent bundles of every installed build 2026-01-17..=2026.10.14 \
                   (190.index.js, 7000.index.js, 9494.index.js): `beforeSubmitPrompt` and \
                   `stop` hooks from `~/.cursor/hooks.json`, run in the interactive TUI, `stop` \
                   after the turn's stream with status completed / aborted / error; the prompt \
                   input writes ESC [ ? 2004 h on mount; Enter while busy queues a follow-up \
                   for after `stop` (the 2026-01-02 build has no `stop` hook). Extended to \
                   2026.11.10-731fb78 (SAC-M8, 2026-12-09): the real build in its TUI under \
                   Agent Harbor's recorder, launched with a command line as its interactive \
                   prompt against the llm-api-proxy scenario stand-in: its first turn carried \
                   the session preamble alone, the recorder saw it end through the installed \
                   hooks and typed the line as a turn of its own, which Cursor CLI expanded",
        hooks: TuiTurnSignal::Install(TurnHookFormat::Cursor),
    },
    VerifiedTuiInjection {
        agent: "anti_gravity",
        boundary: InjectionBoundary::NextTurn,
        first: "1.1.26",
        last: "1.3.5",
        evidence: "the \"Lifecycle Hooks (hooks.json)\" document embedded in the installed agy \
                   1.1.26, 1.2.2, 1.2.3 and 1.3.5 binaries: hook sets in \
                   `~/.gemini/config/hooks.json`, `Stop` when the execution loop terminates \
                   (reachable from 1.1.10 per the changelog), `PreInvocation` before every \
                   model call (it has no prompt event), handlers answering JSON on stdout; \
                   bracketed paste observed (ESC [ ? 2004 h) from the real 1.2.3 under a PTY; \
                   follow-up messages queue until the turn ends",
        hooks: TuiTurnSignal::Install(TurnHookFormat::AntiGravity),
    },
    VerifiedTuiInjection {
        agent: "open_code",
        boundary: InjectionBoundary::NextTurn,
        first: "1.1.30",
        last: "1.19.5",
        evidence: "the installed opencode 1.1.30, 1.14.31, 1.16.2, 1.17.9 and 1.19.0 binaries: \
                   `SessionStatus.set` publishes `session.status` busy / retry / idle on the \
                   plugin bus (idle when the runner finishes, also on error), plugins load \
                   from `{plugin,plugins}/*.{ts,js}` in every config directory including \
                   `$XDG_CONFIG_HOME/opencode`, and a child session has a `parentID`; the TUI \
                   emits ESC [ ? 2004 h (observed from the real 1.19.0 under a PTY); Enter \
                   while busy queues the message (\" QUEUED \"). `experimental.hook` \
                   `session_completed` is schema-only and gone from 1.14.31. Extended to 1.19.5 \
                   (SAC-M8, 2026-12-09): the real 1.19.5 in its TUI under Agent Harbor's \
                   recorder, launched with a command line as its interactive prompt against \
                   the llm-api-proxy scenario stand-in: its first turn carried the session \
                   preamble alone, the recorder saw it end through the installed plugin and \
                   typed the line as a turn of its own, which OpenCode expanded",
        hooks: TuiTurnSignal::Install(TurnHookFormat::OpenCode),
    },
];

/// Surveyed agents Agent Harbor launches whose input is **not** typed into,
/// with why — the reason a degraded session logs.
pub const UNQUALIFIED_TUI_INJECTION: &[(&str, &str)] = &[(
    "amp",
    "Amp (0.0.1782851652, 0.0.1792022479) has no shell hooks; its TypeScript plugin API has \
     `agent.start` / `agent.end`, but they could not be shown to fire in the interactive TUI \
     (`amp plugins exec … agent.end` did not call the handler, and lifecycle hooks may be \
     skipped while plugins load), and Enter during a turn steers it rather than waiting, so no \
     boundary is verified",
)];

/// The TUI-injection row of `agent`, if it has one.
pub fn tui_injection_row(agent: &str) -> Option<&'static VerifiedTuiInjection> {
    VERIFIED_TUI_INJECTION.iter().find(|row| row.agent == agent)
}

/// Whether, and how, TUI injection applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TuiTier {
    /// The agent's reported version is inside the verified range: the
    /// recorder may type events at `boundary`.
    Verified {
        /// Where an injection lands.
        boundary: InjectionBoundary,
        /// The verified range, inclusive.
        verified_first: String,
        /// The verified range, inclusive.
        verified_last: String,
    },
    /// The agent has a verified contract, but the reported version is not
    /// one it was verified for. Nothing is typed.
    Unverified {
        /// The boundary verified for other versions.
        boundary: InjectionBoundary,
        /// What the agent reported, verbatim.
        reported_version: Option<String>,
        /// The verified range, inclusive.
        verified_first: String,
        /// The verified range, inclusive.
        verified_last: String,
        /// Why the reported version does not qualify.
        reason: String,
    },
    /// No contract is known for this agent.
    Absent {
        /// Why.
        reason: String,
    },
}

/// The delivery tiers of `specs/Agent-Notification-Channel.md` § "Tiers", in
/// the order the spec lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationTier {
    /// The agent tails `ah agent notifications` continuously.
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
    /// The TUI-injection tiers (`inject-next-turn`, `inject-mid-turn`).
    pub tui: TuiTier,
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

    /// Whether the agent receives and can act on `ah agent notifications` output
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
    /// bootstrap starts `ah agent notifications` under that tool. Unproxied, nothing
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
    /// passes the Active Proxy. A session whose traffic passes no proxy is
    /// served by TUI injection when the agent's TUI contract is verified for
    /// this version — `inject-mid-turn` where the agent submits text typed
    /// during a running turn into it (Codex's `turn/steer`), `inject-next-turn`
    /// where it is held to the next prompt boundary — and `none`, human sinks
    /// only, otherwise.
    ///
    /// TUI injection types into the operator's own input surface, so it is
    /// chosen only where nothing else reaches the agent: a proxied session
    /// keeps the note, which occupies no input, and a verified hook keeps
    /// delivering at the next tool call. Each session therefore has exactly
    /// one tier that drains its queue into the agent; the shared reader
    /// positions (`ah_domain_types::tui_inject::AGENT_INJECTING_READERS`) keep
    /// a tier change between two launches of one session from repeating an
    /// event.
    pub fn delivery_tier(&self, proxied: bool) -> NotificationTier {
        if proxied && self.verified_stream_tool().is_some() {
            NotificationTier::NativeStream
        } else if self.verified_hook().is_some() {
            NotificationTier::NativeHook
        } else if proxied {
            NotificationTier::ProxyInject
        } else {
            match self.verified_tui() {
                Some(InjectionBoundary::MidTurnSteer) => NotificationTier::InjectMidTurn,
                Some(InjectionBoundary::NextTurn) => NotificationTier::InjectNextTurn,
                None => NotificationTier::None,
            }
        }
    }

    /// Where the recorder may type events into this agent, only when the
    /// agent's TUI contract was verified for this version.
    pub fn verified_tui(&self) -> Option<InjectionBoundary> {
        match &self.tui {
            TuiTier::Verified { boundary, .. } => Some(*boundary),
            _ => None,
        }
    }

    /// Why TUI injection is not used, for a log line; `None` when it is.
    pub fn tui_degradation(&self) -> Option<String> {
        match &self.tui {
            TuiTier::Verified { .. } => None,
            TuiTier::Unverified { reason, .. } | TuiTier::Absent { reason } => Some(reason.clone()),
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
        tui: tui_tier(agent, reported_version),
    }
}

/// The TUI-injection tier of `agent` at `reported_version`.
fn tui_tier(agent: &str, reported_version: Option<&str>) -> TuiTier {
    let Some(row) = tui_injection_row(agent) else {
        let reason = UNQUALIFIED_TUI_INJECTION
            .iter()
            .find(|(unqualified, _)| *unqualified == agent)
            .map(|(_, reason)| (*reason).to_string())
            .unwrap_or_else(|| {
                format!(
                    "no TUI-injection contract is verified for {agent}: Agent Harbor cannot \
                     tell when text typed into its input would land at a prompt boundary \
                     rather than inside the operator's composition or a prompt the agent shows"
                )
            });
        return TuiTier::Absent { reason };
    };
    match qualifies_range(
        row.agent,
        &format!("{} TUI-injection contract", row.boundary.tier_name()),
        row.first,
        row.last,
        reported_version,
    ) {
        Ok(()) => TuiTier::Verified {
            boundary: row.boundary,
            verified_first: row.first.to_string(),
            verified_last: row.last.to_string(),
        },
        Err(reason) => TuiTier::Unverified {
            boundary: row.boundary,
            reported_version: reported_version.map(str::to_string),
            verified_first: row.first.to_string(),
            verified_last: row.last.to_string(),
            reason,
        },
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
    #[serial_test::parallel(env)]
    fn every_verified_range_parses_and_is_ordered() {
        for row in VERIFIED_VERSIONS {
            let first = parse_agent_version(row.first).expect("first parses");
            let last = parse_agent_version(row.last).expect("last parses");
            assert!(first <= last, "{}: {} > {}", row.agent, row.first, row.last);
            assert_eq!(row.format.agent_key(), row.agent);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn agents_without_a_contract_have_no_hook_tier() {
        let claude = notification_capability(&AgentType::ClaudeCode, Some("2.1.272"));
        assert_eq!(claude.hook, HookTier::Absent);
        // Claude Code has no hook contract, but its Monitor tool is the
        // `native-stream` tier once the proxy can bootstrap it (M9), and
        // unproxied its recorder types events at its next prompt (M6).
        assert_eq!(
            claude.delivery_tier(false),
            NotificationTier::InjectNextTurn
        );
        assert_eq!(claude.delivery_tier(true), NotificationTier::NativeStream);
        let goose = notification_capability(&AgentType::Goose, Some("1.46.0"));
        assert_eq!(goose.hook, HookTier::Absent);
        assert_eq!(goose.delivery_tier(false), NotificationTier::None);
        assert_eq!(goose.delivery_tier(true), NotificationTier::ProxyInject);
        let cline = notification_capability(&AgentType::Unknown("cline".into()), Some("3.0.71"));
        assert_eq!(cline.verified_hook(), Some(HookFormat::Cline));
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn a_stream_tool_degrades_outside_its_verified_range() {
        let verified =
            notification_capability(&AgentType::ClaudeCode, Some("2.1.272 (Claude Code)"));
        let tool = verified.verified_stream_tool().expect("2.1.272 is verified");
        assert_eq!(tool.name, "Monitor");
        assert_eq!(verified.stream_degradation(), None);
        assert!(!verified.acts_during_foreground_command());

        for reported in [
            Some("2.1.139"),
            Some("2.1.333"),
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

    /// A proxied Claude Code session at the release the dev shell pins and the
    /// fleet runs (2.1.322) gets the `native-stream` tier: the proxy
    /// bootstraps its `Monitor` instead of delivering events as Active Proxy
    /// notes. Before the record reached 2.1.322 the tier was `proxy-inject`
    /// (issue 2026-11-27, Claude Code 2.1.322 falls back to proxy notes).
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_proxied_claude_code_2_1_322_session_is_native_stream() {
        for reported in ["2.1.322", "2.1.322 (Claude Code)"] {
            let capability = notification_capability(&AgentType::ClaudeCode, Some(reported));
            assert_eq!(
                capability.stream_degradation(),
                None,
                "{reported}: the Monitor is verified"
            );
            assert_eq!(
                capability.verified_stream_tool().map(|tool| tool.name.as_str()),
                Some("Monitor"),
                "{reported}"
            );
            assert_eq!(
                capability.delivery_tier(true),
                NotificationTier::NativeStream,
                "{reported}"
            );
        }
    }

    /// The record's answer for `[anti_halting.process_timeouts] mode = "auto"`
    /// (Agent Notification Channel M11): Claude Code at a verified version
    /// cannot act on `ah agent notifications` output during a foreground command, so
    /// its foreground stalls resolve to `auto_background`; neither can an
    /// unverified version or an agent with no verified stream tool; a verified
    /// row that can resolves to `monitor`. Pins the record → resolution path
    /// end to end, through the production `ProcessTimeouts::resolve`.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

#[cfg(test)]
mod tui_tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn every_verified_tui_range_parses_and_is_ordered() {
        for row in VERIFIED_TUI_INJECTION {
            let first = parse_agent_version(row.first).expect("first parses");
            let last = parse_agent_version(row.last).expect("last parses");
            assert!(first <= last, "{}: {} > {}", row.agent, row.first, row.last);
            assert!(
                !row.evidence.is_empty(),
                "{}: a row cites its evidence",
                row.agent
            );
        }
    }

    /// TUI injection serves only a session whose traffic passes no proxy and
    /// that no native tier reaches, and only at a verified version.
    #[test]
    #[serial_test::parallel(env)]
    fn tui_injection_is_the_tier_only_where_nothing_else_reaches_the_agent() {
        let claude = notification_capability(&AgentType::ClaudeCode, Some("2.1.272"));
        assert_eq!(
            claude.delivery_tier(false),
            NotificationTier::InjectNextTurn
        );
        assert_eq!(claude.delivery_tier(true), NotificationTier::NativeStream);

        // Codex inside its steer range but outside its hook range steers;
        // at a version whose hook is verified, the hook keeps the session.
        let codex = notification_capability(&AgentType::Codex, Some("0.154.0"));
        assert_eq!(codex.delivery_tier(false), NotificationTier::InjectMidTurn);
        assert_eq!(codex.delivery_tier(true), NotificationTier::ProxyInject);
        let hooked = notification_capability(&AgentType::Codex, Some("0.162.1"));
        assert_eq!(hooked.delivery_tier(false), NotificationTier::NativeHook);

        // Outside the verified range, or with no version, nothing is typed.
        for version in [Some("2.1.139"), Some("2.1.313"), None, Some("garbage")] {
            let capability = notification_capability(&AgentType::ClaudeCode, version);
            assert_eq!(
                capability.delivery_tier(false),
                NotificationTier::None,
                "{version:?}: {:?}",
                capability.tui
            );
            assert!(capability.tui_degradation().is_some());
        }
        let goose = notification_capability(&AgentType::Goose, Some("1.0.0"));
        assert_eq!(goose.delivery_tier(false), NotificationTier::None);
        assert!(goose.tui_degradation().is_some_and(|reason| reason.contains("outside")));
        let amp = notification_capability_for_key("amp", Some("0.0.1792022479"));
        assert_eq!(amp.delivery_tier(false), NotificationTier::None);
        assert!(
            amp.tui_degradation().is_some_and(|reason| reason.contains("agent.end")),
            "an unqualified agent says why: {amp:?}"
        );
        let unknown = notification_capability_for_key("frobnicator", None);
        assert!(
            unknown
                .tui_degradation()
                .is_some_and(|reason| reason.contains("prompt boundary")),
            "{unknown:?}"
        );
    }
}

#[cfg(test)]
mod tui_coverage_tests {
    use super::*;

    /// Every agent Agent Harbor launches interactively is either typed into at
    /// a verified boundary or recorded with the reason it is not, so no agent
    /// is left out of the TUI-injection record silently.
    #[test]
    #[serial_test::parallel(env)]
    fn every_interactive_agent_has_a_tui_injection_answer() {
        let interactive = [
            "claude_code",
            "codex",
            "gemini",
            "qwen",
            "open_code",
            "copilot",
            "cursor-cli",
            "goose",
            "grok",
            "amp",
            "anti_gravity",
        ];
        for agent in interactive {
            let verified = tui_injection_row(agent).is_some();
            let unqualified = UNQUALIFIED_TUI_INJECTION.iter().any(|(name, _)| *name == agent);
            assert!(
                verified ^ unqualified,
                "{agent}: needs exactly one of a verified row and an unqualified reason"
            );
        }
        for row in VERIFIED_TUI_INJECTION {
            assert_eq!(
                matches!(row.hooks, TuiTurnSignal::NotNeeded),
                row.boundary == InjectionBoundary::MidTurnSteer,
                "{}: a next-turn row needs a turn signal",
                row.agent
            );
        }
    }
}
