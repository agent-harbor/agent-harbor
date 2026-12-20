// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration facet's records of every key but `commands`,
//! `subagents` and `permissions.*` (`specs/Agent-Capability-Model.md`
//! § Configuration Facet, Records; those are
//! [`super::config_facet::COMMAND_RECORDS`],
//! [`super::config_facet::SUBAGENT_RECORDS`] and
//! [`super::config_facet::PERMISSION_RECORDS`]).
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
//! version in the survey) and ZCode (never run: running it opens its desktop
//! application, so its launch has no version) are `Any`; the GUI
//! launchers' `commands` and `rules` hold from the release SAC-M9 measured
//! (the Antigravity GUI's `commands` from 2.39.0 and `rules` from 2.41.1,
//! the first release all four rule triggers were observed on; the Cursor
//! GUI's from 3.35.4), and
//! their other records are `Any`: the Antigravity GUI's session settings
//! `unsupported` (the launcher starts the one shared application with no
//! setting of the session's), the rest `unverified`. The `skills` and `mcp-servers`
//! records are the Extensions translator's facets of SAC-M0, scoped from the
//! version that table was verified on: the Extensions translator reads them
//! at that version (`ah_agents::extensions_translate::extension_piece_support`).
//!
//! A `supported` record with no native form is a value the agent needs
//! nothing for: an agent that already reads `AGENTS.md` and an agent that adds
//! no commit attribution.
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
    ANTIGRAVITY_GUI_LAUNCHER, ANTIGRAVITY_GUI_NO_SESSION_MCP, ANTIGRAVITY_GUI_NO_SESSION_SETTINGS,
    ANTIGRAVITY_GUI_NOT_MEASURED, ANTIGRAVITY_GUI_RULES_VERSION, AgentsMdStep, Basis,
    CURSOR_GUI_EARLIER_RELEASE, CURSOR_GUI_MEASURED_VERSION, CURSOR_GUI_NOT_MEASURED_KEY,
    ConfigFacetEntry, ConfigSupport, HookDialect, HookRegistration, NO_PATHS, NativeForm, RuleFile,
    ValueMapping, Via, measured_sac_m9, measured_sac_m9_cursor,
};

/// The facet keys, relative to `agent-config.` (the `<agent>` keys are
/// spelled per agent in their records).
pub const INSTRUCTIONS: &str = "instructions";
/// `agent-config.instructions.agents-md`.
pub const INSTRUCTIONS_AGENTS_MD: &str = "instructions.agents-md";
/// The `instructions.agents-md` feature: the agent reads the workspace-root
/// `AGENTS.md` at startup by itself (`Partial` names the condition).
pub const AGENTS_MD_NATIVE: &str = "native";
/// The `instructions.agents-md` feature: a nested `AGENTS.md` is read.
pub const AGENTS_MD_NESTED: &str = "nested";
/// The `instructions.agents-md` feature: a user-level `AGENTS.md` is read.
pub const AGENTS_MD_USER_LEVEL: &str = "user-level";
/// The agent's read tool as the LLM API proxy injects it
/// (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § The tool map).
/// No record holds it yet: every agent's read reads `unverified` (no
/// record), so the `agents-md` chain takes its last resort wherever it
/// would reach the proxy read. The records, and the key's entry in
/// `CONFIG_KEYS`, come with the proxy read injection (SAC-M16).
pub const PROXY_READ: &str = "proxy-read";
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
/// survey measured or read, for the Cursor GUI the version its skill and MCP
/// facets were verified on (its other records are `Any`), for the Antigravity
/// GUI the release SAC-M9 measured both its commands and its rules on
/// (`ANTIGRAVITY_GUI_RULES_VERSION`), and `None`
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
    (A::Antigravity, Some(ANTIGRAVITY_GUI_RULES_VERSION)),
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
/// The `agents-md` records of the agents SAC-M16 could not measure
/// (Instructions-and-Rules.md § `agents-md`, the measured table).
const AGENTS_MD_DELIVERY: Basis = Basis::Documented {
    source: "specs/Shared-Agent-Configuration/Instructions-and-Rules.md § agents-md",
    date: "2026-12-16",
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
// The hooks rows SAC-M5 amended on 2026-12-06 from the agents' bundled
// documentation and source (Qwen Code 0.23.4, cursor-agent 2026.11.10, the
// Goose source).
const HOOKS_TABLE: Basis = Basis::Documented {
    source: "specs/Shared-Agent-Configuration/Hooks.md § Native registration",
    date: "2026-12-06",
};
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
    "specs/Shared-Agent-Configuration/ (SAC-M9 measured the GUI launchers' commands and rules \
     only: the Antigravity GUI's commands from 2.39.0 and rules from 2.41.1, the Cursor GUI's \
     from 3.35.4)",
);

