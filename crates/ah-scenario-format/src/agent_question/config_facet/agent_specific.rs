// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration facet's records of the agent-specific keys and of the
//! native pass-through (`specs/Shared-Agent-Configuration/Agent-Specific.md`;
//! SAC-M12).
//!
//! - **Agent-specific keys** (`agents.claude.language`,
//!   `agents.codex.model-verbosity`, …): one record each, for the agent that
//!   has the key (the key is spelled with that agent, not `<agent>`), with the
//!   form a value is delivered as ([`SpecificForm`]). A key measured in effect
//!   on the installed agent is `supported`; every other key names the form
//!   the documentation gives and stays `unverified`, which delivers nothing
//!   (`README.md` § Capability facets: "`unverified`, the default for a pair
//!   nobody has tested, delivers nothing").
//! - **`agents.<agent>.native`**: one record per launcher agent. `supported`
//!   when the agent version has a session-private settings target
//!   ([`NativeTarget`]); the Cursor CLI's record lists the native paths its
//!   `cli-config.json` accepts (`known_paths`), to which its pass-through is
//!   limited.
//! - **`agents.<agent>.native-files.<id>`**: one record per file id the
//!   agent's table lists.
//!
//! The measurements are in the SAC-M12 section of
//! `milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`
//! (Implementation Details, Measurements).

use ah_domain_types::AgentSoftware;

use super::super::capabilities::VersionScope;
use super::session_settings::SettingsDoc;
use super::{Basis, ConfigFacetEntry, ConfigSupport, NO_PATHS, NativeForm};

/// How a value of an agent-specific key is delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpecificForm {
    /// The value, as JSON, at a key of a settings document; a table's field
    /// names converted to camelCase when `camel_case` (`exclude-default` →
    /// `excludeDefault`).
    Setting {
        /// The document.
        doc: SettingsDoc,
        /// The dotted key.
        path: &'static str,
        /// Whether a table's field names become camelCase.
        camel_case: bool,
    },
    /// Each field of a table at its own key of a settings document
    /// (`(field, dotted key)`); a field not listed has no form.
    Fields {
        /// The document.
        doc: SettingsDoc,
        /// Each field's key.
        fields: &'static [(&'static str, &'static str)],
    },
    /// One `<flag> <path>=<value>` configuration override (Codex `-c`), the
    /// value as a TOML value.
    ConfigOverride {
        /// The flag.
        flag: &'static str,
        /// The dotted key.
        path: &'static str,
    },
    /// A launch flag followed by the value (a list joined with `,`).
    Flag(&'static str),
    /// A launch flag before each entry of a list.
    FlagPerItem(&'static str),
    /// A variable of the agent process; a list joined with `separator`.
    Env {
        /// The variable.
        name: &'static str,
        /// The list separator.
        separator: &'static str,
    },
    /// A keyed map: each entry at `<path>.<name>` of a settings document,
    /// converted by `convert`.
    Keyed {
        /// The document.
        doc: SettingsDoc,
        /// The dotted key of the map.
        path: &'static str,
        /// How an entry becomes the native one.
        convert: KeyedConvert,
    },
    /// A boolean whose `false` writes `false` at a key and whose `true`
    /// writes nothing (OpenCode `formatter: false`).
    FalseOnly {
        /// The document.
        doc: SettingsDoc,
        /// The dotted key.
        path: &'static str,
    },
    /// A file in the workspace, delivery rule 3 (Cursor's
    /// `.cursor/worktrees.json`).
    ProjectFile(&'static str),
}

/// How an entry of a keyed map becomes the native entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyedConvert {
    /// As written.
    AsWritten,
    /// An OpenCode formatter: `command`, `extensions` and `environment`
    /// as written, `enabled = false` as `disabled = true`.
    OpenCodeFormatter,
}

/// Where an agent's native pass-through goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NativeTarget {
    /// Merged into a session-private settings document (the one the
    /// session-settings emitter delivers, so a leaf and a shared key's value
    /// land in one document and the leaf wins).
    Settings(SettingsDoc),
    /// One configuration override per leaf (`-c <path>=<value>`), the value
    /// in `format`.
    Overrides {
        /// The flag.
        flag: &'static str,
        /// The value syntax.
        format: OverrideFormat,
    },
    /// A file of its own beside the agent's settings, in a home the launcher
    /// owns for the session (Grok's `$GROK_HOME/sandbox.toml`), as TOML.
    HomeTomlFile(&'static str),
}

/// The value syntax of a configuration override.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OverrideFormat {
    /// A TOML value (Codex parses `-c` values as TOML).
    Toml,
    /// A JSON value (Muse parses `-c KEY=JSON`).
    Json,
}

