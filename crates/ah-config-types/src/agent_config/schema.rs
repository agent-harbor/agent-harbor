// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shape of the `[agent-config]` section: Shared Agent Configuration
//! (`specs/Shared-Agent-Configuration/README.md`, SAC-M1).
//!
//! These are the **per-layer** types: what one configuration file (or one
//! database fragment) may write under `agent-config`. Every field is optional,
//! because a layer writes only what it changes. The effective value of the
//! section is never read by deserializing the merged document into these types:
//! the section has merge rules the generic deep merge does not implement (whole
//! named items, concatenated hooks, monotonic permissions, consent for
//! repository values), so its one reader is
//! [`super::resolve::resolve_agent_config`], which reads every layer.
//!
//! The rules a schema cannot state (name syntax, template placeholders, rule
//! syntax, neutral tool names, "exactly one of") are checked by
//! [`super::validate::layer_faults`], which the configuration loader runs on
//! every layer it reads.
//!
//! # Self-contained on purpose
//!
//! `config-core`'s build script renders `specs/config.schema.expected.json`
//! from a mirror of `SchemaRoot` and cannot depend on this crate; it includes
//! **this file** by path, as it does `workspace_tools.rs`, so the checked-in
//! schema is generated from the same declaration as the runtime type. Keep it
//! dependent on `std`, `serde` and `schemars` only, and free of `crate::` and
//! `super::` paths outside doc comments.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// `[agent-config]`: configuration that every third-party agent Agent Harbor
/// launches shares, declared once and translated into each agent's native form
/// at launch. See `specs/Shared-Agent-Configuration/README.md`. Every key is
/// task-scoped.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AgentConfigSection {
    /// User-defined slash commands (prompt templates), by name
    /// (`specs/Shared-Agent-Configuration/Commands.md`). A name is lowercase
    /// letters, digits and `-`, optionally namespaced with `:`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub commands: BTreeMap<String, CommandEntry>,
    /// Instructions added to every session
    /// (`specs/Shared-Agent-Configuration/Instructions-and-Rules.md`).
    #[serde(default, skip_serializing_if = "InstructionsEntry::is_empty")]
    pub instructions: InstructionsEntry,
    /// Scoped instruction rules, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rules: BTreeMap<String, RuleEntry>,
    /// Skills, by name (a directory holding `SKILL.md`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skills: BTreeMap<String, SkillEntry>,
    /// MCP servers, by name, with the fields of an Extension's
    /// `[[mcp_servers]]` entry. `command` and `url` are security-critical.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mcp_servers: BTreeMap<String, McpServerEntry>,
    /// Custom subagents, by name
    /// (`specs/Shared-Agent-Configuration/Subagents.md`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub subagents: BTreeMap<String, SubagentEntry>,
    /// Lifecycle hooks (`specs/Shared-Agent-Configuration/Hooks.md`),
    /// concatenated across layers. Security-critical.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookEntry>,
    /// Permission rules and approval mode
    /// (`specs/Shared-Agent-Configuration/Permissions.md`). Security-critical
    /// and monotonic.
    #[serde(default, skip_serializing_if = "PermissionsEntry::is_empty")]
    pub permissions: PermissionsEntry,
    /// Reasoning effort for every agent that has a setting for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// Per-agent session settings, keyed by the `--agent` spelling.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, AgentSettingsEntry>,
    /// What the model tiers `fast`, `balanced` and `strongest` mean for each
    /// agent.
    #[serde(default, skip_serializing_if = "ModelTiersEntry::is_empty")]
    pub model_tiers: ModelTiersEntry,
    /// Variables set in the agent process's environment. Security-critical.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Files the agent must not read or index, and whether it honours
    /// `.gitignore`.
    #[serde(default, skip_serializing_if = "ContextEntry::is_empty")]
    pub context: ContextEntry,
    /// `false` turns off the agent's own usage telemetry where it has a switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<bool>,
    /// Whether the agent keeps its own memory between sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_memory: Option<bool>,
    /// Whether the agent adds itself to the commits it makes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_attribution: Option<CommitAttribution>,
    /// The agent's terminal presentation. Read from the user's own layers
    /// only.
    #[serde(default, skip_serializing_if = "UiEntry::is_empty")]
    pub ui: UiEntry,
}