/// A hook record measured on `version`: `record` names the observations
/// file under `crates/ah-agents/tests/fixtures/agent-hooks/`.
const fn hook_fixture(version: &'static str, record: &'static str) -> Basis {
    Basis::Measured { version, record }
}

/// A hook registration form (`NativeForm::Hooks`).
const fn hooks(
    at: &'static str,
    registration: HookRegistration,
    dialect: HookDialect,
    timeout_caps: &'static [(&'static str, u32)],
) -> NativeForm {
    NativeForm::Hooks {
        at,
        registration,
        dialect,
        timeout_caps,
    }
}

/// No timeout cap of the agent's own.
const NO_CAPS: &[(&str, u32)] = &[];

/// An event a measured run registered and did not see fire.
const REGISTERED_NOT_FIRED: ConfigSupport =
    Unverified("registered in the measured run and not fired");

/// An event the agent documents that no run registered.
const NOT_MEASURED: ConfigSupport = Unverified("documented by the agent, not measured");

/// `ask`: no agent's ask answer was measured; the shim answers `deny`.
const ASK_NOT_MEASURED: ConfigSupport =
    Unverified("no `ask` answer was measured; the shim applies it as `deny`");

/// `additional_context`: no agent's context answer was measured.
const CONTEXT_NOT_MEASURED: ConfigSupport =
    Unverified("no `additional_context` answer was measured; the shim does not pass it on");

const CODEX_NO_EVENT: ConfigSupport = Unsupported(
    "Codex CLI 0.167.1 has no such hook event (`HookEventName`, codex-rs/protocol/src/protocol.rs)",
);

const GEMINI_NO_EVENT: ConfigSupport = Unsupported(
    "Gemini CLI 0.68.0 has no such hook event (`HookEventName`, packages/core/src/hooks/types.ts)",
);

/// Why ZCode's hooks are not registered (Hooks.md § Native registration).
const ZCODE_NO_LOCATION: &str = "no-session-private-location: ZCode reads configuration hooks \
     from ~/.zcode/cli/config.json, one file the agent's sessions share and the launcher \
     rewrites, and from the workspace configuration, whose hooks run only once `zcode hooks \
     trust grant` has recorded them, which only running ZCode does";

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

const CURSOR_GUI_UNMEASURED: &str = CURSOR_GUI_NOT_MEASURED_KEY;
const ANTIGRAVITY_GUI_UNMEASURED: &str = ANTIGRAVITY_GUI_NOT_MEASURED;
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
/// SAC-M16's measurement of `agents-md` (xps-nixos, 2026-12-15): each
/// installed agent launched through `ah` against the stand-in provider, its
/// requests searched for markers in the workspace's root and nested
/// `AGENTS.md` and a user-level one.
const fn sac_m16_measured(version: &'static str) -> Basis {
    Basis::Measured {
        version,
        record: "specs/Shared-Agent-Configuration/Instructions-and-Rules.md § agents-md \
                 (SAC-M16, xps-nixos, 2026-12-15, run b330210d-5faf-4138-98e1-65e184b47256; \
                 crates/ah-cli/tests/agent_config_sac_m16.rs)",
    }
}
// The `agents-md` conditions and losses of the measured table
// (Instructions-and-Rules.md § `agents-md`). The launcher checks a
// `native` condition at launch where it can
// (`ah_agents::agent_config::agents_md`).
const CLAUDE_AGENTS_MD_CONDITION: &str =
    "only with no CLAUDE.md, .claude/CLAUDE.md or CLAUDE.local.md in the start directory or above";
/// What MiniMax Code loses: its copy has no session-private location, so
/// the chain goes on to the last resort.
const MINIMAX_AGENTS_MD_LOSS: &str = "started below the workspace root, the root AGENTS.md \
                                      arrives only in the first user turn";
const MINIMAX_AGENTS_MD_CONDITION: &str =
    "only the start directory's AGENTS.md, not its ancestors'";
const AGY_AGENTS_MD_CONDITION: &str = "only when listExperiments turns \
                                       enable-customization-kind-rule on; with it off, no \
                                       AGENTS.md at all";
const AGY_RULE_FLAG_LOSS: &str = "loaded only if Google's listExperiments answer turns \
                                  enable-customization-kind-rule on";
const GEMINI_FOLDER_TRUST: &str = "Gemini CLI reads workspace settings only in a folder it \
                                   trusts (a non-interactive launch trusts it, an interactive \
                                   one asks)";
