// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration facet's records of every key but `commands` and
//! `subagents` (`specs/Agent-Capability-Model.md` § Configuration Facet,
//! Records; those are [`super::config_facet::COMMAND_RECORDS`] and
//! [`super::config_facet::SUBAGENT_RECORDS`]).
//!
//! SAC-M10 seeded them on 2026-12-04 from the native-forms tables of
//! `specs/Shared-Agent-Configuration/` and the survey's measurements
//! (`docs/research/Agent-Configuration-Survey-2026-12/`). Each record names its
//! basis: `measured` where the survey or a milestone observed the installed
//! agent, `documented` where the table rests on the agent's documentation or
//! source. A cell the tables mark unverified, or do not fill, is
//! `unverified` with the reason.
//!
//! Version scopes. A record holds from the version its basis was read or
//! measured on ([`SEEDED_VERSIONS`]), so an older release, and a release whose
//! version is unknown, have no record and read `unverified`. Qwen Code (no
//! version in the survey), ZCode (never run: running it opens its desktop
//! application, so its launch has no version) and the two GUI launchers
//! (measured on macOS, SAC-M9) are `Any`. The `skills` and `mcp-servers`
//! records are the Extensions translator's facets of SAC-M0, scoped from the
//! version that table was verified on: the Extensions translator reads them
//! at that version (`ah_agents::extensions_translate::extension_piece_support`).
//!
//! A `supported` record with no native form is a value the agent needs
//! nothing for: an agent that already reads `AGENTS.md`, an agent that adds no
//! commit attribution, and `permissions.strict`, which Agent Harbor applies at
//! launch.
//!
//! The session settings SAC-M7 measured and delivers (`effort`,
//! `agents.<agent>.effort`, `agents.<agent>.model`, `env`, the context,
//! switch and `ui.*` keys) are recorded in `config_facet/session_settings.rs` with the Session form;
//! their seeded records were removed from here, so each agent and key has one
//! record. What stays here for those keys is every pair SAC-M7 does not
//! record (the GUI launchers, ZCode's effort, the agents without a
//! `respect-gitignore` form, and so on).
//!
//! The upkeep workflow (`specs/Agent-Capability-Model.md` § Automated
//! Capability-Model Upkeep CI Workflow, step (c)) proposes its edits to this
//! file.

use ah_domain_types::AgentSoftware as A;

use super::capabilities::VersionScope;
use super::config_facet::ConfigSupport::{Partial, Supported, Unsupported, Unverified};
use super::config_facet::{
    Basis, ConfigFacetEntry, ConfigSupport, NO_PATHS, NativeForm, RuleFile, ValueMapping, Via,
};

/// The facet keys, relative to `agent-config.` (the `<agent>` keys are
/// spelled per agent in their records).
pub const INSTRUCTIONS: &str = "instructions";
/// `agent-config.instructions.agents-md`.
pub const INSTRUCTIONS_AGENTS_MD: &str = "instructions.agents-md";
/// `agent-config.rules.<name>`.
pub const RULES: &str = "rules";
/// `agent-config.skills.<name>` and an Extension's `[[skills]]`.
pub const SKILLS: &str = "skills";
/// `agent-config.mcp-servers.<name>` and an Extension's `[[mcp_servers]]`.
pub const MCP_SERVERS: &str = "mcp-servers";
/// `agent-config.subagents.<name>`.
pub const SUBAGENTS: &str = "subagents";
/// `agent-config.model-tiers.<tier>.<agent>`.
pub const MODEL_TIERS: &str = "model-tiers";
/// `[[agent-config.hooks]]`.
pub const HOOKS: &str = "hooks";
/// `agent-config.permissions.allow`.
pub const PERMISSIONS_ALLOW: &str = "permissions.allow";
/// `agent-config.permissions.ask`.
pub const PERMISSIONS_ASK: &str = "permissions.ask";
/// `agent-config.permissions.deny`.
pub const PERMISSIONS_DENY: &str = "permissions.deny";
/// `agent-config.permissions.approval-mode`.
pub const PERMISSIONS_APPROVAL_MODE: &str = "permissions.approval-mode";
/// `agent-config.permissions.strict`.
pub const PERMISSIONS_STRICT: &str = "permissions.strict";
/// `agent-config.effort`.
pub const EFFORT: &str = "effort";
/// `agent-config.env`.
pub const ENV: &str = "env";
/// `agent-config.context.ignore`.
pub const CONTEXT_IGNORE: &str = "context.ignore";
/// `agent-config.context.respect-gitignore`.
pub const CONTEXT_RESPECT_GITIGNORE: &str = "context.respect-gitignore";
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

/// The version each launcher agent's records were seeded at: the version the
/// survey measured or read, for the GUI launchers the version their skill and
/// MCP facets were verified on (their other records are `Any`), and `None`
/// where every record is `Any`.
/// `sac_m10_facet_entry_for_every_agent_and_concept` reads every key at it.
pub const SEEDED_VERSIONS: &[(A, Option<&str>)] = &[
    (A::Claude, Some("2.1.322")),
    (A::Codex, Some("0.167.1")),
    (A::Gemini, Some("0.68.0")),
    (A::Qwen, None),
    (A::Copilot, Some("1.0.105")),
    (A::CursorCli, Some("2026.11.10-731fb78")),
    (A::Cursor, Some("3.11.19")),
    (A::Opencode, Some("1.19.5")),
    (A::Goose, Some("1.61.1")),
    (A::Grok, Some("1.0.77")),
    (A::Amp, Some("0.0.1794369644")),
    (A::Muse, Some("1.4.15")),
    (A::Zcode, None),
    (A::MinimaxCode, Some("0.7.6")),
    (A::AntiGravity, Some("1.5.5")),
    (A::Antigravity, Some("2.2.1")),
];

// The version scope of each agent's records.
const CLAUDE: VersionScope = VersionScope::From("2.1.322");
const CODEX: VersionScope = VersionScope::From("0.167.1");
const GEMINI: VersionScope = VersionScope::From("0.68.0");
const QWEN: VersionScope = VersionScope::Any;
const COPILOT: VersionScope = VersionScope::From("1.0.105");
const CURSOR_CLI: VersionScope = VersionScope::From("2026.10.22-27dcf5f");
const CURSOR_GUI: VersionScope = VersionScope::Any;
const OPENCODE: VersionScope = VersionScope::From("1.19.5");
const GOOSE: VersionScope = VersionScope::From("1.61.1");
const GROK: VersionScope = VersionScope::From("1.0.77");
const AMP: VersionScope = VersionScope::From("0.0.1794369644");
const MUSE: VersionScope = VersionScope::From("1.4.15");
const ZCODE: VersionScope = VersionScope::Any;
const MINIMAX: VersionScope = VersionScope::From("0.7.6");
const AGY: VersionScope = VersionScope::From("1.5.5");
const ANTIGRAVITY_GUI: VersionScope = VersionScope::Any;

const fn documented(source: &'static str) -> Basis {
    Basis::Documented {
        source,
        date: "2026-12-04",
    }
}

const INSTRUCTIONS_TABLE: Basis =
    documented("specs/Shared-Agent-Configuration/Instructions-and-Rules.md § Native forms");
/// The `agents-md` translations of Instructions-and-Rules.md § Delivery, as
/// SAC-M3 amended them.
const AGENTS_MD_DELIVERY: Basis = Basis::Documented {
    source: "specs/Shared-Agent-Configuration/Instructions-and-Rules.md § Delivery (agents-md)",
    date: "2026-12-06",
};
/// SAC-M3's measurements (2026-12-06, nixos-ci-bare-002): each agent ran
/// with a scratch home, its model endpoint pointed at a local capture server
/// and a dummy key, and the captured model request was searched for the
/// delivered text.
const fn sac_m3_measured(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: "milestones/2026-12-04-Shared-Agent-Configuration.milestones.org, SAC-M3 \
                 Implementation Details: Measurements",
    }
}
/// Goose v1.61.1 source: `crates/goose/src/hints/load_hints.rs`
/// `get_context_filenames` defaults to `.goosehints` and `AGENTS.md` (since
/// v1.14.0, c62c61cc0).
const GOOSE_CONTEXT_FILE_NAMES: Basis = Basis::Documented {
    source: "goose v1.61.1 crates/goose/src/hints/load_hints.rs (CONTEXT_FILE_NAMES defaults \
             to .goosehints and AGENTS.md since v1.14.0)",
    date: "2026-12-06",
};
const PERMISSIONS_TABLE: Basis =
    documented("specs/Shared-Agent-Configuration/Permissions.md § Native forms");
