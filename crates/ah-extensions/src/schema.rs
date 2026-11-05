// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extra manifest schema — serde-derived Rust types mirroring the
//! `extra.toml` format defined in
//! [`specs/Extras.md`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Extras.md).
//!
//! All structs use `#[serde(deny_unknown_fields)]` so typos in a user's
//! manifest surface as errors rather than being silently ignored, and the
//! credential `kind` is constrained to the registered set via
//! [`CredentialKind`] so unregistered kinds are rejected at parse time.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use ah_domain_types::McpTransportType;
use serde::{Deserialize, Serialize};

/// Errors returned by the Extra parser, loader, and resolver.
#[derive(thiserror::Error, Debug)]
pub enum ExtraError {
    /// IO error reading the manifest or a payload file.
    #[error("io error reading {path:?}: {source}")]
    Io {
        /// Path that caused the error.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },

    /// A payload file referenced by the manifest is missing or unreadable.
    #[error("extra payload missing: {path:?}: {source}")]
    MissingPayload {
        /// Path of the missing payload file.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },

    /// TOML parse error. Wraps `toml::de::Error`, which carries span info and
    /// produces the `unknown field` / `unknown variant` diagnostics that make
    /// unknown fields and unregistered credential kinds fail with a clear
    /// message.
    #[error("extra manifest parse error: {0}")]
    Parse(#[from] toml::de::Error),

    /// Semantic validation error (e.g. duplicate MCP server name within one
    /// Extra, empty `name`, or a payload path escaping the Extra root).
    #[error("extra validation error: {0}")]
    Validation(String),

    /// A malformed `name[@version]` Extra reference.
    #[error("invalid extra reference '{0}'")]
    InvalidReference(String),

    /// Two different Extras in the resolved set declare the same MCP server
    /// name — reported instead of silently merging.
    #[error(
        "mcp server name '{server}' conflicts between extras '{first}' and '{second}'; \
         extras must not redeclare the same MCP server"
    )]
    McpServerConflict {
        /// The clashing MCP server name.
        server: String,
        /// Name of the Extra that first declared the server.
        first: String,
        /// Name of the Extra that redeclared it.
        second: String,
    },

    /// Two different Extras in the resolved set inject a credential into the
    /// same target (e.g. both `inject_as = { env = "FIGMA_API_KEY" }`).
    #[error(
        "credential injection target '{target}' conflicts between extras '{first}' and '{second}'; \
         extras must not inject into the same target"
    )]
    CredentialInjectionConflict {
        /// The clashing injection target key (e.g. `env:FIGMA_API_KEY`).
        target: String,
        /// Name of the Extra that first claimed the target.
        first: String,
        /// Name of the Extra that reused it.
        second: String,
    },

    /// Two Extras share a `name` but resolve to different version identities
    /// (a different `version` or content hash) — an ambiguous request.
    #[error("extra '{name}' requested with conflicting versions: '{first}' vs '{second}'")]
    VersionConflict {
        /// The Extra name requested twice.
        name: String,
        /// First version identity seen.
        first: String,
        /// Conflicting version identity seen later.
        second: String,
    },
}

/// The registered credential kinds an Extra may declare.
///
/// These mirror the `AuthMode` classes in
/// `crates/ah-agents/src/traits.rs` (`api_key`, `oauth_subscription`,
/// `bearer_token`). The `#[serde(rename_all = "snake_case")]` attribute makes
/// the TOML spelling exactly those three tokens; any other spelling is
/// rejected by serde with an `unknown variant` error, which is how
/// unregistered credential kinds fail with a clear message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    /// Standard API-key credential (`api_key`).
    ApiKey,
    /// OAuth / subscription token credential (`oauth_subscription`).
    OauthSubscription,
    /// Opaque provider-native bearer token (`bearer_token`); the Figma PAT is
    /// the motivating example.
    BearerToken,
}

/// Where a resolved credential is materialized into the launched agent's
/// sandbox. Serialized as a single-key inline table, e.g.
/// `inject_as = { env = "FIGMA_API_KEY" }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InjectTarget {
    /// Inject as an environment variable of the given name.
    Env(String),
    /// Inject as a keychain / secret-store entry of the given name.
    Keychain(String),
    /// Inject as a file at the given (sandbox-relative) path.
    File(String),
}

impl InjectTarget {
    /// A canonical, collision-detecting key for this injection target, used by
    /// the resolver to detect two Extras injecting into the same place.
    /// Distinct target kinds never collide (`env:X` vs `file:X`).
    pub fn target_key(&self) -> String {
        match self {
            InjectTarget::Env(name) => format!("env:{name}"),
            InjectTarget::Keychain(name) => format!("keychain:{name}"),
            InjectTarget::File(path) => format!("file:{path}"),
        }
    }
}

/// A `[[skills]]` entry — an agent-native skill file delivered by the Extra.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skill {
    /// Path to the skill file, relative to the Extra directory root.
    pub path: String,
}

/// A `[[mcp_servers]]` entry — a Model Context Protocol server the Extra
/// contributes. Reuses [`McpTransportType`] for the `type` field so the shape
/// matches the rest of the codebase's MCP config.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServer {
    /// Server name (the key under which the translator materializes it).
    pub name: String,

    /// Transport type: `stdio`, `local`, `http`, or `sse`.
    #[serde(rename = "type")]
    pub transport_type: McpTransportType,

    /// URL endpoint (for `http` / `sse` transports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,

    /// Command to execute (for `stdio` / `local` transports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,

    /// Arguments for the command (for `stdio` / `local` transports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,

    /// Environment variables for the MCP server process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,

    /// HTTP headers (for `http` / `sse` transports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
}

impl McpServer {
    /// Validate that the transport-specific fields are consistent with the
    /// declared [`McpTransportType`].
    fn validate(&self) -> Result<(), ExtraError> {
        match self.transport_type {
            McpTransportType::Stdio | McpTransportType::Local => {
                if self.command.is_none() {
                    return Err(ExtraError::Validation(format!(
                        "mcp server '{}': stdio/local transport requires a 'command'",
                        self.name
                    )));
                }
                if self.url.is_some() {
                    return Err(ExtraError::Validation(format!(
                        "mcp server '{}': stdio/local transport must not set 'url'",
                        self.name
                    )));
                }
            }
            McpTransportType::Http | McpTransportType::Sse => {
                if self.url.is_none() {
                    return Err(ExtraError::Validation(format!(
                        "mcp server '{}': http/sse transport requires a 'url'",
                        self.name
                    )));
                }
                if self.command.is_some() {
                    return Err(ExtraError::Validation(format!(
                        "mcp server '{}': http/sse transport must not set 'command'",
                        self.name
                    )));
                }
            }
        }
        Ok(())
    }
}

/// A `[[credentials]]` entry — a vault-backed secret the Extra requires,
/// injected at launch per [`InjectTarget`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    /// Credential name (the key under which it is stored/looked up).
    pub name: String,

    /// Credential class, constrained to the registered [`CredentialKind`] set.
    pub kind: CredentialKind,

    /// Optional capability scopes the credential is limited to.
    #[serde(default)]
    pub scopes: Vec<String>,

    /// Where the resolved secret is materialized into the agent sandbox.
    pub inject_as: InjectTarget,
}

/// The `[pricing]` table — declares that an Extra is a **paid** Extra whose
/// install/launch is gated by a platform entitlement for `sku` (EX9).
///
/// A free / skills-only Extra omits `[pricing]` entirely. When present, the
/// launch path consults the injectable `EntitlementSource`
/// ([`crate::entitlement`]) for the requesting org; an unentitled (or
/// unknown/fail-closed) SKU is REFUSED before any materialization or credential
/// injection. See `specs/Extras.md` §"Extras Marketplace" (Paid Extras).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pricing {
    /// The platform price-catalog SKU that entitles this Extra (e.g.
    /// `extra-figma-pro`). Non-empty; validated at parse time.
    pub sku: String,
}

/// A `[[plugins]]` entry — an optional agent-native plugin/extension.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plugin {
    /// Plugin name / identifier.
    pub name: String,

    /// Optional source reference (registry id, URL, or path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,

    /// Optional pinned version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// The `[requires]` capability-facets table — which facets the Extra needs an
/// agent to support (consumed by EX2's feasibility gate).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    /// The Extra needs MCP-server support.
    #[serde(default)]
    pub mcp: bool,
    /// The Extra needs skill-file support.
    #[serde(default)]
    pub skills: bool,
    /// The Extra needs plugin/extension support.
    #[serde(default)]
    pub plugins: bool,
    /// The Extra needs credential injection.
    #[serde(default)]
    pub credentials: bool,
}

/// A `[[ui_plugins]]` entry — a reference to a directory holding a
/// Plugin-Framework `ah-plugin.json` manifest (one or more `panel` /
/// `inbox-item` / `activity-feed` / `slot` UI plugins).
///
/// This is the unification that folds the Plugin-Framework `ah-extra.json`
/// `ExtraBundle` into `extra.toml`: instead of a separate envelope wrapping a
/// plugin directory, an Extra references the plugin directory directly. The
/// directory is **validated** (it must carry a parseable `ah-plugin.json`) by
/// [`load_extra`], but **not executed** here — the Plugin Host loads it under
/// EX11's enablement projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiPlugin {
    /// Path to the directory containing an `ah-plugin.json`, relative to the
    /// Extra directory root.
    pub path: String,
}

/// A dedicated Active Proxy part. Routing comes from this closed table type,
/// never a filename, UI protocol field, or author-provided executable type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveProxyPlugin {
    /// Stable ID unique among Active Proxy parts in this Extra.
    pub id: String,
    /// Extra-root-relative path to the dedicated TOML manifest.
    pub manifest: String,
}

/// A project materializer an Extension contributes: an executable inside the
/// Extension that speaks the project materializer protocol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectMaterializerPart {
    /// Registry ID: lowercase letters, digits, `-` or `_`, unique within the
    /// Extension.
    pub id: String,
    /// Extension-root-relative path of the executable.
    pub executable: String,
    /// Arguments passed after the executable, verbatim (no shell).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// The protocol version the executable speaks.
    pub protocol_version: u32,
    /// Capabilities it may need (the protocol's vocabulary).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_capabilities: Vec<String>,
}