const START_DIRECTORY_NOT_ON_TOUCH: &str = "start directory; not on touch";
const START_DIRECTORY_TOUCH_NOT_EXERCISED: &str = "start directory; on touch not exercised";
const NOT_INSTALLED_SAC_M16: &str = "not installed on the measuring host (SAC-M16, 2026-12-15)";
const ZCODE_NEVER_RUN: &str = "never run: a ZCode probe may open its GUI";
const MUSE_AGENTS_MD_UNVERIFIED: &str =
    "not run: blocked by SAC-M15, and its static binary is outside the capture";
// Qwen Code reads `AGENTS.md` only when its `context.fileName` setting lists
// it. Its launcher owns the managed home's `settings.json`, so the setting is
// delivered there only once that document is verified to be the session's
// own (Instructions-and-Rules.md § `agents-md`, step 1).
const QWEN_AGENTS_MD_UNVERIFIED: &str = "Qwen Code is not installed on the measuring host \
                                         (SAC-M16, 2026-12-15), and no settings document of the \
                                         session's own is verified for its context.fileName \
                                         setting (its launcher owns the home's settings.json)";
const FIRST_TURN_ONLY_CURSOR: &str = "the Cursor CLI reads user-level instructions only from its \
                                      settings UI, so they travel in the first user turn, outside \
                                      the cached system prefix";
const FIRST_TURN_ONLY_UNVERIFIED_FILE: &str = "the agent's own instruction file (AGENTS.md-based) is unverified, so the instructions travel \
     in the first user turn, outside the cached system prefix";
const EVENT_NOT_AVAILABLE: &str = "the agent has no such hook event";
const NO_HOST: &str = "the agent has no local materialization surface";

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

