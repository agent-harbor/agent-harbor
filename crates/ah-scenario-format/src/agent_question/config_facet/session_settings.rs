// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration facet's records of the **session settings** of
//! `specs/Shared-Agent-Configuration/Session-Settings.md` that SAC-M7
//! delivers: model and reasoning effort, the session environment, context
//! exclusion, the behaviour switches (`telemetry`, `auto-memory`,
//! `commit-attribution`) and the user-scope terminal presentation
//! (`ui.theme`, `ui.notifications`, `ui.status-line`).
//!
//! Each record says whether the agent hosts the key and, in its
//! [`SessionForm`], the native form a value becomes: which flag, variable or
//! settings key, and which native value each shared value maps to. The
//! translator (`ah_agents::agent_config::session_settings`) renders these and
//! owns the locations (which session-private file or argument carries a
//! [`SettingsDoc`]); it never decides support or form.
//!
//! Basis: `Measured` rows cite
//! `docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md`
//! (2026-12-04, plus its SAC-M7 section of 2026-12-05); `Documented` rows are
//! the spec's documentation facts (Qwen Code, Goose and ZCode are not
//! installed or not run on the measuring host) or, for the model and the
//! environment, the launcher's own code.

use ah_domain_types::AgentSoftware;

use super::{Basis, ConfigFacetEntry, ConfigSupport, NativeForm};
use crate::agent_question::capabilities::{VersionScope, resolve_version_scoped};

/// `agent-config.effort` (and its per-agent form `agents.<agent>.effort`).
pub const EFFORT: &str = "effort";
/// `agent-config.env.<NAME>`.
pub const ENV: &str = "env";
/// `agent-config.context.ignore`.
pub const CONTEXT_IGNORE: &str = "context.ignore";
/// `agent-config.context.respect-gitignore`.
pub const RESPECT_GITIGNORE: &str = "context.respect-gitignore";
/// `agent-config.telemetry`.
pub const TELEMETRY: &str = "telemetry";
/// `agent-config.auto-memory`.
pub const AUTO_MEMORY: &str = "auto-memory";
/// `agent-config.commit-attribution`.
pub const COMMIT_ATTRIBUTION: &str = "commit-attribution";
/// `agent-config.ui.theme`.
pub const UI_THEME: &str = "ui.theme";
/// `agent-config.ui.notifications`.
pub const UI_NOTIFICATIONS: &str = "ui.notifications";
/// `agent-config.ui.status-line`.
pub const UI_STATUS_LINE: &str = "ui.status-line";

/// A settings document an agent reads. Where this launch puts it (a
/// session-private file named by a flag or variable, an inline flag value,
/// or nowhere) is the translator's decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SettingsDoc {
    /// Claude Code settings, JSON (`--settings`, which outranks the user's,
    /// the project's and the local settings).
    ClaudeSettings,
    /// Gemini CLI system settings, JSON (`GEMINI_CLI_SYSTEM_SETTINGS_PATH`;
    /// the system scope overrides the user and workspace scopes).
    GeminiSystemSettings,
    /// Antigravity CLI session settings, JSON (`agy --settings`, "for this
    /// session only, never saved").
    AgySettings,
    /// OpenCode configuration, JSON (`OPENCODE_CONFIG`, merged over the
    /// global configuration).
    OpenCodeConfig,
    /// OpenCode TUI configuration, JSON (`OPENCODE_TUI_CONFIG`).
    OpenCodeTui,
    /// Copilot CLI `~/.copilot/config.json`.
    CopilotConfig,
    /// Cursor CLI `~/.cursor/cli-config.json`.
    CursorCliConfig,
    /// Grok Build `$GROK_HOME/config.toml`.
    GrokConfig,
    /// Amp's settings file.
    AmpSettings,
    /// Qwen Code `settings.json`.
    QwenSettings,
    /// ZCode's settings.
    ZcodeSettings,
    /// Copilot CLI `$COPILOT_HOME/settings.json`, the file `copilot config`
    /// writes (SAC-M11 measurement), which no launcher rewrites.
    CopilotSettings,
    /// Cursor CLI `~/.cursor/sandbox.json` (under the home directory, not
    /// `CURSOR_CONFIG_DIR`).
    CursorSandbox,
    /// MiniMax Code's runtime settings, whose session-private location is
    /// not known.
    MinimaxSettings,
}

/// Where one native value goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// A launch flag followed by the value (`--effort max`).
    Flag(&'static str),
    /// A launch flag alone; the value only selects whether it is passed.
    BareFlag(&'static str),
    /// A configuration-override flag: `<flag> <path>=<value>`, the value
    /// spelled as a TOML/JSON scalar (Codex and Muse `-c`).
    ConfigOverride {
        /// The flag.
        flag: &'static str,
        /// The dotted setting path.
        path: &'static str,
    },
    /// An environment variable of the agent process.
    Env(&'static str),
    /// A dotted key in a settings document.
    Setting {
        /// The document.
        doc: SettingsDoc,
        /// The dotted key.
        path: &'static str,
    },
}

/// A native value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Literal {
    /// A boolean.
    Bool(bool),
    /// A string.
    Str(&'static str),
    /// An integer (Antigravity's `historySize = 0`).
    Int(i64),
}

/// One native write: a value at a target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Write {
    /// Where.
    pub target: Target,
    /// What.
    pub value: Literal,
}

/// The writes one shared value becomes. `Some(&[])`: the value holds with no
/// setting (the agent's default, or nothing to remove). `None`: the agent has
/// no form for this value.
pub type Writes = Option<&'static [Write]>;

/// How a deny-read rule is spelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DenyStyle {
    /// `Read(<pattern>)` (Claude Code's and Grok Build's permission rules):
    /// appended to an array setting, or passed once per pattern to a flag.
    ReadRule,
    /// `{"<glob>": "deny"}` entries of an object setting (OpenCode
    /// `permission.read`).
    GlobDeny,
    /// `{"tool": "Read", "matches": {"path": "<glob>"}, "action": "reject"}`
    /// entries of an array setting (Amp `amp.permissions`).
    AmpReject,
}

/// How `context.ignore` is delivered (`Session-Settings.md` § Context
/// exclusion).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IgnoreForm {
    /// A deny rule per pattern.
    DenyRead {
        /// The setting or flag the rules go to.
        target: Target,
        /// Their spelling.
        style: DenyStyle,
    },
    /// A session-private ignore file (gitignore syntax, the patterns
    /// verbatim) whose path is appended to this array setting.
    IgnoreFile {
        /// The array setting listing ignore files.
        list: Target,
    },
    /// A project-root ignore file of this name, delivered by rule 3.
    ProjectIgnoreFile(&'static str),
}

/// The native form of a session setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionForm {
    /// The launcher's own model option (`AgentLaunchConfig::model`).
    LauncherModel,
    /// The agent process's environment.
    ProcessEnv,
    /// A reasoning effort setting.
    Effort {
        /// Where the level goes.
        target: Target,
        /// The shared levels the agent accepts and the native name of each,
        /// lowest first. A shared level not listed is clamped down to the
        /// nearest lower listed one.
        levels: &'static [(&'static str, &'static str)],
        /// Whether the agent accepts only the levels the selected model
        /// advertises ([`model_effort_levels`]).
        per_model: bool,
    },
    /// A boolean key.
    Switch {
        /// The writes of `true`.
        on: Writes,
        /// The writes of `false`.
        off: Writes,
    },
    /// An enumerated key (`ui.theme`, `commit-attribution`): each shared
    /// value's writes.
    Choice(&'static [(&'static str, Writes)]),
    /// A status-line command: `{"type": "command", "command": "<argv joined
    /// as a shell command>"}` at the target.
    StatusLine(Target),
    /// Context exclusion.
    Ignore(IgnoreForm),
}

