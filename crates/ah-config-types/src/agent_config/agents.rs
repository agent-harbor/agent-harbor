// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `agent-config.agents` table read as data
//! (`specs/Shared-Agent-Configuration/Agent-Specific.md` § The agent table;
//! SAC-M12).
//!
//! [`super::schema`] declares one struct per agent, because each agent's
//! table refuses the keys of every other agent. The validator and the
//! resolver read every agent's table the same way, so this module turns a
//! layer's [`AgentsTable`] into one [`AgentTableView`] per agent it sets: the
//! agent's canonical name, the spelling the layer wrote, the per-agent
//! forms of the shared keys as an [`AgentConfigSection`] (read by the same
//! resolver as the shared section, `README.md` § Per-agent forms and
//! precedence), the native pass-through and the agent's own keys as JSON.
//!
//! The data tables of the agent-specific keys (their security class and
//! whether they are presentation keys read from user layers only), the
//! deprecated aliases a promotion leaves behind, and the reserved names are
//! here too, so the validator, the resolver and the facet agree on them.

use serde_json::{Map, Value};

use super::schema::{AgentConfigSection, AgentsTable};

/// The agent names the table accepts, with their aliases: the table of
/// `ah_domain_types::agent_config_names` (`Agent-Specific.md` § Agent
/// names), which the configuration facet spells its keys with too.
pub use ah_domain_types::agent_config_names::{
    CONFIG_AGENT_NAMES, ConfigAgentName, config_agent, config_agent_name, config_agent_of,
};

/// The canonical name of the agent `spelling` names (its name or an alias),
/// if it is one.
pub fn canonical_agent(spelling: &str) -> Option<&'static str> {
    config_agent(spelling).map(|agent| agent.name)
}

