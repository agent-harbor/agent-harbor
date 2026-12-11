// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-agent **Extensions translation layer** (EX2 of the Extensions initiative).
//!
//! An [`Extension`](ah_extensions::Extension) is a source-format-neutral bundle of skill
//! files, MCP servers, plugins, and the credentials those pieces require
//! (EX0, `crates/ah-extras`). This module translates a resolved set of Extensions
//! into each supported agent's **native** surfaces, following the Extensions.md
//! §"Per-Agent Translation" table:
//!
//! | Piece  | Claude Code                      | Cursor             | Goose                     | Codex, Gemini, Copilot, Amp        |
//! | ------ | -------------------------------- | ------------------ | ------------------------- | ---------------------------------- |
//! | Skill  | `.claude/skills/<name>/SKILL.md` | `.cursor/skills/…` | (unverified)              | `.agents/skills/<name>/SKILL.md`   |
//! | MCP    | `.mcp.json`                      | `.cursor/mcp.json` | `--with-remote-extension` | Codex `config.toml`; launcher (\*) |
//! | Plugin | (planned)                        | (planned)          | `--with-extension`        | —                                  |
//! | Cred   | env/keychain per `inject_as`     | env/keychain       | env/keychain              | env/keychain                       |
//!
//! `.agents/skills` is the location Codex, Gemini CLI, Copilot CLI and Amp all
//! document at both the project and the user scope (configuration survey of
//! 2026-12-04, `docs/research/Agent-Configuration-Survey-2026-12/`), so it is
//! right whether the root is the workspace (a local launch) or the remote
//! HOME (remote delivery). (\*) Gemini's, Amp's and Muse's MCP servers reach
//! the agent through the launcher (`AgentLaunchConfig::mcp_servers`), not a
//! file written here.
//!
//! ## Feasibility gate (honest, never a silent drop)
//!
//! Before materializing, [`translate`] consults the capability facets of the
//! target agent ([`extension_piece_support`]): a skill's and an MCP server's
//! come from the Agent Capability Model's configuration facet (keys `skills`
//! and `mcp-servers`, `specs/Agent-Capability-Model.md` § Configuration
//! Facet), the only source of that support (SAC-AREQ5); a plugin's from
//! [`AgentSoftware::extra_translation_capability`]. A piece the agent cannot host — or one the translator
//! has not *verified* it can host — is surfaced as an
//! [`UnsupportedPiece`] naming the agent, version, and piece, per the
//! Agent-Capability-Model honest-unknown discipline. It is never silently
//! dropped and never falsely materialized.
//!
//! ## Materialize / teardown
//!
//! [`materialize`] writes the native artifacts under a root directory
//! (idempotently — a second call reproduces byte-identical output and no stale
//! artifacts), and [`teardown`] removes exactly what was materialized. The
//! non-file contributions (skill configs, MCP server configs, credential env
//! mappings) fold into an [`AgentLaunchConfig`] via [`apply_to_launch_config`].
//!
//! ## Where an Extension's MCP servers are delivered
//!
//! For an agent whose launcher hands the session its MCP servers in a
//! configuration file of the session's own (Claude Code's `--mcp-config`,
//! written under the session's home), a launch delivers an Extension's MCP servers
//! that way and writes no native MCP file into the workspace
//! ([`McpDelivery::SessionLaunchConfig`], chosen by [`launch_mcp_delivery`] and
//! set with [`TranslationOutcome::for_launch`]). A workspace file would be the
//! repository's own: Claude Code's `.mcp.json` is a project file the repository
//! may track, so writing it rewrote a tracked file and teardown deleted it
//! (`issues/2026-10-01-extension-mcp-materialization-overwrites-and-then-deletes-the-workspace-mcp-json.org`),
//! and a session launched with a tool allow-list loads no project file at all
//! (`--setting-sources ""`), so the servers never reached it. Materializing for
//! a remote executor or a role root keeps the native file
//! ([`McpDelivery::NativeFile`], the default).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use ah_domain_types::{AgentSoftware, ExtensionPieceSupport};
use ah_extensions::{
    Credential, CredentialKind, Extension, InjectTarget, McpServer, Plugin, interpolate_options,
};

use crate::mcp_config::{McpServerConfig, McpTransportType, merge_and_write_mcp_config};
use crate::traits::{AgentLaunchConfig, SkillConfig};

/// The env-var value prefix used to stand in for a not-yet-resolved Extension
/// credential during EX2 translation.
///
/// EX2 produces the *target mapping* only; the launch-time injector (EX4)
/// replaces any env value carrying this prefix with the decrypted secret from
/// the vault. The placeholder is deliberately not the real secret, so a
/// materialized artifact never leaks a credential.
pub const EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX: &str = "ah-extra-credential:";

/// One Extension plus the local directory it was loaded from (needed to read skill
/// payloads referenced by relative path).
#[derive(Clone, Copy)]
pub struct ExtensionPayload<'a> {
    /// The parsed, validated Extension.
    pub extra: &'a Extension,
    /// The directory `extra.toml` and its payload live under.
    pub dir: &'a Path,
}

impl<'a> ExtensionPayload<'a> {
    /// Construct a source from an Extension and its on-disk directory.
    pub fn new(extra: &'a Extension, dir: &'a Path) -> Self {
        ExtensionPayload { extra, dir }
    }
}