impl Target {
    /// The flag, variable or settings key, as the agent spells it.
    pub const fn at(self) -> &'static str {
        match self {
            Target::Flag(flag) | Target::BareFlag(flag) => flag,
            Target::ConfigOverride { path, .. } | Target::Setting { path, .. } => path,
            Target::Env(name) => name,
        }
    }
}

/// The first target of `writes`, if any.
fn first_target(writes: &[Writes]) -> Option<&'static str> {
    writes
        .iter()
        .flatten()
        .flat_map(|writes| writes.iter())
        .map(|write| write.target.at())
        .next()
}

impl SessionForm {
    /// Where the form delivers a value, as the agent spells it: its first
    /// target (`NativeForm::at`), or what carries the value when no target
    /// does.
    pub fn at(self) -> &'static str {
        match self {
            // The launcher's model option (`-m` for Grok Build).
            SessionForm::LauncherModel => "--model",
            SessionForm::ProcessEnv => "the agent process's environment",
            SessionForm::Effort { target, .. } | SessionForm::StatusLine(target) => target.at(),
            SessionForm::Switch { on, off } => {
                first_target(&[on, off]).unwrap_or("no setting (the value holds as is)")
            }
            SessionForm::Choice(values) => {
                let writes: Vec<Writes> = values.iter().map(|(_, writes)| *writes).collect();
                first_target(&writes).unwrap_or("no setting (the value holds as is)")
            }
            SessionForm::Ignore(IgnoreForm::DenyRead { target, .. })
            | SessionForm::Ignore(IgnoreForm::IgnoreFile { list: target }) => target.at(),
            SessionForm::Ignore(IgnoreForm::ProjectIgnoreFile(file)) => file,
        }
    }
}

/// The shared effort levels, lowest first.
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Every shared level under its own name.
const SAME_LEVELS: &[(&str, &str)] = &[
    ("low", "low"),
    ("medium", "medium"),
    ("high", "high"),
    ("xhigh", "xhigh"),
    ("max", "max"),
];

/// The 2026-12-04 measurements.
const MEASUREMENTS: &str = "docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md (2026-12-04)";
/// The SAC-M7 measurements.
const SAC_M7_MEASUREMENTS: &str = "docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md § SAC-M7 measurements (2026-12-05)";

const fn measured(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: MEASUREMENTS,
    }
}

const fn measured_m7(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: SAC_M7_MEASUREMENTS,
    }
}

/// The spec's documentation facts for agents not measured.
const DOCUMENTED: Basis = Basis::Documented {
    source: "specs/Shared-Agent-Configuration/Session-Settings.md (documentation facts)",
    date: "2026-12-04",
};

/// The launcher's code: its model option and its process environment.
const LAUNCHER: Basis = Basis::Documented {
    source: "crates/ah-agents/src/<agent>.rs: the launcher applies `AgentLaunchConfig::model` and `env_vars`",
    date: "2026-12-05",
};

const fn rec(
    agent: AgentSoftware,
    versions: VersionScope,
    key: &'static str,
    support: ConfigSupport,
    form: Option<SessionForm>,
    basis: Basis,
) -> ConfigFacetEntry {
    ConfigFacetEntry {
        agent,
        versions,
        key,
        support,
        native_form: match form {
            Some(form) => Some(NativeForm::Session(form)),
            None => None,
        },
        features: &[],
        known_paths: super::NO_PATHS,
        basis,
    }
}

const fn w(target: Target, value: Literal) -> Write {
    Write { target, value }
}

const fn set(doc: SettingsDoc, path: &'static str) -> Target {
    Target::Setting { doc, path }
}

const fn cfg(flag: &'static str, path: &'static str) -> Target {
    Target::ConfigOverride { flag, path }
}

/// A boolean setting both of whose values are written as such.
const fn bool_switch(on: &'static [Write], off: &'static [Write]) -> Option<SessionForm> {
    Some(SessionForm::Switch {
        on: Some(on),
        off: Some(off),
    })
}

/// `none` holds with no setting: the agent adds no attribution.
const NO_ATTRIBUTION_TO_REMOVE: Option<SessionForm> = Some(SessionForm::Choice(&[
    ("agent-default", Some(&[])),
    ("none", Some(&[])),
]));

const SUPPORTED: ConfigSupport = ConfigSupport::Supported;

use AgentSoftware::{
    Amp, AntiGravity, Claude, Codex, Copilot, CursorCli, Gemini, Goose, Grok, MinimaxCode, Muse,
    Opencode, Qwen, Zcode,
};
use Literal::{Bool, Str};
use SettingsDoc::{
    AgySettings, AmpSettings, ClaudeSettings, CopilotConfig, CursorCliConfig, GeminiSystemSettings,
    GrokConfig, OpenCodeConfig, OpenCodeTui, QwenSettings, ZcodeSettings,
};

const CLAUDE_V: VersionScope = VersionScope::From("2.1.322");
const CODEX_V: VersionScope = VersionScope::From("0.167.1");
const GEMINI_V: VersionScope = VersionScope::From("0.68.0");
const COPILOT_V: VersionScope = VersionScope::From("1.0.105");
const CURSOR_V: VersionScope = VersionScope::From("2026.10.22-27dcf5f");
const OPENCODE_V: VersionScope = VersionScope::From("1.19.5");
const AMP_V: VersionScope = VersionScope::From("0.0.1794369644");
const GROK_V: VersionScope = VersionScope::From("1.0.77");
const MUSE_V: VersionScope = VersionScope::From("1.4.15");
const MINIMAX_V: VersionScope = VersionScope::From("0.7.6");
const AGY_V: VersionScope = VersionScope::From("1.5.5");
const ANY: VersionScope = VersionScope::Any;

/// Goose's records hold from the version its documentation was read at
/// (SAC-M10's seeded version); Qwen Code and ZCode, never measured here, are
/// `Any`.
const GOOSE_V: VersionScope = VersionScope::From("1.61.1");

/// The agents the launcher hands a model and an environment to, with the
/// scope of their records and their configuration name (a per-agent key is
/// spelled with it, as `ConfigKey::for_agent` does).
macro_rules! launcher_records {
    ($(($agent:expr, $scope:expr, $cli:literal)),* $(,)?) => {
        [$(
            rec(
                $agent,
                $scope,
                concat!("agents.", $cli, ".model"),
                SUPPORTED,
                Some(SessionForm::LauncherModel),
                LAUNCHER,
            ),
            rec($agent, $scope, ENV, SUPPORTED, Some(SessionForm::ProcessEnv), LAUNCHER),
        )*]
    };
}

// ZCode's model keeps SAC-M10's record (partial: only through the provider
// file of an --llm-api launch); its environment is below.
const LAUNCHER_RECORDS: [ConfigFacetEntry; 24] = launcher_records!(
    (Claude, CLAUDE_V, "claude"),
    (Codex, CODEX_V, "codex"),
    (Gemini, GEMINI_V, "gemini"),
    (Copilot, COPILOT_V, "copilot"),
    (CursorCli, CURSOR_V, "cursor-cli"),
    (Opencode, OPENCODE_V, "opencode"),
    (Grok, GROK_V, "grok"),
    (Muse, MUSE_V, "muse"),
    (MinimaxCode, MINIMAX_V, "minimax-code"),
    (AntiGravity, AGY_V, "antigravity-cli"),
    (Qwen, ANY, "qwen"),
    (Goose, GOOSE_V, "goose"),
);