// `strict` fails the launch when a rule cannot be expressed in the agent: a
// check Agent Harbor makes before launching, so no agent needs a form for it.
const STRICT_SECTION: Basis = documented(
    "specs/Shared-Agent-Configuration/Permissions.md § Keys (`strict`: fail the launch when a \
     `deny` or `ask` rule cannot be expressed)",
);
const HOOKS_TABLE: Basis =
    documented("specs/Shared-Agent-Configuration/Hooks.md § Native registration");
const MODEL_SECTION: Basis =
    documented("specs/Shared-Agent-Configuration/Session-Settings.md § Model and reasoning effort");
const MODEL_LAUNCHERS: Basis = documented(
    "the launcher's model selection (crates/ah-agents/src/{qwen.rs,goose/mod.rs,zcode.rs}); \
     Session-Settings.md has no per-agent model table",
);
const CONTEXT_SECTION: Basis =
    documented("specs/Shared-Agent-Configuration/Session-Settings.md § Context exclusion");
const SWITCHES_SECTION: Basis =
    documented("specs/Shared-Agent-Configuration/Session-Settings.md § Agent behaviour switches");
const UI_SECTION: Basis =
    documented("specs/Shared-Agent-Configuration/Session-Settings.md § Terminal presentation");
const GUI_UNMEASURED_BASIS: Basis = documented(
    "specs/Shared-Agent-Configuration/ (the GUI launchers are measured on macOS, SAC-M9)",
);

/// The hook registrations measured for Hooks.md.
const fn hooks_measured(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: "specs/Shared-Agent-Configuration/Hooks.md § Native registration; \
                 crates/ah-agents/tests/fixtures/agent-hooks/",
    }
}

/// The Extensions translator's skill and MCP facets as SAC-M0 pinned them to
/// the survey (`crates/ah-agents/tests/sac_m0_capability_facets.rs`), checked
/// on `date`.
const fn pieces(date: &'static str) -> Basis {
    Basis::Documented {
        source: "the Extensions translator's skill and MCP facets (SAC-M0, \
                 docs/research/Agent-Configuration-Survey-2026-12/), verified on the version \
                 this record is scoped from",
        date,
    }
}

const CURSOR_GUI_UNMEASURED: &str = "the Cursor GUI launcher is measured on macOS (SAC-M9)";
const ANTIGRAVITY_GUI_UNMEASURED: &str =
    "the Antigravity GUI launcher is measured on macOS (SAC-M9)";
const NOT_APPLIED_ALWAYS: &str = "the agent has no scoped rules: only an `always` rule is folded \
                                  into the instructions, and loading another always would \
                                  change its meaning";
const NO_SUCH_APPLY: &str = "the agent's rules have no such `apply` value";
/// An `always` rule folded into the instructions; any other `apply` value
/// is unsupported (`NOT_APPLIED_ALWAYS`).
const FOLDED_RULES: &[(&str, ConfigSupport)] = &[
    ("always", Supported),
    ("paths", Unsupported(NOT_APPLIED_ALWAYS)),
    ("model-decision", Unsupported(NOT_APPLIED_ALWAYS)),
    ("manual", Unsupported(NOT_APPLIED_ALWAYS)),
];
// The instructions' fallbacks (Instructions-and-Rules.md § Delivery). Only
// Claude Code's launcher carries Agent Harbor's system-prompt delivery
// (`--append-system-prompt`, `AgentLaunchConfig::system_prompt`;
// Configuration.md § System Prompt Modes & Delivery Channels); every CLI
// launcher takes an initial prompt, which the first-turn fallback prepends to.
const NO_SYSTEM_PROMPT_CHANNEL: &str = "Agent Harbor's launcher has no system-prompt channel for \
                                        this agent (`lite` needs `--append-system-prompt`)";
const CLAUDE_INSTRUCTION_FALLBACKS: &[(&str, ConfigSupport)] =
    &[("system-prompt", Supported), ("first-turn", Supported)];
const INSTRUCTION_FALLBACKS: &[(&str, ConfigSupport)] = &[
    ("system-prompt", Unsupported(NO_SYSTEM_PROMPT_CHANNEL)),
    ("first-turn", Supported),
];
// Codex's launcher does carry a system-prompt channel (`-c
// developer_instructions=…`, used for sub-session reporting), but
// agent-config instructions are not routed through it yet.
const CODEX_DEVELOPER_INSTRUCTIONS_UNROUTED: &str = "Agent Harbor's launcher does not route \
                                                     agent-config instructions through Codex's \
                                                     developer_instructions channel yet";
const CODEX_INSTRUCTION_FALLBACKS: &[(&str, ConfigSupport)] = &[
    (
        "system-prompt",
        Unsupported(CODEX_DEVELOPER_INSTRUCTIONS_UNROUTED),
    ),
    ("first-turn", Supported),
];
// Qwen Code reads `AGENTS.md` only when its `context.fileName` setting lists
// it, and no settings document is the session's own to write: the launcher
// owns the managed home's `settings.json`, and no other layer is verified
// (Instructions-and-Rules.md § Delivery).
const QWEN_NO_SESSION_SETTINGS: &str = "Qwen Code reads AGENTS.md only when its context.fileName \
                                        setting lists it, and no settings document of the \
                                        session's own is verified for it (its launcher owns the \
                                        home's settings.json)";
const FIRST_TURN_ONLY_CURSOR: &str = "the Cursor CLI reads user-level instructions only from its \
                                      settings UI, so they travel in the first user turn, outside \
                                      the cached system prefix";
const FIRST_TURN_ONLY_UNVERIFIED_FILE: &str = "the agent's own instruction file (AGENTS.md-based) is unverified, so the instructions travel \
     in the first user turn, outside the cached system prefix";
const EVENT_NOT_AVAILABLE: &str = "the agent has no such hook event";
const NO_SUCH_MODE: &str = "the agent has no such approval mode";
const NO_HOST: &str = "the agent has no local materialization surface";
// Permissions.md's table says "none documented" for MiniMax Code: no
// document describes rules, and none was measured. An absent document is not
// evidence that the agent has none, so the records are unverified, as Muse's.
const MINIMAX_NO_RULES_DOCUMENTED: &str =
    "MiniMax Code documents no permission rules, and none was measured";

const fn r(
    agent: A,
    versions: VersionScope,
    key: &'static str,
    support: ConfigSupport,
    basis: Basis,
) -> ConfigFacetEntry {
    ConfigFacetEntry {
        agent,
        versions,
        key,
        support,
        native_form: None,
        features: &[],
        known_paths: NO_PATHS,
        basis,
    }
}

impl ConfigFacetEntry {
    const fn form(self, native_form: NativeForm) -> Self {
        Self {
            native_form: Some(native_form),
            ..self
        }
    }

    const fn features(self, features: &'static [(&'static str, ConfigSupport)]) -> Self {
        Self { features, ..self }
    }
}

const fn native(via: Via, at: &'static str) -> NativeForm {
    NativeForm::Native {
        via,
        at,
        mapping: ValueMapping::Identity,
    }
}

const fn file(at: &'static str) -> NativeForm {
    native(Via::File, at)
}

const fn setting(at: &'static str) -> NativeForm {
    native(Via::Setting, at)
}

const fn argument(at: &'static str) -> NativeForm {
    native(Via::Argument, at)
}

const fn rule(file: RuleFile) -> NativeForm {
    NativeForm::Rule { file }
}

impl NativeForm {
    const fn converted(self, conversion: &'static str) -> Self {
        self.mapped(ValueMapping::Converted(conversion))
    }

    const fn mapped(self, mapping: ValueMapping) -> Self {
        match self {
            NativeForm::Native { via, at, .. } => NativeForm::Native { via, at, mapping },
            command => command,
        }
    }
}