/// `agent-config.commands.<name>`: a user-defined slash command.
///
/// A table that sets only `enabled` toggles the definition a lower layer made;
/// any other table is a complete definition that replaces a lower layer's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CommandEntry {
    /// One line shown in the agent's command list. Required in a definition.
    pub description: Option<String>,
    /// The prompt template: inline text, a path relative to the layer's file,
    /// an `ah-lib://` asset or an `ah-db://` virtual file. Exactly one of
    /// `prompt` and `prompt-file`. Placeholders: `$ARGUMENTS`, `$1`…`$9`,
    /// `$<name>` (from `arguments`), `$$`, `!{<command>}` (security-critical),
    /// `@{<path>}`.
    pub prompt: Option<String>,
    /// The prompt template, from a file reference.
    pub prompt_file: Option<String>,
    /// Shown while typing, e.g. `<file> [focus]`.
    pub argument_hint: Option<String>,
    /// Names of the positional arguments, in order (`[a-z][a-z0-9_]*`).
    pub arguments: Option<Vec<String>>,
    /// Run the command on this model (an agent-neutral model name or tier).
    pub model: Option<String>,
    /// Run the command in this subagent instead of the main conversation.
    pub subagent: Option<String>,
    /// Deliver only to these agents (`--agent` spellings). Absent: every agent.
    pub agents: Option<Vec<String>>,
    /// `false` removes a command a lower layer declared. Default `true`.
    pub enabled: Option<bool>,
    /// Fail the launch when the command cannot be delivered. Default `false`.
    pub required: Option<bool>,
}

/// `agent-config.instructions`: instructions added to every session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct InstructionsEntry {
    /// Instructions added to every session (a file-reference string).
    pub text: Option<String>,
    /// More instruction files, concatenated after `text` in order.
    pub files: Option<Vec<String>>,
    /// Make every agent read the workspace's `AGENTS.md` files. Default `true`.
    pub agents_md: Option<bool>,
    /// `false` drops the `text` and `files` of every lower layer. Default
    /// `true`.
    pub inherit: Option<bool>,
}

impl InstructionsEntry {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// When a rule is in the model's context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RuleApply {
    /// Always.
    Always,
    /// When the session touches a path matching `paths`.
    Paths,
    /// When the model judges it relevant, by its `description`.
    ModelDecision,
    /// When the user names it.
    Manual,
}

/// `agent-config.rules.<name>`: a scoped instruction rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct RuleEntry {
    /// The rule's text (a file-reference string). Exactly one of `text` and
    /// `file`.
    pub text: Option<String>,
    /// The rule, from a file reference.
    pub file: Option<String>,
    /// When the rule is in context. Default `always`.
    pub apply: Option<RuleApply>,
    /// Workspace-relative globs; required with `apply = "paths"`.
    pub paths: Option<Vec<String>>,
    /// What the model or the user selects the rule by; required with
    /// `model-decision` and `manual`.
    pub description: Option<String>,
    /// Deliver only to these agents. Absent: every agent.
    pub agents: Option<Vec<String>>,
    /// `false` removes a rule a lower layer declared. Default `true`.
    pub enabled: Option<bool>,
    /// Fail the launch when the rule cannot be delivered. Default `false`.
    pub required: Option<bool>,
}

/// `agent-config.skills.<name>`: a skill.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SkillEntry {
    /// A file reference to a directory holding `SKILL.md`. Required in a
    /// definition.
    pub path: Option<String>,
    /// `false` removes a skill a lower layer declared. Default `true`.
    pub enabled: Option<bool>,
    /// Fail the launch when the skill cannot be delivered. Default `false`.
    pub required: Option<bool>,
}

/// An MCP server's transport, as an Extension's `[[mcp_servers]]` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum McpTransport {
    /// A local process over standard input and output (`command`).
    Stdio,
    /// The same as `stdio`, in the spelling some agents use.
    Local,
    /// Streamable HTTP (`url`).
    Http,
    /// Server-sent events (`url`).
    Sse,
}