const fn agents_md(step: AgentsMdStep, at: &'static str) -> NativeForm {
    NativeForm::AgentsMd { step, at }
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
    // MiniMax Code 0.7.6 reads `~/.minimax/AGENTS.md` at startup (SAC-M16's
    // user-level probe, measured 2026-12-15).
    r(
        A::MinimaxCode,
        MINIMAX,
        INSTRUCTIONS,
        Supported,
        sac_m16_measured("0.7.6"),
    )
    .form(file("AGENTS.md in the session's ~/.minimax/"))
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
    // SAC-M16's measurement (Instructions-and-Rules.md § `agents-md`, the
    // measured table): `native`, `nested` and `user-level` are what the agent
    // does by itself; the form is the configuring step Agent Harbor takes
    // when the native loading does not hold. A record with no form needs
    // none, or (Antigravity CLI) has only the proxy step.
    r(
        A::Claude,
        CLAUDE,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        sac_m16_measured("2.1.322"),
    )
    .form(agents_md(
        AgentsMdStep::Import,
        "an @-import of each AGENTS.md, by absolute path, in a CLAUDE.md of a session \
         directory named with --add-dir (CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1)",
    ))
    .features(&[
        (AGENTS_MD_NATIVE, Partial(CLAUDE_AGENTS_MD_CONDITION)),
        (
            AGENTS_MD_NESTED,
            Partial("on touch; never beside a CLAUDE.md"),
        ),
        (
            AGENTS_MD_USER_LEVEL,
            Unsupported("~/.claude/AGENTS.md is not read"),
        ),
    ]),
    r(
        A::Codex,
        CODEX,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        sac_m16_measured("0.167.1"),
    )
    .features(&[
        (AGENTS_MD_NATIVE, Supported),
        (AGENTS_MD_NESTED, Partial(START_DIRECTORY_NOT_ON_TOUCH)),
        (AGENTS_MD_USER_LEVEL, Supported),
    ]),
    r(
        A::Gemini,
        GEMINI,
        INSTRUCTIONS_AGENTS_MD,
        Partial(GEMINI_FOLDER_TRUST),
        sac_m16_measured("0.68.0"),
    )
    .form(agents_md(
        AgentsMdStep::Setting,
        "context.fileName in the workspace's .gemini/settings.json",
    ))
    .features(&[
        (
            AGENTS_MD_NATIVE,
            Partial("only when context.fileName lists AGENTS.md; never by default"),
        ),
        (AGENTS_MD_NESTED, Partial("on touch, with the setting")),
        (AGENTS_MD_USER_LEVEL, Supported),
    ]),
    r(
        A::Qwen,
        QWEN,
        INSTRUCTIONS_AGENTS_MD,
        Unverified(QWEN_AGENTS_MD_UNVERIFIED),
        AGENTS_MD_DELIVERY,
    )
    .form(agents_md(AgentsMdStep::Setting, "context.fileName"))
    .features(&[
        (AGENTS_MD_NATIVE, Unverified(NOT_INSTALLED_SAC_M16)),
        (AGENTS_MD_NESTED, Unverified(NOT_INSTALLED_SAC_M16)),
        (AGENTS_MD_USER_LEVEL, Unverified(NOT_INSTALLED_SAC_M16)),
    ]),
    r(
        A::Copilot,
        COPILOT,
        INSTRUCTIONS_AGENTS_MD,
        Unverified(NOT_INSTALLED_SAC_M16),
        AGENTS_MD_DELIVERY,
    )
    .features(&[
        (AGENTS_MD_NATIVE, Unverified(NOT_INSTALLED_SAC_M16)),
        (AGENTS_MD_NESTED, Unverified(NOT_INSTALLED_SAC_M16)),
        (AGENTS_MD_USER_LEVEL, Unverified(NOT_INSTALLED_SAC_M16)),
    ]),
    r(
        A::CursorCli,
        CURSOR_CLI,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        sac_m16_measured("2026.11.10-731fb78"),
    )
    .features(&[
        (AGENTS_MD_NATIVE, Supported),
        (AGENTS_MD_NESTED, Supported),
        (
            AGENTS_MD_USER_LEVEL,
            Unsupported("~/.cursor/AGENTS.md is not read"),
        ),
    ]),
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
        sac_m16_measured("1.19.5"),
    )
    .features(&[
        (AGENTS_MD_NATIVE, Supported),
        (
            AGENTS_MD_NESTED,
            Partial(START_DIRECTORY_TOUCH_NOT_EXERCISED),
        ),
        (AGENTS_MD_USER_LEVEL, Supported),
    ]),
    // Goose reads `AGENTS.md` by default since v1.14.0: `CONTEXT_FILE_NAMES`
    // defaults to `.goosehints` and `AGENTS.md`. Not installed on the
    // measuring host, so only `native` rests on the source.
    r(
        A::Goose,
        GOOSE,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        GOOSE_CONTEXT_FILE_NAMES,
    )
    .features(&[
        (AGENTS_MD_NATIVE, Supported),
        (AGENTS_MD_NESTED, Unverified(NOT_INSTALLED_SAC_M16)),
        (AGENTS_MD_USER_LEVEL, Unverified(NOT_INSTALLED_SAC_M16)),
    ]),
    r(
        A::Grok,
        GROK,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        sac_m16_measured("1.0.77"),
    )
    .features(&[
        (AGENTS_MD_NATIVE, Supported),
        (AGENTS_MD_NESTED, Partial(START_DIRECTORY_NOT_ON_TOUCH)),
        (AGENTS_MD_USER_LEVEL, Supported),
    ]),
    r(
        A::Amp,
        AMP,
        INSTRUCTIONS_AGENTS_MD,
        Supported,
        sac_m16_measured("0.0.1794369644-gb4be3c"),
    )
    .features(&[
        (AGENTS_MD_NATIVE, Supported),
        (AGENTS_MD_NESTED, Partial("on touch")),
        (AGENTS_MD_USER_LEVEL, Supported),
    ]),
    r(
        A::Muse,
        MUSE,
        INSTRUCTIONS_AGENTS_MD,
        Unverified(MUSE_AGENTS_MD_UNVERIFIED),
        AGENTS_MD_DELIVERY,
    )
    .features(&[
        (AGENTS_MD_NATIVE, Unverified(MUSE_AGENTS_MD_UNVERIFIED)),
        (AGENTS_MD_NESTED, Unverified(MUSE_AGENTS_MD_UNVERIFIED)),
        (AGENTS_MD_USER_LEVEL, Unverified(MUSE_AGENTS_MD_UNVERIFIED)),
    ]),
    r(
        A::Zcode,
        ZCODE,
        INSTRUCTIONS_AGENTS_MD,
        Unverified(ZCODE_NEVER_RUN),
        AGENTS_MD_DELIVERY,
    )
    .features(&[
        (AGENTS_MD_NATIVE, Unverified(ZCODE_NEVER_RUN)),
        (AGENTS_MD_NESTED, Unverified(ZCODE_NEVER_RUN)),
        (AGENTS_MD_USER_LEVEL, Unverified(ZCODE_NEVER_RUN)),
    ]),
    r(
        A::MinimaxCode,
        MINIMAX,
        INSTRUCTIONS_AGENTS_MD,
        Partial(MINIMAX_AGENTS_MD_LOSS),
        sac_m16_measured("0.7.6"),
    )
    .form(agents_md(
        AgentsMdStep::Copy,
        "the start directory's ancestors' AGENTS.md copied into ~/.minimax/AGENTS.md, the \
         agent's home, which is not private to a session: Agent Harbor does not write it",
    ))
    .features(&[
        (AGENTS_MD_NATIVE, Partial(MINIMAX_AGENTS_MD_CONDITION)),
        (
            AGENTS_MD_NESTED,
            Partial("start directory only; not on touch"),
        ),
        (AGENTS_MD_USER_LEVEL, Supported),
    ]),
    r(
        A::AntiGravity,
        AGY,
        INSTRUCTIONS_AGENTS_MD,
        Partial(AGY_RULE_FLAG_LOSS),
        sac_m16_measured("1.5.18"),
    )
    .features(&[
        (AGENTS_MD_NATIVE, Partial(AGY_AGENTS_MD_CONDITION)),
        (
            AGENTS_MD_NESTED,
            Partial(START_DIRECTORY_TOUCH_NOT_EXERCISED),
        ),
        (AGENTS_MD_USER_LEVEL, Supported),
    ]),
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
    // SAC-M9 (`CURSOR_GUI_MEASURED_VERSION`): the application lists each
    // workspace rule `.cursor/rules/<name>.mdc` in its Customize view, for
    // all four types; the type mapping is the bundle's (Cursor reads no
    // user-level rule file, so rules stay in the workspace).
    r(
        A::Cursor,
        VersionScope::From(CURSOR_GUI_MEASURED_VERSION),
        RULES,
        Supported,
        measured_sac_m9_cursor(CURSOR_GUI_MEASURED_VERSION),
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
        Unverified(CURSOR_GUI_EARLIER_RELEASE),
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
    // SAC-M9 measurement (Antigravity.app, macOS 26.5.1, 2026-12-16): a
    // rule `.agents/rules/<name>.md` in an untracked, excluded path of a git
    // workspace is loaded by the application's own language server
    // (`GetAllRules` for the workspace) with the trigger its frontmatter
    // names: `always_on` on 2.39.0, and `always_on`, `glob` (with its
    // anchored `globs`), `model_decision` and `manual` on 2.41.1
    // (sac_m9_gui_launchers_rule3_delivery); 2.39.0's bundled
    // `migrate-agent-settings` skill documents the same four triggers, but
    // only `always_on` was observed there, so the record holds from 2.41.1
    // (`ANTIGRAVITY_GUI_RULES_VERSION`).
    // 2.41.1 also loads `$HOME/.gemini/config/rules/<name>.md` with the same
    // triggers (user global scope; SAC-M9, 2026-12-17): the launcher's rule 2
    // when the application instance runs with the session's own home. `ah
    // antigravity` reaches the user's own application, whose
    // `~/.gemini/config/rules` every session shares, so its rules go to the
    // workspace (`ah_agents::agent_config::delivery::launch_home`).
    r(
        A::Antigravity,
        VersionScope::From(ANTIGRAVITY_GUI_RULES_VERSION),
        RULES,
        Supported,
        measured_sac_m9(ANTIGRAVITY_GUI_RULES_VERSION),
    )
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
        Unverified(
            "not measured: the Antigravity GUI loaded rules of all four triggers from 2.41.1 \
             (2.39.0 was observed with always_on only; earlier releases were not measured)",
        ),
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
    // SEC-915: the Antigravity GUI launcher writes nothing in the user's own
    // ~/.gemini. The application's MCP servers are read from the user's
    // `~/.gemini/config/mcp_config.json` and a plugin's `mcp_config.json`
    // (its bundled MCP documentation, language server 2.42.0), and
    // `ah antigravity` runs the user's own application, so no server has a
    // session-private location. A workspace `.agents/mcp_config.json` is
    // documented for the CLI but not measured in the GUI.
    r(
        A::Antigravity,
        ANTIGRAVITY_GUI,
        MCP_SERVERS,
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_MCP),
        Basis::Documented {
            source: "the Antigravity GUI launcher (crates/ah-agents/src/antigravity_gui.rs: the \
                     user's own application) and the MCP documentation bundled in Antigravity \
                     2.42.0's language server",
            date: "2026-12-19",
        },
    ),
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
    ),
    // ---- hooks
    //
    // SAC-M5 (specs/Shared-Agent-Configuration/Hooks.md § Native
    // registration). The native form is the registration the translator
    // renders: where, in which payload dialect, with the agent's own timeout
    // caps. The features are the neutral events (an event not listed is
    // unverified) and, on the measured rows, `deny`, `ask` and
    // `additional-context`. On a measured row an event the run registered and
    // did not see fire is `unverified`, never `unsupported`. The measurements
    // are the recorded fixtures under
    // `crates/ah-agents/tests/fixtures/agent-hooks/` and the SAC-M5
    // registration probes (the plan's SAC-M5 Implementation Details); a
    // documented row lists the events its document names.
    r(
        A::Claude,
        CLAUDE,
        HOOKS,
        Supported,
        hook_fixture(
            "2.1.322 (Claude Code)",
            "claude-code/2.1.322/observations.md",
        ),
    )
    .form(hooks(
        "hooks in the session's --settings file",
        HookRegistration::ClaudeSettingsFlag,
        HookDialect::Claude,
        NO_CAPS,
    ))
    .features(&[
        ("session-start", Supported),
        ("user-prompt-submit", Supported),
        ("pre-tool-use", Supported),
        ("post-tool-use", Supported),
        ("stop", Supported),
        ("session-end", Supported),
        (
            "post-tool-use-failure",
            Unverified(
                "registered in the 2.1.322 run and not fired, also not for a hook-denied call",
            ),
        ),
        ("permission-request", REGISTERED_NOT_FIRED),
        ("notification", REGISTERED_NOT_FIRED),
        ("subagent-start", NOT_MEASURED),
        ("subagent-stop", NOT_MEASURED),
        ("pre-compact", NOT_MEASURED),
        ("deny", Supported),
        ("ask", ASK_NOT_MEASURED),
        ("additional-context", CONTEXT_NOT_MEASURED),
    ]),
    r(
        A::Codex,
        CODEX,
        HOOKS,
        Supported,
        hook_fixture("codex-cli 0.167.1", "codex/0.167.1/observations.md"),
    )
    .form(hooks(
        "the launch's -c hooks={…} override (its session-flags layer), each handler trusted by \
         its hash in the same override",
        HookRegistration::CodexConfigFlag,
        HookDialect::Codex,
        &[("session-end", 3)],
    ))
    .features(&[
        ("session-start", Supported),
        ("user-prompt-submit", Supported),
        ("pre-tool-use", Supported),
        ("post-tool-use", Supported),
        ("stop", Supported),
        ("session-end", Supported),
        ("post-tool-use-failure", CODEX_NO_EVENT),
        ("notification", CODEX_NO_EVENT),
        ("permission-request", REGISTERED_NOT_FIRED),
        ("subagent-start", NOT_MEASURED),
        ("subagent-stop", NOT_MEASURED),
        ("pre-compact", NOT_MEASURED),
        ("deny", Supported),
        (
            "ask",
            Unsupported("Codex CLI's PreToolUse hook cannot ask the user"),
        ),
        ("additional-context", CONTEXT_NOT_MEASURED),
    ]),
    r(
        A::Gemini,
        GEMINI,
        HOOKS,
        Supported,
        hook_fixture("0.68.0", "gemini/0.68.0/observations.md"),
    )
    .form(hooks(
        "a session-private extension $GEMINI_CLI_HOME/.gemini/extensions/<name>/ \
         (gemini-extension.json, hooks/hooks.json)",
        HookRegistration::GeminiExtension,
        HookDialect::Gemini,
        NO_CAPS,
    ))
    .features(&[
        ("session-start", Supported),
        ("user-prompt-submit", Supported),
        ("pre-tool-use", Supported),
        ("post-tool-use", Supported),
        ("stop", Supported),
        ("session-end", Supported),
        ("pre-compact", Supported),
        ("notification", REGISTERED_NOT_FIRED),
        ("permission-request", GEMINI_NO_EVENT),
        ("subagent-start", GEMINI_NO_EVENT),
        ("subagent-stop", GEMINI_NO_EVENT),
        ("post-tool-use-failure", GEMINI_NO_EVENT),
        ("deny", Supported),
        ("ask", ASK_NOT_MEASURED),
        ("additional-context", CONTEXT_NOT_MEASURED),
    ]),
    // Documented: hooks from a session-private extension, as Gemini CLI's
    // (Qwen Code 0.23.4 runs an active extension's `hooks/hooks.json` after
    // the user's own, `HookRegistry.processHooksFromConfig`). The session's
    // `.qwen/settings.json` the table named is the one document Agent
    // Harbor's own turn hooks are merged into, which delivery never edits.
    r(A::Qwen, QWEN, HOOKS, Supported, HOOKS_TABLE)
        .form(hooks(
            "a session-private extension ~/.qwen/extensions/<name>/ (qwen-extension.json, \
             hooks/hooks.json)",
            HookRegistration::QwenExtension,
            HookDialect::Claude,
            NO_CAPS,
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
    r(A::Copilot, COPILOT, HOOKS, Supported, HOOKS_TABLE)
        .form(hooks(
            "$COPILOT_HOME/hooks/<name>.json of the session (version 1)",
            HookRegistration::CopilotHooksFile,
            HookDialect::Copilot,
            NO_CAPS,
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
    // Documented: the project hooks.json, read without a trust step
    // (cursor-agent 2026.11.10 loads project hooks by default); the
    // user-level ~/.cursor/hooks.json is one document Agent Harbor's own
    // turn hooks are merged into, which delivery never edits.
    r(A::CursorCli, CURSOR_CLI, HOOKS, Supported, HOOKS_TABLE)
        .form(hooks(
            "an untracked .cursor/hooks.json in the workspace (delivery rule 3)",
            HookRegistration::CursorProjectHooks,
            HookDialect::Cursor,
            NO_CAPS,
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
            ("subagent-start", Supported),
            ("subagent-stop", Supported),
            ("pre-compact", Supported),
            ("notification", Unsupported(EVENT_NOT_AVAILABLE)),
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
        hook_fixture("1.19.5", "opencode/1.19.5/observations.md"),
    )
    .form(hooks(
        "a generated plugin $XDG_CONFIG_HOME/opencode/plugins/<name>.ts of the session",
        HookRegistration::OpenCodePlugin,
        HookDialect::OpenCode,
        NO_CAPS,
    ))
    .features(&[
        ("session-start", Supported),
        ("user-prompt-submit", Supported),
        ("pre-tool-use", Supported),
        ("post-tool-use", Supported),
        ("stop", Supported),
        (
            "permission-request",
            Unverified("`permission.ask` was registered in the 1.19.5 run and did not fire"),
        ),
        ("deny", Supported),
        ("ask", ASK_NOT_MEASURED),
        ("additional-context", CONTEXT_NOT_MEASURED),
    ]),
    r(A::Goose, GOOSE, HOOKS, Supported, HOOKS_TABLE)
        .form(hooks(
            "a session-private Open Plugins plugin ~/.agents/plugins/<name>/hooks/hooks.json",
            HookRegistration::GoosePlugin,
            HookDialect::Goose,
            NO_CAPS,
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
    r(
        A::Grok,
        GROK,
        HOOKS,
        Supported,
        hook_fixture("1.0.77", "grok/1.0.77/observations.md"),
    )
    .form(hooks(
        "$GROK_HOME/hooks/<name>.json of the session",
        HookRegistration::GrokHooksFile,
        HookDialect::Grok,
        NO_CAPS,
    ))
    .features(&[
        ("session-start", Supported),
        ("user-prompt-submit", Supported),
        ("pre-tool-use", Supported),
        ("post-tool-use", Supported),
        ("stop", Supported),
        ("session-end", Supported),
        ("post-tool-use-failure", REGISTERED_NOT_FIRED),
        ("permission-request", REGISTERED_NOT_FIRED),
        ("notification", REGISTERED_NOT_FIRED),
        ("subagent-start", NOT_MEASURED),
        ("subagent-stop", NOT_MEASURED),
        ("pre-compact", NOT_MEASURED),
        ("deny", Supported),
        ("ask", ASK_NOT_MEASURED),
        ("additional-context", CONTEXT_NOT_MEASURED),
    ]),
    r(
        A::Amp,
        AMP,
        HOOKS,
        Unverified(
            "Amp 0.0.1794369644's plugin events fired, but no deny was measured (the run's tool \
             did not exist), so a pre-tool hook is not known to block",
        ),
        hook_fixture("0.0.1794369644", "amp/0.0.1794369644/observations.md"),
    )
    .form(hooks(
        "a generated plugin $XDG_CONFIG_HOME/amp/plugins/<name>.ts of the session",
        HookRegistration::AmpPlugin,
        HookDialect::Amp,
        NO_CAPS,
    ))
    .features(&[
        ("session-start", Supported),
        ("session-end", Unsupported(EVENT_NOT_AVAILABLE)),
        ("user-prompt-submit", Unsupported(EVENT_NOT_AVAILABLE)),
        ("pre-tool-use", Supported),
        ("post-tool-use", Supported),
        ("post-tool-use-failure", Unsupported(EVENT_NOT_AVAILABLE)),
        ("permission-request", Unsupported(EVENT_NOT_AVAILABLE)),
        (
            "stop",
            Unverified("`agent.end` was registered and did not fire"),
        ),
        ("subagent-start", Unsupported(EVENT_NOT_AVAILABLE)),
        ("subagent-stop", Unsupported(EVENT_NOT_AVAILABLE)),
        ("pre-compact", Unsupported(EVENT_NOT_AVAILABLE)),
        ("notification", Unsupported(EVENT_NOT_AVAILABLE)),
        (
            "deny",
            Unverified("the plugin's `reject` answer was not measured"),
        ),
    ]),
    // The fixtures registered the hooks in the session's `settings.json`;
    // the launch passes them as `-c hooks.<Event>=…`, the per-process form
    // the Muse launcher already uses for its own hook (`crate::muse`
    // documents it, verified with 1.4.8).
    r(
        A::Muse,
        MUSE,
        HOOKS,
        Supported,
        hook_fixture("1.4.15", "muse/1.4.15/observations.md"),
    )
    .form(hooks(
        "the launch's -c hooks.<Event>=[…] overrides",
        HookRegistration::MuseConfigFlag,
        HookDialect::Muse,
        NO_CAPS,
    ))
    .features(&[
        ("session-start", Supported),
        ("user-prompt-submit", Supported),
        ("pre-tool-use", Supported),
        ("post-tool-use", Supported),
        ("stop", Supported),
        ("session-end", Supported),
        ("post-tool-use-failure", REGISTERED_NOT_FIRED),
        ("permission-request", REGISTERED_NOT_FIRED),
        ("notification", REGISTERED_NOT_FIRED),
        ("subagent-start", NOT_MEASURED),
        ("subagent-stop", NOT_MEASURED),
        ("pre-compact", NOT_MEASURED),
        ("deny", Supported),
        ("ask", ASK_NOT_MEASURED),
        ("additional-context", CONTEXT_NOT_MEASURED),
    ]),
    // ZCode's configuration hooks have no trust gate in the user's
    // `~/.zcode/cli/config.json`, but that is one file the agent's sessions
    // share and the launcher rewrites; the workspace configuration's hooks
    // run only after `zcode hooks trust grant`, which only running ZCode can
    // record (ZCode 3.17.2's bundled `diagnosing-hooks` skill and
    // `zcode.cjs`'s workspace hook trust store). The form is the rendered one.
    r(
        A::Zcode,
        ZCODE,
        HOOKS,
        Unsupported(ZCODE_NO_LOCATION),
        documented(
            "specs/Shared-Agent-Configuration/Hooks.md § Native registration (ZCode 3.17.2's \
             bundled diagnosing-hooks skill and zcode.cjs)",
        ),
    )
    .form(hooks(
        "hooks.events in ~/.zcode/cli/config.json (process hooks, hooks.enabled)",
        HookRegistration::ZcodeConfig,
        HookDialect::Claude,
        NO_CAPS,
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
            "measured on MiniMax Code 0.7.6 (2026-12-04): hooks in a local plugin \
             (`plugins/<name>/.claude-plugin/plugin.json` and `hooks/hooks.json`) did not fire \
             in `mcode exec`, and the tool call they should have denied ran",
        ),
        hook_fixture("0.7.6", "README.md (MiniMax Code 0.7.6)"),
    ),
    // A session-private plugin, `plugins/<name>/hooks.json` in
    // `~/.gemini/config/` (Antigravity CLI 1.5.5's embedded plugin and
    // "Lifecycle Hooks" documents); the table's `config/hooks.json` is one
    // document Agent Harbor's own turn hooks are merged into, which delivery
    // never edits. Measured on 1.5.5 (SAC-M5): agy loads the plugin's hooks
    // and runs none of them under `agy -p`, so the facet is unverified and
    // nothing is registered. `PreInvocation` fires before every model call,
    // not once per prompt, so `user-prompt-submit` has no event.
    r(
        A::AntiGravity,
        AGY,
        HOOKS,
        Unverified(
            "measured on Antigravity CLI 1.5.5 (2026-12-06): the session's plugin hooks are \
             loaded, but no handler ran under `agy -p` (SessionStart, PreToolUse, PostToolUse, \
             Stop), so a pre-tool hook is not known to block",
        ),
        hook_fixture("1.5.5", "antigravity/1.5.5/observations.md"),
    )
    .form(hooks(
        "a session-private plugin ~/.gemini/config/plugins/<name>/ (plugin.json, hooks.json)",
        HookRegistration::AntigravityPlugin,
        HookDialect::Antigravity,
        NO_CAPS,
    ))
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
    // ---- permissions.allow, .ask, .deny, .approval-mode and .strict:
    // SAC-M6's measured records, `super::config_facet::PERMISSION_RECORDS`.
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
    ),
    // ---- agents.<agent>.effort
    r(
        A::Cursor,
        CURSOR_GUI,
        "agents.cursor.effort",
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
    ),
    // ---- agents.<agent>.model
    // The terminal launchers' records (the launcher's model option) are
    // SAC-M7's, in config_facet/session_settings.rs; ZCode's stays here.
    r(
        A::Cursor,
        CURSOR_GUI,
        "agents.cursor.model",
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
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
        Unsupported(ANTIGRAVITY_GUI_NO_SESSION_SETTINGS),
        ANTIGRAVITY_GUI_LAUNCHER,
    ),
];
