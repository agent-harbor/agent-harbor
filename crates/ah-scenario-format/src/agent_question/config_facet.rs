// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **configuration facet** of the capability model
//! (`specs/Agent-Capability-Model.md` § Configuration Facet; SAC-AREQ5 in
//! `specs/Shared-Agent-Configuration/README.md`).
//!
//! For each `(agent, version-scope)` and each Shared Agent Configuration key
//! (`commands`, `rules`, `effort`, `agents.codex.model-verbosity`, …) the model
//! records:
//!
//! - whether the agent hosts the key's values ([`ConfigSupport`]):
//!   `supported`, `partial` (with what is lost), `unsupported` (with the
//!   reason) or `unverified` (with the reason);
//! - the native form a value is delivered as ([`NativeForm`]), named by an
//!   identifier the translator renders;
//! - for a key with sub-features, each feature's support (a command
//!   template's `positional` or `shell` placeholders, its per-command
//!   `model`);
//! - the basis of the record ([`Basis`]): measured on a version, or
//!   documented in a source;
//! - for the Cursor CLI's `native` pass-through, the native paths its
//!   settings schema accepts (`known_paths`).
//!
//! The Shared Agent Configuration translator (`ah_agents::agent_config`), the
//! launch report, `ah agent-config preview` and the Extensions translator's
//! skill and MCP-server facets (`ah_agents::extensions_translate`) read
//! support and the native form **only** through a [`ConfigFacets`] table:
//! [`CONFIG_FACETS`], the authored one, unless a caller passes another (the
//! translator takes the table as a parameter of its target, so a test can
//! flip one record). Where a form is written (the locations under the three
//! delivery rules) and how its bytes are spelled stay with the translator,
//! which renders a value but never decides whether it is delivered.
//!
//! Versions resolve by the question registry's rules
//! ([`super::capabilities::resolve_version_scoped`]): an `Exact` entry wins,
//! else the newest `From` change point at or below the version, else an `Any`
//! fallback. A version no entry covers, an unknown version under `From`
//! entries only, and a key no entry records all answer
//! [`ConfigSupport::Unverified`]: the honest default, which delivers nothing.
//!
//! The keys are [`CONFIG_KEYS`], each covering one or more paths of the
//! `agent-config` schema; every launcher agent has a record for every key
//! (SAC-M10). The `commands` records (SAC-M2) and the `subagents` records
//! (SAC-M4) are below; every other key's are in
//! [`super::config_facet_records`], the `hooks` records SAC-M5's. [`config_facet_diff`] is the upkeep
//! workflow's configuration-facet check (ACM-AREQ1 step (b)): it compares
//! what a release was observed to do with the record.
//!
//! The session settings SAC-M7 delivers (effort, the per-agent model and
//! effort, `env`, context exclusion, the behaviour switches and the
//! user-scope `ui.*` keys) are recorded
//! in [`session_settings`], measured, with the [`NativeForm::Session`] form
//! the translator renders; they replace the seeded records of those pairs, so
//! the table still holds one record per agent and key.

pub mod agent_specific;
pub mod model_catalog;
pub mod promoted;
pub mod session_settings;

use ah_domain_types::AgentSoftware;

use super::capabilities::{VersionScope, resolve_version_scoped};

/// The facet key of user-defined slash commands (`agent-config.commands`).
pub const COMMANDS: &str = "commands";

/// The facet key of custom subagents (`agent-config.subagents`), whose
/// records ([`SUBAGENT_RECORDS`]) are in this file.
pub use super::config_facet_records::SUBAGENTS;

/// Whether an agent hosts a key, or one feature of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigSupport {
    /// The value takes effect in the agent as Agent Harbor means it.
    Supported,
    /// It takes effect with this loss.
    Partial(&'static str),
    /// The agent cannot host it: the reason.
    Unsupported(&'static str),
    /// Not established: the reason. Delivers nothing.
    Unverified(&'static str),
}

impl ConfigSupport {
    /// Whether a value with this support is delivered (fully or with a loss).
    pub fn delivers(self) -> bool {
        matches!(self, ConfigSupport::Supported | ConfigSupport::Partial(_))
    }
}

/// A native template syntax of user-defined commands
/// (`specs/Shared-Agent-Configuration/Commands.md` § Native forms).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TemplateDialect {
    /// Claude Code: `$ARGUMENTS`, **0-based** `$N`, `` !`cmd` `` and `@path`,
    /// each `!`/`@` form preceded by whitespace (measured: a `!` glued to the
    /// previous word is not run). `$` has no escape.
    Claude,
    /// Codex custom prompts: `$ARGUMENTS`, `$1`–`$9`, named `$UPPER`
    /// (`KEY=value`), `$$` for `$`.
    Codex,
    /// Gemini CLI and Qwen Code: `{{args}}`, `!{…}`, `@{…}`; no positional.
    Gemini,
    /// Cursor CLI: `$ARGUMENTS` and 1-based `$N` (split at spaces, quotes not
    /// grouped); no shell, no file; `$` has no escape.
    Cursor,
    /// OpenCode: `$ARGUMENTS`, 1-based `$N` (the last one takes the rest),
    /// `` !`cmd` ``; no file inclusion; `$` has no escape.
    OpenCode,
    /// Goose recipes: Jinja `{{ name }}` parameters; a slash command passes
    /// exactly one.
    Goose,
    /// Grok Build: `$ARGUMENTS` and **0-based** `$N` (split at whitespace,
    /// quotes not grouped); no shell, no file; `$` has no escape.
    Grok,
    /// `$ARGUMENTS` only (Copilot skills, ZCode and Muse plugin commands).
    ArgumentsOnly,
    /// No placeholder at all (a skill body taken verbatim).
    Verbatim,
}

/// The file a user-defined command becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandFile {
    /// Claude Code `commands/<ns>/<name>.md`.
    ClaudeCommand,
    /// Codex `prompts/<flat>.md`.
    CodexPrompt,
    /// Gemini CLI `commands/<ns>/<name>.toml`.
    GeminiToml,
    /// Qwen Code `commands/<ns>/<name>.md`.
    QwenMarkdown,
    /// Cursor `commands/<flat>.md`, plain Markdown.
    CursorMarkdown,
    /// OpenCode `commands/<ns>/<name>.md`.
    OpenCodeMarkdown,
    /// Goose recipe YAML (a slash command also needs a `slash_commands` entry
    /// in the user's `config.yaml`, which delivery never edits).
    GooseRecipe,
    /// A user-invocable skill `skills/<flat>/SKILL.md`.
    Skill {
        /// Whether the skill's frontmatter disables model invocation.
        manual_only: bool,
    },
    /// A flat `commands/<flat>.md` with frontmatter `description` and
    /// `argument-hint` (Grok Build's commands, ZCode's and Muse's plugin
    /// commands).
    FlatMarkdown,
}

/// The form a scoped rule (`agent-config.rules.<name>`) becomes
/// (`specs/Shared-Agent-Configuration/Instructions-and-Rules.md` § Native
/// forms). Each names the file kind and the frontmatter that carries the
/// rule's `apply` value; which `apply` values the agent honours is the
/// entry's `features` (`always`, `paths`, `model-decision`, `manual`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RuleFile {
    /// The agent has no scoped rules: an `always` rule is folded into the
    /// user-level instructions.
    Folded,
    /// Claude Code `rules/<name>.md`, `paths:` (a list of globs) for a
    /// path-scoped rule.
    ClaudeRule,
    /// GitHub Copilot CLI `instructions/<name>.instructions.md`, `applyTo:`
    /// (comma-separated globs; `**` for an `always` rule).
    CopilotInstructions,
    /// Cursor `rules/<name>.mdc`: `description`, `globs` (comma-separated) and
    /// `alwaysApply`.
    CursorMdc,
    /// Amp: a file `@`-mentioned from the user-level `AGENTS.md`, with
    /// `globs:` for a path-scoped rule (an `always` rule is folded).
    AmpInclude,
    /// Grok Build `rules/<name>.md`: plain Markdown, always loaded.
    GrokRule,
    /// Antigravity `rules/<name>.md` with `trigger:` (`always_on`, `glob`,
    /// `model_decision`, `manual`), plus `globs` or `description`; agy drops a
    /// rule without `trigger:`.
    AntigravityRule,
}

/// The native form a value is delivered as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NativeForm {
    /// A command file in a template dialect.
    Command {
        /// The file the command becomes.
        file: CommandFile,
        /// The template syntax inside it.
        dialect: TemplateDialect,
    },
    /// A scoped rule's file kind.
    Rule {
        /// The file the rule becomes.
        file: RuleFile,
    },
    /// Every other key's form: the channel, where in it, and how a value maps
    /// to the native one (`specs/Agent-Capability-Model.md` § Configuration
    /// Facet: "a settings path, a flag, a file kind and the syntax inside it,
    /// with the value mapping where it is not the identity").
    Native {
        /// The channel the value travels through.
        via: Via,
        /// Where in it, as the agent spells it (`permissions.deny` in the
        /// session's `--settings` file, `--effort`, `$CODEX_HOME/AGENTS.md`).
        at: &'static str,
        /// How a value maps to the native one.
        mapping: ValueMapping,
    },
    /// A subagent definition and how its tool set can be restricted.
    Subagent {
        /// The definition the subagent becomes.
        file: SubagentFile,
        /// How the definition restricts the subagent's tools.
        tools: ToolRestriction,
    },
    /// A session setting's flags, variables or settings keys and the native
    /// value of each shared value ([`session_settings::SessionForm`]), as
    /// measured for SAC-M7.
    Session(session_settings::SessionForm),
    /// Permission rules (`allow`, `ask`, `deny`) and the syntax they are
    /// written in (SAC-M6).
    PermissionRules {
        /// Where the rules go and how a rule is spelled.
        file: PermissionRuleFile,
    },
    /// Hook-shim registrations (`specs/Shared-Agent-Configuration/Hooks.md`
    /// § Native registration).
    Hooks {
        /// Where the agent reads the registration, as the agent spells it.
        at: &'static str,
        /// The registration the translator renders.
        registration: HookRegistration,
        /// The payload and answer spelling the shim translates.
        dialect: HookDialect,
        /// The agent's own upper bound on a hook's timeout, per neutral event,
        /// in seconds (`Hooks.md` § Timeouts). An event not listed has no cap.
        timeout_caps: &'static [(&'static str, u32)],
    },
    /// A shape of the keys SAC-M11 promoted that a [`NativeForm::Session`]
    /// form cannot state: a number and its conversion, a string, a list, a
    /// tool removal, the tool environment, a key table, the agent's own
    /// sandbox, language servers, output-style files
    /// ([`promoted::PromotedForm`]).
    Promoted(promoted::PromotedForm),
    /// An agent-specific key's form (SAC-M12;
    /// [`agent_specific::SpecificForm`]).
    AgentSpecific(agent_specific::SpecificForm),
    /// Where an agent's native pass-through goes (SAC-M12;
    /// [`agent_specific::NativeTarget`]).
    NativePassThrough(agent_specific::NativeTarget),
    /// The configuring step that makes the agent read the workspace's
    /// `AGENTS.md` when it does not read it natively (`agents-md`;
    /// `specs/Shared-Agent-Configuration/Instructions-and-Rules.md`
    /// § `agents-md`, steps 1 to 3).
    AgentsMd {
        /// The step.
        step: AgentsMdStep,
        /// Where, as the agent spells it.
        at: &'static str,
    },
}

/// The configuring steps of `agents-md`
/// (`specs/Shared-Agent-Configuration/Instructions-and-Rules.md`
/// § `agents-md`): an agent's facet record names at most one of them, the one
/// its own instruction mechanism offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AgentsMdStep {
    /// Step 1: the agent's context file-name setting lists `AGENTS.md`, in a
    /// settings document the session owns.
    Setting,
    /// Step 2: an `@`-import of each `AGENTS.md`, by absolute path, in an
    /// instruction file private to the session (never the agent's
    /// user-level file in its shared home).
    Import,
    /// Step 3: the text of each `AGENTS.md` the agent does not read, copied
    /// at launch into an instruction file private to the session.
    Copy,
}

impl AgentsMdStep {
    /// The step's name in the launch report.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Setting => "setting",
            Self::Import => "import",
            Self::Copy => "copy",
        }
    }
}

/// Where an agent reads the hook shim's registration
/// (`specs/Shared-Agent-Configuration/Hooks.md` § Native registration). The
/// translator renders each form and owns its location.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookRegistration {
    /// Claude Code: `hooks` of the process settings the launch passes with
    /// `--settings`, after Agent Harbor's own.
    ClaudeSettingsFlag,
    /// Codex CLI: the one `-c hooks={…}` override of the launch (its
    /// session-flags configuration layer), after Agent Harbor's own entries,
    /// each with its `hooks.state` trust hash.
    CodexConfigFlag,
    /// Muse Code: `-c hooks.<Event>=[…]` overrides of the launch.
    MuseConfigFlag,
    /// Gemini CLI: a session-private extension,
    /// `$GEMINI_CLI_HOME/.gemini/extensions/<name>/` with
    /// `gemini-extension.json` and `hooks/hooks.json`.
    GeminiExtension,
    /// Qwen Code: a session-private extension, `~/.qwen/extensions/<name>/`
    /// with `qwen-extension.json` and `hooks/hooks.json`.
    QwenExtension,
    /// Grok Build: `$GROK_HOME/hooks/<name>.json` (Claude Code's shape).
    GrokHooksFile,
    /// Copilot CLI: `$COPILOT_HOME/hooks/<name>.json` (`version: 1`).
    CopilotHooksFile,
    /// Cursor CLI: the workspace's project `.cursor/hooks.json`, untracked
    /// and absent before the launch (delivery rule 3).
    CursorProjectHooks,
    /// Goose: a session-private Open Plugins plugin,
    /// `~/.agents/plugins/<name>/hooks/hooks.json`.
    GoosePlugin,
    /// Antigravity CLI: a session-private plugin,
    /// `~/.gemini/config/plugins/<name>/` with `plugin.json` and `hooks.json`.
    AntigravityPlugin,
    /// OpenCode: a generated plugin, `$XDG_CONFIG_HOME/opencode/plugins/<name>.ts`.
    OpenCodePlugin,
    /// Amp: a generated plugin, `$XDG_CONFIG_HOME/amp/plugins/<name>.ts`.
    AmpPlugin,
    /// ZCode: `hooks` (`enabled`, `events`) of `~/.zcode/cli/config.json`.
    /// Rendered only: it has no session-private location.
    ZcodeConfig,
}

/// How the shim reads an agent's hook payload and spells its answer
/// (`Hooks.md` § Shim translation).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookDialect {
    /// Claude Code's payload (`hook_event_name`, `tool_name`, `tool_input`,
    /// `tool_use_id`); exit 2 denies with standard error as the reason. Qwen
    /// Code and ZCode send the same members.
    Claude,
    /// Codex CLI: Claude's spelling; `exec_command` is reported as `Bash`,
    /// `tool_response` is a string.
    Codex,
    /// Gemini CLI: Claude's field names with Gemini's event and tool names
    /// (`BeforeTool`, `run_shell_command`), no call id.
    Gemini,
    /// Grok Build: camelCase fields (`toolName`, `toolInput`, `sessionId`)
    /// beside Claude's snake_case aliases, Grok's tool names.
    Grok,
    /// Muse Code: Claude's spelling with lowercase tool names; a
    /// `tool_response` serialized into a string.
    Muse,
    /// Kimi Code: Claude's spelling with `tool_call_id`, `tool_output` and a
    /// `prompt` of content parts.
    Kimi,
    /// OpenCode: the generated plugin's `{"hook", "input", "output"}`; the
    /// plugin throws on a deny.
    OpenCode,
    /// Amp: the generated plugin's `{"name", "event"}`; the plugin returns a
    /// rejection on a deny.
    Amp,
    /// Cursor CLI: Claude's tool members, `conversation_id`,
    /// `workspace_roots`, Cursor's camelCase events; a JSON
    /// `{"permission": "deny"}` beside exit 2.
    Cursor,
    /// Copilot CLI: camelCase (`toolName`, `toolArgs` as a JSON string),
    /// Copilot's events; a JSON `{"permissionDecision": "deny"}` beside a
    /// non-zero exit.
    Copilot,
    /// Goose: Claude's tool members, the event as `event`, the directory as
    /// `working_dir`, the prompt as `message`; exit 2 denies.
    Goose,
    /// Antigravity CLI: camelCase (`hookEventName`, `conversationId`,
    /// `toolCall {id, name, args}`); answers are JSON only.
    Antigravity,
}

impl HookDialect {
    /// The spelling recorded in a session's hook snapshot.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Gemini => "gemini",
            Self::Grok => "grok",
            Self::Muse => "muse",
            Self::Kimi => "kimi",
            Self::OpenCode => "opencode",
            Self::Amp => "amp",
            Self::Cursor => "cursor",
            Self::Copilot => "copilot",
            Self::Goose => "goose",
            Self::Antigravity => "antigravity",
        }
    }

    /// Every dialect.
    pub const ALL: [HookDialect; 12] = [
        Self::Claude,
        Self::Codex,
        Self::Gemini,
        Self::Grok,
        Self::Muse,
        Self::Kimi,
        Self::OpenCode,
        Self::Amp,
        Self::Cursor,
        Self::Copilot,
        Self::Goose,
        Self::Antigravity,
    ];

    /// The dialect [`Self::id`] spells.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|dialect| dialect.id() == id)
    }
}