/// `agent-config.mcp-servers.<name>`: an MCP server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct McpServerEntry {
    /// The transport. Required in a definition.
    #[serde(rename = "type")]
    pub transport: Option<McpTransport>,
    /// The endpoint (`http`, `sse`). Security-critical.
    pub url: Option<String>,
    /// The command to run (`stdio`, `local`). Security-critical.
    pub command: Option<String>,
    /// The command's arguments.
    pub args: Option<Vec<String>>,
    /// The server process's environment.
    pub env: Option<BTreeMap<String, String>>,
    /// HTTP headers (`http`, `sse`).
    pub headers: Option<BTreeMap<String, String>>,
    /// `false` removes a server a lower layer declared. Default `true`.
    pub enabled: Option<bool>,
    /// Fail the launch when the server cannot be delivered. Default `false`.
    pub required: Option<bool>,
}

/// A reasoning effort level.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Effort {
    /// Low.
    Low,
    /// Medium.
    Medium,
    /// High.
    High,
    /// Extra high.
    Xhigh,
    /// The most the agent offers.
    Max,
}

/// `agent-config.subagents.<name>`: a custom subagent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SubagentEntry {
    /// When the main agent should delegate to it. Required in a definition.
    pub description: Option<String>,
    /// The subagent's system prompt. Exactly one of `prompt` and
    /// `prompt-file`.
    pub prompt: Option<String>,
    /// The system prompt, from a file reference.
    pub prompt_file: Option<String>,
    /// The neutral tool names it may use. Absent: the main agent's tools.
    pub tools: Option<Vec<String>>,
    /// Neutral tool names removed from `tools`.
    pub disallowed_tools: Option<Vec<String>>,
    /// Shorthand for `disallowed-tools = ["edit", "write", "shell"]`.
    pub read_only: Option<bool>,
    /// `inherit` (default), a tier (`fast`, `balanced`, `strongest`) or an
    /// exact model.
    pub model: Option<String>,
    /// Reasoning effort.
    pub effort: Option<Effort>,
    /// A turn limit, where the agent has one.
    pub max_turns: Option<u32>,
    /// Skills preloaded for it.
    pub skills: Option<Vec<String>>,
    /// MCP servers it may use.
    pub mcp_servers: Option<Vec<String>>,
    /// Deliver only to these agents. Absent: every agent.
    pub agents: Option<Vec<String>>,
    /// `false` removes a subagent a lower layer declared. Default `true`.
    pub enabled: Option<bool>,
    /// Fail the launch when the subagent cannot be delivered. Default `false`.
    pub required: Option<bool>,
}

/// A neutral lifecycle event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HookEvent {
    /// The session started.
    SessionStart,
    /// The session ended.
    SessionEnd,
    /// The user submitted a prompt.
    UserPromptSubmit,
    /// A tool is about to run (can block it).
    PreToolUse,
    /// A tool ran.
    PostToolUse,
    /// A tool failed.
    PostToolUseFailure,
    /// The agent is about to ask for permission.
    PermissionRequest,
    /// The agent stopped.
    Stop,
    /// A subagent started.
    SubagentStart,
    /// A subagent stopped.
    SubagentStop,
    /// The conversation is about to be compacted.
    PreCompact,
    /// The agent posted a notification.
    Notification,
}

impl HookEvent {
    /// Whether the event concerns one tool call, so a `matcher` applies.
    pub const fn is_tool_event(self) -> bool {
        matches!(
            self,
            Self::PreToolUse
                | Self::PostToolUse
                | Self::PostToolUseFailure
                | Self::PermissionRequest
        )
    }
}

/// What a crash or timeout of a hook's command means on a blocking event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HookOnFailure {
    /// The action proceeds.
    Allow,
    /// The action is blocked.
    Block,
}

/// A hook's command: a string run by the command execution shell, or an argv
/// array run without a shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum HookCommand {
    /// Run by the configured command execution shell.
    Shell(String),
    /// Run directly, without a shell.
    Argv(Vec<String>),
}

/// One `[[agent-config.hooks]]` entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct HookEntry {
    /// Stable identifier, unique within a layer. An entry with the `id` of a
    /// lower layer's entry replaces it. Default: a hash of the entry.
    pub id: Option<String>,
    /// The neutral event. Required in a definition.
    pub event: Option<HookEvent>,
    /// For tool events: a neutral tool name or a glob over them. Absent: every
    /// tool.
    pub matcher: Option<String>,
    /// The command. Required in a definition.
    pub command: Option<HookCommand>,
    /// Seconds before the command is stopped. Default 60.
    pub timeout_secs: Option<u32>,
    /// What a crash or timeout means on a blocking event. Default `allow`.
    pub on_failure: Option<HookOnFailure>,
    /// Register only in these agents. Absent: every agent.
    pub agents: Option<Vec<String>>,
    /// `false` (with `id`) removes a lower layer's entry. Default `true`.
    pub enabled: Option<bool>,
}

