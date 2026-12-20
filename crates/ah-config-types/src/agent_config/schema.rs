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
    /// Per-agent settings, keyed by the agent's configuration name
    /// (`specs/Shared-Agent-Configuration/Agent-Specific.md` § Agent names): the per-agent forms of the shared keys, the per-agent-only
    /// keys, the agent's own keys, and the native pass-through.
    #[serde(default, skip_serializing_if = "AgentsTable::is_empty")]
    pub agents: AgentsTable,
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
    /// The agent's own file checkpoints behind its undo or rewind command
    /// (`specs/Shared-Agent-Configuration/Session-Settings.md` § Session
    /// behaviour).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpointing: Option<bool>,
    /// Automatic compaction of the conversation.
    #[serde(default, skip_serializing_if = "CompactionEntry::is_empty")]
    pub compaction: CompactionEntry,
    /// The context size (tokens) the agent assumes for a model it does not
    /// know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Model steps the agent takes for one user message before it stops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// Wall-clock limit of a non-interactive run: a whole number followed by
    /// `s`, `m` or `h` (`"30m"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headless_timeout: Option<String>,
    /// Days the agent keeps its own saved sessions (at least 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_retention_days: Option<u32>,
    /// Whether the agent keeps the user's prompt history between sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_history: Option<bool>,
    /// Whether the agent titles sessions with a model call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_titles: Option<bool>,
    /// Whether the agent may stop to ask the user a question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_user: Option<bool>,
    /// The agent's response style by name: `default`, `explanatory`,
    /// `learning`, or one of `output-styles`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_style: Option<String>,
    /// Custom output styles, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub output_styles: BTreeMap<String, OutputStyleEntry>,
    /// Neutral tool names removed from the agent: never offered to the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_tools: Option<Vec<String>>,
    /// Whether the agent may spawn subagents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_delegation: Option<bool>,
    /// The agent's web search tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search: Option<bool>,
    /// The agent's web fetch tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_fetch: Option<bool>,
    /// The shell the agent's shell tool runs. Security-critical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Default timeout of one shell tool call, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_timeout_secs: Option<u32>,
    /// The environment of the agent's tool subprocesses. Security-critical.
    #[serde(default, skip_serializing_if = "ToolEnvironmentEntry::is_empty")]
    pub tool_environment: ToolEnvironmentEntry,
    /// Directories outside the workspace the agent may read and edit.
    /// Security-critical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_directories: Option<Vec<String>>,
    /// Extra confirmation before destructive shell commands. Security-critical
    /// and monotonic: `false` from a repository or workspace layer needs
    /// consent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dangerous_command_guard: Option<bool>,
    /// The agent's own sandbox for its shell tool
    /// (`specs/Shared-Agent-Configuration/Agent-Sandbox.md`). Security-critical
    /// and monotonic.
    #[serde(default, skip_serializing_if = "AgentSandboxEntry::is_empty")]
    pub agent_sandbox: AgentSandboxEntry,
    /// Language servers (`specs/Shared-Agent-Configuration/LSP.md`).
    #[serde(default, skip_serializing_if = "LspEntry::is_empty")]
    pub lsp: LspEntry,
}

/// `agent-config.compaction`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CompactionEntry {
    /// Automatic compaction on or off.
    pub auto: Option<bool>,
    /// The share of the context window (above 0, at most 1) at which the
    /// agent compacts.
    pub threshold: Option<f64>,
}

impl CompactionEntry {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// `agent-config.output-styles.<name>`: a custom output style.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct OutputStyleEntry {
    /// One line naming the style. Required in a definition.
    pub description: Option<String>,
    /// The style's instructions. Exactly one of `prompt` and `prompt-file`.
    pub prompt: Option<String>,
    /// The style's instructions, from a file reference.
    pub prompt_file: Option<String>,
    /// Whether the agent keeps its coding instructions under the style.
    pub keep_coding_instructions: Option<bool>,
    /// Deliver only to these agents. Absent: every agent.
    pub agents: Option<Vec<String>>,
    /// `false` removes a style a lower layer declared. Default `true`.
    pub enabled: Option<bool>,
}