impl NativeForm {
    /// Where a `Native` or `Hooks` form is delivered, as the agent spells
    /// it; `None` for a command or subagent form (its file kind says it).
    pub fn at(self) -> Option<&'static str> {
        match self {
            NativeForm::Native { at, .. } | NativeForm::Hooks { at, .. } => Some(at),
            NativeForm::Session(form) => Some(form.at()),
            NativeForm::Promoted(form) => Some(form.at()),
            NativeForm::AgentSpecific(form) => Some(form.at()),
            NativeForm::NativePassThrough(target) => Some(target.at()),
            NativeForm::AgentsMd { at, .. } => Some(at),
            NativeForm::Command { .. }
            | NativeForm::Subagent { .. }
            | NativeForm::Rule { .. }
            | NativeForm::PermissionRules { .. } => None,
        }
    }
}

/// The channel a non-command value travels through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Via {
    /// A file of its own (an instruction file, a rule file, a skill, a
    /// generated plugin).
    File,
    /// A key in a settings document the launch owns.
    Setting,
    /// A launch argument.
    Argument,
    /// A variable in the agent process's environment.
    Environment,
}

/// How an Agent Harbor value maps to the native one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueMapping {
    /// The same value.
    Identity,
    /// A boolean inverted (`tips = false` is `hideTips = true`).
    Inverted,
    /// A conversion, described (an effort level renamed, a unit converted).
    Converted(&'static str),
}

/// The definition a custom subagent becomes
/// (`specs/Shared-Agent-Configuration/Subagents.md` § Native forms).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubagentFile {
    /// Claude Code: one entry of the `--agents '<json>'` launch argument
    /// (`description`, `prompt`, `tools`, `disallowedTools`, `model`,
    /// `effort`, `maxTurns`, `skills`).
    ClaudeAgentsJson,
    /// Grok Build and Muse: one entry of an `--agents '<json>'` launch
    /// argument in Claude Code's shape.
    AgentsJsonFlag,
    /// Codex: `agents/<name>.toml` (`name`, `description`,
    /// `developer_instructions`, `model`, `model_reasoning_effort`).
    CodexAgentToml,
    /// Gemini CLI: `agents/<name>.md`, frontmatter `name`, `description`,
    /// `tools`, `model`, `max_turns`.
    GeminiAgentMarkdown,
    /// Qwen Code: `agents/<name>.md`, frontmatter `name`, `description`,
    /// `tools`, `disallowedTools`, `model`.
    QwenAgentMarkdown,
    /// GitHub Copilot CLI: `agents/<name>.agent.md`, frontmatter `name`,
    /// `description`, `tools`, `model`, `reasoningEffort`.
    CopilotAgentMarkdown,
    /// Cursor: `agents/<name>.md`, frontmatter `name`, `description`,
    /// `model`, `readonly`.
    CursorAgentMarkdown,
    /// OpenCode: `agents/<name>.md`, frontmatter `description`,
    /// `mode: subagent`, `model`, `permission`.
    OpenCodeAgentMarkdown,
    /// Antigravity CLI: `agents/<name>.md`, frontmatter `name`,
    /// `description`, `tools`, `model`, `skills`, `mcpServers`.
    AntigravityAgentMarkdown,
}

/// How a subagent definition restricts the subagent's tools. Which native
/// tool names spell each neutral tool, and what a switch removes, are the
/// launcher's per-agent tool mapping (`ah_agents::agent_config::tools`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolRestriction {
    /// An allow list and a deny list of native tool names (Claude Code's
    /// `tools` and `disallowedTools`).
    AllowAndDenyLists,
    /// An allow list of native tool names only.
    AllowList,
    /// Permission rules that deny every tool (`"*": deny`) and allow named
    /// permission keys (OpenCode); tools sharing a key are allowed together.
    PermissionAllowList,
    /// One switch that removes a fixed group of tools (Cursor's `readonly`).
    ReadOnlySwitch,
    /// No per-subagent restriction: the subagent has the main agent's tools.
    None,
}

/// Where an agent's permission rules go and how one is spelled
/// (`specs/Shared-Agent-Configuration/Permissions.md` § Native forms). Which
/// native tool names spell a neutral tool is the launcher's tool mapping
/// (`ah_agents::agent_config::tools`); how a shell pattern is matched follows
/// from the kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PermissionRuleFile {
    /// Claude Code: `permissions.{allow,ask,deny}` of the process's
    /// `--settings` document: `Bash(<glob>)` (`*` anywhere), `Read(<glob>)`
    /// and `Edit(<glob>)` (an `Edit` path rule covers the `Write` tool too),
    /// bare tool names and `mcp__<server>[__<tool>]`.
    ClaudeSettings,
    /// Codex: Starlark `prefix_rule(pattern=[…], decision=…)` lines in a
    /// `.rules` file of the workspace's `.codex/rules/`: a shell rule matches
    /// a command whose leading words are the pattern's.
    CodexPrefixRules,
    /// Gemini CLI: a policy TOML (`[[rule]] toolName`, `commandRegex`,
    /// `decision`, `priority`) in a directory named with `--policy`, at the
    /// user tier.
    GeminiPolicy,
    /// OpenCode: the `permission` object of `OPENCODE_CONFIG_CONTENT`
    /// (`<key>: <action>` or `<key>: {<glob>: <action>}`), the last matching
    /// pattern deciding.
    OpenCodePermission,
    /// Grok Build: `--allow <rule>` and `--deny <rule>` launch arguments in
    /// Claude Code's rule syntax (`Bash(<glob>)`).
    GrokFlags,
    /// Copilot CLI: `--deny-tool <kind>(<argument>)` launch arguments
    /// (`copilot help permissions`: `shell(…)`, `write(…)`, `read(…)`,
    /// `<mcp-server>(…)`, `url(…)`); a deny holds even under
    /// `--allow-all-tools`.
    CopilotFlags,
}

/// What a record rests on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    /// Measured on the installed agent.
    Measured {
        /// The version measured, as the agent printed it.
        version: &'static str,
        /// Where the measurement is recorded.
        record: &'static str,
    },
    /// Taken from documentation or source, not measured.
    Documented {
        /// The document, source or decision.
        source: &'static str,
        /// When it was read (`YYYY-MM-DD`).
        date: &'static str,
    },
}

/// One record: an agent's support of one key within a version scope.
#[derive(Debug, Clone)]
pub struct ConfigFacetEntry {
    /// The agent the record describes.
    pub agent: AgentSoftware,
    /// The versions it covers.
    pub versions: VersionScope,
    /// The key, relative to `agent-config.` (`commands`,
    /// `agents.codex.model-verbosity`).
    pub key: &'static str,
    /// Whether the agent hosts the key's values.
    pub support: ConfigSupport,
    /// The form a value is delivered as. `None` when the agent has none (an
    /// unsupported record may still name the form the agent would read, to
    /// say what delivery cannot reach).
    pub native_form: Option<NativeForm>,
    /// Each sub-feature's support; a feature not listed is unverified.
    pub features: &'static [(&'static str, ConfigSupport)],
    /// For the Cursor CLI's `native` pass-through: the native paths its
    /// settings schema accepts at these versions, to which the pass-through is
    /// limited (Cursor discards its whole `cli-config.json` on one unknown
    /// value). Empty for every other record.
    pub known_paths: &'static [&'static str],
    /// What the record rests on.
    pub basis: Basis,
}

/// No `known_paths`.
pub(super) const NO_PATHS: &[&str] = &[];

/// Where the SAC-M2 measurements are recorded.
const SAC_M2_MEASUREMENTS: &str = "milestones/2026-12-04-Shared-Agent-Configuration.milestones.org, SAC-M2 Implementation \
     Details: Measurements (2026-12-04)";

/// Where the SAC-M8 measurements of Copilot CLI's command, subagent and
/// permission forms are recorded.
const SAC_M8_MEASUREMENTS: &str = "milestones/2026-12-04-Shared-Agent-Configuration.milestones.org, SAC-M8 Implementation \
     Details: Copilot CLI measurements (arch, 2026-12-08)";

const fn measured_sac_m8(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: SAC_M8_MEASUREMENTS,
    }
}

/// Where the SAC-M9 measurements of the Antigravity GUI (Antigravity.app
/// 2.39.0 and 2.41.1, macOS 26.5.1; its user-level locations on 2.41.1,
/// 2026-12-17) are recorded.
pub const SAC_M9_MEASUREMENTS: &str = "milestones/2026-12-04-Shared-Agent-Configuration.milestones.org, SAC-M9 Implementation \
     Details: Antigravity GUI measurements (macOS 26.5.1, 2026-12-16)";

/// The first Antigravity GUI release SAC-M9 measured
/// (`CFBundleShortVersionString` of `/Applications/Antigravity.app`, which
/// the launcher reports); 2.41.1 was measured too.
pub const ANTIGRAVITY_GUI_MEASURED_VERSION: &str = "2.39.0";

/// The first Antigravity GUI release on which SAC-M9 observed the
/// application load a rule with each of the four triggers Agent Harbor
/// writes (`always_on`, `glob`, `model_decision`, `manual`): 2.41.1. On
/// 2.39.0 only `always_on` was observed, so the `rules` record holds from
/// this release, and a release from 2.39.0 to before it reads `unverified`
/// for rules (its `commands` record still holds from
/// [`ANTIGRAVITY_GUI_MEASURED_VERSION`]).
pub const ANTIGRAVITY_GUI_RULES_VERSION: &str = "2.41.1";

/// A record measured on Antigravity GUI `version` in SAC-M9.
pub(super) const fn measured_sac_m9(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: SAC_M9_MEASUREMENTS,
    }
}

/// Where the SAC-M9 measurements of the Cursor GUI are recorded.
pub const SAC_M9_CURSOR_MEASUREMENTS: &str = "milestones/2026-12-04-Shared-Agent-Configuration.milestones.org, SAC-M9 \
     Implementation Details: Cursor GUI measurements (3.35.4, 2026-12-18)";

/// The first Cursor GUI release SAC-M9 ran: Cursor 3.35.4
/// (`CFBundleShortVersionString` of the installed bundle, which the launcher
/// reports), also distributed as "Grok Build" (`/Applications/Grok
/// Build.app`, Homebrew cask `grok-build-app`) with Cursor's bundle
/// identifier `com.todesktop.230313mzl4w4u92` (`ah_agents::cursor_gui_app`).
///
/// Measured on macOS 26.5.1 by `sac_m9_gui_launchers_rule3_delivery_cursor`
/// (`crates/ah-agents/tests/agent_config_sac_m9.rs`), signed out, on an
/// isolated instance (`ah_agents::cursor_gui_app::IsolatedInstance`):
///
/// - a command `<name>.md` in `$HOME/.cursor/commands/` of the home the
///   application runs with, or in the workspace folder's
///   `.cursor/commands/`, is listed in the composer's slash menu as
///   `/<name>` and in the Customize view's Commands list, under "User" for
///   the home and under the open workspaces for the workspace;
/// - a rule `.cursor/rules/<name>.mdc` of the workspace folder, whatever its
///   `alwaysApply`, `globs` or `description`, is listed in the Customize
///   view's Rules list under the open workspaces. Applying a rule in a turn
///   needs a sign-in and a submitted prompt, which a test never makes: the
///   rule's type follows the bundle's code (`alwaysApply` always, `globs`
///   attached to matching files, `description` alone fetched by the agent,
///   none manual), read from `extensions/cursor-agent-exec/dist/main.js`;
/// - the bundle also reads `$HOME/.claude/commands/` and a workspace
///   folder's `.claude/commands/`, recursively, `*.md` and `*.txt`, the name
///   the file's without its extension; a `.cursor/commands` file is taken
///   verbatim; rules come from `.cursor/rules/**/*.mdc` of the workspace
///   folder and every ancestor, with `AGENTS.md` and `.cursorrules`; Cursor
///   reads no user-level rule file (its "User Rules" are its server's).
///
/// The 3.35.3 bundle reads the same locations (its code excerpts were found
/// again in 3.35.4, the same modulo minified names); 3.35.3 was not run.
pub const CURSOR_GUI_MEASURED_VERSION: &str = "3.35.4";

/// A record measured on Cursor GUI `version` in SAC-M9.
pub(super) const fn measured_sac_m9_cursor(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: SAC_M9_CURSOR_MEASUREMENTS,
    }
}

/// Why a Cursor GUI record other than `commands` and `rules` is
/// `unverified`: SAC-M9 measured those two keys only.
pub(super) const CURSOR_GUI_NOT_MEASURED_KEY: &str = "not measured: SAC-M9 measured the Cursor \
     GUI's commands and rules only (3.35.4)";

/// Why a template feature of the Cursor GUI's commands is `unverified`.
const CURSOR_GUI_COMMAND_NOT_RUN: ConfigSupport = ConfigSupport::Unverified(
    "not measured: running a command in the Cursor GUI needs a sign-in, which a test never makes",
);

/// Why a Cursor GUI `commands` or `rules` record before
/// [`CURSOR_GUI_MEASURED_VERSION`] is `unverified`.
pub(super) const CURSOR_GUI_EARLIER_RELEASE: &str =
    "not measured: Cursor GUI releases before 3.35.4 were not run";

/// Why an Antigravity GUI record other than `commands` and `rules` is
/// `unverified`: SAC-M9 measured those two keys only.
pub(super) const ANTIGRAVITY_GUI_NOT_MEASURED: &str = "not measured: SAC-M9 measured \
     the Antigravity GUI's commands and rules only (2.39.0, 2.41.1)";

/// Why a session setting is `unsupported` in the Antigravity GUI. The
/// launcher (`ah_agents::antigravity_gui`) starts the one shared application
/// with `open -a` and no flag or variable of the session's, and the
/// application reads its settings from `~/.gemini/config/` (`config.json`,
/// `projects/`; Antigravity 2.39.0's `dist/paths.js`), which every session of
/// the application shares and Agent Harbor never writes for a session.
pub(super) const ANTIGRAVITY_GUI_NO_SESSION_SETTINGS: &str = "no-session-private-location: the \
     Antigravity GUI is one running application whose settings (~/.gemini/config) every session \
     shares, and its launcher passes it no setting of the session's own";

/// Why an MCP server is `unsupported` in the Antigravity GUI (SEC-915): the
/// application reads its MCP servers from the user's own
/// `~/.gemini/config/mcp_config.json` (and a plugin's), the launcher reaches
/// the user's own application, and it writes nothing in the user's
/// `~/.gemini`.
pub(super) const ANTIGRAVITY_GUI_NO_SESSION_MCP: &str = "no-session-private-location: the \
     Antigravity GUI reads MCP servers from the user's own ~/.gemini/config/mcp_config.json, \
     which an `ah antigravity` launch never writes";

/// The basis of an Antigravity GUI record that follows from how the launcher
/// starts the application rather than from one release.
pub(super) const ANTIGRAVITY_GUI_LAUNCHER: Basis = Basis::Documented {
    source: "the Antigravity GUI launcher (crates/ah-agents/src/antigravity_gui.rs: `open -a`, \
             no session flags) and Antigravity 2.39.0's bundled sources (app.asar dist/paths.js)",
    date: "2026-12-16",
};

/// The `commands` feature that says whether a headless launch expands a
/// command. A record that lists it `unsupported` delivers commands to an
/// interactive launch only: a headless launch reports them `unsupported`
/// with the reason, and a launch whose mode is unknown (`ah agent-config
/// preview`) `partial`. A record that does not list it expands commands in
/// both modes.
pub const COMMAND_HEADLESS: &str = "headless";

/// Copilot CLI 1.0.105's own slash commands (`copilot help commands`,
/// 2026-12-08). A skill with one of these names is shadowed: the built-in
/// runs instead (measured with `/review`, which started Copilot CLI's
/// code-review agent and never the skill), so a command of that name is not
/// delivered to Copilot CLI.
pub const COPILOT_BUILT_IN_COMMANDS: &[&str] = &[
    "add-dir",
    "agent",
    "allow-all",
    "app",
    "ask",
    "autopilot",
    "changelog",
    "chronicle",
    "clear",
    "collect-debug-logs",
    "compact",
    "computer",
    "context",
    "copy",
    "cwd",
    "delegate",
    "diagnose",
    "diff",
    "env",
    "exit",
    "experimental",
    "feedback",
    "fleet",
    "footer",
    "fork",
    "help",
    "ide",
    "init",
    "instructions",
    "keep-alive",
    "limits",
    "list-dirs",
    "login",
    "logout",
    "lsp",
    "mcp",
    "memory",
    "model",
    "move",
    "new",
    "permissions",
    "plan",
    "plugin",
    "pr",
    "refine",
    "remote",
    "rename",
    "research",
    "reset-allowed-tools",
    "restart",
    "resume",
    "review",
    "rewind",
    "rubber-duck",
    "sandbox",
    "search",
    "security-review",
    "session",
    "settings",
    "share",
    "skills",
    "statusline",
    "subagents",
    "tasks",
    "terminal-setup",
    "theme",
    "update",
    "usage",
    "user",
    "version",
    "vim",
    "voice",
    "worktree",
];