/// Where a [`PromptFragment`]'s text goes in an assembled prompt
/// (`specs/Enabled-Practices.md` § "Prompt assembly").
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PromptFragmentTarget {
    /// After the base prompt, before the role prompt, in the system text.
    Base,
    /// After the role prompt, in the system text.
    Role,
    /// In the task turn (the first user message), never in the system text.
    Task,
}

impl PromptFragmentTarget {
    /// The manifest token (`base`, `role`, `task`).
    pub fn token(self) -> &'static str {
        match self {
            PromptFragmentTarget::Base => "base",
            PromptFragmentTarget::Role => "role",
            PromptFragmentTarget::Task => "task",
        }
    }
}

/// The prompt tiers a fragment can be limited to: the `lite` prompt appended
/// to an agent's own system prompt, and the `full` prompt that replaces it.
pub const PROMPT_TIERS: &[&str] = &["full", "lite"];

/// The `<!-- ah-lib:include … -->` marker that `ah-lib` prompt assets use to
/// pull in a shared fragment. Fragment text is **not** an `ah-lib` asset, so a
/// fragment file carrying the marker is refused at install-time validation
/// (`specs/Extensions.md` § "`[[prompt_fragments]]`").
pub const AH_LIB_INCLUDE_MARKER: &str = "<!-- ah-lib:include";

/// A `[[prompt_fragments]]` part: instruction text the Extension contributes to
/// the prompts of sessions whose resolved Extension set contains it
/// (`specs/Extensions.md` § "`[[prompt_fragments]]`").
///
/// Exactly one of [`path`](Self::path) (a file) and
/// [`program`](Self::program) (a prompt program run under the workflow-command
/// contract, `ah_workflows::prompt_program`) is set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptFragment {
    /// Stable ID, unique among the Extension's fragments; the last ordering
    /// tie-breaker.
    pub id: String,
    /// Where the text goes.
    pub target: PromptFragmentTarget,
    /// The roles whose sessions receive it; empty means every role.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// The tiers (`full`, `lite`) that receive it; empty means both.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tiers: Vec<String>,
    /// Position within the target: ascending, then Extension name, then
    /// [`id`](Self::id).
    #[serde(default)]
    pub order: i64,
    /// The fragment file: a plain path inside the Extension, an `ah-lib://`
    /// asset or an admin `ah-db://` virtual file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The prompt program, a path inside the Extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
}

impl PromptFragment {
    /// The fragment's file path when it is a plain path inside the Extension's
    /// payload (not an `ah-lib://` or `ah-db://` reference).
    pub fn payload_path(&self) -> Option<&str> {
        self.path.as_deref().filter(|path| !path.contains("://"))
    }

    /// Whether this fragment applies to `role` at `tier`.
    pub fn applies_to(&self, role: &str, tier: &str) -> bool {
        (self.roles.is_empty() || self.roles.iter().any(|r| r == role))
            && (self.tiers.is_empty() || self.tiers.iter().any(|t| t == tier))
    }
}

/// The declared type of an [`ExtraOption`] — mirrors the
/// `string | bool | int | enum | secret-ref | duration` set from
/// `specs/Extensions.md` §"Options & Schema-Driven Dialogs".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OptionType {
    /// A free-form string value.
    String,
    /// A boolean value.
    Bool,
    /// An integer value.
    Int,
    /// One of a fixed set of `enum` values.
    Enum,
    /// A reference to a vault-backed secret (resolved through the vault, never a
    /// plaintext configuration value).
    SecretRef,
    /// An interval in the configuration duration syntax (`45s`, `30m`, `2h`,
    /// `1d`; a bare number is seconds — [`ah_config_types::duration`]). Its
    /// value and `default` are strings, and `${options.<key>}` interpolates the
    /// string as written; a consumer converts it where it needs a number (a
    /// schedule's `every`, for example).
    Duration,
}

impl OptionType {
    /// The manifest token for this type (`string`, `bool`, `int`, `enum`,
    /// `secret-ref`, `duration`), the spelling the schema-driven forms and the
    /// REST options schema use.
    pub fn token(self) -> &'static str {
        match self {
            OptionType::String => "string",
            OptionType::Bool => "bool",
            OptionType::Int => "int",
            OptionType::Enum => "enum",
            OptionType::SecretRef => "secret-ref",
            OptionType::Duration => "duration",
        }
    }
}

/// The registered Extension categories (`specs/Extensions.md` §"Categories").
/// A category is a presentation label with no authority; the set is curated, so
/// a manifest naming any other category is rejected.
pub const REGISTERED_CATEGORIES: &[&str] = &["practice", WORKSPACE_TEMPLATE_CATEGORY];

/// The category of a Workspace Template Extension
/// (`specs/Workspace-Templates.md` §"Extension Manifest"). An Extension carries
/// this category if and only if it declares a `[workspace_template]` table.
pub const WORKSPACE_TEMPLATE_CATEGORY: &str = "workspace-template";

/// A scalar option value (a `default`), kept as a small `Eq`-able enum so the
/// whole [`ExtraManifest`] stays `Eq` (a bare `toml::Value` is not `Eq`).
///
/// Deserialized untagged: a TOML boolean → [`OptionValue::Bool`], an integer →
/// [`OptionValue::Int`], a string → [`OptionValue::Str`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OptionValue {
    /// A boolean default.
    Bool(bool),
    /// An integer default.
    Int(i64),
    /// A string default.
    Str(String),
}

impl OptionValue {
    /// The value rendered as the string that `${options.<key>}` interpolation
    /// substitutes into a skill or MCP-server field.
    pub fn as_interpolation_string(&self) -> String {
        match self {
            OptionValue::Bool(b) => b.to_string(),
            OptionValue::Int(i) => i.to_string(),
            OptionValue::Str(s) => s.clone(),
        }
    }
}

/// An `[[options]]` entry — one field of the Extra's typed, user-settable
/// options schema. The schema drives the product's first schema-driven form;
/// the stored VALUES are `extensions.<name>.options.<key>` config keys, and they
/// interpolate into skill and MCP-server fields via `${options.<key>}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtraOption {
    /// The option key (unique within the Extra; the `<key>` in
    /// `extensions.<name>.options.<key>` and `${options.<key>}`).
    pub key: String,

    /// The option's declared type.
    #[serde(rename = "type")]
    pub option_type: OptionType,

    /// Human-readable label for the schema-driven form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,

    /// Longer help text for the schema-driven form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// The default value used when the option is unset (feeds
    /// `${options.<key>}` interpolation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<OptionValue>,

    /// The allowed values when `type = enum` (must be non-empty for an enum).
    #[serde(rename = "enum", default, skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<String>,

    /// Whether the option must have a value (an override or a default) for the
    /// Extra to resolve.
    #[serde(default)]
    pub required: bool,
}

/// The operating model a Workspace Template configures
/// (`specs/Workspace-Templates.md` §"The Six Built-In Workspace Templates").
/// Defined once, in `ah-org-context`, next to the governance that consumes it.
pub use ah_org_context::AutonomyMode;

/// A `[[workspace_template.directories]]` entry: a workspace-relative directory
/// the template scaffolds, with the starter `README.md` text written into it
/// only when no such file exists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateDirectorySpec {
    /// Workspace-relative, `/`-separated path. Never absolute, never `..`.
    pub path: String,
    /// Starter `README.md` content for the directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme: Option<String>,
}

/// A `[[workspace_template.roles]]` entry: an organizational role the template
/// contributes to `[org.roles]` (and, through `monthly_spend_usd`, `[org.spend]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateRoleSpec {
    /// The role id, unique within the template.
    pub id: String,
    /// Human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The department the role owns (presentation grouping for the org chart).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    /// Granted request categories, or `"*"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,
    /// The role's monthly spend envelope in USD: an integer, `"unlimited"`, or
    /// a string containing `${options.<key>}` references that must resolve to
    /// one of those ([`ExtraManifest::resolve_workspace_template`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_spend_usd: Option<OptionValue>,
}

/// A `[[workspace_template.schedules]]` entry: a recurring heartbeat task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateScheduleSpec {
    /// The schedule id, unique within the template.
    pub id: String,
    /// Human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The department the schedule serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    /// Five-field POSIX cron expression or `@alias`; may contain
    /// `${options.<key>}` references.
    pub cron: String,
    /// What runs the task, such as the persistent oracle `@coordinator`.
    pub target: String,
    /// The declared role accountable for the schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_role: Option<String>,
    /// The instruction given to the target on each fire.
    pub prompt: String,
}

/// A `[[workspace_template.triggers]]` entry: an event-driven binding
/// (`specs/Trigger-Bindings.md`) the template installs, such as a forge
/// webhook that feeds the maintainer's triage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateTriggerSpec {
    /// The trigger id, unique within the template.
    pub id: String,
    /// Human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The source adapter, such as `http-webhook`.
    pub source: String,
    /// Delivery mode (`per-event`, ...), as in Trigger-Bindings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The workflow the binding runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// What handles the event, such as `@coordinator`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The declared role accountable for the trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_role: Option<String>,
    /// The instruction given to the target for each event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

/// The `[workspace_template]` table (`specs/Workspace-Templates.md`
/// §"Extension Manifest"): everything `ah workspace init --template` applies
/// beyond the Extension's own pieces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTemplateSpec {
    /// The operating model.
    pub autonomy_mode: AutonomyMode,
    /// Practice Extensions the template enables.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_practices: Vec<String>,
    /// SaaS connector Extensions suggested for `--with`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommended_connectors: Vec<String>,
    /// `<practice>.<option>` values; a string may contain `${options.<key>}`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub practice_options: BTreeMap<String, OptionValue>,
    /// Directories to scaffold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub directories: Vec<TemplateDirectorySpec>,
    /// Roles contributed to `[org.roles]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<TemplateRoleSpec>,
    /// `[org.escalation]`: request category (or `default`) to an ordered chain
    /// of role ids.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub escalation: BTreeMap<String, Vec<String>>,
    /// Recurring heartbeats.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schedules: Vec<TemplateScheduleSpec>,
    /// Event-driven bindings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<TemplateTriggerSpec>,
}