/// The facet key of an agent's native pass-through.
pub const NATIVE: &str = "agents.<agent>.native";

impl SpecificForm {
    /// Where the form delivers a value, as the agent spells it.
    pub const fn at(self) -> &'static str {
        match self {
            SpecificForm::Setting { path, .. }
            | SpecificForm::ConfigOverride { path, .. }
            | SpecificForm::Keyed { path, .. }
            | SpecificForm::FalseOnly { path, .. } => path,
            SpecificForm::Fields { fields, .. } => match fields.first() {
                Some((_, path)) => path,
                None => "",
            },
            SpecificForm::Flag(flag) | SpecificForm::FlagPerItem(flag) => flag,
            SpecificForm::Env { name, .. } => name,
            SpecificForm::ProjectFile(path) => path,
        }
    }
}

impl NativeTarget {
    /// Where the pass-through goes, as the agent spells it.
    pub const fn at(self) -> &'static str {
        match self {
            NativeTarget::Settings(_) => "the session's settings document",
            NativeTarget::Overrides { flag, .. } => flag,
            NativeTarget::HomeTomlFile(file) => file,
        }
    }
}

/// Where the SAC-M12 measurements are recorded.
const SAC_M12_MEASUREMENTS: &str = "milestones/2026-12-04-Shared-Agent-Configuration.milestones.org, SAC-M12 \
     Implementation Details: Measurements (xps-nixos, 2026-12-08)";

const fn measured(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: SAC_M12_MEASUREMENTS,
    }
}

/// The per-agent tables of `Agent-Specific.md`, for a key with no
/// measurement.
const DOCUMENTED: Basis = Basis::Documented {
    source: "specs/Shared-Agent-Configuration/Agent-Specific.md § Per-agent keys (the survey's \
             documentation and source, unmeasured)",
    date: "2026-12-04",
};

const NOT_MEASURED: &str = "the documented form was not measured on an installed version";
const NOT_INSTALLED: &str =
    "the documented form; the agent is not installed on the measuring host, so it was not measured";
const NEEDS_LOGIN: &str =
    "the documented form; the agent checks it only after a login, which the measuring host lacks";
const NEVER_RUN: &str = "the documented form; ZCode is never run on the measuring host";

const CLAUDE_V: VersionScope = VersionScope::From("2.1.322");
const CODEX_V: VersionScope = VersionScope::From("0.167.1");
const GEMINI_V: VersionScope = VersionScope::From("0.68.0");
const CURSOR_V: VersionScope = VersionScope::From("2026.11.10-731fb78");
const OPENCODE_V: VersionScope = VersionScope::From("1.19.5");
const GROK_V: VersionScope = VersionScope::From("1.0.77");
const MUSE_V: VersionScope = VersionScope::From("1.4.15");
const AMP_V: VersionScope = VersionScope::From("0.0.1794369644");
const MINIMAX_V: VersionScope = VersionScope::From("0.7.6");
const AGY_V: VersionScope = VersionScope::From("1.5.5");

use AgentSoftware::{
    Amp, AntiGravity, Antigravity, Claude, Codex, Copilot, Cursor, CursorCli, Gemini, Goose, Grok,
    MinimaxCode, Muse, Opencode, Qwen, Zcode,
};
use ConfigSupport::{Supported, Unsupported, Unverified};
use SettingsDoc::{
    AgySettings, AmpSettings, ClaudeSettings, CopilotSettings, CursorCliConfig, CursorSandbox,
    GeminiSystemSettings, GrokConfig, MinimaxSettings, OpenCodeConfig, OpenCodeTui, QwenSettings,
    ZcodeSettings,
};

/// Each agent's version scope: the version the agent's other records
/// hold from, so a record of an unmeasured key covers the same versions
/// (an older version has no record of any key).
const fn scope(agent: AgentSoftware) -> VersionScope {
    match agent {
        Claude => CLAUDE_V,
        Codex => CODEX_V,
        Gemini => GEMINI_V,
        Copilot => VersionScope::From("1.0.105"),
        CursorCli => CURSOR_V,
        Opencode => OPENCODE_V,
        Grok => GROK_V,
        Muse => MUSE_V,
        Amp => AMP_V,
        MinimaxCode => MINIMAX_V,
        AntiGravity => AGY_V,
        Goose => VersionScope::From("1.61.0"),
        _ => VersionScope::Any,
    }
}