/// The agent's own slash command of `native_name` (without its `/`), if a
/// command delivered under that name would be shadowed by it. Only Copilot
/// CLI's list is recorded ([`COPILOT_BUILT_IN_COMMANDS`]).
pub fn shadowing_built_in_command(agent: AgentSoftware, native_name: &str) -> bool {
    match agent {
        AgentSoftware::Copilot => COPILOT_BUILT_IN_COMMANDS.contains(&native_name),
        _ => false,
    }
}

/// The native-forms table of the commands page, for rows with no measurement.
const COMMANDS_TABLE: Basis = Basis::Documented {
    source: "specs/Shared-Agent-Configuration/Commands.md § Native forms",
    date: "2026-12-04",
};

const fn measured(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: SAC_M2_MEASUREMENTS,
    }
}

const fn command(file: CommandFile, dialect: TemplateDialect) -> Option<NativeForm> {
    Some(NativeForm::Command { file, dialect })
}

/// The command features no row has measured.
const NO_FEATURES: &[(&str, ConfigSupport)] = &[];

/// The reason a command form has no per-command model field.
const NO_COMMAND_MODEL: ConfigSupport =
    ConfigSupport::Unsupported("the agent's command form has no per-command model");

/// The authored `commands` records (`specs/Agent-Capability-Model.md`
/// § Configuration Facet), measured in SAC-M2. Every other key's records are
/// [`super::config_facet_records::RECORDS`]; [`CONFIG_FACETS`] reads both.
pub const COMMAND_RECORDS: &[ConfigFacetEntry] = &[
    // Claude Code: `.claude/commands/` of a directory named with `--add-dir`
    // lists bare `/<name>` and expands the template.
    ConfigFacetEntry {
        agent: AgentSoftware::Claude,
        versions: VersionScope::From("2.1.322"),
        key: COMMANDS,
        support: ConfigSupport::Supported,
        native_form: command(CommandFile::ClaudeCommand, TemplateDialect::Claude),
        features: &[
            ("arguments", ConfigSupport::Supported),
            ("positional", ConfigSupport::Supported),
            ("shell", ConfigSupport::Supported),
            (
                "file",
                ConfigSupport::Partial(
                    "the file reaches the model as an attachment, not inline text",
                ),
            ),
            ("model", ConfigSupport::Supported),
            // SAC-M4 measurement (2026-12-06): with `context: fork` and
            // `agent: <subagent>` the command's request is made as that
            // subagent (its prompt and tools) and the main conversation makes
            // none; `agent` without `context: fork` runs in the main
            // conversation.
            ("subagent", ConfigSupport::Supported),
        ],
        known_paths: NO_PATHS,
        basis: measured("2.1.322 (Claude Code)"),
    },
    // Codex removed custom prompts in rust-v0.118.0 (openai/codex
    // 48144a7fa4); 0.167.1 answers `/prompts:<name>` "Unrecognized command".
    ConfigFacetEntry {
        agent: AgentSoftware::Codex,
        versions: VersionScope::From("0.118.0"),
        key: COMMANDS,
        support: ConfigSupport::Unsupported(
            "Codex removed custom prompts in 0.118.0; measured on 0.167.1 (2026-12-04): \
             `/prompts:<name>` is an unrecognized command",
        ),
        native_form: None,
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: measured("codex-cli 0.167.1"),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Codex,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified(
            "Codex releases before 0.118.0 read $CODEX_HOME/prompts, but none was measured, \
             and an unknown Codex version may be one without them",
        ),
        native_form: command(CommandFile::CodexPrompt, TemplateDialect::Codex),
        features: &[("model", NO_COMMAND_MODEL)],
        known_paths: NO_PATHS,
        basis: Basis::Documented {
            source: "openai/codex 48144a7fa4 (custom prompts removed in rust-v0.118.0)",
            date: "2026-12-04",
        },
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Gemini,
        versions: VersionScope::From("0.68.0"),
        key: COMMANDS,
        support: ConfigSupport::Supported,
        native_form: command(CommandFile::GeminiToml, TemplateDialect::Gemini),
        features: &[
            ("arguments", ConfigSupport::Supported),
            (
                "positional",
                ConfigSupport::Unsupported("Gemini CLI has no positional placeholder"),
            ),
            (
                "shell",
                ConfigSupport::Partial(
                    "the agent asks before running it unless the session auto-approves, and \
                     appends a `[Shell command … terminated by signal 0]` note to the output",
                ),
            ),
            ("file", ConfigSupport::Supported),
            ("model", NO_COMMAND_MODEL),
            (
                "subagent",
                ConfigSupport::Unsupported(
                    "a Gemini CLI 0.68.0 command file has only `prompt` and `description` \
                     (`FileCommandLoader`)",
                ),
            ),
        ],
        known_paths: NO_PATHS,
        basis: measured("0.68.0"),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Qwen,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified("Qwen Code is not installed on the measuring host"),
        native_form: command(CommandFile::QwenMarkdown, TemplateDialect::Gemini),
        features: &[("model", NO_COMMAND_MODEL)],
        known_paths: NO_PATHS,
        basis: COMMANDS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::CursorCli,
        versions: VersionScope::From("2026.11.10-731fb78"),
        key: COMMANDS,
        support: ConfigSupport::Supported,
        native_form: command(CommandFile::CursorMarkdown, TemplateDialect::Cursor),
        features: &[
            ("arguments", ConfigSupport::Supported),
            (
                "positional",
                ConfigSupport::Partial("quoted arguments are split at spaces"),
            ),
            (
                "shell",
                ConfigSupport::Unsupported("Cursor CLI does not run shell commands in a command"),
            ),
            (
                "file",
                ConfigSupport::Unsupported("Cursor CLI does not include files in a command"),
            ),
            ("model", NO_COMMAND_MODEL),
        ],
        known_paths: NO_PATHS,
        basis: measured("2026.11.10-731fb78"),
    },
    // SAC-M9 (`CURSOR_GUI_MEASURED_VERSION`): the application lists the
    // command in its slash menu, from the home it runs with (rule 2) and from
    // the workspace (rule 3). Running a command needs a sign-in, so how it
    // expands a template was not observed: the template features stay
    // unverified.
    ConfigFacetEntry {
        agent: AgentSoftware::Cursor,
        versions: VersionScope::From(CURSOR_GUI_MEASURED_VERSION),
        key: COMMANDS,
        support: ConfigSupport::Supported,
        native_form: command(CommandFile::CursorMarkdown, TemplateDialect::Cursor),
        features: &[
            ("arguments", CURSOR_GUI_COMMAND_NOT_RUN),
            ("positional", CURSOR_GUI_COMMAND_NOT_RUN),
            ("shell", CURSOR_GUI_COMMAND_NOT_RUN),
            ("file", CURSOR_GUI_COMMAND_NOT_RUN),
            ("model", NO_COMMAND_MODEL),
        ],
        known_paths: NO_PATHS,
        basis: measured_sac_m9_cursor(CURSOR_GUI_MEASURED_VERSION),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Cursor,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified(CURSOR_GUI_EARLIER_RELEASE),
        native_form: command(CommandFile::CursorMarkdown, TemplateDialect::Cursor),
        features: &[("model", NO_COMMAND_MODEL)],
        known_paths: NO_PATHS,
        basis: COMMANDS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Opencode,
        versions: VersionScope::From("1.19.5"),
        key: COMMANDS,
        support: ConfigSupport::Supported,
        native_form: command(CommandFile::OpenCodeMarkdown, TemplateDialect::OpenCode),
        features: &[
            ("arguments", ConfigSupport::Supported),
            (
                "positional",
                ConfigSupport::Partial(
                    "the last positional placeholder receives the remaining words",
                ),
            ),
            ("shell", ConfigSupport::Supported),
            (
                "file",
                ConfigSupport::Unsupported("OpenCode does not include files in a command"),
            ),
            ("model", ConfigSupport::Supported),
            // SAC-M4 measurement (2026-12-06): with `agent: <subagent>` and
            // `subtask: true` the expanded template runs as that subagent (its
            // tools only), which the main conversation sees as a `task` call.
            ("subagent", ConfigSupport::Supported),
        ],
        known_paths: NO_PATHS,
        basis: measured("1.19.5"),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Goose,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified(
            "Goose is not installed on the measuring host, and its slash commands need a \
             `slash_commands` entry in the user's config.yaml, which delivery never edits",
        ),
        native_form: command(CommandFile::GooseRecipe, TemplateDialect::Goose),
        features: &[("model", NO_COMMAND_MODEL)],
        known_paths: NO_PATHS,
        basis: COMMANDS_TABLE,
    },
    // SAC-M8 measurement (Copilot CLI 1.0.105, arch, 2026-12-08): a skill
    // `$COPILOT_HOME/skills/<name>/SKILL.md` with `disable-model-invocation:
    // true` is listed by `copilot skill list`; given as the interactive
    // launch's prompt (`--interactive "/<name> src/lib.rs"`) it is invoked
    // (`skill.invoked`, `trigger: user-invoked`) and the user turn carries
    // the template with `$ARGUMENTS` replaced. The same line as the headless
    // prompt (`--prompt`) is sent to the model as typed. A skill named like
    // one of Copilot CLI's own slash commands never runs: `/review` started
    // the built-in code-review agent in both modes
    // ([`COPILOT_BUILT_IN_COMMANDS`]). Supported in the interactive session
    // only ([`COMMAND_HEADLESS`]).
    ConfigFacetEntry {
        agent: AgentSoftware::Copilot,
        versions: VersionScope::From("1.0.105"),
        key: COMMANDS,
        support: ConfigSupport::Supported,
        native_form: command(
            CommandFile::Skill { manual_only: true },
            TemplateDialect::ArgumentsOnly,
        ),
        features: &[
            (
                COMMAND_HEADLESS,
                ConfigSupport::Unsupported(
                    "Copilot CLI 1.0.105 expands a skill only in its interactive session; a \
                     headless launch (`--prompt`) sends the typed line to the model unexpanded",
                ),
            ),
            ("arguments", ConfigSupport::Supported),
            (
                "positional",
                ConfigSupport::Unsupported("Copilot CLI has no positional placeholder"),
            ),
            (
                "shell",
                ConfigSupport::Unverified("not measured on Copilot CLI 1.0.105"),
            ),
            (
                "file",
                ConfigSupport::Unverified("not measured on Copilot CLI 1.0.105"),
            ),
            ("model", NO_COMMAND_MODEL),
        ],
        known_paths: NO_PATHS,
        basis: measured_sac_m8("1.0.105"),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Copilot,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified("Copilot CLI releases before 1.0.105 were not measured"),
        native_form: command(
            CommandFile::Skill { manual_only: true },
            TemplateDialect::ArgumentsOnly,
        ),
        features: &[("model", NO_COMMAND_MODEL)],
        known_paths: NO_PATHS,
        basis: COMMANDS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Amp,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified(
            "Amp 0.0.1794369644 lists a skill from the session home's .config/amp/skills and \
             the workspace's .agents/skills (`amp skill list`, 2026-12-04), but invoking it \
             needs a logged-in Amp, which the measuring host does not have",
        ),
        native_form: command(
            CommandFile::Skill { manual_only: false },
            TemplateDialect::Verbatim,
        ),
        features: &[("model", NO_COMMAND_MODEL)],
        known_paths: NO_PATHS,
        basis: COMMANDS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Zcode,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified(
            "not measured: a ZCode probe may open its GUI, so none is run",
        ),
        native_form: command(CommandFile::FlatMarkdown, TemplateDialect::ArgumentsOnly),
        features: &[("model", NO_COMMAND_MODEL)],
        known_paths: NO_PATHS,
        basis: COMMANDS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Grok,
        versions: VersionScope::From("1.0.77"),
        key: COMMANDS,
        support: ConfigSupport::Supported,
        native_form: command(CommandFile::FlatMarkdown, TemplateDialect::Grok),
        features: &[
            ("arguments", ConfigSupport::Supported),
            (
                "positional",
                ConfigSupport::Partial("arguments are split at whitespace; quotes do not group"),
            ),
            (
                "shell",
                ConfigSupport::Unsupported("Grok Build does not run shell commands in a command"),
            ),
            (
                "file",
                ConfigSupport::Unsupported("Grok Build does not include files in a command"),
            ),
            ("model", NO_COMMAND_MODEL),
        ],
        known_paths: NO_PATHS,
        basis: measured("1.0.77"),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::AntiGravity,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified(
            "Antigravity CLI 1.5.5 loaded no skill from any documented location against a \
             local test backend (2026-12-04), so no command could be observed",
        ),
        native_form: command(
            CommandFile::Skill { manual_only: false },
            TemplateDialect::Verbatim,
        ),
        features: &[("model", NO_COMMAND_MODEL)],
        known_paths: NO_PATHS,
        basis: COMMANDS_TABLE,
    },
    // SAC-M9 measurement (Antigravity.app 2.39.0 and 2.41.1, macOS 26.5.1,
    // 2026-12-16): a skill `.agents/skills/<name>/SKILL.md` (frontmatter
    // `name` equal to the folder and a `description`) in an untracked,
    // excluded path of a git workspace is listed by the application's own
    // language server (`GetAllSkills` for the workspace, discovery category
    // workspace), beside its built-in skills; the bundled guide calls every
    // skill a `/<name>` command typed in the chat box. On 2.41.1 a skill
    // `$HOME/.gemini/config/skills/<name>/SKILL.md` is listed too (global
    // scope, 2026-12-17), which the launcher uses (rule 2) only when the
    // application instance runs with the session's own home. Workflows
    // (`.agents/workflows/*.md`) are deprecated in 2.39.0. The chat box and
    // its slash-command list (`GetSlashCommands`) need a model, which needs a
    // Google sign-in, so expanding a command was not observed: the template
    // features stay unverified.
    ConfigFacetEntry {
        agent: AgentSoftware::Antigravity,
        versions: VersionScope::From(ANTIGRAVITY_GUI_MEASURED_VERSION),
        key: COMMANDS,
        support: ConfigSupport::Supported,
        native_form: command(
            CommandFile::Skill { manual_only: false },
            TemplateDialect::Verbatim,
        ),
        features: &[
            (
                "arguments",
                ConfigSupport::Unsupported("the agent's form takes no `$ARGUMENTS` placeholder"),
            ),
            (
                "positional",
                ConfigSupport::Unsupported("the agent's form takes no positional placeholder"),
            ),
            (
                "shell",
                ConfigSupport::Unverified(
                    "not measured: running a command needs a Google sign-in in Antigravity 2.39.0",
                ),
            ),
            (
                "file",
                ConfigSupport::Unverified(
                    "not measured: running a command needs a Google sign-in in Antigravity 2.39.0",
                ),
            ),
            ("model", NO_COMMAND_MODEL),
        ],
        known_paths: NO_PATHS,
        basis: measured_sac_m9(ANTIGRAVITY_GUI_MEASURED_VERSION),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Antigravity,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified(
            "not measured: Antigravity GUI releases before 2.39.0 were not measured",
        ),
        native_form: command(
            CommandFile::Skill { manual_only: false },
            TemplateDialect::Verbatim,
        ),
        features: &[("model", NO_COMMAND_MODEL)],
        known_paths: NO_PATHS,
        basis: COMMANDS_TABLE,
    },
    // Muse expands only an installed plugin's commands; the form is the one
    // such a plugin carries, which delivery does not install.
    ConfigFacetEntry {
        agent: AgentSoftware::Muse,
        versions: VersionScope::From("1.4.15"),
        key: COMMANDS,
        support: ConfigSupport::Unsupported(
            "measured on Muse Code 1.4.15 (2026-12-04): skills and command directories never \
             expand a template; only an installed plugin's commands do (`$ARGUMENTS`, in the \
             TUI only), and delivery does not install plugins",
        ),
        native_form: command(CommandFile::FlatMarkdown, TemplateDialect::ArgumentsOnly),
        features: &[("model", NO_COMMAND_MODEL)],
        known_paths: NO_PATHS,
        basis: measured("1.4.15"),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::MinimaxCode,
        versions: VersionScope::From("0.7.6"),
        key: COMMANDS,
        support: ConfigSupport::Unsupported(
            "measured on MiniMax Code 0.7.6 (2026-12-04): no command directory or plugin \
             command is listed, and a skill typed as `/<name>` reaches the model unexpanded \
             with its arguments only in the user's own message",
        ),
        native_form: None,
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: measured("0.7.6"),
    },
];

// --- SAC-M4: `subagents` record helpers ---------------------------------

/// Where the SAC-M4 measurements are recorded.
const SAC_M4_MEASUREMENTS: &str = "milestones/2026-12-04-Shared-Agent-Configuration.milestones.org, SAC-M4 Implementation \
     Details: Measurements (2026-12-05 and 2026-12-06)";

/// The native-forms table of the subagents page, for rows with no measurement.
const SUBAGENTS_TABLE: Basis = Basis::Documented {
    source: "specs/Shared-Agent-Configuration/Subagents.md § Native forms",
    date: "2026-12-05",
};

const fn measured_subagents(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: SAC_M4_MEASUREMENTS,
    }
}

/// Codex's subagent fields beyond model and effort: not measured, because
/// `codex exec` offers no subagent tool in the launch Agent Harbor makes.
const CODEX_SUBAGENT_FIELD_UNMEASURED: ConfigSupport = ConfigSupport::Unverified(
    "not measured: Codex 0.167.1 offers its subagent tool only with `multi_agent_v2`, which \
     the launch does not enable",
);