/// The approval mode for calls no rule matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalMode {
    /// Ask for every call no rule allows.
    Ask,
    /// Edit files without asking; ask for the rest.
    AcceptEdits,
    /// Plan only; change nothing.
    Plan,
    /// The agent's automatic review decides.
    Auto,
    /// Never ask.
    NeverAsk,
}

impl ApprovalMode {
    /// Every mode, **strictest first**: `ask` < `plan` < `accept-edits` <
    /// `auto` < `never-ask` in looseness
    /// (`specs/Shared-Agent-Configuration/Permissions.md` § Merge and trust).
    pub const STRICTEST_FIRST: [Self; 5] = [
        Self::Ask,
        Self::Plan,
        Self::AcceptEdits,
        Self::Auto,
        Self::NeverAsk,
    ];

    /// The configuration spelling.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::AcceptEdits => "accept-edits",
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::NeverAsk => "never-ask",
        }
    }

    /// How loose the mode is: 0 for `ask`, rising to 4 for `never-ask`.
    pub const fn looseness(self) -> u8 {
        match self {
            Self::Ask => 0,
            Self::Plan => 1,
            Self::AcceptEdits => 2,
            Self::Auto => 3,
            Self::NeverAsk => 4,
        }
    }
}

/// `agent-config.permissions`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct PermissionsEntry {
    /// Rules for calls that run without asking (`<tool>(<pattern>)` or a bare
    /// neutral tool name). From a repository or workspace layer, each needs
    /// consent.
    pub allow: Option<Vec<String>>,
    /// Rules for calls that always ask. A union over every layer.
    pub ask: Option<Vec<String>>,
    /// Rules for calls that are refused. A union over every layer.
    pub deny: Option<Vec<String>>,
    /// The mode for calls no rule matches. Absent: the launcher's choice.
    pub approval_mode: Option<ApprovalMode>,
    /// Fail the launch when a `deny` or `ask` rule cannot be expressed in the
    /// launched agent. Default `false`.
    pub strict: Option<bool>,
}

impl PermissionsEntry {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// `agent-config.agents.<agent>`: settings for one agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AgentSettingsEntry {
    /// Default model for the agent when the launch names none.
    pub model: Option<String>,
    /// Overrides `agent-config.effort` for the agent.
    pub effort: Option<Effort>,
}

/// `agent-config.model-tiers`: each tier's model, per agent (`--agent`
/// spelling to model).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ModelTiersEntry {
    /// The `fast` tier.
    pub fast: Option<BTreeMap<String, String>>,
    /// The `balanced` tier.
    pub balanced: Option<BTreeMap<String, String>>,
    /// The `strongest` tier.
    pub strongest: Option<BTreeMap<String, String>>,
}

impl ModelTiersEntry {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// `agent-config.context`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ContextEntry {
    /// Gitignore-syntax patterns the agent must not read or index. A union
    /// over every layer.
    pub ignore: Option<Vec<String>>,
    /// Whether the agent skips git-ignored files when searching.
    pub respect_gitignore: Option<bool>,
}

impl ContextEntry {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// `agent-config.commit-attribution`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CommitAttribution {
    /// Whatever the agent does by default.
    AgentDefault,
    /// No co-author trailers or "Generated with" lines.
    None,
}

/// `agent-config.ui.theme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum UiTheme {
    /// Follow the terminal.
    Auto,
    /// Dark.
    Dark,
    /// Light.
    Light,
}

/// `agent-config.ui`: the agent's terminal presentation (user layers only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct UiEntry {
    /// The colour theme, mapped to the agent's nearest theme.
    pub theme: Option<UiTheme>,
    /// Whether the agent rings the terminal or posts desktop notifications.
    pub notifications: Option<bool>,
    /// A command (argv) whose output the agent shows as its status line.
    pub status_line: Option<Vec<String>>,
}

impl UiEntry {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}