/// The `${options.<key>}` keys a string references, or an error for an
/// unterminated reference.
fn option_references(text: &str) -> Result<Vec<&str>, ExtraError> {
    const MARKER: &str = "${options.";
    let mut keys = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find(MARKER) {
        let after = &rest[pos + MARKER.len()..];
        let end = after.find('}').ok_or_else(|| {
            ExtraError::Validation(format!(
                "unterminated '${{options.…}}' reference in '{text}'"
            ))
        })?;
        keys.push(&after[..end]);
        rest = &after[end + 1..];
    }
    Ok(keys)
}

/// Whether `text` is a five-field POSIX cron expression or an `@alias`. A shape
/// check only (fields are non-empty tokens of cron characters); the scheduler
/// owns full semantic parsing (`specs/Scheduled-Tasks.md`).
fn is_cron_shaped(text: &str) -> bool {
    const ALIASES: &[&str] = &[
        "@yearly",
        "@annually",
        "@monthly",
        "@weekly",
        "@daily",
        "@midnight",
        "@hourly",
    ];
    if ALIASES.contains(&text) {
        return true;
    }
    let fields: Vec<&str> = text.split_whitespace().collect();
    fields.len() == 5
        && fields
            .iter()
            .all(|f| f.bytes().all(|b| b.is_ascii_alphanumeric() || b"*/,-?LW#".contains(&b)))
}

/// Whether `text` is a member of the closed `RequestCategory` vocabulary
/// (`task.create`, `legal.approve`, ...; `specs/Organizational-Context.md`
/// §"Request categories"). Membership is decided by `ah-org-context`, the owner of
/// the vocabulary, so a template that would be refused when its `[org]` blocks
/// are applied to a workspace is refused here instead (Workspace-Templates.md
/// §"Manifest Schema and Validation Rules"). The `"*"` wildcard and the
/// `default` escalation key are handled by the callers.
fn is_category_token(text: &str) -> bool {
    ah_org_context::is_request_category(text)
}

impl WorkspaceTemplateSpec {
    /// Validate the template against the Extension's declared `option_keys`.
    /// Fail-closed on: unsafe directory paths, duplicate ids, dangling role
    /// references, malformed escalation/grant categories, malformed cron
    /// expressions and `${options.<key>}` references to undeclared options.
    fn validate(&self, extension: &str, option_keys: &HashSet<&str>) -> Result<(), ExtraError> {
        let fail = |message: String| {
            Err(ExtraError::Validation(format!(
                "extra '{extension}': workspace_template: {message}"
            )))
        };

        // Directories: portable relative paths only, none repeated, and never
        // inside `.git` (a template must not write into repository internals).
        let mut paths = HashSet::new();
        for dir in &self.directories {
            if dir.path.starts_with('/') || dir.path.contains('\\') {
                return fail(format!(
                    "directory path '{}' must be relative with '/' separators",
                    dir.path
                ));
            }
            validate_relative_payload_path(
                &format!("extra '{extension}': workspace_template directory path"),
                &dir.path,
            )?;
            if dir.path.split('/').any(|c| c.eq_ignore_ascii_case(".git")) {
                return fail(format!("directory path '{}' enters '.git'", dir.path));
            }
            if !paths.insert(dir.path.as_str()) {
                return fail(format!(
                    "directory path '{}' is listed more than once",
                    dir.path
                ));
            }
        }

        // Roles: unique ids, well-formed grants and spend caps.
        let mut role_ids = HashSet::new();
        for role in &self.roles {
            if crate::capability::validate_identifier(&role.id).is_err() {
                return fail(format!(
                    "role id '{}' must start with a letter or digit and use only letters, \
                     digits, '.', '_' or '-'",
                    role.id
                ));
            }
            if !role_ids.insert(role.id.as_str()) {
                return fail(format!("role id '{}' is not unique", role.id));
            }
            for grant in &role.grants {
                if grant != "*" && !is_category_token(grant) {
                    return fail(format!(
                        "role '{}' grant '{grant}' is neither '*' nor a request category",
                        role.id
                    ));
                }
            }
            match &role.monthly_spend_usd {
                Some(OptionValue::Int(n)) if *n < 0 => {
                    return fail(format!(
                        "role '{}' monthly_spend_usd must not be negative",
                        role.id
                    ));
                }
                Some(OptionValue::Bool(_)) => {
                    return fail(format!(
                        "role '{}' monthly_spend_usd must be an integer, \"unlimited\" or an \
                         option reference",
                        role.id
                    ));
                }
                _ => {}
            }
        }

        // Escalation: category keys are well formed, chains name declared roles.
        for (category, chain) in &self.escalation {
            if category != "default" && !is_category_token(category) {
                return fail(format!(
                    "escalation key '{category}' is neither 'default' nor a request category"
                ));
            }
            if chain.is_empty() {
                return fail(format!("escalation chain '{category}' is empty"));
            }
            for role in chain {
                if !role_ids.contains(role.as_str()) {
                    return fail(format!(
                        "escalation chain '{category}' names undeclared role '{role}'"
                    ));
                }
            }
        }

        // Schedules and triggers: unique ids within their kind, declared owners.
        let check_owner = |owner: &Option<String>, what: &str, id: &str| match owner {
            Some(owner) if !role_ids.contains(owner.as_str()) => {
                Err(ExtraError::Validation(format!(
                    "extra '{extension}': workspace_template: {what} '{id}' owner_role names \
                     undeclared role '{owner}'"
                )))
            }
            _ => Ok(()),
        };
        let mut schedule_ids = HashSet::new();
        for schedule in &self.schedules {
            if crate::capability::validate_identifier(&schedule.id).is_err() {
                return fail(format!(
                    "schedule id '{}' is not a valid identifier",
                    schedule.id
                ));
            }
            if !schedule_ids.insert(schedule.id.as_str()) {
                return fail(format!("schedule id '{}' is not unique", schedule.id));
            }
            check_owner(&schedule.owner_role, "schedule", &schedule.id)?;
            if schedule.target.trim().is_empty() || schedule.prompt.trim().is_empty() {
                return fail(format!(
                    "schedule '{}' needs a non-empty target and prompt",
                    schedule.id
                ));
            }
            // A cron with option references is shape-checked after resolution.
            if !schedule.cron.contains("${options.") && !is_cron_shaped(&schedule.cron) {
                return fail(format!(
                    "schedule '{}' cron '{}' is not a five-field cron expression or @alias",
                    schedule.id, schedule.cron
                ));
            }
        }
        let mut trigger_ids = HashSet::new();
        for trigger in &self.triggers {
            if crate::capability::validate_identifier(&trigger.id).is_err() {
                return fail(format!(
                    "trigger id '{}' is not a valid identifier",
                    trigger.id
                ));
            }
            if !trigger_ids.insert(trigger.id.as_str()) {
                return fail(format!("trigger id '{}' is not unique", trigger.id));
            }
            if trigger.source.trim().is_empty() {
                return fail(format!("trigger '{}' needs a source", trigger.id));
            }
            check_owner(&trigger.owner_role, "trigger", &trigger.id)?;
        }

        // Practices / connectors: Extension names, no repeats.
        for (field, names) in [
            ("enabled_practices", &self.enabled_practices),
            ("recommended_connectors", &self.recommended_connectors),
        ] {
            let mut seen = HashSet::new();
            for name in names {
                crate::payload::validate_registry_component(name).map_err(|error| {
                    ExtraError::Validation(format!(
                        "extra '{extension}': workspace_template: {field} entry '{name}' is not \
                         an Extension name: {error}"
                    ))
                })?;
                if !seen.insert(name.as_str()) {
                    return fail(format!("{field} lists '{name}' more than once"));
                }
            }
        }
        for key in self.practice_options.keys() {
            match key.split_once('.') {
                Some((practice, option))
                    if !option.is_empty()
                        && self.enabled_practices.iter().any(|p| p == practice) => {}
                _ => {
                    return fail(format!(
                        "practice_options key '{key}' must be '<practice>.<option>' for an \
                         enabled practice"
                    ));
                }
            }
        }

        // `${options.<key>}` must name a declared option, so a typo fails at
        // install time rather than at the first `ah workspace init`.
        for text in self.interpolating_fields() {
            for key in option_references(text)? {
                if !option_keys.contains(key) {
                    return fail(format!("'{text}' references undeclared option '{key}'"));
                }
            }
        }
        Ok(())
    }

    /// The strings `${options.<key>}` interpolates into: practice option
    /// values, role spend caps and schedule cron expressions.
    fn interpolating_fields(&self) -> impl Iterator<Item = &str> {
        let practice = self.practice_options.values().filter_map(|v| match v {
            OptionValue::Str(s) => Some(s.as_str()),
            _ => None,
        });
        let spend = self.roles.iter().filter_map(|r| match &r.monthly_spend_usd {
            Some(OptionValue::Str(s)) => Some(s.as_str()),
            _ => None,
        });
        let cron = self.schedules.iter().map(|s| s.cron.as_str());
        practice.chain(spend).chain(cron)
    }
}