/// Errors from translation / materialization.
#[derive(Debug, thiserror::Error)]
pub enum TranslationError {
    /// A skill payload referenced by an Extension could not be read.
    #[error("failed to read skill payload {path:?} for extra '{extra}': {source}")]
    SkillRead {
        /// The payload path that failed.
        path: PathBuf,
        /// The Extension that referenced it.
        extra: String,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// Writing a native artifact to disk failed.
    #[error("failed to materialize artifact {path:?}: {message}")]
    Materialize {
        /// The artifact path.
        path: PathBuf,
        /// A human-readable cause.
        message: String,
    },

    /// Resolving or interpolating an Extension's `${options.<key>}` failed (an
    /// unknown option key, a missing required option, or an unterminated /
    /// unresolved reference).
    #[error("option error for extra '{extra}': {source}")]
    Options {
        /// The Extension whose options could not be resolved.
        extra: String,
        /// The underlying option error.
        #[source]
        source: ah_extensions::ExtensionError,
    },

    /// An Extension's MCP server sets an environment variable the
    /// launch-environment allowlist refuses (`crate::launch_env`;
    /// Session-Settings.md § Launch-environment allowlist). Codex puts an MCP
    /// server's `env` on its own process to forward it, so such a variable
    /// would reach the agent too; the launch is refused rather than started
    /// without it. A secret the server needs is an Extension
    /// `[[credentials]]` entry, which the launch injects itself.
    #[error("MCP server '{server}' of extra '{extra}' cannot set `{variable}`: {reason}")]
    McpEnv {
        /// The Extension that declares the server.
        extra: String,
        /// The server's name.
        server: String,
        /// The variable refused.
        variable: String,
        /// Why (`crate::launch_env::launch_env_refusal`).
        reason: String,
    },
}

/// Which Extension piece a diagnostic is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionPieceKind {
    /// A skill file.
    Skill,
    /// An MCP server.
    Mcp,
    /// A plugin / extension.
    Plugin,
}

/// Whether `agent` hosts an Extension's `piece`.
///
/// A skill's and an MCP server's support, and the native surface it lands on,
/// are read from the configuration facet of the Agent Capability Model under
/// `skills` and `mcp-servers` (the keys an `agent-config` skill and MCP server
/// share with the Extension pieces). The Extensions translator is handed no
/// installed agent version (its callers pass the version the agent's
/// Extensions facet was verified on, [`AgentSoftware::extra_translation_capability`]),
/// so the facet is read at that verified version. A plugin is not a Shared
/// Agent Configuration concept (Agent Harbor owns plugins through
/// Extensions), so its support stays in `extra_translation_capability`.
pub fn extension_piece_support(
    agent: AgentSoftware,
    piece: ExtensionPieceKind,
) -> ExtensionPieceSupport {
    use ah_scenario_format::agent_question::config_facet::{ConfigSupport, config_facet};
    use ah_scenario_format::agent_question::config_facet_records::{MCP_SERVERS, SKILLS};

    let caps = agent.extra_translation_capability();
    let key = match piece {
        ExtensionPieceKind::Skill => SKILLS,
        ExtensionPieceKind::Mcp => MCP_SERVERS,
        ExtensionPieceKind::Plugin => return caps.plugins,
    };
    let facet = config_facet(agent, Some(caps.verified_version), key);
    match facet.support {
        ConfigSupport::Supported | ConfigSupport::Partial(_) => match facet.native_form {
            Some(form) => ExtensionPieceSupport::Supported {
                native_surface: form.at().unwrap_or("the agent's native form"),
            },
            // A delivering record with no form names no surface to write.
            None => ExtensionPieceSupport::Unverified,
        },
        ConfigSupport::Unsupported(_) => ExtensionPieceSupport::Unsupported,
        ConfigSupport::Unverified(_) => ExtensionPieceSupport::Unverified,
    }
}

impl ExtensionPieceKind {
    /// A short human noun for diagnostics ("skill", "MCP server", "plugin").
    pub fn noun(&self) -> &'static str {
        match self {
            ExtensionPieceKind::Skill => "skill",
            ExtensionPieceKind::Mcp => "MCP server",
            ExtensionPieceKind::Plugin => "plugin",
        }
    }
}

/// Why a piece could not be materialized for the target agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsupportedReason {
    /// The agent has no native surface for this piece (a hard "cannot host").
    Unsupported,
    /// The translator has not verified a surface for this agent/version — an
    /// honest unknown, surfaced rather than silently assumed.
    Unverified,
}

/// An honest "this piece was not materialized" diagnostic naming the agent,
/// its version, and the specific piece — never a silent drop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedPiece {
    /// The target agent.
    pub agent: AgentSoftware,
    /// The target version the translation was requested for.
    pub version: String,
    /// Which kind of piece could not be hosted.
    pub piece: ExtensionPieceKind,
    /// The piece's name (MCP server name, skill name, plugin name), or empty
    /// for a bare `[requires]` demand with no concrete piece attached.
    pub piece_name: String,
    /// The Extension that contributed the piece.
    pub extra: String,
    /// Whether this is a hard "unsupported" or an honest "unverified".
    pub reason: UnsupportedReason,
    /// A fully-formed human diagnostic message.
    pub message: String,
}