/// What the agent's tool subprocesses inherit of its environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ToolEnvInherit {
    /// Every variable.
    All,
    /// A core set (`HOME`, `PATH`, `USER`, …).
    Core,
    /// Nothing.
    None,
}

/// `agent-config.tool-environment`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ToolEnvironmentEntry {
    /// What the tool subprocesses inherit.
    pub inherit: Option<ToolEnvInherit>,
    /// Variable-name globs removed from what they inherit.
    pub exclude: Option<Vec<String>>,
}

impl ToolEnvironmentEntry {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Where the agent's sandboxed commands may write.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxFilesystem {
    /// Nowhere.
    ReadOnly,
    /// The workspace (and `writable-paths`).
    WorkspaceWrite,
    /// Anywhere.
    FullAccess,
}

/// The egress of the agent's sandboxed commands.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxNetwork {
    /// None.
    Off,
    /// Only `allowed-domains`.
    AllowList,
    /// Any host.
    On,
}

/// `agent-config.agent-sandbox`: the agent's own sandbox.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AgentSandboxEntry {
    /// The agent confines its shell tool.
    pub enabled: Option<bool>,
    /// Where sandboxed commands may write. Default `workspace-write`.
    pub filesystem: Option<SandboxFilesystem>,
    /// Writable beyond the workspace (absolute or `~/` paths).
    pub writable_paths: Option<Vec<String>>,
    /// Globs neither readable nor writable.
    pub denied_paths: Option<Vec<String>>,
    /// Egress of sandboxed commands. Default `off`.
    pub network: Option<SandboxNetwork>,
    /// Host globs reachable with `network = "allow-list"`.
    pub allowed_domains: Option<Vec<String>>,
    /// Host globs never reachable.
    pub denied_domains: Option<Vec<String>>,
    /// While sandboxed, shell commands run without the agent asking.
    pub auto_allow_shell: Option<bool>,
    /// Fail the launch when a narrowing field cannot be expressed in the
    /// launched agent. Default `false`.
    pub strict: Option<bool>,
}

impl AgentSandboxEntry {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// `agent-config.lsp`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct LspEntry {
    /// Language-server support on or off (`false` turns off the agent's own
    /// built-in servers too).
    pub enabled: Option<bool>,
    /// Language servers, by name. A server is a command the agent runs, so a
    /// definition from a repository or workspace layer needs consent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub servers: BTreeMap<String, LspServerEntry>,
}

impl LspEntry {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// `agent-config.lsp.servers.<name>`: a language server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct LspServerEntry {
    /// The command (argv). Required in a definition.
    pub command: Option<Vec<String>>,
    /// Its environment.
    pub env: Option<BTreeMap<String, String>>,
    /// The files it serves: file extension (`.rs`) to language id (`rust`).
    /// Required in a definition.
    pub languages: Option<BTreeMap<String, String>>,
    /// Deliver only to these agents. Absent: every agent.
    pub agents: Option<Vec<String>>,
    /// `false` removes a server a lower layer declared. Default `true`.
    pub enabled: Option<bool>,
    /// Fail the launch when the server cannot be delivered. Default `false`.
    pub required: Option<bool>,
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
    /// Deliver only to these agents (configuration names: `cursor` is the
    /// Cursor GUI, `cursor-cli` the CLI). Absent: every agent.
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

/// One value of the native pass-through (`agents.<agent>.native`,
/// `Agent-Specific.md` § The native pass-through): any TOML value but a date
/// or a time, which have no JSON or YAML form (`super::validate` refuses
/// them). A table is a level of the native path, not a leaf.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum NativeValue {
    /// A boolean.
    Bool(bool),
    /// An integer.
    Integer(i64),
    /// A float.
    Float(f64),
    /// A string.
    String(String),
    /// An array, a leaf replaced whole across layers.
    Array(Vec<NativeValue>),
    /// A table: one more level of the native path.
    Table(BTreeMap<String, NativeValue>),
}

/// A native settings document set through the pass-through: native key
/// (one path segment; a quoted TOML key with dots stays one segment) to
/// value.
pub type NativeTable = BTreeMap<String, NativeValue>;