/// The parsed `extra.toml` manifest — the typed model.
///
/// This is exactly the on-disk document; [`Extra`] wraps it with a content
/// address and version identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtraManifest {
    /// Short stable identifier for the Extra.
    pub name: String,

    /// Human display name, distinct from the stable [`name`](Self::name) id so a
    /// display rename never breaks a reference. Optional; UIs fall back to
    /// `name` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,

    /// Semantic version string (e.g. `1.0.0`).
    pub version: String,

    /// One-line human-readable description.
    pub description: String,

    /// Path to a long-form markdown doc (rendered in the Marketplace card and
    /// the settings detail view), beyond the one-line `description`. A
    /// file-reference value per the configuration reform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme: Option<String>,

    /// Optional author-side deprecation hint: a reference or URL of the
    /// replacement Extra. Complements the admin-side removal remediation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,

    /// `[[skills]]` — agent-native skill files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<Skill>,

    /// `[[mcp_servers]]` — MCP servers contributed by the Extra.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServer>,

    /// `[[credentials]]` — vault-backed secrets the Extra requires.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<Credential>,

    /// `[[plugins]]` — optional agent-native plugins/extensions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<Plugin>,

    /// `[[ui_plugins]]` — Plugin-Framework UI plugin directories folded into the
    /// superset manifest (the `ah-extra.json` `ExtraBundle` replacement).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ui_plugins: Vec<UiPlugin>,

    /// Dedicated provider-item inspection/correction plugins, always inert here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_proxy_plugins: Vec<ActiveProxyPlugin>,

    /// `[[project_materializers]]` — project materializer executables the
    /// Extension contributes (`specs/Workspace-Repositories.md` §"Project
    /// materializer protocol"). A contribution is registered only while
    /// trusted configuration enables the Extension; it never affects sessions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_materializers: Vec<ProjectMaterializerPart>,

    /// `[[prompt_fragments]]` — instruction text contributed to the prompts of
    /// the sessions whose resolved Extension set contains this Extension
    /// (`specs/Extensions.md` § "`[[prompt_fragments]]`").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_fragments: Vec<PromptFragment>,

    /// `[[options]]` — the typed, user-settable options schema; values
    /// interpolate into pieces via `${options.<key>}`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ExtraOption>,

    /// Whether the Extra affects agent sessions. **Derived** by default (see
    /// [`affects_sessions`](Self::affects_sessions)); an explicit declaration
    /// overrides the derivation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affects_sessions: Option<bool>,

    /// `[requires]` — capability facets the Extra needs.
    #[serde(default)]
    pub requires: Requires,

    /// `[pricing]` — optional PAID declaration (EX9). Present only for a paid
    /// Extra; its `sku` gates install/launch through the platform entitlement.
    /// A free / skills-only Extra omits it (`None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<Pricing>,

    /// `categories` — presentation labels from [`REGISTERED_CATEGORIES`]
    /// (`practice`, `workspace-template`), filtered on by `ah extensions list --category`. A category
    /// grants no authority and changes no resolution rule.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,

    /// `provides` — the registered slots this Extension fills
    /// ([`crate::slots`]), such as `branching-model`. Checked against the slot's
    /// cardinality and contract by the final enablement-resolution step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provides: Vec<String>,

    /// `depends_on` — other Extensions (by name) that must also be effective
    /// wherever this one is. Not `requires`, which is the capability-facets
    /// table above.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,

    /// `conflicts` — other Extensions (by name) that must not be effective
    /// wherever this one is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,

    /// `default_enabled` — the default enablement a **built-in** Extension
    /// (resolved from `ah-lib://extensions/<name>`) contributes as the
    /// lowest-precedence value of its `extensions.<name>.enabled` key
    /// (`specs/Extensions.md` §"Built-in Extensions"). Absent means `false`.
    /// Only a built-in may declare it: an Extension installed into the store is
    /// enabled by configuration alone, so the store refuses a manifest that
    /// declares it rather than silently ignoring the declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,

    /// `[workspace_template]` — what `ah workspace init --template` applies
    /// (`specs/Workspace-Templates.md`). Present if and only if `categories`
    /// contains `workspace-template`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_template: Option<WorkspaceTemplateSpec>,
}

impl ExtraManifest {
    /// Apply semantic validation beyond what serde enforces:
    ///
    /// - `name`, `version`, and `description` are non-empty.
    /// - Skill payload paths are non-empty, relative, and stay under the
    ///   Extra root (no absolute paths or `..` traversal).
    /// - MCP server names are unique within the Extra and their transport
    ///   fields are consistent.
    /// - Credential names are unique within the Extra, and no two credentials
    ///   inject into the same target.
    /// - Plugin names are unique within the Extra.
    pub fn validate(&self) -> Result<(), ExtraError> {
        self.validate_inner()
    }

    /// Whether this Extra is **security-critical / privileged** for the purposes
    /// of the layered-defaults monotonic policy floor
    /// (`specs/Configuration.md` §"Security-critical keys and the
    /// monotonic policy floor" and `specs/Extras.md` §"Layered, but
    /// security-monotonic").
    ///
    /// An Extra is privileged when its payload requests sensitive access —
    /// concretely, when it carries **any** of:
    ///
    /// - a `[[credentials]]` entry (requests secret access — a vault-backed
    ///   secret injected into the sandbox), OR
    /// - an `[[mcp_servers]]` entry (an MCP server is unsandboxed: `http`/`sse`
    ///   transports reach the network, and `stdio`/`local` transports execute an
    ///   arbitrary command), OR
    /// - any code-bearing `[[plugins]]`, `[[ui_plugins]]`,
    ///   `[[active_proxy_plugins]]` or `[[project_materializers]]` entry, or a
    ///   `[[prompt_fragments]]` entry in the `program` form (requests code
    ///   execution: a prompt program runs on the launching host when the
    ///   session's prompt is assembled).
    ///
    /// This warning never grants execution, broker access or response mutation.
    ///
    /// A **non-privileged / repo-appropriate** Extra is therefore one that
    /// carries only skill files (and/or a bare `[requires]` demand): pure
    /// context a repo scope may freely add. A lower-trust scope may add a
    /// non-privileged Extra freely, but may only add a privileged one if the
    /// user/org floor already permits it.
    pub fn is_privileged(&self) -> bool {
        !self.credentials.is_empty()
            || !self.mcp_servers.is_empty()
            || !self.plugins.is_empty()
            || !self.ui_plugins.is_empty()
            || !self.active_proxy_plugins.is_empty()
            || !self.project_materializers.is_empty()
            || self.prompt_fragments.iter().any(|fragment| fragment.program.is_some())
    }

    /// The platform entitlement SKU this Extra requires when it is a **paid**
    /// Extra (declares `[pricing]`), else `None` for a free / skills-only Extra
    /// (EX9). The launch-time entitlement gate ([`crate::entitlement`]) consults
    /// the [`EntitlementSource`](crate::entitlement::EntitlementSource) exactly
    /// when this is `Some`.
    pub fn paid_sku(&self) -> Option<&str> {
        self.pricing.as_ref().map(|p| p.sku.as_str())
    }

    /// Whether this Extra affects agent sessions — the classification the
    /// resolver consumes to decide where the Extra is selectable
    /// (per-task/per-role vs per-workspace; see `specs/Extras.md`
    /// §"Enablement Resolution").
    ///
    /// **Derived** when [`affects_sessions`](Self::affects_sessions) is unset:
    /// `true` iff the Extra contributes any agent-affecting piece — a
    /// `[[skills]]`, `[[mcp_servers]]`, `[[credentials]]`, or agent-native
    /// `[[plugins]]` entry. An Active Proxy part and a `[[prompt_fragments]]`
    /// part always affect sessions and reject an explicit `false` (a fragment
    /// only takes effect in a session, and deriving `true` is what makes a
    /// fragment-only Extension selectable per role). A pure `[[ui_plugins]]`-only Extra is
    /// workspace-surface-only and derives `false`. An explicit declaration
    /// overrides the derivation only for packages without Active Proxy parts.
    pub fn affects_sessions(&self) -> bool {
        !self.active_proxy_plugins.is_empty()
            || !self.prompt_fragments.is_empty()
            || self.affects_sessions.unwrap_or({
                !self.skills.is_empty()
                    || !self.mcp_servers.is_empty()
                    || !self.credentials.is_empty()
                    || !self.plugins.is_empty()
            })
    }