const fn record(
    agent: AgentSoftware,
    versions: VersionScope,
    key: &'static str,
    support: ConfigSupport,
    native_form: Option<NativeForm>,
    basis: Basis,
) -> ConfigFacetEntry {
    ConfigFacetEntry {
        agent,
        versions,
        key,
        support,
        native_form,
        features: &[],
        known_paths: NO_PATHS,
        basis,
    }
}

/// Measured in effect on `version`, delivered as `form`.
const fn measured_specific(
    agent: AgentSoftware,
    versions: VersionScope,
    version: &'static str,
    key: &'static str,
    form: SpecificForm,
) -> ConfigFacetEntry {
    record(
        agent,
        versions,
        key,
        Supported,
        Some(NativeForm::AgentSpecific(form)),
        measured(version),
    )
}

/// The documented form, not measured: `unverified` for `why`.
const fn documented(
    agent: AgentSoftware,
    key: &'static str,
    why: &'static str,
    form: SpecificForm,
) -> ConfigFacetEntry {
    record(
        agent,
        scope(agent),
        key,
        Unverified(why),
        Some(NativeForm::AgentSpecific(form)),
        DOCUMENTED,
    )
}

const fn setting(doc: SettingsDoc, path: &'static str) -> SpecificForm {
    SpecificForm::Setting {
        doc,
        path,
        camel_case: false,
    }
}

const fn camel(doc: SettingsDoc, path: &'static str) -> SpecificForm {
    SpecificForm::Setting {
        doc,
        path,
        camel_case: true,
    }
}

const fn codex_override(path: &'static str) -> SpecificForm {
    SpecificForm::ConfigOverride { flag: "-c", path }
}