/// `agent-config.agents.<agent>.lsp`: the per-agent form of `lsp.enabled`.
/// Language servers are named items restricted to agents by their own
/// `agents` field, so they have no per-agent form.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct PerAgentLspEntry {
    /// Language-server support on or off for this agent.
    pub enabled: Option<bool>,
}

impl PerAgentLspEntry {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Declares one agent's table: the keys every agent's table has (the
/// per-agent-only keys of Session-Settings.md, the per-agent form of every
/// shared key, `native`), then `native-files` with the agent's own file ids
/// and the agent's own keys (`Agent-Specific.md` § The agent table). Each
/// table refuses unknown keys, so a key of one agent set under another is a
/// fault of the layer.
///
/// The per-agent forms have the shared key's name, type and merge rule
/// (`README.md` § Per-agent forms and precedence). The named items
/// (`commands`, `rules`, `skills`, `mcp-servers`, `subagents`, `hooks`,
/// `output-styles`, `lsp.servers`), `instructions` and `model-tiers` have no
/// per-agent form: an item's `agents` field restricts it to agents, and
/// `model-tiers` is keyed by agent already.
macro_rules! agent_table {
    (
        $(#[$meta:meta])*
        $name:ident, native_files: $native_files:ty {
            $( $(#[$fmeta:meta])* $field:ident : $ty:ty ),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all = "kebab-case", deny_unknown_fields)]
        pub struct $name {
            /// Default model for the agent when the launch names none.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub model: Option<String>,
            /// Overrides `agent-config.effort` for the agent.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub effort: Option<Effort>,
            /// Up to three of the agent's model names, tried in order when the
            /// model is overloaded. Per-agent form only: model names are one
            /// agent's.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub fallback_models: Option<Vec<String>>,
            /// The smaller model the agent uses for side tasks (titles,
            /// summaries). Per-agent form only.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub secondary_model: Option<String>,
            /// Key bindings in the agent's own action names. Per-agent form
            /// only. Read from the user's own layers only.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub keymap: Option<BTreeMap<String, KeymapValue>>,
            /// The per-agent form of `agent-config.permissions`.
            #[serde(default, skip_serializing_if = "PermissionsEntry::is_empty")]
            pub permissions: PermissionsEntry,
            /// The per-agent form of `agent-config.env`.
            #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
            pub env: BTreeMap<String, String>,
            /// The per-agent form of `agent-config.context`.
            #[serde(default, skip_serializing_if = "ContextEntry::is_empty")]
            pub context: ContextEntry,
            /// The per-agent form of `agent-config.telemetry`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub telemetry: Option<bool>,
            /// The per-agent form of `agent-config.auto-memory`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub auto_memory: Option<bool>,
            /// The per-agent form of `agent-config.commit-attribution`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub commit_attribution: Option<CommitAttribution>,
            /// The per-agent form of `agent-config.ui` (user layers only).
            #[serde(default, skip_serializing_if = "UiEntry::is_empty")]
            pub ui: UiEntry,
            /// The per-agent form of `agent-config.checkpointing`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub checkpointing: Option<bool>,
            /// The per-agent form of `agent-config.compaction`.
            #[serde(default, skip_serializing_if = "CompactionEntry::is_empty")]
            pub compaction: CompactionEntry,
            /// The per-agent form of `agent-config.context-window`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub context_window: Option<u64>,
            /// The per-agent form of `agent-config.max-turns`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub max_turns: Option<u32>,
            /// The per-agent form of `agent-config.headless-timeout`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub headless_timeout: Option<String>,
            /// The per-agent form of `agent-config.session-retention-days`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub session_retention_days: Option<u32>,
            /// The per-agent form of `agent-config.prompt-history`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub prompt_history: Option<bool>,
            /// The per-agent form of `agent-config.session-titles`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub session_titles: Option<bool>,
            /// The per-agent form of `agent-config.ask-user`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub ask_user: Option<bool>,
            /// The per-agent form of `agent-config.output-style`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub output_style: Option<String>,
            /// The per-agent form of `agent-config.disabled-tools`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub disabled_tools: Option<Vec<String>>,
            /// The per-agent form of `agent-config.subagent-delegation`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub subagent_delegation: Option<bool>,
            /// The per-agent form of `agent-config.web-search`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub web_search: Option<bool>,
            /// The per-agent form of `agent-config.web-fetch`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub web_fetch: Option<bool>,
            /// The per-agent form of `agent-config.shell`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub shell: Option<String>,
            /// The per-agent form of `agent-config.shell-timeout-secs`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub shell_timeout_secs: Option<u32>,
            /// The per-agent form of `agent-config.tool-environment`.
            #[serde(default, skip_serializing_if = "ToolEnvironmentEntry::is_empty")]
            pub tool_environment: ToolEnvironmentEntry,
            /// The per-agent form of `agent-config.additional-directories`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub additional_directories: Option<Vec<String>>,
            /// The per-agent form of `agent-config.dangerous-command-guard`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub dangerous_command_guard: Option<bool>,
            /// The per-agent form of `agent-config.agent-sandbox`.
            #[serde(default, skip_serializing_if = "AgentSandboxEntry::is_empty")]
            pub agent_sandbox: AgentSandboxEntry,
            /// The per-agent form of `agent-config.lsp.enabled`.
            #[serde(default, skip_serializing_if = "PerAgentLspEntry::is_empty")]
            pub lsp: PerAgentLspEntry,
            /// The native pass-through: settings in the agent's own key names,
            /// delivered into its session-private settings document. Every
            /// leaf is security-critical.
            #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
            pub native: NativeTable,
            /// The native pass-through of the agent's other settings files, by
            /// file id.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub native_files: Option<$native_files>,
            $(
                $(#[$fmeta])*
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub $field: Option<$ty>,
            )*
        }
    };
}

/// An agent with no settings file but its main one: `native-files` takes no
/// id.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct NoNativeFiles {}

/// `native-files` of an agent whose other settings file is a TUI file
/// (OpenCode `tui.json`/`cli.json`, MiniMax Code `tui/tui-settings.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct TuiNativeFiles {
    /// The agent's TUI settings file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tui: Option<NativeTable>,
}

/// `native-files` of an agent whose other settings file is a sandbox file
/// (Cursor CLI `sandbox.json`, Grok Build `sandbox.toml`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SandboxNativeFiles {
    /// The agent's sandbox settings file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<NativeTable>,
}

/// `native-files` of Antigravity CLI.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AgyNativeFiles {
    /// `keybindings.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keybindings: Option<NativeTable>,
}

agent_table! {
    /// `agent-config.agents.claude` (alias `claude-code`): Claude Code.
    ClaudeSettings, native_files: NoNativeFiles {
        /// The language Claude answers in (`language`).
        language: String,
        /// Extended thinking on or off (`alwaysThinkingEnabled`).
        thinking: bool,
        /// Own tips under the spinner (`spinnerTipsOverride`). User layers
        /// only.
        spinner_tips_override: ClaudeSpinnerTips,
        /// Own spinner verbs (`spinnerVerbs`). User layers only.
        spinner_verbs: ClaudeSpinnerVerbs,
        /// How `--worktree` and background sessions make worktrees
        /// (`worktree.*`).
        worktree: ClaudeWorktree,
        /// Where plan mode writes plans (`plansDirectory`).
        plans_directory: String,
        /// Keep the built-in commit and pull-request guidance
        /// (`includeGitInstructions`).
        git_instructions: bool,
    }
}

agent_table! {
    /// `agent-config.agents.codex`: Codex CLI.
    CodexSettings, native_files: NoNativeFiles {
        /// Reasoning summary detail (`model_reasoning_summary`).
        model_reasoning_summary: CodexReasoningSummary,
        /// Output length (`model_verbosity`).
        model_verbosity: CodexVerbosity,
        /// Scheme of clickable citations (`file_opener`). User layers only.
        file_opener: CodexFileOpener,
    }
}

agent_table! {
    /// `agent-config.agents.gemini`: Gemini CLI.
    GeminiSettings, native_files: NoNativeFiles {
        /// Named model configurations
        /// (`modelConfigs.customAliases.<name>`), each in Gemini's alias
        /// shape; a named-item table.
        model_aliases: BTreeMap<String, NativeTable>,
    }
}

agent_table! {
    /// `agent-config.agents.qwen`: Qwen Code.
    QwenSettings, native_files: NoNativeFiles {
        /// Models for side tasks (`visionModel`, `compactionModel`,
        /// `imageModel`, `voiceModel`).
        side_models: QwenSideModels,
    }
}

agent_table! {
    /// `agent-config.agents.copilot`: GitHub Copilot CLI.
    CopilotSettings, native_files: NoNativeFiles {
        /// Start mode (`defaultMode`); `plan` is
        /// `permissions.approval-mode = "plan"`.
        start_mode: CopilotStartMode,
        /// Autonomous continuations (`--max-autopilot-continues`).
        max_autopilot_continues: u32,
        /// Routing tier for `model = "auto"` (`autoTier`).
        auto_tier: CopilotAutoTier,
        /// Variable names redacted from shell and MCP environments
        /// (`--secret-env-vars`).
        secret_env_vars: Vec<String>,
    }
}

agent_table! {
    /// `agent-config.agents.cursor-cli` (alias `cursor-agent`, its binary):
    /// Cursor CLI.
    CursorCliSettings, native_files: SandboxNativeFiles {
        /// Commands run when Cursor makes a worktree
        /// (`.cursor/worktrees.json`). Security-critical.
        worktree_setup: CursorWorktreeSetup,
        /// HTTP/1.1 for the agent stream (`network.useHttp1ForAgent`).
        http1: bool,
    }
}

agent_table! {
    /// `agent-config.agents.opencode`: OpenCode.
    OpenCodeSettings, native_files: TuiNativeFiles {
        /// `false` turns every formatter off (`formatter: false`).
        formatters_enabled: bool,
        /// Formatters run after an edit, by name (`formatter.<name>`); a
        /// named-item table. Security-critical.
        formatters: BTreeMap<String, OpenCodeFormatter>,
        /// Session sharing as public links (`share`). Security-critical and
        /// monotonic: `disabled` < `manual` < `auto`.
        share: OpenCodeShare,
    }
}

agent_table! {
    /// `agent-config.agents.amp`: Amp. Every studied Amp concept is shared.
    AmpSettings, native_files: NoNativeFiles {}
}

agent_table! {
    /// `agent-config.agents.goose`: Goose.
    GooseSettings, native_files: NoNativeFiles {
        /// Built-in extensions beyond `developer` (`--with-builtin`).
        /// Security-critical.
        builtin_extensions: Vec<String>,
        /// Where recipes are found (`GOOSE_RECIPE_PATH`). Security-critical.
        recipe_paths: Vec<String>,
        /// Recipes from a GitHub repository, `owner/repo`
        /// (`GOOSE_RECIPE_GITHUB_REPO`). Security-critical.
        recipe_repo: String,
        /// Extra `PATH` directories for extensions (`GOOSE_SEARCH_PATHS`).
        /// Security-critical.
        search_paths: Vec<String>,
    }
}

agent_table! {
    /// `agent-config.agents.grok`: Grok Build.
    GrokSettings, native_files: SandboxNativeFiles {
        /// Inject `.envrc` variables into bash (`[session] load_envrc`).
        /// Security-critical.
        load_envrc: bool,
        /// `/goal` mode (`[goal] enabled`).
        goal: bool,
        /// Worktrees for new and forked sessions
        /// (`[hints] new_session_worktree_mode`, `fork_worktree_mode`).
        worktree_mode: GrokWorktreeMode,
    }
}

agent_table! {
    /// `agent-config.agents.antigravity-cli` (alias `agy`, its binary):
    /// Antigravity CLI.
    AntigravityCliSettings, native_files: AgyNativeFiles {
        /// Antigravity's own approval modes (`toolPermission`); a neutral
        /// mode is `permissions.approval-mode`. Security-critical.
        approval_mode: AgyApprovalMode,
        /// Whether plans and artifacts wait for review
        /// (`artifactReviewPolicy`). Security-critical.
        artifact_review: AgyArtifactReview,
        /// Tools may touch any path outside the workspace
        /// (`allowNonWorkspaceAccess`). Security-critical.
        non_workspace_access: bool,
    }
}

agent_table! {
    /// `agent-config.agents.muse`: Muse. Its studied concepts are shared.
    MuseSettings, native_files: NoNativeFiles {}
}

agent_table! {
    /// `agent-config.agents.zcode`: ZCode.
    ZcodeSettings, native_files: NoNativeFiles {
        /// ZCode's own approval mode `guarded` (`--mode`); a neutral mode is
        /// `permissions.approval-mode`. Security-critical.
        approval_mode: ZcodeApprovalMode,
        /// Turns the skill and plugin subsystems on or off.
        features: ZcodeFeatures,
        /// Interface language (`ui.locale`). User layers only.
        locale: ZcodeLocale,
    }
}

agent_table! {
    /// `agent-config.agents.minimax-code` (alias `mcode`): MiniMax Code.
    MinimaxCodeSettings, native_files: TuiNativeFiles {
        /// MiniMax Code's own approval mode `smart` (`permissionMode: auto`;
        /// `--permission smart`); a neutral mode is
        /// `permissions.approval-mode`. Security-critical.
        approval_mode: MinimaxApprovalMode,
        /// Which MiniMax credential pays (`minimaxModelSource`).
        model_source: MinimaxModelSource,
        /// Model variant (`defaultModelVariant`).
        model_variant: String,
        /// System-instruction set (`--prompt-mode`, `exec` only).
        prompt_mode: MinimaxPromptMode,
        /// Share session data with the vendor (`dataContribution.enabled`).
        data_contribution: bool,
    }
}

agent_table! {
    /// `agent-config.agents.cursor` and `.antigravity` (aliases `-gui` and
    /// `-app`): the GUI applications, which have no session-private settings
    /// file.
    GuiAgentSettings, native_files: NoNativeFiles {}
}

/// `agent-config.agents`: one table per agent, keyed by its configuration
/// name (`Agent-Specific.md` § Agent names: the bare product name is the GUI
/// application, `<name>-cli` the command-line agent). Each alias
/// (`claude-code`, `cursor-agent`, `agy`, `mcode`, `cursor-gui`,
/// `cursor-app`, `grok-build-app`, `antigravity-gui`, `antigravity-app`) is
/// the same agent's
/// table; two spellings of one agent in one layer are a fault of the layer.
/// `crush` and `kimi` are reserved for the launchers to come and fail
/// validation until a launcher exists, as any other name does.
///
/// Each table is boxed: the agent structs are large, and a table of two
/// dozen of them held inline overflows a debug build's stack while serde
/// deserializes it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AgentsTable {
    /// Claude Code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude: Option<Box<ClaudeSettings>>,
    /// Claude Code, spelled with its alias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_code: Option<Box<ClaudeSettings>>,
    /// Codex CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<Box<CodexSettings>>,
    /// Gemini CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini: Option<Box<GeminiSettings>>,
    /// Qwen Code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qwen: Option<Box<QwenSettings>>,
    /// GitHub Copilot CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copilot: Option<Box<CopilotSettings>>,
    /// Cursor CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_cli: Option<Box<CursorCliSettings>>,
    /// Cursor CLI, spelled with its binary's name (alias of `cursor-cli`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_agent: Option<Box<CursorCliSettings>>,
    /// OpenCode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode: Option<Box<OpenCodeSettings>>,
    /// Amp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amp: Option<Box<AmpSettings>>,
    /// Goose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goose: Option<Box<GooseSettings>>,
    /// Grok Build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grok: Option<Box<GrokSettings>>,
    /// Antigravity CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_cli: Option<Box<AntigravityCliSettings>>,
    /// Antigravity CLI, spelled with its binary's name (alias of
    /// `antigravity-cli`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy: Option<Box<AntigravityCliSettings>>,
    /// Muse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muse: Option<Box<MuseSettings>>,
    /// ZCode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zcode: Option<Box<ZcodeSettings>>,
    /// MiniMax Code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimax_code: Option<Box<MinimaxCodeSettings>>,
    /// MiniMax Code, spelled with its binary's name (alias of
    /// `minimax-code`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcode: Option<Box<MinimaxCodeSettings>>,
    /// The Cursor GUI application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Box<GuiAgentSettings>>,
    /// The Cursor GUI application (alias of `cursor`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_gui: Option<Box<GuiAgentSettings>>,
    /// The Cursor GUI application (alias of `cursor`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_app: Option<Box<GuiAgentSettings>>,
    /// The Cursor GUI application, spelled with the name of its "Grok Build"
    /// distribution (alias of `cursor`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grok_build_app: Option<Box<GuiAgentSettings>>,
    /// The Antigravity GUI application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity: Option<Box<GuiAgentSettings>>,
    /// The Antigravity GUI application (alias of `antigravity`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_gui: Option<Box<GuiAgentSettings>>,
    /// The Antigravity GUI application (alias of `antigravity`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_app: Option<Box<GuiAgentSettings>>,
}

impl AgentsTable {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// `agents.claude.spinner-tips-override`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ClaudeSpinnerTips {
    /// The tips.
    pub tips: Option<Vec<String>>,
    /// The label shown before a tip.
    pub label: Option<String>,
    /// Leave Claude Code's own tips out.
    pub exclude_default: Option<bool>,
}

/// `agents.claude.spinner-verbs.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SpinnerVerbsMode {
    /// Add to Claude Code's verbs.
    Append,
    /// Use only these.
    Replace,
}

/// `agents.claude.spinner-verbs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ClaudeSpinnerVerbs {
    /// The verbs.
    pub verbs: Option<Vec<String>>,
    /// Added to Claude Code's verbs or replacing them.
    pub mode: Option<SpinnerVerbsMode>,
}

/// `agents.claude.worktree.base-ref`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WorktreeBaseRef {
    /// A fresh branch from the default branch.
    Fresh,
    /// The current `HEAD`.
    Head,
}