    /// Resolve the effective `${options.<key>}` value map for this Extra from a
    /// set of per-scope/per-task `overrides`, filling in declared defaults.
    ///
    /// - An override for a key the Extra does not declare is an error (an
    ///   unknown option key).
    /// - A declared option with neither an override nor a default that is
    ///   `required` is an error (a missing required option).
    /// - A declared, non-required option with no value is simply omitted (a
    ///   `${options.<key>}` reference to it then fails at interpolation).
    pub fn resolve_options(
        &self,
        overrides: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, ExtraError> {
        let declared: HashSet<&str> = self.options.iter().map(|o| o.key.as_str()).collect();
        for key in overrides.keys() {
            if !declared.contains(key.as_str()) {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': unknown option key '{}'",
                    self.name, key
                )));
            }
        }

        let mut resolved = BTreeMap::new();
        for opt in &self.options {
            if let Some(value) = overrides.get(&opt.key) {
                resolved.insert(opt.key.clone(), value.clone());
            } else if let Some(default) = &opt.default {
                resolved.insert(opt.key.clone(), default.as_interpolation_string());
            } else if opt.required {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': required option '{}' has no value and no default",
                    self.name, opt.key
                )));
            }
        }
        Ok(resolved)
    }

    /// The declared `[[options]]` entry for `key`, if any.
    pub fn option(&self, key: &str) -> Option<&ExtraOption> {
        self.options.iter().find(|o| o.key == key)
    }

    /// Validate a proposed string `value` for the declared option `key` against
    /// its schema type (EX13 schema-driven validation): the key must be declared;
    /// a `bool` must parse as `true`/`false`; an `int` must parse as an integer;
    /// an `enum` value must be one of the declared allowed values. `string` and
    /// `secret-ref` accept any non-empty value (a `secret-ref` names a vault
    /// credential, resolved through the vault — never a plaintext secret here).
    ///
    /// This is the shared type-and-constraint check the settings editor, the
    /// launch-options dialog, and the CLI `--set` / `--with` paths all enforce so
    /// an out-of-schema value is rejected at the edge rather than stored.
    pub fn validate_option_value(&self, key: &str, value: &str) -> Result<(), ExtraError> {
        let opt = self.option(key).ok_or_else(|| {
            ExtraError::Validation(format!(
                "extra '{}': unknown option key '{}'",
                self.name, key
            ))
        })?;
        match opt.option_type {
            OptionType::Bool => {
                if value != "true" && value != "false" {
                    return Err(ExtraError::Validation(format!(
                        "extra '{}': option '{}' is a bool but value '{}' is not 'true'/'false'",
                        self.name, key, value
                    )));
                }
            }
            OptionType::Int => {
                if value.parse::<i64>().is_err() {
                    return Err(ExtraError::Validation(format!(
                        "extra '{}': option '{}' is an int but value '{}' is not an integer",
                        self.name, key, value
                    )));
                }
            }
            OptionType::Enum => {
                if !opt.enum_values.iter().any(|v| v == value) {
                    return Err(ExtraError::Validation(format!(
                        "extra '{}': option '{}' value '{}' is not one of its enum values [{}]",
                        self.name,
                        key,
                        value,
                        opt.enum_values.join(", ")
                    )));
                }
            }
            OptionType::String | OptionType::SecretRef => {
                if value.is_empty() {
                    return Err(ExtraError::Validation(format!(
                        "extra '{}': option '{}' must not be empty",
                        self.name, key
                    )));
                }
            }
            OptionType::Duration => {
                if let Err(error) = ah_config_types::duration::parse_config_duration(value) {
                    return Err(ExtraError::Validation(format!(
                        "extra '{}': option '{}' is a duration but value '{}' is not one: \
                         {error}",
                        self.name, key, value
                    )));
                }
            }
        }
        Ok(())
    }

    /// Whether this manifest declares the `practice` category (or any other
    /// `category`).
    pub fn has_category(&self, category: &str) -> bool {
        self.categories.iter().any(|c| c == category)
    }

    /// The default enablement this manifest declares: `default_enabled`, or
    /// `false` when absent. Meaningful only for a built-in Extension.
    pub fn declared_default_enabled(&self) -> bool {
        self.default_enabled.unwrap_or(false)
    }

    /// Whether the declared option `key` is a [`OptionType::SecretRef`] — the
    /// value names a vault credential rather than carrying a plaintext secret.
    pub fn option_is_secret_ref(&self, key: &str) -> bool {
        self.option(key)
            .map(|o| o.option_type == OptionType::SecretRef)
            .unwrap_or(false)
    }

    fn validate_inner(&self) -> Result<(), ExtraError> {
        if self.name.trim().is_empty() {
            return Err(ExtraError::Validation(
                "extra.name must not be empty".to_string(),
            ));
        }
        if self.version.trim().is_empty() {
            return Err(ExtraError::Validation(format!(
                "extra '{}': version must not be empty",
                self.name
            )));
        }
        if self.description.trim().is_empty() {
            return Err(ExtraError::Validation(format!(
                "extra '{}': description must not be empty",
                self.name
            )));
        }

        for value in [&self.name, &self.version] {
            crate::payload::validate_registry_component(value)
                .map_err(|error| ExtraError::Validation(error.to_string()))?;
        }
        // The `[extensions]` section's own keys share the table the
        // per-Extension keys live in (`extensions.<name>.enabled`), so an
        // Extension may not take one of their names (`specs/Extensions.md`
        // §"Reserved names").
        // Every Extension is addressed by one configuration key segment
        // (`extensions.<name>.enabled`), so a `.` would split it into two.
        if self.name.contains('.') {
            return Err(ExtraError::Validation(format!(
                "extension name '{}' contains '.', so `extensions.{}.enabled` would name a \
                 different key; use letters, digits, '-' or '_'",
                self.name, self.name
            )));
        }
        if ah_config_types::extensions::is_reserved_extension_name(&self.name) {
            return Err(ExtraError::Validation(format!(
                "extension name '{}' is reserved: [extensions] uses `{}` for its own key, so \
                 `extensions.{}.*` cannot name an Extension's keys (reserved names: {})",
                self.name,
                self.name,
                self.name,
                ah_config_types::extensions::RESERVED_EXTENSION_NAMES.join(", ")
            )));
        }
        self.validate_practice_fields()?;
        self.validate_workspace_template()?;
        if let Some(readme) = &self.readme {
            validate_relative_payload_path("readme", readme)?;
        }

        for skill in &self.skills {
            validate_relative_payload_path(
                &format!("extra '{}': skill path", self.name),
                &skill.path,
            )?;
        }

        let mut mcp_names = HashSet::new();
        for server in &self.mcp_servers {
            if server.name.trim().is_empty() {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': an mcp server has an empty name",
                    self.name
                )));
            }
            if !mcp_names.insert(server.name.as_str()) {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': mcp server name '{}' is not unique within the extra",
                    self.name, server.name
                )));
            }
            server.validate()?;
        }

        let mut cred_names = HashSet::new();
        let mut inject_targets = HashSet::new();
        for credential in &self.credentials {
            if credential.name.trim().is_empty() {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': a credential has an empty name",
                    self.name
                )));
            }
            if !cred_names.insert(credential.name.as_str()) {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': credential name '{}' is not unique within the extra",
                    self.name, credential.name
                )));
            }
            let target = credential.inject_as.target_key();
            if !inject_targets.insert(target.clone()) {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': two credentials inject into the same target '{}'",
                    self.name, target
                )));
            }
            // A `file` inject target names a sandbox-relative path the launch-time
            // injector writes the decrypted secret to (under the isolated home).
            // Enforce the same path-traversal discipline as skill payloads so a
            // manifest cannot declare a target that would escape the sandbox into
            // the repo tree or an absolute location — rejected at parse time
            // (fail-closed at the earliest point), not only at injection.
            if let InjectTarget::File(path) = &credential.inject_as {
                validate_relative_payload_path(
                    &format!(
                        "extra '{}': credential '{}' file inject_as path",
                        self.name, credential.name
                    ),
                    path,
                )?;
            }
        }

        // A `[pricing]` declaration (a paid Extra) must carry a non-empty `sku`
        // so the launch-time entitlement gate has a catalog key to check.
        if let Some(pricing) = &self.pricing {
            if pricing.sku.trim().is_empty() {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': [pricing] sku must not be empty",
                    self.name
                )));
            }
        }

        let mut plugin_names = HashSet::new();
        for plugin in &self.plugins {
            if plugin.name.trim().is_empty() {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': a plugin has an empty name",
                    self.name
                )));
            }
            if !plugin_names.insert(plugin.name.as_str()) {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': plugin name '{}' is not unique within the extra",
                    self.name, plugin.name
                )));
            }
        }

        // `[[ui_plugins]]` — each `path` is an extra-relative directory that
        // must stay under the Extra root; duplicate references are rejected.
        let mut ui_plugin_paths = HashSet::new();
        for ui_plugin in &self.ui_plugins {
            validate_relative_payload_path(
                &format!("extra '{}': ui_plugin path", self.name),
                &ui_plugin.path,
            )?;
            if !ui_plugin_paths.insert(ui_plugin.path.as_str()) {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': ui_plugin path '{}' is referenced more than once",
                    self.name, ui_plugin.path
                )));
            }
        }

        self.validate_prompt_fragments()?;

        if !self.active_proxy_plugins.is_empty() && self.affects_sessions == Some(false) {
            return Err(ExtraError::Validation(
                "Active Proxy parts require affects_sessions = true".into(),
            ));
        }
        let mut active_ids = HashSet::new();
        let mut active_paths = HashSet::new();
        for part in &self.active_proxy_plugins {
            crate::capability::validate_identifier(&part.id)
                .map_err(|e| ExtraError::Validation(e.to_string()))?;
            validate_relative_payload_path("active_proxy_plugins manifest", &part.manifest)?;
            if !active_ids.insert(&part.id)
                || !active_paths.insert(part.manifest.to_ascii_lowercase())
            {
                return Err(ExtraError::Validation(
                    "duplicate Active Proxy ID or manifest path".into(),
                ));
            }
        }

        // `[[project_materializers]]` — IDs are registry keys (lowercase, no
        // dots, unique here) and each executable stays under the Extra root.
        let mut materializer_ids = HashSet::new();
        for part in &self.project_materializers {
            let valid_id =
                part.id
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                    && part.id.len() <= 64
                    && part.id.chars().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'
                    });
            if !valid_id {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': project materializer id '{}' must be lowercase letters, digits, '-' or '_'",
                    self.name, part.id
                )));
            }
            if !materializer_ids.insert(part.id.as_str()) {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': project materializer id '{}' is not unique within the extra",
                    self.name, part.id
                )));
            }
            validate_relative_payload_path(
                &format!("extra '{}': project materializer executable", self.name),
                &part.executable,
            )?;
            if part.protocol_version == 0 {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': project materializer '{}' needs a protocol_version",
                    self.name, part.id
                )));
            }
        }

        // `[[options]]` — keys are unique and non-empty; an `enum` option must
        // enumerate its allowed values, and any default must be one of them.
        let mut option_keys = HashSet::new();
        for option in &self.options {
            if option.key.trim().is_empty() {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': an option has an empty key",
                    self.name
                )));
            }
            if !option_keys.insert(option.key.as_str()) {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': option key '{}' is not unique within the extra",
                    self.name, option.key
                )));
            }
            if option.option_type == OptionType::Enum {
                if option.enum_values.is_empty() {
                    return Err(ExtraError::Validation(format!(
                        "extra '{}': option '{}' has type = enum but declares no 'enum' values",
                        self.name, option.key
                    )));
                }
                if let Some(OptionValue::Str(default)) = &option.default {
                    if !option.enum_values.contains(default) {
                        return Err(ExtraError::Validation(format!(
                            "extra '{}': option '{}' default '{}' is not one of its enum values",
                            self.name, option.key, default
                        )));
                    }
                }
            } else if !option.enum_values.is_empty() {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': option '{}' declares 'enum' values but its type is not enum",
                    self.name, option.key
                )));
            }
            // A `duration` default is a string in the configuration duration
            // syntax, so a malformed one fails here, at install-time
            // validation, rather than at the first interpolation
            // (`specs/Extensions.md` §"Options & Schema-Driven Dialogs").
            if option.option_type == OptionType::Duration {
                match &option.default {
                    None => {}
                    Some(OptionValue::Str(raw)) => {
                        if let Err(error) = ah_config_types::duration::parse_config_duration(raw) {
                            return Err(ExtraError::Validation(format!(
                                "extra '{}': option '{}' default '{raw}' is not a duration: \
                                 {error}",
                                self.name, option.key
                            )));
                        }
                    }
                    Some(other) => {
                        return Err(ExtraError::Validation(format!(
                            "extra '{}': option '{}' default '{}' is not a duration string \
                             (write it quoted, e.g. \"30m\")",
                            self.name,
                            option.key,
                            other.as_interpolation_string()
                        )));
                    }
                }
            }
        }

        Ok(())
    }

    /// Validate the `[[prompt_fragments]]` parts (`specs/Extensions.md`
    /// § "`[[prompt_fragments]]`"): unique IDs; exactly one of `path` and
    /// `program`; a `program` and a plain `path` stay inside the Extension; a
    /// `path` URI is `ah-lib://` or `ah-db://`; `tiers` name real tiers; no role
    /// or tier is listed twice; and an explicit `affects_sessions = false` is
    /// refused, because a fragment only takes effect in a session.
    ///
    /// The fragment file's *content* (an `ah-lib:include` marker is refused) is
    /// checked where the payload is captured, `crate::payload`.
    fn validate_prompt_fragments(&self) -> Result<(), ExtraError> {
        if self.prompt_fragments.is_empty() {
            return Ok(());
        }
        let fail = |message: String| {
            Err(ExtraError::Validation(format!(
                "extra '{}': {message}",
                self.name
            )))
        };
        if self.affects_sessions == Some(false) {
            return fail(
                "[[prompt_fragments]] require affects_sessions = true (a fragment only takes \
                 effect in a session); remove `affects_sessions = false`"
                    .to_string(),
            );
        }
        let mut ids = HashSet::new();
        for fragment in &self.prompt_fragments {
            if crate::capability::validate_identifier(&fragment.id).is_err() {
                return fail(format!(
                    "prompt fragment id '{}' must start with a letter or digit and use only \
                     letters, digits, '.', '_' or '-'",
                    fragment.id
                ));
            }
            if !ids.insert(fragment.id.as_str()) {
                return fail(format!(
                    "prompt fragment id '{}' is not unique within the extension",
                    fragment.id
                ));
            }
            match (fragment.path.as_deref(), fragment.program.as_deref()) {
                (Some(_), Some(_)) | (None, None) => {
                    return fail(format!(
                        "prompt fragment '{}' must declare exactly one of `path` and `program`",
                        fragment.id
                    ));
                }
                (Some(path), None) => validate_fragment_reference(&self.name, &fragment.id, path)?,
                (None, Some(program)) => validate_relative_payload_path(
                    &format!(
                        "extra '{}': prompt fragment '{}' program",
                        self.name, fragment.id
                    ),
                    program,
                )?,
            }
            let mut tiers = HashSet::new();
            for tier in &fragment.tiers {
                if !PROMPT_TIERS.contains(&tier.as_str()) {
                    return fail(format!(
                        "prompt fragment '{}' names unknown tier '{tier}' (tiers: {})",
                        fragment.id,
                        PROMPT_TIERS.join(", ")
                    ));
                }
                if !tiers.insert(tier.as_str()) {
                    return fail(format!(
                        "prompt fragment '{}' lists tier '{tier}' more than once",
                        fragment.id
                    ));
                }
            }
            let mut roles = HashSet::new();
            for role in &fragment.roles {
                if role.trim().is_empty() || role.trim() != role {
                    return fail(format!(
                        "prompt fragment '{}' names an empty or padded role '{role}'",
                        fragment.id
                    ));
                }
                if !roles.insert(role.as_str()) {
                    return fail(format!(
                        "prompt fragment '{}' lists role '{role}' more than once",
                        fragment.id
                    ));
                }
            }
        }
        Ok(())
    }

    /// The category and the table travel together: a `workspace-template`
    /// Extension must declare `[workspace_template]` and nothing else may, and
    /// the table itself is validated against the declared `[[options]]`.
    fn validate_workspace_template(&self) -> Result<(), ExtraError> {
        match (
            self.has_category(WORKSPACE_TEMPLATE_CATEGORY),
            &self.workspace_template,
        ) {
            (true, None) => Err(ExtraError::Validation(format!(
                "extra '{}': category '{WORKSPACE_TEMPLATE_CATEGORY}' requires a \
                 [workspace_template] table",
                self.name
            ))),
            (false, Some(_)) => Err(ExtraError::Validation(format!(
                "extra '{}': [workspace_template] requires categories = \
                 [\"{WORKSPACE_TEMPLATE_CATEGORY}\"]",
                self.name
            ))),
            (false, None) => Ok(()),
            (true, Some(template)) => {
                let keys: HashSet<&str> = self.options.iter().map(|o| o.key.as_str()).collect();
                template.validate(&self.name, &keys)
            }
        }
    }

    /// The manifest data the Org-Chart projection needs and the workspace file
    /// does not carry: the template's title and each role's title and
    /// department tag (`[[org.roles]]` has no `department` field,
    /// `Workspace-Templates.md` "Materialization Details"). `None` when this
    /// Extension declares no `[workspace_template]`. Option interpolation is
    /// irrelevant to these fields, so no option values are resolved.
    pub fn org_chart_template_info(&self) -> Option<ah_org_context::org_chart::TemplateInfo> {
        let template = self.workspace_template.as_ref()?;
        Some(ah_org_context::org_chart::TemplateInfo {
            name: self.name.clone(),
            title: self.title.clone(),
            roles: template
                .roles
                .iter()
                .map(|role| ah_org_context::org_chart::TemplateRoleInfo {
                    id: role.id.clone(),
                    title: role.title.clone(),
                    department: role.department.clone(),
                })
                .collect(),
        })
    }

    /// The `[workspace_template]` with every `${options.<key>}` resolved
    /// against `overrides` (validated against the option schema) and the
    /// declared defaults. Interpolates practice option values, role spend caps
    /// (which must resolve to a non-negative integer or `unlimited`) and
    /// schedule cron expressions (which must then be cron-shaped).
    pub fn resolve_workspace_template(
        &self,
        overrides: &BTreeMap<String, String>,
    ) -> Result<WorkspaceTemplateSpec, ExtraError> {
        let template = self.workspace_template.as_ref().ok_or_else(|| {
            ExtraError::Validation(format!(
                "extra '{}' declares no [workspace_template]",
                self.name
            ))
        })?;
        for (key, value) in overrides {
            self.validate_option_value(key, value)?;
        }
        let values = self.resolve_options(overrides)?;
        let fail = |message: String| {
            Err(ExtraError::Validation(format!(
                "extra '{}': workspace_template: {message}",
                self.name
            )))
        };
        let mut resolved = template.clone();
        for value in resolved.practice_options.values_mut() {
            if let OptionValue::Str(text) = value {
                *text = interpolate_options(text, &values)?;
            }
        }
        for role in &mut resolved.roles {
            if let Some(OptionValue::Str(text)) = &role.monthly_spend_usd {
                let text = interpolate_options(text, &values)?;
                role.monthly_spend_usd = Some(if text == "unlimited" {
                    OptionValue::Str(text)
                } else {
                    match text.trim().parse::<i64>() {
                        Ok(n) if n >= 0 => OptionValue::Int(n),
                        _ => {
                            return fail(format!(
                                "role '{}' monthly_spend_usd resolved to '{text}', not a \
                                 non-negative integer or \"unlimited\"",
                                role.id
                            ));
                        }
                    }
                });
            }
        }
        for schedule in &mut resolved.schedules {
            schedule.cron = interpolate_options(&schedule.cron, &values)?;
            if !is_cron_shaped(&schedule.cron) {
                return fail(format!(
                    "schedule '{}' cron resolved to '{}', not a five-field cron expression \
                     or @alias",
                    schedule.id, schedule.cron
                ));
            }
        }
        Ok(resolved)
    }

    /// Validate the practice extension-point fields (`categories`, `provides`,
    /// `depends_on`, `conflicts`): every category is registered, every slot is
    /// registered, each list names no duplicate, an Extension neither depends
    /// on nor conflicts with itself, and no name is in both `depends_on` and
    /// `conflicts`.
    fn validate_practice_fields(&self) -> Result<(), ExtraError> {
        let unique = |field: &str, values: &[String]| -> Result<(), ExtraError> {
            let mut seen = HashSet::new();
            for value in values {
                if !seen.insert(value.as_str()) {
                    return Err(ExtraError::Validation(format!(
                        "extra '{}': {field} lists '{value}' more than once",
                        self.name
                    )));
                }
            }
            Ok(())
        };
        unique("categories", &self.categories)?;
        unique("provides", &self.provides)?;
        unique("depends_on", &self.depends_on)?;
        unique("conflicts", &self.conflicts)?;

        for category in &self.categories {
            if !REGISTERED_CATEGORIES.contains(&category.as_str()) {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': unknown category '{category}' (registered categories: {})",
                    self.name,
                    REGISTERED_CATEGORIES.join(", ")
                )));
            }
        }
        for slot in &self.provides {
            if crate::slots::slot(slot).is_none() {
                return Err(ExtraError::Validation(format!(
                    "extra '{}': provides unknown slot '{slot}' (registered slots: {})",
                    self.name,
                    crate::slots::REGISTERED_SLOTS
                        .iter()
                        .map(|s| s.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
        for (field, names) in [
            ("depends_on", &self.depends_on),
            ("conflicts", &self.conflicts),
        ] {
            for name in names {
                crate::payload::validate_registry_component(name).map_err(|error| {
                    ExtraError::Validation(format!(
                        "extra '{}': {field} entry '{name}' is not an Extension name: {error}",
                        self.name
                    ))
                })?;
                if name == &self.name {
                    return Err(ExtraError::Validation(format!(
                        "extra '{}': {field} names the Extension itself",
                        self.name
                    )));
                }
            }
        }
        if let Some(both) = self.depends_on.iter().find(|name| self.conflicts.contains(name)) {
            return Err(ExtraError::Validation(format!(
                "extra '{}': '{both}' is in both depends_on and conflicts",
                self.name
            )));
        }
        Ok(())
    }
}

/// Interpolate `${options.<key>}` references in `template` against a resolved
/// option-value map (see [`ExtraManifest::resolve_options`]).
///
/// A reference to a key absent from `values` (undeclared, or a declared but
/// unset non-required option with no default) is a reported error rather than a
/// silent empty substitution. Used by the EX2 translator seam so an option
/// value reaches the materialized skill / MCP-server artifact.
pub fn interpolate_options(
    template: &str,
    values: &BTreeMap<String, String>,
) -> Result<String, ExtraError> {
    const MARKER: &str = "${options.";
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(pos) = rest.find(MARKER) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + MARKER.len()..];
        let end = after.find('}').ok_or_else(|| {
            ExtraError::Validation(format!(
                "unterminated '${{options.…}}' reference in '{template}'"
            ))
        })?;
        let key = &after[..end];
        let value = values.get(key).ok_or_else(|| {
            ExtraError::Validation(format!(
                "reference to unknown or unset option '{key}' in '{template}'"
            ))
        })?;
        out.push_str(value);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// A blake3-derived version identity for provenance, combining an Extra's
/// `name`, `version`, and content hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionIdentity {
    /// Extra name.
    pub name: String,
    /// Declared version string.
    pub version: String,
    /// blake3 hex digest over the manifest (and payload, when loaded from a
    /// directory).
    pub content_hash: String,
}

impl std::fmt::Display for VersionIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}@{}+blake3:{}",
            self.name, self.version, self.content_hash
        )
    }
}