/// The agent-specific records (`Agent-Specific.md` § Per-agent keys).
pub const AGENT_SPECIFIC_FACETS: &[ConfigFacetEntry] = &[
    // Claude Code 2.1.322: `language` in the `--settings` document puts
    // "# Language\nAlways respond in <language>" into the first user
    // message of the model request (measured; absent without it).
    measured_specific(
        Claude,
        CLAUDE_V,
        "2.1.322",
        "agents.claude.language",
        setting(ClaudeSettings, "language"),
    ),
    documented(
        Claude,
        "agents.claude.thinking",
        NOT_MEASURED,
        setting(ClaudeSettings, "alwaysThinkingEnabled"),
    ),
    documented(
        Claude,
        "agents.claude.spinner-tips-override",
        NOT_MEASURED,
        camel(ClaudeSettings, "spinnerTipsOverride"),
    ),
    documented(
        Claude,
        "agents.claude.spinner-verbs",
        NOT_MEASURED,
        camel(ClaudeSettings, "spinnerVerbs"),
    ),
    documented(
        Claude,
        "agents.claude.worktree",
        NOT_MEASURED,
        camel(ClaudeSettings, "worktree"),
    ),
    documented(
        Claude,
        "agents.claude.plans-directory",
        NOT_MEASURED,
        setting(ClaudeSettings, "plansDirectory"),
    ),
    documented(
        Claude,
        "agents.claude.git-instructions",
        NOT_MEASURED,
        setting(ClaudeSettings, "includeGitInstructions"),
    ),
    documented(
        Codex,
        "agents.codex.model-reasoning-summary",
        NOT_MEASURED,
        codex_override("model_reasoning_summary"),
    ),
    // Codex 0.167.1: `-c model_verbosity="high"` sends `text.verbosity =
    // "high"` in the Responses request (gpt-5.5's own default is "low").
    measured_specific(
        Codex,
        CODEX_V,
        "0.167.1",
        "agents.codex.model-verbosity",
        codex_override("model_verbosity"),
    ),
    documented(
        Codex,
        "agents.codex.file-opener",
        NOT_MEASURED,
        codex_override("file_opener"),
    ),
    documented(
        Gemini,
        "agents.gemini.model-aliases",
        NOT_MEASURED,
        SpecificForm::Keyed {
            doc: GeminiSystemSettings,
            path: "modelConfigs.customAliases",
            convert: KeyedConvert::AsWritten,
        },
    ),
    documented(
        Qwen,
        "agents.qwen.side-models",
        NOT_INSTALLED,
        SpecificForm::Fields {
            doc: QwenSettings,
            fields: &[
                ("vision", "visionModel"),
                ("compaction", "compactionModel"),
                ("image", "imageModel"),
                ("voice", "voiceModel"),
            ],
        },
    ),
    // Copilot CLI 1.0.40 (the development shell's pin, through its BYOK
    // provider, no GitHub login): `--mode autopilot` puts the
    // `<autopilot_mode>` block in the model request's first message, in `-p`
    // too; `defaultMode = "autopilot"` in `$COPILOT_HOME/settings.json` changed
    // nothing there, so 1.0.40's form is the flag.
    measured_specific(
        Copilot,
        VersionScope::From("1.0.40"),
        "1.0.40",
        "agents.copilot.start-mode",
        SpecificForm::Flag("--mode"),
    ),
    // From 1.0.105 the documented form, not measured on that version.
    documented(
        Copilot,
        "agents.copilot.start-mode",
        NOT_INSTALLED,
        setting(CopilotSettings, "defaultMode"),
    ),
    documented(
        Copilot,
        "agents.copilot.max-autopilot-continues",
        NOT_INSTALLED,
        SpecificForm::Flag("--max-autopilot-continues"),
    ),
    documented(
        Copilot,
        "agents.copilot.auto-tier",
        NOT_INSTALLED,
        setting(CopilotSettings, "autoTier"),
    ),
    documented(
        Copilot,
        "agents.copilot.secret-env-vars",
        NOT_INSTALLED,
        SpecificForm::Flag("--secret-env-vars"),
    ),
    documented(
        CursorCli,
        "agents.cursor-cli.worktree-setup",
        NEEDS_LOGIN,
        SpecificForm::ProjectFile(".cursor/worktrees.json"),
    ),
    documented(
        CursorCli,
        "agents.cursor-cli.http1",
        NEEDS_LOGIN,
        setting(CursorCliConfig, "network.useHttp1ForAgent"),
    ),
    documented(
        Opencode,
        "agents.opencode.formatters-enabled",
        NOT_MEASURED,
        SpecificForm::FalseOnly {
            doc: OpenCodeConfig,
            path: "formatter",
        },
    ),
    // OpenCode 1.19.5: a `formatter.<name>` in the session's
    // `OPENCODE_CONFIG` ran after the model's `write` (the written file held
    // the formatter's output), and `opencode debug config` shows it.
    measured_specific(
        Opencode,
        OPENCODE_V,
        "1.19.5",
        "agents.opencode.formatters",
        SpecificForm::Keyed {
            doc: OpenCodeConfig,
            path: "formatter",
            convert: KeyedConvert::OpenCodeFormatter,
        },
    ),
    documented(
        Opencode,
        "agents.opencode.share",
        NOT_MEASURED,
        setting(OpenCodeConfig, "share"),
    ),
    // Goose 1.50.1 (the development shell's pin, OpenAI-compatible endpoint,
    // dummy key): `goose run --no-profile --with-builtin memory` offers the
    // model the `memory__*` tools; without it, none.
    measured_specific(
        Goose,
        VersionScope::From("1.50.1"),
        "1.50.1",
        "agents.goose.builtin-extensions",
        SpecificForm::FlagPerItem("--with-builtin"),
    ),
    documented(
        Goose,
        "agents.goose.recipe-paths",
        NOT_INSTALLED,
        SpecificForm::Env {
            name: "GOOSE_RECIPE_PATH",
            separator: ":",
        },
    ),
    documented(
        Goose,
        "agents.goose.recipe-repo",
        NOT_INSTALLED,
        SpecificForm::Env {
            name: "GOOSE_RECIPE_GITHUB_REPO",
            separator: ",",
        },
    ),
    documented(
        Goose,
        "agents.goose.search-paths",
        NOT_INSTALLED,
        SpecificForm::Env {
            name: "GOOSE_SEARCH_PATHS",
            separator: ":",
        },
    ),
    documented(
        Grok,
        "agents.grok.load-envrc",
        NOT_MEASURED,
        setting(GrokConfig, "session.load_envrc"),
    ),
    // Grok Build 1.0.77: `[goal] enabled = false` turns `/goal` mode off
    // (the prompt reaches the model as a plain user query); `true` is its
    // default (goal planning runs, the request carries the goal-plan prompt).
    measured_specific(
        Grok,
        GROK_V,
        "1.0.77",
        "agents.grok.goal",
        setting(GrokConfig, "goal.enabled"),
    ),
    documented(
        Grok,
        "agents.grok.worktree-mode",
        NOT_MEASURED,
        SpecificForm::Fields {
            doc: GrokConfig,
            fields: &[
                ("new-session", "hints.new_session_worktree_mode"),
                ("fork", "hints.fork_worktree_mode"),
            ],
        },
    ),
    documented(
        AntiGravity,
        "agents.antigravity-cli.approval-mode",
        NEEDS_LOGIN,
        setting(AgySettings, "toolPermission"),
    ),
    documented(
        AntiGravity,
        "agents.antigravity-cli.artifact-review",
        NEEDS_LOGIN,
        setting(AgySettings, "artifactReviewPolicy"),
    ),
    documented(
        AntiGravity,
        "agents.antigravity-cli.non-workspace-access",
        NEEDS_LOGIN,
        setting(AgySettings, "allowNonWorkspaceAccess"),
    ),
    documented(
        Zcode,
        "agents.zcode.approval-mode",
        NEVER_RUN,
        SpecificForm::Flag("--mode"),
    ),
    documented(
        Zcode,
        "agents.zcode.features",
        NEVER_RUN,
        SpecificForm::Fields {
            doc: ZcodeSettings,
            fields: &[("skill", "features.skill"), ("plugins", "plugins.enabled")],
        },
    ),
    documented(
        Zcode,
        "agents.zcode.locale",
        NEVER_RUN,
        setting(ZcodeSettings, "ui.locale"),
    ),
    documented(
        MinimaxCode,
        "agents.minimax-code.approval-mode",
        NEEDS_LOGIN,
        SpecificForm::Flag("--permission"),
    ),
    documented(
        MinimaxCode,
        "agents.minimax-code.model-source",
        NOT_MEASURED,
        setting(MinimaxSettings, "minimaxModelSource"),
    ),
    documented(
        MinimaxCode,
        "agents.minimax-code.model-variant",
        NOT_MEASURED,
        setting(MinimaxSettings, "defaultModelVariant"),
    ),
    // MiniMax Code 0.7.6: `mcode exec --prompt-mode coding|work|tui` sends a
    // different system prompt for each mode (measured through its
    // `custom_provider`, no login). `exec` only (`LAUNCH_MODE_FLAGS`).
    measured_specific(
        MinimaxCode,
        MINIMAX_V,
        "0.7.6",
        "agents.minimax-code.prompt-mode",
        SpecificForm::Flag("--prompt-mode"),
    ),
    documented(
        MinimaxCode,
        "agents.minimax-code.data-contribution",
        NOT_MEASURED,
        setting(MinimaxSettings, "dataContribution.enabled"),
    ),
];