/// `agents.claude.worktree`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ClaudeWorktree {
    /// What a new worktree starts from.
    pub base_ref: Option<WorktreeBaseRef>,
    /// Directories symlinked into a new worktree.
    pub symlink_directories: Option<Vec<String>>,
    /// Paths of a sparse checkout.
    pub sparse_paths: Option<Vec<String>>,
}

/// `agents.codex.model-reasoning-summary`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CodexReasoningSummary {
    /// The model's choice.
    Auto,
    /// Short.
    Concise,
    /// Long.
    Detailed,
    /// None.
    None,
}

/// `agents.codex.model-verbosity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CodexVerbosity {
    /// Short answers.
    Low,
    /// The default.
    Medium,
    /// Long answers.
    High,
}

/// `agents.codex.file-opener`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CodexFileOpener {
    /// `vscode://`.
    Vscode,
    /// `vscode-insiders://`.
    VscodeInsiders,
    /// `windsurf://`.
    Windsurf,
    /// `cursor://`.
    Cursor,
    /// Plain paths.
    None,
}

/// `agents.qwen.side-models`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct QwenSideModels {
    /// `visionModel`.
    pub vision: Option<String>,
    /// `compactionModel`.
    pub compaction: Option<String>,
    /// `imageModel`.
    pub image: Option<String>,
    /// `voiceModel`.
    pub voice: Option<String>,
    /// Deprecated: the agent-specific spelling of `fastModel`, promoted to
    /// `agents.qwen.secondary-model`; accepted as its alias for one release
    /// (`README.md` § Shared first).
    pub fast: Option<String>,
}