/// A parsed, validated Extra: the typed [`ExtraManifest`] plus a content
/// address and version identity for provenance.
#[derive(Clone, Debug)]
pub struct Extra {
    /// The parsed manifest (the typed model).
    pub manifest: ExtraManifest,
    content_address: String,
    raw_manifest: String,
    active_proxy_inspection: Vec<ah_domain_types::active_proxy::ActiveProxyInspection>,
}

impl Extra {
    pub(crate) fn from_captured(
        manifest: ExtraManifest,
        raw_manifest: String,
        content_address: String,
        active_proxy_inspection: Vec<ah_domain_types::active_proxy::ActiveProxyInspection>,
    ) -> Self {
        Self {
            manifest,
            raw_manifest,
            content_address,
            active_proxy_inspection,
        }
    }

    /// Parse an Extra from a manifest TOML string (no payload). The content
    /// address is computed over the manifest bytes only; use [`load_extra`]
    /// when payload files should be folded into the address.
    ///
    /// Follows the parse-then-`validate()` two-step of the recipe schema.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(toml_str: &str) -> Result<Self, ExtraError> {
        let manifest: ExtraManifest = toml::from_str(toml_str)?;
        manifest.validate()?;
        let content_address = compute_content_address(toml_str, []);
        Ok(Extra {
            manifest,
            content_address,
            raw_manifest: toml_str.to_string(),
            active_proxy_inspection: Vec::new(),
        })
    }

    /// The Extra's name.
    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    /// The Extra's declared version.
    pub fn version(&self) -> &str {
        &self.manifest.version
    }

    /// The blake3 hex content address over the manifest (and payload, when the
    /// Extra was produced by [`load_extra`]).
    pub fn content_address(&self) -> &str {
        &self.content_address
    }

    /// The raw manifest text this Extra was parsed from.
    pub fn raw_manifest(&self) -> &str {
        &self.raw_manifest
    }

    /// Audit-only metadata parsed from captured nested bytes, never reopened
    /// from disk. A manifest-only parse has no nested inspection evidence.
    /// Mutating the public outer manifest does not change this captured view.
    pub fn active_proxy_inspection(
        &self,
    ) -> &[ah_domain_types::active_proxy::ActiveProxyInspection] {
        &self.active_proxy_inspection
    }

    /// Whether this Extra is security-critical / privileged for the monotonic
    /// policy floor — see [`ExtraManifest::is_privileged`].
    pub fn is_privileged(&self) -> bool {
        self.manifest.is_privileged()
    }

    /// The paid-Extra entitlement SKU, if any — see [`ExtraManifest::paid_sku`].
    /// `None` for a free / skills-only Extra.
    pub fn paid_sku(&self) -> Option<&str> {
        self.manifest.paid_sku()
    }

    /// The version identity combining `name`, `version`, and content hash.
    pub fn version_identity(&self) -> VersionIdentity {
        VersionIdentity {
            name: self.manifest.name.clone(),
            version: self.manifest.version.clone(),
            content_hash: self.content_address.clone(),
        }
    }
}

