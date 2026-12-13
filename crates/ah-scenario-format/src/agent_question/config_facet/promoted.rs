// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration facet's records of the keys **SAC-M11 promoted from the
//! agent-specific survey**: `specs/Shared-Agent-Configuration/Session-Settings.md`
//! § Session behaviour, § Tools and shell, the promoted `ui.*` keys and the
//! per-agent `fallback-models`, `secondary-model` and `keymap`;
//! `Agent-Sandbox.md`; `LSP.md`.
//!
//! Each record says whether the agent hosts the key and the native form a
//! value becomes. A boolean or enumerated key reuses SAC-M7's
//! [`SessionForm::Switch`] and [`SessionForm::Choice`] (its writes per
//! value); every other shape is a [`PromotedForm`]: a number and its
//! conversion, a string, a list, a tool removal, the tool environment, a key
//! table, the agent's own sandbox ([`SandboxShape`], with each sandbox field
//! a feature of the record), language servers ([`LspShape`]) and custom
//! output-style files. The translator (`ah_agents::agent_config`) renders
//! these and owns the locations; it never decides support or form.
//!
//! Basis:
//!
//! - `Measured` rows cite
//!   `docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md`,
//!   measured on 2026-12-07 against the installed agents (no model call).
//!   A row the measurement marks "differs from spec" is recorded as
//!   measured, and the spec snapshot was corrected to it.
//! - Qwen Code is not installed and has no source checkout: its records are
//!   Session-Settings.md's documentation facts (`Any`), as SAC-M7's are.
//! - Goose is not installed: its records rest on its source in
//!   `third-party/goose` at `52b3d7164` (1.61.0).
//! - ZCode is never run (running it may open its desktop application), so
//!   none of these keys was measured and every ZCode record is `unverified`,
//!   naming the documented form where the spec gives one.
//! - The Cursor and Antigravity GUI launchers are measured on macOS
//!   (SAC-M9): `unverified`.
//!
//! Kimi Code and Crush appear in the measurements, but Agent Harbor has no
//! launcher for either (no `AgentSoftware` variant), so the facet has no
//! records for them.

use ah_domain_types::AgentSoftware;
use ah_domain_types::model_defaults::identifiers;

use super::session_settings::{Literal, SessionForm, SettingsDoc, Target, Write};
use super::{Basis, ConfigFacetEntry, ConfigSupport, NO_PATHS, NativeForm};
use crate::agent_question::capabilities::{VersionScope, resolve_version_scoped};

/// `agent-config.checkpointing`.
pub const CHECKPOINTING: &str = "checkpointing";
/// `agent-config.compaction.auto`.
pub const COMPACTION_AUTO: &str = "compaction.auto";
/// `agent-config.compaction.threshold`.
pub const COMPACTION_THRESHOLD: &str = "compaction.threshold";
/// `agent-config.context-window`.
pub const CONTEXT_WINDOW: &str = "context-window";
/// `agent-config.max-turns`.
pub const MAX_TURNS: &str = "max-turns";
/// `agent-config.headless-timeout`.
pub const HEADLESS_TIMEOUT: &str = "headless-timeout";
/// `agent-config.session-retention-days`.
pub const SESSION_RETENTION_DAYS: &str = "session-retention-days";
/// `agent-config.prompt-history`.
pub const PROMPT_HISTORY: &str = "prompt-history";
/// `agent-config.session-titles`.
pub const SESSION_TITLES: &str = "session-titles";
/// `agent-config.ask-user`.
pub const ASK_USER: &str = "ask-user";
/// `agent-config.output-style`.
pub const OUTPUT_STYLE: &str = "output-style";
/// `agent-config.output-styles.<name>`.
pub const OUTPUT_STYLES: &str = "output-styles";
/// `agent-config.context.read-other-agents`.
pub const READ_OTHER_AGENTS: &str = "context.read-other-agents";
/// `agent-config.disabled-tools`.
pub const DISABLED_TOOLS: &str = "disabled-tools";
/// `agent-config.subagent-delegation`.
pub const SUBAGENT_DELEGATION: &str = "subagent-delegation";
/// `agent-config.web-search`.
pub const WEB_SEARCH: &str = "web-search";
/// `agent-config.web-fetch`.
pub const WEB_FETCH: &str = "web-fetch";
/// `agent-config.shell`.
pub const SHELL: &str = "shell";
/// `agent-config.shell-timeout-secs`.
pub const SHELL_TIMEOUT_SECS: &str = "shell-timeout-secs";
/// `agent-config.tool-environment`.
pub const TOOL_ENVIRONMENT: &str = "tool-environment";
/// `agent-config.additional-directories`.
pub const ADDITIONAL_DIRECTORIES: &str = "additional-directories";
/// `agent-config.dangerous-command-guard`.
pub const DANGEROUS_COMMAND_GUARD: &str = "dangerous-command-guard";
/// `agent-config.agent-sandbox` (each field is a feature of the record).
pub const AGENT_SANDBOX: &str = "agent-sandbox";
/// `agent-config.lsp.enabled`.
pub const LSP_ENABLED: &str = "lsp.enabled";
/// `agent-config.lsp.servers.<name>`.
pub const LSP_SERVERS: &str = "lsp.servers";
/// `agent-config.ui.vim-mode`.
pub const UI_VIM_MODE: &str = "ui.vim-mode";
/// `agent-config.ui.editor`.
pub const UI_EDITOR: &str = "ui.editor";
/// `agent-config.ui.screen`.
pub const UI_SCREEN: &str = "ui.screen";
/// `agent-config.ui.show-thinking`.
pub const UI_SHOW_THINKING: &str = "ui.show-thinking";
/// `agent-config.ui.transcript-detail`.
pub const UI_TRANSCRIPT_DETAIL: &str = "ui.transcript-detail";
/// `agent-config.ui.show-costs`.
pub const UI_SHOW_COSTS: &str = "ui.show-costs";
/// `agent-config.ui.tips`.
pub const UI_TIPS: &str = "ui.tips";
/// `agent-config.agents.<agent>.fallback-models` (spelled per agent).
pub const FALLBACK_MODELS: &str = "fallback-models";
/// `agent-config.agents.<agent>.secondary-model` (spelled per agent).
pub const SECONDARY_MODEL: &str = "secondary-model";
/// `agent-config.agents.<agent>.keymap` (spelled per agent).
pub const KEYMAP: &str = "keymap";

/// The fields of `agent-config.agent-sandbox` that are features of its
/// records, in the spec's order (`strict` is Agent Harbor's own and has no
/// native form).
pub const SANDBOX_FIELDS: [&str; 8] = [
    "enabled",
    "filesystem",
    "writable-paths",
    "denied-paths",
    "network",
    "allowed-domains",
    "denied-domains",
    "auto-allow-shell",
];

/// The reason a value is `ignored` because the launcher owns it: an
/// unsupported feature of a record carrying exactly this text is reported
/// `ignored (launcher-owned)`, not `unsupported` (Codex's and Grok's
/// `ui.screen = "fullscreen"`).
pub const LAUNCHER_OWNED: &str =
    "launcher-owned: the launcher keeps the recorded session inline (`--no-alt-screen`)";

/// How a number becomes the native value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NumberForm {
    /// The integer as is.
    Integer,
    /// A fraction in (0, 1] as is.
    Fraction,
    /// A fraction strictly between 0 and 1 (Goose: `≤ 0` or `≥ 1` disables
    /// auto-compaction, so `1` has no form).
    OpenFraction,
    /// A fraction × 100, rounded to an integer (Grok's percent).
    Percent,
    /// Seconds × 1000 (milliseconds).
    Millis,
    /// Days as the string `"<n>d"` (Gemini CLI's `maxAge`).
    DaysSuffix,
    /// A duration (`headless-timeout`) as `"<seconds>s"`, which every
    /// measured duration flag accepts (Go's `time.ParseDuration`, MiniMax
    /// Code's `30s`).
    DurationSecs,
    /// A threshold as tokens of the launch model's context window
    /// (`round(threshold × window)`), from [`model_context_window`]; a
    /// result outside `min..=max` is refused, because the agent drops it.
    WindowTokens {
        /// The smallest value the agent keeps.
        min: u64,
        /// The largest value the agent keeps.
        max: u64,
    },
    /// A threshold as the tokens left free in the launch model's window
    /// (`round((1 - threshold) × window)`; OpenCode's `compaction.reserved`).
    ReservedTokens,
}

/// How a list is spelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ListStyle {
    /// The flag once per entry (`--add-dir a --add-dir b`).
    Repeated,
    /// One flag, or one string setting, with the entries joined by `,`.
    CommaJoined,
    /// One flag with the entries joined by a space.
    SpaceJoined,
    /// An array setting (entries appended).
    Array,
    /// An object setting with each entry a key whose value is `"deny"`
    /// (OpenCode's `permission`).
    DenyObject,
}

/// A tool a switch removes for `false`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolRef {
    /// A neutral tool, spelled by the launcher's per-agent tool mapping.
    Neutral(&'static str),
    /// A native tool name (Claude Code's `AskUserQuestion`).
    Native(&'static str),
}

/// The shape of an agent's own sandbox settings; the translator renders
/// each, the record's features say which fields it carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SandboxShape {
    /// Claude Code `sandbox.*` in its `--settings`.
    Claude,
    /// Codex `--sandbox`, `sandbox_workspace_write.*` and a
    /// `[permissions.agent-harbor]` profile, all as `-c` overrides.
    Codex,
    /// Gemini CLI `tools.sandbox*` in its system settings.
    Gemini,
    /// Copilot CLI `sandbox.*` in `$COPILOT_HOME/settings.json`.
    Copilot,
    /// Cursor CLI `--sandbox` and `~/.cursor/sandbox.json`.
    CursorCli,
    /// Antigravity CLI `--sandbox` and `toolPermission`.
    Antigravity,
    /// Grok Build `[sandbox]` in `config.toml` and a generated `sandbox.toml`
    /// profile.
    Grok,
    /// Muse's sandbox flags.
    Muse,
    /// MiniMax Code `sandbox.*` in its runtime settings.
    Minimax,
    /// Qwen Code `tools.sandbox` and `tools.executionSandbox.*`.
    Qwen,
}

/// The shape of an agent's language-server definitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LspShape {
    /// OpenCode `lsp.<name>` (`command`, `extensions`, `env`) in its
    /// configuration.
    OpenCode,
    /// Grok Build `$GROK_HOME/lsp.json` (`command`, `args`,
    /// `extensionToLanguage`, `env`).
    Grok,
    /// Copilot CLI `$COPILOT_HOME/lsp-config.json` (`lspServers.<name>`:
    /// `command`, `args`, `fileExtensions`).
    Copilot,
    /// Claude Code: a session plugin's `.lsp.json` (`--plugin-dir`).
    Claude,
    /// Qwen Code `.lsp.json` in the session home.
    Qwen,
}

/// A native form of a promoted key that [`SessionForm`] cannot state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PromotedForm {
    /// A number at a target, converted.
    Number {
        /// Where.
        target: Target,
        /// How.
        convert: NumberForm,
    },
    /// A string at a target, as written (a model name, a shell).
    Text(Target),
    /// A string as one field of an object at a target (Cursor CLI's
    /// `subagentModels.explore = {modelId}`).
    TextInObject {
        /// The object's target.
        target: Target,
        /// The field holding the string.
        field: &'static str,
    },
    /// A name that is one of the agent's built-in names (`(shared, native)`
    /// pairs) or, when `custom`, a custom name passed as written.
    NamedText {
        /// Where.
        target: Target,
        /// The built-in names.
        names: &'static [(&'static str, &'static str)],
        /// Whether a name the list lacks is passed as written.
        custom: bool,
    },
    /// A shell program: a path whose file name names one of `families`
    /// (any program when empty).
    ShellPath {
        /// Where.
        target: Target,
        /// The shells the agent accepts.
        families: &'static [&'static str],
    },
    /// An argv joined into one shell command (an editor).
    JoinedArgv(Target),
    /// A list of strings.
    List {
        /// Where.
        target: Target,
        /// How.
        style: ListStyle,
    },
    /// Tools removed by their native names, each prefixed with `prefix`
    /// (Amp's `builtin:`).
    RemoveTools {
        /// Where.
        target: Target,
        /// How.
        style: ListStyle,
        /// The prefix of each name.
        prefix: &'static str,
    },
    /// A switch whose `false` removes one tool through the agent's own
    /// `disabled-tools` form; `true` holds with no setting.
    ToolSwitch(ToolRef),
    /// No tool removal: a removed tool falls back to a bare `deny` rule for
    /// it (`Permissions.md`), delivered by the permission emitter in the
    /// agent's permission-rule form, which decides whether the agent can
    /// express it. The tool stays offered and its calls are refused.
    DenyRuleFallback,
    /// The tool subprocesses' environment.
    ToolEnvironment {
        /// Where `inherit` goes; `None`: no form.
        inherit: Option<Target>,
        /// Where `exclude` goes.
        exclude: Target,
        /// How `exclude` is spelled.
        style: ListStyle,
        /// Whether only exact names are matched (a glob has no form).
        exact_names: bool,
        /// Writes that switch the exclusion on.
        enable: &'static [Write],
    },
    /// A key table at a target, as written.
    Table(Target),
    /// The agent's own sandbox.
    Sandbox(SandboxShape),
    /// Language servers.
    Lsp(LspShape),
    /// Custom output styles as `output-styles/<name>.md` files in the
    /// agent's configuration directory.
    OutputStyleFiles,
}

impl PromotedForm {
    /// Where the form delivers a value, as the agent spells it.
    pub const fn at(self) -> &'static str {
        match self {
            PromotedForm::Number { target, .. }
            | PromotedForm::Text(target)
            | PromotedForm::TextInObject { target, .. }
            | PromotedForm::NamedText { target, .. }
            | PromotedForm::ShellPath { target, .. }
            | PromotedForm::JoinedArgv(target)
            | PromotedForm::List { target, .. }
            | PromotedForm::RemoveTools { target, .. }
            | PromotedForm::ToolEnvironment {
                exclude: target, ..
            }
            | PromotedForm::Table(target) => target.at(),
            PromotedForm::ToolSwitch(_) => "the agent's disabled-tools form",
            PromotedForm::DenyRuleFallback => "a bare deny permission rule",
            PromotedForm::Sandbox(_) => "the agent's sandbox settings",
            PromotedForm::Lsp(_) => "the agent's language-server definitions",
            PromotedForm::OutputStyleFiles => "output-styles/<name>.md",
        }
    }
}