/// `agents.copilot.start-mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CopilotStartMode {
    /// Interactive.
    Interactive,
    /// Autopilot.
    Autopilot,
}

/// `agents.copilot.auto-tier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CopilotAutoTier {
    /// The cheapest.
    Efficiency,
    /// The middle.
    Balance,
    /// The strongest.
    Intelligence,
}

/// `agents.cursor-cli.worktree-setup`: commands (each one shell command
/// line) run when Cursor makes a worktree.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CursorWorktreeSetup {
    /// On every platform.
    pub all: Option<Vec<String>>,
    /// On Unix.
    pub unix: Option<Vec<String>>,
    /// On Windows.
    pub windows: Option<Vec<String>>,
}

/// `agents.opencode.formatters.<name>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct OpenCodeFormatter {
    /// The command (argv; `$FILE` is the edited file).
    pub command: Option<Vec<String>>,
    /// The file extensions it formats (`.rs`).
    pub extensions: Option<Vec<String>>,
    /// Its environment.
    pub environment: Option<BTreeMap<String, String>>,
    /// `false` turns the formatter off.
    pub enabled: Option<bool>,
}

/// `agents.opencode.share`, loosest last.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum OpenCodeShare {
    /// No sharing.
    Disabled,
    /// Shared on request.
    Manual,
    /// Every session shared.
    Auto,
}

