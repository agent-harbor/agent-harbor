// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration facet's records of every key but `commands`
//! (`specs/Agent-Capability-Model.md` § Configuration Facet, Records; the
//! `commands` records are [`super::config_facet::COMMAND_RECORDS`]).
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
//! The upkeep workflow (`specs/Agent-Capability-Model.md` § Automated
//! Capability-Model Upkeep CI Workflow, step (c)) proposes its edits to this
//! file.

use ah_domain_types::AgentSoftware as A;

use super::capabilities::VersionScope;
use super::config_facet::ConfigSupport::{Partial, Supported, Unsupported, Unverified};
use super::config_facet::{
    Basis, ConfigFacetEntry, ConfigSupport, NO_PATHS, NativeForm, ValueMapping, Via,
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
const SUBAGENTS_TABLE: Basis =
    documented("specs/Shared-Agent-Configuration/Subagents.md § Native forms");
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
const ENV_SECTION: Basis =
    documented("specs/Shared-Agent-Configuration/Session-Settings.md § Session environment");
const CONTEXT_SECTION: Basis =
    documented("specs/Shared-Agent-Configuration/Session-Settings.md § Context exclusion");
const SWITCHES_SECTION: Basis =
    documented("specs/Shared-Agent-Configuration/Session-Settings.md § Agent behaviour switches");
const UI_SECTION: Basis =
    documented("specs/Shared-Agent-Configuration/Session-Settings.md § Terminal presentation");
const GUI_UNMEASURED_BASIS: Basis = documented(
    "specs/Shared-Agent-Configuration/ (the GUI launchers are measured on macOS, SAC-M9)",
);

/// The survey's session-settings measurements of 2026-12-04.
const fn session_measured(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: "docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md",
    }
}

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

const fn environment(at: &'static str) -> NativeForm {
    native(Via::Environment, at)
}

impl NativeForm {
    const fn converted(self, conversion: &'static str) -> Self {
        self.mapped(ValueMapping::Converted(conversion))
    }