/// The subagent fields Cursor has no counterpart for. Its agent-file parser
/// (cursor-agent 2026.11.10-731fb78 `index.js`) reads `name`, `description`,
/// `model`, `force-default-model`, `readonly`, `background` (or
/// `is_background`) and `tools`, and nothing else.
const CURSOR_SUBAGENT_FIELD_ABSENT: ConfigSupport = ConfigSupport::Unsupported(
    "a Cursor CLI 2026.11.10-731fb78 subagent file has no such field (its parser reads `name`, \
     `description`, `model`, `force-default-model`, `readonly`, `background` and `tools`)",
);

/// Copilot CLI agent-file fields the SAC-M8 measurement did not exercise.
const COPILOT_SUBAGENT_FIELD_UNMEASURED: ConfigSupport =
    ConfigSupport::Unverified("documented by Copilot CLI, not measured on 1.0.105");

/// Subagent fields Copilot CLI documents no agent-file field for (its
/// documented fields are `name`, `description`, `tools`, `model`,
/// `reasoningEffort` and `mcp-servers`); not measured either.
const COPILOT_SUBAGENT_FIELD_UNDOCUMENTED: ConfigSupport = ConfigSupport::Unverified(
    "Copilot CLI documents no agent-file field for it; not measured on 1.0.105",
);

const fn subagent(file: SubagentFile, tools: ToolRestriction) -> Option<NativeForm> {
    Some(NativeForm::Subagent { file, tools })
}

/// The authored `subagents` records (`specs/Agent-Capability-Model.md`
/// § Configuration Facet), measured in SAC-M4. They replace the records
/// SAC-M10 seeded from the Subagents.md table: every launcher agent has one.
pub const SUBAGENT_RECORDS: &[ConfigFacetEntry] = &[
    // A subagent's features: `tools` (whether the form's restriction takes
    // effect), `model`, `effort`, `max-turns`, `skills` and `mcp-servers`. A
    // feature an entry does not list is unverified. The translator carries a
    // supported field, carries a `partial` one with its loss, and drops any
    // other with a `partial` loss. Never wider: a tool restriction the
    // agent cannot express makes the subagent unsupported
    // (`ah_agents::agent_config::subagents`).
    //
    // Claude Code: an `--agents` entry is listed to the model, and invoking it
    // sends exactly the `tools` named (`Read`, `Glob`, `Grep`), the
    // `disallowedTools` removed, the `model` alias resolved (`haiku`) and the
    // `effort` as `output_config.effort`. `maxTurns: 2` stopped a subagent
    // answered with tool calls after its second request ("stopped at its
    // 2-turn limit"); `skills` put the named skill's text in the subagent's
    // first message (a subagent without it did not get it); `mcpServers`
    // naming a configured server changed nothing in either direction.
    ConfigFacetEntry {
        agent: AgentSoftware::Claude,
        versions: VersionScope::From("2.1.322"),
        key: SUBAGENTS,
        support: ConfigSupport::Supported,
        native_form: subagent(
            SubagentFile::ClaudeAgentsJson,
            ToolRestriction::AllowAndDenyLists,
        ),
        features: &[
            ("tools", ConfigSupport::Supported),
            ("model", ConfigSupport::Supported),
            ("effort", ConfigSupport::Supported),
            ("max-turns", ConfigSupport::Supported),
            ("skills", ConfigSupport::Supported),
            (
                "mcp-servers",
                ConfigSupport::Unsupported(
                    "measured on Claude Code 2.1.322 (2026-12-06): `mcpServers` naming a \
                     configured server neither grants nor removes that server's tools; a \
                     server's tools reach a subagent through `tools` (`mcp:<server>`)",
                ),
            ),
        ],
        known_paths: NO_PATHS,
        basis: measured_subagents("2.1.322 (Claude Code)"),
    },
    // Codex 0.167.1: `$CODEX_HOME/agents/<name>.toml` is listed as a role of
    // `spawn_agent` with its model and effort, but `codex exec` offers
    // `spawn_agent` only with the `multi_agent_v2` feature on.
    ConfigFacetEntry {
        agent: AgentSoftware::Codex,
        versions: VersionScope::From("0.167.1"),
        key: SUBAGENTS,
        support: ConfigSupport::Partial(
            "Codex offers its subagent tool (`spawn_agent`) only with the `multi_agent_v2` feature \
             enabled, which Agent Harbor's launch does not enable",
        ),
        native_form: subagent(SubagentFile::CodexAgentToml, ToolRestriction::None),
        features: &[
            (
                "tools",
                ConfigSupport::Unsupported("a Codex agent file has no tool list"),
            ),
            ("model", ConfigSupport::Supported),
            ("effort", ConfigSupport::Supported),
            ("max-turns", CODEX_SUBAGENT_FIELD_UNMEASURED),
            ("skills", CODEX_SUBAGENT_FIELD_UNMEASURED),
            ("mcp-servers", CODEX_SUBAGENT_FIELD_UNMEASURED),
        ],
        known_paths: NO_PATHS,
        basis: measured_subagents("codex-cli 0.167.1"),
    },
    // Gemini CLI 0.68.0: `~/.gemini/agents/<name>.md` of the session's home is
    // listed in `<available_subagents>`; invoking it sends only the listed
    // tools (`read_file`, `glob`, `grep_search`, plus its own
    // `complete_task`) to the `model` named. `max_turns: 2` ended a subagent
    // answered with tool calls after two turns and one grace request
    // ("Termination Reason: MAX_TURNS"). The file's schema
    // (`localAgentSchema`) rejects any key it does not list, `mcpServers`
    // among them (the whole file is then not loaded).
    ConfigFacetEntry {
        agent: AgentSoftware::Gemini,
        versions: VersionScope::From("0.68.0"),
        key: SUBAGENTS,
        support: ConfigSupport::Supported,
        native_form: subagent(
            SubagentFile::GeminiAgentMarkdown,
            ToolRestriction::AllowList,
        ),
        features: &[
            ("tools", ConfigSupport::Supported),
            ("model", ConfigSupport::Supported),
            ("max-turns", ConfigSupport::Supported),
            (
                "skills",
                ConfigSupport::Unsupported(
                    "a Gemini CLI 0.68.0 agent file has no skills field (`localAgentSchema`)",
                ),
            ),
            (
                "mcp-servers",
                ConfigSupport::Unsupported(
                    "a Gemini CLI 0.68.0 agent file's `mcp_servers` takes inline server \
                     definitions, not the names of configured servers (`localAgentSchema`; \
                     measured 2026-12-06)",
                ),
            ),
        ],
        known_paths: NO_PATHS,
        basis: measured_subagents("0.68.0"),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Qwen,
        versions: VersionScope::Any,
        key: SUBAGENTS,
        support: ConfigSupport::Unverified("Qwen Code is not installed on the measuring host"),
        native_form: subagent(
            SubagentFile::QwenAgentMarkdown,
            ToolRestriction::AllowAndDenyLists,
        ),
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: SUBAGENTS_TABLE,
    },
    // SAC-M8 measurement (Copilot CLI 1.0.105, arch, 2026-12-08):
    // `$COPILOT_HOME/agents/<name>.agent.md` (`name`, `description`, `tools:
    // [view, grep]`) was offered to the model, which called `task` with
    // `agent_type: <name>`; the subagent ran with exactly the listed tools
    // (`subagent.selected`: `["view", "grep"]`) and its description
    // (`subagent.started`). `model`, `reasoningEffort` and `mcp-servers`
    // were not measured.
    ConfigFacetEntry {
        agent: AgentSoftware::Copilot,
        versions: VersionScope::From("1.0.105"),
        key: SUBAGENTS,
        support: ConfigSupport::Supported,
        native_form: subagent(
            SubagentFile::CopilotAgentMarkdown,
            ToolRestriction::AllowList,
        ),
        features: &[
            ("tools", ConfigSupport::Supported),
            ("model", COPILOT_SUBAGENT_FIELD_UNMEASURED),
            ("effort", COPILOT_SUBAGENT_FIELD_UNMEASURED),
            ("max-turns", COPILOT_SUBAGENT_FIELD_UNDOCUMENTED),
            ("skills", COPILOT_SUBAGENT_FIELD_UNDOCUMENTED),
            ("mcp-servers", COPILOT_SUBAGENT_FIELD_UNMEASURED),
        ],
        known_paths: NO_PATHS,
        basis: measured_sac_m8("1.0.105"),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Copilot,
        versions: VersionScope::Any,
        key: SUBAGENTS,
        support: ConfigSupport::Unverified("Copilot CLI releases before 1.0.105 were not measured"),
        native_form: subagent(
            SubagentFile::CopilotAgentMarkdown,
            ToolRestriction::AllowList,
        ),
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: SUBAGENTS_TABLE,
    },
    // Cursor CLI: the installed bundle reads `<workspace>/.cursor/agents`
    // (`computeAgentsDirs`), and `readonly: true` replaces the write, delete,
    // shell and MCP executors with a refusal ("restricts shell, write, delete,
    // and MCP operations"). Read from the installed build's source, not from
    // a model request: its agent stream is not captured on this host.
    ConfigFacetEntry {
        agent: AgentSoftware::CursorCli,
        versions: VersionScope::From("2026.11.10-731fb78"),
        key: SUBAGENTS,
        support: ConfigSupport::Supported,
        native_form: subagent(
            SubagentFile::CursorAgentMarkdown,
            ToolRestriction::ReadOnlySwitch,
        ),
        features: &[
            (
                "tools",
                ConfigSupport::Partial(
                    "Cursor restricts a subagent's tools only with `readonly`, which removes the \
                     edit, write, shell and MCP tools together",
                ),
            ),
            ("max-turns", CURSOR_SUBAGENT_FIELD_ABSENT),
            ("skills", CURSOR_SUBAGENT_FIELD_ABSENT),
            ("mcp-servers", CURSOR_SUBAGENT_FIELD_ABSENT),
        ],
        known_paths: NO_PATHS,
        basis: Basis::Documented {
            source: "cursor-agent 2026.11.10-731fb78 bundle (index.js: computeAgentsDirs and \
                     the readonly executors)",
            date: "2026-12-05",
        },
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Cursor,
        versions: VersionScope::Any,
        key: SUBAGENTS,
        support: ConfigSupport::Unverified(CURSOR_GUI_NOT_MEASURED_KEY),
        native_form: subagent(
            SubagentFile::CursorAgentMarkdown,
            ToolRestriction::ReadOnlySwitch,
        ),
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: SUBAGENTS_TABLE,
    },
    // OpenCode 1.19.5: `$XDG_CONFIG_HOME/opencode/agents/<name>.md` with
    // `mode: subagent` is listed by the `task` tool; with
    // `permission: {"*": deny, read: allow, glob: allow, grep: allow}` the
    // subagent is sent only `read`, `glob` and `grep`, on its `model`. With
    // `steps: 2`, from the second request on the subagent's model was told
    // that the maximum steps were reached, but `glob` was still offered and
    // its calls still ran (11 requests). The agent fields (`name`, `model`,
    // `variant`, `prompt`, `description`, `temperature`, `top_p`, `mode`,
    // `hidden`, `color`, `steps`, `options`, `permission`, `disable`,
    // `tools`) have no skills or MCP server list.
    ConfigFacetEntry {
        agent: AgentSoftware::Opencode,
        versions: VersionScope::From("1.19.5"),
        key: SUBAGENTS,
        support: ConfigSupport::Supported,
        native_form: subagent(
            SubagentFile::OpenCodeAgentMarkdown,
            ToolRestriction::PermissionAllowList,
        ),
        features: &[
            ("tools", ConfigSupport::Supported),
            ("model", ConfigSupport::Supported),
            (
                "max-turns",
                ConfigSupport::Partial(
                    "OpenCode's `steps` is a soft limit: past it the model is told to answer in \
                     text, but tool calls it still makes run (measured on 1.19.5)",
                ),
            ),
            (
                "skills",
                ConfigSupport::Unsupported("an OpenCode 1.19.5 agent has no skills field"),
            ),
            (
                "mcp-servers",
                ConfigSupport::Unsupported(
                    "an OpenCode 1.19.5 agent has no MCP server list; MCP tools are reached \
                     through `permission` keys",
                ),
            ),
        ],
        known_paths: NO_PATHS,
        basis: measured_subagents("1.19.5"),
    },
    // Grok Build 1.0.77 accepts `--agents '<json>'`, but `spawn_subagent` has
    // no agent-type parameter ("To use a role that project files describe,
    // put the instructions for that role in the prompt") and the definitions
    // are not listed to the model.
    ConfigFacetEntry {
        agent: AgentSoftware::Grok,
        versions: VersionScope::From("1.0.77"),
        key: SUBAGENTS,
        support: ConfigSupport::Unsupported(
            "measured on Grok Build 1.0.77 (2026-12-05): an `--agents` definition is accepted but \
             never offered to the model, whose `spawn_subagent` tool takes no agent type",
        ),
        native_form: subagent(SubagentFile::AgentsJsonFlag, ToolRestriction::AllowList),
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: measured_subagents("1.0.77"),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::AntiGravity,
        versions: VersionScope::Any,
        key: SUBAGENTS,
        support: ConfigSupport::Unverified(
            "Antigravity CLI is reachable only through an HTTPS test backend, which the SAC-M4 \
             measurements did not set up",
        ),
        native_form: subagent(
            SubagentFile::AntigravityAgentMarkdown,
            ToolRestriction::AllowList,
        ),
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: SUBAGENTS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Antigravity,
        versions: VersionScope::Any,
        key: SUBAGENTS,
        support: ConfigSupport::Unverified(ANTIGRAVITY_GUI_NOT_MEASURED),
        native_form: subagent(
            SubagentFile::AntigravityAgentMarkdown,
            ToolRestriction::AllowList,
        ),
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: SUBAGENTS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Muse,
        versions: VersionScope::Any,
        key: SUBAGENTS,
        support: ConfigSupport::Unverified(
            "Muse's `--agents` JSON format is undocumented and was not measured",
        ),
        native_form: subagent(SubagentFile::AgentsJsonFlag, ToolRestriction::AllowList),
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: SUBAGENTS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Amp,
        versions: VersionScope::Any,
        key: SUBAGENTS,
        support: ConfigSupport::Unsupported(
            "Amp defines custom agents only in plugin code (`amp.createAgent`)",
        ),
        native_form: None,
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: SUBAGENTS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Goose,
        versions: VersionScope::Any,
        key: SUBAGENTS,
        support: ConfigSupport::Unsupported(
            "Goose has no subagent definition files; its subagents are recipes",
        ),
        native_form: None,
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: SUBAGENTS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Zcode,
        versions: VersionScope::Any,
        key: SUBAGENTS,
        support: ConfigSupport::Unsupported("ZCode documents no custom subagent definitions"),
        native_form: None,
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: SUBAGENTS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::MinimaxCode,
        versions: VersionScope::Any,
        key: SUBAGENTS,
        support: ConfigSupport::Unsupported(
            "MiniMax Code's custom agent files are undocumented for its CLI",
        ),
        native_form: None,
        features: NO_FEATURES,
        known_paths: NO_PATHS,
        basis: SUBAGENTS_TABLE,
    },
];

// --- SAC-M6: `permissions.*` records -----------------------------------

/// The facet key of `agent-config.permissions.allow`.
pub use super::config_facet_records::PERMISSIONS_ALLOW;
/// The facet key of `agent-config.permissions.approval-mode`.
pub use super::config_facet_records::PERMISSIONS_APPROVAL_MODE;
/// The facet key of `agent-config.permissions.ask`.
pub use super::config_facet_records::PERMISSIONS_ASK;
/// The facet key of `agent-config.permissions.deny`.
pub use super::config_facet_records::PERMISSIONS_DENY;
/// The facet key of `agent-config.permissions.strict`.
pub use super::config_facet_records::PERMISSIONS_STRICT;

/// A rules feature: a bare neutral tool (`edit`, `todo`), every call of it.
pub const RULE_BARE_TOOL: &str = "bare-tool";
/// A rules feature: `shell(<pattern>)`.
pub const RULE_SHELL_PATTERN: &str = "shell-pattern";
/// A rules feature: `read(<glob>)`, `edit(<glob>)`, `write(<glob>)`.
pub const RULE_PATH_PATTERN: &str = "path-pattern";
/// A rules feature: `web-fetch(domain:<host-glob>)`.
pub const RULE_WEB_FETCH_DOMAIN: &str = "web-fetch-domain";
/// A rules feature: `mcp:<server>` and `mcp:<server>:<tool>`.
pub const RULE_MCP: &str = "mcp";
/// A rules feature: the rule holds while the agent runs under the flag or
/// setting with which Agent Harbor's launcher approves every call when no
/// `approval-mode` is configured (`--dangerously-skip-permissions`,
/// `--yolo`, …): a `deny` or `ask` rule that does not is a weakening.
pub const RULE_UNDER_UNATTENDED: &str = "unattended";

/// Where the SAC-M6 measurements are recorded.
const SAC_M6_MEASUREMENTS: &str = "milestones/2026-12-04-Shared-Agent-Configuration.milestones.org, SAC-M6 Implementation \
     Details: Measurements (2026-12-06)";