/// `agents.grok.worktree-mode.*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WorktreeChoice {
    /// Ask each time.
    Ask,
    /// Always a worktree.
    Always,
    /// Never.
    Never,
}

/// `agents.grok.worktree-mode`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct GrokWorktreeMode {
    /// For a new session.
    pub new_session: Option<WorktreeChoice>,
    /// For a forked session.
    pub fork: Option<WorktreeChoice>,
}

/// `agents.antigravity-cli.approval-mode`: Antigravity's own modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgyApprovalMode {
    /// Proceed while sandboxed.
    ProceedInSandbox,
    /// Ask for everything.
    Strict,
}

/// `agents.antigravity-cli.artifact-review`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgyArtifactReview {
    /// Wait for review.
    AsksForReview,
    /// The agent decides.
    AgentDecides,
    /// Never wait.
    AlwaysProceed,
}

/// `agents.zcode.approval-mode`: ZCode's own mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ZcodeApprovalMode {
    /// Dangerous commands need per-call approval.
    Guarded,
}

/// `agents.zcode.features`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ZcodeFeatures {
    /// `features.skill`.
    pub skill: Option<bool>,
    /// `plugins.enabled`.
    pub plugins: Option<bool>,
}

/// `agents.zcode.locale`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ZcodeLocale {
    /// Follow the system.
    #[serde(rename = "auto")]
    Auto,
    /// English.
    #[serde(rename = "en-US")]
    EnUs,
    /// Chinese.
    #[serde(rename = "zh-CN")]
    ZhCn,
}