    const fn inverted(self) -> Self {
        self.mapped(ValueMapping::Inverted)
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
    r(
        A::Claude,
        CLAUDE,
        INSTRUCTIONS,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(file(
        "CLAUDE.md in the session home's .claude/, or --append-system-prompt",
    )),
    r(A::Codex, CODEX, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file("$CODEX_HOME/AGENTS.md")),
    r(
        A::Gemini,
        GEMINI,
        INSTRUCTIONS,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(file("GEMINI.md in the session's .gemini/")),
    r(A::Qwen, QWEN, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file("QWEN.md in the session's .qwen/")),
    r(
        A::Copilot,
        COPILOT,
        INSTRUCTIONS,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(file("$COPILOT_HOME/copilot-instructions.md")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        INSTRUCTIONS,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(argument(
        "Agent Harbor's system-prompt delivery (lite append): no user-level \
                        instruction file on disk",
    )),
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
    .form(file(
        "AGENTS.md in the session's config directory, or instructions: [...]",
    )),
    r(A::Goose, GOOSE, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file(".goosehints in the session's config directory")),
    r(A::Grok, GROK, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file("$GROK_HOME/rules/<name>.md")),
    r(A::Amp, AMP, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file("AGENTS.md in the session's ~/.config/amp/")),
    r(
        A::Muse,
        MUSE,
        INSTRUCTIONS,
        Unverified("AGENTS.md-based; the table marks it unverified"),
        INSTRUCTIONS_TABLE,
    ),
    r(A::Zcode, ZCODE, INSTRUCTIONS, Supported, INSTRUCTIONS_TABLE)
        .form(file("~/.zcode/AGENTS.md in the session home")),
    r(
        A::MinimaxCode,
        MINIMAX,
        INSTRUCTIONS,
        Unverified("AGENTS.md-based; the table marks it unverified"),
        INSTRUCTIONS_TABLE,
    ),
    r(
        A::AntiGravity,
        AGY,
        INSTRUCTIONS,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(file("AGENTS.md in the session's ~/.gemini/")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        INSTRUCTIONS,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- instructions.agents-md
    r(
        A::Claude,
        CLAUDE,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(file(
        "an @AGENTS.md import in the delivered user-level CLAUDE.md, when the \
                    workspace has both files",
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
        INSTRUCTIONS_TABLE,
    )
    .form(setting("context.fileName including AGENTS.md")),
    r(
        A::Qwen,
        QWEN,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(setting("context.fileName including AGENTS.md")),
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
    r(
        A::Goose,
        GOOSE,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        INSTRUCTIONS_TABLE,
    )
    .form(environment("CONTEXT_FILE_NAMES including AGENTS.md")),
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
    r(A::Claude, CLAUDE, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(file(".claude/rules/<name>.md with paths:"))
        .features(&[
            ("always", Supported),
            ("paths", Supported),
            ("model-decision", Unsupported(NO_SUCH_APPLY)),
            ("manual", Unsupported(NO_SUCH_APPLY)),
        ]),
    r(A::Codex, CODEX, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(file(
            "folded into $CODEX_HOME/AGENTS.md (Codex rules/ are command policy)",
        ))
        .features(&[
            ("always", Supported),
            ("paths", Unsupported(NOT_APPLIED_ALWAYS)),
            ("model-decision", Unsupported(NOT_APPLIED_ALWAYS)),
            ("manual", Unsupported(NOT_APPLIED_ALWAYS)),
        ]),
    r(A::Gemini, GEMINI, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(file("folded into GEMINI.md"))
        .features(&[
            ("always", Supported),
            ("paths", Unsupported(NOT_APPLIED_ALWAYS)),
            ("model-decision", Unsupported(NOT_APPLIED_ALWAYS)),
            ("manual", Unsupported(NOT_APPLIED_ALWAYS)),
        ]),
    r(A::Qwen, QWEN, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(file("folded into QWEN.md"))
        .features(&[
            ("always", Supported),
            ("paths", Unsupported(NOT_APPLIED_ALWAYS)),
            ("model-decision", Unsupported(NOT_APPLIED_ALWAYS)),
            ("manual", Unsupported(NOT_APPLIED_ALWAYS)),
        ]),
    r(A::Copilot, COPILOT, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(file(
            "$COPILOT_HOME/instructions/<name>.instructions.md with applyTo:",
        ))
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
    .form(file(".cursor/rules/<name>.mdc (delivery rule 3)"))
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
        .form(file("folded into the session's AGENTS.md"))
        .features(&[
            ("always", Supported),
            ("paths", Unsupported(NOT_APPLIED_ALWAYS)),
            ("model-decision", Unsupported(NOT_APPLIED_ALWAYS)),
            ("manual", Unsupported(NOT_APPLIED_ALWAYS)),
        ]),
    r(A::Goose, GOOSE, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(file("folded into .goosehints"))
        .features(&[
            ("always", Supported),
            ("paths", Unsupported(NOT_APPLIED_ALWAYS)),
            ("model-decision", Unsupported(NOT_APPLIED_ALWAYS)),
            ("manual", Unsupported(NOT_APPLIED_ALWAYS)),
        ]),
    r(A::Grok, GROK, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(file("$GROK_HOME/rules/<name>.md (always loaded)"))
        .features(&[
            ("always", Supported),
            ("paths", Unsupported(NO_SUCH_APPLY)),
            ("model-decision", Unsupported(NO_SUCH_APPLY)),
            ("manual", Unsupported(NO_SUCH_APPLY)),
        ]),
    r(A::Amp, AMP, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(file("included files with globs:"))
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
        .form(file("folded into ~/.zcode/AGENTS.md"))
        .features(&[
            ("always", Supported),
            ("paths", Unsupported(NOT_APPLIED_ALWAYS)),
            ("model-decision", Unsupported(NOT_APPLIED_ALWAYS)),
            ("manual", Unsupported(NOT_APPLIED_ALWAYS)),
        ]),
    r(
        A::MinimaxCode,
        MINIMAX,
        RULES,
        Unverified("the table marks MiniMax Code's rules unverified"),
        INSTRUCTIONS_TABLE,
    ),
    r(A::AntiGravity, AGY, RULES, Supported, INSTRUCTIONS_TABLE)
        .form(file(
            "config/rules/<name>.md with trigger: in the session's ~/.gemini/",
        ))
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
    // ---- subagents
    r(A::Claude, CLAUDE, SUBAGENTS, Supported, SUBAGENTS_TABLE).form(argument("--agents '<json>'")),
    r(A::Codex, CODEX, SUBAGENTS, Supported, SUBAGENTS_TABLE)
        .form(file("$CODEX_HOME/agents/<name>.toml"))
        .features(&[("tools", Partial("Codex has no per-agent tool list"))]),
    r(A::Gemini, GEMINI, SUBAGENTS, Supported, SUBAGENTS_TABLE)
        .form(file("agents/<name>.md in the session's .gemini/")),
    r(A::Qwen, QWEN, SUBAGENTS, Supported, SUBAGENTS_TABLE)
        .form(file("agents/<name>.md in the session's .qwen/")),
    r(A::Copilot, COPILOT, SUBAGENTS, Supported, SUBAGENTS_TABLE)
        .form(file("$COPILOT_HOME/agents/<name>.agent.md")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        SUBAGENTS,
        Supported,
        SUBAGENTS_TABLE,
    )
    .form(file(".cursor/agents/<name>.md (delivery rule 3)"))
    .features(&[("tools", Partial("the tool list becomes readonly only"))]),
    r(
        A::Cursor,
        CURSOR_GUI,
        SUBAGENTS,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(A::Opencode, OPENCODE, SUBAGENTS, Supported, SUBAGENTS_TABLE).form(file(
        "agents/<name>.md in the session's config directory, mode: subagent",
    )),
    r(
        A::Goose,
        GOOSE,
        SUBAGENTS,
        Unsupported("Goose has recipes, not custom subagents"),
        SUBAGENTS_TABLE,
    ),
    r(A::Grok, GROK, SUBAGENTS, Supported, SUBAGENTS_TABLE).form(argument("--agents '<json>'")),
    r(
        A::Amp,
        AMP,
        SUBAGENTS,
        Unsupported("Amp has custom subagents only in plugin code"),
        SUBAGENTS_TABLE,
    ),
    r(
        A::Muse,
        MUSE,
        SUBAGENTS,
        Unverified("the table marks Muse's --agents '<json>' unverified"),
        SUBAGENTS_TABLE,
    )
    .form(argument("--agents '<json>'")),
    r(
        A::Zcode,
        ZCODE,
        SUBAGENTS,
        Unsupported("ZCode documents no custom subagents"),
        SUBAGENTS_TABLE,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        SUBAGENTS,
        Unsupported("MiniMax Code documents no custom subagents"),
        SUBAGENTS_TABLE,
    ),
    r(A::AntiGravity, AGY, SUBAGENTS, Supported, SUBAGENTS_TABLE)
        .form(file("config/agents/<name>.md in the session's ~/.gemini/")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        SUBAGENTS,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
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
        A::Claude,
        CLAUDE,
        EFFORT,
        Supported,
        session_measured("2.1.322 (Claude Code)"),
    )
    .form(argument("--effort")),
    r(
        A::Codex,
        CODEX,
        EFFORT,
        Supported,
        session_measured("codex-cli 0.167.1"),
    )
    .form(setting("model_reasoning_effort")),
    r(
        A::Gemini,
        GEMINI,
        EFFORT,
        Unsupported("Gemini CLI has only a raw thinkingConfig model override"),
        session_measured("0.68.0"),
    ),
    r(
        A::Qwen,
        QWEN,
        EFFORT,
        Unsupported("Qwen Code has no reasoning-effort setting"),
        MODEL_SECTION,
    ),
    r(
        A::Copilot,
        COPILOT,
        EFFORT,
        Supported,
        session_measured("1.0.105"),
    )
    .form(argument("--reasoning-effort")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        EFFORT,
        Unverified("the effort= model parameter's values come from the server per model"),
        session_measured("2026.10.22-27dcf5f"),
    )
    .form(argument("--model 'id[effort=<level>]'").converted("the model's own effort values")),
    r(
        A::Cursor,
        CURSOR_GUI,
        EFFORT,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        EFFORT,
        Supported,
        session_measured("1.19.5"),
    )
    .form(argument("--variant")),
    r(
        A::Goose,
        GOOSE,
        EFFORT,
        Unsupported("Goose has no reasoning-effort setting"),
        MODEL_SECTION,
    ),
    r(A::Grok, GROK, EFFORT, Supported, session_measured("1.0.77"))
        .form(argument("--reasoning-effort")),
    r(
        A::Amp,
        AMP,
        EFFORT,
        Partial(
            "--mode has low, medium and high; xhigh and max become ultra, and a mode also \
                 chooses the model, system prompt and tools",
        ),
        session_measured("0.0.1794369644"),
    )
    .form(argument("--mode").converted("xhigh and max → ultra")),
    r(A::Muse, MUSE, EFFORT, Supported, session_measured("1.4.15"))
        .form(argument("--reasoning-effort")),
    r(
        A::Zcode,
        ZCODE,
        EFFORT,
        Unverified("Session-Settings.md does not list ZCode's reasoning effort"),
        MODEL_SECTION,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        EFFORT,
        Unverified("defaultModelThinking.effort is checked only after login"),
        session_measured("0.7.6"),
    )
    .form(setting("defaultModelThinking.effort")),
    r(
        A::AntiGravity,
        AGY,
        EFFORT,
        Supported,
        session_measured("1.5.5"),
    )
    .form(argument("--effort")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        EFFORT,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- agents.<agent>.effort
    r(
        A::Claude,
        CLAUDE,
        "agents.claude.effort",
        Supported,
        session_measured("2.1.322 (Claude Code)"),
    )
    .form(argument("--effort")),
    r(
        A::Codex,
        CODEX,
        "agents.codex.effort",
        Supported,
        session_measured("codex-cli 0.167.1"),
    )
    .form(setting("model_reasoning_effort")),
    r(
        A::Gemini,
        GEMINI,
        "agents.gemini.effort",
        Unsupported("Gemini CLI has only a raw thinkingConfig model override"),
        session_measured("0.68.0"),
    ),
    r(
        A::Qwen,
        QWEN,
        "agents.qwen.effort",
        Unsupported("Qwen Code has no reasoning-effort setting"),
        MODEL_SECTION,
    ),
    r(
        A::Copilot,
        COPILOT,
        "agents.copilot.effort",
        Supported,
        session_measured("1.0.105"),
    )
    .form(argument("--reasoning-effort")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        "agents.cursor-cli.effort",
        Unverified("the effort= model parameter's values come from the server per model"),
        session_measured("2026.10.22-27dcf5f"),
    )
    .form(argument("--model 'id[effort=<level>]'").converted("the model's own effort values")),
    r(
        A::Cursor,
        CURSOR_GUI,
        "agents.cursor-gui.effort",
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        "agents.opencode.effort",
        Supported,
        session_measured("1.19.5"),
    )
    .form(argument("--variant")),
    r(
        A::Goose,
        GOOSE,
        "agents.goose.effort",
        Unsupported("Goose has no reasoning-effort setting"),
        MODEL_SECTION,
    ),
    r(
        A::Grok,
        GROK,
        "agents.grok.effort",
        Supported,
        session_measured("1.0.77"),
    )
    .form(argument("--reasoning-effort")),
    r(
        A::Amp,
        AMP,
        "agents.amp.effort",
        Partial(
            "--mode has low, medium and high; xhigh and max become ultra, and a mode also \
                 chooses the model, system prompt and tools",
        ),
        session_measured("0.0.1794369644"),
    )
    .form(argument("--mode").converted("xhigh and max → ultra")),
    r(
        A::Muse,
        MUSE,
        "agents.muse.effort",
        Supported,
        session_measured("1.4.15"),
    )
    .form(argument("--reasoning-effort")),
    r(
        A::Zcode,
        ZCODE,
        "agents.zcode.effort",
        Unverified("Session-Settings.md does not list ZCode's reasoning effort"),
        MODEL_SECTION,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        "agents.minimax-code.effort",
        Unverified("defaultModelThinking.effort is checked only after login"),
        session_measured("0.7.6"),
    )
    .form(setting("defaultModelThinking.effort")),
    r(
        A::AntiGravity,
        AGY,
        "agents.agy.effort",
        Supported,
        session_measured("1.5.5"),
    )
    .form(argument("--effort")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        "agents.antigravity.effort",
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- agents.<agent>.model
    // A `measured` record rests on the survey's measurement that the agent
    // takes a model default (Session-Settings-Measurements.md § Secondary,
    // which names its setting); the form is the flag the agent's launcher
    // passes (`cmd.arg("--model")` in crates/ah-agents/src/<agent>.rs, `-m`
    // for Grok Build), which is how Agent Harbor delivers the value.
    r(
        A::Claude,
        CLAUDE,
        "agents.claude.model",
        Supported,
        session_measured("2.1.322 (Claude Code)"),
    )
    .form(argument("--model")),
    r(
        A::Codex,
        CODEX,
        "agents.codex.model",
        Supported,
        session_measured("codex-cli 0.167.1"),
    )
    .form(argument("--model")),
    r(
        A::Gemini,
        GEMINI,
        "agents.gemini.model",
        Supported,
        session_measured("0.68.0"),
    )
    .form(argument("--model")),
    r(
        A::Qwen,
        QWEN,
        "agents.qwen.model",
        Supported,
        MODEL_LAUNCHERS,
    )
    .form(argument("--model")),
    r(
        A::Copilot,
        COPILOT,
        "agents.copilot.model",
        Supported,
        session_measured("1.0.105"),
    )
    .form(argument("--model")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        "agents.cursor-cli.model",
        Supported,
        session_measured("2026.10.22-27dcf5f"),
    )
    .form(argument("--model")),
    r(
        A::Cursor,
        CURSOR_GUI,
        "agents.cursor-gui.model",
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        "agents.opencode.model",
        Supported,
        session_measured("1.19.5"),
    )
    .form(argument("--model").converted("<provider>/<model>")),
    r(
        A::Goose,
        GOOSE,
        "agents.goose.model",
        Supported,
        MODEL_LAUNCHERS,
    )
    .form(environment("GOOSE_MODEL")),
    r(
        A::Grok,
        GROK,
        "agents.grok.model",
        Supported,
        session_measured("1.0.77"),
    )
    .form(argument("-m")),
    r(
        A::Amp,
        AMP,
        "agents.amp.model",
        Unsupported("Amp chooses its model through a mode, and has no model setting"),
        session_measured("0.0.1794369644"),
    ),
    r(
        A::Muse,
        MUSE,
        "agents.muse.model",
        Supported,
        session_measured("1.4.15"),
    )
    .form(argument("--model")),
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
        A::MinimaxCode,
        MINIMAX,
        "agents.minimax-code.model",
        Supported,
        session_measured("0.7.6"),
    )
    .form(argument("--model")),
    r(
        A::AntiGravity,
        AGY,
        "agents.agy.model",
        Supported,
        session_measured("1.5.5"),
    )
    .form(argument("--model")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        "agents.antigravity.model",
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- env
    r(A::Claude, CLAUDE, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::Codex, CODEX, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::Gemini, GEMINI, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::Qwen, QWEN, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::Copilot, COPILOT, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::CursorCli, CURSOR_CLI, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(
        A::Cursor,
        CURSOR_GUI,
        ENV,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(A::Opencode, OPENCODE, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::Goose, GOOSE, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::Grok, GROK, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::Amp, AMP, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::Muse, MUSE, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::Zcode, ZCODE, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::MinimaxCode, MINIMAX, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(A::AntiGravity, AGY, ENV, Supported, ENV_SECTION)
        .form(environment("the agent process's environment")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        ENV,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- context.ignore
    r(
        A::Claude,
        CLAUDE,
        CONTEXT_IGNORE,
        Supported,
        session_measured("2.1.322 (Claude Code)"),
    )
    .form(setting(
        "deny Read(...) rules in the session's --settings file",
    )),
    r(
        A::Codex,
        CODEX,
        CONTEXT_IGNORE,
        Unsupported("the agent reads no configurable ignore file and has no path-scoped deny rule"),
        session_measured("codex-cli 0.167.1"),
    ),
    r(
        A::Gemini,
        GEMINI,
        CONTEXT_IGNORE,
        Supported,
        session_measured("0.68.0"),
    )
    .form(setting(
        "context.fileFiltering.customIgnoreFilePaths, naming a session-private \
                       ignore file",
    )),
    r(A::Qwen, QWEN, CONTEXT_IGNORE, Supported, CONTEXT_SECTION).form(setting(
        "customIgnoreFiles, naming a session-private ignore file",
    )),
    r(
        A::Copilot,
        COPILOT,
        CONTEXT_IGNORE,
        Supported,
        CONTEXT_SECTION,
    )
    .form(argument("--deny-tool read(...)")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        CONTEXT_IGNORE,
        Supported,
        session_measured("2026.10.22-27dcf5f"),
    )
    .form(setting(
        "deny Read(...) rules in the session's cli-config.json",
    )),
    r(
        A::Cursor,
        CURSOR_GUI,
        CONTEXT_IGNORE,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        CONTEXT_IGNORE,
        Supported,
        session_measured("1.19.5"),
    )
    .form(setting("permission.read deny rules")),
    r(
        A::Goose,
        GOOSE,
        CONTEXT_IGNORE,
        Unsupported("the agent reads no configurable ignore file and has no path-scoped deny rule"),
        CONTEXT_SECTION,
    ),
    r(
        A::Grok,
        GROK,
        CONTEXT_IGNORE,
        Supported,
        session_measured("1.0.77"),
    )
    .form(argument("--deny Read(...)")),
    r(
        A::Amp,
        AMP,
        CONTEXT_IGNORE,
        Supported,
        session_measured("0.0.1794369644"),
    )
    .form(setting("amp.permissions with action: \"reject\"")),
    r(
        A::Muse,
        MUSE,
        CONTEXT_IGNORE,
        Unsupported("the agent reads no configurable ignore file and has no path-scoped deny rule"),
        session_measured("1.4.15"),
    ),
    r(
        A::Zcode,
        ZCODE,
        CONTEXT_IGNORE,
        Unsupported("the agent reads no configurable ignore file and has no path-scoped deny rule"),
        CONTEXT_SECTION,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        CONTEXT_IGNORE,
        Unsupported("the agent reads no configurable ignore file and has no path-scoped deny rule"),
        session_measured("0.7.6"),
    ),
    r(
        A::AntiGravity,
        AGY,
        CONTEXT_IGNORE,
        Unverified("agy accepts a permissions.deny key but checks the rule text only after login"),
        session_measured("1.5.5"),
    )
    .form(setting("permissions.deny")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        CONTEXT_IGNORE,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- context.respect-gitignore
    r(
        A::Claude,
        CLAUDE,
        CONTEXT_RESPECT_GITIGNORE,
        Partial("respectGitignore affects only the file picker"),
        session_measured("2.1.322 (Claude Code)"),
    )
    .form(setting("respectGitignore")),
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
        A::Gemini,
        GEMINI,
        CONTEXT_RESPECT_GITIGNORE,
        Supported,
        session_measured("0.68.0"),
    )
    .form(setting("context.fileFiltering.respectGitIgnore")),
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
        A::Copilot,
        COPILOT,
        CONTEXT_RESPECT_GITIGNORE,
        Partial("respectGitignore affects only the @ picker"),
        session_measured("1.0.105"),
    )
    .form(setting("respectGitignore")),
    r(
        A::CursorCli,
        CURSOR_CLI,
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
        A::Grok,
        GROK,
        CONTEXT_RESPECT_GITIGNORE,
        Supported,
        session_measured("1.0.77"),
    )
    .form(setting("[tools] respect_gitignore")),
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
        A::Claude,
        CLAUDE,
        TELEMETRY,
        Supported,
        session_measured("2.1.322 (Claude Code)"),
    )
    .form(environment("DISABLE_TELEMETRY").converted("false → DISABLE_TELEMETRY=1")),
    r(
        A::Codex,
        CODEX,
        TELEMETRY,
        Supported,
        session_measured("codex-cli 0.167.1"),
    )
    .form(setting("analytics.enabled")),
    r(
        A::Gemini,
        GEMINI,
        TELEMETRY,
        Supported,
        session_measured("0.68.0"),
    )
    .form(setting("privacy.usageStatisticsEnabled")),
    r(A::Qwen, QWEN, TELEMETRY, Supported, SWITCHES_SECTION).form(setting("telemetry")),
    r(
        A::Copilot,
        COPILOT,
        TELEMETRY,
        Partial("client-side only"),
        session_measured("1.0.105"),
    )
    .form(argument("--disable-client-telemetry").converted("false → the flag")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        TELEMETRY,
        Unsupported("privacy mode is an account setting"),
        session_measured("2026.10.22-27dcf5f"),
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        TELEMETRY,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        TELEMETRY,
        Unsupported("OpenCode has no telemetry switch"),
        session_measured("1.19.5"),
    ),
    r(
        A::Goose,
        GOOSE,
        TELEMETRY,
        Unverified("Session-Settings.md does not list Goose's telemetry"),
        SWITCHES_SECTION,
    ),
    r(
        A::Grok,
        GROK,
        TELEMETRY,
        Supported,
        session_measured("1.0.77"),
    )
    .form(setting("[features] telemetry").converted("false → \"off\"")),
    r(
        A::Amp,
        AMP,
        TELEMETRY,
        Unsupported("Amp has no telemetry switch"),
        session_measured("0.0.1794369644"),
    ),
    r(
        A::Muse,
        MUSE,
        TELEMETRY,
        Supported,
        session_measured("1.4.15"),
    )
    .form(setting("telemetry.enabled")),
    r(
        A::Zcode,
        ZCODE,
        TELEMETRY,
        Unverified("Session-Settings.md does not list ZCode's telemetry"),
        SWITCHES_SECTION,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        TELEMETRY,
        Unverified("MiniMax Code has only dataContribution.enabled and MCODE_DISABLE_EVAL_CAPTURE"),
        session_measured("0.7.6"),
    ),
    r(
        A::AntiGravity,
        AGY,
        TELEMETRY,
        Unverified("/config has the switch, but its settings key is unknown"),
        session_measured("1.5.5"),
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
        A::Claude,
        CLAUDE,
        AUTO_MEMORY,
        Supported,
        session_measured("2.1.322 (Claude Code)"),
    )
    .form(setting("autoMemoryEnabled")),
    r(
        A::Codex,
        CODEX,
        AUTO_MEMORY,
        Supported,
        session_measured("codex-cli 0.167.1"),
    )
    .form(setting("features.memories")),
    r(
        A::Gemini,
        GEMINI,
        AUTO_MEMORY,
        Supported,
        session_measured("0.68.0"),
    )
    .form(setting("experimental.autoMemory")),
    r(A::Qwen, QWEN, AUTO_MEMORY, Supported, SWITCHES_SECTION)
        .form(setting("memory.enableManagedAutoMemory")),
    r(
        A::Copilot,
        COPILOT,
        AUTO_MEMORY,
        Supported,
        session_measured("1.0.105"),
    )
    .form(setting("memory")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        AUTO_MEMORY,
        Unsupported("the Cursor CLI has no memory switch"),
        session_measured("2026.10.22-27dcf5f"),
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        AUTO_MEMORY,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        AUTO_MEMORY,
        Unsupported("OpenCode has no memory switch"),
        session_measured("1.19.5"),
    ),
    r(
        A::Goose,
        GOOSE,
        AUTO_MEMORY,
        Unverified("Session-Settings.md does not list Goose's memory"),
        SWITCHES_SECTION,
    ),
    r(
        A::Grok,
        GROK,
        AUTO_MEMORY,
        Supported,
        session_measured("1.0.77"),
    )
    .form(setting("[memory] enabled")),
    r(
        A::Amp,
        AMP,
        AUTO_MEMORY,
        Unsupported("Amp has no memory switch"),
        session_measured("0.0.1794369644"),
    ),
    r(
        A::Muse,
        MUSE,
        AUTO_MEMORY,
        Unsupported("Muse has memory tools but no switch"),
        session_measured("1.4.15"),
    ),
    r(A::Zcode, ZCODE, AUTO_MEMORY, Supported, SWITCHES_SECTION).form(setting("features.memory")),
    r(
        A::MinimaxCode,
        MINIMAX,
        AUTO_MEMORY,
        Unverified("memory.enabled and beta.autoMemory are checked only after login"),
        session_measured("0.7.6"),
    ),
    r(
        A::AntiGravity,
        AGY,
        AUTO_MEMORY,
        Unsupported("agy has no memory switch"),
        session_measured("1.5.5"),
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
        A::Claude,
        CLAUDE,
        COMMIT_ATTRIBUTION,
        Supported,
        session_measured("2.1.322 (Claude Code)"),
    )
    .form(setting("attribution").converted("none → {commit: \"\", pr: \"\"}")),
    r(
        A::Codex,
        CODEX,
        COMMIT_ATTRIBUTION,
        Unsupported(
            "account-controlled: Codex adds a co-author trailer under the ChatGPT \
                     workspace's commit_attribution_enabled claim and has no local switch",
        ),
        session_measured("codex-cli 0.167.1"),
    ),
    r(
        A::Gemini,
        GEMINI,
        COMMIT_ATTRIBUTION,
        Supported,
        session_measured("0.68.0"),
    ),
    r(
        A::Qwen,
        QWEN,
        COMMIT_ATTRIBUTION,
        Unverified("Session-Settings.md marks Qwen Code's attribution unverified"),
        SWITCHES_SECTION,
    ),
    r(
        A::Copilot,
        COPILOT,
        COMMIT_ATTRIBUTION,
        Supported,
        session_measured("1.0.105"),
    )
    .form(setting("includeCoAuthoredBy").inverted()),
    r(
        A::CursorCli,
        CURSOR_CLI,
        COMMIT_ATTRIBUTION,
        Supported,
        session_measured("2026.10.22-27dcf5f"),
    )
    .form(
        setting("attribution")
            .converted("none → {attributeCommitsToAgent: false, attributePRsToAgent: false}"),
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        COMMIT_ATTRIBUTION,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        COMMIT_ATTRIBUTION,
        Supported,
        session_measured("1.19.5"),
    ),
    r(
        A::Goose,
        GOOSE,
        COMMIT_ATTRIBUTION,
        Unverified("Session-Settings.md marks Goose's attribution unverified"),
        SWITCHES_SECTION,
    ),
    r(
        A::Grok,
        GROK,
        COMMIT_ATTRIBUTION,
        Supported,
        session_measured("1.0.77"),
    ),
    r(
        A::Amp,
        AMP,
        COMMIT_ATTRIBUTION,
        Supported,
        session_measured("0.0.1794369644"),
    )
    .form(
        setting("amp.git.commit.coauthor.enabled and amp.git.commit.ampThread.enabled")
            .converted("none → both false"),
    ),
    r(
        A::Muse,
        MUSE,
        COMMIT_ATTRIBUTION,
        Supported,
        session_measured("1.4.15"),
    ),
    r(
        A::Zcode,
        ZCODE,
        COMMIT_ATTRIBUTION,
        Unverified("Session-Settings.md marks ZCode's attribution unverified"),
        SWITCHES_SECTION,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        COMMIT_ATTRIBUTION,
        Supported,
        session_measured("0.7.6"),
    ),
    r(
        A::AntiGravity,
        AGY,
        COMMIT_ATTRIBUTION,
        Supported,
        session_measured("1.5.5"),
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
        A::Claude,
        CLAUDE,
        UI_THEME,
        Supported,
        session_measured("2.1.322 (Claude Code)"),
    )
    .form(setting("theme").converted("the nearest theme")),
    r(
        A::Codex,
        CODEX,
        UI_THEME,
        Supported,
        session_measured("codex-cli 0.167.1"),
    )
    .form(setting("tui.theme").converted("the nearest theme")),
    r(
        A::Gemini,
        GEMINI,
        UI_THEME,
        Supported,
        session_measured("0.68.0"),
    )
    .form(setting("ui.theme").converted("the nearest theme")),
    r(
        A::Qwen,
        QWEN,
        UI_THEME,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Copilot,
        COPILOT,
        UI_THEME,
        Partial("Copilot's themes have no dark or light value"),
        session_measured("1.0.105"),
    )
    .form(setting("theme").converted("the nearest theme")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        UI_THEME,
        Unsupported("the Cursor CLI has no theme setting"),
        session_measured("2026.10.22-27dcf5f"),
    ),
    r(
        A::Cursor,
        CURSOR_GUI,
        UI_THEME,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        UI_THEME,
        Supported,
        session_measured("1.19.5"),
    )
    .form(setting("theme in tui.json").converted("the nearest theme")),
    r(
        A::Goose,
        GOOSE,
        UI_THEME,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Grok,
        GROK,
        UI_THEME,
        Supported,
        session_measured("1.0.77"),
    )
    .form(setting("[ui] theme").converted("the nearest theme")),
    r(
        A::Amp,
        AMP,
        UI_THEME,
        Unsupported("no theme setting was found in Amp"),
        session_measured("0.0.1794369644"),
    ),
    r(
        A::Muse,
        MUSE,
        UI_THEME,
        Supported,
        session_measured("1.4.15"),
    )
    .form(setting("tui.terminal_background")),
    r(
        A::Zcode,
        ZCODE,
        UI_THEME,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        UI_THEME,
        Supported,
        session_measured("0.7.6"),
    )
    .form(
        setting("a <name>/light or <name>/dark theme id")
            .converted("dark → <name>/dark, light → <name>/light"),
    ),
    r(
        A::AntiGravity,
        AGY,
        UI_THEME,
        Unsupported("agy reports theme and colorTheme as unknown settings"),
        session_measured("1.5.5"),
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
        A::Claude,
        CLAUDE,
        UI_NOTIFICATIONS,
        Unverified(
            "preferredNotifChannel is in Claude Code's global config, not verified in \
                    settings.json",
        ),
        session_measured("2.1.322 (Claude Code)"),
    )
    .form(setting("preferredNotifChannel")),
    r(
        A::Codex,
        CODEX,
        UI_NOTIFICATIONS,
        Supported,
        session_measured("codex-cli 0.167.1"),
    )
    .form(setting("tui.notifications")),
    r(
        A::Gemini,
        GEMINI,
        UI_NOTIFICATIONS,
        Supported,
        session_measured("0.68.0"),
    )
    .form(setting("general.enableNotifications")),
    r(
        A::Qwen,
        QWEN,
        UI_NOTIFICATIONS,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Copilot,
        COPILOT,
        UI_NOTIFICATIONS,
        Supported,
        session_measured("1.0.105"),
    )
    .form(setting("notifications and beep")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        UI_NOTIFICATIONS,
        Supported,
        session_measured("2026.10.22-27dcf5f"),
    )
    .form(setting("notifications")),
    r(
        A::Cursor,
        CURSOR_GUI,
        UI_NOTIFICATIONS,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        UI_NOTIFICATIONS,
        Supported,
        session_measured("1.19.5"),
    )
    .form(setting("attention.notifications in tui.json")),
    r(
        A::Goose,
        GOOSE,
        UI_NOTIFICATIONS,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Grok,
        GROK,
        UI_NOTIFICATIONS,
        Unverified("grok inspect calls [ui.notifications] method unrecognized"),
        session_measured("1.0.77"),
    )
    .form(setting("[ui.notifications] method")),
    r(
        A::Amp,
        AMP,
        UI_NOTIFICATIONS,
        Supported,
        session_measured("0.0.1794369644"),
    )
    .form(argument("--no-notifications").converted("false → the flag")),
    r(
        A::Muse,
        MUSE,
        UI_NOTIFICATIONS,
        Unsupported("Muse has no notifications off switch"),
        session_measured("1.4.15"),
    ),
    r(
        A::Zcode,
        ZCODE,
        UI_NOTIFICATIONS,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        UI_NOTIFICATIONS,
        Unverified("tui.notifications is found only in the bundle"),
        session_measured("0.7.6"),
    )
    .form(setting("tui.notifications")),
    r(
        A::AntiGravity,
        AGY,
        UI_NOTIFICATIONS,
        Supported,
        session_measured("1.5.5"),
    )
    .form(setting("notifications")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        UI_NOTIFICATIONS,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    // ---- ui.status-line
    r(
        A::Claude,
        CLAUDE,
        UI_STATUS_LINE,
        Supported,
        session_measured("2.1.322 (Claude Code)"),
    )
    .form(setting("statusLine {type: \"command\", command}")),
    r(
        A::Codex,
        CODEX,
        UI_STATUS_LINE,
        Unsupported("Codex's tui.status_line lists built-in items only"),
        session_measured("codex-cli 0.167.1"),
    ),
    r(
        A::Gemini,
        GEMINI,
        UI_STATUS_LINE,
        Unsupported("Gemini CLI has no status-line command"),
        session_measured("0.68.0"),
    ),
    r(A::Qwen, QWEN, UI_STATUS_LINE, Supported, UI_SECTION).form(setting("ui.statusLine")),
    r(
        A::Copilot,
        COPILOT,
        UI_STATUS_LINE,
        Supported,
        session_measured("1.0.105"),
    )
    .form(setting("statusLine {type: \"command\", command}")),
    r(
        A::CursorCli,
        CURSOR_CLI,
        UI_STATUS_LINE,
        Supported,
        session_measured("2026.10.22-27dcf5f"),
    )
    .form(setting("statusLine {type: \"command\", command}")),
    r(
        A::Cursor,
        CURSOR_GUI,
        UI_STATUS_LINE,
        Unverified(CURSOR_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
    r(
        A::Opencode,
        OPENCODE,
        UI_STATUS_LINE,
        Unsupported("OpenCode has no status-line command"),
        session_measured("1.19.5"),
    ),
    r(
        A::Goose,
        GOOSE,
        UI_STATUS_LINE,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::Grok,
        GROK,
        UI_STATUS_LINE,
        Supported,
        session_measured("1.0.77"),
    )
    .form(setting("[ui.status_line] type = \"command\", command")),
    r(
        A::Amp,
        AMP,
        UI_STATUS_LINE,
        Unverified("no status-line setting was found in Amp"),
        session_measured("0.0.1794369644"),
    ),
    r(
        A::Muse,
        MUSE,
        UI_STATUS_LINE,
        Unsupported("Muse refuses status_line.command"),
        session_measured("1.4.15"),
    ),
    r(
        A::Zcode,
        ZCODE,
        UI_STATUS_LINE,
        Unverified("Session-Settings.md does not list this agent"),
        UI_SECTION,
    ),
    r(
        A::MinimaxCode,
        MINIMAX,
        UI_STATUS_LINE,
        Unverified("tui.customStatusLine.command is found only in the bundle"),
        session_measured("0.7.6"),
    )
    .form(setting("tui.customStatusLine.command")),
    r(
        A::AntiGravity,
        AGY,
        UI_STATUS_LINE,
        Unverified("agy's statusLine object was not checked before login"),
        session_measured("1.5.5"),
    )
    .form(setting("statusLine")),
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        UI_STATUS_LINE,
        Unverified(ANTIGRAVITY_GUI_UNMEASURED),
        GUI_UNMEASURED_BASIS,
    ),
];