/// The `strict` key: a check Agent Harbor makes before launching, so no
/// agent needs a form for it.
const STRICT_SECTION: Basis = Basis::Documented {
    source: "specs/Shared-Agent-Configuration/Permissions.md § Keys (`strict`: fail the launch \
             when a `deny` or `ask` rule cannot be expressed)",
    date: "2026-12-06",
};

/// The native-forms table of the permissions page, for rows not measured.
const PERMISSIONS_TABLE: Basis = Basis::Documented {
    source: "specs/Shared-Agent-Configuration/Permissions.md § Native forms",
    date: "2026-12-06",
};

const fn measured_permissions(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: SAC_M6_MEASUREMENTS,
    }
}

const fn rules(file: PermissionRuleFile) -> Option<NativeForm> {
    Some(NativeForm::PermissionRules { file })
}

const fn permission(
    agent: AgentSoftware,
    versions: VersionScope,
    key: &'static str,
    support: ConfigSupport,
    native_form: Option<NativeForm>,
    features: &'static [(&'static str, ConfigSupport)],
    basis: Basis,
) -> ConfigFacetEntry {
    ConfigFacetEntry {
        agent,
        versions,
        key,
        support,
        native_form,
        features,
        known_paths: NO_PATHS,
        basis,
    }
}

const NOT_MEASURED: ConfigSupport = ConfigSupport::Unverified("not measured");
const NO_SUCH_APPROVAL_MODE: ConfigSupport =
    ConfigSupport::Unsupported("the agent has no such approval mode");

// Claude Code 2.1.322, `--settings '{"permissions":{…}}'` beside
// `--dangerously-skip-permissions`: `deny: ["Bash(git push*)"]` refused
// `git push sacmark` and `git pushx sacmark` ("Permission to use Bash with
// command … has been denied"); `ask` asked (headless: "Claude requested
// permissions to use Bash, but you haven't granted it yet"); `Edit(**/*.env)`
// refused a `Write` of `secret.env` while `Write(**/*.env)` did not;
// `Read(**/*.env)` refused a `Read`; bare `Write` removed the tool; deny
// `mcp__sacmcp__ping` and `mcp__sacmcp` removed the stub server's tool ("No
// such tool available"). `--permission-mode manual` asked before `touch`,
// and `allow: ["Bash(touch m1)"]` ran it.
const CLAUDE_RULE_FEATURES: &[(&str, ConfigSupport)] = &[
    (RULE_BARE_TOOL, ConfigSupport::Supported),
    (RULE_SHELL_PATTERN, ConfigSupport::Supported),
    (RULE_PATH_PATTERN, ConfigSupport::Supported),
    (RULE_MCP, ConfigSupport::Supported),
    (RULE_WEB_FETCH_DOMAIN, NOT_MEASURED),
    (RULE_UNDER_UNATTENDED, ConfigSupport::Supported),
];

// Codex 0.167.1 (`codex exec`): `prefix_rule(pattern=["git","push"],
// decision="forbidden")` in `$CODEX_HOME/rules/` or in the workspace's
// `.codex/rules/` refused `git push sacmark` under
// `--dangerously-bypass-approvals-and-sandbox` ("policy forbids commands
// starting with `git push`") and ran `git pushx sacmark`; `decision =
// "prompt"` refused `touch m1` ("approval required by policy, but
// AskForApproval is set to Never").
const CODEX_SHELL_ONLY: ConfigSupport =
    ConfigSupport::Unsupported("Codex's rules match shell command prefixes only");
const CODEX_ASK_REFUSED: &str = "under approval `never` (the launcher's \
     `--dangerously-bypass-approvals-and-sandbox`, and every `codex exec`) a matching call is \
     refused instead of asked";
const CODEX_DENY_FEATURES: &[(&str, ConfigSupport)] = &[
    (RULE_SHELL_PATTERN, ConfigSupport::Supported),
    (RULE_BARE_TOOL, CODEX_SHELL_ONLY),
    (RULE_PATH_PATTERN, CODEX_SHELL_ONLY),
    (RULE_MCP, CODEX_SHELL_ONLY),
    (RULE_WEB_FETCH_DOMAIN, CODEX_SHELL_ONLY),
    (RULE_UNDER_UNATTENDED, ConfigSupport::Supported),
];
const CODEX_ASK_FEATURES: &[(&str, ConfigSupport)] = &[
    (RULE_SHELL_PATTERN, ConfigSupport::Supported),
    (RULE_BARE_TOOL, CODEX_SHELL_ONLY),
    (RULE_PATH_PATTERN, CODEX_SHELL_ONLY),
    (RULE_MCP, CODEX_SHELL_ONLY),
    (RULE_WEB_FETCH_DOMAIN, CODEX_SHELL_ONLY),
    (
        RULE_UNDER_UNATTENDED,
        ConfigSupport::Partial(CODEX_ASK_REFUSED),
    ),
];

// Gemini CLI 0.68.0, `--policy <dir>` (user tier) with `--approval-mode
// yolo`: `commandRegex = "git push"` refused `git pushx sacmark` and the
// `git push` of `echo hi && git push sacmark` ("Tool execution denied by
// policy"); `toolName = "write_file"` removed the tool; `ask_user` refused
// headless; `allow` with `commandRegex = "touch m1\""` ran `touch m1` under
// `--approval-mode default`, whose headless run otherwise offers no shell
// tool.
const GEMINI_RULE_FEATURES: &[(&str, ConfigSupport)] = &[
    (RULE_BARE_TOOL, ConfigSupport::Supported),
    (RULE_SHELL_PATTERN, ConfigSupport::Supported),
    (RULE_PATH_PATTERN, NOT_MEASURED),
    (RULE_MCP, NOT_MEASURED),
    (RULE_WEB_FETCH_DOMAIN, NOT_MEASURED),
    (RULE_UNDER_UNATTENDED, ConfigSupport::Supported),
];

// OpenCode 1.19.5, `OPENCODE_CONFIG_CONTENT='{"permission":{…}}'` (the
// launcher passes no unattended flag): `"bash": {"git*push*": "deny"}`
// refused `git push sacmark`; `"touch*": "ask"` was auto-rejected by
// `opencode run` (and ran under `--auto`); `"*": "ask"` asked before `touch`
// and `"*": "ask", "bash": {"touch*": "allow"}` ran it (the last matching
// rule decides). Bare keys (`"edit": "deny"`) are SAC-M4's measurement.
const OPENCODE_RULE_FEATURES: &[(&str, ConfigSupport)] = &[
    (RULE_BARE_TOOL, ConfigSupport::Supported),
    (RULE_SHELL_PATTERN, ConfigSupport::Supported),
    (RULE_PATH_PATTERN, NOT_MEASURED),
    (RULE_MCP, NOT_MEASURED),
    (RULE_WEB_FETCH_DOMAIN, NOT_MEASURED),
    (
        RULE_UNDER_UNATTENDED,
        ConfigSupport::Unsupported(
            "`--auto` approves a call an `ask` rule matches; the launcher does not pass it",
        ),
    ),
];

// Grok Build 1.0.77, `--deny 'Bash(git push*)'` beside `--always-approve`:
// refused `git push sacmark` and `git pushx sacmark` ("Denied by permission
// policy: deny rule on bash matching \"git push*\"").
const GROK_DENY_FEATURES: &[(&str, ConfigSupport)] = &[
    (RULE_SHELL_PATTERN, ConfigSupport::Supported),
    (RULE_BARE_TOOL, NOT_MEASURED),
    (RULE_PATH_PATTERN, NOT_MEASURED),
    (RULE_MCP, NOT_MEASURED),
    (RULE_WEB_FETCH_DOMAIN, NOT_MEASURED),
    (RULE_UNDER_UNATTENDED, ConfigSupport::Supported),
];

// Copilot CLI 1.0.105, `--deny-tool 'read(**/secret.txt)'` beside
// `--allow-all-tools` and `COPILOT_ALLOW_ALL=true`: the model's `view` of
// `notes/secret.txt` failed with "Permission to run this tool was denied due
// to the following rules: `read(**/secret.txt)`" and the file's content
// reached no request. Only that rule shape was measured; the translator
// refuses the others ([`PermissionRuleFile::CopilotFlags`]).
const COPILOT_DENY_FEATURES: &[(&str, ConfigSupport)] = &[
    (RULE_SHELL_PATTERN, NOT_MEASURED),
    (RULE_BARE_TOOL, NOT_MEASURED),
    (RULE_PATH_PATTERN, ConfigSupport::Supported),
    (RULE_MCP, NOT_MEASURED),
    (RULE_WEB_FETCH_DOMAIN, NOT_MEASURED),
    (RULE_UNDER_UNATTENDED, ConfigSupport::Supported),
];

/// The Copilot CLI release the SAC-M8 permission measurements cover.
const COPILOT_MEASURED: VersionScope = VersionScope::From("1.0.105");
const COPILOT_UNMEASURED: &str =
    "not measured: Copilot CLI releases before 1.0.105 were not measured";

const NOT_INSTALLED: &str = "not measured: the agent is not installed on the measuring host";
const CURSOR_CLI_NOT_MEASURED: &str = "not measured: the Cursor CLI's agent stream is protobuf and no \
     capture server for it was available on the measuring host (its `--force` is documented as \
     allowing commands \"unless explicitly denied\")";
const CURSOR_GUI_NOT_MEASURED: &str = CURSOR_GUI_NOT_MEASURED_KEY;
const AMP_NOT_MEASURED: &str = "not measured: a run needs a logged-in Amp";
const MUSE_NOT_MEASURED: &str = "not measured: Muse documents named permission profiles, not rules";
const ZCODE_NOT_PROBED: &str = "not probed: running ZCode may open its desktop application";
const MINIMAX_NOT_MEASURED: &str = "not measured: MiniMax Code 0.7.6 keeps tool-name approval \
     rules internally but documents no settings form for them";
const AGY_NOT_MEASURED: &str = "not measured: a run needs an HTTPS model endpoint, and every \
     launch passes `--dangerously-skip-permissions`, under which the rules' effect is unknown";

/// A record of an agent whose rules and modes are not established; its
/// `strict` record is [`strict_record`].
const fn unverified(
    agent: AgentSoftware,
    key: &'static str,
    reason: &'static str,
) -> ConfigFacetEntry {
    permission(
        agent,
        VersionScope::Any,
        key,
        ConfigSupport::Unverified(reason),
        None,
        NO_FEATURES,
        PERMISSIONS_TABLE,
    )
}

/// `strict` is Agent Harbor's own check, so every agent supports it.
const fn strict_record(agent: AgentSoftware, versions: VersionScope) -> ConfigFacetEntry {
    permission(
        agent,
        versions,
        PERMISSIONS_STRICT,
        ConfigSupport::Supported,
        None,
        NO_FEATURES,
        STRICT_SECTION,
    )
}