/// The session-settings records (`super::config_facet` reads them beside the
/// command records).
pub const SESSION_SETTINGS_FACETS: &[ConfigFacetEntry] = &[
    // ---------------------------------------------------------------- Claude Code 2.1.322
    rec(
        Claude,
        CLAUDE_V,
        EFFORT,
        SUPPORTED,
        Some(SessionForm::Effort {
            target: Target::Flag("--effort"),
            levels: SAME_LEVELS,
            per_model: false,
        }),
        measured("2.1.322"),
    ),
    rec(
        Claude,
        CLAUDE_V,
        "agents.claude.effort",
        SUPPORTED,
        Some(SessionForm::Effort {
            target: Target::Flag("--effort"),
            levels: SAME_LEVELS,
            per_model: false,
        }),
        measured("2.1.322"),
    ),
    rec(
        Claude,
        CLAUDE_V,
        TELEMETRY,
        SUPPORTED,
        Some(SessionForm::Switch {
            on: Some(&[]),
            off: Some(&[w(Target::Env("DISABLE_TELEMETRY"), Str("1"))]),
        }),
        measured("2.1.322"),
    ),
    rec(
        Claude,
        CLAUDE_V,
        AUTO_MEMORY,
        SUPPORTED,
        bool_switch(
            &[w(set(ClaudeSettings, "autoMemoryEnabled"), Bool(true))],
            &[w(set(ClaudeSettings, "autoMemoryEnabled"), Bool(false))],
        ),
        measured("2.1.322"),
    ),
    rec(
        Claude,
        CLAUDE_V,
        COMMIT_ATTRIBUTION,
        SUPPORTED,
        Some(SessionForm::Choice(&[
            ("agent-default", Some(&[])),
            (
                "none",
                Some(&[
                    w(set(ClaudeSettings, "attribution.commit"), Str("")),
                    w(set(ClaudeSettings, "attribution.pr"), Str("")),
                ]),
            ),
        ])),
        measured("2.1.322"),
    ),
    rec(
        Claude,
        CLAUDE_V,
        UI_THEME,
        SUPPORTED,
        Some(SessionForm::Choice(&[
            (
                "auto",
                Some(&[w(set(ClaudeSettings, "theme"), Str("auto"))]),
            ),
            (
                "dark",
                Some(&[w(set(ClaudeSettings, "theme"), Str("dark"))]),
            ),
            (
                "light",
                Some(&[w(set(ClaudeSettings, "theme"), Str("light"))]),
            ),
        ])),
        measured("2.1.322"),
    ),
    rec(
        Claude,
        CLAUDE_V,
        UI_NOTIFICATIONS,
        SUPPORTED,
        bool_switch(
            &[w(set(ClaudeSettings, "preferredNotifChannel"), Str("auto"))],
            &[w(
                set(ClaudeSettings, "preferredNotifChannel"),
                Str("notifications_disabled"),
            )],
        ),
        measured_m7("2.1.322"),
    ),
    rec(
        Claude,
        CLAUDE_V,
        UI_STATUS_LINE,
        SUPPORTED,
        Some(SessionForm::StatusLine(set(ClaudeSettings, "statusLine"))),
        measured("2.1.322"),
    ),
    rec(
        Claude,
        CLAUDE_V,
        CONTEXT_IGNORE,
        SUPPORTED,
        Some(SessionForm::Ignore(IgnoreForm::DenyRead {
            target: set(ClaudeSettings, "permissions.deny"),
            style: DenyStyle::ReadRule,
        })),
        measured("2.1.322"),
    ),
    rec(
        Claude,
        CLAUDE_V,
        RESPECT_GITIGNORE,
        ConfigSupport::Partial("`respectGitignore` affects only Claude Code's file picker"),
        bool_switch(
            &[w(set(ClaudeSettings, "respectGitignore"), Bool(true))],
            &[w(set(ClaudeSettings, "respectGitignore"), Bool(false))],
        ),
        measured("2.1.322"),
    ),
    // ---------------------------------------------------------------- Codex 0.167.1
    rec(
        Codex,
        CODEX_V,
        EFFORT,
        SUPPORTED,
        Some(SessionForm::Effort {
            target: cfg("-c", "model_reasoning_effort"),
            levels: SAME_LEVELS,
            per_model: true,
        }),
        measured("0.167.1"),
    ),
    rec(
        Codex,
        CODEX_V,
        "agents.codex.effort",
        SUPPORTED,
        Some(SessionForm::Effort {
            target: cfg("-c", "model_reasoning_effort"),
            levels: SAME_LEVELS,
            per_model: true,
        }),
        measured("0.167.1"),
    ),
    rec(
        Codex,
        CODEX_V,
        TELEMETRY,
        SUPPORTED,
        bool_switch(
            &[w(cfg("-c", "analytics.enabled"), Bool(true))],
            &[w(cfg("-c", "analytics.enabled"), Bool(false))],
        ),
        measured("0.167.1"),
    ),
    rec(
        Codex,
        CODEX_V,
        AUTO_MEMORY,
        SUPPORTED,
        bool_switch(
            &[w(cfg("-c", "features.memories"), Bool(true))],
            &[w(cfg("-c", "features.memories"), Bool(false))],
        ),
        measured("0.167.1"),
    ),
    rec(
        Codex,
        CODEX_V,
        COMMIT_ATTRIBUTION,
        ConfigSupport::Unsupported(
            "account-controlled: Codex adds its co-author trailer under the ChatGPT workspace's \
             `commit_attribution_enabled` claim and has no local switch",
        ),
        None,
        measured("0.167.1"),
    ),
    rec(
        Codex,
        CODEX_V,
        UI_THEME,
        ConfigSupport::Unverified(
            "`tui.theme` names a syntax-highlighting theme (`catppuccin-…`) and accepts any \
             string, so which names stand for dark, light or auto was not established",
        ),
        None,
        measured_m7("0.167.1"),
    ),
    rec(
        Codex,
        CODEX_V,
        UI_NOTIFICATIONS,
        SUPPORTED,
        bool_switch(
            &[w(cfg("-c", "tui.notifications"), Bool(true))],
            &[w(cfg("-c", "tui.notifications"), Bool(false))],
        ),
        measured("0.167.1"),
    ),
    rec(
        Codex,
        CODEX_V,
        UI_STATUS_LINE,
        ConfigSupport::Unsupported("Codex's `tui.status_line` lists built-in items only"),
        None,
        measured("0.167.1"),
    ),
    rec(
        Codex,
        CODEX_V,
        CONTEXT_IGNORE,
        ConfigSupport::Unsupported("Codex has no ignore file and no path-scoped deny rule"),
        None,
        measured("0.167.1"),
    ),
    // ---------------------------------------------------------------- Gemini CLI 0.68.0
    rec(
        Gemini,
        GEMINI_V,
        EFFORT,
        ConfigSupport::Unsupported(
            "Gemini CLI has no effort setting (only a raw `thinkingConfig` model override)",
        ),
        None,
        measured("0.68.0"),
    ),
    rec(
        Gemini,
        GEMINI_V,
        "agents.gemini.effort",
        ConfigSupport::Unsupported(
            "Gemini CLI has no effort setting (only a raw `thinkingConfig` model override)",
        ),
        None,
        measured("0.68.0"),
    ),
    rec(
        Gemini,
        GEMINI_V,
        TELEMETRY,
        SUPPORTED,
        bool_switch(
            &[w(
                set(GeminiSystemSettings, "privacy.usageStatisticsEnabled"),
                Bool(true),
            )],
            &[w(
                set(GeminiSystemSettings, "privacy.usageStatisticsEnabled"),
                Bool(false),
            )],
        ),
        measured("0.68.0"),
    ),
    rec(
        Gemini,
        GEMINI_V,
        AUTO_MEMORY,
        SUPPORTED,
        bool_switch(
            &[w(
                set(GeminiSystemSettings, "experimental.autoMemory"),
                Bool(true),
            )],
            &[w(
                set(GeminiSystemSettings, "experimental.autoMemory"),
                Bool(false),
            )],
        ),
        measured("0.68.0"),
    ),
    rec(
        Gemini,
        GEMINI_V,
        COMMIT_ATTRIBUTION,
        SUPPORTED,
        NO_ATTRIBUTION_TO_REMOVE,
        measured("0.68.0"),
    ),
    rec(
        Gemini,
        GEMINI_V,
        UI_THEME,
        SUPPORTED,
        Some(SessionForm::Choice(&[
            (
                "auto",
                Some(&[
                    w(set(GeminiSystemSettings, "ui.theme"), Str("Default")),
                    w(
                        set(GeminiSystemSettings, "ui.autoThemeSwitching"),
                        Bool(true),
                    ),
                ]),
            ),
            (
                "dark",
                Some(&[
                    w(set(GeminiSystemSettings, "ui.theme"), Str("Default")),
                    w(
                        set(GeminiSystemSettings, "ui.autoThemeSwitching"),
                        Bool(false),
                    ),
                ]),
            ),
            (
                "light",
                Some(&[
                    w(set(GeminiSystemSettings, "ui.theme"), Str("Default Light")),
                    w(
                        set(GeminiSystemSettings, "ui.autoThemeSwitching"),
                        Bool(false),
                    ),
                ]),
            ),
        ])),
        measured_m7("0.68.0"),
    ),
    rec(
        Gemini,
        GEMINI_V,
        UI_NOTIFICATIONS,
        SUPPORTED,
        bool_switch(
            &[w(
                set(GeminiSystemSettings, "general.enableNotifications"),
                Bool(true),
            )],
            &[w(
                set(GeminiSystemSettings, "general.enableNotifications"),
                Bool(false),
            )],
        ),
        measured("0.68.0"),
    ),
    rec(
        Gemini,
        GEMINI_V,
        UI_STATUS_LINE,
        ConfigSupport::Unsupported(
            "Gemini CLI has no status-line command (only `ui.footer.items`)",
        ),
        None,
        measured("0.68.0"),
    ),
    rec(
        Gemini,
        GEMINI_V,
        CONTEXT_IGNORE,
        SUPPORTED,
        Some(SessionForm::Ignore(IgnoreForm::IgnoreFile {
            list: set(
                GeminiSystemSettings,
                "context.fileFiltering.customIgnoreFilePaths",
            ),
        })),
        measured("0.68.0"),
    ),
    rec(
        Gemini,
        GEMINI_V,
        RESPECT_GITIGNORE,
        SUPPORTED,
        bool_switch(
            &[w(
                set(
                    GeminiSystemSettings,
                    "context.fileFiltering.respectGitIgnore",
                ),
                Bool(true),
            )],
            &[w(
                set(
                    GeminiSystemSettings,
                    "context.fileFiltering.respectGitIgnore",
                ),
                Bool(false),
            )],
        ),
        measured("0.68.0"),
    ),
    // ---------------------------------------------------------------- Copilot CLI 1.0.105
    rec(
        Copilot,
        COPILOT_V,
        EFFORT,
        SUPPORTED,
        Some(SessionForm::Effort {
            target: Target::Flag("--reasoning-effort"),
            levels: SAME_LEVELS,
            per_model: true,
        }),
        measured("1.0.105"),
    ),
    rec(
        Copilot,
        COPILOT_V,
        "agents.copilot.effort",
        SUPPORTED,
        Some(SessionForm::Effort {
            target: Target::Flag("--reasoning-effort"),
            levels: SAME_LEVELS,
            per_model: true,
        }),
        measured("1.0.105"),
    ),
    rec(
        Copilot,
        COPILOT_V,
        TELEMETRY,
        ConfigSupport::Partial(
            "client-side only: `--disable-client-telemetry` does not affect server-side telemetry",
        ),
        Some(SessionForm::Switch {
            on: Some(&[]),
            off: Some(&[w(
                Target::BareFlag("--disable-client-telemetry"),
                Bool(true),
            )]),
        }),
        measured("1.0.105"),
    ),
    rec(
        Copilot,
        COPILOT_V,
        AUTO_MEMORY,
        SUPPORTED,
        bool_switch(
            &[w(set(CopilotConfig, "memory"), Bool(true))],
            &[w(set(CopilotConfig, "memory"), Bool(false))],
        ),
        measured("1.0.105"),
    ),
    rec(
        Copilot,
        COPILOT_V,
        COMMIT_ATTRIBUTION,
        SUPPORTED,
        Some(SessionForm::Choice(&[
            ("agent-default", Some(&[])),
            (
                "none",
                Some(&[w(set(CopilotConfig, "includeCoAuthoredBy"), Bool(false))]),
            ),
        ])),
        measured("1.0.105"),
    ),
    rec(
        Copilot,
        COPILOT_V,
        UI_THEME,
        ConfigSupport::Partial("Copilot CLI's `theme` has no dark or light value"),
        Some(SessionForm::Choice(&[
            (
                "auto",
                Some(&[w(set(CopilotConfig, "theme"), Str("default"))]),
            ),
            ("dark", None),
            ("light", None),
        ])),
        measured("1.0.105"),
    ),
    rec(
        Copilot,
        COPILOT_V,
        UI_NOTIFICATIONS,
        SUPPORTED,
        bool_switch(
            &[w(set(CopilotConfig, "notifications"), Bool(true))],
            &[
                w(set(CopilotConfig, "notifications"), Bool(false)),
                w(set(CopilotConfig, "beep"), Bool(false)),
            ],
        ),
        measured("1.0.105"),
    ),
    rec(
        Copilot,
        COPILOT_V,
        UI_STATUS_LINE,
        SUPPORTED,
        Some(SessionForm::StatusLine(set(CopilotConfig, "statusLine"))),
        measured("1.0.105"),
    ),
    rec(
        Copilot,
        COPILOT_V,
        CONTEXT_IGNORE,
        ConfigSupport::Unverified(
            "the survey names deny rules, but no path-scoped read rule of Copilot CLI 1.0.105 was \
             observed accepted",
        ),
        None,
        measured_m7("1.0.105"),
    ),
    rec(
        Copilot,
        COPILOT_V,
        RESPECT_GITIGNORE,
        ConfigSupport::Partial("`respectGitignore` affects only Copilot CLI's `@` file picker"),
        bool_switch(
            &[w(set(CopilotConfig, "respectGitignore"), Bool(true))],
            &[w(set(CopilotConfig, "respectGitignore"), Bool(false))],
        ),
        measured("1.0.105"),
    ),
    // ---------------------------------------------------------------- Cursor CLI 2026.10.22
    rec(
        CursorCli,
        CURSOR_V,
        EFFORT,
        ConfigSupport::Unverified(
            "Cursor's `effort=` model parameter takes values the server supplies per model; \
             listing them needs a logged-in `--list-models`",
        ),
        None,
        measured("2026.10.22-27dcf5f"),
    ),
    rec(
        CursorCli,
        CURSOR_V,
        "agents.cursor-cli.effort",
        ConfigSupport::Unverified(
            "Cursor's `effort=` model parameter takes values the server supplies per model; \
             listing them needs a logged-in `--list-models`",
        ),
        None,
        measured("2026.10.22-27dcf5f"),
    ),
    rec(
        CursorCli,
        CURSOR_V,
        TELEMETRY,
        ConfigSupport::Unsupported("Cursor's privacy mode is an account setting"),
        None,
        measured("2026.10.22-27dcf5f"),
    ),
    rec(
        CursorCli,
        CURSOR_V,
        AUTO_MEMORY,
        ConfigSupport::Unsupported("Cursor CLI has no memory switch"),
        None,
        measured("2026.10.22-27dcf5f"),
    ),
    rec(
        CursorCli,
        CURSOR_V,
        COMMIT_ATTRIBUTION,
        SUPPORTED,
        Some(SessionForm::Choice(&[
            ("agent-default", Some(&[])),
            (
                "none",
                Some(&[
                    w(
                        set(CursorCliConfig, "attribution.attributeCommitsToAgent"),
                        Bool(false),
                    ),
                    w(
                        set(CursorCliConfig, "attribution.attributePRsToAgent"),
                        Bool(false),
                    ),
                ]),
            ),
        ])),
        measured("2026.10.22-27dcf5f"),
    ),
    rec(
        CursorCli,
        CURSOR_V,
        UI_THEME,
        ConfigSupport::Unsupported(
            "Cursor CLI has no theme setting (`display.mode` is zen or standard)",
        ),
        None,
        measured("2026.10.22-27dcf5f"),
    ),
    rec(
        CursorCli,
        CURSOR_V,
        UI_NOTIFICATIONS,
        SUPPORTED,
        bool_switch(
            &[w(set(CursorCliConfig, "notifications"), Bool(true))],
            &[w(set(CursorCliConfig, "notifications"), Bool(false))],
        ),
        measured("2026.10.22-27dcf5f"),
    ),
    rec(
        CursorCli,
        CURSOR_V,
        UI_STATUS_LINE,
        SUPPORTED,
        Some(SessionForm::StatusLine(set(CursorCliConfig, "statusLine"))),
        measured("2026.10.22-27dcf5f"),
    ),
    rec(
        CursorCli,
        CURSOR_V,
        CONTEXT_IGNORE,
        SUPPORTED,
        Some(SessionForm::Ignore(IgnoreForm::ProjectIgnoreFile(
            ".cursorignore",
        ))),
        measured("2026.10.22-27dcf5f"),
    ),
    rec(
        CursorCli,
        CURSOR_V,
        RESPECT_GITIGNORE,
        ConfigSupport::Partial("Cursor CLI always reads `.gitignore`; `false` has no form"),
        Some(SessionForm::Switch {
            on: Some(&[]),
            off: None,
        }),
        measured("2026.10.22-27dcf5f"),
    ),
    // ---------------------------------------------------------------- OpenCode 1.19.5
    rec(
        Opencode,
        OPENCODE_V,
        EFFORT,
        SUPPORTED,
        Some(SessionForm::Effort {
            target: set(OpenCodeConfig, "agent.build.variant"),
            levels: SAME_LEVELS,
            per_model: true,
        }),
        measured("1.19.5"),
    ),
    rec(
        Opencode,
        OPENCODE_V,
        "agents.opencode.effort",
        SUPPORTED,
        Some(SessionForm::Effort {
            target: set(OpenCodeConfig, "agent.build.variant"),
            levels: SAME_LEVELS,
            per_model: true,
        }),
        measured("1.19.5"),
    ),
    rec(
        Opencode,
        OPENCODE_V,
        TELEMETRY,
        ConfigSupport::Unsupported("OpenCode has no telemetry switch"),
        None,
        measured("1.19.5"),
    ),
    rec(
        Opencode,
        OPENCODE_V,
        AUTO_MEMORY,
        ConfigSupport::Unsupported("OpenCode has no memory switch"),
        None,
        measured("1.19.5"),
    ),
    rec(
        Opencode,
        OPENCODE_V,
        COMMIT_ATTRIBUTION,
        SUPPORTED,
        NO_ATTRIBUTION_TO_REMOVE,
        measured("1.19.5"),
    ),
    rec(
        Opencode,
        OPENCODE_V,
        UI_THEME,
        ConfigSupport::Partial(
            "only `auto` has a form (the `system` theme); OpenCode's themes are named, with no \
             generic dark or light one",
        ),
        Some(SessionForm::Choice(&[
            ("auto", Some(&[w(set(OpenCodeTui, "theme"), Str("system"))])),
            ("dark", None),
            ("light", None),
        ])),
        measured_m7("1.19.5"),
    ),
    rec(
        Opencode,
        OPENCODE_V,
        UI_NOTIFICATIONS,
        SUPPORTED,
        bool_switch(
            &[w(set(OpenCodeTui, "attention.notifications"), Bool(true))],
            &[w(set(OpenCodeTui, "attention.notifications"), Bool(false))],
        ),
        measured("1.19.5"),
    ),
    rec(
        Opencode,
        OPENCODE_V,
        UI_STATUS_LINE,
        ConfigSupport::Unsupported("OpenCode has no status-line command"),
        None,
        measured("1.19.5"),
    ),
    rec(
        Opencode,
        OPENCODE_V,
        CONTEXT_IGNORE,
        SUPPORTED,
        Some(SessionForm::Ignore(IgnoreForm::DenyRead {
            target: set(OpenCodeConfig, "permission.read"),
            style: DenyStyle::GlobDeny,
        })),
        measured_m7("1.19.5"),
    ),
    // ---------------------------------------------------------------- Amp 0.0.1794369644
    rec(
        Amp,
        AMP_V,
        EFFORT,
        ConfigSupport::Partial(
            "an Amp mode also chooses the model, the system prompt and the tools",
        ),
        Some(SessionForm::Effort {
            target: Target::Flag("--mode"),
            levels: &[
                ("low", "low"),
                ("medium", "medium"),
                ("high", "high"),
                ("xhigh", "ultra"),
                ("max", "ultra"),
            ],
            per_model: false,
        }),
        measured("0.0.1794369644"),
    ),
    rec(
        Amp,
        AMP_V,
        "agents.amp.effort",
        ConfigSupport::Partial(
            "an Amp mode also chooses the model, the system prompt and the tools",
        ),
        Some(SessionForm::Effort {
            target: Target::Flag("--mode"),
            levels: &[
                ("low", "low"),
                ("medium", "medium"),
                ("high", "high"),
                ("xhigh", "ultra"),
                ("max", "ultra"),
            ],
            per_model: false,
        }),
        measured("0.0.1794369644"),
    ),
    rec(
        Amp,
        AMP_V,
        "agents.amp.model",
        ConfigSupport::Unsupported(
            "Amp chooses its model through its mode; its launcher has no model option",
        ),
        None,
        LAUNCHER,
    ),
    rec(
        Amp,
        AMP_V,
        ENV,
        SUPPORTED,
        Some(SessionForm::ProcessEnv),
        LAUNCHER,
    ),
    rec(
        Amp,
        AMP_V,
        TELEMETRY,
        ConfigSupport::Unsupported("Amp has no telemetry switch"),
        None,
        measured("0.0.1794369644"),
    ),
    rec(
        Amp,
        AMP_V,
        AUTO_MEMORY,
        ConfigSupport::Unsupported("Amp has no memory switch"),
        None,
        measured("0.0.1794369644"),
    ),
    rec(
        Amp,
        AMP_V,
        COMMIT_ATTRIBUTION,
        SUPPORTED,
        Some(SessionForm::Choice(&[
            ("agent-default", Some(&[])),
            (
                "none",
                Some(&[
                    w(Target::Env("AMP_DISABLE_AMP_COAUTHOR_TRAILER"), Str("1")),
                    w(Target::Env("AMP_DISABLE_AMP_THREAD_TRAILER"), Str("1")),
                ]),
            ),
        ])),
        measured("0.0.1794369644"),
    ),
    rec(
        Amp,
        AMP_V,
        UI_THEME,
        ConfigSupport::Unsupported("no theme setting was found in Amp"),
        None,
        measured("0.0.1794369644"),
    ),
    rec(
        Amp,
        AMP_V,
        UI_NOTIFICATIONS,
        SUPPORTED,
        bool_switch(
            &[w(Target::BareFlag("--notifications"), Bool(true))],
            &[w(Target::BareFlag("--no-notifications"), Bool(true))],
        ),
        measured_m7("0.0.1794369644"),
    ),
    rec(
        Amp,
        AMP_V,
        UI_STATUS_LINE,
        ConfigSupport::Unverified(
            "no status-line command was found in Amp's bundle, which is no evidence that it has \
             none",
        ),
        None,
        measured("0.0.1794369644"),
    ),
    rec(
        Amp,
        AMP_V,
        CONTEXT_IGNORE,
        SUPPORTED,
        Some(SessionForm::Ignore(IgnoreForm::DenyRead {
            target: set(AmpSettings, "amp.permissions"),
            style: DenyStyle::AmpReject,
        })),
        measured("0.0.1794369644"),
    ),
    // ---------------------------------------------------------------- Grok Build 1.0.77
    rec(
        Grok,
        GROK_V,
        EFFORT,
        SUPPORTED,
        Some(SessionForm::Effort {
            target: Target::Flag("--reasoning-effort"),
            levels: SAME_LEVELS,
            per_model: true,
        }),
        measured("1.0.77"),
    ),
    rec(
        Grok,
        GROK_V,
        "agents.grok.effort",
        SUPPORTED,
        Some(SessionForm::Effort {
            target: Target::Flag("--reasoning-effort"),
            levels: SAME_LEVELS,
            per_model: true,
        }),
        measured("1.0.77"),
    ),
    rec(
        Grok,
        GROK_V,
        TELEMETRY,
        SUPPORTED,
        Some(SessionForm::Switch {
            on: Some(&[]),
            off: Some(&[w(Target::Env("GROK_TELEMETRY_ENABLED"), Str("false"))]),
        }),
        measured_m7("1.0.77"),
    ),
    rec(
        Grok,
        GROK_V,
        AUTO_MEMORY,
        SUPPORTED,
        bool_switch(
            &[w(Target::Env("GROK_MEMORY"), Str("1"))],
            &[w(Target::Env("GROK_MEMORY"), Str("0"))],
        ),
        measured_m7("1.0.77"),
    ),
    rec(
        Grok,
        GROK_V,
        COMMIT_ATTRIBUTION,
        SUPPORTED,
        NO_ATTRIBUTION_TO_REMOVE,
        measured("1.0.77"),
    ),
    rec(
        Grok,
        GROK_V,
        UI_THEME,
        SUPPORTED,
        Some(SessionForm::Choice(&[
            ("auto", Some(&[w(Target::Env("GROK_THEME"), Str("auto"))])),
            ("dark", Some(&[w(Target::Env("GROK_THEME"), Str("dark"))])),
            ("light", Some(&[w(Target::Env("GROK_THEME"), Str("light"))])),
        ])),
        measured_m7("1.0.77"),
    ),
    rec(
        Grok,
        GROK_V,
        UI_NOTIFICATIONS,
        ConfigSupport::Unverified(
            "`[ui.notifications] method` is documented, but `grok inspect` calls it unrecognized",
        ),
        None,
        measured("1.0.77"),
    ),
    rec(
        Grok,
        GROK_V,
        UI_STATUS_LINE,
        SUPPORTED,
        Some(SessionForm::StatusLine(set(GrokConfig, "ui.status_line"))),
        measured("1.0.77"),
    ),
    rec(
        Grok,
        GROK_V,
        CONTEXT_IGNORE,
        SUPPORTED,
        Some(SessionForm::Ignore(IgnoreForm::DenyRead {
            target: Target::Flag("--deny"),
            style: DenyStyle::ReadRule,
        })),
        measured("1.0.77"),
    ),
    rec(
        Grok,
        GROK_V,
        RESPECT_GITIGNORE,
        SUPPORTED,
        bool_switch(
            &[w(set(GrokConfig, "tools.respect_gitignore"), Bool(true))],
            &[w(set(GrokConfig, "tools.respect_gitignore"), Bool(false))],
        ),
        measured("1.0.77"),
    ),
    // ---------------------------------------------------------------- Muse 1.4.15
    rec(
        Muse,
        MUSE_V,
        EFFORT,
        SUPPORTED,
        Some(SessionForm::Effort {
            target: cfg("-c", "reasoning_effort"),
            levels: SAME_LEVELS,
            per_model: false,
        }),
        measured("1.4.15"),
    ),
    rec(
        Muse,
        MUSE_V,
        "agents.muse.effort",
        SUPPORTED,
        Some(SessionForm::Effort {
            target: cfg("-c", "reasoning_effort"),
            levels: SAME_LEVELS,
            per_model: false,
        }),
        measured("1.4.15"),
    ),
    rec(
        Muse,
        MUSE_V,
        TELEMETRY,
        SUPPORTED,
        bool_switch(
            &[w(cfg("-c", "telemetry.enabled"), Bool(true))],
            &[w(cfg("-c", "telemetry.enabled"), Bool(false))],
        ),
        measured("1.4.15"),
    ),
    rec(
        Muse,
        MUSE_V,
        AUTO_MEMORY,
        ConfigSupport::Unsupported("Muse has memory tools but no switch"),
        None,
        measured("1.4.15"),
    ),
    rec(
        Muse,
        MUSE_V,
        COMMIT_ATTRIBUTION,
        SUPPORTED,
        NO_ATTRIBUTION_TO_REMOVE,
        measured("1.4.15"),
    ),
    rec(
        Muse,
        MUSE_V,
        UI_THEME,
        SUPPORTED,
        Some(SessionForm::Choice(&[
            (
                "auto",
                Some(&[w(cfg("-c", "tui.terminal_background"), Str("auto"))]),
            ),
            (
                "dark",
                Some(&[w(cfg("-c", "tui.terminal_background"), Str("dark"))]),
            ),
            (
                "light",
                Some(&[w(cfg("-c", "tui.terminal_background"), Str("light"))]),
            ),
        ])),
        measured_m7("1.4.15"),
    ),
    rec(
        Muse,
        MUSE_V,
        UI_NOTIFICATIONS,
        ConfigSupport::Partial("Muse has no off switch: `false` has no form"),
        Some(SessionForm::Switch {
            on: Some(&[]),
            off: None,
        }),
        measured("1.4.15"),
    ),
    rec(
        Muse,
        MUSE_V,
        UI_STATUS_LINE,
        ConfigSupport::Unsupported("Muse refuses `status_line.command`"),
        None,
        measured("1.4.15"),
    ),
    rec(
        Muse,
        MUSE_V,
        CONTEXT_IGNORE,
        ConfigSupport::Unsupported("Muse has no ignore file and no path-scoped deny rule"),
        None,
        measured("1.4.15"),
    ),
    // ---------------------------------------------------------------- MiniMax Code 0.7.6
    rec(
        MinimaxCode,
        MINIMAX_V,
        EFFORT,
        ConfigSupport::Unverified("`defaultModelThinking.effort` is checked only after login"),
        None,
        measured("0.7.6"),
    ),
    rec(
        MinimaxCode,
        MINIMAX_V,
        "agents.minimax-code.effort",
        ConfigSupport::Unverified("`defaultModelThinking.effort` is checked only after login"),
        None,
        measured("0.7.6"),
    ),
    rec(
        MinimaxCode,
        MINIMAX_V,
        TELEMETRY,
        ConfigSupport::Unverified(
            "only `dataContribution.enabled` and `MCODE_DISABLE_EVAL_CAPTURE` exist",
        ),
        None,
        measured("0.7.6"),
    ),
    rec(
        MinimaxCode,
        MINIMAX_V,
        AUTO_MEMORY,
        ConfigSupport::Unverified(
            "`memory.enabled` and `beta.autoMemory` are checked only after login",
        ),
        None,
        measured("0.7.6"),
    ),
    rec(
        MinimaxCode,
        MINIMAX_V,
        COMMIT_ATTRIBUTION,
        SUPPORTED,
        NO_ATTRIBUTION_TO_REMOVE,
        measured("0.7.6"),
    ),
    rec(
        MinimaxCode,
        MINIMAX_V,
        UI_THEME,
        ConfigSupport::Unverified(
            "the bundle has only theme ids `<name>/light` and `<name>/dark`; which name, and \
             whether the value is accepted, is checked only after login",
        ),
        None,
        measured_m7("0.7.6"),
    ),
    rec(
        MinimaxCode,
        MINIMAX_V,
        UI_NOTIFICATIONS,
        ConfigSupport::Unverified("`tui.notifications` is checked only after login"),
        None,
        measured("0.7.6"),
    ),
    rec(
        MinimaxCode,
        MINIMAX_V,
        UI_STATUS_LINE,
        ConfigSupport::Unverified("`tui.customStatusLine.command` is checked only after login"),
        None,
        measured("0.7.6"),
    ),
    rec(
        MinimaxCode,
        MINIMAX_V,
        CONTEXT_IGNORE,
        ConfigSupport::Unsupported("MiniMax Code has no ignore file and no path-scoped deny rule"),
        None,
        measured("0.7.6"),
    ),
    // ---------------------------------------------------------------- Antigravity CLI 1.5.5
    rec(
        AntiGravity,
        AGY_V,
        EFFORT,
        SUPPORTED,
        Some(SessionForm::Effort {
            target: Target::Flag("--effort"),
            levels: SAME_LEVELS,
            per_model: false,
        }),
        measured("1.5.5"),
    ),
    rec(
        AntiGravity,
        AGY_V,
        "agents.antigravity-cli.effort",
        SUPPORTED,
        Some(SessionForm::Effort {
            target: Target::Flag("--effort"),
            levels: SAME_LEVELS,
            per_model: false,
        }),
        measured("1.5.5"),
    ),
    rec(
        AntiGravity,
        AGY_V,
        TELEMETRY,
        ConfigSupport::Unverified(
            "`/config` has the switch, but `--settings` rejects every key name tried",
        ),
        None,
        measured("1.5.5"),
    ),
    rec(
        AntiGravity,
        AGY_V,
        AUTO_MEMORY,
        ConfigSupport::Unsupported("Antigravity CLI has no memory switch"),
        None,
        measured("1.5.5"),
    ),
    rec(
        AntiGravity,
        AGY_V,
        COMMIT_ATTRIBUTION,
        SUPPORTED,
        NO_ATTRIBUTION_TO_REMOVE,
        measured("1.5.5"),
    ),
    rec(
        AntiGravity,
        AGY_V,
        UI_THEME,
        ConfigSupport::Unsupported("Antigravity CLI refuses `theme` and `colorTheme`"),
        None,
        measured("1.5.5"),
    ),
    rec(
        AntiGravity,
        AGY_V,
        UI_NOTIFICATIONS,
        SUPPORTED,
        bool_switch(
            &[w(set(AgySettings, "notifications"), Bool(true))],
            &[w(set(AgySettings, "notifications"), Bool(false))],
        ),
        measured("1.5.5"),
    ),
    rec(
        AntiGravity,
        AGY_V,
        UI_STATUS_LINE,
        ConfigSupport::Unverified("the `statusLine` object's shape is checked only after login"),
        None,
        measured("1.5.5"),
    ),
    rec(
        AntiGravity,
        AGY_V,
        CONTEXT_IGNORE,
        ConfigSupport::Unverified("`permissions.deny` rule text is checked only after login"),
        None,
        measured("1.5.5"),
    ),
    // ---------------------------------------------------------------- Qwen Code (documented)
    rec(
        Qwen,
        ANY,
        EFFORT,
        ConfigSupport::Unsupported("Qwen Code has no effort setting"),
        None,
        DOCUMENTED,
    ),
    rec(
        Qwen,
        ANY,
        "agents.qwen.effort",
        ConfigSupport::Unsupported("Qwen Code has no effort setting"),
        None,
        DOCUMENTED,
    ),
    rec(
        Qwen,
        ANY,
        TELEMETRY,
        SUPPORTED,
        bool_switch(
            &[w(set(QwenSettings, "telemetry.enabled"), Bool(true))],
            &[w(set(QwenSettings, "telemetry.enabled"), Bool(false))],
        ),
        DOCUMENTED,
    ),
    rec(
        Qwen,
        ANY,
        AUTO_MEMORY,
        SUPPORTED,
        bool_switch(
            &[w(
                set(QwenSettings, "memory.enableManagedAutoMemory"),
                Bool(true),
            )],
            &[w(
                set(QwenSettings, "memory.enableManagedAutoMemory"),
                Bool(false),
            )],
        ),
        DOCUMENTED,
    ),
    rec(
        Qwen,
        ANY,
        UI_STATUS_LINE,
        SUPPORTED,
        Some(SessionForm::StatusLine(set(QwenSettings, "ui.statusLine"))),
        DOCUMENTED,
    ),
    rec(
        Qwen,
        ANY,
        CONTEXT_IGNORE,
        SUPPORTED,
        Some(SessionForm::Ignore(IgnoreForm::IgnoreFile {
            list: set(QwenSettings, "customIgnoreFiles"),
        })),
        DOCUMENTED,
    ),
    // ---------------------------------------------------------------- Goose (documented)
    rec(
        Goose,
        GOOSE_V,
        EFFORT,
        ConfigSupport::Unsupported("Goose has no effort setting"),
        None,
        DOCUMENTED,
    ),
    rec(
        Goose,
        GOOSE_V,
        "agents.goose.effort",
        ConfigSupport::Unsupported("Goose has no effort setting"),
        None,
        DOCUMENTED,
    ),
    rec(
        Goose,
        GOOSE_V,
        CONTEXT_IGNORE,
        ConfigSupport::Unsupported("Goose has no ignore file and no path-scoped deny rule"),
        None,
        DOCUMENTED,
    ),
    // ---------------------------------------------------------------- ZCode (documented; never run)
    rec(
        Zcode,
        ANY,
        AUTO_MEMORY,
        SUPPORTED,
        bool_switch(
            &[w(set(ZcodeSettings, "features.memory"), Bool(true))],
            &[w(set(ZcodeSettings, "features.memory"), Bool(false))],
        ),
        DOCUMENTED,
    ),
    rec(
        Zcode,
        ANY,
        CONTEXT_IGNORE,
        ConfigSupport::Unsupported("ZCode has no ignore file and no path-scoped deny rule"),
        None,
        DOCUMENTED,
    ),
    rec(
        Zcode,
        ANY,
        ENV,
        SUPPORTED,
        Some(SessionForm::ProcessEnv),
        LAUNCHER,
    ),
];