/// The add-from-file primitive: read an `extension.toml` (or the legacy
/// `extra.toml`) **plus its payload** from
/// a local directory into the typed [`Extra`] model.
///
/// This is the first-class primitive EX5 `--from` and the EX6 Marketplace
/// download reduce to (fetch to a dir, then add from it). It:
///
/// 1. reads and parses `<dir>/extension.toml`, or `<dir>/extra.toml` when that
///    is the only manifest, refusing a directory with both (parse-then-validate);
/// 2. captures declared skills, readme and complete UI trees through bounded,
///    no-follow handle-relative reads (never executing a plugin);
/// 3. folds the captured bytes and portable executable intent into the address.
pub fn load_extra<P: AsRef<Path>>(dir: P) -> Result<Extra, ExtraError> {
    crate::payload::PayloadSnapshot::capture(dir.as_ref())
        .map(|snapshot| snapshot.extra().clone())
        .map_err(|error| match error.downcast::<ExtraError>() {
            Ok(typed) => typed,
            Err(error) => ExtraError::Validation(format!("invalid Extra payload: {error:#}")),
        })
}

/// [`load_extra`], also answering the payload bytes it captured, keyed by
/// Extension-relative path.
///
/// Prompt assembly reads a fragment file's text from these bytes rather than
/// reopening the file, so the text it assembles is exactly the text the
/// Extension's content address covers (`specs/Enabled-Practices.md`: the system
/// text is a function of the configuration, the Extension set and the asset
/// versions).
pub fn load_extension_payload<P: AsRef<Path>>(
    dir: P,
) -> Result<(Extra, std::collections::BTreeMap<String, Vec<u8>>), ExtraError> {
    crate::payload::PayloadSnapshot::capture(dir.as_ref())
        .map(|snapshot| (snapshot.extra().clone(), snapshot.files().clone()))
        .map_err(|error| match error.downcast::<ExtraError>() {
            Ok(typed) => typed,
            Err(error) => ExtraError::Validation(format!("invalid Extra payload: {error:#}")),
        })
}