/// Which launch mode takes a flag, where only one does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FlagMode {
    /// Only a non-interactive launch (`--print`, `exec`) takes it.
    NonInteractiveOnly,
    /// Only an interactive launch takes it.
    InteractiveOnly,
}

/// The flags of the promoted keys that only one launch mode takes
/// (measured 2026-12-07 from each agent's `--help`). A launch of the other
/// mode reports the value `unsupported` for that launch, as an ACP stdio
/// launch does with the flags its command lacks; the value never changes
/// with the mode.
pub const LAUNCH_MODE_FLAGS: &[(AgentSoftware, &str, FlagMode)] = &[
    (
        AgentSoftware::Claude,
        "--max-turns",
        FlagMode::NonInteractiveOnly,
    ),
    (
        AgentSoftware::Muse,
        "--max-model-steps",
        FlagMode::NonInteractiveOnly,
    ),
    (
        AgentSoftware::MinimaxCode,
        "--max-steps",
        FlagMode::NonInteractiveOnly,
    ),
    (
        AgentSoftware::MinimaxCode,
        "--timeout",
        FlagMode::NonInteractiveOnly,
    ),
    (
        AgentSoftware::AntiGravity,
        "--print-timeout",
        FlagMode::NonInteractiveOnly,
    ),
    (
        AgentSoftware::MinimaxCode,
        "--tui-mode",
        FlagMode::InteractiveOnly,
    ),
    // SAC-M12: `agents.minimax-code.prompt-mode` (`mcode exec --prompt-mode`).
    (
        AgentSoftware::MinimaxCode,
        "--prompt-mode",
        FlagMode::NonInteractiveOnly,
    ),
];

/// The launch mode that takes `flag` of `agent`, when only one does.
pub fn flag_launch_mode(agent: AgentSoftware, flag: &str) -> Option<FlagMode> {
    LAUNCH_MODE_FLAGS
        .iter()
        .find(|(entry, name, _)| *entry == agent && *name == flag)
        .map(|(_, _, mode)| *mode)
}

/// Which models a context-window record covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModelMatch {
    /// The model named exactly so.
    Exact(&'static str),
    /// Any model whose name ends so (Claude Code's `[1m]`).
    Suffix(&'static str),
    /// Any other model, and a launch that names none: the window the agent
    /// assumes when nothing else says.
    Default,
}

/// The context window of a model, as an agent version knows it.
#[derive(Clone, Debug)]
pub struct ModelContextWindow {
    /// The agent.
    pub agent: AgentSoftware,
    /// The versions whose catalog this is.
    pub versions: VersionScope,
    /// The models it covers.
    pub model: ModelMatch,
    /// The window, in tokens.
    pub tokens: u64,
    /// What it rests on.
    pub basis: Basis,
}

const CODEX_CATALOG: Basis = Basis::Measured {
    version: "0.167.1",
    record: "docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md § Context windows (the built-in model catalog's `context_window`)",
};
const CLAUDE_WINDOWS: Basis = Basis::Measured {
    version: "2.1.322",
    record: "docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md § Context windows (`hbt=200000` returned when no capability says otherwise; `m1=1e6` for `[1m]`)",
};

const fn codex_window(model: &'static str, tokens: u64) -> ModelContextWindow {
    ModelContextWindow {
        agent: AgentSoftware::Codex,
        versions: CODEX_V,
        model: ModelMatch::Exact(model),
        tokens,
        basis: CODEX_CATALOG,
    }
}

/// The context windows the compaction conversions read: Codex 0.167.1's
/// built-in catalog, and the windows Claude Code 2.1.322 assumes.
pub const MODEL_CONTEXT_WINDOWS: &[ModelContextWindow] = &[
    codex_window(identifiers::CODEX_AUTO_REVIEW, 272_000),
    codex_window(identifiers::GPT_5_5, 272_000),
    codex_window(identifiers::GPT_5_6_LUNA, 272_000),
    codex_window(identifiers::GPT_5_6_SOL, 272_000),
    codex_window(identifiers::GPT_5_6_TERRA, 272_000),
    codex_window(identifiers::GPT_6_ASTRA, 272_000),
    codex_window(identifiers::GPT_6_LUNA, 272_000),
    codex_window(identifiers::GPT_6_SOL, 272_000),
    codex_window(identifiers::GPT_6_1_SOL, 272_000),
    codex_window(identifiers::GPT_6_1_TERRA, 500_000),
    codex_window(identifiers::GPT_DAYBREAK_BLUE_LATEST, 272_000),
    codex_window(identifiers::GPT_DAYBREAK_RED_LATEST, 372_000),
    ModelContextWindow {
        agent: AgentSoftware::Claude,
        versions: CLAUDE_V,
        model: ModelMatch::Suffix("[1m]"),
        tokens: 1_000_000,
        basis: CLAUDE_WINDOWS,
    },
    ModelContextWindow {
        agent: AgentSoftware::Claude,
        versions: CLAUDE_V,
        model: ModelMatch::Default,
        tokens: 200_000,
        basis: CLAUDE_WINDOWS,
    },
];

/// The context window of `model` (or of the agent's own choice, when the
/// launch names none) in `agent` at `version`, and whether it is the
/// agent's assumed default rather than the model's own record.
pub fn model_context_window(
    agent: AgentSoftware,
    version: Option<&str>,
    model: Option<&str>,
) -> Option<(u64, bool)> {
    let normalized = version.and_then(super::normalize_agent_version);
    let matching = |wanted: fn(&ModelMatch, Option<&str>) -> bool| {
        let entries = MODEL_CONTEXT_WINDOWS
            .iter()
            .filter(move |entry| entry.agent == agent && wanted(&entry.model, model));
        resolve_version_scoped(entries, normalized, |entry| &entry.versions)
    };
    let exact = |m: &ModelMatch, model: Option<&str>| match (m, model) {
        (ModelMatch::Exact(name), Some(model)) => *name == model,
        (ModelMatch::Suffix(suffix), Some(model)) => model.ends_with(suffix),
        _ => false,
    };
    if let Some(entry) = matching(exact) {
        return Some((entry.tokens, false));
    }
    matching(|m, _| matches!(m, ModelMatch::Default)).map(|entry| (entry.tokens, true))
}

// ---------------------------------------------------------------------------
// Bases and scopes
// ---------------------------------------------------------------------------

const MEASUREMENTS: &str =
    "docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md (2026-12-07)";

const fn measured(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: MEASUREMENTS,
    }
}

const QWEN_DOCUMENTED: Basis = Basis::Documented {
    source: "specs/Shared-Agent-Configuration/Session-Settings.md, Agent-Sandbox.md and LSP.md \
             (documentation facts; Qwen Code is not installed and has no source checkout)",
    date: "2026-12-04",
};
const GOOSE_SOURCE: Basis = Basis::Documented {
    source: "third-party/goose at 52b3d7164 (Goose 1.61.0; Goose is not installed), read for \
             Promoted-Keys-Measurements.md",
    date: "2026-12-07",
};
const ZCODE_DOCUMENTED: Basis = Basis::Documented {
    source: "specs/Shared-Agent-Configuration/Session-Settings.md (documentation facts; ZCode is \
             never run)",
    date: "2026-12-04",
};
const GUI_DOCUMENTED: Basis = Basis::Documented {
    source: "the GUI launchers are measured on macOS (SAC-M9)",
    date: "2026-12-07",
};

const CLAUDE_V: VersionScope = VersionScope::From("2.1.322");
const CODEX_V: VersionScope = VersionScope::From("0.167.1");
const GEMINI_V: VersionScope = VersionScope::From("0.68.0");
const COPILOT_V: VersionScope = VersionScope::From("1.0.105");
const CURSOR_V: VersionScope = VersionScope::From("2026.10.22-27dcf5f");
const OPENCODE_V: VersionScope = VersionScope::From("1.19.5");
const OPENCODE_V2: VersionScope = VersionScope::From("2.0.0");
const GROK_V: VersionScope = VersionScope::From("1.0.77");
const MUSE_V: VersionScope = VersionScope::From("1.4.15");
const AMP_V: VersionScope = VersionScope::From("0.0.1794369644");
const MINIMAX_V: VersionScope = VersionScope::From("0.7.6");
const AGY_V: VersionScope = VersionScope::From("1.5.5");
const GOOSE_V: VersionScope = VersionScope::From("1.61.0");

use AgentSoftware::{
    Amp, AntiGravity, Antigravity, Claude, Codex, Copilot, Cursor, CursorCli, Gemini, Goose, Grok,
    MinimaxCode, Muse, Opencode, Qwen, Zcode,
};
use ConfigSupport::{Partial, Supported, Unsupported, Unverified};
use Literal::{Bool, Int, Str};
use SettingsDoc::{
    AgySettings, AmpSettings, ClaudeSettings, CopilotSettings, CursorCliConfig,
    GeminiSystemSettings, GrokConfig, MinimaxSettings, OpenCodeConfig, OpenCodeTui, QwenSettings,
};

/// Each agent's version scope.
const fn scope(agent: AgentSoftware) -> VersionScope {
    match agent {
        Claude => CLAUDE_V,
        Codex => CODEX_V,
        Gemini => GEMINI_V,
        Copilot => COPILOT_V,
        CursorCli => CURSOR_V,
        Opencode => OPENCODE_V,
        Grok => GROK_V,
        Muse => MUSE_V,
        Amp => AMP_V,
        MinimaxCode => MINIMAX_V,
        AntiGravity => AGY_V,
        Goose => GOOSE_V,
        _ => VersionScope::Any,
    }
}

/// Each agent's basis.
const fn basis(agent: AgentSoftware) -> Basis {
    match agent {
        Claude => measured("2.1.322"),
        Codex => measured("0.167.1"),
        Gemini => measured("0.68.0"),
        Copilot => measured("1.0.105"),
        CursorCli => measured("2026.10.22-27dcf5f"),
        Opencode => measured("1.19.5"),
        Grok => measured("1.0.77"),
        Muse => measured("1.4.15-R8339.1"),
        Amp => measured("0.0.1794369644"),
        MinimaxCode => measured("0.7.6"),
        AntiGravity => measured("1.5.5"),
        Goose => GOOSE_SOURCE,
        Qwen => QWEN_DOCUMENTED,
        Zcode => ZCODE_DOCUMENTED,
        _ => GUI_DOCUMENTED,
    }
}

const fn entry(
    agent: AgentSoftware,
    key: &'static str,
    support: ConfigSupport,
    native_form: Option<NativeForm>,
    features: &'static [(&'static str, ConfigSupport)],
) -> ConfigFacetEntry {
    ConfigFacetEntry {
        agent,
        versions: scope(agent),
        key,
        support,
        native_form,
        features,
        known_paths: NO_PATHS,
        basis: basis(agent),
    }
}

/// Supported, in `form`.
const fn yes(agent: AgentSoftware, key: &'static str, form: NativeForm) -> ConfigFacetEntry {
    entry(agent, key, Supported, Some(form), &[])
}

/// Partial (losing `loss`), in `form`.
const fn part(
    agent: AgentSoftware,
    key: &'static str,
    loss: &'static str,
    form: NativeForm,
) -> ConfigFacetEntry {
    entry(agent, key, Partial(loss), Some(form), &[])
}

/// Unsupported, with the reason.
const fn no(agent: AgentSoftware, key: &'static str, reason: &'static str) -> ConfigFacetEntry {
    entry(agent, key, Unsupported(reason), None, &[])
}

/// Unverified, with the reason.
const fn unv(agent: AgentSoftware, key: &'static str, reason: &'static str) -> ConfigFacetEntry {
    entry(agent, key, Unverified(reason), None, &[])
}

const fn set(doc: SettingsDoc, path: &'static str) -> Target {
    Target::Setting { doc, path }
}

const fn cfg(path: &'static str) -> Target {
    Target::ConfigOverride { flag: "-c", path }
}

const fn number(target: Target, convert: NumberForm) -> NativeForm {
    NativeForm::Promoted(PromotedForm::Number { target, convert })
}

const fn text(target: Target) -> NativeForm {
    NativeForm::Promoted(PromotedForm::Text(target))
}

const fn list(target: Target, style: ListStyle) -> NativeForm {
    NativeForm::Promoted(PromotedForm::List { target, style })
}

const fn tool_switch(tool: ToolRef) -> NativeForm {
    NativeForm::Promoted(PromotedForm::ToolSwitch(tool))
}

const fn remove_tools(target: Target, style: ListStyle, prefix: &'static str) -> NativeForm {
    NativeForm::Promoted(PromotedForm::RemoveTools {
        target,
        style,
        prefix,
    })
}

const fn deny_fallback() -> NativeForm {
    NativeForm::Promoted(PromotedForm::DenyRuleFallback)
}

const fn table(target: Target) -> NativeForm {
    NativeForm::Promoted(PromotedForm::Table(target))
}

const fn sandbox(
    agent: AgentSoftware,
    support: ConfigSupport,
    shape: SandboxShape,
    features: &'static [(&'static str, ConfigSupport)],
) -> ConfigFacetEntry {
    entry(
        agent,
        AGENT_SANDBOX,
        support,
        Some(NativeForm::Promoted(PromotedForm::Sandbox(shape))),
        features,
    )
}

const fn lsp(agent: AgentSoftware, support: ConfigSupport, shape: LspShape) -> ConfigFacetEntry {
    entry(
        agent,
        LSP_SERVERS,
        support,
        Some(NativeForm::Promoted(PromotedForm::Lsp(shape))),
        &[],
    )
}

/// A boolean written as `true` and `false` at `$target`.
macro_rules! boolean {
    ($target:expr) => {
        NativeForm::Session(SessionForm::Switch {
            on: Some(&[Write {
                target: $target,
                value: Bool(true),
            }]),
            off: Some(&[Write {
                target: $target,
                value: Bool(false),
            }]),
        })
    };
}