/// Every accepted spelling, canonical names first in table order, for a
/// message listing them.
pub fn accepted_spellings() -> String {
    CONFIG_AGENT_NAMES
        .iter()
        .map(|agent| {
            if agent.aliases.is_empty() {
                format!("`{}`", agent.name)
            } else {
                let aliases: Vec<String> =
                    agent.aliases.iter().map(|alias| format!("`{alias}`")).collect();
                format!("`{}` (alias {})", agent.name, aliases.join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Names reserved for the launchers to come: their tables are specified, and
/// until a launcher exists they fail validation as an unknown agent.
pub const RESERVED_AGENTS: &[&str] = &["crush", "kimi"];

/// Whether the agent named `name` (canonical) is a GUI launcher, which has no
/// session-private settings file: every key of its table is reported
/// `unsupported(no-session-private-location)`.
pub fn is_gui_agent(name: &str) -> bool {
    config_agent(name).is_some_and(ConfigAgentName::is_gui)
}

/// How an agent-specific key is merged and trusted (`Agent-Specific.md`
/// § The agent table: **U** and **SC**).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecificClass {
    /// An ordinary preference: the highest layer that sets it wins.
    Plain,
    /// Terminal presentation, read from the user's own layers only (**U**).
    UserOnly,
    /// Security-critical (**SC**): a repository or workspace layer's value
    /// needs consent, keyed by its dotted key with its canonical JSON as the
    /// text, and is refused under a third-party grant.
    SecurityCritical,
    /// Security-critical and monotonic over these values, strictest first:
    /// a value no looser than the one in effect (or than the strictest, with
    /// none) applies from any layer; a looser one is gated.
    Monotonic(&'static [&'static str]),
}

/// One agent-specific key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpecificKey {
    /// The agent's canonical name.
    pub agent: &'static str,
    /// The key, relative to `agent-config.agents.<agent>.`.
    pub key: &'static str,
    /// Its merge and trust class.
    pub class: SpecificClass,
    /// A keyed map (`formatters.<name>`, `model-aliases.<name>`), merged by
    /// the named-item rules: each name's table from the highest layer that
    /// defines it, whole.
    pub keyed: bool,
}

const fn plain(agent: &'static str, key: &'static str) -> SpecificKey {
    SpecificKey {
        agent,
        key,
        class: SpecificClass::Plain,
        keyed: false,
    }
}

const fn user_only(agent: &'static str, key: &'static str) -> SpecificKey {
    SpecificKey {
        agent,
        key,
        class: SpecificClass::UserOnly,
        keyed: false,
    }
}

const fn critical(agent: &'static str, key: &'static str) -> SpecificKey {
    SpecificKey {
        agent,
        key,
        class: SpecificClass::SecurityCritical,
        keyed: false,
    }
}

/// Every agent-specific key of `Agent-Specific.md` § Per-agent keys, for the
/// agents with a launcher. The schema declares each as a field of its agent's
/// table; `agent_config_sac_m12` checks that the two agree.
pub const SPECIFIC_KEYS: &[SpecificKey] = &[
    plain("claude", "language"),
    plain("claude", "thinking"),
    user_only("claude", "spinner-tips-override"),
    user_only("claude", "spinner-verbs"),
    plain("claude", "worktree"),
    plain("claude", "plans-directory"),
    plain("claude", "git-instructions"),
    plain("codex", "model-reasoning-summary"),
    plain("codex", "model-verbosity"),
    user_only("codex", "file-opener"),
    SpecificKey {
        agent: "gemini",
        key: "model-aliases",
        class: SpecificClass::Plain,
        keyed: true,
    },
    plain("qwen", "side-models"),
    plain("copilot", "start-mode"),
    plain("copilot", "max-autopilot-continues"),
    plain("copilot", "auto-tier"),
    plain("copilot", "secret-env-vars"),
    critical("cursor-cli", "worktree-setup"),
    plain("cursor-cli", "http1"),
    plain("opencode", "formatters-enabled"),
    SpecificKey {
        agent: "opencode",
        key: "formatters",
        class: SpecificClass::SecurityCritical,
        keyed: true,
    },
    SpecificKey {
        agent: "opencode",
        key: "share",
        class: SpecificClass::Monotonic(&["disabled", "manual", "auto"]),
        keyed: false,
    },
    critical("goose", "builtin-extensions"),
    critical("goose", "recipe-paths"),
    critical("goose", "recipe-repo"),
    critical("goose", "search-paths"),
    critical("grok", "load-envrc"),
    plain("grok", "goal"),
    plain("grok", "worktree-mode"),
    critical("antigravity-cli", "approval-mode"),
    critical("antigravity-cli", "artifact-review"),
    critical("antigravity-cli", "non-workspace-access"),
    critical("zcode", "approval-mode"),
    plain("zcode", "features"),
    user_only("zcode", "locale"),
    critical("minimax-code", "approval-mode"),
    plain("minimax-code", "model-source"),
    plain("minimax-code", "model-variant"),
    plain("minimax-code", "prompt-mode"),
    plain("minimax-code", "data-contribution"),
];

/// The agent-specific key `key` of `agent`, if there is one.
pub fn specific_key(agent: &str, key: &str) -> Option<&'static SpecificKey> {
    SPECIFIC_KEYS.iter().find(|entry| entry.agent == agent && entry.key == key)
}

/// The agent whose own key `key` is, when `key` is an agent-specific key of
/// exactly one agent (a key two agents share, `approval-mode`, names none).
pub fn owner_of(key: &str) -> Option<&'static str> {
    let mut owners = SPECIFIC_KEYS.iter().filter(|entry| entry.key == key).map(|entry| entry.agent);
    let first = owners.next()?;
    owners.next().is_none().then_some(first)
}

/// An agent-specific spelling left behind by a promotion to a shared key
/// (`README.md` § Shared first): accepted for one release as an alias of
/// the shared key's per-agent form, and reported deprecated by `ah config`
/// and the launch report each time it is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeprecatedAlias {
    /// The agent's canonical name.
    pub agent: &'static str,
    /// The deprecated spelling, relative to `agent-config.agents.<agent>.`.
    pub alias: &'static str,
    /// The key it stands for, relative to `agent-config.agents.<agent>.`.
    pub key: &'static str,
    /// The last release that accepts it.
    pub accepted_until: &'static str,
}

/// The deprecated aliases in force. Qwen Code's `fastModel` was studied as
/// one of its side models (the survey's "Auxiliary models" row) and promoted
/// to `agents.<agent>.secondary-model` with Kimi Code's secondary model
/// (SAC-M11), so `side-models.fast` is its agent-specific spelling.
pub const DEPRECATED_ALIASES: &[DeprecatedAlias] = &[DeprecatedAlias {
    agent: "qwen",
    alias: "side-models.fast",
    key: "secondary-model",
    accepted_until: "the first release after 2026-12",
}];