/// The records (`CONFIG_FACETS` reads them after the `commands` records).
pub const RECORDS: &[ConfigFacetEntry] = &[
    // The generic ACP bridge and the cloud browser-automation adapters host
    // no skill or MCP server: no local surface exists (SAC-M0).
    r(
        A::Acp,
        VersionScope::Any,
        SKILLS,
        Unsupported(NO_HOST),
        pieces("2026-07-13"),
    ),
    r(
        A::Acp,
        VersionScope::Any,
        MCP_SERVERS,
        Unsupported(NO_HOST),
        pieces("2026-07-13"),
    ),
    r(
        A::CloudCodex,
        VersionScope::Any,
        SKILLS,
        Unsupported(NO_HOST),
        pieces("2026-07-13"),
    ),
    r(
        A::CloudCodex,
        VersionScope::Any,
        MCP_SERVERS,
        Unsupported(NO_HOST),
        pieces("2026-07-13"),
    ),
    r(
        A::CloudCopilot,
        VersionScope::Any,
        SKILLS,
        Unsupported(NO_HOST),
        pieces("2026-07-13"),
    ),
    r(
        A::CloudCopilot,
        VersionScope::Any,
        MCP_SERVERS,
        Unsupported(NO_HOST),
        pieces("2026-07-13"),
    ),
    r(
        A::CloudCursor,
        VersionScope::Any,
        SKILLS,
        Unsupported(NO_HOST),
        pieces("2026-07-13"),
    ),
    r(
        A::CloudCursor,
        VersionScope::Any,
        MCP_SERVERS,
        Unsupported(NO_HOST),
        pieces("2026-07-13"),
    ),
    r(
        A::CloudJules,
        VersionScope::Any,
        SKILLS,
        Unsupported(NO_HOST),
        pieces("2026-07-13"),
    ),
    r(
        A::CloudJules,
        VersionScope::Any,
        MCP_SERVERS,
        Unsupported(NO_HOST),
        pieces("2026-07-13"),
    ),
    // ---- instructions
    //
    // The native form is the agent's user-level instruction file; the
    // `system-prompt` and `first-turn` features are the fallbacks of
    // Instructions-and-Rules.md § Delivery (Agent Harbor's `lite` append, then
    // the first user turn). A `partial` record with no form delivers only
    // through a fallback.
    r(
        A::Claude,
        CLAUDE,
        INSTRUCTIONS,
        Supported,
        sac_m3_measured("2.1.322"),
    )
    .form(file("CLAUDE.md in the session home's .claude/"))
    .features(CLAUDE_INSTRUCTION_FALLBACKS),
    r(A::Codex, CODEX, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file("$CODEX_HOME/AGENTS.md"))
        .features(CODEX_INSTRUCTION_FALLBACKS),
    r(
        A::Gemini,
        GEMINI,
        INSTRUCTIONS,
        Supported,
        sac_m3_measured("0.68.0"),
    )
    .form(file("GEMINI.md in the session's .gemini/"))
    .features(INSTRUCTION_FALLBACKS),
    r(A::Qwen, QWEN, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file("QWEN.md in the session's .qwen/"))
        .features(INSTRUCTION_FALLBACKS),
    r(
        A::Copilot,
        COPILOT,
        INSTRUCTIONS,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(file("$COPILOT_HOME/copilot-instructions.md"))
    .features(INSTRUCTION_FALLBACKS),
    // The Cursor CLI keeps user rules in its settings UI, with no file on
    // disk, and Agent Harbor has no system-prompt channel for it.
    r(
        A::CursorCli,
        CURSOR_CLI,
        INSTRUCTIONS,
        Partial(FIRST_TURN_ONLY_CURSOR),
        INSTRUCTIONS_TABLE,
    )
    .features(INSTRUCTION_FALLBACKS),
    r(
        A::Cursor,
        CURSOR_GUI,
        INSTRUCTIONS,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        INSTRUCTIONS,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(file("AGENTS.md in the session's config directory"))
    .features(INSTRUCTION_FALLBACKS),
    r(A::Goose, GOOSE, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file(".goosehints in the session's config directory"))
        .features(INSTRUCTION_FALLBACKS),
    r(A::Grok, GROK, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file("$GROK_HOME/rules/<name>.md"))
        .features(INSTRUCTION_FALLBACKS),
    r(A::Amp, AMP, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file("AGENTS.md in the session's ~/.config/amp/"))
        .features(INSTRUCTION_FALLBACKS),
    r(
        A::Muse,
        MUSE,
        INSTRUCTIONS,
        Partial(FIRST_TURN_ONLY_UNVERIFIED_FILE),
        INSTRUCTIONS_TABLE,
    )
    .features(INSTRUCTION_FALLBACKS),
    r(A::Zcode, ZCODE, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file("~/.zcode/AGENTS.md in the session home"))
        .features(INSTRUCTION_FALLBACKS),
    r(
        A::MinimaxCode,
        MINIMAX,
        INSTRUCTIONS,
        Partial(FIRST_TURN_ONLY_UNVERIFIED_FILE),
        INSTRUCTIONS_TABLE,
    )
    .features(INSTRUCTION_FALLBACKS),
    r(
        A::AntiGravity,
        AGY,
        INSTRUCTIONS,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(file("AGENTS.md in the session's ~/.gemini/"))
    .features(INSTRUCTION_FALLBACKS),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        INSTRUCTIONS,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- instructions.agents-md
    //
    // A `supported` record with no form: the agent reads `AGENTS.md` itself.
    r(
        A::Claude,
        CLAUDE,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        sac_m3_measured("2.1.322"),
    )
    .form(file(
        "an @-import of the workspace's AGENTS.md (by absolute path) in the delivered \
         user-level CLAUDE.md, when the workspace has both CLAUDE.md and AGENTS.md",
    )),
    r(
        A::Codex,
        CODEX,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        INSTRUCTIONS_TABLE,
    ),
    r(
        A::Gemini,
        GEMINI,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        sac_m3_measured("0.68.0"),
    )
    .form(
        setting("context.fileName in the workspace's .gemini/settings.json")
            .converted("the user's context file names (or GEMINI.md) and AGENTS.md"),
    ),
    r(
        A::Qwen,
        QWEN,
        INSTRUCTIONS_AGENTS_MD,
        Unsupported(QWEN_NO_SESSION_SETTINGS),
        AGENTS_MD_DELIVERY,
    )
    .form(setting("context.fileName").converted("the agent's QWEN.md and AGENTS.md")),
    r(
        A::Copilot,
        COPILOT,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        INSTRUCTIONS_TABLE,
    ),
    r(
        A::CursorCli,
        CURSOR_CLI,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        INSTRUCTIONS_TABLE,
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        INSTRUCTIONS_AGENTS_MD,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        INSTRUCTIONS_TABLE,
    ),
    // Goose reads `AGENTS.md` by default since v1.14.0: `CONTEXT_FILE_NAMES`
    // defaults to `.goosehints` and `AGENTS.md`.
    r(
        A::Goose,
        GOOSE,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        GOOSE_CONTEXT_FILE_NAMES,
    ),
    r(
        A::Grok,
        GROK,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        INSTRUCTIONS_TABLE,
    ),
    r(
        A::Amp,
        AMP,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        INSTRUCTIONS_TABLE,
    ),
    r(
        A::Muse,
        MUSE,
        INSTRUCTIONS_AGENTS_MD,
        Unverified("the table marks Muse's instructions unverified"),
        INSTRUCTIONS_TABLE,
    ),
    r(
        A::Zcode,
        ZCODE,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        INSTRUCTIONS_TABLE,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        INSTRUCTIONS_AGENTS_MD,
        Unverified("the table marks MiniMax Code's instructions unverified"),
        INSTRUCTIONS_TABLE,
    ),
    r(
        A::AntiGravity,
        AGY,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        INSTRUCTIONS_TABLE,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        INSTRUCTIONS_AGENTS_MD,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- rules
    // Measured: a user-level `always` rule is in the first request, a
    // `paths:` rule is not until a matching file is touched.
    r(
        A::Claude,
        CLAUDE,
        RULES,
        Supported,
        sac_m3_measured("2.1.322"),
    )
    .form(rule(RuleFile::ClaudeRule))
    .features(&[
        ("always", Supported),
        ("paths", Supported),
        ("model-decision", Unsupported(NO_SUCH_APPLY)),
        ("manual", Unsupported(NO_SUCH_APPLY)),
    ]),
    r(A::Codex, CODEX, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(rule(RuleFile::Folded))
        .features(FOLDED_RULES),
    r(A::Gemini, GEMINI, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(rule(RuleFile::Folded))
        .features(FOLDED_RULES),
    r(A::Qwen, QWEN, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(rule(RuleFile::Folded))
        .features(FOLDED_RULES),
    r(A::Copilot, COPILOT, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(rule(RuleFile::CopilotInstructions))
        .features(&[
            ("always", Supported),
            ("paths", Supported),
            ("model-decision", Unsupported(NO_SUCH_APPLY)),
            ("manual", Unsupported(NO_SUCH_APPLY)),
        ]),
    r(
        A::CursorCli,
        CURSOR_CLI,
        RULES,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(rule(RuleFile::CursorMdc))
    .features(&[
        ("always", Supported),
        ("paths", Supported),
        ("model-decision", Supported),
        ("manual", Supported),
    ]),
    r(
        A::Cursor,
        CURSOR_GUI,
        RULES,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(A::Opencode, OPENCODE, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(rule(RuleFile::Folded))
        .features(FOLDED_RULES),
    r(A::Goose, GOOSE, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(rule(RuleFile::Folded))
        .features(FOLDED_RULES),
    r(A::Grok, GROK, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(rule(RuleFile::GrokRule))
        .features(&[
            ("always", Supported),
            ("paths", Unsupported(NO_SUCH_APPLY)),
            ("model-decision", Unsupported(NO_SUCH_APPLY)),
            ("manual", Unsupported(NO_SUCH_APPLY)),
        ]),
    r(A::Amp, AMP, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(rule(RuleFile::AmpInclude))
        .features(&[
            ("always", Supported),
            ("paths", Supported),
            ("model-decision", Unsupported(NO_SUCH_APPLY)),
            ("manual", Unsupported(NO_SUCH_APPLY)),
        ]),
    r(
        A::Muse,
        MUSE,
        RULES,
        Unverified("the table marks Muse's rules unverified"),
        INSTRUCTIONS_TABLE,
    ),
    r(A::Zcode, ZCODE, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(rule(RuleFile::Folded))
        .features(FOLDED_RULES),
    r(
        A::MinimaxCode,
        MINIMAX,
        RULES,
        Unverified("the table marks MiniMax Code's rules unverified"),
        INSTRUCTIONS_TABLE,
    ),
    r(A::AntiGravity, AGY, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(rule(RuleFile::AntigravityRule))
        .features(&[
            ("always", Supported),
            ("paths", Supported),
            ("model-decision", Supported),
            ("manual", Supported),
        ]),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        RULES,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- skills
    r(
        A::Claude,
        VersionScope::From("2.1.137"),
        SKILLS,
        Supported,
        pieces("2026-07-13"),
    )
    .form(file(".claude/skills/<name>/SKILL.md")),
    r(
        A::Codex,
        VersionScope::From("0.167.1"),
        SKILLS,
        Supported,
        pieces("2026-12-04"),
    )
    .form(file(".agents/skills/<name>/SKILL.md")),
    r(
        A::Gemini,
        VersionScope::From("0.68.0"),
        SKILLS,
        Supported,
        pieces("2026-12-04"),
    )
    .form(file(".agents/skills/<name>/SKILL.md")),
    r(
        A::Qwen,
        QWEN,
        SKILLS,
        Unverified("the agent has the surface, but Agent Harbor does not deliver to it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::Copilot,
        VersionScope::Any,
        SKILLS,
        Supported,
        pieces("2026-12-04"),
    )
    .form(file(".agents/skills/<name>/SKILL.md")),
    r(
        A::CursorCli,
        VersionScope::From("2026.04.08-a41fba1"),
        SKILLS,
        Supported,
        pieces("2026-07-13"),
    )
    .form(file(".cursor/skills/<name>/SKILL.md")),
    r(
        A::Cursor,
        VersionScope::From("3.11.19"),
        SKILLS,
        Supported,
        pieces("2026-07-17"),
    )
    .form(file(".cursor/skills/<name>/SKILL.md")),
    r(
        A::Opencode,
        OPENCODE,
        SKILLS,
        Unverified("the agent has the surface, but Agent Harbor does not deliver to it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::Goose,
        GOOSE,
        SKILLS,
        Unverified("the agent reads skills, but Agent Harbor writes none for it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::Grok,
        GROK,
        SKILLS,
        Unverified("the agent has the surface, but Agent Harbor does not deliver to it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::Amp,
        VersionScope::From("0.0.1794369644"),
        SKILLS,
        Supported,
        pieces("2026-12-04"),
    )
    .form(file(".agents/skills/<name>/SKILL.md")),
    r(
        A::Muse,
        MUSE,
        SKILLS,
        Unverified("the agent reads skills, but Agent Harbor writes none for it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::Zcode,
        ZCODE,
        SKILLS,
        Unverified("the agent has the surface, but Agent Harbor does not deliver to it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        SKILLS,
        Unverified("the agent has the surface, but Agent Harbor does not deliver to it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::AntiGravity,
        AGY,
        SKILLS,
        Unverified("the agent has the surface, but Agent Harbor does not deliver to it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        SKILLS,
        Unverified("the agent reads skills, but Agent Harbor writes none for it yet"),
        pieces("2026-12-04"),
    ),
    // ---- mcp-servers
    r(
        A::Claude,
        VersionScope::From("2.1.137"),
        MCP_SERVERS,
        Supported,
        pieces("2026-07-13"),
    )
    .form(file(".mcp.json")),
    r(
        A::Codex,
        VersionScope::From("0.167.1"),
        MCP_SERVERS,
        Supported,
        pieces("2026-12-04"),
    )
    .form(file(".codex/config.toml")),
    r(
        A::Gemini,
        VersionScope::From("0.68.0"),
        MCP_SERVERS,
        Supported,
        pieces("2026-12-04"),
    )
    .form(setting("~/.gemini/settings.json mcpServers")),
    r(
        A::Qwen,
        QWEN,
        MCP_SERVERS,
        Unverified("the agent has the surface, but Agent Harbor does not deliver to it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::Copilot,
        COPILOT,
        MCP_SERVERS,
        Unverified(
            "the MCP launch flag Agent Harbor uses is not confirmed by the current command \
                    reference",
        ),
        pieces("2026-12-04"),
    ),
    r(
        A::CursorCli,
        VersionScope::From("2026.04.08-a41fba1"),
        MCP_SERVERS,
        Supported,
        pieces("2026-07-13"),
    )
    .form(file(".cursor/mcp.json")),
    r(
        A::Cursor,
        VersionScope::From("3.11.19"),
        MCP_SERVERS,
        Supported,
        pieces("2026-07-17"),
    )
    .form(file(".cursor/mcp.json")),
    r(
        A::Opencode,
        OPENCODE,
        MCP_SERVERS,
        Unverified("the agent has the surface, but Agent Harbor does not deliver to it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::Goose,
        VersionScope::From("1.28.0"),
        MCP_SERVERS,
        Supported,
        pieces("2026-12-04"),
    )
    .form(argument("goose --with-remote-extension / --with-extension")),
    r(
        A::Grok,
        GROK,
        MCP_SERVERS,
        Unverified("the agent has the surface, but Agent Harbor does not deliver to it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::Amp,
        VersionScope::From("0.0.1794369644"),
        MCP_SERVERS,
        Supported,
        pieces("2026-12-04"),
    )
    .form(argument("amp --mcp-config")),
    r(
        A::Muse,
        VersionScope::From("1.4.15"),
        MCP_SERVERS,
        Supported,
        pieces("2026-12-04"),
    )
    .form(argument("muse -c mcpServers.<name>=…")),
    r(
        A::Zcode,
        ZCODE,
        MCP_SERVERS,
        Unverified(
            "Agent Harbor delivers MCP servers only into an isolated home, and refuses a \
                    host-home launch with them",
        ),
        pieces("2026-12-04"),
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        MCP_SERVERS,
        Unverified(
            "Agent Harbor delivers MCP servers only into an isolated home, and refuses a \
                    host-home launch with them",
        ),
        pieces("2026-12-04"),
    ),
    r(
        A::AntiGravity,
        AGY,
        MCP_SERVERS,
        Unverified("the agent has the surface, but Agent Harbor does not deliver to it yet"),
        pieces("2026-12-04"),
    ),
    r(
        A::Antigravity,
        VersionScope::From("2.2.1"),
        MCP_SERVERS,
        Supported,
        pieces("2026-07-17"),
    )
    .form(file("~/.gemini/config/mcp_config.json")),
    // ---- subagents: SAC-M4's measured records,
    // `super::config_facet::SUBAGENT_RECORDS`.
    // ---- model-tiers
    r(
        A::Claude,
        CLAUDE,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::Codex,
        CODEX,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::Gemini,
        GEMINI,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::Qwen,
        QWEN,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::Copilot,
        COPILOT,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::CursorCli,
        CURSOR_CLI,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        MODEL_TIERS,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::Goose,
        GOOSE,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::Grok,
        GROK,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::Amp,
        AMP,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::Muse,
        MUSE,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::Zcode,
        ZCODE,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::AntiGravity,
        AGY,
        MODEL_TIERS,
        Unverified(
            "a tier resolves to the `model` of a command or subagent and has no native \
                    form of its own; no spec table records it per agent",
        ),
        MODEL_SECTION,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        MODEL_TIERS,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- hooks
    r(
        A::Claude,
        CLAUDE,
        HOOKS,
        Supported,
        hooks_measured("2.1.322 (Claude Code)"),
    )
    .form(setting("hooks in the session's --settings file"))
    .features(&[
        ("session-start", Supported),
        ("session-end", Supported),
        ("user-prompt-submit", Supported),
        ("pre-tool-use", Supported),
        ("post-tool-use", Supported),
        ("post-tool-use-failure", Supported),
        ("permission-request", Supported),
        ("stop", Supported),
        ("subagent-start", Supported),
        ("subagent-stop", Supported),
        ("pre-compact", Supported),
        ("notification", Supported),
    ]),
    r(
        A::Codex,
        CODEX,
        HOOKS,
        Supported,
        hooks_measured("codex-cli 0.167.1"),
    )
    .form(file(
        "$CODEX_HOME/hooks.json, each handler trusted by its hash in \
                    $CODEX_HOME/config.toml",
    ))
    .features(&[
        ("session-start", Supported),
        ("session-end", Supported),
        ("user-prompt-submit", Supported),
        ("pre-tool-use", Supported),
        ("post-tool-use", Supported),
        ("post-tool-use-failure", Unsupported(EVENT_NOT_AVAILABLE)),
        ("permission-request", Supported),
        ("stop", Supported),
        ("subagent-start", Supported),
        ("subagent-stop", Supported),
        ("pre-compact", Supported),
        ("notification", Unsupported(EVENT_NOT_AVAILABLE)),
    ]),
    r(A::Gemini, GEMINI, HOOKS, Supported, HOOKS_TABLE)
        .form(file(
            "$GEMINI_CLI_HOME/.gemini/extensions/agent-harbor/hooks/hooks.json, a \
                    session-private extension",
        ))
        .features(&[
            ("session-start", Supported),
            ("session-end", Supported),
            ("user-prompt-submit", Supported),
            ("pre-tool-use", Supported),
            ("post-tool-use", Supported),
            ("post-tool-use-failure", Unsupported(EVENT_NOT_AVAILABLE)),
            ("permission-request", Unsupported(EVENT_NOT_AVAILABLE)),
            ("stop", Supported),
            ("subagent-start", Unsupported(EVENT_NOT_AVAILABLE)),
            ("subagent-stop", Unsupported(EVENT_NOT_AVAILABLE)),
            ("pre-compact", Supported),
            ("notification", Supported),
        ]),
    r(A::Qwen, QWEN, HOOKS, Supported, HOOKS_TABLE)
        .form(setting("hooks in the session's .qwen/settings.json"))
        .features(&[
            ("session-start", Supported),
            ("session-end", Supported),
            ("user-prompt-submit", Supported),
            ("pre-tool-use", Supported),
            ("post-tool-use", Supported),
            ("post-tool-use-failure", Supported),
            ("permission-request", Supported),
            ("stop", Supported),
            ("subagent-start", Supported),
            ("subagent-stop", Supported),
            ("pre-compact", Supported),
            ("notification", Supported),
        ]),
    r(A::Copilot, COPILOT, HOOKS, Supported, HOOKS_TABLE)
        .form(file("$COPILOT_HOME/hooks/agent-harbor.json"))
        .features(&[
            ("session-start", Supported),
            ("session-end", Supported),
            ("user-prompt-submit", Supported),
            ("pre-tool-use", Supported),
            ("post-tool-use", Supported),
            ("post-tool-use-failure", Supported),
            ("permission-request", Supported),
            ("stop", Supported),
            ("subagent-start", Supported),
            ("subagent-stop", Supported),
            ("pre-compact", Supported),
            ("notification", Supported),
        ]),
    r(A::CursorCli, CURSOR_CLI, HOOKS, Supported, HOOKS_TABLE)
        .form(file("hooks.json in the session's ~/.cursor/"))
        .features(&[
            ("session-start", Supported),
            ("session-end", Supported),
            ("user-prompt-submit", Supported),
            ("pre-tool-use", Supported),
            ("post-tool-use", Supported),
            ("post-tool-use-failure", Supported),
            ("permission-request", Unsupported(EVENT_NOT_AVAILABLE)),
            ("stop", Supported),
            ("subagent-start", Supported),
            ("subagent-stop", Supported),
            ("pre-compact", Supported),
            ("notification", Supported),
        ]),
    r(
        A::Cursor,
        CURSOR_GUI,
        HOOKS,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        HOOKS,
        Supported,
        hooks_measured("1.19.5"),
    )
    .form(file(
        "a generated plugin $XDG_CONFIG_HOME/opencode/plugins/<name>.ts of the session",
    ))
    .features(&[
        ("session-start", Supported),
        ("user-prompt-submit", Supported),
        ("pre-tool-use", Supported),
        ("post-tool-use", Supported),
        ("stop", Supported),
    ]),
    r(A::Goose, GOOSE, HOOKS, Supported, HOOKS_TABLE)
        .form(file(
            "an Open Plugins hooks/hooks.json in the session's ~/.agents/plugins/",
        ))
        .features(&[
            ("session-start", Supported),
            ("session-end", Supported),
            ("user-prompt-submit", Supported),
            ("pre-tool-use", Supported),
            ("post-tool-use", Supported),
            ("post-tool-use-failure", Supported),
            ("permission-request", Unsupported(EVENT_NOT_AVAILABLE)),
            ("stop", Supported),
            ("subagent-start", Unsupported(EVENT_NOT_AVAILABLE)),
            ("subagent-stop", Unsupported(EVENT_NOT_AVAILABLE)),
            ("pre-compact", Unsupported(EVENT_NOT_AVAILABLE)),
            ("notification", Unsupported(EVENT_NOT_AVAILABLE)),
        ]),
    r(A::Grok, GROK, HOOKS, Supported, hooks_measured("1.0.77"))
        .form(file("$GROK_HOME/hooks/agent-harbor.json"))
        .features(&[
            ("session-start", Supported),
            ("session-end", Supported),
            ("user-prompt-submit", Supported),
            ("pre-tool-use", Supported),
            ("post-tool-use", Supported),
            ("post-tool-use-failure", Supported),
            ("permission-request", Supported),
            ("stop", Supported),
            ("subagent-start", Supported),
            ("subagent-stop", Supported),
            ("pre-compact", Supported),
            ("notification", Supported),
        ]),
    r(
        A::Amp,
        AMP,
        HOOKS,
        Supported,
        hooks_measured("0.0.1794369644"),
    )
    .form(file(
        "a generated plugin $XDG_CONFIG_HOME/amp/plugins/<name>.ts of the session",
    ))
    .features(&[
        ("session-start", Supported),
        ("session-end", Unsupported(EVENT_NOT_AVAILABLE)),
        ("user-prompt-submit", Unsupported(EVENT_NOT_AVAILABLE)),
        (
            "pre-tool-use",
            Unverified("the event fires (measured), but its deny was not observed"),
        ),
        ("post-tool-use", Supported),
        ("post-tool-use-failure", Unsupported(EVENT_NOT_AVAILABLE)),
        ("permission-request", Unsupported(EVENT_NOT_AVAILABLE)),
        (
            "stop",
            Unverified("registered as agent.end, and did not fire"),
        ),
        ("subagent-start", Unsupported(EVENT_NOT_AVAILABLE)),
        ("subagent-stop", Unsupported(EVENT_NOT_AVAILABLE)),
        ("pre-compact", Unsupported(EVENT_NOT_AVAILABLE)),
        ("notification", Unsupported(EVENT_NOT_AVAILABLE)),
    ]),
    r(A::Muse, MUSE, HOOKS, Supported, hooks_measured("1.4.15"))
        .form(setting(
            "hooks in $XDG_CONFIG_HOME/muse/settings.json of the session",
        ))
        .features(&[
            ("session-start", Supported),
            ("session-end", Supported),
            ("user-prompt-submit", Supported),
            ("pre-tool-use", Supported),
            ("post-tool-use", Supported),
            ("post-tool-use-failure", Supported),
            ("permission-request", Supported),
            ("stop", Supported),
            ("subagent-start", Supported),
            ("subagent-stop", Supported),
            ("pre-compact", Supported),
            ("notification", Supported),
        ]),
    r(A::Zcode, ZCODE, HOOKS, Supported, HOOKS_TABLE)
        .form(setting(
            "hooks.events in the session's ~/.zcode/cli/config.json, trusted with zcode \
                       hooks trust grant",
        ))
        .features(&[
            ("session-start", Supported),
            ("session-end", Unsupported(EVENT_NOT_AVAILABLE)),
            ("user-prompt-submit", Supported),
            ("pre-tool-use", Supported),
            ("post-tool-use", Supported),
            ("post-tool-use-failure", Supported),
            ("permission-request", Supported),
            ("stop", Supported),
            ("subagent-start", Unsupported(EVENT_NOT_AVAILABLE)),
            ("subagent-stop", Unsupported(EVENT_NOT_AVAILABLE)),
            ("pre-compact", Unsupported(EVENT_NOT_AVAILABLE)),
            ("notification", Unsupported(EVENT_NOT_AVAILABLE)),
        ]),
    r(
        A::MinimaxCode,
        MINIMAX,
        HOOKS,
        Unverified(
            "hooks in a local plugin did not fire in mcode exec 0.7.6, and the tool call \
                    they should have denied ran",
        ),
        hooks_measured("0.7.6"),
    ),
    r(A::AntiGravity, AGY, HOOKS, Supported, HOOKS_TABLE)
        .form(file("config/hooks.json in the session's ~/.gemini/"))
        .features(&[
            ("session-start", Supported),
            ("session-end", Unsupported(EVENT_NOT_AVAILABLE)),
            ("user-prompt-submit", Unsupported(EVENT_NOT_AVAILABLE)),
            ("pre-tool-use", Supported),
            ("post-tool-use", Supported),
            ("post-tool-use-failure", Unsupported(EVENT_NOT_AVAILABLE)),
            ("permission-request", Unsupported(EVENT_NOT_AVAILABLE)),
            ("stop", Supported),
            ("subagent-start", Unsupported(EVENT_NOT_AVAILABLE)),
            ("subagent-stop", Unsupported(EVENT_NOT_AVAILABLE)),
            ("pre-compact", Unsupported(EVENT_NOT_AVAILABLE)),
            ("notification", Unsupported(EVENT_NOT_AVAILABLE)),
        ]),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        HOOKS,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- permissions.allow
    r(
        A::Claude,
        CLAUDE,
        PERMISSIONS_ALLOW,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting(
        "permissions.allow in the session's --settings file",
    )),
    r(
        A::Codex,
        CODEX,
        PERMISSIONS_ALLOW,
        Partial(
            "only shell rules are expressed (a Starlark prefix_rule); a rule for another tool \
                 is not",
        ),
        PERMISSIONS_TABLE,
    )
    .form(file("$CODEX_HOME/rules/agent-harbor.rules")),
    r(
        A::Gemini,
        GEMINI,
        PERMISSIONS_ALLOW,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(file("a policy file in the session's ~/.gemini/policies/")),
    r(
        A::Qwen,
        QWEN,
        PERMISSIONS_ALLOW,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("permissions.allow in the session's settings")),
    r(
        A::Copilot,
        COPILOT,
        PERMISSIONS_ALLOW,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(argument("--allow-tool")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        PERMISSIONS_ALLOW,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting(
        "permissions.allow in the session's cli-config.json",
    )),
    r(
        A::Cursor,
        CURSOR_GUI,
        PERMISSIONS_ALLOW,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        PERMISSIONS_ALLOW,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting(
        "permissions: [{action, resource, effect}] in the session's config",
    )),
    r(
        A::Goose,
        GOOSE,
        PERMISSIONS_ALLOW,
        Partial("per tool only: a rule's pattern cannot be expressed"),
        PERMISSIONS_TABLE,
    )
    .form(file("permission.yaml in the session's config directory")),
    r(
        A::Grok,
        GROK,
        PERMISSIONS_ALLOW,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(argument("--allow")),
    r(A::Amp, AMP, PERMISSIONS_ALLOW, Supported, PERMISSIONS_TABLE).form(setting(
        "amp.permissions in the session's settings (tool, matches, action)",
    )),
    r(
        A::Muse,
        MUSE,
        PERMISSIONS_ALLOW,
        Unverified("the table marks Muse's rules unverified"),
        PERMISSIONS_TABLE,
    ),
    r(
        A::Zcode,
        ZCODE,
        PERMISSIONS_ALLOW,
        Partial("a rule's pattern is unverified; a bare tool is expressed"),
        PERMISSIONS_TABLE,
    )
    .form(setting("allow rules")),
    r(
        A::MinimaxCode,
        MINIMAX,
        PERMISSIONS_ALLOW,
        Unverified(MINIMAX_NO_RULES_DOCUMENTED),
        PERMISSIONS_TABLE,
    ),
    r(
        A::AntiGravity,
        AGY,
        PERMISSIONS_ALLOW,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("permissions.allow in the --settings JSON")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        PERMISSIONS_ALLOW,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- permissions.ask
    r(
        A::Claude,
        CLAUDE,
        PERMISSIONS_ASK,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("permissions.ask in the session's --settings file")),
    r(
        A::Codex,
        CODEX,
        PERMISSIONS_ASK,
        Partial(
            "only shell rules are expressed (a Starlark prefix_rule); a rule for another tool \
                 is not",
        ),
        PERMISSIONS_TABLE,
    )
    .form(file("$CODEX_HOME/rules/agent-harbor.rules")),
    r(
        A::Gemini,
        GEMINI,
        PERMISSIONS_ASK,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(file("a policy file in the session's ~/.gemini/policies/")),
    r(A::Qwen, QWEN, PERMISSIONS_ASK, Supported, PERMISSIONS_TABLE)
        .form(setting("permissions.ask in the session's settings")),
    r(
        A::Copilot,
        COPILOT,
        PERMISSIONS_ASK,
        Unsupported("Copilot CLI has no ask rule"),
        PERMISSIONS_TABLE,
    ),
    r(
        A::CursorCli,
        CURSOR_CLI,
        PERMISSIONS_ASK,
        Unsupported("the Cursor CLI's permissions have allow and deny lists only"),
        PERMISSIONS_TABLE,
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        PERMISSIONS_ASK,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        PERMISSIONS_ASK,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting(
        "permissions: [{action, resource, effect}] in the session's config",
    )),
    r(
        A::Goose,
        GOOSE,
        PERMISSIONS_ASK,
        Partial("per tool only: a rule's pattern cannot be expressed"),
        PERMISSIONS_TABLE,
    )
    .form(file("permission.yaml in the session's config directory")),
    r(
        A::Grok,
        GROK,
        PERMISSIONS_ASK,
        Unverified("the table names Grok Build's allow and deny rules only"),
        PERMISSIONS_TABLE,
    ),
    r(A::Amp, AMP, PERMISSIONS_ASK, Supported, PERMISSIONS_TABLE).form(setting(
        "amp.permissions in the session's settings (tool, matches, action)",
    )),
    r(
        A::Muse,
        MUSE,
        PERMISSIONS_ASK,
        Unverified("the table marks Muse's rules unverified"),
        PERMISSIONS_TABLE,
    ),
    r(
        A::Zcode,
        ZCODE,
        PERMISSIONS_ASK,
        Unverified("the table names ZCode's disallowed tools and allow rules only"),
        PERMISSIONS_TABLE,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        PERMISSIONS_ASK,
        Unverified(MINIMAX_NO_RULES_DOCUMENTED),
        PERMISSIONS_TABLE,
    ),
    r(
        A::AntiGravity,
        AGY,
        PERMISSIONS_ASK,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("permissions.ask in the --settings JSON")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        PERMISSIONS_ASK,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- permissions.deny
    r(
        A::Claude,
        CLAUDE,
        PERMISSIONS_DENY,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("permissions.deny in the session's --settings file")),
    r(
        A::Codex,
        CODEX,
        PERMISSIONS_DENY,
        Partial(
            "only shell rules are expressed (a Starlark prefix_rule); a rule for another tool \
                 is not",
        ),
        PERMISSIONS_TABLE,
    )
    .form(file("$CODEX_HOME/rules/agent-harbor.rules")),
    r(
        A::Gemini,
        GEMINI,
        PERMISSIONS_DENY,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(file("a policy file in the session's ~/.gemini/policies/")),
    r(
        A::Qwen,
        QWEN,
        PERMISSIONS_DENY,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("permissions.deny in the session's settings")),
    r(
        A::Copilot,
        COPILOT,
        PERMISSIONS_DENY,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(argument("--deny-tool")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        PERMISSIONS_DENY,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("permissions.deny in the session's cli-config.json")),
    r(
        A::Cursor,
        CURSOR_GUI,
        PERMISSIONS_DENY,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        PERMISSIONS_DENY,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting(
        "permissions: [{action, resource, effect}] in the session's config",
    )),
    r(
        A::Goose,
        GOOSE,
        PERMISSIONS_DENY,
        Partial("per tool only: a rule's pattern cannot be expressed"),
        PERMISSIONS_TABLE,
    )
    .form(file("permission.yaml in the session's config directory")),
    r(
        A::Grok,
        GROK,
        PERMISSIONS_DENY,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(argument("--deny")),
    r(A::Amp, AMP, PERMISSIONS_DENY, Supported, PERMISSIONS_TABLE).form(setting(
        "amp.permissions in the session's settings (tool, matches, action)",
    )),
    r(
        A::Muse,
        MUSE,
        PERMISSIONS_DENY,
        Unverified("the table marks Muse's rules unverified"),
        PERMISSIONS_TABLE,
    ),
    r(
        A::Zcode,
        ZCODE,
        PERMISSIONS_DENY,
        Partial("a rule's pattern is unverified; a bare tool is expressed"),
        PERMISSIONS_TABLE,
    )
    .form(setting("permission.disallowedTools")),
    r(
        A::MinimaxCode,
        MINIMAX,
        PERMISSIONS_DENY,
        Unverified(MINIMAX_NO_RULES_DOCUMENTED),
        PERMISSIONS_TABLE,
    ),
    r(
        A::AntiGravity,
        AGY,
        PERMISSIONS_DENY,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("permissions.deny in the --settings JSON")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        PERMISSIONS_DENY,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- permissions.approval-mode
    r(
        A::Claude,
        CLAUDE,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(
        argument("--permission-mode")
            .converted("default / acceptEdits / plan / auto / bypassPermissions"),
    )
    .features(&[
        ("ask", Supported),
        ("accept-edits", Supported),
        ("plan", Supported),
        ("auto", Supported),
        ("never-ask", Supported),
    ]),
    r(
        A::Codex,
        CODEX,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(
        setting("approval_policy")
            .converted("on-request / — / — / approvals_reviewer=auto_review / never"),
    )
    .features(&[
        ("ask", Supported),
        ("accept-edits", Unsupported(NO_SUCH_MODE)),
        ("plan", Unsupported(NO_SUCH_MODE)),
        ("auto", Supported),
        ("never-ask", Supported),
    ]),
    r(
        A::Gemini,
        GEMINI,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("approval mode").converted("default / auto_edit / plan / — / yolo"))
    .features(&[
        ("ask", Supported),
        ("accept-edits", Supported),
        ("plan", Supported),
        ("auto", Unsupported(NO_SUCH_MODE)),
        ("never-ask", Supported),
    ]),
    r(
        A::Qwen,
        QWEN,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("approval mode").converted("default / auto-edit / plan / auto / yolo"))
    .features(&[
        ("ask", Supported),
        ("accept-edits", Supported),
        ("plan", Supported),
        ("auto", Supported),
        ("never-ask", Supported),
    ]),
    r(
        A::Copilot,
        COPILOT,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(
        setting("defaultPermissionMode").converted("manual / — / defaultMode plan / — / allow-all"),
    )
    .features(&[
        ("ask", Supported),
        (
            "accept-edits",
            Unverified("the table does not say which Copilot mode is accept-edits"),
        ),
        ("plan", Supported),
        (
            "auto",
            Unverified("the table does not say whether Copilot's assisted mode is auto"),
        ),
        ("never-ask", Supported),
    ]),
    r(
        A::CursorCli,
        CURSOR_CLI,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(
        argument("--mode / --auto-review / --yolo")
            .converted("allowlist / — / --mode plan / --auto-review / --yolo"),
    )
    .features(&[
        ("ask", Supported),
        ("accept-edits", Unsupported(NO_SUCH_MODE)),
        ("plan", Supported),
        ("auto", Supported),
        ("never-ask", Supported),
    ]),
    r(
        A::Cursor,
        CURSOR_GUI,
        PERMISSIONS_APPROVAL_MODE,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(argument("--auto, or the plan agent").converted("ask / — / the plan agent / — / --auto"))
    .features(&[
        ("ask", Supported),
        ("accept-edits", Unsupported(NO_SUCH_MODE)),
        ("plan", Supported),
        ("auto", Unsupported(NO_SUCH_MODE)),
        ("never-ask", Supported),
    ]),
    r(
        A::Goose,
        GOOSE,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("GOOSE_MODE").converted("approve / — / — / smart_approve / auto"))
    .features(&[
        ("ask", Supported),
        ("accept-edits", Unsupported(NO_SUCH_MODE)),
        ("plan", Unsupported(NO_SUCH_MODE)),
        ("auto", Supported),
        ("never-ask", Supported),
    ]),
    r(
        A::Grok,
        GROK,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(
        argument("--permission-mode")
            .converted("default / acceptEdits / plan / auto / bypassPermissions"),
    )
    .features(&[
        ("ask", Supported),
        ("accept-edits", Supported),
        ("plan", Supported),
        ("auto", Supported),
        ("never-ask", Supported),
    ]),
    r(
        A::Amp,
        AMP,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("amp.dangerouslyAllowAll").converted("never-ask only"))
    .features(&[
        ("ask", Unsupported(NO_SUCH_MODE)),
        ("accept-edits", Unsupported(NO_SUCH_MODE)),
        ("plan", Unsupported(NO_SUCH_MODE)),
        ("auto", Unsupported(NO_SUCH_MODE)),
        ("never-ask", Supported),
    ]),
    r(
        A::Muse,
        MUSE,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(
        argument("--approval-mode / --permission-profile").converted(
            "--approval-mode untrusted / — / — / --permission-profile :auto-review \
                            / never",
        ),
    )
    .features(&[
        ("ask", Supported),
        ("accept-edits", Unsupported(NO_SUCH_MODE)),
        ("plan", Unsupported(NO_SUCH_MODE)),
        ("auto", Supported),
        ("never-ask", Supported),
    ]),
    r(
        A::Zcode,
        ZCODE,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(setting("the session's mode").converted("guarded / edit / plan / build / yolo"))
    .features(&[
        ("ask", Supported),
        ("accept-edits", Supported),
        ("plan", Supported),
        ("auto", Supported),
        ("never-ask", Supported),
    ]),
    r(
        A::MinimaxCode,
        MINIMAX,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(
        setting("the session's permission mode")
            .converted("default / — / — / auto / bypassPermissions"),
    )
    .features(&[
        ("ask", Supported),
        ("accept-edits", Unsupported(NO_SUCH_MODE)),
        ("plan", Unsupported(NO_SUCH_MODE)),
        ("auto", Supported),
        ("never-ask", Supported),
    ]),
    r(
        A::AntiGravity,
        AGY,
        PERMISSIONS_APPROVAL_MODE,
        Supported,
        PERMISSIONS_TABLE,
    )
    .form(
        setting("the --settings JSON's mode")
            .converted("request-review / accept-edits / plan / auto / always-proceed"),
    )
    .features(&[
        ("ask", Supported),
        ("accept-edits", Supported),
        ("plan", Supported),
        ("auto", Supported),
        ("never-ask", Supported),
    ]),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        PERMISSIONS_APPROVAL_MODE,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- permissions.strict
    r(
        A::Claude,
        CLAUDE,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    r(
        A::Codex,
        CODEX,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    r(
        A::Gemini,
        GEMINI,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    r(A::Qwen, QWEN, PERMISSIONS_STRICT, Supported, STRICT_SECTION),
    r(
        A::Copilot,
        COPILOT,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    r(
        A::CursorCli,
        CURSOR_CLI,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    r(
        A::Opencode,
        OPENCODE,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    r(
        A::Goose,
        GOOSE,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    r(A::Grok, GROK, PERMISSIONS_STRICT, Supported, STRICT_SECTION),
    r(A::Amp, AMP, PERMISSIONS_STRICT, Supported, STRICT_SECTION),
    r(A::Muse, MUSE, PERMISSIONS_STRICT, Supported, STRICT_SECTION),
    r(
        A::Zcode,
        ZCODE,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    r(
        A::AntiGravity,
        AGY,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        PERMISSIONS_STRICT,
        Supported,
        STRICT_SECTION,
    ),
    // ---- effort
    r(
        A::Cursor,
        CURSOR_GUI,
        EFFORT,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Zcode,
        ZCODE,
        EFFORT,
        Unverified("Session-Settings.md does not list ZCode's reasoning effort"),
        MODEL_SECTION,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        EFFORT,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- agents.<agent>.effort
    r(
        A::Cursor,
        CURSOR_GUI,
        "agents.cursor-gui.effort",
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Zcode,
        ZCODE,
        "agents.zcode.effort",
        Unverified("Session-Settings.md does not list ZCode's reasoning effort"),
        MODEL_SECTION,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        "agents.antigravity.effort",
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- agents.<agent>.model
    // The terminal launchers' records (the launcher's model option) are
    // SAC-M7's, in config_facet/session_settings.rs; ZCode's stays here.
    r(
        A::Cursor,
        CURSOR_GUI,
        "agents.cursor-gui.model",
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Zcode,
        ZCODE,
        "agents.zcode.model",
        Partial(
            "only in a launch with an --llm-api endpoint, through the provider file the \
                 launcher writes; ZCode has no model flag",
        ),
        MODEL_LAUNCHERS,
    )
    .form(setting("the provider file the launcher writes")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        "agents.antigravity.model",
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- env
    r(
        A::Cursor,
        CURSOR_GUI,
        ENV,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        ENV,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- context.ignore
    r(
        A::Cursor,
        CURSOR_GUI,
        CONTEXT_IGNORE,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        CONTEXT_IGNORE,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- context.respect-gitignore
    r(
        A::Codex,
        CODEX,
        CONTEXT_RESPECT_GITIGNORE,
        Unverified(
            "Session-Settings.md records no native form of respect-gitignore for this \
                    agent",
        ),
        CONTEXT_SECTION,
    ),
    r(
        A::Qwen,
        QWEN,
        CONTEXT_RESPECT_GITIGNORE,
        Unverified(
            "Session-Settings.md records no native form of respect-gitignore for this \
                    agent",
        ),
        CONTEXT_SECTION,
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        CONTEXT_RESPECT_GITIGNORE,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        CONTEXT_RESPECT_GITIGNORE,
        Unverified(
            "Session-Settings.md records no native form of respect-gitignore for this \
                    agent",
        ),
        CONTEXT_SECTION,
    ),
    r(
        A::Goose,
        GOOSE,
        CONTEXT_RESPECT_GITIGNORE,
        Unverified(
            "Session-Settings.md records no native form of respect-gitignore for this \
                    agent",
        ),
        CONTEXT_SECTION,
    ),
    r(
        A::Amp,
        AMP,
        CONTEXT_RESPECT_GITIGNORE,
        Unverified(
            "Session-Settings.md records no native form of respect-gitignore for this \
                    agent",
        ),
        CONTEXT_SECTION,
    ),
    r(
        A::Muse,
        MUSE,
        CONTEXT_RESPECT_GITIGNORE,
        Unverified(
            "Session-Settings.md records no native form of respect-gitignore for this \
                    agent",
        ),
        CONTEXT_SECTION,
    ),
    r(
        A::Zcode,
        ZCODE,
        CONTEXT_RESPECT_GITIGNORE,
        Unverified(
            "Session-Settings.md records no native form of respect-gitignore for this \
                    agent",
        ),
        CONTEXT_SECTION,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        CONTEXT_RESPECT_GITIGNORE,
        Unverified(
            "Session-Settings.md records no native form of respect-gitignore for this \
                    agent",
        ),
        CONTEXT_SECTION,
    ),
    r(
        A::AntiGravity,
        AGY,
        CONTEXT_RESPECT_GITIGNORE,
        Unverified(
            "Session-Settings.md records no native form of respect-gitignore for this \
                    agent",
        ),
        CONTEXT_SECTION,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        CONTEXT_RESPECT_GITIGNORE,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- telemetry
    r(
        A::Cursor,
        CURSOR_GUI,
        TELEMETRY,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Goose,
        GOOSE,
        TELEMETRY,
        Unverified("Session-Settings.md does not list Goose's telemetry"),
        SWITCHES_SECTION,
    ),
    r(
        A::Zcode,
        ZCODE,
        TELEMETRY,
        Unverified("Session-Settings.md does not list ZCode's telemetry"),
        SWITCHES_SECTION,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        TELEMETRY,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- auto-memory
    r(
        A::Cursor,
        CURSOR_GUI,
        AUTO_MEMORY,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Goose,
        GOOSE,
        AUTO_MEMORY,
        Unverified("Session-Settings.md does not list Goose's memory"),
        SWITCHES_SECTION,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        AUTO_MEMORY,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- commit-attribution
    r(
        A::Qwen,
        QWEN,
        COMMIT_ATTRIBUTION,
        Unverified("Session-Settings.md marks Qwen Code's attribution unverified"),
        SWITCHES_SECTION,
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        COMMIT_ATTRIBUTION,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Goose,
        GOOSE,
        COMMIT_ATTRIBUTION,
        Unverified("Session-Settings.md marks Goose's attribution unverified"),
        SWITCHES_SECTION,
    ),
    r(
        A::Zcode,
        ZCODE,
        COMMIT_ATTRIBUTION,
        Unverified("Session-Settings.md marks ZCode's attribution unverified"),
        SWITCHES_SECTION,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        COMMIT_ATTRIBUTION,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- ui.theme
    r(
        A::Qwen,
        QWEN,
        UI_THEME,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        UI_THEME,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Goose,
        GOOSE,
        UI_THEME,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Zcode,
        ZCODE,
        UI_THEME,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        UI_THEME,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- ui.notifications
    r(
        A::Qwen,
        QWEN,
        UI_NOTIFICATIONS,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        UI_NOTIFICATIONS,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Goose,
        GOOSE,
        UI_NOTIFICATIONS,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Zcode,
        ZCODE,
        UI_NOTIFICATIONS,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        UI_NOTIFICATIONS,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- ui.status-line
    r(
        A::Cursor,
        CURSOR_GUI,
        UI_STATUS_LINE,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Goose,
        GOOSE,
        UI_STATUS_LINE,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Zcode,
        ZCODE,
        UI_STATUS_LINE,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        UI_STATUS_LINE,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
];