/// The model and environment records, which every launched agent shares.
pub const LAUNCHER_FACETS: &[ConfigFacetEntry] = &LAUNCHER_RECORDS;

/// The session-setting flags an agent's **ACP stdio** command takes, where
/// they differ from its other launches. Grok Build's ACP launch is
/// `grok agent stdio`; measured on 1.0.77 (2026-12-05, `grok agent --help`):
/// it has `--reasoning-effort` and no `--deny`. An agent with no entry has no
/// measured ACP flag, so an ACP launch of it takes none from session settings.
pub const ACP_LAUNCH_FLAGS: &[(AgentSoftware, &[&str])] = &[(Grok, &["--reasoning-effort"])];

/// The session-setting flags an ACP stdio launch of `agent` takes
/// ([`ACP_LAUNCH_FLAGS`]); `None` when none is recorded.
pub fn acp_launch_flags(agent: AgentSoftware) -> Option<&'static [&'static str]> {
    ACP_LAUNCH_FLAGS
        .iter()
        .find(|(entry, _)| *entry == agent)
        .map(|(_, flags)| *flags)
}

/// The effort levels one model advertises, in the agent's own names.
#[derive(Debug, Clone)]
pub struct ModelEffortLevels {
    /// The agent.
    pub agent: AgentSoftware,
    /// The agent versions whose catalog this is.
    pub versions: VersionScope,
    /// The model, as the agent names it.
    pub model: &'static str,
    /// Its levels.
    pub levels: &'static [&'static str],
    /// What the record rests on.
    pub basis: Basis,
}