/// The native paths Cursor CLI 2026.11.10's `cli-config.json` accepts: the
/// keys of the default settings object its bundle carries
/// (`share/cursor-agent/272.index.js`, read 2026-12-08). A leaf at another
/// path is not delivered, because Cursor discards its whole file on one
/// unknown or invalid value.
pub const CURSOR_KNOWN_PATHS: &[&str] = &[
    "permissions",
    "model",
    "network.useHttp1ForAgent",
    "approvalMode",
    "autoAcceptWebSearch",
    "sandbox.mode",
    "sandbox.networkAccess",
    "attribution",
];

const fn native(
    agent: AgentSoftware,
    key: &'static str,
    versions: VersionScope,
    version: &'static str,
    target: NativeTarget,
) -> ConfigFacetEntry {
    record(
        agent,
        versions,
        key,
        Supported,
        Some(NativeForm::NativePassThrough(target)),
        measured(version),
    )
}

const fn native_unverified(
    agent: AgentSoftware,
    key: &'static str,
    why: &'static str,
    target: Option<NativeTarget>,
) -> ConfigFacetEntry {
    record(
        agent,
        scope(agent),
        key,
        Unverified(why),
        match target {
            Some(target) => Some(NativeForm::NativePassThrough(target)),
            None => None,
        },
        DOCUMENTED,
    )
}