/// A credential injection the translator resolved from an Extension's `inject_as`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCredential {
    /// The credential name (vault lookup key).
    pub name: String,
    /// The credential class.
    pub kind: CredentialKind,
    /// The declared capability scopes.
    pub scopes: Vec<String>,
    /// Where the resolved secret should be injected at launch.
    pub target: InjectTarget,
    /// The Extension that declared it.
    pub extra: String,
}

/// A plugin/extension install the translator planned for the target agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedPlugin {
    /// The plugin name / identifier.
    pub name: String,
    /// The plugin source (registry id, URL, or path), if declared.
    pub source: Option<String>,
    /// The pinned version, if declared.
    pub version: Option<String>,
    /// The native install action for the target agent (e.g. a Goose
    /// `--with-extension <source>` argument, or a note for file-based agents).
    pub native_action: String,
    /// The Extension that declared it.
    pub extra: String,
}

/// The result of translating a set of Extensions for one target agent.
#[derive(Debug, Clone)]
pub struct TranslationOutcome {
    /// The target agent.
    pub agent: AgentSoftware,
    /// The target version this was translated for.
    pub version: String,
    /// Skill files to install (only for skill-capable agents).
    pub skills: Vec<SkillConfig>,
    /// MCP servers to configure via a native config file (Claude/Cursor/Codex).
    pub mcp_servers: Vec<McpServerConfig>,
    /// Goose-style CLI extension args (for agents whose MCP surface is launch
    /// arguments rather than a config file); empty otherwise.
    pub extension_args: Vec<String>,
    /// Credential injection mappings.
    pub credentials: Vec<PlannedCredential>,
    /// Planned plugin/extension installs.
    pub plugins: Vec<PlannedPlugin>,
    /// Honest diagnostics for pieces that could not be hosted.
    pub unsupported: Vec<UnsupportedPiece>,
    /// Where [`materialize`] delivers `mcp_servers`: a native file under the
    /// root (the default), or only the launch configuration
    /// ([`apply_to_launch_config`]), in which case neither [`materialize`] nor
    /// [`teardown`] touches the root's MCP file.
    pub mcp_delivery: McpDelivery,
}

/// Where a translation's MCP servers reach the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpDelivery {
    /// The agent's native MCP file under the materialization root (Claude
    /// `.mcp.json`, Cursor `.cursor/mcp.json`, Codex `config.toml`).
    #[default]
    NativeFile,
    /// The session's own launch configuration only: the launcher writes the
    /// servers into a file under the session's home and passes it to the agent
    /// (Claude Code `--mcp-config`), so nothing is written into the workspace.
    SessionLaunchConfig,
}

/// How a local launch of `agent` delivers an Extension's MCP servers.
///
/// [`McpDelivery::SessionLaunchConfig`] for an agent whose launcher writes
/// [`AgentLaunchConfig::mcp_servers`] into a session-owned file it passes to
/// the agent (Claude Code: `--mcp-config <home>/mcp-config.json`); the native
/// file otherwise, because those launchers do not read the launch
/// configuration's servers the same way.
pub fn launch_mcp_delivery(agent: AgentSoftware) -> McpDelivery {
    match agent {
        AgentSoftware::Claude => McpDelivery::SessionLaunchConfig,
        _ => McpDelivery::NativeFile,
    }
}

impl TranslationOutcome {
    /// This outcome with its MCP servers delivered the way a local launch of
    /// its agent takes them ([`launch_mcp_delivery`]).
    pub fn for_launch(mut self) -> Self {
        self.mcp_delivery = launch_mcp_delivery(self.agent);
        self
    }

    /// Whether every declared piece was materializable (no unsupported/unverified
    /// diagnostics).
    pub fn is_fully_supported(&self) -> bool {
        self.unsupported.is_empty()
    }
}

/// What kind of on-disk artifact was materialized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    /// A `SKILL.md` skill file.
    Skill,
    /// An MCP configuration file (`.mcp.json`, `.cursor/mcp.json`, or
    /// `config.toml`).
    McpConfig,
}

/// A native artifact written to disk by [`materialize`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterializedArtifact {
    /// The absolute path written.
    pub path: PathBuf,
    /// The kind of artifact.
    pub kind: ArtifactKind,
}