/// One agent's table in one layer, read as data.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentTableView {
    /// The agent's canonical name (`claude`, `minimax-code`).
    pub agent: &'static str,
    /// The spelling the layer wrote (`claude-code`, `agy` for an alias).
    pub spelling: &'static str,
    /// The per-agent forms of the shared keys, as a section the resolver
    /// reads like the shared one (its `agents` table is empty).
    pub section: AgentConfigSection,
    /// The per-agent-only keys.
    pub per_agent_only: PerAgentOnly,
    /// `native`: the native pass-through, as JSON.
    pub native: Map<String, Value>,
    /// `native-files.<id>`, as JSON, by file id.
    pub native_files: Map<String, Value>,
    /// The agent's own keys that are set, as JSON, by key.
    pub specific: Map<String, Value>,
}

/// The keys every agent's table has: the per-agent-only keys, the per-agent
/// forms and the pass-through. Anything else an agent's table holds is one of
/// its own keys.
const COMMON_KEYS: &[&str] = &[
    "model",
    "effort",
    "fallback-models",
    "secondary-model",
    "keymap",
    "permissions",
    "env",
    "context",
    "telemetry",
    "auto-memory",
    "commit-attribution",
    "ui",
    "checkpointing",
    "compaction",
    "context-window",
    "max-turns",
    "headless-timeout",
    "session-retention-days",
    "prompt-history",
    "session-titles",
    "ask-user",
    "output-style",
    "disabled-tools",
    "subagent-delegation",
    "web-search",
    "web-fetch",
    "shell",
    "shell-timeout-secs",
    "tool-environment",
    "additional-directories",
    "dangerous-command-guard",
    "agent-sandbox",
    "lsp",
    "native",
    "native-files",
];

/// Whether `key` is one of the keys every agent's table has.
pub fn is_common_key(key: &str) -> bool {
    COMMON_KEYS.contains(&key)
}

/// Every agent table `table` sets, in [`CONFIG_AGENT_NAMES`] order (each
/// alias right after its agent's own name).
pub fn agent_views(table: &AgentsTable) -> Vec<AgentTableView> {
    let mut views = Vec::new();
    macro_rules! view {
        ($field:ident, $agent:literal, $spelling:literal) => {
            if let Some(entry) = &table.$field {
                views.push(view_of($agent, $spelling, entry, section_of!(entry)));
            }
        };
    }
    // Every agent struct has the same common fields (`schema::agent_table!`),
    // so one expansion builds the section for each.
    macro_rules! section_of {
        ($entry:expr) => {{
            let entry = $entry;
            let mut section = AgentConfigSection {
                permissions: entry.permissions.clone(),
                effort: entry.effort,
                env: entry.env.clone(),
                context: entry.context.clone(),
                telemetry: entry.telemetry,
                auto_memory: entry.auto_memory,
                commit_attribution: entry.commit_attribution,
                ui: entry.ui.clone(),
                checkpointing: entry.checkpointing,
                compaction: entry.compaction.clone(),
                context_window: entry.context_window,
                max_turns: entry.max_turns,
                headless_timeout: entry.headless_timeout.clone(),
                session_retention_days: entry.session_retention_days,
                prompt_history: entry.prompt_history,
                session_titles: entry.session_titles,
                ask_user: entry.ask_user,
                output_style: entry.output_style.clone(),
                disabled_tools: entry.disabled_tools.clone(),
                subagent_delegation: entry.subagent_delegation,
                web_search: entry.web_search,
                web_fetch: entry.web_fetch,
                shell: entry.shell.clone(),
                shell_timeout_secs: entry.shell_timeout_secs,
                tool_environment: entry.tool_environment.clone(),
                additional_directories: entry.additional_directories.clone(),
                dangerous_command_guard: entry.dangerous_command_guard,
                agent_sandbox: entry.agent_sandbox.clone(),
                ..AgentConfigSection::default()
            };
            section.lsp.enabled = entry.lsp.enabled;
            (
                section,
                PerAgentOnly {
                    model: entry.model.clone(),
                    fallback_models: entry.fallback_models.clone(),
                    secondary_model: entry.secondary_model.clone(),
                    keymap: entry.keymap.clone(),
                },
            )
        }};
    }
    // Each field is one spelling of `CONFIG_AGENT_NAMES`; the test
    // `every_spelling_has_a_table_field` checks that the two agree.
    view!(claude, "claude", "claude");
    view!(claude_code, "claude", "claude-code");
    view!(codex, "codex", "codex");
    view!(gemini, "gemini", "gemini");
    view!(qwen, "qwen", "qwen");
    view!(copilot, "copilot", "copilot");
    view!(cursor_cli, "cursor-cli", "cursor-cli");
    view!(cursor_agent, "cursor-cli", "cursor-agent");
    view!(opencode, "opencode", "opencode");
    view!(amp, "amp", "amp");
    view!(goose, "goose", "goose");
    view!(grok, "grok", "grok");
    view!(antigravity_cli, "antigravity-cli", "antigravity-cli");
    view!(agy, "antigravity-cli", "agy");
    view!(muse, "muse", "muse");
    view!(zcode, "zcode", "zcode");
    view!(minimax_code, "minimax-code", "minimax-code");
    view!(mcode, "minimax-code", "mcode");
    view!(cursor, "cursor", "cursor");
    view!(cursor_gui, "cursor", "cursor-gui");
    view!(cursor_app, "cursor", "cursor-app");
    view!(grok_build_app, "cursor", "grok-build-app");
    view!(antigravity, "antigravity", "antigravity");
    view!(antigravity_gui, "antigravity", "antigravity-gui");
    view!(antigravity_app, "antigravity", "antigravity-app");
    views
}