/// `agents.minimax-code.approval-mode`: MiniMax Code's own mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum MinimaxApprovalMode {
    /// Risk-classifying approvals.
    Smart,
}

/// `agents.minimax-code.model-source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum MinimaxModelSource {
    /// The token plan.
    #[serde(rename = "token_plan")]
    TokenPlan,
    /// A MiniMax API key.
    #[serde(rename = "minimax_api_key")]
    MinimaxApiKey,
}

/// `agents.minimax-code.prompt-mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum MinimaxPromptMode {
    /// The interactive set.
    Tui,
    /// The coding set.
    Coding,
    /// The work set.
    Work,
}

/// One value of an agent's key bindings: a key, a list of keys, or a table
/// of further bindings (Codex's `tui.keymap` groups its actions in tables).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum KeymapValue {
    /// One key or chord.
    Key(String),
    /// Several keys or chords for one action.
    Keys(Vec<String>),
    /// A group of bindings.
    Table(BTreeMap<String, KeymapValue>),
}

/// `agent-config.model-tiers`: each tier's model, per agent (configuration
/// name or alias to model).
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
    /// Whether the agent reads other agents' instruction, rule and skill
    /// files (`.claude/`, `~/.codex/`).
    pub read_other_agents: Option<bool>,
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
    /// Vim editing in the agent's prompt.
    pub vim_mode: Option<bool>,
    /// The external editor (argv) the agent opens for a long prompt or a
    /// diff.
    pub editor: Option<Vec<String>>,
    /// Whether the agent draws on the alternate screen.
    pub screen: Option<UiScreen>,
    /// Show the model's reasoning or its summaries in the transcript.
    pub show_thinking: Option<bool>,
    /// How much of each tool call the transcript shows.
    pub transcript_detail: Option<TranscriptDetail>,
    /// Show the session's cost.
    pub show_costs: Option<bool>,
    /// Tips and hints while the agent works.
    pub tips: Option<bool>,
}

/// `agent-config.ui.screen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum UiScreen {
    /// In the terminal's scrollback.
    Inline,
    /// On the alternate screen.
    Fullscreen,
}

/// `agent-config.ui.transcript-detail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TranscriptDetail {
    /// The least.
    Low,
    /// The agent's middle level.
    Medium,
    /// Everything.
    High,
}

impl UiEntry {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}
