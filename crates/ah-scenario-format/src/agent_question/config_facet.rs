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
//!   documented in a source.
//!
//! The Shared Agent Configuration translator (`ah_agents::agent_config`), the
//! launch report and `ah agent-config preview` read support and the native
//! form **only** through [`config_facet`]. Where a form is written (the
//! locations under the three delivery rules) and how its bytes are spelled
//! stay with the translator, which renders a value but never decides whether
//! it is delivered.
//!
//! Versions resolve by the question registry's rules
//! ([`super::capabilities::resolve_version_scoped`]): an `Exact` entry wins,
//! else the newest `From` change point at or below the version, else an `Any`
//! fallback. A version no entry covers, an unknown version under `From`
//! entries only, and a key no entry records all answer
//! [`ConfigSupport::Unverified`]: the honest default, which delivers nothing.
//!
//! SAC-M2 records the `commands` key; the records of every other key and
//! agent are SAC-M10's (the plan's SAC-M10 section).

use ah_domain_types::AgentSoftware;

use super::capabilities::{VersionScope, resolve_version_scoped};

/// The facet key of user-defined slash commands (`agent-config.commands`).
pub const COMMANDS: &str = "commands";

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

/// The native form a value is delivered as. Each later concept adds its
/// variant (a settings path, a flag, a file) when its records are added.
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
    /// What the record rests on.
    pub basis: Basis,
}

/// Where the SAC-M2 measurements are recorded.
const SAC_M2_MEASUREMENTS: &str = "milestones/2026-12-04-Shared-Agent-Configuration.milestones.org, SAC-M2 Implementation \
     Details: Measurements (nixos-ci-bare-004, 2026-12-04)";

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

/// The authored records (`specs/Agent-Capability-Model.md` § Configuration
/// Facet). An `(agent, key)` pair with no entry has no record and is
/// unverified.
pub const CONFIG_FACETS: &[ConfigFacetEntry] = &[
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
        ],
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
        ],
        basis: measured("0.68.0"),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Qwen,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified("Qwen Code is not installed on the measuring host"),
        native_form: command(CommandFile::QwenMarkdown, TemplateDialect::Gemini),
        features: &[("model", NO_COMMAND_MODEL)],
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
        basis: measured("2026.11.10-731fb78"),
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Cursor,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified("the Cursor GUI launcher is measured on macOS (SAC-M9)"),
        native_form: command(CommandFile::CursorMarkdown, TemplateDialect::Cursor),
        features: &[("model", NO_COMMAND_MODEL)],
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
        ],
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
        basis: COMMANDS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Copilot,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified(
            "GitHub Copilot CLI is not installed on the measuring host",
        ),
        native_form: command(
            CommandFile::Skill { manual_only: true },
            TemplateDialect::ArgumentsOnly,
        ),
        features: &[("model", NO_COMMAND_MODEL)],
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
        basis: COMMANDS_TABLE,
    },
    ConfigFacetEntry {
        agent: AgentSoftware::Antigravity,
        versions: VersionScope::Any,
        key: COMMANDS,
        support: ConfigSupport::Unverified(
            "the Antigravity GUI launcher is measured on macOS (SAC-M9)",
        ),
        native_form: command(
            CommandFile::Skill { manual_only: false },
            TemplateDialect::Verbatim,
        ),
        features: &[("model", NO_COMMAND_MODEL)],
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
        basis: measured("0.7.6"),
    },
];

/// What the model says of one key in one agent version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigFacet {
    /// Whether the agent hosts the key's values.
    pub support: ConfigSupport,
    /// The form a value is delivered as.
    pub native_form: Option<NativeForm>,
    /// The record's features; empty when no record covers the version.
    pub features: &'static [(&'static str, ConfigSupport)],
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
/// (a version string as the agent prints it; see [`normalize_agent_version`]).
/// A pair no record covers is [`ConfigSupport::Unverified`] with no native
/// form.
pub fn config_facet(agent: AgentSoftware, version: Option<&str>, key: &str) -> ConfigFacet {
    let normalized = version.and_then(normalize_agent_version);
    let entries = CONFIG_FACETS
        .iter()
        .filter(move |entry| entry.agent == agent && entry.key == key);
    match resolve_version_scoped(entries, normalized, |entry| &entry.versions) {
        Some(entry) => ConfigFacet {
            support: entry.support,
            native_form: entry.native_form,
            features: entry.features,
            basis: Some(entry.basis),
        },
        None => ConfigFacet {
            support: ConfigSupport::Unverified(NO_RECORD),
            native_form: None,
            features: &[],
            basis: None,
        },
    }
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
            for key in [
                "rules",
                "subagents",
                "hooks",
                "effort",
                "agents.codex.model-verbosity",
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
        for entry in CONFIG_FACETS.iter().filter(|entry| entry.support.delivers()) {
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
        assert_eq!(
            supported,
            ["claude", "cursor-cli", "gemini", "grok", "opencode"]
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
}