/// The per-agent-only keys of one table (`Session-Settings.md`: `model`,
/// `fallback-models`, `secondary-model`, `keymap`), which the resolver keeps
/// per agent rather than as a section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PerAgentOnly {
    /// `model`.
    pub model: Option<String>,
    /// `fallback-models`.
    pub fallback_models: Option<Vec<String>>,
    /// `secondary-model`.
    pub secondary_model: Option<String>,
    /// `keymap`.
    pub keymap: Option<std::collections::BTreeMap<String, super::schema::KeymapValue>>,
}

fn view_of<T: serde::Serialize>(
    agent: &'static str,
    spelling: &'static str,
    entry: &T,
    (section, per_agent_only): (AgentConfigSection, PerAgentOnly),
) -> AgentTableView {
    let json = serde_json::to_value(entry).unwrap_or(Value::Null);
    let mut object = match json {
        Value::Object(object) => object,
        _ => Map::new(),
    };
    let native = match object.remove("native") {
        Some(Value::Object(native)) => native,
        _ => Map::new(),
    };
    let native_files = match object.remove("native-files") {
        Some(Value::Object(files)) => files,
        _ => Map::new(),
    };
    // An unset field of an own key's table serializes as `null`; it is not
    // a value (OpenCode refuses `environment: null` in a formatter).
    let specific: Map<String, Value> = object
        .into_iter()
        .filter(|(key, _)| !COMMON_KEYS.contains(&key.as_str()))
        .map(|(key, value)| (key, without_nulls(value)))
        .collect();
    AgentTableView {
        agent,
        spelling,
        section,
        per_agent_only,
        native,
        native_files,
        specific,
    }
}

/// `value` with every `null` member of a table removed, recursively.
fn without_nulls(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key, without_nulls(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(without_nulls).collect()),
        other => other,
    }
}

/// Whether `table` loads as `agent`'s table (`agent` is a canonical name of
/// [`CONFIG_AGENT_NAMES`]). The validator asks it key by key, so a
/// value of the wrong type or outside a key's values is reported at its own
/// dotted key rather than at the agent's table.
pub fn fits_agent_table(agent: &str, table: &Value) -> bool {
    use super::schema::{
        AmpSettings, AntigravityCliSettings, ClaudeSettings, CodexSettings, CopilotSettings,
        CursorCliSettings, GeminiSettings, GooseSettings, GrokSettings, GuiAgentSettings,
        MinimaxCodeSettings, MuseSettings, OpenCodeSettings, QwenSettings, ZcodeSettings,
    };
    fn fits<T: serde::de::DeserializeOwned>(table: &Value) -> bool {
        serde_json::from_value::<T>(table.clone()).is_ok()
    }
    match agent {
        "claude" => fits::<ClaudeSettings>(table),
        "codex" => fits::<CodexSettings>(table),
        "gemini" => fits::<GeminiSettings>(table),
        "qwen" => fits::<QwenSettings>(table),
        "copilot" => fits::<CopilotSettings>(table),
        "cursor-cli" => fits::<CursorCliSettings>(table),
        "opencode" => fits::<OpenCodeSettings>(table),
        "amp" => fits::<AmpSettings>(table),
        "goose" => fits::<GooseSettings>(table),
        "grok" => fits::<GrokSettings>(table),
        "antigravity-cli" => fits::<AntigravityCliSettings>(table),
        "muse" => fits::<MuseSettings>(table),
        "zcode" => fits::<ZcodeSettings>(table),
        "minimax-code" => fits::<MinimaxCodeSettings>(table),
        "cursor" | "antigravity" => fits::<GuiAgentSettings>(table),
        _ => false,
    }
}