/// Compute a blake3 content address over the manifest and (optionally) its
/// payload. Uses tagged, length-prefixed framing (the agentharborfs-cas idiom) so
/// the digest is unambiguous and stable.
pub(crate) fn compute_content_address<'a>(
    manifest: &str,
    payload: impl IntoIterator<Item = (&'a str, &'a [u8])>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ah.extra.manifest.v1");
    hasher.update(&(manifest.len() as u64).to_le_bytes());
    hasher.update(manifest.as_bytes());
    for (name, bytes) in payload {
        hasher.update(b"ah.extra.payload.v1");
        hasher.update(&(name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    hasher.finalize().to_hex().to_string()
}

/// Validate a `[[prompt_fragments]]` `path`: a plain path inside the Extension,
/// an `ah-lib://` asset path (relative, no `..`), or an `ah-db://` virtual file.
fn validate_fragment_reference(extension: &str, id: &str, path: &str) -> Result<(), ExtraError> {
    let field = format!("extra '{extension}': prompt fragment '{id}' path");
    if let Some(asset) = path.strip_prefix("ah-lib://") {
        let traverses = asset.split('/').any(|segment| segment == ".." || segment == ".");
        if asset.is_empty() || asset.starts_with('/') || asset.contains('\\') || traverses {
            return Err(ExtraError::Validation(format!(
                "{field} = '{path}' must name an ah-lib asset by a relative path without '..'"
            )));
        }
        return Ok(());
    }
    if let Some(virtual_file) = path.strip_prefix("ah-db://") {
        if virtual_file.trim().is_empty() {
            return Err(ExtraError::Validation(format!(
                "{field} = '{path}' names no virtual file"
            )));
        }
        return Ok(());
    }
    if path.contains("://") {
        return Err(ExtraError::Validation(format!(
            "{field} = '{path}' uses an unsupported scheme; use a path inside the extension, \
             ah-lib:// or ah-db://"
        )));
    }
    validate_relative_payload_path(&field, path)
}

/// Validate a payload path is a non-empty, recipe-relative path that stays
/// under the Extra root (no absolute paths or `..` traversal, POSIX
/// separators).
fn validate_relative_payload_path(field: &str, value: &str) -> Result<(), ExtraError> {
    crate::payload::validate_path(value).map_err(|error| ExtraError::Validation(format!(
        "{field} = '{value}' must stay under the extra root with unambiguous POSIX '/' separators: {error}"
    )))
}

/// Extension model type alias for `Extra`.
pub type Extension = Extra;
/// Extension manifest type alias for `ExtraManifest`.
pub type ExtensionManifest = ExtraManifest;
/// Extension option type alias for `ExtraOption`.
pub type ExtensionOption = ExtraOption;
/// Extension error type alias for `ExtraError`.
pub type ExtensionError = ExtraError;
/// Load extension primitive alias for `load_extra`.
pub use load_extra as load_extension;

#[cfg(test)]
mod workspace_template_tests {
    //! Workspace Template manifest tests (`specs/Workspace-Templates.md`
    //! §"Extension Manifest"). Pure parse/validate: no mocks, no I/O.
    use super::*;

    /// The spec's own example manifest (trimmed to what the test asserts on),
    /// so the tests track the documented shape.
    const FULL: &str = r#"
name = "solo-full-company"
version = "1.0.0"
title = "Solo Full-Company Operating System"
description = "One human owning every department."
categories = ["workspace-template"]

[[options]]
key = "promote_target"
type = "string"
default = "dev"

[[options]]
key = "min_review_vendors"
type = "int"
default = 2

[[options]]
key = "daily_briefing_cron"
type = "string"
default = "0 8 * * *"

[[options]]
key = "monthly_spend_cap_usd"
type = "int"
default = 2500

[workspace_template]
autonomy_mode = "department-owner"
enabled_practices = ["spec-driven-development", "agents-branch-workflow", "cross-vendor-review"]
recommended_connectors = ["stripe-finance"]

[workspace_template.practice_options]
"agents-branch-workflow.promote_target" = "${options.promote_target}"
"cross-vendor-review.min_vendors" = "${options.min_review_vendors}"

[[workspace_template.directories]]
path = "specs"
readme = "Canonical specifications."

[[workspace_template.directories]]
path = "departments/marketing"

[[workspace_template.roles]]
id = "founder_owner"
title = "Founder"
department = "executive"
grants = ["*"]
monthly_spend_usd = "${options.monthly_spend_cap_usd}"

[[workspace_template.roles]]
id = "marketing_owner"
grants = ["publication.approve", "task.create"]
monthly_spend_usd = 500

[workspace_template.escalation]
default = ["founder_owner"]
"publication.approve" = ["marketing_owner", "founder_owner"]

[[workspace_template.schedules]]
id = "daily-briefing"
cron = "${options.daily_briefing_cron}"
target = "@coordinator"
owner_role = "founder_owner"
prompt = "Summarize the last 24 hours."

[[workspace_template.triggers]]
id = "issue-webhook"
source = "http-webhook"
mode = "per-event"
target = "@coordinator"
owner_role = "marketing_owner"
"#;

    fn parse(text: &str) -> Result<ExtraManifest, ExtraError> {
        let manifest: ExtraManifest = toml::from_str(text)?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// `FULL` with `from` replaced by `to` (and the replacement asserted to
    /// have matched, so a stale edit cannot make a negative test vacuous).
    fn mutated(from: &str, to: &str) -> String {
        assert!(FULL.contains(from), "fixture lost {from:?}");
        FULL.replacen(from, to, 1)
    }

    fn error_of(text: &str) -> String {
        match parse(text) {
            Ok(_) => panic!("expected a rejection for:\n{text}"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn test_workspace_template_manifest_parses_and_validates_all_sections() {
        let manifest = parse(FULL).expect("the full manifest validates");
        assert!(manifest.has_category(WORKSPACE_TEMPLATE_CATEGORY));
        let spec = manifest.workspace_template.as_ref().expect("table parsed");
        assert_eq!(spec.autonomy_mode, AutonomyMode::DepartmentOwner);
        assert_eq!(spec.autonomy_mode.token(), "department-owner");
        assert_eq!(spec.enabled_practices.len(), 3);
        assert_eq!(spec.recommended_connectors, ["stripe-finance"]);
        assert_eq!(spec.directories.len(), 2);
        assert_eq!(spec.directories[1].readme, None);
        assert_eq!(spec.roles.len(), 2);
        assert_eq!(spec.escalation["publication.approve"].len(), 2);
        assert_eq!(
            spec.schedules[0].owner_role.as_deref(),
            Some("founder_owner")
        );
        assert_eq!(spec.triggers[0].source, "http-webhook");

        // Declared defaults interpolate into practice options, spend caps and cron.
        let resolved = manifest.resolve_workspace_template(&BTreeMap::new()).unwrap();
        assert_eq!(
            resolved.practice_options["agents-branch-workflow.promote_target"],
            OptionValue::Str("dev".into())
        );
        assert_eq!(
            resolved.practice_options["cross-vendor-review.min_vendors"],
            OptionValue::Str("2".into())
        );
        assert_eq!(
            resolved.roles[0].monthly_spend_usd,
            Some(OptionValue::Int(2500))
        );
        assert_eq!(
            resolved.roles[1].monthly_spend_usd,
            Some(OptionValue::Int(500))
        );
        assert_eq!(resolved.schedules[0].cron, "0 8 * * *");

        // An override replaces the default; the manifest itself is untouched.
        let overrides = BTreeMap::from([
            (
                "daily_briefing_cron".to_string(),
                "30 7 * * 1-5".to_string(),
            ),
            ("monthly_spend_cap_usd".to_string(), "100".to_string()),
        ]);
        let resolved = manifest.resolve_workspace_template(&overrides).unwrap();
        assert_eq!(resolved.schedules[0].cron, "30 7 * * 1-5");
        assert_eq!(
            resolved.roles[0].monthly_spend_usd,
            Some(OptionValue::Int(100))
        );
        assert_eq!(
            manifest.workspace_template.as_ref().unwrap().schedules[0].cron,
            "${options.daily_briefing_cron}"
        );

        // Overrides are checked against the option schema, and a resolved value
        // that is not a cron expression or spend cap is refused.
        let bad_type = BTreeMap::from([("monthly_spend_cap_usd".into(), "lots".into())]);
        assert!(manifest.resolve_workspace_template(&bad_type).is_err());
        let unknown = BTreeMap::from([("nope".into(), "x".into())]);
        assert!(manifest.resolve_workspace_template(&unknown).is_err());
        let bad_cron = BTreeMap::from([("daily_briefing_cron".into(), "whenever".into())]);
        assert!(
            manifest
                .resolve_workspace_template(&bad_cron)
                .unwrap_err()
                .to_string()
                .contains("cron")
        );

        // The other autonomy mode parses too.
        let zero = parse(&mutated("\"department-owner\"", "\"zero-human\"")).unwrap();
        assert_eq!(
            zero.workspace_template.unwrap().autonomy_mode,
            AutonomyMode::ZeroHuman
        );
    }

    #[test]
    fn test_workspace_template_rejects_traversal_and_unknown_fields() {
        // Directory paths: traversal, absolute roots, backslashes, `.git`, repeats.
        for bad in [
            "../outside",
            "a/../../outside",
            "/etc",
            "C:/x",
            "a\\\\b",
            "specs/",
            ".git/hooks",
            "./specs",
        ] {
            let text = mutated("path = \"specs\"", &format!("path = \"{bad}\""));
            let message = error_of(&text);
            assert!(
                message.contains("directory path") || message.contains("workspace_template"),
                "'{bad}' should be rejected with a path diagnostic, got: {message}"
            );
        }
        let message = error_of(&mutated(
            "path = \"departments/marketing\"",
            "path = \"specs\"",
        ));
        assert!(message.contains("more than once"), "{message}");

        // Unknown keys at every level of [workspace_template] (deny_unknown_fields).
        for (from, to, name) in [
            (
                "autonomy_mode = \"department-owner\"",
                "autonomy_mode = \"department-owner\"\nbogus = 1",
                "bogus",
            ),
            (
                "title = \"Founder\"",
                "title = \"Founder\"\nlevel = 9",
                "level",
            ),
            (
                "path = \"specs\"",
                "path = \"specs\"\nmode = \"0777\"",
                "mode",
            ),
            (
                "source = \"http-webhook\"",
                "source = \"http-webhook\"\nurl = \"x\"",
                "url",
            ),
            (
                "target = \"@coordinator\"\nowner_role = \"founder_owner\"",
                "target = \"@coordinator\"\nowner_role = \"founder_owner\"\nretries = 3",
                "retries",
            ),
        ] {
            let message = error_of(&mutated(from, to));
            assert!(
                message.contains("unknown field") && message.contains(name),
                "unknown key '{name}' should be named, got: {message}"
            );
        }
        // An unknown autonomy mode is an unknown variant, not a silent default.
        assert!(error_of(&mutated("\"department-owner\"", "\"hybrid\"")).contains("hybrid"));
    }

    #[test]
    fn test_workspace_template_categories_are_checked_against_the_closed_vocabulary() {
        // `legal.approve` is a member of the closed vocabulary: accepted as a
        // grant and as an escalation key.
        let legal = mutated(
            "grants = [\"publication.approve\", \"task.create\"]",
            "grants = [\"legal.approve\", \"requirements.change\", \"task.create\"]",
        )
        .replace(
            "[workspace_template.escalation]\n",
            "[workspace_template.escalation]\n\"legal.approve\" = [\"founder_owner\"]\n",
        );
        let spec = parse(&legal).expect("legal.approve is a known category").workspace_template;
        let spec = spec.expect("template table present");
        assert!(spec.escalation.contains_key("legal.approve"));

        // Well-shaped names that are not in the vocabulary are rejected as
        // grants and as escalation keys: the retired draft spellings, a typo,
        // and a plausible-but-unknown category.
        for unknown in [
            "requirements.approve",
            "release.approve",
            "legal.sign",
            "task.destroy",
        ] {
            let as_grant = error_of(&mutated(
                "grants = [\"publication.approve\", \"task.create\"]",
                &format!("grants = [\"{unknown}\"]"),
            ));
            assert!(
                as_grant.contains(unknown) && as_grant.contains("request category"),
                "grant '{unknown}' should be rejected by name, got: {as_grant}"
            );
            let as_key = error_of(&mutated(
                "\"publication.approve\" = [",
                &format!("\"{unknown}\" = ["),
            ));
            assert!(
                as_key.contains(unknown) && as_key.contains("request category"),
                "escalation key '{unknown}' should be rejected by name, got: {as_key}"
            );
        }
    }

    #[test]
    fn test_workspace_template_semantic_validation_is_fail_closed() {
        // Category and table travel together.
        let no_table = FULL.split("[workspace_template]").next().unwrap().to_string();
        assert!(error_of(&no_table).contains("requires a [workspace_template] table"));
        let no_category = mutated("categories = [\"workspace-template\"]\n", "");
        assert!(error_of(&no_category).contains("requires categories"));

        // Role id uniqueness and escalation references to undeclared roles.
        let dup = mutated("id = \"marketing_owner\"", "id = \"founder_owner\"");
        assert!(error_of(&dup).contains("not unique"));
        let dangling = mutated("default = [\"founder_owner\"]", "default = [\"ghost\"]");
        assert!(error_of(&dangling).contains("undeclared role 'ghost'"));
        let bad_owner = mutated("owner_role = \"founder_owner\"", "owner_role = \"ghost\"");
        assert!(error_of(&bad_owner).contains("undeclared role 'ghost'"));

        // Malformed category keys and grants.
        assert!(
            error_of(&mutated(
                "\"publication.approve\" = [",
                "\"Publication\" = ["
            ))
            .contains("request category")
        );
        assert!(
            error_of(&mutated("grants = [\"*\"]", "grants = [\"everything\"]")).contains("grant")
        );

        // ${options.<key>} must reference a declared option, anywhere it is used.
        assert!(
            error_of(&mutated("${options.promote_target}", "${options.typo}")).contains("typo")
        );
        assert!(
            error_of(&mutated(
                "${options.daily_briefing_cron}",
                "${options.typo}"
            ))
            .contains("typo")
        );
        assert!(
            error_of(&mutated(
                "${options.monthly_spend_cap_usd}",
                "${options.typo}"
            ))
            .contains("typo")
        );
        assert!(
            error_of(&mutated(
                "${options.promote_target}",
                "${options.promote_target"
            ))
            .contains("unterminated")
        );

        // Practice options must name an enabled practice; cron must be cron-shaped.
        assert!(
            error_of(&mutated(
                "\"cross-vendor-review.min_vendors\"",
                "\"unlisted.min_vendors\""
            ))
            .contains("practice_options")
        );
        let literal_bad_cron = mutated(
            "cron = \"${options.daily_briefing_cron}\"",
            "cron = \"every day\"",
        );
        assert!(error_of(&literal_bad_cron).contains("cron"));
        assert!(
            parse(&mutated(
                "cron = \"${options.daily_briefing_cron}\"",
                "cron = \"@daily\""
            ))
            .is_ok()
        );
    }

    #[test]
    fn test_workspace_template_category_is_registered() {
        assert!(REGISTERED_CATEGORIES.contains(&"workspace-template"));
        assert!(REGISTERED_CATEGORIES.contains(&"practice"));
    }
}