/// The authored `permissions.*` records (`specs/Agent-Capability-Model.md`
/// § Configuration Facet), measured in SAC-M6. They replace the records
/// SAC-M10 seeded from the Permissions.md table: every launcher agent has
/// one per key. The rules records' features say which rule kinds the form
/// expresses and whether a rule holds under the launcher's unattended flag
/// ([`RULE_UNDER_UNATTENDED`]); the approval-mode records' features are the
/// five modes.
pub const PERMISSION_RECORDS: &[ConfigFacetEntry] = &[
    // Claude Code.
    permission(
        AgentSoftware::Claude,
        VersionScope::From("2.1.322"),
        PERMISSIONS_ALLOW,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::ClaudeSettings),
        CLAUDE_RULE_FEATURES,
        measured_permissions("2.1.322"),
    ),
    permission(
        AgentSoftware::Claude,
        VersionScope::From("2.1.322"),
        PERMISSIONS_ASK,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::ClaudeSettings),
        CLAUDE_RULE_FEATURES,
        measured_permissions("2.1.322"),
    ),
    permission(
        AgentSoftware::Claude,
        VersionScope::From("2.1.322"),
        PERMISSIONS_DENY,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::ClaudeSettings),
        CLAUDE_RULE_FEATURES,
        measured_permissions("2.1.322"),
    ),
    // `--permission-mode` (2.1.322 lists `acceptEdits`, `auto`,
    // `bypassPermissions`, `manual`, `dontAsk`, `plan`; `default` is no
    // longer listed). `manual` asked before `touch`; `bypassPermissions`
    // (as `permissions.defaultMode`) ran it. `plan` refused the call
    // with the auto mode's "safety check does not run" message, so plan
    // itself is not established.
    permission(
        AgentSoftware::Claude,
        VersionScope::From("2.1.322"),
        PERMISSIONS_APPROVAL_MODE,
        ConfigSupport::Supported,
        Some(NativeForm::Native {
            via: Via::Argument,
            at: "--permission-mode",
            mapping: ValueMapping::Converted(
                "manual / acceptEdits / plan / auto / bypassPermissions",
            ),
        }),
        &[
            ("ask", ConfigSupport::Supported),
            ("accept-edits", NOT_MEASURED),
            (
                "plan",
                ConfigSupport::Unverified(
                    "`--permission-mode plan` refused a shell call with the auto mode's \
                         message; plan mode itself is not established",
                ),
            ),
            ("auto", NOT_MEASURED),
            ("never-ask", ConfigSupport::Supported),
        ],
        measured_permissions("2.1.322"),
    ),
    permission(
        AgentSoftware::Claude,
        VersionScope::From("2.1.322"),
        PERMISSIONS_STRICT,
        ConfigSupport::Supported,
        None,
        NO_FEATURES,
        STRICT_SECTION,
    ),
    // Codex.
    permission(
        AgentSoftware::Codex,
        VersionScope::From("0.167.1"),
        PERMISSIONS_ALLOW,
        ConfigSupport::Unverified(
            "not measured: `codex exec` never asks, so an allow rule's effect is not \
                 observable there, and the TUI was not measured",
        ),
        rules(PermissionRuleFile::CodexPrefixRules),
        NO_FEATURES,
        measured_permissions("0.167.1"),
    ),
    permission(
        AgentSoftware::Codex,
        VersionScope::From("0.167.1"),
        PERMISSIONS_ASK,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::CodexPrefixRules),
        CODEX_ASK_FEATURES,
        measured_permissions("0.167.1"),
    ),
    permission(
        AgentSoftware::Codex,
        VersionScope::From("0.167.1"),
        PERMISSIONS_DENY,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::CodexPrefixRules),
        CODEX_DENY_FEATURES,
        measured_permissions("0.167.1"),
    ),
    permission(
        AgentSoftware::Codex,
        VersionScope::From("0.167.1"),
        PERMISSIONS_APPROVAL_MODE,
        ConfigSupport::Unverified(
            "not measured: `codex exec` forces approval `never` and refuses an approval \
                 flag; the TUI's `--ask-for-approval` was not measured",
        ),
        None,
        NO_FEATURES,
        PERMISSIONS_TABLE,
    ),
    permission(
        AgentSoftware::Codex,
        VersionScope::From("0.167.1"),
        PERMISSIONS_STRICT,
        ConfigSupport::Supported,
        None,
        NO_FEATURES,
        STRICT_SECTION,
    ),
    // Gemini CLI.
    permission(
        AgentSoftware::Gemini,
        VersionScope::From("0.68.0"),
        PERMISSIONS_ALLOW,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::GeminiPolicy),
        GEMINI_RULE_FEATURES,
        measured_permissions("0.68.0"),
    ),
    permission(
        AgentSoftware::Gemini,
        VersionScope::From("0.68.0"),
        PERMISSIONS_ASK,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::GeminiPolicy),
        GEMINI_RULE_FEATURES,
        measured_permissions("0.68.0"),
    ),
    permission(
        AgentSoftware::Gemini,
        VersionScope::From("0.68.0"),
        PERMISSIONS_DENY,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::GeminiPolicy),
        GEMINI_RULE_FEATURES,
        measured_permissions("0.68.0"),
    ),
    // `--approval-mode default` offered a headless run no shell tool
    // (nothing runs unasked); `yolo` ran every call.
    permission(
        AgentSoftware::Gemini,
        VersionScope::From("0.68.0"),
        PERMISSIONS_APPROVAL_MODE,
        ConfigSupport::Supported,
        Some(NativeForm::Native {
            via: Via::Argument,
            at: "--approval-mode",
            mapping: ValueMapping::Converted("default / auto_edit / plan / — / yolo"),
        }),
        &[
            ("ask", ConfigSupport::Supported),
            ("accept-edits", NOT_MEASURED),
            ("plan", NOT_MEASURED),
            ("auto", NO_SUCH_APPROVAL_MODE),
            ("never-ask", ConfigSupport::Supported),
        ],
        measured_permissions("0.68.0"),
    ),
    permission(
        AgentSoftware::Gemini,
        VersionScope::From("0.68.0"),
        PERMISSIONS_STRICT,
        ConfigSupport::Supported,
        None,
        NO_FEATURES,
        STRICT_SECTION,
    ),
    // OpenCode.
    permission(
        AgentSoftware::Opencode,
        VersionScope::From("1.19.5"),
        PERMISSIONS_ALLOW,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::OpenCodePermission),
        OPENCODE_RULE_FEATURES,
        measured_permissions("1.19.5"),
    ),
    permission(
        AgentSoftware::Opencode,
        VersionScope::From("1.19.5"),
        PERMISSIONS_ASK,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::OpenCodePermission),
        OPENCODE_RULE_FEATURES,
        measured_permissions("1.19.5"),
    ),
    permission(
        AgentSoftware::Opencode,
        VersionScope::From("1.19.5"),
        PERMISSIONS_DENY,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::OpenCodePermission),
        OPENCODE_RULE_FEATURES,
        measured_permissions("1.19.5"),
    ),
    // The mode is the catch-all `"*"` permission placed before the
    // rules: `"*": "ask"` asked before `touch`; `"*": "allow"` is
    // OpenCode's own default (its rule list began with it). OpenCode 1.19.5
    // appends the configuration's `permission` rules after each agent's own
    // (`build`: `plan_exit` deny, `.env` reads ask; `plan`: every edit
    // deny; `explore`: every tool but the read-only ones deny) and the
    // last matching rule decides (`findLast`; a tool whose last `*` rule is
    // `deny` is removed), so the catch-all also overrides those rules and
    // any of the user's own rules merged before it. `"*": "ask"` turns them
    // into questions; `"*": "allow"` would allow what they deny, which is
    // wider than "never ask", so `never-ask` is unsupported.
    permission(
        AgentSoftware::Opencode,
        VersionScope::From("1.19.5"),
        PERMISSIONS_APPROVAL_MODE,
        ConfigSupport::Supported,
        Some(NativeForm::Native {
            via: Via::Environment,
            at: "permission \"*\" in OPENCODE_CONFIG_CONTENT",
            mapping: ValueMapping::Converted("ask / — / — / — / allow"),
        }),
        &[
            (
                "ask",
                ConfigSupport::Partial(
                    "the catch-all `\"*\": \"ask\"` also turns OpenCode's own deny rules (the plan \
                     agent's edits, the explore subagent's other tools) and the user's own \
                     OpenCode rules into questions: OpenCode applies the configured permission \
                     after them, and the last matching rule decides",
                ),
            ),
            ("accept-edits", NOT_MEASURED),
            (
                "plan",
                ConfigSupport::Unverified(
                    "OpenCode's plan is an agent (`--agent plan`), not a permission; not \
                         measured",
                ),
            ),
            ("auto", NO_SUCH_APPROVAL_MODE),
            (
                "never-ask",
                ConfigSupport::Unsupported(
                    "OpenCode's only spelling, the catch-all `\"*\": \"allow\"`, would also allow \
                     what OpenCode's own rules deny (the plan agent's edits, the explore \
                     subagent's other tools) and override the user's own OpenCode rules, since \
                     OpenCode applies it after them and the last matching rule decides; never \
                     wider",
                ),
            ),
        ],
        measured_permissions("1.19.5"),
    ),
    permission(
        AgentSoftware::Opencode,
        VersionScope::From("1.19.5"),
        PERMISSIONS_STRICT,
        ConfigSupport::Supported,
        None,
        NO_FEATURES,
        STRICT_SECTION,
    ),
    // Grok Build.
    permission(
        AgentSoftware::Grok,
        VersionScope::From("1.0.77"),
        PERMISSIONS_ALLOW,
        ConfigSupport::Unverified(
            "not measured: a headless run executed a write command in the `default` mode \
                 without any rule, so an allow rule's effect is not observable there",
        ),
        rules(PermissionRuleFile::GrokFlags),
        NO_FEATURES,
        measured_permissions("1.0.77"),
    ),
    permission(
        AgentSoftware::Grok,
        VersionScope::From("1.0.77"),
        PERMISSIONS_ASK,
        ConfigSupport::Unsupported(
            "Grok Build 1.0.77 takes allow and deny rules (`--allow`, `--deny`) and no ask \
                 rule",
        ),
        None,
        NO_FEATURES,
        measured_permissions("1.0.77"),
    ),
    permission(
        AgentSoftware::Grok,
        VersionScope::From("1.0.77"),
        PERMISSIONS_DENY,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::GrokFlags),
        GROK_DENY_FEATURES,
        measured_permissions("1.0.77"),
    ),
    permission(
        AgentSoftware::Grok,
        VersionScope::From("1.0.77"),
        PERMISSIONS_APPROVAL_MODE,
        ConfigSupport::Unverified(
            "`--permission-mode default` did not gate a headless run's write command, and \
                 the modes were not measured in the TUI",
        ),
        None,
        NO_FEATURES,
        measured_permissions("1.0.77"),
    ),
    permission(
        AgentSoftware::Grok,
        VersionScope::From("1.0.77"),
        PERMISSIONS_STRICT,
        ConfigSupport::Supported,
        None,
        NO_FEATURES,
        STRICT_SECTION,
    ),
    // Agents whose rules and modes are not established.
    unverified(AgentSoftware::Qwen, PERMISSIONS_ALLOW, NOT_INSTALLED),
    unverified(AgentSoftware::Qwen, PERMISSIONS_ASK, NOT_INSTALLED),
    unverified(AgentSoftware::Qwen, PERMISSIONS_DENY, NOT_INSTALLED),
    unverified(
        AgentSoftware::Qwen,
        PERMISSIONS_APPROVAL_MODE,
        NOT_INSTALLED,
    ),
    strict_record(AgentSoftware::Qwen, VersionScope::Any),
    // Copilot CLI 1.0.105 (SAC-M8 measurements, arch, 2026-12-08).
    permission(
        AgentSoftware::Copilot,
        COPILOT_MEASURED,
        PERMISSIONS_ALLOW,
        ConfigSupport::Unverified(
            "not measured: every Copilot CLI launch passes `--allow-all-tools`, under which an \
             allow rule (`--allow-tool`) changes nothing observable",
        ),
        None,
        NO_FEATURES,
        measured_sac_m8("1.0.105"),
    ),
    permission(
        AgentSoftware::Copilot,
        COPILOT_MEASURED,
        PERMISSIONS_ASK,
        ConfigSupport::Unsupported(
            "Copilot CLI 1.0.105 takes allow and deny rules (`--allow-tool`, `--deny-tool`) and \
             no ask rule (`copilot help permissions`)",
        ),
        None,
        NO_FEATURES,
        measured_sac_m8("1.0.105"),
    ),
    permission(
        AgentSoftware::Copilot,
        COPILOT_MEASURED,
        PERMISSIONS_DENY,
        ConfigSupport::Supported,
        rules(PermissionRuleFile::CopilotFlags),
        COPILOT_DENY_FEATURES,
        measured_sac_m8("1.0.105"),
    ),
    permission(
        AgentSoftware::Copilot,
        COPILOT_MEASURED,
        PERMISSIONS_APPROVAL_MODE,
        ConfigSupport::Unverified(
            "not measured: Copilot CLI 1.0.105 has the modes `interactive`, `plan` and \
             `autopilot` (`--mode`) and the permission policies of `/permissions`, none of \
             which was measured",
        ),
        None,
        NO_FEATURES,
        measured_sac_m8("1.0.105"),
    ),
    strict_record(AgentSoftware::Copilot, COPILOT_MEASURED),
    unverified(
        AgentSoftware::Copilot,
        PERMISSIONS_ALLOW,
        COPILOT_UNMEASURED,
    ),
    unverified(AgentSoftware::Copilot, PERMISSIONS_ASK, COPILOT_UNMEASURED),
    unverified(AgentSoftware::Copilot, PERMISSIONS_DENY, COPILOT_UNMEASURED),
    unverified(
        AgentSoftware::Copilot,
        PERMISSIONS_APPROVAL_MODE,
        COPILOT_UNMEASURED,
    ),
    strict_record(AgentSoftware::Copilot, VersionScope::Any),
    unverified(
        AgentSoftware::CursorCli,
        PERMISSIONS_ALLOW,
        CURSOR_CLI_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::CursorCli,
        PERMISSIONS_ASK,
        CURSOR_CLI_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::CursorCli,
        PERMISSIONS_DENY,
        CURSOR_CLI_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::CursorCli,
        PERMISSIONS_APPROVAL_MODE,
        CURSOR_CLI_NOT_MEASURED,
    ),
    strict_record(AgentSoftware::CursorCli, VersionScope::Any),
    unverified(
        AgentSoftware::Cursor,
        PERMISSIONS_ALLOW,
        CURSOR_GUI_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::Cursor,
        PERMISSIONS_ASK,
        CURSOR_GUI_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::Cursor,
        PERMISSIONS_DENY,
        CURSOR_GUI_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::Cursor,
        PERMISSIONS_APPROVAL_MODE,
        CURSOR_GUI_NOT_MEASURED,
    ),
    strict_record(AgentSoftware::Cursor, VersionScope::Any),
    unverified(AgentSoftware::Goose, PERMISSIONS_ALLOW, NOT_INSTALLED),
    unverified(AgentSoftware::Goose, PERMISSIONS_ASK, NOT_INSTALLED),
    unverified(AgentSoftware::Goose, PERMISSIONS_DENY, NOT_INSTALLED),
    unverified(
        AgentSoftware::Goose,
        PERMISSIONS_APPROVAL_MODE,
        NOT_INSTALLED,
    ),
    strict_record(AgentSoftware::Goose, VersionScope::Any),
    unverified(AgentSoftware::Amp, PERMISSIONS_ALLOW, AMP_NOT_MEASURED),
    unverified(AgentSoftware::Amp, PERMISSIONS_ASK, AMP_NOT_MEASURED),
    unverified(AgentSoftware::Amp, PERMISSIONS_DENY, AMP_NOT_MEASURED),
    unverified(
        AgentSoftware::Amp,
        PERMISSIONS_APPROVAL_MODE,
        AMP_NOT_MEASURED,
    ),
    strict_record(AgentSoftware::Amp, VersionScope::Any),
    unverified(AgentSoftware::Muse, PERMISSIONS_ALLOW, MUSE_NOT_MEASURED),
    unverified(AgentSoftware::Muse, PERMISSIONS_ASK, MUSE_NOT_MEASURED),
    unverified(AgentSoftware::Muse, PERMISSIONS_DENY, MUSE_NOT_MEASURED),
    unverified(
        AgentSoftware::Muse,
        PERMISSIONS_APPROVAL_MODE,
        MUSE_NOT_MEASURED,
    ),
    strict_record(AgentSoftware::Muse, VersionScope::Any),
    unverified(AgentSoftware::Zcode, PERMISSIONS_ALLOW, ZCODE_NOT_PROBED),
    unverified(AgentSoftware::Zcode, PERMISSIONS_ASK, ZCODE_NOT_PROBED),
    unverified(AgentSoftware::Zcode, PERMISSIONS_DENY, ZCODE_NOT_PROBED),
    unverified(
        AgentSoftware::Zcode,
        PERMISSIONS_APPROVAL_MODE,
        ZCODE_NOT_PROBED,
    ),
    strict_record(AgentSoftware::Zcode, VersionScope::Any),
    unverified(
        AgentSoftware::MinimaxCode,
        PERMISSIONS_ALLOW,
        MINIMAX_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::MinimaxCode,
        PERMISSIONS_ASK,
        MINIMAX_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::MinimaxCode,
        PERMISSIONS_DENY,
        MINIMAX_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::MinimaxCode,
        PERMISSIONS_APPROVAL_MODE,
        MINIMAX_NOT_MEASURED,
    ),
    strict_record(AgentSoftware::MinimaxCode, VersionScope::Any),
    unverified(
        AgentSoftware::AntiGravity,
        PERMISSIONS_ALLOW,
        AGY_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::AntiGravity,
        PERMISSIONS_ASK,
        AGY_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::AntiGravity,
        PERMISSIONS_DENY,
        AGY_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::AntiGravity,
        PERMISSIONS_APPROVAL_MODE,
        AGY_NOT_MEASURED,
    ),
    strict_record(AgentSoftware::AntiGravity, VersionScope::Any),
    unverified(
        AgentSoftware::Antigravity,
        PERMISSIONS_ALLOW,
        ANTIGRAVITY_GUI_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::Antigravity,
        PERMISSIONS_ASK,
        ANTIGRAVITY_GUI_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::Antigravity,
        PERMISSIONS_DENY,
        ANTIGRAVITY_GUI_NOT_MEASURED,
    ),
    unverified(
        AgentSoftware::Antigravity,
        PERMISSIONS_APPROVAL_MODE,
        ANTIGRAVITY_GUI_NOT_MEASURED,
    ),
    strict_record(AgentSoftware::Antigravity, VersionScope::Any),
];

/// A table of configuration-facet records: the authored one
/// ([`CONFIG_FACETS`]) or, in a test, one with a record changed. Readers take
/// it as a value (the translator's target carries it), so a test of "the
/// translator refuses what the facet does not support" flips a record without
/// any switch in production code.
#[derive(Clone, Copy)]
pub struct ConfigFacets {
    tables: &'static [&'static [ConfigFacetEntry]],
}

impl ConfigFacets {
    /// A table made of these record lists, read in order.
    pub const fn new(tables: &'static [&'static [ConfigFacetEntry]]) -> Self {
        Self { tables }
    }

    /// Every record.
    pub fn entries(self) -> impl Iterator<Item = &'static ConfigFacetEntry> + Clone {
        self.tables.iter().flat_map(|table| table.iter())
    }

    /// The facet of `key` (relative to `agent-config.`) in `agent` at
    /// `version` (as the agent prints it; see [`normalize_agent_version`]).
    /// A pair no record covers is [`ConfigSupport::Unverified`] with no
    /// native form and no basis.
    pub fn lookup(self, agent: AgentSoftware, version: Option<&str>, key: &str) -> ConfigFacet {
        let normalized = version.and_then(normalize_agent_version);
        let entries = self.entries().filter(move |entry| entry.agent == agent && entry.key == key);
        match resolve_version_scoped(entries, normalized, |entry| &entry.versions) {
            Some(entry) => ConfigFacet {
                support: entry.support,
                native_form: entry.native_form,
                features: entry.features,
                known_paths: entry.known_paths,
                basis: Some(entry.basis),
            },
            None => ConfigFacet {
                support: ConfigSupport::Unverified(NO_RECORD),
                native_form: None,
                features: &[],
                known_paths: &[],
                basis: None,
            },
        }
    }

    /// Whether any record of `agent`, for any key, covers `version`. A
    /// release no record covers is what the upkeep check reports as "no
    /// record" (ACM § Configuration Facet, Version scopes).
    pub fn covers(self, agent: AgentSoftware, version: Option<&str>) -> bool {
        let normalized = version.and_then(normalize_agent_version);
        let mut keys: Vec<&'static str> = self
            .entries()
            .filter(|entry| entry.agent == agent)
            .map(|entry| entry.key)
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys.into_iter().any(|key| {
            let entries =
                self.entries().filter(move |entry| entry.agent == agent && entry.key == key);
            resolve_version_scoped(entries, normalized, |entry| &entry.versions).is_some()
        })
    }
}

/// Two tables are equal when they are the same record lists (by address).
impl PartialEq for ConfigFacets {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.tables, other.tables)
    }
}

impl Eq for ConfigFacets {}

impl std::fmt::Debug for ConfigFacets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ConfigFacets({} records)", self.entries().count())
    }
}

/// The authored configuration facet: the records every production reader
/// uses. A `static`, so every copy of it compares equal.
pub static CONFIG_FACETS: ConfigFacets = ConfigFacets::new(&[
    COMMAND_RECORDS,
    SUBAGENT_RECORDS,
    PERMISSION_RECORDS,
    session_settings::SESSION_SETTINGS_FACETS,
    session_settings::LAUNCHER_FACETS,
    promoted::PROMOTED_FACETS,
    promoted::UNMEASURED_FACETS,
    super::config_facet_records::RECORDS,
    agent_specific::AGENT_SPECIFIC_FACETS,
    agent_specific::NATIVE_FACETS,
    agent_specific::NATIVE_FILES_FACETS,
]);

/// What the model says of one key in one agent version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigFacet {
    /// Whether the agent hosts the key's values.
    pub support: ConfigSupport,
    /// The form a value is delivered as.
    pub native_form: Option<NativeForm>,
    /// The record's features; empty when no record covers the version.
    pub features: &'static [(&'static str, ConfigSupport)],
    /// The record's `known_paths` (the Cursor CLI's `native` key).
    pub known_paths: &'static [&'static str],
    /// The record's basis; `None` when no record covers the version.
    pub basis: Option<Basis>,
}

impl ConfigFacet {
    /// The support of one sub-feature; a feature the record does not list is
    /// unverified.
    pub fn feature(&self, name: &str) -> ConfigSupport {
        self.features.iter().find(|(feature, _)| *feature == name).map_or(
            ConfigSupport::Unverified(FEATURE_NOT_RECORDED),
            |(_, support)| *support,
        )
    }
}

/// The reason a pair with no record is unverified.
pub const NO_RECORD: &str = "no capability record covers this agent version";

/// The reason a feature the record does not list is unverified.
pub const FEATURE_NOT_RECORDED: &str = "the capability record does not list this feature";

/// The facet of `key` (relative to `agent-config.`) in `agent` at `version`
/// in the authored records ([`CONFIG_FACETS`]); see [`ConfigFacets::lookup`].
pub fn config_facet(agent: AgentSoftware, version: Option<&str>, key: &str) -> ConfigFacet {
    CONFIG_FACETS.lookup(agent, version, key)
}