/// The native pass-through records, one per launcher agent.
pub const NATIVE_FACETS: &[ConfigFacetEntry] = &[
    // The session-private documents the session-settings emitter already
    // delivers (SAC-M7 and SAC-M11 measured each location); a leaf merges
    // into the same document. Claude Code's `--settings` and Codex's `-c`
    // carried the measured agent-specific values above; Amp's
    // `--settings-file` leaf `amp.permissions` and Muse's `-c
    // run.subagent_delegation_mode="off"` were observed in effect.
    native(
        Claude,
        "agents.claude.native",
        CLAUDE_V,
        "2.1.322",
        NativeTarget::Settings(ClaudeSettings),
    ),
    native(
        Codex,
        "agents.codex.native",
        CODEX_V,
        "0.167.1",
        NativeTarget::Overrides {
            flag: "-c",
            format: OverrideFormat::Toml,
        },
    ),
    native(
        Gemini,
        "agents.gemini.native",
        GEMINI_V,
        "0.68.0",
        NativeTarget::Settings(GeminiSystemSettings),
    ),
    native(
        Opencode,
        "agents.opencode.native",
        OPENCODE_V,
        "1.19.5",
        NativeTarget::Settings(OpenCodeConfig),
    ),
    native(
        Amp,
        "agents.amp.native",
        AMP_V,
        "0.0.1794369644",
        NativeTarget::Settings(AmpSettings),
    ),
    native(
        Grok,
        "agents.grok.native",
        GROK_V,
        "1.0.77",
        NativeTarget::Settings(GrokConfig),
    ),
    native(
        Muse,
        "agents.muse.native",
        MUSE_V,
        "1.4.15-R8339.1",
        NativeTarget::Overrides {
            flag: "-c",
            format: OverrideFormat::Json,
        },
    ),
    native(
        AntiGravity,
        "agents.antigravity-cli.native",
        AGY_V,
        "1.5.5",
        NativeTarget::Settings(AgySettings),
    ),
    ConfigFacetEntry {
        known_paths: CURSOR_KNOWN_PATHS,
        ..native(
            CursorCli,
            "agents.cursor-cli.native",
            CURSOR_V,
            "2026.11.10-731fb78",
            NativeTarget::Settings(CursorCliConfig),
        )
    },
    native_unverified(
        Copilot,
        "agents.copilot.native",
        NOT_INSTALLED,
        Some(NativeTarget::Settings(CopilotSettings)),
    ),
    native_unverified(
        Qwen,
        "agents.qwen.native",
        NOT_INSTALLED,
        Some(NativeTarget::Settings(QwenSettings)),
    ),
    native_unverified(
        Goose,
        "agents.goose.native",
        "Goose is not installed on the measuring host, and its session home's `config.yaml` has \
         no session-private location measured",
        None,
    ),
    native_unverified(
        Zcode,
        "agents.zcode.native",
        NEVER_RUN,
        Some(NativeTarget::Settings(ZcodeSettings)),
    ),
    record(
        MinimaxCode,
        scope(MinimaxCode),
        "agents.minimax-code.native",
        Unsupported(
            "no-session-private-location: MiniMax Code's runtime settings have no measured \
             session-private location",
        ),
        Some(NativeForm::NativePassThrough(NativeTarget::Settings(
            MinimaxSettings,
        ))),
        DOCUMENTED,
    ),
    record(
        Cursor,
        VersionScope::Any,
        "agents.cursor.native",
        Unsupported("no-session-private-location: the GUI launcher has no session settings file"),
        None,
        DOCUMENTED,
    ),
    record(
        Antigravity,
        VersionScope::Any,
        "agents.antigravity.native",
        Unsupported("no-session-private-location: the GUI launcher has no session settings file"),
        None,
        DOCUMENTED,
    ),
];

/// The native-files records.
pub const NATIVE_FILES_FACETS: &[ConfigFacetEntry] = &[
    record(
        Opencode,
        OPENCODE_V,
        "agents.opencode.native-files.tui",
        Supported,
        Some(NativeForm::NativePassThrough(NativeTarget::Settings(
            OpenCodeTui,
        ))),
        measured("1.19.5"),
    ),
    record(
        CursorCli,
        scope(CursorCli),
        "agents.cursor-cli.native-files.sandbox",
        Unverified(NEEDS_LOGIN),
        Some(NativeForm::NativePassThrough(NativeTarget::Settings(
            CursorSandbox,
        ))),
        DOCUMENTED,
    ),
    record(
        Grok,
        scope(Grok),
        "agents.grok.native-files.sandbox",
        Unverified(NOT_MEASURED),
        Some(NativeForm::NativePassThrough(NativeTarget::HomeTomlFile(
            "sandbox.toml",
        ))),
        DOCUMENTED,
    ),
    record(
        AntiGravity,
        scope(AntiGravity),
        "agents.antigravity-cli.native-files.keybindings",
        Unverified(NEEDS_LOGIN),
        None,
        DOCUMENTED,
    ),
    record(
        MinimaxCode,
        scope(MinimaxCode),
        "agents.minimax-code.native-files.tui",
        Unverified(NOT_MEASURED),
        None,
        DOCUMENTED,
    ),
];