const CODEX_TO_MAX: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const CODEX_TO_ULTRA: &[&str] = &["low", "medium", "high", "xhigh", "max", "ultra"];

const fn codex_model(model: &'static str, levels: &'static [&'static str]) -> ModelEffortLevels {
    ModelEffortLevels {
        agent: Codex,
        versions: CODEX_V,
        model,
        levels,
        basis: measured_m7("0.167.1"),
    }
}

/// The per-model levels known for the agents whose effort is per model
/// (Codex 0.167.1's built-in model catalog, `supported_reasoning_levels`).
pub const MODEL_EFFORT_LEVELS: &[ModelEffortLevels] = &[
    codex_model("gpt-5.5", &["low", "medium", "high", "xhigh"]),
    codex_model("gpt-5.6-luna", CODEX_TO_MAX),
    codex_model("gpt-5.6-sol", CODEX_TO_ULTRA),
    codex_model("gpt-5.6-terra", CODEX_TO_ULTRA),
    codex_model("gpt-6-astra", CODEX_TO_ULTRA),
    codex_model("gpt-6-luna", CODEX_TO_MAX),
    codex_model("gpt-6-sol", CODEX_TO_ULTRA),
    codex_model("gpt-6.1-sol", CODEX_TO_ULTRA),
    codex_model("gpt-6.1-terra", CODEX_TO_ULTRA),
    codex_model("codex-auto-review", CODEX_TO_MAX),
];

/// The levels `model` advertises in `agent` at `version` (a version string as
/// the agent prints it), when the model's catalog is recorded.
pub fn model_effort_levels(
    agent: AgentSoftware,
    version: Option<&str>,
    model: &str,
) -> Option<&'static [&'static str]> {
    let normalized = version.and_then(super::normalize_agent_version);
    let entries = MODEL_EFFORT_LEVELS
        .iter()
        .filter(move |entry| entry.agent == agent && entry.model == model);
    resolve_version_scoped(entries, normalized, |entry| &entry.versions).map(|entry| entry.levels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_question::config_facet::{CONFIG_FACETS, normalize_agent_version};

    /// Each key and agent has at most one record per version scope, and every
    /// delivering record names its native form.
    #[test]
    fn records_are_unique_and_delivering_records_have_a_form() {
        let all: Vec<&ConfigFacetEntry> =
            SESSION_SETTINGS_FACETS.iter().chain(LAUNCHER_FACETS.iter()).collect();
        for (index, entry) in all.iter().enumerate() {
            for other in &all[index + 1..] {
                assert!(
                    !(entry.agent == other.agent
                        && entry.key == other.key
                        && format!("{:?}", entry.versions) == format!("{:?}", other.versions)),
                    "duplicate record {entry:?}"
                );
            }
            if entry.support.delivers() {
                assert!(
                    matches!(entry.native_form, Some(NativeForm::Session(_))),
                    "{entry:?}"
                );
            }
            if let (VersionScope::From(anchor), Basis::Measured { version, .. }) =
                (&entry.versions, entry.basis)
            {
                assert_eq!(normalize_agent_version(version), Some(*anchor), "{entry:?}");
            }
        }
    }

    /// The effort mapping of `Session-Settings.md`: `max` is native for Codex
    /// and Muse, Claude Code takes `--effort`, Amp's top levels are `ultra`.
    #[test]
    fn effort_records_follow_the_spec_mapping() {
        let effort =
            |agent, version| match CONFIG_FACETS.lookup(agent, Some(version), EFFORT).native_form {
                Some(NativeForm::Session(SessionForm::Effort { target, levels, .. })) => {
                    (target, levels)
                }
                other => panic!("{agent:?}: {other:?}"),
            };
        let (target, levels) = effort(Claude, "2.1.322 (Claude Code)");
        assert_eq!(target, Target::Flag("--effort"));
        assert!(levels.contains(&("max", "max")));
        for (agent, version) in [(Codex, "codex-cli 0.167.1"), (Muse, "1.4.15")] {
            let (_, levels) = effort(agent, version);
            assert!(levels.contains(&("max", "max")), "{agent:?}");
        }
        let (_, amp) = effort(Amp, "0.0.1794369644");
        assert!(amp.contains(&("max", "ultra")) && amp.contains(&("xhigh", "ultra")));
        assert!(!CONFIG_FACETS.lookup(Gemini, Some("0.68.0"), EFFORT).support.delivers());
    }

    #[test]
    fn acp_launch_flags_are_recorded_for_grok_only() {
        assert_eq!(acp_launch_flags(Grok), Some(&["--reasoning-effort"][..]));
        assert_eq!(acp_launch_flags(Claude), None);
    }

    #[test]
    fn model_levels_resolve_per_version() {
        assert_eq!(
            model_effort_levels(Codex, Some("codex-cli 0.167.1"), "gpt-5.5"),
            Some(&["low", "medium", "high", "xhigh"][..])
        );
        assert_eq!(
            model_effort_levels(Codex, Some("0.167.1"), "unknown-model"),
            None
        );
        assert_eq!(model_effort_levels(Codex, Some("0.100.0"), "gpt-5.5"), None);
    }
}