/// One key of the facet and the `agent-config` schema paths it covers.
///
/// A key is a concept the facet records support for: most cover one schema
/// path; `instructions` covers its text, files and the `inherit` switch that
/// only steers their merge; `model-tiers` covers its three tiers. A per-agent
/// key is spelled with `<agent>`, which stands for the agent's `--agent`
/// spelling ([`AgentSoftware::cli_arg`]) in both the key and its paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigKey {
    /// The key, relative to `agent-config.`.
    pub key: &'static str,
    /// The schema paths (relative to `agent-config.`) it covers. A named-item
    /// table (`commands`, `env`, …) is one path; its items are not separate
    /// paths.
    pub covers: &'static [&'static str],
}

impl ConfigKey {
    /// The placeholder for the agent in a per-agent key.
    pub const AGENT: &'static str = "<agent>";

    /// Whether the key is per agent (`agents.<agent>.…`).
    pub fn is_per_agent(&self) -> bool {
        self.key.contains(Self::AGENT)
    }

    /// The key as the facet records it for `agent`: spelled with the
    /// agent's configuration name (`cursor` for the Cursor GUI,
    /// `antigravity-cli` for agy; `Agent-Specific.md` § Agent names), not its
    /// launcher spelling.
    pub fn for_agent(&self, agent: AgentSoftware) -> String {
        self.key.replace(
            Self::AGENT,
            ah_domain_types::agent_config_names::config_agent_name(agent),
        )
    }
}

/// A key covering exactly its own schema path.
macro_rules! key {
    ($key:expr) => {
        ConfigKey {
            key: $key,
            covers: &[$key],
        }
    };
}

/// Every key the facet records (`specs/Agent-Capability-Model.md`
/// § Configuration Facet, Shape), covering every path of the `agent-config`
/// schema (`specs/config.schema.expected.json`). A schema path no key covers,
/// or a key a launcher agent has no record for, fails
/// `sac_m10_facet_entry_for_every_agent_and_concept`.
///
/// The keys SAC-M11 promoted (`agent-sandbox`, `checkpointing`, `lsp.*`, …)
/// are listed with their records in [`promoted`]; SAC-M12's agent-specific
/// keys, `native` and `native-files.<id>` with theirs in [`agent_specific`].
pub const CONFIG_KEYS: &[ConfigKey] = &[
    key!(COMMANDS),
    ConfigKey {
        key: "instructions",
        covers: &[
            "instructions.text",
            "instructions.files",
            "instructions.inherit",
        ],
    },
    key!("instructions.agents-md"),
    key!("rules"),
    key!("skills"),
    key!("mcp-servers"),
    key!("subagents"),
    ConfigKey {
        key: "model-tiers",
        covers: &[
            "model-tiers.fast",
            "model-tiers.balanced",
            "model-tiers.strongest",
        ],
    },
    key!("hooks"),
    key!("permissions.allow"),
    key!("permissions.ask"),
    key!("permissions.deny"),
    key!("permissions.approval-mode"),
    key!("permissions.strict"),
    key!("effort"),
    key!("agents.<agent>.model"),
    key!("agents.<agent>.effort"),
    key!("env"),
    key!("context.ignore"),
    key!("context.respect-gitignore"),
    key!("telemetry"),
    key!("auto-memory"),
    key!("commit-attribution"),
    key!("ui.theme"),
    key!("ui.notifications"),
    key!("ui.status-line"),
    // SAC-M11: the keys promoted from the agent-specific survey
    // ([`promoted`]).
    key!(promoted::CHECKPOINTING),
    key!(promoted::COMPACTION_AUTO),
    key!(promoted::COMPACTION_THRESHOLD),
    key!(promoted::CONTEXT_WINDOW),
    key!(promoted::MAX_TURNS),
    key!(promoted::HEADLESS_TIMEOUT),
    key!(promoted::SESSION_RETENTION_DAYS),
    key!(promoted::PROMPT_HISTORY),
    key!(promoted::SESSION_TITLES),
    key!(promoted::ASK_USER),
    key!(promoted::OUTPUT_STYLE),
    key!(promoted::OUTPUT_STYLES),
    key!(promoted::READ_OTHER_AGENTS),
    key!(promoted::DISABLED_TOOLS),
    key!(promoted::SUBAGENT_DELEGATION),
    key!(promoted::WEB_SEARCH),
    key!(promoted::WEB_FETCH),
    key!(promoted::SHELL),
    key!(promoted::SHELL_TIMEOUT_SECS),
    ConfigKey {
        key: promoted::TOOL_ENVIRONMENT,
        covers: &["tool-environment.inherit", "tool-environment.exclude"],
    },
    key!(promoted::ADDITIONAL_DIRECTORIES),
    key!(promoted::DANGEROUS_COMMAND_GUARD),
    ConfigKey {
        key: promoted::AGENT_SANDBOX,
        covers: &[
            "agent-sandbox.enabled",
            "agent-sandbox.filesystem",
            "agent-sandbox.writable-paths",
            "agent-sandbox.denied-paths",
            "agent-sandbox.network",
            "agent-sandbox.allowed-domains",
            "agent-sandbox.denied-domains",
            "agent-sandbox.auto-allow-shell",
            "agent-sandbox.strict",
        ],
    },
    key!(promoted::LSP_ENABLED),
    key!(promoted::LSP_SERVERS),
    key!(promoted::UI_VIM_MODE),
    key!(promoted::UI_EDITOR),
    key!(promoted::UI_SCREEN),
    key!(promoted::UI_SHOW_THINKING),
    key!(promoted::UI_TRANSCRIPT_DETAIL),
    key!(promoted::UI_SHOW_COSTS),
    key!(promoted::UI_TIPS),
    key!("agents.<agent>.fallback-models"),
    key!("agents.<agent>.secondary-model"),
    key!("agents.<agent>.keymap"),
    // SAC-M12: each agent's own keys (spelled with that agent, so only it
    // has a record), the native pass-through of every agent, and the
    // native-files ids ([`agent_specific`]). The per-agent form of a shared
    // key (`agents.<agent>.web-search`) is the shared key's record.
    key!("agents.claude.language"),
    key!("agents.claude.thinking"),
    key!("agents.claude.spinner-tips-override"),
    key!("agents.claude.spinner-verbs"),
    key!("agents.claude.worktree"),
    key!("agents.claude.plans-directory"),
    key!("agents.claude.git-instructions"),
    key!("agents.codex.model-reasoning-summary"),
    key!("agents.codex.model-verbosity"),
    key!("agents.codex.file-opener"),
    key!("agents.gemini.model-aliases"),
    key!("agents.qwen.side-models"),
    key!("agents.copilot.start-mode"),
    key!("agents.copilot.max-autopilot-continues"),
    key!("agents.copilot.auto-tier"),
    key!("agents.copilot.secret-env-vars"),
    key!("agents.cursor-cli.worktree-setup"),
    key!("agents.cursor-cli.http1"),
    key!("agents.opencode.formatters-enabled"),
    key!("agents.opencode.formatters"),
    key!("agents.opencode.share"),
    key!("agents.goose.builtin-extensions"),
    key!("agents.goose.recipe-paths"),
    key!("agents.goose.recipe-repo"),
    key!("agents.goose.search-paths"),
    key!("agents.grok.load-envrc"),
    key!("agents.grok.goal"),
    key!("agents.grok.worktree-mode"),
    key!("agents.antigravity-cli.approval-mode"),
    key!("agents.antigravity-cli.artifact-review"),
    key!("agents.antigravity-cli.non-workspace-access"),
    key!("agents.zcode.approval-mode"),
    key!("agents.zcode.features"),
    key!("agents.zcode.locale"),
    key!("agents.minimax-code.approval-mode"),
    key!("agents.minimax-code.model-source"),
    key!("agents.minimax-code.model-variant"),
    key!("agents.minimax-code.prompt-mode"),
    key!("agents.minimax-code.data-contribution"),
    key!(agent_specific::NATIVE),
    key!("agents.cursor-cli.native-files.sandbox"),
    key!("agents.opencode.native-files.tui"),
    key!("agents.grok.native-files.sandbox"),
    key!("agents.antigravity-cli.native-files.keybindings"),
    key!("agents.minimax-code.native-files.tui"),
];

/// What the upkeep check observed for one key of a release
/// (`specs/Agent-Capability-Model.md` § Configuration Facet, The upkeep
/// check).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observed {
    /// A value launched with the release was in effect (the expanded command
    /// in the model request, the setting read back, the hook's side effect).
    InEffect,
    /// A value launched with the release had no observable effect.
    NoEffect,
    /// The release's own validator accepts the key (it stopped reporting it
    /// unknown), with no effect observed.
    Accepted,
    /// The release's own validator reports the key unknown or invalid.
    Rejected,
}

impl Observed {
    /// The word a facet-diff line uses.
    pub fn label(self) -> &'static str {
        match self {
            Observed::InEffect => "in effect",
            Observed::NoEffect => "no effect",
            Observed::Accepted => "accepted",
            Observed::Rejected => "rejected",
        }
    }
}

/// One observation of the upkeep check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigObservation {
    /// The key, relative to `agent-config.`.
    pub key: String,
    /// What was observed.
    pub observed: Observed,
}

/// What the upkeep check expects to observe for a key
/// ([`config_facet_check_plan`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckExpectation {
    /// Recorded `supported` or `partial`: launch a value and look for its
    /// effect.
    Effect,
    /// Recorded `unsupported`: ask the agent's own validator whether it now
    /// accepts the key.
    Validator,
    /// Recorded `unverified` (or no record): launch a value; an effect is a
    /// finding to record.
    Probe,
}

/// The keys step (b) checks for `agent` at a new release `version`, and how
/// (one entry per key of [`CONFIG_KEYS`]). ZCode is checked from its
/// documentation and source only, since running it opens its desktop
/// application; the runner skips it.
pub fn config_facet_check_plan(
    facets: ConfigFacets,
    agent: AgentSoftware,
    version: Option<&str>,
) -> Vec<(String, CheckExpectation)> {
    CONFIG_KEYS
        .iter()
        .map(|config_key| {
            let key = config_key.for_agent(agent);
            let expectation = match facets.lookup(agent, version, &key).support {
                ConfigSupport::Supported | ConfigSupport::Partial(_) => CheckExpectation::Effect,
                ConfigSupport::Unsupported(_) => CheckExpectation::Validator,
                ConfigSupport::Unverified(_) => CheckExpectation::Probe,
            };
            (key, expectation)
        })
        .collect()
}

/// One difference between a release's observed behaviour and the record: a
/// facet-diff line of the upkeep check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFacetDiff {
    /// The agent.
    pub agent: AgentSoftware,
    /// The release, as observed (`None` when its version is unknown).
    pub version: Option<String>,
    /// What differs.
    pub kind: ConfigFacetDiffKind,
}

/// What a [`ConfigFacetDiff`] says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigFacetDiffKind {
    /// No record of the agent covers the release: every key is unverified
    /// for it, and the release in use is reported.
    NoRecord,
    /// A key's observation contradicts its record.
    Key {
        /// The key, relative to `agent-config.`.
        key: String,
        /// The recorded support.
        recorded: ConfigSupport,
        /// What was observed.
        observed: Observed,
    },
}

impl ConfigFacetDiff {
    /// The support the record should change to, as the proposal of step (c)
    /// states it.
    pub fn proposed_support(&self) -> &'static str {
        match &self.kind {
            ConfigFacetDiffKind::NoRecord => "a record for this release",
            ConfigFacetDiffKind::Key { observed, .. } => match observed {
                Observed::InEffect => "supported (re-measure its features)",
                Observed::Accepted => "unverified until a value is observed in effect",
                Observed::NoEffect | Observed::Rejected => {
                    "unsupported, with the observation as the reason"
                }
            },
        }
    }

    /// The edit step (c) proposes: which record to change, from which
    /// version, to what.
    pub fn proposed_edit(&self) -> String {
        let release = self.release();
        match &self.kind {
            ConfigFacetDiffKind::NoRecord => format!(
                "{CONFIG_FACET_RECORDS_FILE}: add {release} records for every key (none covers \
                 this release)"
            ),
            ConfigFacetDiffKind::Key { key, .. } => format!(
                "{CONFIG_FACET_RECORDS_FILE}: record agent-config.{key} for {release} onwards \
                 as {}",
                self.proposed_support()
            ),
        }
    }

    fn release(&self) -> String {
        format!(
            "{} {}",
            self.agent.cli_arg(),
            self.version.as_deref().unwrap_or("(unknown version)")
        )
    }
}

/// The file the authored records live in, which step (c)'s proposal edits
/// (the `commands` and `subagents` records are in `config_facet.rs` beside
/// it).
pub const CONFIG_FACET_RECORDS_FILE: &str =
    "crates/ah-scenario-format/src/agent_question/config_facet_records.rs";

impl std::fmt::Display for ConfigFacetDiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let release = self.release();
        match &self.kind {
            ConfigFacetDiffKind::NoRecord => {
                write!(
                    f,
                    "{release}: no configuration-facet record covers this version"
                )
            }
            ConfigFacetDiffKind::Key {
                key,
                recorded,
                observed,
            } => write!(
                f,
                "{release}: agent-config.{key}, recorded: {}, observed: {}",
                support_label(*recorded),
                observed.label()
            ),
        }
    }
}

/// The word for a support in a facet-diff line.
pub fn support_label(support: ConfigSupport) -> &'static str {
    match support {
        ConfigSupport::Supported => "supported",
        ConfigSupport::Partial(_) => "partial",
        ConfigSupport::Unsupported(_) => "unsupported",
        ConfigSupport::Unverified(_) => "unverified",
    }
}

/// The configuration-facet check of the upkeep workflow (ACM-AREQ1 step
/// (b)): the facet-diff lines for `agent` at `version` given what the release
/// was observed to do. Empty when the observations agree with the record.
///
/// - No record of the agent covers the release: one line saying so, whatever
///   was observed (the release in use is reported).
/// - Recorded `supported` or `partial`: a line when the value had no effect
///   or the validator rejected it.
/// - Recorded `unsupported`: a line when the release accepts the key or the
///   value took effect.
/// - Recorded `unverified` (or no record for the key): a line when the value
///   took effect, which is a finding to record.
pub fn config_facet_diff(
    facets: ConfigFacets,
    agent: AgentSoftware,
    version: Option<&str>,
    observations: &[ConfigObservation],
) -> Vec<ConfigFacetDiff> {
    let release = version.map(str::to_string);
    if !facets.covers(agent, version) {
        return vec![ConfigFacetDiff {
            agent,
            version: release,
            kind: ConfigFacetDiffKind::NoRecord,
        }];
    }
    observations
        .iter()
        .filter_map(|observation| {
            let recorded = facets.lookup(agent, version, &observation.key).support;
            let differs = match recorded {
                ConfigSupport::Supported | ConfigSupport::Partial(_) => matches!(
                    observation.observed,
                    Observed::NoEffect | Observed::Rejected
                ),
                ConfigSupport::Unsupported(_) => matches!(
                    observation.observed,
                    Observed::InEffect | Observed::Accepted
                ),
                ConfigSupport::Unverified(_) => observation.observed == Observed::InEffect,
            };
            differs.then(|| ConfigFacetDiff {
                agent,
                version: release.clone(),
                kind: ConfigFacetDiffKind::Key {
                    key: observation.key.clone(),
                    recorded,
                    observed: observation.observed,
                },
            })
        })
        .collect()
}