/// A boolean written inverted at `$target` (`tips = false` is
/// `hideTips = true`).
macro_rules! inverted {
    ($target:expr) => {
        NativeForm::Session(SessionForm::Switch {
            on: Some(&[Write {
                target: $target,
                value: Bool(false),
            }]),
            off: Some(&[Write {
                target: $target,
                value: Bool(true),
            }]),
        })
    };
}

/// A boolean whose two values are the native literals `$on` and `$off` at
/// `$target`.
macro_rules! two_values {
    ($target:expr, $on:expr, $off:expr) => {
        NativeForm::Session(SessionForm::Switch {
            on: Some(&[Write {
                target: $target,
                value: $on,
            }]),
            off: Some(&[Write {
                target: $target,
                value: $off,
            }]),
        })
    };
}

/// A boolean whose `true` holds with no setting and whose `false` is the
/// writes `$off`; `None` for no `false` form.
macro_rules! off_only {
    (none) => {
        NativeForm::Session(SessionForm::Switch {
            on: Some(&[]),
            off: None,
        })
    };
    ($($off:expr),+ $(,)?) => {
        NativeForm::Session(SessionForm::Switch {
            on: Some(&[]),
            off: Some(&[$($off),+]),
        })
    };
}

const fn w(target: Target, value: Literal) -> Write {
    Write { target, value }
}

/// An enumerated key: each shared value's writes.
macro_rules! choice {
    ($(($value:literal, $writes:expr)),+ $(,)?) => {
        NativeForm::Session(SessionForm::Choice(&[$(($value, $writes)),+]))
    };
}

/// The records of the GUI launchers and ZCode for every promoted key.
macro_rules! unmeasured_launchers {
    ($($key:expr => $zcode:literal),+ $(,)?) => {
        [$(
            unv(Cursor, $key, "the Cursor GUI launcher is measured on macOS (SAC-M9)"),
            unv(Antigravity, $key, "the Antigravity GUI launcher is measured on macOS (SAC-M9)"),
            unv(Zcode, $key, concat!(
                "ZCode is never run on the measuring host (running it may open its desktop \
                 application), so this key was not measured; documentation: ",
                $zcode
            )),
        )+]
    };
}

/// The GUI launchers' and ZCode's records of the promoted keys.
pub const UNMEASURED_FACETS: &[ConfigFacetEntry] = &unmeasured_launchers!(
    CHECKPOINTING => "unsupported",
    COMPACTION_AUTO => "no form documented",
    COMPACTION_THRESHOLD => "no form documented",
    CONTEXT_WINDOW => "no form documented",
    MAX_TURNS => "no form documented",
    HEADLESS_TIMEOUT => "no form documented",
    SESSION_RETENTION_DAYS => "no form documented",
    PROMPT_HISTORY => "no form documented",
    SESSION_TITLES => "no form documented",
    ASK_USER => "`false` removes the `AskUserQuestion` tool",
    OUTPUT_STYLE => "no form documented",
    OUTPUT_STYLES => "no form documented",
    READ_OTHER_AGENTS => "no form documented",
    DISABLED_TOOLS => "`--disallowed-tools`, joined with the launcher's own list",
    SUBAGENT_DELEGATION => "`features.subagent`",
    WEB_SEARCH => "no form documented",
    WEB_FETCH => "no form documented",
    SHELL => "no form documented",
    SHELL_TIMEOUT_SECS => "no form documented",
    TOOL_ENVIRONMENT => "no form documented",
    ADDITIONAL_DIRECTORIES => "no form documented",
    DANGEROUS_COMMAND_GUARD => "no form documented",
    AGENT_SANDBOX => "unsupported",
    LSP_ENABLED => "unsupported",
    LSP_SERVERS => "unsupported",
    UI_VIM_MODE => "no form documented",
    UI_EDITOR => "no form documented",
    UI_SCREEN => "no form documented",
    UI_SHOW_THINKING => "no form documented",
    UI_TRANSCRIPT_DETAIL => "no form documented",
    UI_SHOW_COSTS => "no form documented",
    UI_TIPS => "no form documented",
);

const GUI_CURSOR: &str = "the Cursor GUI launcher is measured on macOS (SAC-M9)";
const GUI_ANTIGRAVITY: &str = "the Antigravity GUI launcher is measured on macOS (SAC-M9)";
const ZCODE_NOT_RUN: &str = "ZCode is never run on the measuring host (running it may open its \
                             desktop application), so this key was not measured";

// Reasons shared by several records.
/// The loss of a removal that falls back to a bare `deny` rule.
const OFFERED_REFUSED: &str = "offered, refused: the agent has no tool removal, so a bare `deny` \
     rule for the tool (Permissions.md, SAC-M6's emitter) refuses its calls while the tool stays \
     offered";

/// Claude Code's sandbox fields (2.1.322's settings schema).
const CLAUDE_SANDBOX: &[(&str, ConfigSupport)] = &[
    ("enabled", Supported),
    (
        "filesystem",
        Partial(
            "Claude Code's sandbox has no read-only or full-access mode: only `workspace-write`",
        ),
    ),
    ("writable-paths", Supported),
    ("denied-paths", Supported),
    ("network", Supported),
    ("allowed-domains", Supported),
    ("denied-domains", Supported),
    ("auto-allow-shell", Supported),
];
/// Codex's sandbox fields (0.167.1: `--sandbox`, `sandbox_workspace_write`
/// and the `[permissions.<profile>]` table, loaded by `exec --strict-config`).
const CODEX_SANDBOX: &[(&str, ConfigSupport)] = &[
    ("enabled", Supported),
    ("filesystem", Supported),
    ("writable-paths", Supported),
    ("denied-paths", Supported),
    ("network", Supported),
    ("allowed-domains", Supported),
    ("denied-domains", Supported),
    (
        "auto-allow-shell",
        Unsupported("Codex has no auto-allow switch for sandboxed commands"),
    ),
];
const GEMINI_SANDBOX: &[(&str, ConfigSupport)] = &[
    ("enabled", Supported),
    (
        "filesystem",
        Unsupported("Gemini CLI's sandbox has no filesystem mode setting"),
    ),
    ("writable-paths", Supported),
    (
        "denied-paths",
        Unsupported("Gemini CLI's sandbox has no denied-path setting"),
    ),
    (
        "network",
        Partial("`tools.sandboxNetworkAccess` is on or off: an allow-list becomes off"),
    ),
    (
        "allowed-domains",
        Unsupported("Gemini CLI's sandbox has no domain list"),
    ),
    (
        "denied-domains",
        Unsupported("Gemini CLI's sandbox has no domain list"),
    ),
    (
        "auto-allow-shell",
        Unsupported("Gemini CLI has no auto-allow switch for sandboxed commands"),
    ),
];
const COPILOT_SANDBOX: &[(&str, ConfigSupport)] = &[
    ("enabled", Supported),
    ("filesystem", Supported),
    ("writable-paths", Supported),
    ("denied-paths", Supported),
    ("network", Supported),
    ("allowed-domains", Supported),
    ("denied-domains", Supported),
    (
        "auto-allow-shell",
        Unsupported("`sandbox.autoAllow` is an unknown settings key"),
    ),
];
const CURSOR_SANDBOX: &[(&str, ConfigSupport)] = &[
    ("enabled", Supported),
    ("filesystem", Supported),
    ("writable-paths", Supported),
    (
        "denied-paths",
        Unsupported("`sandbox.readBoundary` only limits reads to the workspace"),
    ),
    (
        "network",
        Unsupported(
            "the Cursor CLI launcher sets `sandbox.networkAccess = allow_all` in cli-config.json \
             itself",
        ),
    ),
    (
        "allowed-domains",
        Unsupported(
            "the Cursor CLI launcher sets `sandbox.networkAccess = allow_all` in cli-config.json \
             itself",
        ),
    ),
    ("denied-domains", Supported),
    (
        "auto-allow-shell",
        Unsupported("Cursor CLI has no auto-allow switch for sandboxed commands"),
    ),
];
const AGY_SANDBOX: &[(&str, ConfigSupport)] = &[
    ("enabled", Supported),
    (
        "filesystem",
        Unsupported("Antigravity's terminal sandbox has no filesystem mode"),
    ),
    (
        "writable-paths",
        Unverified(
            "`write_file(…)` allow rules are accepted, but their text is checked only after login",
        ),
    ),
    (
        "denied-paths",
        Unsupported("Antigravity's terminal sandbox has no denied paths"),
    ),
    (
        "network",
        Unverified(
            "`read_url(…)` allow rules are accepted, but their text is checked only after login",
        ),
    ),
    (
        "allowed-domains",
        Unverified(
            "`read_url(…)` allow rules are accepted, but their text is checked only after login",
        ),
    ),
    (
        "denied-domains",
        Unsupported("Antigravity's terminal sandbox has no denied domains"),
    ),
    ("auto-allow-shell", Supported),
];
const GROK_SANDBOX: &[(&str, ConfigSupport)] = &[
    ("enabled", Supported),
    ("filesystem", Supported),
    (
        "writable-paths",
        Partial("`read_write` takes literal directories only (a glob is skipped)"),
    ),
    (
        "denied-paths",
        Partial("on Linux a glob covers the files present at launch (bubblewrap)"),
    ),
    (
        "network",
        Partial("`restrict_network` blocks child processes on Linux only (a no-op on macOS)"),
    ),
    (
        "allowed-domains",
        Unsupported("a Grok sandbox profile has no domain list"),
    ),
    (
        "denied-domains",
        Unsupported("a Grok sandbox profile has no domain list"),
    ),
    ("auto-allow-shell", Supported),
];
const MUSE_SANDBOX: &[(&str, ConfigSupport)] = &[
    ("enabled", Supported),
    (
        "filesystem",
        Partial("only `read-only` has a form (`--permission-profile :read-only`)"),
    ),
    (
        "writable-paths",
        Unsupported("Muse's sandbox has no writable-path setting"),
    ),
    (
        "denied-paths",
        Unsupported("Muse's sandbox has no denied-path setting"),
    ),
    (
        "network",
        Partial(
            "an allow-list becomes `restricted` (where `proxy-only` reads its hosts from was not found)",
        ),
    ),
    (
        "allowed-domains",
        Unsupported("Muse's sandbox takes no domain list"),
    ),
    (
        "denied-domains",
        Unsupported("Muse's sandbox takes no domain list"),
    ),
    (
        "auto-allow-shell",
        Unsupported("Muse has no auto-allow switch for sandboxed commands"),
    ),
];
const MINIMAX_SANDBOX: &[(&str, ConfigSupport)] = &[
    ("enabled", Supported),
    ("filesystem", Supported),
    (
        "writable-paths",
        Unsupported("MiniMax Code's sandbox has no writable-path setting"),
    ),
    ("denied-paths", Supported),
    (
        "network",
        Partial(
            "`sandbox.network.policy.mode` is `deny` or `allow_all`: an allow-list becomes deny",
        ),
    ),
    (
        "allowed-domains",
        Unsupported("MiniMax Code's sandbox has no allowed-domain list"),
    ),
    ("denied-domains", Supported),
    (
        "auto-allow-shell",
        Unsupported("MiniMax Code has no auto-allow switch for sandboxed commands"),
    ),
];
const QWEN_SANDBOX: &[(&str, ConfigSupport)] = &[
    ("enabled", Supported),
    (
        "filesystem",
        Partial("`tools.executionSandbox.filesystem` has no full-access mode"),
    ),
    (
        "writable-paths",
        Unsupported("Qwen Code's sandbox has no writable-path setting (documentation)"),
    ),
    (
        "denied-paths",
        Unsupported("Qwen Code's sandbox has no denied-path setting (documentation)"),
    ),
    (
        "network",
        Partial(
            "`tools.executionSandbox.network` is `closed` or `open`: an allow-list becomes closed",
        ),
    ),
    (
        "allowed-domains",
        Unsupported("Qwen Code's sandbox has no domain list (documentation)"),
    ),
    (
        "denied-domains",
        Unsupported("Qwen Code's sandbox has no domain list (documentation)"),
    ),
    (
        "auto-allow-shell",
        Unsupported("Qwen Code has no auto-allow switch (documentation)"),
    ),
];