/// Translate a set of Extensions into the native contributions for one target
/// `(agent, version)`, consulting the capability facets and emitting honest
/// [`UnsupportedPiece`] diagnostics for anything the agent cannot host.
///
/// Every Extension's `${options.<key>}` references are resolved from the Extension's
/// declared defaults only ([`ExtensionManifest::resolve_options`] with an empty
/// override map). Use [`translate_with_options`] to thread per-scope/per-task
/// option overrides (EX12/EX13) into the materialized artifacts.
pub fn translate(
    sources: &[ExtensionPayload<'_>],
    agent: AgentSoftware,
    version: &str,
) -> Result<TranslationOutcome, TranslationError> {
    translate_with_options(sources, agent, version, &BTreeMap::new())
}

/// Translate a set of Extensions into the native contributions for one target
/// `(agent, version)`, threading the per-Extension **option overrides** map
/// (`extra name → { option key → value }`) into `${options.<key>}` interpolation
/// (EX12/EX13). An Extension with no entry in `option_overrides` resolves from its
/// declared defaults only, exactly like [`translate`].
///
/// The overrides are the resolved per-task option map — the stored per-scope
/// `extensions.<name>.options.<key>` values with the per-task `--with
/// name:key=value` overrides layered on top — so an operator-selected option
/// value reaches the materialized skill / MCP-server artifact rather than only
/// the manifest default.
pub fn translate_with_options(
    sources: &[ExtensionPayload<'_>],
    agent: AgentSoftware,
    version: &str,
    option_overrides: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<TranslationOutcome, TranslationError> {
    let skills_support = extension_piece_support(agent, ExtensionPieceKind::Skill);
    let mcp_support = extension_piece_support(agent, ExtensionPieceKind::Mcp);
    let plugins_support = extension_piece_support(agent, ExtensionPieceKind::Plugin);
    let mut outcome = TranslationOutcome {
        agent,
        version: version.to_string(),
        skills: Vec::new(),
        mcp_servers: Vec::new(),
        extension_args: Vec::new(),
        credentials: Vec::new(),
        plugins: Vec::new(),
        unsupported: Vec::new(),
        mcp_delivery: McpDelivery::NativeFile,
    };

    for source in sources {
        let extra = source.extra;
        let extra_name = extra.name().to_string();
        let manifest = &extra.manifest;

        // Resolve `${options.<key>}` values for this Extension: the per-task/per-scope
        // overrides threaded in by the caller (EX12/EX13), with the manifest's
        // declared defaults filling any option the overrides do not set. Values
        // interpolate into skill content and MCP-server fields below so an
        // operator-selected option reaches the materialized artifact.
        let overrides = option_overrides.get(&extra_name).cloned().unwrap_or_default();
        let option_values =
            manifest
                .resolve_options(&overrides)
                .map_err(|source| TranslationError::Options {
                    extra: extra_name.clone(),
                    source,
                })?;
        let interp = |value: &str| -> Result<String, TranslationError> {
            interpolate_options(value, &option_values).map_err(|source| TranslationError::Options {
                extra: extra_name.clone(),
                source,
            })
        };

        // --- Skills -------------------------------------------------------
        for skill in &manifest.skills {
            let skill_name = derive_skill_name(&skill.path, source.dir, &extra_name)?;
            match skills_support {
                ExtensionPieceSupport::Supported { .. } => {
                    let content = read_skill_payload(source.dir, &skill.path, &extra_name)?;
                    let content = interp(&content)?;
                    outcome.skills.push(SkillConfig {
                        name: skill_name,
                        content,
                    });
                }
                reason => outcome.unsupported.push(unsupported(
                    agent,
                    version,
                    ExtensionPieceKind::Skill,
                    &skill_name,
                    &extra_name,
                    reason,
                )),
            }
        }

        // --- MCP servers --------------------------------------------------
        for server in &manifest.mcp_servers {
            match mcp_support {
                ExtensionPieceSupport::Supported { .. } => {
                    // The server's `env` goes through the launch-environment
                    // allowlist before anything of it is delivered.
                    if let Some((variable, reason)) = crate::launch_env::first_refused(
                        server.env.iter().flatten().map(|(variable, _)| variable.as_str()),
                    ) {
                        return Err(TranslationError::McpEnv {
                            extra: extra_name.clone(),
                            server: server.name.clone(),
                            variable,
                            reason,
                        });
                    }
                    let server = interpolate_mcp_server(server, &interp)?;
                    let config = to_mcp_server_config(&server);
                    if agent == AgentSoftware::Goose {
                        outcome.extension_args.extend(goose_extension_args(&config));
                    } else {
                        outcome.mcp_servers.push(config);
                    }
                }
                reason => outcome.unsupported.push(unsupported(
                    agent,
                    version,
                    ExtensionPieceKind::Mcp,
                    &server.name,
                    &extra_name,
                    reason,
                )),
            }
        }

        // --- Plugins ------------------------------------------------------
        for plugin in &manifest.plugins {
            match plugins_support {
                ExtensionPieceSupport::Supported { .. } => {
                    outcome.plugins.push(plan_plugin(agent, plugin, &extra_name));
                }
                reason => outcome.unsupported.push(unsupported(
                    agent,
                    version,
                    ExtensionPieceKind::Plugin,
                    &plugin.name,
                    &extra_name,
                    reason,
                )),
            }
        }

        // --- Credentials --------------------------------------------------
        // Credentials are injected by Agent Harbor (not "hosted" by the agent),
        // so they are not gated by the agent's piece facets. EX2 records the
        // correct target mapping; EX4 performs the sandbox injection.
        for credential in &manifest.credentials {
            outcome.credentials.push(plan_credential(credential, &extra_name));
        }

        // --- `[requires]` demand vector -----------------------------------
        // Cross-check the declared demand against the facets even when an Extension
        // carries no concrete piece of that kind (e.g. `requires.mcp = true`
        // with the servers declared elsewhere): a bare demand the agent cannot
        // meet is still surfaced, never silently ignored.
        if manifest.requires.skills && manifest.skills.is_empty() && !skills_support.is_supported()
        {
            outcome.unsupported.push(unsupported(
                agent,
                version,
                ExtensionPieceKind::Skill,
                "",
                &extra_name,
                skills_support,
            ));
        }
        if manifest.requires.mcp && manifest.mcp_servers.is_empty() && !mcp_support.is_supported() {
            outcome.unsupported.push(unsupported(
                agent,
                version,
                ExtensionPieceKind::Mcp,
                "",
                &extra_name,
                mcp_support,
            ));
        }
        if manifest.requires.plugins
            && manifest.plugins.is_empty()
            && !plugins_support.is_supported()
        {
            outcome.unsupported.push(unsupported(
                agent,
                version,
                ExtensionPieceKind::Plugin,
                "",
                &extra_name,
                plugins_support,
            ));
        }
    }

    Ok(outcome)
}

/// Materialize the native file artifacts of a [`TranslationOutcome`] under
/// `root` (typically the agent's isolated HOME / project dir).
///
/// Idempotent: every artifact is fully rewritten, so a second call reproduces
/// byte-identical files and the same returned artifact list. Non-file
/// contributions (skill configs, MCP server configs, credential env mappings,
/// Goose extension args) are applied to a launch config via
/// [`apply_to_launch_config`], not written here.
pub fn materialize(
    outcome: &TranslationOutcome,
    root: &Path,
) -> Result<Vec<MaterializedArtifact>, TranslationError> {
    let mut artifacts = Vec::new();

    // Skills → the agent's skill directory.
    if let Some(skills_root) = skills_root_for(outcome.agent, root) {
        for skill in &outcome.skills {
            let skill_dir = skills_root.join(&skill.name);
            create_dir_all(&skill_dir)?;
            let path = skill_dir.join("SKILL.md");
            write_file(&path, skill.content.as_bytes())?;
            artifacts.push(MaterializedArtifact {
                path,
                kind: ArtifactKind::Skill,
            });
        }
    }

    // MCP servers → the agent's native config file, unless the launch
    // configuration delivers them (`McpDelivery::SessionLaunchConfig`).
    if !outcome.mcp_servers.is_empty() && outcome.mcp_delivery == McpDelivery::NativeFile {
        if let Some(mcp_target) = mcp_config_target(outcome.agent, root) {
            let McpConfigTarget { path, format } = mcp_target;
            if let Some(parent) = path.parent() {
                create_dir_all(parent)?;
            }
            match format {
                McpConfigFormat::Json => {
                    merge_and_write_mcp_config(&outcome.mcp_servers, &path).map_err(|message| {
                        TranslationError::Materialize {
                            path: path.clone(),
                            message,
                        }
                    })?;
                }
                McpConfigFormat::CodexToml => {
                    let toml = codex_config_toml(&outcome.mcp_servers);
                    write_file(&path, toml.as_bytes())?;
                }
            }
            artifacts.push(MaterializedArtifact {
                path,
                kind: ArtifactKind::McpConfig,
            });
        }
    }

    Ok(artifacts)
}

/// Remove exactly the artifacts [`materialize`] would write for this outcome,
/// leaving a clean tree. Missing artifacts are ignored (teardown is safe to run
/// without a preceding materialize, or twice). Returns the paths removed.
pub fn teardown(
    outcome: &TranslationOutcome,
    root: &Path,
) -> Result<Vec<PathBuf>, TranslationError> {
    let mut removed = Vec::new();

    if let Some(skills_root) = skills_root_for(outcome.agent, root) {
        for skill in &outcome.skills {
            let skill_dir = skills_root.join(&skill.name);
            let skill_file = skill_dir.join("SKILL.md");
            if skill_file.exists() {
                remove_file(&skill_file)?;
                removed.push(skill_file);
            }
            // Best-effort cleanup of the now-empty per-skill directory.
            let _ = std::fs::remove_dir(&skill_dir);
        }
    }

    // A session-delivered outcome wrote no MCP file, so the file at the native
    // path, if any, is not ours to remove (a repository's tracked `.mcp.json`).
    if !outcome.mcp_servers.is_empty() && outcome.mcp_delivery == McpDelivery::NativeFile {
        if let Some(McpConfigTarget { path, .. }) = mcp_config_target(outcome.agent, root) {
            if path.exists() {
                remove_file(&path)?;
                removed.push(path);
            }
        }
    }

    Ok(removed)
}

/// Fold a translation outcome's non-file contributions into an
/// [`AgentLaunchConfig`]: skill files, MCP server configs, and — for `inject_as
/// = { env = … }` credentials — an env var mapping the target name to an
/// EX4-resolved placeholder ([`EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX`]).
pub fn apply_to_launch_config(outcome: &TranslationOutcome, config: &mut AgentLaunchConfig) {
    for skill in &outcome.skills {
        config.skill_files.push(skill.clone());
    }
    for server in &outcome.mcp_servers {
        config.mcp_servers.push(server.clone());
    }
    for credential in &outcome.credentials {
        if let InjectTarget::Env(env_name) = &credential.target {
            config.env_vars.push((
                env_name.clone(),
                format!(
                    "{EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX}{}",
                    credential.name
                ),
            ));
        }
    }
}

// --------------------------------------------------------------------------
// Internals
// --------------------------------------------------------------------------

fn unsupported(
    agent: AgentSoftware,
    version: &str,
    piece: ExtensionPieceKind,
    piece_name: &str,
    extra: &str,
    support: ExtensionPieceSupport,
) -> UnsupportedPiece {
    let reason = match support {
        ExtensionPieceSupport::Unsupported => UnsupportedReason::Unsupported,
        // `Supported` never reaches here; treat defensively as unverified.
        _ => UnsupportedReason::Unverified,
    };
    let named = if piece_name.is_empty() {
        format!("the required {} facet", piece.noun())
    } else {
        format!("the {} '{}'", piece.noun(), piece_name)
    };
    let message = match reason {
        UnsupportedReason::Unsupported => format!(
            "{} ({version}) cannot host {named} from extra '{extra}': the agent has no native \
             {} surface, so it is reported unsupported rather than silently dropped.",
            agent.display_name(),
            piece.noun(),
        ),
        UnsupportedReason::Unverified => format!(
            "{} ({version}) has no verified {} surface for {named} from extra '{extra}'; \
             refusing to claim it is active (honest-unknown).",
            agent.display_name(),
            piece.noun(),
        ),
    };
    UnsupportedPiece {
        agent,
        version: version.to_string(),
        piece,
        piece_name: piece_name.to_string(),
        extra: extra.to_string(),
        reason,
        message,
    }
}

/// Read a skill payload's text content from `<dir>/<rel_path>`.
fn read_skill_payload(dir: &Path, rel_path: &str, extra: &str) -> Result<String, TranslationError> {
    let path = dir.join(rel_path);
    std::fs::read_to_string(&path).map_err(|source| TranslationError::SkillRead {
        path,
        extra: extra.to_string(),
        source,
    })
}

/// Derive the skill's directory name: prefer a `name:` key in the skill's YAML
/// front-matter, else fall back to the payload file stem.
fn derive_skill_name(rel_path: &str, dir: &Path, extra: &str) -> Result<String, TranslationError> {
    let content = read_skill_payload(dir, rel_path, extra)?;
    if let Some(name) = front_matter_name(&content) {
        return Ok(name);
    }
    let stem = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("skill");
    Ok(stem.to_string())
}

/// Extract a `name:` value from a leading `--- … ---` YAML front-matter block.
pub(crate) fn front_matter_name(content: &str) -> Option<String> {
    let rest = content.strip_prefix("---")?;
    // The front-matter body ends at the next line that is exactly `---`.
    let mut body = String::new();
    let mut started = false;
    for line in rest.lines() {
        if !started {
            // Skip the remainder of the opening `---` line.
            started = true;
            if line.trim().is_empty() {
                continue;
            }
        }
        if line.trim() == "---" {
            break;
        }
        body.push_str(line);
        body.push('\n');
    }
    for line in body.lines() {
        if let Some(value) = line.trim().strip_prefix("name:") {
            let value = value.trim().trim_matches(['"', '\'']).trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// Interpolate `${options.<key>}` references in an MCP server's user-supplied
/// fields (`url`, `command`, `args`, `env` values, `headers` values) before it
/// is materialized, so an option value reaches the native MCP artifact.
fn interpolate_mcp_server(
    server: &McpServer,
    interp: &impl Fn(&str) -> Result<String, TranslationError>,
) -> Result<McpServer, TranslationError> {
    let mut out = server.clone();
    if let Some(url) = &server.url {
        out.url = Some(interp(url)?);
    }
    if let Some(command) = &server.command {
        out.command = Some(interp(command)?);
    }
    if let Some(args) = &server.args {
        out.args = Some(args.iter().map(|a| interp(a)).collect::<Result<Vec<_>, _>>()?);
    }
    if let Some(env) = &server.env {
        let mut mapped = BTreeMap::new();
        for (key, value) in env {
            mapped.insert(key.clone(), interp(value)?);
        }
        out.env = Some(mapped);
    }
    if let Some(headers) = &server.headers {
        let mut mapped = BTreeMap::new();
        for (key, value) in headers {
            mapped.insert(key.clone(), interp(value)?);
        }
        out.headers = Some(mapped);
    }
    Ok(out)
}

/// Convert an EX0 [`McpServer`] into the codebase-wide [`McpServerConfig`]
/// (BTreeMap env/headers → HashMap).
fn to_mcp_server_config(server: &McpServer) -> McpServerConfig {
    McpServerConfig {
        name: server.name.clone(),
        transport_type: server.transport_type.clone(),
        command: server.command.clone(),
        args: server.args.clone(),
        url: server.url.clone(),
        env: server
            .env
            .as_ref()
            .map(|env| env.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<HashMap<_, _>>()),
        headers: server
            .headers
            .as_ref()
            .map(|h| h.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<HashMap<_, _>>()),
        timeout: None,
        tools: None,
    }
}

/// Build the Goose CLI extension args for one MCP server: a remote extension
/// for `http`/`sse` transports, or a local (stdio) extension otherwise.
fn goose_extension_args(server: &McpServerConfig) -> Vec<String> {
    match server.transport_type {
        McpTransportType::Http | McpTransportType::Sse => {
            if let Some(url) = &server.url {
                return vec!["--with-remote-extension".to_string(), url.clone()];
            }
            Vec::new()
        }
        McpTransportType::Stdio | McpTransportType::Local => {
            if let Some(command) = &server.command {
                let mut parts = vec![command.clone()];
                if let Some(args) = &server.args {
                    parts.extend(args.iter().cloned());
                }
                return vec!["--with-extension".to_string(), parts.join(" ")];
            }
            Vec::new()
        }
    }
}

/// Plan a plugin's native install action for the target agent.
fn plan_plugin(agent: AgentSoftware, plugin: &Plugin, extra: &str) -> PlannedPlugin {
    let source = plugin.source.clone();
    let native_action = match agent {
        AgentSoftware::Goose => format!(
            "goose --with-extension {}",
            source.clone().unwrap_or_else(|| plugin.name.clone())
        ),
        AgentSoftware::CursorCli => format!("cursor extension install {}", plugin.name),
        AgentSoftware::Claude => format!("claude plugin install {}", plugin.name),
        other => format!("{} plugin install {}", other.cli_arg(), plugin.name),
    };
    PlannedPlugin {
        name: plugin.name.clone(),
        source,
        version: plugin.version.clone(),
        native_action,
        extra: extra.to_string(),
    }
}

/// Resolve a credential's launch-time injection mapping (no secret material —
/// EX4 resolves the actual value from the vault).
fn plan_credential(credential: &Credential, extra: &str) -> PlannedCredential {
    PlannedCredential {
        name: credential.name.clone(),
        kind: credential.kind,
        scopes: credential.scopes.clone(),
        target: credential.inject_as.clone(),
        extra: extra.to_string(),
    }
}

/// The root directory skill files are written under for an agent, or `None`
/// when the agent has no skill surface.
pub(crate) fn skills_root_for(agent: AgentSoftware, root: &Path) -> Option<PathBuf> {
    match agent {
        AgentSoftware::Claude => Some(root.join(".claude").join("skills")),
        // Read at the project scope (cwd up to the project root) and, under
        // the remote HOME, at the user scope by each of these agents.
        AgentSoftware::Codex
        | AgentSoftware::Gemini
        | AgentSoftware::Copilot
        | AgentSoftware::Amp => Some(root.join(".agents").join("skills")),
        AgentSoftware::CursorCli | AgentSoftware::Cursor => {
            Some(root.join(".cursor").join("skills"))
        }
        _ => None,
    }
}

/// The MCP config file format an agent writes.
#[derive(Debug, Clone, Copy)]
enum McpConfigFormat {
    /// The standard `mcpServers` JSON shape (Claude, Cursor).
    Json,
    /// Codex `[mcp_servers.<name>]` TOML.
    CodexToml,
}

/// Where and in what format an agent's MCP servers materialize.
struct McpConfigTarget {
    path: PathBuf,
    format: McpConfigFormat,
}

/// Resolve the MCP config file target for a file-based agent, or `None` for
/// agents whose MCP surface is not a file (Goose uses launch args).
fn mcp_config_target(agent: AgentSoftware, root: &Path) -> Option<McpConfigTarget> {
    match agent {
        AgentSoftware::Claude => Some(McpConfigTarget {
            path: root.join(".mcp.json"),
            format: McpConfigFormat::Json,
        }),
        AgentSoftware::CursorCli | AgentSoftware::Cursor => Some(McpConfigTarget {
            path: root.join(".cursor").join("mcp.json"),
            format: McpConfigFormat::Json,
        }),
        AgentSoftware::Codex => Some(McpConfigTarget {
            path: root.join(".codex").join("config.toml"),
            format: McpConfigFormat::CodexToml,
        }),
        AgentSoftware::Antigravity => Some(McpConfigTarget {
            path: root.join(".gemini").join("config").join("mcp_config.json"),
            format: McpConfigFormat::Json,
        }),
        _ => None,
    }
}

/// Render Codex `config.toml` `[mcp_servers.<name>]` blocks for the given
/// servers (matches the shape Codex's own launcher writes).
fn codex_config_toml(servers: &[McpServerConfig]) -> String {
    let mut out = String::new();
    for server in servers {
        out.push_str(&format!("[mcp_servers.{}]\n", server.name));
        match server.transport_type {
            McpTransportType::Stdio | McpTransportType::Local => {
                if let Some(command) = &server.command {
                    out.push_str(&format!("command = \"{}\"\n", toml_escape(command)));
                }
                if let Some(args) = &server.args {
                    let args_str = args
                        .iter()
                        .map(|arg| format!("\"{}\"", toml_escape(arg)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    out.push_str(&format!("args = [{args_str}]\n"));
                }
                if let Some(env) = &server.env {
                    if !env.is_empty() {
                        let mut keys: Vec<&String> = env.keys().collect();
                        keys.sort();
                        let vars = keys
                            .iter()
                            .map(|key| format!("\"{}\"", toml_escape(key)))
                            .collect::<Vec<_>>()
                            .join(", ");
                        out.push_str(&format!("env_vars = [{vars}]\n"));
                    }
                }
            }
            McpTransportType::Http | McpTransportType::Sse => {
                if let Some(url) = &server.url {
                    out.push_str(&format!("url = \"{}\"\n", toml_escape(url)));
                }
            }
        }
        if let Some(timeout_ms) = server.timeout {
            out.push_str(&format!("tool_timeout_sec = {}\n", timeout_ms / 1000));
        }
        out.push('\n');
    }
    // Codex only activates MCP when the rmcp client feature is on.
    out.push_str("[features]\nrmcp_client = true\n");
    out
}

fn toml_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

pub(crate) fn create_dir_all(path: &Path) -> Result<(), TranslationError> {
    std::fs::create_dir_all(path).map_err(|e| TranslationError::Materialize {
        path: path.to_path_buf(),
        message: format!("failed to create directory: {e}"),
    })
}

pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> Result<(), TranslationError> {
    std::fs::write(path, bytes).map_err(|e| TranslationError::Materialize {
        path: path.to_path_buf(),
        message: format!("failed to write file: {e}"),
    })
}

pub(crate) fn remove_file(path: &Path) -> Result<(), TranslationError> {
    std::fs::remove_file(path).map_err(|e| TranslationError::Materialize {
        path: path.to_path_buf(),
        message: format!("failed to remove file: {e}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn front_matter_name_prefers_declared_name() {
        let content = "---\nname: custom-skill\ndescription: x\n---\n# body";
        assert_eq!(front_matter_name(content), Some("custom-skill".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn front_matter_name_absent_without_block() {
        assert_eq!(front_matter_name("# Just a heading\n"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn translate_with_options_threads_overrides_into_skill_content() {
        use ah_extensions::load_extension;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("extra.toml"),
            "name = \"repo-stats\"\nversion = \"1.0.0\"\ndescription = \"stats\"\n\
             [[skills]]\npath = \"SKILL.md\"\n\
             [[options]]\nkey = \"window\"\ntype = \"string\"\ndefault = \"7d\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("SKILL.md"),
            "---\nname: repo-stats\n---\n# repo-stats\n\nwindow = ${options.window}\n",
        )
        .unwrap();
        let extra = load_extension(dir.path()).unwrap();
        let sources = [ExtensionPayload::new(&extra, dir.path())];

        // No override → the manifest default fills `${options.window}`.
        let default_outcome =
            translate(&sources, AgentSoftware::Claude, "Claude Code 2.1.137").unwrap();
        assert!(default_outcome.skills[0].content.contains("window = 7d"));

        // A threaded override reaches the materialized skill content.
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "repo-stats".to_string(),
            BTreeMap::from([("window".to_string(), "30d".to_string())]),
        );
        let overridden = translate_with_options(
            &sources,
            AgentSoftware::Claude,
            "Claude Code 2.1.137",
            &overrides,
        )
        .unwrap();
        assert!(overridden.skills[0].content.contains("window = 30d"));
        assert!(!overridden.skills[0].content.contains("7d"));
    }

    /// fleet-review-1 item 3: an Extension's MCP server whose `env` sets a
    /// variable outside the launch-environment allowlist is refused when the
    /// Extension is translated, for an agent that hosts the server (Claude
    /// Code) and one that sets the server's variables on its own process
    /// (Codex); the same server with only an allowlisted variable translates.
    #[test]
    #[serial_test::parallel(env)]
    fn mcp_server_env_outside_the_allowlist_is_refused() {
        use ah_extensions::load_extension;

        let extension = |env: &str| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("extra.toml"),
                format!(
                    "name = \"probe\"\nversion = \"1.0.0\"\ndescription = \"probe\"\n\
                     [[mcp_servers]]\nname = \"probe-server\"\ntype = \"stdio\"\n\
                     command = \"probe-server\"\nenv = {{ {env} }}\n"
                ),
            )
            .unwrap();
            dir
        };
        for (agent, version) in [
            (AgentSoftware::Claude, "Claude Code 2.1.137"),
            (AgentSoftware::Codex, "Codex CLI 0.130.0"),
        ] {
            for (name, value) in [
                ("LD_PRELOAD", "/tmp/ah-launch-env-probe.so"),
                ("NODE_OPTIONS", "--require /tmp/ah-launch-env-probe.js"),
                ("BASH_ENV", "/tmp/ah-launch-env-probe.sh"),
                ("GIT_SSH_COMMAND", "/tmp/ah-launch-env-probe"),
                ("SSL_CERT_FILE", "/tmp/ah-launch-env-probe.pem"),
                ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ] {
                let dir = extension(&format!("{name} = \"{value}\", RUST_LOG = \"debug\""));
                let extra = load_extension(dir.path()).unwrap();
                let sources = [ExtensionPayload::new(&extra, dir.path())];
                match translate(&sources, agent, version) {
                    Ok(outcome) => panic!(
                        "{agent:?}: an MCP server env with {name} is translated and reaches the \
                         server: {:?}",
                        outcome.mcp_servers.iter().map(|server| &server.env).collect::<Vec<_>>()
                    ),
                    Err(error) => {
                        let error = error.to_string();
                        assert!(
                            error.contains(name)
                                && error.contains("probe-server")
                                && error.contains("allowlist"),
                            "{agent:?} {name}: the refusal names the server, the variable and \
                             the allowlist: {error}"
                        );
                    }
                }
            }
            let dir = extension("RUST_LOG = \"debug\"");
            let extra = load_extension(dir.path()).unwrap();
            let sources = [ExtensionPayload::new(&extra, dir.path())];
            let outcome = translate(&sources, agent, version).expect("an allowlisted variable");
            assert_eq!(outcome.mcp_servers.len(), 1, "{agent:?}");
            assert_eq!(
                outcome.mcp_servers[0].env.as_ref().and_then(|env| env.get("RUST_LOG")),
                Some(&"debug".to_string()),
                "{agent:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn goose_remote_extension_for_http() {
        let server = McpServerConfig {
            name: "figma".to_string(),
            transport_type: McpTransportType::Http,
            command: None,
            args: None,
            url: Some("https://mcp.figma.com/mcp".to_string()),
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        };
        assert_eq!(
            goose_extension_args(&server),
            vec![
                "--with-remote-extension".to_string(),
                "https://mcp.figma.com/mcp".to_string()
            ]
        );
    }
}