/// The version in an agent's `--version` output: the first
/// whitespace-separated word that starts with a digit (or `v` and a digit),
/// with trailing punctuation removed (`2.1.322 (Claude Code)` → `2.1.322`,
/// `codex-cli 0.167.1` → `0.167.1`). A build tag stays
/// (`2026.11.10-731fb78`); version-scope resolution orders it.
pub fn normalize_agent_version(output: &str) -> Option<&str> {
    let starts_with_number = |word: &str| {
        let core = word.strip_prefix(['v', 'V']).unwrap_or(word);
        core.starts_with(|c: char| c.is_ascii_digit())
    };
    let word = output.split_whitespace().find(|word| starts_with_number(word))?;
    let word = word.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
    (!word.is_empty()).then_some(word)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SAC-M7's measured session-settings records replace the seeded ones of
    /// the same agent and key: no pair is recorded in both tables (a seeded
    /// record left beside a measured one would still answer for the versions
    /// before the measured one), and no record in the whole table repeats an
    /// agent, key and version scope (the later one would never be read).
    #[test]
    fn each_agent_and_key_is_recorded_in_one_table_without_duplicates() {
        let measured: Vec<&ConfigFacetEntry> = session_settings::SESSION_SETTINGS_FACETS
            .iter()
            .chain(session_settings::LAUNCHER_FACETS)
            .chain(promoted::PROMOTED_FACETS)
            .chain(promoted::UNMEASURED_FACETS)
            .collect();
        assert!(!measured.is_empty());
        for entry in &measured {
            assert!(
                !super::super::config_facet_records::RECORDS
                    .iter()
                    .chain(COMMAND_RECORDS)
                    .any(|seeded| seeded.agent == entry.agent && seeded.key == entry.key),
                "{:?} {} has a measured record and a seeded one",
                entry.agent,
                entry.key
            );
        }
        let all: Vec<&ConfigFacetEntry> = CONFIG_FACETS.entries().collect();
        for (index, entry) in all.iter().enumerate() {
            for other in &all[index + 1..] {
                assert!(
                    !(entry.agent == other.agent
                        && entry.key == other.key
                        && format!("{:?}", entry.versions) == format!("{:?}", other.versions)),
                    "duplicate record {:?} {} {:?}",
                    entry.agent,
                    entry.key,
                    entry.versions
                );
            }
        }
    }

    #[test]
    fn a_measured_version_and_later_ones_are_supported_and_earlier_ones_unverified() {
        let at = config_facet(
            AgentSoftware::Claude,
            Some("2.1.322 (Claude Code)"),
            COMMANDS,
        );
        assert_eq!(at.support, ConfigSupport::Supported);
        assert_eq!(at.feature("positional"), ConfigSupport::Supported);
        assert_eq!(
            at.native_form,
            command(CommandFile::ClaudeCommand, TemplateDialect::Claude)
        );
        let later = config_facet(AgentSoftware::Claude, Some("2.2.0"), COMMANDS);
        assert_eq!(later.support, ConfigSupport::Supported);
        let earlier = config_facet(AgentSoftware::Claude, Some("2.0.1"), COMMANDS);
        assert_eq!(earlier.support, ConfigSupport::Unverified(NO_RECORD));
        assert_eq!(earlier.basis, None);
        assert_eq!(earlier.native_form, None);
        // An unknown version matches only `Any` records.
        let unknown = config_facet(AgentSoftware::Claude, None, COMMANDS);
        assert!(matches!(unknown.support, ConfigSupport::Unverified(_)));
    }

    #[test]
    fn codex_custom_prompts_end_at_their_removal() {
        let new = config_facet(AgentSoftware::Codex, Some("codex-cli 0.167.1"), COMMANDS);
        assert!(
            matches!(new.support, ConfigSupport::Unsupported(_)),
            "{new:?}"
        );
        assert_eq!(new.native_form, None, "a removed form is not recorded");
        let old = config_facet(AgentSoftware::Codex, Some("codex-cli 0.117.2"), COMMANDS);
        assert!(
            matches!(old.support, ConfigSupport::Unverified(_)),
            "{old:?}"
        );
        let unknown = config_facet(AgentSoftware::Codex, None, COMMANDS);
        assert!(
            matches!(unknown.support, ConfigSupport::Unverified(_)),
            "{unknown:?}"
        );
    }

    #[test]
    fn a_key_without_a_record_is_unverified_in_every_agent() {
        for &agent in AgentSoftware::all() {
            // Keys no schema declares (SAC-M12's agent-specific keys and
            // `native` have records now; another agent's key, or a file id
            // none lists, has none).
            for key in [
                "no-such-key",
                "agents.claude.model-verbosity",
                "agents.claude.native-files.none",
            ] {
                let facet = config_facet(agent, Some("99.0.0"), key);
                assert!(!facet.support.delivers(), "{agent:?} {key}: {facet:?}");
                assert_eq!(facet.native_form, None, "{agent:?} {key}");
            }
        }
    }

    #[test]
    fn a_feature_the_record_does_not_list_is_unverified() {
        let facet = config_facet(AgentSoftware::Gemini, Some("0.68.0"), COMMANDS);
        assert_eq!(
            facet.feature("no-such-feature"),
            ConfigSupport::Unverified(FEATURE_NOT_RECORDED)
        );
        assert!(matches!(
            facet.feature("positional"),
            ConfigSupport::Unsupported(_)
        ));
    }

    /// Exactly the measured rows deliver; each names its native form, every
    /// template feature and the per-command model, and is measured on the
    /// version its scope starts from.
    #[test]
    fn the_supported_records_are_the_measured_rows() {
        let mut supported: Vec<&str> = Vec::new();
        for entry in COMMAND_RECORDS.iter().filter(|entry| entry.support.delivers()) {
            assert!(entry.native_form.is_some(), "{entry:?}");
            for feature in ["arguments", "positional", "shell", "file", "model"] {
                assert!(
                    entry.features.iter().any(|(name, _)| *name == feature),
                    "{entry:?} lists {feature}"
                );
            }
            let VersionScope::From(anchor) = entry.versions else {
                panic!("a supported record starts at its measured version: {entry:?}");
            };
            let Basis::Measured { version, .. } = entry.basis else {
                panic!("a supported record is measured: {entry:?}");
            };
            assert_eq!(normalize_agent_version(version), Some(anchor), "{entry:?}");
            supported.push(entry.agent.cli_arg());
        }
        supported.sort_unstable();
        // `antigravity` and `cursor-gui` are the GUI launchers, measured in
        // SAC-M9.
        assert_eq!(
            supported,
            [
                "antigravity",
                "claude",
                "copilot",
                "cursor-cli",
                "cursor-gui",
                "gemini",
                "grok",
                "opencode"
            ]
        );
    }

    #[test]
    fn versions_are_read_from_the_agents_own_output() {
        assert_eq!(
            normalize_agent_version("2.1.322 (Claude Code)"),
            Some("2.1.322")
        );
        assert_eq!(
            normalize_agent_version("codex-cli 0.167.1"),
            Some("0.167.1")
        );
        assert_eq!(
            normalize_agent_version("2026.11.10-731fb78"),
            Some("2026.11.10-731fb78")
        );
        assert_eq!(normalize_agent_version("grok v1.0.77,"), Some("v1.0.77"));
        assert_eq!(normalize_agent_version("1.0.77,"), Some("1.0.77"));
        assert_eq!(normalize_agent_version("unknown"), None);
        let cursor = config_facet(
            AgentSoftware::CursorCli,
            Some("2026.11.10-731fb78"),
            COMMANDS,
        );
        assert_eq!(cursor.support, ConfigSupport::Supported);
        let newer = config_facet(
            AgentSoftware::CursorCli,
            Some("2026.12.01-0abc123"),
            COMMANDS,
        );
        assert_eq!(newer.support, ConfigSupport::Supported);
        let older = config_facet(
            AgentSoftware::CursorCli,
            Some("2026.09.28-64d2043"),
            COMMANDS,
        );
        assert!(!older.support.delivers(), "{older:?}");
    }

    /// Permissions.md's table says "none documented" for MiniMax Code's
    /// rules. An absent document is no evidence the agent lacks them, so the
    /// records are unverified (as Muse's), not unsupported.
    #[test]
    fn undocumented_minimax_permission_rules_are_unverified() {
        for key in ["permissions.allow", "permissions.ask", "permissions.deny"] {
            let facet = config_facet(AgentSoftware::MinimaxCode, Some("0.7.6"), key);
            assert!(
                matches!(facet.support, ConfigSupport::Unverified(reason) if reason != NO_RECORD),
                "{key}: {facet:?}"
            );
        }
    }

    #[test]
    fn per_agent_keys_are_spelled_with_the_agents_cli_name() {
        let model = CONFIG_KEYS
            .iter()
            .find(|key| key.key == "agents.<agent>.model")
            .expect("the per-agent model key");
        assert!(model.is_per_agent());
        assert_eq!(
            model.for_agent(AgentSoftware::MinimaxCode),
            "agents.minimax-code.model"
        );
        let facet = config_facet(
            AgentSoftware::Claude,
            Some("2.1.322"),
            "agents.claude.model",
        );
        assert_eq!(facet.support, ConfigSupport::Supported);
        assert_eq!(
            facet.native_form.and_then(NativeForm::at),
            Some("--model"),
            "{facet:?}"
        );
    }

    /// A release no record covers gets one line, whatever was observed; a
    /// covered release gets a line per contradicted record only.
    #[test]
    fn the_configuration_facet_check_reports_contradictions_only() {
        let observe = |key: &str, observed| ConfigObservation {
            key: key.to_string(),
            observed,
        };
        let uncovered = config_facet_diff(
            CONFIG_FACETS,
            AgentSoftware::Gemini,
            Some("0.1.0"),
            &[observe(COMMANDS, Observed::InEffect)],
        );
        assert_eq!(uncovered.len(), 1);
        assert_eq!(uncovered[0].kind, ConfigFacetDiffKind::NoRecord);
        assert_eq!(
            uncovered[0].to_string(),
            "gemini 0.1.0: no configuration-facet record covers this version"
        );
        assert_eq!(
            uncovered[0].proposed_edit(),
            format!(
                "{CONFIG_FACET_RECORDS_FILE}: add gemini 0.1.0 records for every key (none \
                 covers this release)"
            )
        );
        let covered = config_facet_diff(
            CONFIG_FACETS,
            AgentSoftware::Gemini,
            Some("0.70.0"),
            &[
                observe(COMMANDS, Observed::InEffect),
                observe("effort", Observed::Rejected),
                observe("model-tiers", Observed::InEffect),
                observe("model-tiers", Observed::NoEffect),
            ],
        );
        let lines: Vec<String> = covered.iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            ["gemini 0.70.0: agent-config.model-tiers, recorded: unverified, observed: in effect"]
        );
        assert!(covered[0].proposed_edit().starts_with(CONFIG_FACET_RECORDS_FILE));
    }

    /// The `subagents` records: every delivering record names a subagent
    /// form and starts at a version it rests on; every agent of the
    /// Subagents.md table has a record, and the agents without the concept
    /// name no form.
    #[test]
    fn the_subagent_records_name_their_forms() {
        let mut delivering: Vec<&str> = Vec::new();
        for entry in SUBAGENT_RECORDS.iter() {
            if entry.support.delivers() {
                assert!(
                    matches!(entry.native_form, Some(NativeForm::Subagent { .. })),
                    "{entry:?}"
                );
                assert!(
                    matches!(entry.versions, VersionScope::From(_)),
                    "a delivering record starts at the version it rests on: {entry:?}"
                );
                delivering.push(entry.agent.cli_arg());
            }
        }
        delivering.sort_unstable();
        assert_eq!(
            delivering,
            [
                "claude",
                "codex",
                "copilot",
                "cursor-cli",
                "gemini",
                "opencode"
            ]
        );
        for agent in [
            AgentSoftware::Amp,
            AgentSoftware::Goose,
            AgentSoftware::Zcode,
            AgentSoftware::MinimaxCode,
        ] {
            let facet = config_facet(agent, Some("1.0.0"), SUBAGENTS);
            assert!(
                matches!(facet.support, ConfigSupport::Unsupported(_)),
                "{agent:?}: {facet:?}"
            );
            assert_eq!(facet.native_form, None, "{agent:?}");
        }
        let grok = config_facet(
            AgentSoftware::Grok,
            Some("grok 1.0.77 (50ca579fa996)"),
            SUBAGENTS,
        );
        assert!(
            matches!(grok.support, ConfigSupport::Unsupported(_)),
            "{grok:?}"
        );
        let cursor = config_facet(
            AgentSoftware::CursorCli,
            Some("2026.11.10-731fb78"),
            SUBAGENTS,
        );
        assert_eq!(
            cursor.native_form,
            subagent(
                SubagentFile::CursorAgentMarkdown,
                ToolRestriction::ReadOnlySwitch
            )
        );
        assert!(matches!(cursor.feature("tools"), ConfigSupport::Partial(_)));
    }

    /// The `hooks` records (SAC-M5): the delivering ones are the measured
    /// agents and the documented rows, each with its `Hooks` form; a measured
    /// row starts at its measured version and has `deny` measured; the
    /// unverified and unsupported rows say why.
    #[test]
    fn the_delivering_hook_records_are_the_measured_and_documented_rows() {
        use super::super::config_facet_records::HOOKS;
        const EVENTS: [&str; 12] = [
            "session-start",
            "session-end",
            "user-prompt-submit",
            "pre-tool-use",
            "post-tool-use",
            "post-tool-use-failure",
            "permission-request",
            "stop",
            "subagent-start",
            "subagent-stop",
            "pre-compact",
            "notification",
        ];
        let mut measured: Vec<&str> = Vec::new();
        let mut documented: Vec<&str> = Vec::new();
        for entry in CONFIG_FACETS.entries().filter(|entry| entry.key == HOOKS) {
            for (name, _) in entry.features {
                assert!(
                    EVENTS.contains(name) || ["deny", "ask", "additional-context"].contains(name),
                    "{entry:?}: unknown feature {name}"
                );
            }
            if !entry.support.delivers() {
                continue;
            }
            assert!(
                matches!(entry.native_form, Some(NativeForm::Hooks { .. })),
                "{entry:?}"
            );
            match entry.basis {
                Basis::Measured { version, .. } => {
                    let VersionScope::From(anchor) = entry.versions else {
                        panic!("a measured hook record starts at its version: {entry:?}");
                    };
                    assert_eq!(normalize_agent_version(version), Some(anchor), "{entry:?}");
                    assert_eq!(
                        entry.features.iter().find(|(name, _)| *name == "deny").map(|f| f.1),
                        Some(ConfigSupport::Supported),
                        "a measured delivering record's deny is measured: {entry:?}"
                    );
                    for feature in ["ask", "additional-context"] {
                        assert!(
                            entry.features.iter().any(|(name, _)| *name == feature),
                            "{entry:?} lists {feature}"
                        );
                    }
                    measured.push(entry.agent.cli_arg());
                }
                Basis::Documented { .. } => documented.push(entry.agent.cli_arg()),
            }
        }
        measured.sort_unstable();
        documented.sort_unstable();
        assert_eq!(
            measured,
            ["claude", "codex", "gemini", "grok", "muse", "opencode"]
        );
        assert_eq!(documented, ["copilot", "cursor-cli", "goose", "qwen"]);
        // Measured not to block (Amp, Antigravity CLI, MiniMax Code) and no
        // session-private location (ZCode): nothing is delivered.
        for (agent, version) in [
            (AgentSoftware::Amp, "0.0.1794369644"),
            (AgentSoftware::AntiGravity, "1.5.5"),
            (AgentSoftware::MinimaxCode, "0.7.6"),
            (AgentSoftware::Zcode, "99.0.0"),
        ] {
            let facet = config_facet(agent, Some(version), HOOKS);
            assert!(!facet.support.delivers(), "{agent:?}: {facet:?}");
        }
        let zcode = config_facet(AgentSoftware::Zcode, None, HOOKS);
        assert!(
            matches!(zcode.support, ConfigSupport::Unsupported(reason)
                if reason.starts_with("no-session-private-location")),
            "{zcode:?}"
        );
    }

    #[test]
    fn codex_caps_session_end_and_cannot_ask() {
        use super::super::config_facet_records::HOOKS;
        let facet = config_facet(AgentSoftware::Codex, Some("codex-cli 0.167.1"), HOOKS);
        let Some(NativeForm::Hooks {
            timeout_caps,
            dialect,
            ..
        }) = facet.native_form
        else {
            panic!("{facet:?}");
        };
        assert_eq!(dialect, HookDialect::Codex);
        assert_eq!(timeout_caps, &[("session-end", 3)]);
        assert!(matches!(
            facet.feature("ask"),
            ConfigSupport::Unsupported(_)
        ));
        assert!(matches!(
            facet.feature("notification"),
            ConfigSupport::Unsupported(_)
        ));
        assert!(facet.native_form.and_then(NativeForm::at).is_some());
        let older = config_facet(AgentSoftware::Codex, Some("0.166.0"), HOOKS);
        assert!(!older.support.delivers(), "{older:?}");
    }

    #[test]
    fn hook_dialects_round_trip_their_ids() {
        for dialect in HookDialect::ALL {
            assert_eq!(HookDialect::from_id(dialect.id()), Some(dialect));
        }
        assert_eq!(HookDialect::from_id("nope"), None);
    }

    /// Every per-agent record is spelled with its agent's canonical
    /// configuration name (`Agent-Specific.md` § Agent names), as
    /// [`ConfigKey::for_agent`] looks it up: the Cursor GUI's records are
    /// `agents.cursor.*`, the Antigravity CLI's `agents.antigravity-cli.*`,
    /// and no record keeps a launcher spelling (`cursor-gui`, `agy`) or an
    /// alias, which no lookup would ever reach.
    #[test]
    fn per_agent_records_use_the_canonical_configuration_names() {
        use ah_domain_types::agent_config_names::config_agent_name;
        let mut checked = 0;
        for entry in CONFIG_FACETS.entries() {
            let Some(rest) = entry.key.strip_prefix("agents.") else {
                continue;
            };
            let agent = rest.split('.').next().unwrap_or_default();
            assert_eq!(
                agent,
                config_agent_name(entry.agent),
                "{:?}'s record {} names another agent",
                entry.agent,
                entry.key
            );
            checked += 1;
        }
        assert!(checked > 0, "per-agent records exist");
        let model = CONFIG_KEYS
            .iter()
            .find(|key| key.key == "agents.<agent>.model")
            .expect("the per-agent model key");
        assert_eq!(
            model.for_agent(AgentSoftware::Cursor),
            "agents.cursor.model"
        );
        assert_eq!(
            model.for_agent(AgentSoftware::CursorCli),
            "agents.cursor-cli.model"
        );
        assert_eq!(
            model.for_agent(AgentSoftware::AntiGravity),
            "agents.antigravity-cli.model"
        );
        assert_eq!(
            model.for_agent(AgentSoftware::Antigravity),
            "agents.antigravity.model"
        );
        assert_eq!(
            model.for_agent(AgentSoftware::MinimaxCode),
            "agents.minimax-code.model"
        );
    }
}