/// The promoted keys' records of the terminal launchers (every agent but
/// ZCode and the GUI launchers, which are [`UNMEASURED_FACETS`]).
pub const PROMOTED_FACETS: &[ConfigFacetEntry] = &[
    // ------------------------------------------------------------ checkpointing
    yes(
        Claude,
        CHECKPOINTING,
        boolean!(set(ClaudeSettings, "fileCheckpointingEnabled")),
    ),
    no(
        Codex,
        CHECKPOINTING,
        "`features.undo` was removed and `ghost_snapshot` is a legacy no-op",
    ),
    yes(
        Gemini,
        CHECKPOINTING,
        boolean!(set(GeminiSystemSettings, "general.checkpointing.enabled")),
    ),
    part(
        Copilot,
        CHECKPOINTING,
        "Copilot CLI's `/undo` reverts file changes with no switch: `true` holds, `false` has no \
         form",
        off_only!(none),
    ),
    part(
        CursorCli,
        CHECKPOINTING,
        "`rewind = false` turns off /rewind; whether it also stops the file snapshots was not \
         observed",
        boolean!(set(CursorCliConfig, "rewind")),
    ),
    yes(
        Opencode,
        CHECKPOINTING,
        boolean!(set(OpenCodeConfig, "snapshot")),
    ),
    no(
        Grok,
        CHECKPOINTING,
        "Grok Build's /rewind does not restore files on disk",
    ),
    no(
        Muse,
        CHECKPOINTING,
        "Muse's rewind restores the conversation only",
    ),
    no(Amp, CHECKPOINTING, "Amp has no checkpoint switch"),
    part(
        MinimaxCode,
        CHECKPOINTING,
        "MiniMax Code's /rewind restores files with no switch: `true` holds, `false` has no form",
        off_only!(none),
    ),
    no(
        AntiGravity,
        CHECKPOINTING,
        "`checkpointing` is an unknown setting",
    ),
    yes(
        Qwen,
        CHECKPOINTING,
        boolean!(set(QwenSettings, "general.checkpointing.enabled")),
    ),
    no(Goose, CHECKPOINTING, "Goose has no checkpoint switch"),
    // ---------------------------------------------------------- compaction.auto
    yes(
        Claude,
        COMPACTION_AUTO,
        boolean!(set(ClaudeSettings, "autoCompactEnabled")),
    ),
    no(
        Codex,
        COMPACTION_AUTO,
        "Codex has no automatic-compaction switch",
    ),
    no(
        Gemini,
        COMPACTION_AUTO,
        "Gemini CLI has no automatic-compaction switch",
    ),
    no(
        Copilot,
        COMPACTION_AUTO,
        "Copilot CLI has no automatic-compaction switch",
    ),
    no(
        CursorCli,
        COMPACTION_AUTO,
        "Cursor CLI has no automatic-compaction switch",
    ),
    yes(
        Opencode,
        COMPACTION_AUTO,
        boolean!(set(OpenCodeConfig, "compaction.auto")),
    ),
    no(
        Grok,
        COMPACTION_AUTO,
        "Grok Build has no automatic-compaction switch",
    ),
    no(
        Muse,
        COMPACTION_AUTO,
        "Muse has no automatic-compaction switch",
    ),
    no(
        Amp,
        COMPACTION_AUTO,
        "Amp has no automatic-compaction switch",
    ),
    no(
        MinimaxCode,
        COMPACTION_AUTO,
        "MiniMax Code has no automatic-compaction switch",
    ),
    no(
        AntiGravity,
        COMPACTION_AUTO,
        "`autoCompact` is an unknown setting",
    ),
    no(
        Qwen,
        COMPACTION_AUTO,
        "Qwen Code has no automatic-compaction switch (documentation)",
    ),
    yes(
        Goose,
        COMPACTION_AUTO,
        off_only!(w(Target::Env("GOOSE_AUTO_COMPACT_THRESHOLD"), Str("0"))),
    ),
    // ----------------------------------------------------- compaction.threshold
    part(
        Claude,
        COMPACTION_THRESHOLD,
        "tokens of the launch model's context window (`autoCompactWindow`, kept only between \
         100 000 and 1 000 000 tokens)",
        number(
            set(ClaudeSettings, "autoCompactWindow"),
            NumberForm::WindowTokens {
                min: 100_000,
                max: 1_000_000,
            },
        ),
    ),
    part(
        Codex,
        COMPACTION_THRESHOLD,
        "tokens of the launch model's context window (`model_auto_compact_token_limit`)",
        number(
            cfg("model_auto_compact_token_limit"),
            NumberForm::WindowTokens {
                min: 1,
                max: u64::MAX,
            },
        ),
    ),
    yes(
        Gemini,
        COMPACTION_THRESHOLD,
        number(
            set(GeminiSystemSettings, "model.compressionThreshold"),
            NumberForm::Fraction,
        ),
    ),
    no(
        Copilot,
        COMPACTION_THRESHOLD,
        "Copilot CLI has no compaction threshold",
    ),
    no(
        CursorCli,
        COMPACTION_THRESHOLD,
        "Cursor CLI has no compaction threshold",
    ),
    part(
        Opencode,
        COMPACTION_THRESHOLD,
        "the tokens left free in the launch model's context window (`compaction.reserved`)",
        number(
            set(OpenCodeConfig, "compaction.reserved"),
            NumberForm::ReservedTokens,
        ),
    ),
    yes(
        Grok,
        COMPACTION_THRESHOLD,
        number(
            set(GrokConfig, "session.auto_compact_threshold_percent"),
            NumberForm::Percent,
        ),
    ),
    yes(
        Muse,
        COMPACTION_THRESHOLD,
        number(
            cfg("context_compaction.soft_threshold"),
            NumberForm::Fraction,
        ),
    ),
    unv(
        Amp,
        COMPACTION_THRESHOLD,
        "only an internal key, `amp.internal.compactionThresholdPercent`, exists; Amp's settings \
         reference does not document it",
    ),
    part(
        MinimaxCode,
        COMPACTION_THRESHOLD,
        "`contextManagement.compactionTriggerAt` can only make compaction start earlier than the \
         built-in trigger",
        number(
            set(MinimaxSettings, "contextManagement.compactionTriggerAt"),
            NumberForm::Fraction,
        ),
    ),
    no(
        AntiGravity,
        COMPACTION_THRESHOLD,
        "Antigravity CLI has no compaction threshold",
    ),
    yes(
        Qwen,
        COMPACTION_THRESHOLD,
        number(
            set(QwenSettings, "context.autoCompactThreshold"),
            NumberForm::Fraction,
        ),
    ),
    yes(
        Goose,
        COMPACTION_THRESHOLD,
        number(
            Target::Env("GOOSE_AUTO_COMPACT_THRESHOLD"),
            NumberForm::OpenFraction,
        ),
    ),
    // ----------------------------------------------------------- context-window
    no(
        Claude,
        CONTEXT_WINDOW,
        "Claude Code has no context-window setting for unknown models",
    ),
    yes(
        Codex,
        CONTEXT_WINDOW,
        number(cfg("model_context_window"), NumberForm::Integer),
    ),
    no(
        Gemini,
        CONTEXT_WINDOW,
        "Gemini CLI has no context-window setting",
    ),
    no(
        Copilot,
        CONTEXT_WINDOW,
        "Copilot CLI has no context-window setting",
    ),
    no(
        CursorCli,
        CONTEXT_WINDOW,
        "Cursor CLI has no context-window setting",
    ),
    no(
        Opencode,
        CONTEXT_WINDOW,
        "OpenCode sets a model's limits per provider model only",
    ),
    no(
        Grok,
        CONTEXT_WINDOW,
        "Grok Build sets a context window per model id (`[model.<id>] context_window`), not one \
         for every unknown model",
    ),
    no(Muse, CONTEXT_WINDOW, "Muse has no context-window setting"),
    no(Amp, CONTEXT_WINDOW, "Amp has no context-window setting"),
    no(
        MinimaxCode,
        CONTEXT_WINDOW,
        "no MiniMax Code context-window setting was found",
    ),
    unv(
        AntiGravity,
        CONTEXT_WINDOW,
        "the `contextWindow` setting takes a string (`\"200k\"` is accepted), but what it means \
         was not established",
    ),
    unv(
        Qwen,
        CONTEXT_WINDOW,
        "documentation: `model.generationConfig.contextWindowSize`, unverified",
    ),
    yes(
        Goose,
        CONTEXT_WINDOW,
        number(Target::Env("GOOSE_CONTEXT_LIMIT"), NumberForm::Integer),
    ),
    // ---------------------------------------------------------------- max-turns
    part(
        Claude,
        MAX_TURNS,
        "`--max-turns` (hidden from `--help`) works only with `--print`",
        number(Target::Flag("--max-turns"), NumberForm::Integer),
    ),
    no(Codex, MAX_TURNS, "Codex has no turn limit"),
    part(
        Gemini,
        MAX_TURNS,
        "per session: `model.maxSessionTurns` caps the whole session, not one message",
        number(
            set(GeminiSystemSettings, "model.maxSessionTurns"),
            NumberForm::Integer,
        ),
    ),
    no(Copilot, MAX_TURNS, "Copilot CLI has no turn limit"),
    no(
        CursorCli,
        MAX_TURNS,
        "Cursor CLI: \"Step limit not supported\"",
    ),
    part(
        Opencode,
        MAX_TURNS,
        "per agent (`agent.build.steps`, the default agent), and the limit forces a text-only \
         answer",
        number(
            set(OpenCodeConfig, "agent.build.steps"),
            NumberForm::Integer,
        ),
    ),
    yes(
        Grok,
        MAX_TURNS,
        number(Target::Flag("--max-turns"), NumberForm::Integer),
    ),
    part(
        Muse,
        MAX_TURNS,
        "`--max-model-steps` is taken by `muse exec` only",
        number(Target::Flag("--max-model-steps"), NumberForm::Integer),
    ),
    no(Amp, MAX_TURNS, "Amp has no turn limit"),
    part(
        MinimaxCode,
        MAX_TURNS,
        "`--max-steps` is taken by `mcode exec` only",
        number(Target::Flag("--max-steps"), NumberForm::Integer),
    ),
    no(AntiGravity, MAX_TURNS, "`maxTurns` is an unknown setting"),
    part(
        Qwen,
        MAX_TURNS,
        "per session: `model.maxSessionTurns` caps the whole session (documentation)",
        number(
            set(QwenSettings, "model.maxSessionTurns"),
            NumberForm::Integer,
        ),
    ),
    yes(
        Goose,
        MAX_TURNS,
        number(Target::Env("GOOSE_MAX_TURNS"), NumberForm::Integer),
    ),
    // --------------------------------------------------------- headless-timeout
    no(
        Claude,
        HEADLESS_TIMEOUT,
        "Claude Code has no run time limit",
    ),
    no(Codex, HEADLESS_TIMEOUT, "Codex has no run time limit"),
    no(Gemini, HEADLESS_TIMEOUT, "Gemini CLI has no run time limit"),
    no(
        Copilot,
        HEADLESS_TIMEOUT,
        "Copilot CLI has no run time limit",
    ),
    no(
        CursorCli,
        HEADLESS_TIMEOUT,
        "Cursor CLI has no run time limit",
    ),
    no(Opencode, HEADLESS_TIMEOUT, "OpenCode has no run time limit"),
    no(Grok, HEADLESS_TIMEOUT, "Grok Build has no run time limit"),
    no(Muse, HEADLESS_TIMEOUT, "Muse has no run time limit"),
    no(Amp, HEADLESS_TIMEOUT, "Amp has no run time limit"),
    yes(
        MinimaxCode,
        HEADLESS_TIMEOUT,
        number(Target::Flag("--timeout"), NumberForm::DurationSecs),
    ),
    yes(
        AntiGravity,
        HEADLESS_TIMEOUT,
        number(Target::Flag("--print-timeout"), NumberForm::DurationSecs),
    ),
    no(
        Qwen,
        HEADLESS_TIMEOUT,
        "Qwen Code has no run time limit (documentation)",
    ),
    no(Goose, HEADLESS_TIMEOUT, "Goose has no run time limit"),
    // --------------------------------------------------- session-retention-days
    yes(
        Claude,
        SESSION_RETENTION_DAYS,
        number(
            set(ClaudeSettings, "cleanupPeriodDays"),
            NumberForm::Integer,
        ),
    ),
    no(
        Codex,
        SESSION_RETENTION_DAYS,
        "Codex has no session retention setting",
    ),
    yes(
        Gemini,
        SESSION_RETENTION_DAYS,
        number(
            set(GeminiSystemSettings, "general.sessionRetention.maxAge"),
            NumberForm::DaysSuffix,
        ),
    ),
    no(
        Copilot,
        SESSION_RETENTION_DAYS,
        "Copilot CLI has no session retention setting",
    ),
    no(
        CursorCli,
        SESSION_RETENTION_DAYS,
        "Cursor CLI has no session retention setting",
    ),
    no(
        Opencode,
        SESSION_RETENTION_DAYS,
        "OpenCode has no session retention setting",
    ),
    yes(
        Grok,
        SESSION_RETENTION_DAYS,
        number(
            set(GrokConfig, "storage.cleanup_ttl_days"),
            NumberForm::Integer,
        ),
    ),
    unv(
        Muse,
        SESSION_RETENTION_DAYS,
        "`session_retention_days` accepts any value (`\"x\"`, `true`), so its effect was not \
         established",
    ),
    no(
        Amp,
        SESSION_RETENTION_DAYS,
        "Amp has no session retention setting",
    ),
    no(
        MinimaxCode,
        SESSION_RETENTION_DAYS,
        "no MiniMax Code retention setting was found",
    ),
    no(
        AntiGravity,
        SESSION_RETENTION_DAYS,
        "`sessionRetention` and `cleanupPeriodDays` are unknown settings",
    ),
    yes(
        Qwen,
        SESSION_RETENTION_DAYS,
        number(
            set(QwenSettings, "general.cleanupPeriodDays"),
            NumberForm::Integer,
        ),
    ),
    no(
        Goose,
        SESSION_RETENTION_DAYS,
        "Goose has no session retention setting",
    ),
    // ----------------------------------------------------------- prompt-history
    no(
        Claude,
        PROMPT_HISTORY,
        "Claude Code has no prompt-history switch",
    ),
    yes(
        Codex,
        PROMPT_HISTORY,
        two_values!(cfg("history.persistence"), Str("save-all"), Str("none")),
    ),
    no(
        Gemini,
        PROMPT_HISTORY,
        "Gemini CLI has no prompt-history switch",
    ),
    no(
        Copilot,
        PROMPT_HISTORY,
        "`commandHistoryMaxSize` accepts 1 to 1000 only, so history cannot be turned off",
    ),
    no(
        CursorCli,
        PROMPT_HISTORY,
        "Cursor CLI has no prompt-history switch",
    ),
    no(
        Opencode,
        PROMPT_HISTORY,
        "OpenCode has no prompt-history switch",
    ),
    no(
        Grok,
        PROMPT_HISTORY,
        "Grok Build has no prompt-history switch",
    ),
    no(Muse, PROMPT_HISTORY, "Muse has no prompt-history switch"),
    no(Amp, PROMPT_HISTORY, "Amp has no prompt-history switch"),
    no(
        MinimaxCode,
        PROMPT_HISTORY,
        "no MiniMax Code prompt-history switch was found",
    ),
    yes(
        AntiGravity,
        PROMPT_HISTORY,
        off_only!(w(set(AgySettings, "historySize"), Int(0))),
    ),
    no(
        Qwen,
        PROMPT_HISTORY,
        "Qwen Code has no prompt-history switch (documentation)",
    ),
    no(Goose, PROMPT_HISTORY, "Goose has no prompt-history switch"),
    // ----------------------------------------------------------- session-titles
    no(
        Claude,
        SESSION_TITLES,
        "Claude Code has no session-title switch",
    ),
    no(Codex, SESSION_TITLES, "Codex has no session-title switch"),
    no(
        Gemini,
        SESSION_TITLES,
        "Gemini CLI has no session-title switch",
    ),
    no(
        Copilot,
        SESSION_TITLES,
        "Copilot CLI has no session-title switch",
    ),
    no(
        CursorCli,
        SESSION_TITLES,
        "Cursor CLI has no session-title switch",
    ),
    no(
        Opencode,
        SESSION_TITLES,
        "OpenCode has no session-title switch",
    ),
    unv(
        Grok,
        SESSION_TITLES,
        "`[features] title_refresh` is an early-session title refresh, not a plain switch for \
         titling",
    ),
    yes(
        Muse,
        SESSION_TITLES,
        boolean!(cfg("tui.auto_session_title_enabled")),
    ),
    no(Amp, SESSION_TITLES, "Amp has no session-title switch"),
    yes(
        MinimaxCode,
        SESSION_TITLES,
        boolean!(set(MinimaxSettings, "sessionTitle.enabled")),
    ),
    no(
        AntiGravity,
        SESSION_TITLES,
        "Antigravity CLI has no session-title switch",
    ),
    no(
        Qwen,
        SESSION_TITLES,
        "Qwen Code has no session-title switch (documentation)",
    ),
    no(
        Goose,
        SESSION_TITLES,
        "Goose 1.61.0's source reads no naming switch (`GOOSE_DISABLE_SESSION_NAMING` has no \
         reader)",
    ),
    // ----------------------------------------------------------------- ask-user
    yes(
        Claude,
        ASK_USER,
        tool_switch(ToolRef::Native("AskUserQuestion")),
    ),
    yes(
        Codex,
        ASK_USER,
        boolean!(cfg("tools.experimental_request_user_input.enabled")),
    ),
    yes(Gemini, ASK_USER, tool_switch(ToolRef::Native("ask_user"))),
    yes(
        Copilot,
        ASK_USER,
        off_only!(w(Target::BareFlag("--no-ask-user"), Bool(true))),
    ),
    no(
        CursorCli,
        ASK_USER,
        "Cursor CLI's `AskQuestion` tool has no switch and no removal flag",
    ),
    part(
        Opencode,
        ASK_USER,
        "offered, refused: `permission.question = \"deny\"` refuses the question tool's calls",
        off_only!(w(set(OpenCodeConfig, "permission.question"), Str("deny"))),
    ),
    yes(
        Grok,
        ASK_USER,
        boolean!(set(GrokConfig, "features.ask_user_question")),
    ),
    yes(
        Muse,
        ASK_USER,
        off_only!(w(
            Target::BareFlag("--disable-request-user-input"),
            Bool(true)
        )),
    ),
    no(
        Amp,
        ASK_USER,
        "no Amp ask-user switch or removable question tool was found",
    ),
    unv(
        MinimaxCode,
        ASK_USER,
        "`askUser.enabled` is checked only after login",
    ),
    no(
        AntiGravity,
        ASK_USER,
        "Antigravity CLI has no ask-user switch",
    ),
    no(
        Qwen,
        ASK_USER,
        "Qwen Code has no ask-user switch (documentation)",
    ),
    no(Goose, ASK_USER, "Goose has no ask-user switch"),
    // ------------------------------------------------------------- output-style
    yes(
        Claude,
        OUTPUT_STYLE,
        NativeForm::Promoted(PromotedForm::NamedText {
            target: set(ClaudeSettings, "outputStyle"),
            names: &[
                ("default", "default"),
                ("explanatory", "Explanatory"),
                ("learning", "Learning"),
            ],
            custom: true,
        }),
    ),
    no(
        Codex,
        OUTPUT_STYLE,
        "Codex's `personality` is deprecated and no longer selects a style",
    ),
    no(Gemini, OUTPUT_STYLE, "Gemini CLI has no output style"),
    no(Copilot, OUTPUT_STYLE, "Copilot CLI has no output style"),
    no(CursorCli, OUTPUT_STYLE, "Cursor CLI has no output style"),
    no(Opencode, OUTPUT_STYLE, "OpenCode has no output style"),
    no(Grok, OUTPUT_STYLE, "Grok Build has no output style"),
    no(
        Muse,
        OUTPUT_STYLE,
        "`output_style` is an unknown Muse setting",
    ),
    no(Amp, OUTPUT_STYLE, "Amp has no output style"),
    no(
        MinimaxCode,
        OUTPUT_STYLE,
        "no MiniMax Code output style was found",
    ),
    no(
        AntiGravity,
        OUTPUT_STYLE,
        "`outputStyle` is an unknown setting",
    ),
    yes(
        Qwen,
        OUTPUT_STYLE,
        NativeForm::Promoted(PromotedForm::NamedText {
            target: set(QwenSettings, "general.outputStyle"),
            names: &[("explanatory", "Explanatory"), ("learning", "Learning")],
            custom: false,
        }),
    ),
    no(Goose, OUTPUT_STYLE, "Goose has no output style"),
    // ------------------------------------------------------------ output-styles
    yes(
        Claude,
        OUTPUT_STYLES,
        NativeForm::Promoted(PromotedForm::OutputStyleFiles),
    ),
    no(Codex, OUTPUT_STYLES, "Codex has no output styles"),
    no(Gemini, OUTPUT_STYLES, "Gemini CLI has no output styles"),
    no(Copilot, OUTPUT_STYLES, "Copilot CLI has no output styles"),
    no(CursorCli, OUTPUT_STYLES, "Cursor CLI has no output styles"),
    no(Opencode, OUTPUT_STYLES, "OpenCode has no output styles"),
    no(Grok, OUTPUT_STYLES, "Grok Build has no output styles"),
    no(Muse, OUTPUT_STYLES, "Muse has no output styles"),
    no(Amp, OUTPUT_STYLES, "Amp has no output styles"),
    no(
        MinimaxCode,
        OUTPUT_STYLES,
        "no MiniMax Code output style was found",
    ),
    no(
        AntiGravity,
        OUTPUT_STYLES,
        "Antigravity CLI has no output styles",
    ),
    unv(
        Qwen,
        OUTPUT_STYLES,
        "documentation: Qwen Code's custom output styles are unverified",
    ),
    no(Goose, OUTPUT_STYLES, "Goose has no output styles"),
    // ------------------------------------------------ context.read-other-agents
    no(
        Claude,
        READ_OTHER_AGENTS,
        "Claude Code reads no other agent's files to switch off",
    ),
    no(
        Codex,
        READ_OTHER_AGENTS,
        "Codex has no switch for other agents' files",
    ),
    no(
        Gemini,
        READ_OTHER_AGENTS,
        "Gemini CLI has no switch for other agents' files",
    ),
    no(
        Copilot,
        READ_OTHER_AGENTS,
        "Copilot CLI reads `.claude/` unconditionally",
    ),
    no(
        CursorCli,
        READ_OTHER_AGENTS,
        "Cursor CLI reads `.claude/` unconditionally",
    ),
    yes(
        Opencode,
        READ_OTHER_AGENTS,
        off_only!(w(Target::Env("OPENCODE_DISABLE_CLAUDE_CODE"), Str("1"))),
    ),
    yes(
        Grok,
        READ_OTHER_AGENTS,
        off_only!(
            w(set(GrokConfig, "compat.claude.skills"), Bool(false)),
            w(set(GrokConfig, "compat.claude.rules"), Bool(false)),
            w(set(GrokConfig, "compat.claude.agents"), Bool(false)),
            w(set(GrokConfig, "compat.claude.mcps"), Bool(false)),
            w(set(GrokConfig, "compat.claude.hooks"), Bool(false)),
            w(set(GrokConfig, "compat.cursor.skills"), Bool(false)),
            w(set(GrokConfig, "compat.cursor.rules"), Bool(false)),
            w(set(GrokConfig, "compat.cursor.agents"), Bool(false)),
            w(set(GrokConfig, "compat.cursor.mcps"), Bool(false)),
            w(set(GrokConfig, "compat.cursor.hooks"), Bool(false)),
        ),
    ),
    yes(
        Muse,
        READ_OTHER_AGENTS,
        NativeForm::Session(SessionForm::Switch {
            on: Some(&[
                Write {
                    target: cfg("context.foreign_personal_rules"),
                    value: Bool(true),
                },
                Write {
                    target: cfg("context.foreign_personal_skills"),
                    value: Bool(true),
                },
            ]),
            off: Some(&[
                Write {
                    target: cfg("context.foreign_personal_rules"),
                    value: Bool(false),
                },
                Write {
                    target: cfg("context.foreign_personal_skills"),
                    value: Bool(false),
                },
            ]),
        }),
    ),
    part(
        Amp,
        READ_OTHER_AGENTS,
        "skills only: `amp.skills.disableClaudeCodeSkills` leaves other agents' instructions",
        off_only!(w(
            set(AmpSettings, "amp.skills.disableClaudeCodeSkills"),
            Bool(true)
        )),
    ),
    no(
        MinimaxCode,
        READ_OTHER_AGENTS,
        "MiniMax Code reads `.claude/` unconditionally",
    ),
    no(
        AntiGravity,
        READ_OTHER_AGENTS,
        "Antigravity CLI has no switch for other agents' files",
    ),
    no(
        Qwen,
        READ_OTHER_AGENTS,
        "Qwen Code reads `.claude/` unconditionally (documentation)",
    ),
    no(
        Goose,
        READ_OTHER_AGENTS,
        "Goose reads `.claude/` unconditionally",
    ),
    // ----------------------------------------------------------- disabled-tools
    yes(
        Claude,
        DISABLED_TOOLS,
        remove_tools(
            Target::Flag("--disallowedTools"),
            ListStyle::CommaJoined,
            "",
        ),
    ),
    part(Codex, DISABLED_TOOLS, OFFERED_REFUSED, deny_fallback()),
    yes(
        Gemini,
        DISABLED_TOOLS,
        remove_tools(
            set(GeminiSystemSettings, "tools.exclude"),
            ListStyle::Array,
            "",
        ),
    ),
    yes(
        Copilot,
        DISABLED_TOOLS,
        remove_tools(Target::Flag("--excluded-tools"), ListStyle::Repeated, ""),
    ),
    part(CursorCli, DISABLED_TOOLS, OFFERED_REFUSED, deny_fallback()),
    part(
        Opencode,
        DISABLED_TOOLS,
        "offered, refused: `permission.<tool> = \"deny\"` from SAC-M6's emitter refuses the \
         tool's calls (its `tools.<name> = false` removal is deprecated)",
        deny_fallback(),
    ),
    yes(
        Grok,
        DISABLED_TOOLS,
        remove_tools(
            Target::Flag("--disallowed-tools"),
            ListStyle::CommaJoined,
            "",
        ),
    ),
    part(Muse, DISABLED_TOOLS, OFFERED_REFUSED, deny_fallback()),
    yes(
        Amp,
        DISABLED_TOOLS,
        remove_tools(
            set(AmpSettings, "amp.tools.disable"),
            ListStyle::Array,
            "builtin:",
        ),
    ),
    unv(
        MinimaxCode,
        DISABLED_TOOLS,
        "`agents.default.tools` is an allow-list, checked only after login",
    ),
    no(
        AntiGravity,
        DISABLED_TOOLS,
        "`disabledTools` is an unknown setting",
    ),
    part(Qwen, DISABLED_TOOLS, OFFERED_REFUSED, deny_fallback()),
    part(Goose, DISABLED_TOOLS, OFFERED_REFUSED, deny_fallback()),
    // ------------------------------------------------------ subagent-delegation
    yes(
        Claude,
        SUBAGENT_DELEGATION,
        tool_switch(ToolRef::Neutral("subagent")),
    ),
    yes(
        Codex,
        SUBAGENT_DELEGATION,
        boolean!(cfg("features.multi_agent")),
    ),
    yes(
        Gemini,
        SUBAGENT_DELEGATION,
        boolean!(set(GeminiSystemSettings, "experimental.enableAgents")),
    ),
    part(
        Copilot,
        SUBAGENT_DELEGATION,
        "no master switch: `false` removes the `task` tool",
        tool_switch(ToolRef::Neutral("subagent")),
    ),
    no(
        CursorCli,
        SUBAGENT_DELEGATION,
        "Cursor CLI has no subagent switch or removable tool",
    ),
    part(
        Opencode,
        SUBAGENT_DELEGATION,
        "offered, refused: `permission.task = \"deny\"`",
        tool_switch(ToolRef::Neutral("subagent")),
    ),
    yes(
        Grok,
        SUBAGENT_DELEGATION,
        off_only!(w(Target::BareFlag("--no-subagents"), Bool(true))),
    ),
    yes(
        Muse,
        SUBAGENT_DELEGATION,
        two_values!(cfg("run.subagent_delegation_mode"), Str("auto"), Str("off")),
    ),
    no(
        Amp,
        SUBAGENT_DELEGATION,
        "Amp's subagent tool name is not recorded",
    ),
    unv(
        MinimaxCode,
        SUBAGENT_DELEGATION,
        "`agents.default.features.delegation` is read from the bundle only",
    ),
    no(
        AntiGravity,
        SUBAGENT_DELEGATION,
        "`subagents` is an unknown setting",
    ),
    part(
        Qwen,
        SUBAGENT_DELEGATION,
        OFFERED_REFUSED,
        tool_switch(ToolRef::Neutral("subagent")),
    ),
    no(Goose, SUBAGENT_DELEGATION, "Goose has no subagent switch"),
    // --------------------------------------------------------------- web-search
    yes(
        Claude,
        WEB_SEARCH,
        tool_switch(ToolRef::Neutral("web-search")),
    ),
    yes(
        Codex,
        WEB_SEARCH,
        two_values!(cfg("web_search"), Str("live"), Str("disabled")),
    ),
    yes(
        Gemini,
        WEB_SEARCH,
        tool_switch(ToolRef::Neutral("web-search")),
    ),
    no(
        Copilot,
        WEB_SEARCH,
        "Copilot CLI's web search tool name is not recorded",
    ),
    no(
        CursorCli,
        WEB_SEARCH,
        "Cursor CLI's `autoAcceptWebSearch` is an approval, not a switch",
    ),
    part(
        Opencode,
        WEB_SEARCH,
        "offered, refused: `permission.websearch = \"deny\"`",
        tool_switch(ToolRef::Neutral("web-search")),
    ),
    yes(
        Grok,
        WEB_SEARCH,
        inverted!(set(GrokConfig, "disable_web_search")),
    ),
    yes(
        Muse,
        WEB_SEARCH,
        two_values!(cfg("tools.web_search.mode"), Str("client"), Str("off")),
    ),
    yes(Amp, WEB_SEARCH, tool_switch(ToolRef::Neutral("web-search"))),
    unv(
        MinimaxCode,
        WEB_SEARCH,
        "`agents.default.features.webSearch` is read from the bundle only",
    ),
    no(AntiGravity, WEB_SEARCH, "`webSearch` is an unknown setting"),
    no(Qwen, WEB_SEARCH, "Qwen Code has no web search tool"),
    no(Goose, WEB_SEARCH, "Goose has no web search switch"),
    // ---------------------------------------------------------------- web-fetch
    yes(
        Claude,
        WEB_FETCH,
        tool_switch(ToolRef::Neutral("web-fetch")),
    ),
    no(Codex, WEB_FETCH, "Codex 0.167.1 has no web fetch tool"),
    yes(
        Gemini,
        WEB_FETCH,
        tool_switch(ToolRef::Neutral("web-fetch")),
    ),
    yes(
        Copilot,
        WEB_FETCH,
        tool_switch(ToolRef::Neutral("web-fetch")),
    ),
    no(
        CursorCli,
        WEB_FETCH,
        "Cursor CLI's `webFetchDomainAllowlist` is an approval, not a switch",
    ),
    part(
        Opencode,
        WEB_FETCH,
        "offered, refused: `permission.webfetch = \"deny\"`",
        tool_switch(ToolRef::Neutral("web-fetch")),
    ),
    yes(
        Grok,
        WEB_FETCH,
        boolean!(set(GrokConfig, "features.web_fetch")),
    ),
    yes(Muse, WEB_FETCH, boolean!(cfg("tools.web_fetch.enabled"))),
    yes(Amp, WEB_FETCH, tool_switch(ToolRef::Neutral("web-fetch"))),
    no(
        MinimaxCode,
        WEB_FETCH,
        "no MiniMax Code web fetch switch was found",
    ),
    no(
        AntiGravity,
        WEB_FETCH,
        "Antigravity CLI has no web fetch switch",
    ),
    part(
        Qwen,
        WEB_FETCH,
        OFFERED_REFUSED,
        tool_switch(ToolRef::Neutral("web-fetch")),
    ),
    no(Goose, WEB_FETCH, "Goose has no web fetch switch"),
    // -------------------------------------------------------------------- shell
    part(
        Claude,
        SHELL,
        "`CLAUDE_CODE_SHELL` takes a bash or zsh path only; another shell falls back to detection",
        NativeForm::Promoted(PromotedForm::ShellPath {
            target: Target::Env("CLAUDE_CODE_SHELL"),
            families: &["bash", "zsh"],
        }),
    ),
    no(Codex, SHELL, "Codex has no shell setting"),
    no(Gemini, SHELL, "Gemini CLI has no shell setting"),
    no(
        Copilot,
        SHELL,
        "`shell` is an unknown Copilot CLI settings key",
    ),
    no(CursorCli, SHELL, "Cursor CLI has no shell setting"),
    yes(
        Opencode,
        SHELL,
        NativeForm::Promoted(PromotedForm::ShellPath {
            target: set(OpenCodeConfig, "shell"),
            families: &[],
        }),
    ),
    no(Grok, SHELL, "Grok Build has no shell setting"),
    no(Muse, SHELL, "Muse has no shell setting"),
    no(Amp, SHELL, "Amp has no shell setting"),
    no(
        MinimaxCode,
        SHELL,
        "no MiniMax Code shell setting was found",
    ),
    no(AntiGravity, SHELL, "`shell` is an unknown setting"),
    no(
        Qwen,
        SHELL,
        "Qwen Code has no shell setting (documentation)",
    ),
    yes(
        Goose,
        SHELL,
        NativeForm::Promoted(PromotedForm::ShellPath {
            target: Target::Env("GOOSE_SHELL"),
            families: &[],
        }),
    ),
    // ------------------------------------------------------- shell-timeout-secs
    yes(
        Claude,
        SHELL_TIMEOUT_SECS,
        number(Target::Env("BASH_DEFAULT_TIMEOUT_MS"), NumberForm::Millis),
    ),
    no(
        Codex,
        SHELL_TIMEOUT_SECS,
        "Codex has no shell timeout setting",
    ),
    unv(
        Gemini,
        SHELL_TIMEOUT_SECS,
        "`tools.shell.inactivityTimeout` counts seconds without output, not a call's total time",
    ),
    no(
        Copilot,
        SHELL_TIMEOUT_SECS,
        "Copilot CLI has no shell timeout setting",
    ),
    no(
        CursorCli,
        SHELL_TIMEOUT_SECS,
        "Cursor CLI has no shell timeout setting",
    ),
    no(
        Opencode,
        SHELL_TIMEOUT_SECS,
        "OpenCode has no shell timeout setting",
    ),
    yes(
        Grok,
        SHELL_TIMEOUT_SECS,
        number(
            set(GrokConfig, "toolset.bash.timeout_secs"),
            NumberForm::Integer,
        ),
    ),
    no(
        Muse,
        SHELL_TIMEOUT_SECS,
        "`shell.timeout_ms` is an unknown Muse setting",
    ),
    no(Amp, SHELL_TIMEOUT_SECS, "Amp has no shell timeout setting"),
    no(
        MinimaxCode,
        SHELL_TIMEOUT_SECS,
        "no MiniMax Code shell timeout setting was found",
    ),
    no(
        AntiGravity,
        SHELL_TIMEOUT_SECS,
        "Antigravity CLI has no shell timeout setting",
    ),
    unv(
        Qwen,
        SHELL_TIMEOUT_SECS,
        "documentation: `tools.shell.defaultTimeoutMs`, unverified",
    ),
    no(
        Goose,
        SHELL_TIMEOUT_SECS,
        "Goose has no shell timeout setting",
    ),
    // --------------------------------------------------------- tool-environment
    no(
        Claude,
        TOOL_ENVIRONMENT,
        "Claude Code has no tool-environment policy (`CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` only \
         strips credentials)",
    ),
    yes(
        Codex,
        TOOL_ENVIRONMENT,
        NativeForm::Promoted(PromotedForm::ToolEnvironment {
            inherit: Some(cfg("shell_environment_policy.inherit")),
            exclude: cfg("shell_environment_policy.exclude"),
            style: ListStyle::Array,
            exact_names: false,
            enable: &[],
        }),
    ),
    part(
        Gemini,
        TOOL_ENVIRONMENT,
        "exclude only, by exact name: `security.environmentVariableRedaction.blocked` (`inherit` \
         and globs have no form)",
        NativeForm::Promoted(PromotedForm::ToolEnvironment {
            inherit: None,
            exclude: set(
                GeminiSystemSettings,
                "security.environmentVariableRedaction.blocked",
            ),
            style: ListStyle::Array,
            exact_names: true,
            enable: &[Write {
                target: set(
                    GeminiSystemSettings,
                    "security.environmentVariableRedaction.enabled",
                ),
                value: Bool(true),
            }],
        }),
    ),
    part(
        Copilot,
        TOOL_ENVIRONMENT,
        "exclude only, by exact name: `--secret-env-vars` (`inherit` and globs have no form)",
        NativeForm::Promoted(PromotedForm::ToolEnvironment {
            inherit: None,
            exclude: Target::Flag("--secret-env-vars"),
            style: ListStyle::CommaJoined,
            exact_names: true,
            enable: &[],
        }),
    ),
    no(
        CursorCli,
        TOOL_ENVIRONMENT,
        "Cursor CLI has no tool-environment policy",
    ),
    no(
        Opencode,
        TOOL_ENVIRONMENT,
        "OpenCode has no tool-environment policy",
    ),
    yes(
        Grok,
        TOOL_ENVIRONMENT,
        NativeForm::Promoted(PromotedForm::ToolEnvironment {
            inherit: Some(set(GrokConfig, "shell_environment_policy.inherit")),
            exclude: set(GrokConfig, "shell_environment_policy.exclude"),
            style: ListStyle::Array,
            exact_names: false,
            enable: &[],
        }),
    ),
    no(
        Muse,
        TOOL_ENVIRONMENT,
        "Muse has no tool-environment policy",
    ),
    no(Amp, TOOL_ENVIRONMENT, "Amp has no tool-environment policy"),
    no(
        MinimaxCode,
        TOOL_ENVIRONMENT,
        "no MiniMax Code tool-environment policy was found",
    ),
    no(
        AntiGravity,
        TOOL_ENVIRONMENT,
        "Antigravity CLI has no tool-environment policy",
    ),
    unv(
        Qwen,
        TOOL_ENVIRONMENT,
        "documentation names `advanced.excludedEnvVars`, which in Gemini CLI (Qwen Code's \
         upstream) filters only a project `.env` file",
    ),
    no(
        Goose,
        TOOL_ENVIRONMENT,
        "Goose has no tool-environment policy",
    ),
    // --------------------------------------------------- additional-directories
    yes(
        Claude,
        ADDITIONAL_DIRECTORIES,
        list(
            set(ClaudeSettings, "permissions.additionalDirectories"),
            ListStyle::Array,
        ),
    ),
    yes(
        Codex,
        ADDITIONAL_DIRECTORIES,
        list(Target::Flag("--add-dir"), ListStyle::Repeated),
    ),
    yes(
        Gemini,
        ADDITIONAL_DIRECTORIES,
        list(
            set(GeminiSystemSettings, "context.includeDirectories"),
            ListStyle::Array,
        ),
    ),
    yes(
        Copilot,
        ADDITIONAL_DIRECTORIES,
        list(Target::Flag("--add-dir"), ListStyle::Repeated),
    ),
    yes(
        CursorCli,
        ADDITIONAL_DIRECTORIES,
        list(Target::Flag("--add-dir"), ListStyle::Repeated),
    ),
    no(
        Opencode,
        ADDITIONAL_DIRECTORIES,
        "OpenCode has no additional-directory setting",
    ),
    yes(
        Grok,
        ADDITIONAL_DIRECTORIES,
        list(Target::Flag("--add-dir"), ListStyle::Repeated),
    ),
    no(
        Muse,
        ADDITIONAL_DIRECTORIES,
        "Muse has no additional-directory setting",
    ),
    no(
        Amp,
        ADDITIONAL_DIRECTORIES,
        "Amp has no additional-directory setting",
    ),
    no(
        MinimaxCode,
        ADDITIONAL_DIRECTORIES,
        "MiniMax Code adds directories only with `/add-dir` and ACP `additionalDirectories`; it \
         has no launch flag",
    ),
    yes(
        AntiGravity,
        ADDITIONAL_DIRECTORIES,
        list(Target::Flag("--add-dir"), ListStyle::Repeated),
    ),
    yes(
        Qwen,
        ADDITIONAL_DIRECTORIES,
        list(
            set(QwenSettings, "context.includeDirectories"),
            ListStyle::Array,
        ),
    ),
    no(
        Goose,
        ADDITIONAL_DIRECTORIES,
        "Goose has no additional-directory setting",
    ),
    // -------------------------------------------------- dangerous-command-guard
    no(
        Claude,
        DANGEROUS_COMMAND_GUARD,
        "Claude Code has no destructive-command confirmation",
    ),
    no(
        Codex,
        DANGEROUS_COMMAND_GUARD,
        "Codex has no destructive-command confirmation",
    ),
    no(
        Gemini,
        DANGEROUS_COMMAND_GUARD,
        "Gemini CLI has no destructive-command confirmation",
    ),
    no(
        Copilot,
        DANGEROUS_COMMAND_GUARD,
        "Copilot CLI has no destructive-command confirmation",
    ),
    no(
        CursorCli,
        DANGEROUS_COMMAND_GUARD,
        "Cursor CLI has no destructive-command confirmation",
    ),
    no(
        Opencode,
        DANGEROUS_COMMAND_GUARD,
        "OpenCode has no destructive-command confirmation",
    ),
    no(
        Grok,
        DANGEROUS_COMMAND_GUARD,
        "Grok Build has no switch: always-approve approves its built-in list",
    ),
    no(
        Muse,
        DANGEROUS_COMMAND_GUARD,
        "Muse has no destructive-command confirmation",
    ),
    no(
        Amp,
        DANGEROUS_COMMAND_GUARD,
        "Amp has no destructive-command confirmation",
    ),
    no(
        MinimaxCode,
        DANGEROUS_COMMAND_GUARD,
        "no MiniMax Code destructive-command switch was found",
    ),
    no(
        AntiGravity,
        DANGEROUS_COMMAND_GUARD,
        "Antigravity CLI has no destructive-command confirmation",
    ),
    no(
        Qwen,
        DANGEROUS_COMMAND_GUARD,
        "Qwen Code has no destructive-command confirmation (documentation)",
    ),
    no(
        Goose,
        DANGEROUS_COMMAND_GUARD,
        "Goose's `SECURITY_PROMPT_ENABLED` is prompt-injection detection, not a destructive-command \
         confirmation",
    ),
    // ------------------------------------------------------------ agent-sandbox
    sandbox(Claude, Supported, SandboxShape::Claude, CLAUDE_SANDBOX),
    sandbox(Codex, Supported, SandboxShape::Codex, CODEX_SANDBOX),
    sandbox(
        Gemini,
        Partial(
            "Gemini CLI's sandbox (Docker or Podman on Linux) has no filesystem mode, denied paths or domain lists",
        ),
        SandboxShape::Gemini,
        GEMINI_SANDBOX,
    ),
    sandbox(Copilot, Supported, SandboxShape::Copilot, COPILOT_SANDBOX),
    sandbox(
        CursorCli,
        Partial(
            "Cursor CLI's sandbox has no denied paths, and its network access is the launcher's",
        ),
        SandboxShape::CursorCli,
        CURSOR_SANDBOX,
    ),
    no(
        Opencode,
        AGENT_SANDBOX,
        "OpenCode has no sandbox of its own",
    ),
    sandbox(Grok, Supported, SandboxShape::Grok, GROK_SANDBOX),
    sandbox(
        Muse,
        Partial("Muse's sandbox has no path settings or domain lists"),
        SandboxShape::Muse,
        MUSE_SANDBOX,
    ),
    no(Amp, AGENT_SANDBOX, "Amp has no sandbox of its own"),
    sandbox(
        MinimaxCode,
        Supported,
        SandboxShape::Minimax,
        MINIMAX_SANDBOX,
    ),
    sandbox(
        AntiGravity,
        Partial(
            "Antigravity's terminal sandbox paths and hosts are allow rules checked only after login",
        ),
        SandboxShape::Antigravity,
        AGY_SANDBOX,
    ),
    sandbox(
        Qwen,
        Partial("documentation: Qwen Code's sandbox has no path settings or domain lists"),
        SandboxShape::Qwen,
        QWEN_SANDBOX,
    ),
    no(
        Goose,
        AGENT_SANDBOX,
        "Goose has no sandbox of its own (only a Flatpak check)",
    ),
    // -------------------------------------------------------------- lsp.enabled
    no(
        Claude,
        LSP_ENABLED,
        "`ENABLE_LSP_TOOL` is listed, but how Claude Code reads it was not found",
    ),
    no(Codex, LSP_ENABLED, "Codex has no language-server support"),
    no(
        Gemini,
        LSP_ENABLED,
        "Gemini CLI has no language-server support",
    ),
    no(
        Copilot,
        LSP_ENABLED,
        "`lsp.enabled` is an unknown Copilot CLI settings key",
    ),
    no(
        CursorCli,
        LSP_ENABLED,
        "Cursor CLI's language servers are internal",
    ),
    yes(
        Opencode,
        LSP_ENABLED,
        off_only!(w(set(OpenCodeConfig, "lsp"), Bool(false))),
    ),
    part(
        Grok,
        LSP_ENABLED,
        "`[features] lsp_tools = false` hides the `lsp` tool only; diagnostics still run while \
         `lsp.json` exists",
        boolean!(set(GrokConfig, "features.lsp_tools")),
    ),
    no(
        Muse,
        LSP_ENABLED,
        "`lsp.enabled` is an unknown Muse setting",
    ),
    no(Amp, LSP_ENABLED, "Amp has no language-server support"),
    no(
        MinimaxCode,
        LSP_ENABLED,
        "MiniMax Code has no language-server support",
    ),
    no(AntiGravity, LSP_ENABLED, "`lsp` is an unknown setting"),
    yes(
        Qwen,
        LSP_ENABLED,
        boolean!(set(QwenSettings, "tools.lspEnabled")),
    ),
    no(Goose, LSP_ENABLED, "Goose has no language-server support"),
    // -------------------------------------------------------------- lsp.servers
    lsp(Claude, Supported, LspShape::Claude),
    no(Codex, LSP_SERVERS, "Codex has no language-server support"),
    no(
        Gemini,
        LSP_SERVERS,
        "Gemini CLI has no language-server support",
    ),
    lsp(
        Copilot,
        Partial("a server's `env` has no form in `lsp-config.json`"),
        LspShape::Copilot,
    ),
    no(
        CursorCli,
        LSP_SERVERS,
        "Cursor CLI's language servers are internal",
    ),
    lsp(Opencode, Supported, LspShape::OpenCode),
    ConfigFacetEntry {
        agent: Opencode,
        versions: OPENCODE_V2,
        key: LSP_SERVERS,
        support: Unsupported("OpenCode V2 accepts `lsp` and runs nothing"),
        native_form: None,
        features: &[],
        known_paths: NO_PATHS,
        basis: Basis::Documented {
            source: "docs/research/Agent-Configuration-Survey-2026-12/Cursor-OpenCode-Amp-Goose-Crush.md (OpenCode V2 keys)",
            date: "2026-12-04",
        },
    },
    lsp(Grok, Supported, LspShape::Grok),
    no(Muse, LSP_SERVERS, "Muse has no language-server support"),
    no(Amp, LSP_SERVERS, "Amp has no language-server support"),
    no(
        MinimaxCode,
        LSP_SERVERS,
        "MiniMax Code has no language-server support",
    ),
    no(AntiGravity, LSP_SERVERS, "`lsp` is an unknown setting"),
    lsp(Qwen, Supported, LspShape::Qwen),
    no(Goose, LSP_SERVERS, "Goose has no language-server support"),
    // ------------------------------------------------------------- ui.vim-mode
    yes(
        Claude,
        UI_VIM_MODE,
        two_values!(set(ClaudeSettings, "editorMode"), Str("vim"), Str("normal")),
    ),
    yes(Codex, UI_VIM_MODE, boolean!(cfg("tui.vim_mode_default"))),
    yes(
        Gemini,
        UI_VIM_MODE,
        boolean!(set(GeminiSystemSettings, "general.vimMode")),
    ),
    yes(
        Copilot,
        UI_VIM_MODE,
        two_values!(
            set(CopilotSettings, "editorMode"),
            Str("vim"),
            Str("normal")
        ),
    ),
    yes(
        CursorCli,
        UI_VIM_MODE,
        boolean!(set(CursorCliConfig, "editor.vimMode")),
    ),
    no(Opencode, UI_VIM_MODE, "OpenCode has no vim mode"),
    part(
        Grok,
        UI_VIM_MODE,
        "`[keys] vim = \"all\"` (prompt editing) is experimental",
        two_values!(set(GrokConfig, "keys.vim"), Str("all"), Str("off")),
    ),
    yes(
        Muse,
        UI_VIM_MODE,
        two_values!(cfg("tui.editor_mode"), Str("vim"), Str("normal")),
    ),
    no(
        Amp,
        UI_VIM_MODE,
        "this Amp has no vim mode (`amp.terminal.vimMode` does not exist)",
    ),
    no(
        MinimaxCode,
        UI_VIM_MODE,
        "no MiniMax Code vim mode was found",
    ),
    yes(
        AntiGravity,
        UI_VIM_MODE,
        two_values!(set(AgySettings, "editorMode"), Str("vim"), Str("default")),
    ),
    yes(
        Qwen,
        UI_VIM_MODE,
        boolean!(set(QwenSettings, "general.vimMode")),
    ),
    no(Goose, UI_VIM_MODE, "Goose has no vim mode"),
    // ---------------------------------------------------------------- ui.editor
    no(
        Claude,
        UI_EDITOR,
        "Claude Code has no external-editor setting",
    ),
    no(Codex, UI_EDITOR, "Codex has no external-editor setting"),
    unv(
        Gemini,
        UI_EDITOR,
        "`general.preferredEditor` takes Gemini CLI's named editors only, and their names were \
         not recorded",
    ),
    no(
        Copilot,
        UI_EDITOR,
        "Copilot CLI has no external-editor setting",
    ),
    no(
        CursorCli,
        UI_EDITOR,
        "Cursor CLI has no external-editor setting",
    ),
    no(
        Opencode,
        UI_EDITOR,
        "OpenCode has no external-editor setting",
    ),
    no(Grok, UI_EDITOR, "Grok Build has no external-editor setting"),
    no(Muse, UI_EDITOR, "Muse has no external-editor setting"),
    no(Amp, UI_EDITOR, "Amp has no external-editor setting"),
    no(
        MinimaxCode,
        UI_EDITOR,
        "no MiniMax Code editor setting was found",
    ),
    part(
        AntiGravity,
        UI_EDITOR,
        "`editor` takes one string: the argv is joined into one command",
        NativeForm::Promoted(PromotedForm::JoinedArgv(set(AgySettings, "editor"))),
    ),
    unv(
        Qwen,
        UI_EDITOR,
        "documentation: `general.preferredEditor` takes named editors only, not recorded",
    ),
    yes(
        Goose,
        UI_EDITOR,
        NativeForm::Promoted(PromotedForm::JoinedArgv(Target::Env("GOOSE_PROMPT_EDITOR"))),
    ),
    // ---------------------------------------------------------------- ui.screen
    yes(
        Claude,
        UI_SCREEN,
        choice!(
            (
                "inline",
                Some(&[w(set(ClaudeSettings, "tui"), Str("default"))])
            ),
            (
                "fullscreen",
                Some(&[w(set(ClaudeSettings, "tui"), Str("fullscreen"))])
            ),
        ),
    ),
    entry(
        Codex,
        UI_SCREEN,
        Partial(LAUNCHER_OWNED),
        Some(choice!(("inline", Some(&[])), ("fullscreen", None))),
        &[("fullscreen", Unsupported(LAUNCHER_OWNED))],
    ),
    yes(
        Gemini,
        UI_SCREEN,
        choice!(
            (
                "inline",
                Some(&[w(
                    set(GeminiSystemSettings, "ui.useAlternateBuffer"),
                    Bool(false)
                )])
            ),
            (
                "fullscreen",
                Some(&[w(
                    set(GeminiSystemSettings, "ui.useAlternateBuffer"),
                    Bool(true)
                )])
            ),
        ),
    ),
    no(
        Copilot,
        UI_SCREEN,
        "`alternateScreen` is an unknown Copilot CLI settings key",
    ),
    no(CursorCli, UI_SCREEN, "Cursor CLI has no screen setting"),
    no(Opencode, UI_SCREEN, "OpenCode has no screen setting"),
    entry(
        Grok,
        UI_SCREEN,
        Partial(LAUNCHER_OWNED),
        Some(choice!(("inline", None), ("fullscreen", None))),
        &[
            ("fullscreen", Unsupported(LAUNCHER_OWNED)),
            (
                "inline",
                Unverified("the values of `[ui] screen_mode` were not recorded"),
            ),
        ],
    ),
    yes(
        Muse,
        UI_SCREEN,
        choice!(
            ("inline", Some(&[w(cfg("tui.screen_mode"), Str("inline"))])),
            (
                "fullscreen",
                Some(&[w(cfg("tui.screen_mode"), Str("alt_screen"))])
            ),
        ),
    ),
    no(Amp, UI_SCREEN, "Amp has no screen setting"),
    yes(
        MinimaxCode,
        UI_SCREEN,
        choice!(
            (
                "inline",
                Some(&[w(Target::Flag("--tui-mode"), Str("regular"))])
            ),
            (
                "fullscreen",
                Some(&[w(Target::Flag("--tui-mode"), Str("fullscreen"))])
            ),
        ),
    ),
    yes(
        AntiGravity,
        UI_SCREEN,
        choice!(
            (
                "inline",
                Some(&[w(set(AgySettings, "altScreenMode"), Str("never"))])
            ),
            (
                "fullscreen",
                Some(&[w(set(AgySettings, "altScreenMode"), Str("always"))])
            ),
        ),
    ),
    no(
        Qwen,
        UI_SCREEN,
        "Qwen Code has no screen setting (documentation)",
    ),
    no(Goose, UI_SCREEN, "Goose has no screen setting"),
    // --------------------------------------------------------- ui.show-thinking
    yes(
        Claude,
        UI_SHOW_THINKING,
        boolean!(set(ClaudeSettings, "showThinkingSummaries")),
    ),
    yes(
        Codex,
        UI_SHOW_THINKING,
        inverted!(cfg("hide_agent_reasoning")),
    ),
    yes(
        Gemini,
        UI_SHOW_THINKING,
        two_values!(
            set(GeminiSystemSettings, "ui.inlineThinkingMode"),
            Str("full"),
            Str("off")
        ),
    ),
    yes(
        Copilot,
        UI_SHOW_THINKING,
        boolean!(set(CopilotSettings, "showReasoning")),
    ),
    yes(
        CursorCli,
        UI_SHOW_THINKING,
        boolean!(set(CursorCliConfig, "display.showThinkingBlocks")),
    ),
    no(
        Opencode,
        UI_SHOW_THINKING,
        "OpenCode has no thinking display setting",
    ),
    yes(
        Grok,
        UI_SHOW_THINKING,
        boolean!(set(GrokConfig, "ui.show_thinking_blocks")),
    ),
    yes(
        Muse,
        UI_SHOW_THINKING,
        boolean!(cfg("tui.reasoning_summaries")),
    ),
    part(
        Amp,
        UI_SHOW_THINKING,
        "one switch for thinking and tool-call details (`amp.terminal.detailsExpandedByDefault`)",
        boolean!(set(AmpSettings, "amp.terminal.detailsExpandedByDefault")),
    ),
    no(
        MinimaxCode,
        UI_SHOW_THINKING,
        "no MiniMax Code thinking display setting was found",
    ),
    no(
        AntiGravity,
        UI_SHOW_THINKING,
        "Antigravity CLI has no thinking display setting",
    ),
    no(
        Qwen,
        UI_SHOW_THINKING,
        "Qwen Code has no thinking display setting (documentation)",
    ),
    yes(
        Goose,
        UI_SHOW_THINKING,
        two_values!(
            Target::Env("GOOSE_CLI_SHOW_THINKING"),
            Str("true"),
            Str("false")
        ),
    ),
    // ----------------------------------------------------- ui.transcript-detail
    yes(
        Claude,
        UI_TRANSCRIPT_DETAIL,
        choice!(
            (
                "low",
                Some(&[w(set(ClaudeSettings, "viewMode"), Str("focus"))])
            ),
            (
                "medium",
                Some(&[w(set(ClaudeSettings, "viewMode"), Str("default"))])
            ),
            (
                "high",
                Some(&[w(set(ClaudeSettings, "viewMode"), Str("verbose"))])
            ),
        ),
    ),
    part(
        Codex,
        UI_TRANSCRIPT_DETAIL,
        "two levels, in the full-screen transcript only (`tui.collapse_turn_details`)",
        choice!(
            (
                "low",
                Some(&[w(cfg("tui.collapse_turn_details"), Bool(true))])
            ),
            (
                "medium",
                Some(&[w(cfg("tui.collapse_turn_details"), Bool(true))])
            ),
            (
                "high",
                Some(&[w(cfg("tui.collapse_turn_details"), Bool(false))])
            ),
        ),
    ),
    no(
        Gemini,
        UI_TRANSCRIPT_DETAIL,
        "Gemini CLI has no transcript detail setting",
    ),
    part(
        Copilot,
        UI_TRANSCRIPT_DETAIL,
        "two levels: `transcriptView` is `default` or `concise`",
        choice!(
            (
                "low",
                Some(&[w(set(CopilotSettings, "transcriptView"), Str("concise"))])
            ),
            (
                "medium",
                Some(&[w(set(CopilotSettings, "transcriptView"), Str("default"))])
            ),
            (
                "high",
                Some(&[w(set(CopilotSettings, "transcriptView"), Str("default"))])
            ),
        ),
    ),
    no(
        CursorCli,
        UI_TRANSCRIPT_DETAIL,
        "Cursor CLI has no transcript detail setting",
    ),
    no(
        Opencode,
        UI_TRANSCRIPT_DETAIL,
        "OpenCode has no transcript detail setting",
    ),
    yes(
        Grok,
        UI_TRANSCRIPT_DETAIL,
        choice!(
            (
                "low",
                Some(&[w(
                    set(GrokConfig, "ui.tool_call_density"),
                    Str("compact-all-grouped")
                )])
            ),
            (
                "medium",
                Some(&[w(
                    set(GrokConfig, "ui.tool_call_density"),
                    Str("compact-grouped")
                )])
            ),
            (
                "high",
                Some(&[w(set(GrokConfig, "ui.tool_call_density"), Str("detailed"))])
            ),
        ),
    ),
    yes(
        Muse,
        UI_TRANSCRIPT_DETAIL,
        choice!(
            ("low", Some(&[w(cfg("tui.verbose_output"), Str("less"))])),
            (
                "medium",
                Some(&[w(cfg("tui.verbose_output"), Str("edits"))])
            ),
            ("high", Some(&[w(cfg("tui.verbose_output"), Str("more"))])),
        ),
    ),
    part(
        Amp,
        UI_TRANSCRIPT_DETAIL,
        "two levels, one switch with thinking (`amp.terminal.detailsExpandedByDefault`)",
        choice!(
            (
                "low",
                Some(&[w(
                    set(AmpSettings, "amp.terminal.detailsExpandedByDefault"),
                    Bool(false)
                )])
            ),
            (
                "medium",
                Some(&[w(
                    set(AmpSettings, "amp.terminal.detailsExpandedByDefault"),
                    Bool(false)
                )])
            ),
            (
                "high",
                Some(&[w(
                    set(AmpSettings, "amp.terminal.detailsExpandedByDefault"),
                    Bool(true)
                )])
            ),
        ),
    ),
    no(
        MinimaxCode,
        UI_TRANSCRIPT_DETAIL,
        "no MiniMax Code transcript detail setting was found",
    ),
    yes(
        AntiGravity,
        UI_TRANSCRIPT_DETAIL,
        choice!(
            ("low", Some(&[w(set(AgySettings, "verbosity"), Str("low"))])),
            (
                "medium",
                Some(&[w(set(AgySettings, "verbosity"), Str("medium"))])
            ),
            (
                "high",
                Some(&[w(set(AgySettings, "verbosity"), Str("high"))])
            ),
        ),
    ),
    no(
        Qwen,
        UI_TRANSCRIPT_DETAIL,
        "Qwen Code has no transcript detail setting (documentation)",
    ),
    part(
        Goose,
        UI_TRANSCRIPT_DETAIL,
        "two levels: `GOOSE_SHOW_FULL_OUTPUT` shows everything or the default",
        choice!(
            ("low", Some(&[])),
            ("medium", Some(&[])),
            (
                "high",
                Some(&[w(Target::Env("GOOSE_SHOW_FULL_OUTPUT"), Str("true"))])
            ),
        ),
    ),
    // ------------------------------------------------------------ ui.show-costs
    no(
        Claude,
        UI_SHOW_COSTS,
        "Claude Code has no cost display setting",
    ),
    no(Codex, UI_SHOW_COSTS, "Codex has no cost display setting"),
    no(
        Gemini,
        UI_SHOW_COSTS,
        "Gemini CLI has no cost display setting",
    ),
    no(
        Copilot,
        UI_SHOW_COSTS,
        "`showCosts` is an unknown Copilot CLI settings key",
    ),
    no(
        CursorCli,
        UI_SHOW_COSTS,
        "Cursor CLI has no cost display setting",
    ),
    no(
        Opencode,
        UI_SHOW_COSTS,
        "OpenCode has no cost display setting",
    ),
    no(
        Grok,
        UI_SHOW_COSTS,
        "Grok Build has no cost display setting",
    ),
    no(Muse, UI_SHOW_COSTS, "Muse has no cost display setting"),
    yes(
        Amp,
        UI_SHOW_COSTS,
        boolean!(set(AmpSettings, "amp.showCosts")),
    ),
    no(
        MinimaxCode,
        UI_SHOW_COSTS,
        "no MiniMax Code cost display setting was found",
    ),
    no(
        AntiGravity,
        UI_SHOW_COSTS,
        "Antigravity CLI has no cost display setting",
    ),
    no(
        Qwen,
        UI_SHOW_COSTS,
        "Qwen Code has no cost display setting (documentation)",
    ),
    yes(
        Goose,
        UI_SHOW_COSTS,
        two_values!(
            Target::Env("GOOSE_CLI_SHOW_COST"),
            Str("true"),
            Str("false")
        ),
    ),
    // ------------------------------------------------------------------ ui.tips
    yes(
        Claude,
        UI_TIPS,
        boolean!(set(ClaudeSettings, "spinnerTipsEnabled")),
    ),
    yes(Codex, UI_TIPS, boolean!(cfg("tui.show_tooltips"))),
    yes(
        Gemini,
        UI_TIPS,
        inverted!(set(GeminiSystemSettings, "ui.hideTips")),
    ),
    yes(
        Copilot,
        UI_TIPS,
        boolean!(set(CopilotSettings, "showTipsOnStartup")),
    ),
    yes(CursorCli, UI_TIPS, boolean!(set(CursorCliConfig, "hints"))),
    no(Opencode, UI_TIPS, "OpenCode has no tips setting"),
    yes(Grok, UI_TIPS, boolean!(set(GrokConfig, "cli.show_tips"))),
    no(Muse, UI_TIPS, "Muse has no tips setting"),
    no(Amp, UI_TIPS, "Amp has no tips setting"),
    unv(
        MinimaxCode,
        UI_TIPS,
        "`showTips` lives in a TUI settings file read after login",
    ),
    yes(AntiGravity, UI_TIPS, boolean!(set(AgySettings, "showTips"))),
    yes(Qwen, UI_TIPS, inverted!(set(QwenSettings, "ui.hideTips"))),
    no(Goose, UI_TIPS, "Goose has no tips setting"),
    // ------------------------------------------- agents.<agent>.fallback-models
    yes(
        Claude,
        "agents.claude.fallback-models",
        list(set(ClaudeSettings, "fallbackModel"), ListStyle::Array),
    ),
    no(
        Codex,
        "agents.codex.fallback-models",
        "Codex has no fallback models",
    ),
    unv(
        Gemini,
        "agents.gemini.fallback-models",
        "`modelConfigs.modelChains` holds availability chains beside \
         `experimental.dynamicModelConfiguration`; whether it needs that flag was not established",
    ),
    no(
        Copilot,
        "agents.copilot.fallback-models",
        "`fallbackModel` is an unknown Copilot CLI settings key",
    ),
    no(
        CursorCli,
        "agents.cursor-cli.fallback-models",
        "Cursor CLI has no fallback models",
    ),
    no(
        Opencode,
        "agents.opencode.fallback-models",
        "OpenCode has no fallback models",
    ),
    no(
        Grok,
        "agents.grok.fallback-models",
        "Grok Build has no fallback models",
    ),
    no(
        Muse,
        "agents.muse.fallback-models",
        "`fallback_models` is an unknown Muse setting",
    ),
    no(
        Amp,
        "agents.amp.fallback-models",
        "Amp has no fallback models",
    ),
    no(
        MinimaxCode,
        "agents.minimax-code.fallback-models",
        "no MiniMax Code fallback models were found",
    ),
    no(
        AntiGravity,
        "agents.antigravity-cli.fallback-models",
        "`fallbackModel` is an unknown setting",
    ),
    yes(
        Qwen,
        "agents.qwen.fallback-models",
        list(set(QwenSettings, "modelFallbacks"), ListStyle::CommaJoined),
    ),
    no(
        Goose,
        "agents.goose.fallback-models",
        "Goose has no fallback models",
    ),
    unv(Cursor, "agents.cursor.fallback-models", GUI_CURSOR),
    unv(
        Antigravity,
        "agents.antigravity.fallback-models",
        GUI_ANTIGRAVITY,
    ),
    unv(Zcode, "agents.zcode.fallback-models", ZCODE_NOT_RUN),
    // ------------------------------------------- agents.<agent>.secondary-model
    unv(
        Claude,
        "agents.claude.secondary-model",
        "`ANTHROPIC_SMALL_FAST_MODEL` is read, but its role was not traced",
    ),
    no(
        Codex,
        "agents.codex.secondary-model",
        "Codex has no secondary model",
    ),
    no(
        Gemini,
        "agents.gemini.secondary-model",
        "Gemini CLI has no secondary model",
    ),
    no(
        Copilot,
        "agents.copilot.secondary-model",
        "`smallModel` is an unknown Copilot CLI settings key",
    ),
    part(
        CursorCli,
        "agents.cursor-cli.secondary-model",
        "the Explore subagent only (`subagentModels.explore`)",
        NativeForm::Promoted(PromotedForm::TextInObject {
            target: set(CursorCliConfig, "subagentModels.explore"),
            field: "modelId",
        }),
    ),
    yes(
        Opencode,
        "agents.opencode.secondary-model",
        text(set(OpenCodeConfig, "small_model")),
    ),
    part(
        Grok,
        "agents.grok.secondary-model",
        "session titles and summaries only (`[models] session_summary`)",
        text(set(GrokConfig, "models.session_summary")),
    ),
    no(
        Muse,
        "agents.muse.secondary-model",
        "`small_model` is an unknown Muse setting",
    ),
    no(
        Amp,
        "agents.amp.secondary-model",
        "Amp has no secondary model",
    ),
    unv(
        MinimaxCode,
        "agents.minimax-code.secondary-model",
        "`defaultLightModel` is checked only after login",
    ),
    no(
        AntiGravity,
        "agents.antigravity-cli.secondary-model",
        "Antigravity CLI has no secondary model",
    ),
    yes(
        Qwen,
        "agents.qwen.secondary-model",
        text(set(QwenSettings, "fastModel")),
    ),
    no(
        Goose,
        "agents.goose.secondary-model",
        "Goose has no secondary model",
    ),
    unv(Cursor, "agents.cursor.secondary-model", GUI_CURSOR),
    unv(
        Antigravity,
        "agents.antigravity.secondary-model",
        GUI_ANTIGRAVITY,
    ),
    unv(Zcode, "agents.zcode.secondary-model", ZCODE_NOT_RUN),
    // ---------------------------------------------------- agents.<agent>.keymap
    unv(
        Claude,
        "agents.claude.keymap",
        "`keybindings.json` holds an array whose entry shape was not read",
    ),
    yes(Codex, "agents.codex.keymap", table(cfg("tui.keymap"))),
    no(
        Gemini,
        "agents.gemini.keymap",
        "Gemini CLI has no key bindings setting",
    ),
    no(
        Copilot,
        "agents.copilot.keymap",
        "`keybindings` is an unknown Copilot CLI settings key",
    ),
    no(
        CursorCli,
        "agents.cursor-cli.keymap",
        "Cursor CLI has no key bindings setting",
    ),
    yes(
        Opencode,
        "agents.opencode.keymap",
        table(set(OpenCodeTui, "keybinds")),
    ),
    no(
        Grok,
        "agents.grok.keymap",
        "Grok Build has no key bindings setting",
    ),
    unv(
        Muse,
        "agents.muse.keymap",
        "`tui.keymap` accepts `{}`, but its entry shape was not established",
    ),
    yes(
        Amp,
        "agents.amp.keymap",
        table(set(AmpSettings, "amp.keymap")),
    ),
    unv(
        MinimaxCode,
        "agents.minimax-code.keymap",
        "the action names of `tui/keybindings.json` were not read",
    ),
    unv(
        AntiGravity,
        "agents.antigravity-cli.keymap",
        "the location of Antigravity's `keybindings.json` was not found",
    ),
    no(
        Qwen,
        "agents.qwen.keymap",
        "Qwen Code has no key bindings setting (documentation)",
    ),
    no(
        Goose,
        "agents.goose.keymap",
        "Goose has no key bindings setting",
    ),
    unv(Cursor, "agents.cursor.keymap", GUI_CURSOR),
    unv(Antigravity, "agents.antigravity.keymap", GUI_ANTIGRAVITY),
    unv(Zcode, "agents.zcode.keymap", ZCODE_NOT_RUN),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivering_records_have_a_form_and_sandbox_records_list_every_field() {
        for record in PROMOTED_FACETS.iter().chain(UNMEASURED_FACETS) {
            if record.support.delivers() {
                assert!(
                    record.native_form.is_some(),
                    "{:?} {} delivers with no form",
                    record.agent,
                    record.key
                );
            }
            if record.key == AGENT_SANDBOX && record.native_form.is_some() {
                for field in SANDBOX_FIELDS {
                    assert!(
                        record.features.iter().any(|(name, _)| *name == field),
                        "{:?} agent-sandbox lists `{field}`",
                        record.agent
                    );
                }
            }
        }
    }

    #[test]
    fn context_windows_resolve_by_model_then_default() {
        assert_eq!(
            model_context_window(
                AgentSoftware::Codex,
                Some("codex-cli 0.167.1"),
                Some("gpt-5.5")
            ),
            Some((272_000, false))
        );
        assert_eq!(
            model_context_window(AgentSoftware::Codex, Some("0.167.1"), Some("unknown")),
            None
        );
        assert_eq!(
            model_context_window(AgentSoftware::Claude, Some("2.1.322"), Some("opus[1m]")),
            Some((1_000_000, false))
        );
        assert_eq!(
            model_context_window(AgentSoftware::Claude, Some("2.1.322"), None),
            Some((200_000, true))
        );
        assert_eq!(
            model_context_window(AgentSoftware::Claude, Some("2.0.0"), None),
            None
        );
    }

    #[test]
    fn launch_mode_flags_are_recorded() {
        assert_eq!(
            flag_launch_mode(AgentSoftware::MinimaxCode, "--max-steps"),
            Some(FlagMode::NonInteractiveOnly)
        );
        assert_eq!(flag_launch_mode(AgentSoftware::Grok, "--max-turns"), None);
    }
}
