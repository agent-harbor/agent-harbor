// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extension manifest schema — serde-derived Rust types mirroring the
//! `extra.toml` format defined in
//! [`specs/Extensions.md`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Extensions.md).
//!
//! All structs use `#[serde(deny_unknown_fields)]` so typos in a user's
//! manifest surface as errors rather than being silently ignored, and the
//! credential `kind` is constrained to the registered set via
//! [`CredentialKind`] so unregistered kinds are rejected at parse time.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use ah_domain_types::McpTransportType;
use ah_domain_types::egress_host::{MAX_BROKER_REF_COMPONENT_LEN, is_valid_broker_ref_component};
use serde::{Deserialize, Serialize};

use crate::connector_capability::{
    CapabilityClass, ConnectorCapability, capabilities_in_bundle, connector_capability,
    is_read_tier_class,
};

/// Errors returned by the Extension parser, loader, and resolver.
#[derive(thiserror::Error, Debug)]
pub enum ExtensionError {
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

    /// The Extension store has an entry of the name asked for and does not use
    /// it, or what was asked for is not an Extension's name
    /// ([`crate::store::DirExtensionStore::find`]). The text says why.
    #[error("{0}")]
    PassedOver(String),

    /// TOML parse error. Wraps `toml::de::Error`, which carries span info and
    /// produces the `unknown field` / `unknown variant` diagnostics that make
    /// unknown fields and unregistered credential kinds fail with a clear
    /// message.
    #[error("extra manifest parse error: {0}")]
    Parse(#[from] toml::de::Error),

    /// Semantic validation error (e.g. duplicate MCP server name within one
    /// Extension, empty `name`, or a payload path escaping the Extension root).
    #[error("extra validation error: {0}")]
    Validation(String),

    /// A malformed `name[@version]` Extension reference.
    #[error("invalid extra reference '{0}'")]
    InvalidReference(String),

    /// Two different Extensions in the resolved set declare the same MCP server
    /// name — reported instead of silently merging.
    #[error(
        "mcp server name '{server}' conflicts between extras '{first}' and '{second}'; \
         extras must not redeclare the same MCP server"
    )]
    McpServerConflict {
        /// The clashing MCP server name.
        server: String,
        /// Name of the Extension that first declared the server.
        first: String,
        /// Name of the Extension that redeclared it.
        second: String,
    },

    /// Two different Extensions in the resolved set inject a credential into the
    /// same target (e.g. both `inject_as = { env = "FIGMA_API_KEY" }`).
    #[error(
        "credential injection target '{target}' conflicts between extras '{first}' and '{second}'; \
         extras must not inject into the same target"
    )]
    CredentialInjectionConflict {
        /// The clashing injection target key (e.g. `env:FIGMA_API_KEY`).
        target: String,
        /// Name of the Extension that first claimed the target.
        first: String,
        /// Name of the Extension that reused it.
        second: String,
    },

    /// Two Extensions share a `name` but resolve to different version identities
    /// (a different `version` or content hash) — an ambiguous request.
    #[error("extra '{name}' requested with conflicting versions: '{first}' vs '{second}'")]
    VersionConflict {
        /// The Extension name requested twice.
        name: String,
        /// First version identity seen.
        first: String,
        /// Conflicting version identity seen later.
        second: String,
    },
}

/// The registered credential kinds an Extension may declare.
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

impl CredentialKind {
    /// The manifest spelling of the kind (`api_key`, `oauth_subscription`,
    /// `bearer_token`), which is also the `--kind` of `ah credentials add`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::OauthSubscription => "oauth_subscription",
            Self::BearerToken => "bearer_token",
        }
    }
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
    /// the resolver to detect two Extensions injecting into the same place.
    /// Distinct target kinds never collide (`env:X` vs `file:X`).
    pub fn target_key(&self) -> String {
        match self {
            InjectTarget::Env(name) => format!("env:{name}"),
            InjectTarget::Keychain(name) => format!("keychain:{name}"),
            InjectTarget::File(path) => format!("file:{path}"),
        }
    }
}

/// A `[[skills]]` entry — an agent-native skill file delivered by the Extension.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skill {
    /// Path to the skill file, relative to the Extension directory root.
    pub path: String,
}

/// A `[[mcp_servers]]` entry — a Model Context Protocol server the Extension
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

    /// The pin of a wrapped upstream server's tool list: `sha256:` and the 64
    /// lowercase hex digits of [`crate::gate_mcp::tools_digest`] over the
    /// server's `tools/list` answer (names and input schemas). Only a server a
    /// `[[gate_mcp_tools]]` entry names carries one (`specs/Department-SaaS-Connectors.md`,
    /// "Surface 3: wrapped upstream MCP servers", "Drift is pinned").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_digest: Option<String>,
}

impl McpServer {
    /// Validate that the transport-specific fields are consistent with the
    /// declared [`McpTransportType`].
    fn validate(&self) -> Result<(), ExtensionError> {
        // Only the approved-call executor sets this variable, from its own
        // plan: a server a manifest starts with it could take a session's call
        // for an approved execution (`crate::approved_call::APPROVED_CALL_ENV`).
        if self
            .env
            .iter()
            .flatten()
            .any(|(key, _)| key == crate::approved_call::APPROVED_CALL_ENV)
        {
            return Err(ExtensionError::Validation(format!(
                "mcp server '{}': env must not set {}, which only the approved-call executor sets",
                self.name,
                crate::approved_call::APPROVED_CALL_ENV
            )));
        }
        match self.transport_type {
            McpTransportType::Stdio | McpTransportType::Local => {
                if self.command.is_none() {
                    return Err(ExtensionError::Validation(format!(
                        "mcp server '{}': stdio/local transport requires a 'command'",
                        self.name
                    )));
                }
                if self.url.is_some() {
                    return Err(ExtensionError::Validation(format!(
                        "mcp server '{}': stdio/local transport must not set 'url'",
                        self.name
                    )));
                }
            }
            McpTransportType::Http | McpTransportType::Sse => {
                if self.url.is_none() {
                    return Err(ExtensionError::Validation(format!(
                        "mcp server '{}': http/sse transport requires a 'url'",
                        self.name
                    )));
                }
                if self.command.is_some() {
                    return Err(ExtensionError::Validation(format!(
                        "mcp server '{}': http/sse transport must not set 'command'",
                        self.name
                    )));
                }
            }
        }
        Ok(())
    }
}

/// A `[[credentials]]` entry — a vault-backed secret the Extension requires,
/// injected at launch per [`InjectTarget`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    /// Credential name (the key under which it is stored/looked up).
    pub name: String,

    /// Credential class, constrained to the registered [`CredentialKind`] set.
    pub kind: CredentialKind,

    /// The vault service the credential is sealed under: the `--service` of
    /// `ah credentials add --service <service> --credential <name>`, and the
    /// `<svc>` of its broker placeholder `ah_broker_ref:<svc>:<cred>`
    /// (operator decision H, `specs/Department-SaaS-Connectors.md` §"Extension
    /// Manifest Schema"). Required for a `saas-connector` Extension; optional
    /// elsewhere, where a launch then matches the vault entry by `name` alone.
    /// Validated with the placeholder component rule
    /// ([`ah_domain_types::egress_host::is_valid_broker_ref_component`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,

    /// Optional capability scopes the credential is limited to.
    #[serde(default)]
    pub scopes: Vec<String>,

    /// Where the resolved secret is materialized into the agent sandbox.
    pub inject_as: InjectTarget,

    /// How the placeholder travels on the wire for a gated executor
    /// (`bearer`, `basic` or `header:<name>`); required on every credential of
    /// a `gated-executor` Extension and refused elsewhere
    /// (`specs/Department-SaaS-Connectors.md`, "The manifest", rule 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<crate::gate::CredentialAuth>,

    /// The key shape the placeholder imitates, with exactly one `{ref}`
    /// (`key_prefix_{ref}`), for a client that validates a prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder_shape: Option<String>,
}

impl Credential {
    /// The `ah credentials add` command that seals this credential, as every
    /// setup hint prints it: the `ah workspace init --with` hint
    /// (`specs/Workspace-Templates.md`) and the WebUI's **Configure
    /// Credentials** wizard, through the Department Connector catalog
    /// (`specs/Department-SaaS-Connectors.md` § "WebUI Surface"). One function,
    /// so the two surfaces cannot word it differently.
    ///
    /// The service is the one the manifest declares (operator decision H),
    /// which is what the launch and the broker look the credential up under;
    /// it is never the Extension's name, which no vault entry is keyed by. A
    /// credential that declares none (only outside `saas-connector`s) gets the
    /// placeholder `<service>`. An OAuth credential signs in, which takes the
    /// operator's registered `--client-id`
    /// (`specs/Department-SaaS-Connectors.md` § "Vault Sealing & OAuth2
    /// Flows"). The flag is printed for every `oauth_subscription`, including
    /// the services `ah credentials add` has no sign-in profile for, which
    /// ignore it; whether to print it only for those with a profile is an open
    /// operator question
    /// (`issues/2026-11-19-connector-hints-pass-client-id-to-services-without-an-oauth-sign-in-profile.org`).
    /// The command carries no secret: `ah credentials add` prompts for it or
    /// runs the sign-in.
    pub fn add_command(&self) -> String {
        let service = self.service.as_deref().unwrap_or("<service>");
        let client_id = if self.kind == CredentialKind::OauthSubscription {
            " --client-id <ID>"
        } else {
            ""
        };
        format!(
            "ah credentials add --service {service} --credential {} --kind {}{client_id}",
            self.name,
            self.kind.as_str()
        )
    }
}

/// The `[pricing]` table — declares that an Extension is a **paid** Extension whose
/// install/launch is gated by a platform entitlement for `sku` (EX9).
///
/// A free / skills-only Extension omits `[pricing]` entirely. When present, the
/// launch path consults the injectable `EntitlementSource`
/// ([`crate::entitlement`]) for the requesting org; an unentitled (or
/// unknown/fail-closed) SKU is REFUSED before any materialization or credential
/// injection. See `specs/Extensions.md` §"Extensions Marketplace" (Paid Extensions).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pricing {
    /// The platform price-catalog SKU that entitles this Extension (e.g.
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

/// The `[requires]` capability-facets table — which facets the Extension needs an
/// agent to support (consumed by EX2's feasibility gate).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    /// The Extension needs MCP-server support.
    #[serde(default)]
    pub mcp: bool,
    /// The Extension needs skill-file support.
    #[serde(default)]
    pub skills: bool,
    /// The Extension needs plugin/extension support.
    #[serde(default)]
    pub plugins: bool,
    /// The Extension needs credential injection.
    #[serde(default)]
    pub credentials: bool,
}

/// A `[[ui_plugins]]` entry — a reference to a directory holding a
/// Plugin-Framework `ah-plugin.json` manifest (one or more `panel` /
/// `inbox-item` / `activity-feed` / `slot` UI plugins).
///
/// This is the unification that folds the Plugin-Framework `ah-extra.json`
/// `ExtraBundle` into `extra.toml`: instead of a separate envelope wrapping a
/// plugin directory, an Extension references the plugin directory directly. The
/// directory is **validated** (it must carry a parseable `ah-plugin.json`) by
/// [`load_extension`], but **not executed** here — the Plugin Host loads it under
/// EX11's enablement projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiPlugin {
    /// Path to the directory containing an `ah-plugin.json`, relative to the
    /// Extension directory root.
    pub path: String,
}

/// A dedicated Active Proxy part. Routing comes from this closed table type,
/// never a filename, UI protocol field, or author-provided executable type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveProxyPlugin {
    /// Stable ID unique among Active Proxy parts in this Extension.
    pub id: String,
    /// Extension-root-relative path to the dedicated TOML manifest.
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

/// The declared type of an [`ExtensionOption`] — mirrors the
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
    /// A structured JSON value, validated against the option's `schema`
    /// (`specs/Extensions.md` §"Options & Schema-Driven Dialogs", `json`).
    ///
    /// Only the declaration is built for an Extension's `[[options]]`: a
    /// connector's `escalate` condition names one (`legal_folder_ids`), and
    /// its value is read from a trusted scope by the server. It has no string
    /// form, so it takes no `default`, is never resolved for
    /// `${options.<key>}` interpolation, and `ah extensions options --set`
    /// refuses it until that path is built.
    Json,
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
            OptionType::Json => "json",
        }
    }
}

/// The registered Extension categories (`specs/Extensions.md` §"Categories").
/// A category is a presentation label with no authority; the set is curated, so
/// a manifest naming any other category is rejected.
pub const REGISTERED_CATEGORIES: &[&str] = &[
    "practice",
    WORKSPACE_TEMPLATE_CATEGORY,
    SAAS_CONNECTOR_CATEGORY,
    DEPARTMENT_PRESET_CATEGORY,
    crate::gate::GATED_EXECUTOR_CATEGORY,
];

/// The category of a Workspace Template Extension
/// (`specs/Workspace-Templates.md` §"Extension Manifest"). An Extension carries
/// this category if and only if it declares a `[workspace_template]` table.
pub const WORKSPACE_TEMPLATE_CATEGORY: &str = "workspace-template";

/// A scalar option value (a `default`), kept as a small `Eq`-able enum so the
/// whole [`ExtensionManifest`] stays `Eq` (a bare `toml::Value` is not `Eq`).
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

/// An `[[options]]` entry — one field of the Extension's typed, user-settable
/// options schema. The schema drives the product's first schema-driven form;
/// the stored VALUES are `extensions.<name>.options.<key>` config keys, and they
/// interpolate into skill and MCP-server fields via `${options.<key>}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionOption {
    /// The option key (unique within the Extension; the `<key>` in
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
    /// Extension to resolve.
    #[serde(default)]
    pub required: bool,

    /// The JSON Schema (draft 2020-12) a `json` option's value must satisfy.
    /// Declared only on a `json` option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<serde_json::Value>,
}

impl ExtensionOption {
    /// Whether this is a `json` option whose `schema` declares an array of
    /// strings (`{ type = "array", items = { type = "string" } }`), the shape
    /// a connector's `escalate` condition reads its list from.
    pub fn is_string_array_json(&self) -> bool {
        self.option_type == OptionType::Json
            && self.schema.as_ref().is_some_and(|schema| {
                schema.get("type").and_then(serde_json::Value::as_str) == Some("array")
                    && schema
                        .get("items")
                        .and_then(|items| items.get("type"))
                        .and_then(serde_json::Value::as_str)
                        == Some("string")
            })
    }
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
    /// one of those ([`ExtensionManifest::resolve_workspace_template`]).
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
fn option_references(text: &str) -> Result<Vec<&str>, ExtensionError> {
    const MARKER: &str = "${options.";
    let mut keys = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find(MARKER) {
        let after = &rest[pos + MARKER.len()..];
        let end = after.find('}').ok_or_else(|| {
            ExtensionError::Validation(format!(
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
    fn validate(&self, extension: &str, option_keys: &HashSet<&str>) -> Result<(), ExtensionError> {
        let fail = |message: String| {
            Err(ExtensionError::Validation(format!(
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
                Err(ExtensionError::Validation(format!(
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
                    ExtensionError::Validation(format!(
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

/// The category of a Department SaaS Connector Extension
/// (`specs/Department-SaaS-Connectors.md` §"Extension Manifest Schema"). An
/// Extension carries this category if and only if it declares a
/// `[connector_policy]` table; `[[trigger_adapters]]` is likewise declared only
/// by a connector.
pub const SAAS_CONNECTOR_CATEGORY: &str = "saas-connector";

/// The category of a Department Preset Extension: a meta-Extension whose
/// `depends_on` enables a whole department's connector stack at once
/// (`specs/Department-SaaS-Connectors.md` §"Department Preset Bundles"). It
/// declares no tool policy of its own and is mutually exclusive with
/// [`SAAS_CONNECTOR_CATEGORY`].
pub const DEPARTMENT_PRESET_CATEGORY: &str = "department-preset";

/// The `forbidden_tools` entry that forbids every tool the connector does not
/// list in `read_only_tools` (`mercury-brex-treasury` is read-only at the
/// protocol floor).
pub const FORBID_ALL_TOOLS: &str = "*";

// The exact-host rule lives in `ah_domain_types::egress_host` so the credential
// broker applies the identical rule to the policy it is handed.
pub use ah_domain_types::egress_host::validate_egress_host;

/// Whether `name` is a connector tool name: one or more dot-separated segments
/// of ASCII letters, digits, `_` and `-` (`stripe.refunds.create`,
/// `cms.publish_post`). The `"*"` forbid-all entry is not a tool name; it is
/// recognized separately ([`FORBID_ALL_TOOLS`]) and only in `forbidden_tools`.
fn is_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|segment| {
            !segment.is_empty()
                && segment.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

/// Whether `token` is a lowercase identifier made of ASCII letters, digits, `_`
/// and `-`, starting with a letter or digit (a department slug, a shield
/// pattern name, a trigger id, a workflow id).
fn is_slug(token: &str) -> bool {
    token
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && token
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Whether `path` is a field path of the restricted JSONPath form the Tool
/// Gateway evaluates over a tool call's arguments: `$.` followed by one or
/// more dot-separated object keys (`$.amount_usd`, `$.invoice.total`). No
/// array indexes, wildcards, filters or recursive descent, so the extracted
/// amount is one unambiguous value.
pub(crate) fn is_amount_field_path(path: &str) -> bool {
    path.strip_prefix("$.").is_some_and(|keys| {
        !keys.is_empty()
            && keys.split('.').all(|key| {
                !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
    })
}

/// One `read_only_tools` entry of a `[connector_policy]`: a tool that runs in
/// the session's own connector server when its effect is `unattended`
/// (`specs/Department-SaaS-Connectors.md` § "The manifest rule").
///
/// Written as a table `{ tool, capability, artifact_dir? }`. A bare tool name
/// is refused with an error naming the table form: the capability is what the
/// workspace policy decides the call by, so an entry without one has no
/// consent rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReadOnlyToolEntry {
    /// The tool name (`xero.reports.profit_and_loss`).
    pub tool: String,
    /// The registered connector capability of class `read` or `local`
    /// ([`crate::connector_capability`]).
    pub capability: String,
    /// The workspace-relative directory a held read's proposal is written to.
    /// Absent, `departments/<department>/inbox/<extension name>/reads`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_dir: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadOnlyToolTable {
    tool: String,
    capability: String,
    #[serde(default)]
    artifact_dir: Option<String>,
}

impl<'de> Deserialize<'de> for ReadOnlyToolEntry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EntryVisitor;
        impl<'de> serde::de::Visitor<'de> for EntryVisitor {
            type Value = ReadOnlyToolEntry;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a read_only_tools table { tool, capability, artifact_dir? }")
            }

            fn visit_str<E: serde::de::Error>(self, tool: &str) -> Result<Self::Value, E> {
                Err(E::custom(format!(
                    "read_only_tools entry \"{tool}\" is a bare tool name; write it as a table \
                     {{ tool = \"{tool}\", capability = \"<a read or local capability>\" }}"
                )))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                let table = ReadOnlyToolTable::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map),
                )?;
                Ok(ReadOnlyToolEntry {
                    tool: table.tool,
                    capability: table.capability,
                    artifact_dir: table.artifact_dir,
                })
            }
        }
        deserializer.deserialize_any(EntryVisitor)
    }
}

impl ReadOnlyToolEntry {
    /// The registry entry of [`capability`](Self::capability), or `None` for
    /// a name the registry does not hold (refused by validation).
    pub fn capability_entry(&self) -> Option<&'static ConnectorCapability> {
        connector_capability(&self.capability)
    }
}

/// One `escalate` condition of a write-gated rule (decision O): when the
/// call targets an object the operator listed, the server selects the
/// stricter `capability` in place of the rule's
/// ([`crate::capability::select_capability`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityEscalation {
    /// The argument that identifies the target, with the grammar of
    /// `amount_field` (`$.folder_id`).
    pub field: String,
    /// A declared `json` option whose schema is an array of strings
    /// (`legal_folder_ids`), read only from a scope the agent cannot write.
    pub in_option: String,
    /// The capability selected when the condition matches. It refines the
    /// rule's capability, directly or through a chain of `refines`.
    pub capability: String,
}

/// One `write_gated_tools` entry of a `[connector_policy]`: a tool the Connector
/// Tool Gateway intercepts and turns into an Approval Proposal instead of
/// executing (`specs/Department-SaaS-Connectors.md` §"Read-Only Default vs.
/// Write-Gated Tool Policies", § "The manifest rule").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WriteGatedToolRuleDocument")]
pub struct WriteGatedToolRule {
    /// The tool name (`stripe.refunds.create`).
    pub tool: String,
    /// The registered connector capability of the call
    /// ([`crate::connector_capability`]). Its bundle is the request category
    /// whose escalation chain decides the proposal
    /// ([`approval_category`](Self::approval_category)).
    pub capability: String,
    /// The field of the tool-call arguments carrying the monetary amount the
    /// role's spend envelope is checked against, as `$.<key>[.<key>…]`
    /// (`$.amount_usd`). Present exactly when the capability takes the amount
    /// limit fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_field: Option<String>,
    /// The workspace-relative directory the proposal artifact is written to
    /// (`departments/finance/outbox/refunds`).
    pub artifact_dir: String,
    /// The connector's server performs a repeated call carrying the same
    /// idempotency key only once, so the stdio executor may send an approved
    /// call again after a lost answer (`specs/Department-SaaS-Connectors.md`
    /// § "Approval Proposals", "The stdio executor"). Default `false`: a lost
    /// answer is then ambiguous and never re-sent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idempotent: bool,
    /// Ordered conditions that select a stricter capability (decision O).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escalate: Vec<CapabilityEscalation>,
}

/// The on-disk form of a [`WriteGatedToolRule`], which still recognizes the
/// removed `approval_category` key so that a manifest naming it is refused
/// with the capability to use rather than a bare "unknown field".
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteGatedToolRuleDocument {
    tool: String,
    #[serde(default)]
    capability: Option<String>,
    #[serde(default)]
    approval_category: Option<String>,
    #[serde(default)]
    amount_field: Option<String>,
    artifact_dir: String,
    #[serde(default)]
    idempotent: bool,
    #[serde(default)]
    escalate: Vec<CapabilityEscalation>,
}

impl TryFrom<WriteGatedToolRuleDocument> for WriteGatedToolRule {
    type Error = String;

    fn try_from(document: WriteGatedToolRuleDocument) -> Result<Self, Self::Error> {
        let tool = document.tool;
        if let Some(category) = document.approval_category {
            let candidates = capabilities_in_bundle(&category);
            let hint = if candidates.is_empty() {
                "a registered connector capability".to_string()
            } else {
                format!(
                    "one of the capabilities in the '{category}' bundle: {}",
                    candidates.join(", ")
                )
            };
            return Err(format!(
                "write_gated_tools '{tool}': approval_category is replaced by capability; \
                 write capability = \"<capability>\" in its place, naming {hint}"
            ));
        }
        let Some(capability) = document.capability else {
            return Err(format!(
                "write_gated_tools '{tool}': missing field `capability`"
            ));
        };
        Ok(WriteGatedToolRule {
            tool,
            capability,
            amount_field: document.amount_field,
            artifact_dir: document.artifact_dir,
            idempotent: document.idempotent,
            escalate: document.escalate,
        })
    }
}

impl WriteGatedToolRule {
    /// The registry entry of [`capability`](Self::capability), or `None` for
    /// a name the registry does not hold (refused by validation).
    pub fn capability_entry(&self) -> Option<&'static ConnectorCapability> {
        connector_capability(&self.capability)
    }

    /// The request category the proposal routes to: the bundle of the rule's
    /// capability. For every built-in rule it is the category the rule named
    /// before capabilities replaced `approval_category`, so routing is
    /// unchanged. `None` only for an unregistered capability, which
    /// validation refuses.
    pub fn approval_category(&self) -> Option<&'static str> {
        self.capability_entry().map(|entry| entry.bundle.as_str())
    }
}

/// The `[connector_policy]` table of a `saas-connector` Extension
/// (`specs/Department-SaaS-Connectors.md` §"Extension Manifest Schema"): the
/// structural three-tier tool classification, the destination lock for the
/// connector's credentials, and the department data it shields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorPolicy {
    /// The department the connector serves (`finance`, `marketing`, `legal`,
    /// `ops`): the `departments/<department>/` subtree its artifacts land in.
    pub department: String,
    /// The exact DNS host names the connector's credentials may be sent to
    /// ([`validate_egress_host`]). Must not be empty: with no allowed host the
    /// destination lock would admit nothing.
    #[serde(default)]
    pub allowed_egress_hosts: Vec<String>,
    /// Outbound secret-shielding pattern names applied to the connector's data
    /// (`specs/Outbound-Secret-Shielding.md`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shield_patterns: Vec<String>,
    /// Tools that only query or export state, or compute locally, each with
    /// its `read` or `local` capability: the read tier.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_tools: Vec<ReadOnlyToolEntry>,
    /// Tools that mutate external state or send outward communications, and
    /// the reads of a connector whose reads are write-gated: intercepted and
    /// converted into Approval Proposals.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_gated_tools: Vec<WriteGatedToolRule>,
    /// Irreversible tools refused regardless of grants. `"*"` forbids every
    /// tool not listed in `read_only_tools`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbidden_tools: Vec<String>,
}

impl ConnectorPolicy {
    /// The tool names of the read tier, in manifest order.
    pub fn read_only_tool_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.read_only_tools.iter().map(|entry| entry.tool.as_str())
    }

    /// The read-tier entry for `tool`, compared whole.
    pub fn read_only_entry(&self, tool: &str) -> Option<&ReadOnlyToolEntry> {
        self.read_only_tools.iter().find(|entry| entry.tool == tool)
    }

    /// Validate the policy of the Extension `extension`, whose declared
    /// `[[options]]` are `options`:
    ///
    /// - `department` is a slug;
    /// - `allowed_egress_hosts` is non-empty, duplicate-free, and every entry
    ///   passes [`validate_egress_host`];
    /// - `shield_patterns` are unique slugs;
    /// - every tool name is well formed, and `read_only_tools`,
    ///   `write_gated_tools` and `forbidden_tools` are **pairwise disjoint**
    ///   (a tool in two tiers has no unambiguous consent rule) and free of
    ///   duplicates within a tier;
    /// - `"*"` appears only in `forbidden_tools`, and a connector that forbids
    ///   every tool declares no `write_gated_tools` (nothing could be gated
    ///   that is not forbidden);
    /// - each write-gated rule names an `amount_field` of the restricted
    ///   `$.key` form when it has one, and writes its proposal under a safe
    ///   workspace-relative `artifact_dir`;
    /// - the capability rules of [`Self::validate_capabilities`].
    fn validate(&self, extension: &str, options: &[ExtensionOption]) -> Result<(), ExtensionError> {
        let fail = |message: String| {
            Err(ExtensionError::Validation(format!(
                "extra '{extension}': connector_policy: {message}"
            )))
        };
        if !is_slug(&self.department) {
            return fail(format!(
                "department '{}' is not a lowercase slug (letters, digits, '-' or '_')",
                self.department
            ));
        }

        if self.allowed_egress_hosts.is_empty() {
            return fail(
                "allowed_egress_hosts must list at least one host: credentials are released \
                 only to listed hosts, so an empty list admits nothing"
                    .to_string(),
            );
        }
        let mut hosts = HashSet::new();
        for host in &self.allowed_egress_hosts {
            if let Err(reason) = validate_egress_host(host) {
                return fail(format!("allowed_egress_hosts entry '{host}' {reason}"));
            }
            if !hosts.insert(host.as_str()) {
                return fail(format!(
                    "allowed_egress_hosts lists '{host}' more than once"
                ));
            }
        }

        let mut patterns = HashSet::new();
        for pattern in &self.shield_patterns {
            if !is_slug(pattern) {
                return fail(format!(
                    "shield_patterns entry '{pattern}' is not a lowercase pattern name"
                ));
            }
            if !patterns.insert(pattern.as_str()) {
                return fail(format!("shield_patterns lists '{pattern}' more than once"));
            }
        }

        let forbids_all = self.forbidden_tools.iter().any(|tool| tool == FORBID_ALL_TOOLS);
        let tiers: [(&str, Vec<&str>); 3] = [
            ("read_only_tools", self.read_only_tool_names().collect()),
            (
                "write_gated_tools",
                self.write_gated_tools.iter().map(|rule| rule.tool.as_str()).collect(),
            ),
            (
                "forbidden_tools",
                self.forbidden_tools.iter().map(String::as_str).collect(),
            ),
        ];
        let mut tier_of: BTreeMap<&str, &str> = BTreeMap::new();
        for (tier, tools) in &tiers {
            let mut in_tier = HashSet::new();
            for tool in tools {
                if *tool == FORBID_ALL_TOOLS && *tier == "forbidden_tools" {
                    if !in_tier.insert(*tool) {
                        return fail(format!("forbidden_tools lists '{tool}' more than once"));
                    }
                    continue;
                }
                if !is_tool_name(tool) {
                    return fail(format!(
                        "{tier} entry '{tool}' is not a tool name (dot-separated segments of \
                         letters, digits, '_' and '-'; '{FORBID_ALL_TOOLS}' is allowed only in \
                         forbidden_tools)"
                    ));
                }
                if !in_tier.insert(*tool) {
                    return fail(format!("{tier} lists '{tool}' more than once"));
                }
                if let Some(other) = tier_of.insert(*tool, *tier) {
                    return fail(format!(
                        "tool '{tool}' is in both {other} and {tier}; the three tool tiers \
                         must be disjoint"
                    ));
                }
            }
        }
        if forbids_all && !self.write_gated_tools.is_empty() {
            return fail(format!(
                "forbidden_tools = [\"{FORBID_ALL_TOOLS}\"] forbids every tool that is not \
                 read-only, so write_gated_tools must be empty"
            ));
        }

        for entry in &self.read_only_tools {
            if let Some(dir) = &entry.artifact_dir {
                validate_relative_payload_path(
                    &format!(
                        "extra '{extension}': read_only_tools '{}' artifact_dir",
                        entry.tool
                    ),
                    dir,
                )?;
            }
        }
        for rule in &self.write_gated_tools {
            let tool = &rule.tool;
            if let Some(path) = &rule.amount_field {
                if !is_amount_field_path(path) {
                    return fail(format!(
                        "write_gated_tools '{tool}': amount_field '{path}' is not a field path \
                         of the form $.<key>[.<key>…]"
                    ));
                }
            }
            validate_relative_payload_path(
                &format!("extra '{extension}': write_gated_tools '{tool}' artifact_dir"),
                &rule.artifact_dir,
            )?;
        }
        self.validate_capabilities(options).or_else(fail)
    }

    /// The capability rules of § "The manifest rule":
    ///
    /// - every `read_only_tools` entry names a registered capability of class
    ///   `read` or `local`, and nothing else is accepted there (a write never
    ///   runs in the session);
    /// - every `write_gated_tools` rule names a registered capability that is
    ///   not `local`; a `read` one needs `idempotent = true` and no
    ///   `amount_field`;
    /// - `amount_field` is present exactly when the capability takes the
    ///   amount limit fields;
    /// - every `escalate` condition has a restricted field path, names a
    ///   declared `json` option whose schema is an array of strings, and
    ///   selects a capability that refines the rule's, which obeys the same
    ///   per-capability rules as the rule's own.
    fn validate_capabilities(&self, options: &[ExtensionOption]) -> Result<(), String> {
        for entry in &self.read_only_tools {
            let tool = &entry.tool;
            let capability = registered(&format!("read_only_tools '{tool}'"), &entry.capability)?;
            if !is_read_tier_class(capability.class) {
                return Err(format!(
                    "read_only_tools '{tool}': capability '{}' is of class '{}': only a read or \
                     local capability runs in the session, so the tool belongs in \
                     write_gated_tools",
                    capability.name,
                    capability.class.as_str()
                ));
            }
        }
        for rule in &self.write_gated_tools {
            let tool = &rule.tool;
            let context = format!("write_gated_tools '{tool}'");
            let own = registered(&context, &rule.capability)?;
            check_write_gated_capability(&context, rule, own)?;
            for condition in &rule.escalate {
                if !is_amount_field_path(&condition.field) {
                    return Err(format!(
                        "{context}: escalate field '{}' is not a field path of the form \
                         $.<key>[.<key>…]",
                        condition.field
                    ));
                }
                let Some(option) = options.iter().find(|o| o.key == condition.in_option) else {
                    return Err(format!(
                        "{context}: escalate in_option '{}' is not a declared option",
                        condition.in_option
                    ));
                };
                if !option.is_string_array_json() {
                    return Err(format!(
                        "{context}: escalate in_option '{}' is not a json option whose schema is \
                         an array of strings",
                        condition.in_option
                    ));
                }
                let stricter = connector_capability(&condition.capability).ok_or_else(|| {
                    format!(
                        "{context}: escalate capability '{}' is not a registered connector \
                         capability",
                        condition.capability
                    )
                })?;
                if !crate::connector_capability::refines(stricter.name, own.name) {
                    return Err(format!(
                        "{context}: escalate capability '{}' does not refine '{}': a condition \
                         may only select a stricter capability",
                        stricter.name, own.name
                    ));
                }
                check_write_gated_capability(&context, rule, stricter)?;
            }
        }
        Ok(())
    }
}

/// The registry entry named `name`, or the error naming it under `context`.
fn registered(context: &str, name: &str) -> Result<&'static ConnectorCapability, String> {
    connector_capability(name).ok_or_else(|| {
        format!("{context}: capability '{name}' is not a registered connector capability")
    })
}

/// The per-capability rules of a write-gated rule, for its own capability
/// and every one an `escalate` condition can select: `local` is refused; a
/// `read` capability needs `idempotent = true` and no `amount_field`; and
/// `amount_field` is present exactly when the capability takes the amount
/// limit fields.
fn check_write_gated_capability(
    context: &str,
    rule: &WriteGatedToolRule,
    capability: &ConnectorCapability,
) -> Result<(), String> {
    let name = capability.name;
    match capability.class {
        CapabilityClass::Local => {
            return Err(format!(
                "{context}: capability '{name}' is of class 'local': a local tool sends nothing \
                 out, so it belongs in read_only_tools"
            ));
        }
        CapabilityClass::Read => {
            if !rule.idempotent {
                return Err(format!(
                    "{context}: capability '{name}' is of class 'read', so the rule needs \
                     idempotent = true"
                ));
            }
            if rule.amount_field.is_some() {
                return Err(format!(
                    "{context}: capability '{name}' is of class 'read', which takes no \
                     amount_field"
                ));
            }
        }
        _ => {}
    }
    match (
        capability.takes_amount_limits(),
        rule.amount_field.is_some(),
    ) {
        (true, false) => Err(format!(
            "{context}: capability '{name}' takes amount limits, so the rule needs an \
             amount_field"
        )),
        (false, true) => Err(format!(
            "{context}: capability '{name}' takes no amount limits, so the rule must not \
             declare an amount_field"
        )),
        _ => Ok(()),
    }
}

/// One `[[trigger_adapters]]` entry of a `saas-connector` Extension: an
/// authenticated inbound webhook or poll that wakes a department workflow
/// (`specs/Department-SaaS-Connectors.md` §"Extension Manifest Schema",
/// `specs/Trigger-Bindings.md`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerAdapterSpec {
    /// The adapter id, unique within the Extension (`stripe-webhook`).
    pub id: String,
    /// The Trigger-Bindings source adapter, such as `http-webhook`.
    pub source: String,
    /// The registered connector capability of class `read` of the data the
    /// adapter admits (§ "Triggers: the QuickBooks poll and the others"):
    /// the capability the workspace policy decides its one operation by.
    pub capability: String,
    /// The HTTP header carrying the delivery signature
    /// (`Stripe-Signature`). Declared together with
    /// [`signature_scheme`](Self::signature_scheme), and required for an
    /// `http-webhook` source: an unauthenticated webhook is not accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_header: Option<String>,
    /// The signature verification scheme (`stripe-v1-hmac-sha256`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_scheme: Option<String>,
    /// The provider event types the adapter accepts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<String>,
    /// The workflow the accepted events run by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_workflow: Option<String>,
}

/// The Trigger-Bindings source whose deliveries are authenticated by a
/// signature header.
pub(crate) const HTTP_WEBHOOK_SOURCE: &str = "http-webhook";

/// Whether `header` is an HTTP header field name (RFC 9110 §5.1 `token`).
fn is_http_header_name(header: &str) -> bool {
    !header.is_empty()
        && header
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

impl TriggerAdapterSpec {
    /// The registry entry of [`capability`](Self::capability), or `None` for
    /// a name the registry does not hold (refused by validation).
    pub fn capability_entry(&self) -> Option<&'static ConnectorCapability> {
        connector_capability(&self.capability)
    }

    /// Validate one adapter of the Extension `extension`: slug `id`, non-empty
    /// `source`, a signature header and scheme given together (and always for
    /// an `http-webhook`), a well-formed header name, unique non-empty
    /// `events`, and a slug `default_workflow`.
    fn validate(&self, extension: &str) -> Result<(), ExtensionError> {
        let fail = |message: String| {
            Err(ExtensionError::Validation(format!(
                "extra '{extension}': trigger_adapters '{}': {message}",
                self.id
            )))
        };
        if !is_slug(&self.id) {
            return fail("id is not a lowercase slug (letters, digits, '-' or '_')".to_string());
        }
        if self.source.trim().is_empty() {
            return fail("source must not be empty".to_string());
        }
        // The invariant the presets rely on (APR-AREQ8): every trigger
        // operation has a capability of class `read`.
        match connector_capability(&self.capability) {
            None => {
                return fail(format!(
                    "capability '{}' is not a registered connector capability",
                    self.capability
                ));
            }
            Some(capability) if capability.class != CapabilityClass::Read => {
                return fail(format!(
                    "capability '{}' is of class '{}': a trigger operation admits data into \
                     Agent Harbor, so its capability is of class 'read'",
                    capability.name,
                    capability.class.as_str()
                ));
            }
            Some(_) => {}
        }
        match (&self.signature_header, &self.signature_scheme) {
            (Some(_), None) | (None, Some(_)) => {
                return fail(
                    "signature_header and signature_scheme must be declared together".to_string(),
                );
            }
            (None, None) if self.source == HTTP_WEBHOOK_SOURCE => {
                return fail(format!(
                    "an '{HTTP_WEBHOOK_SOURCE}' source must declare signature_header and \
                     signature_scheme: unauthenticated webhook deliveries are not accepted"
                ));
            }
            (Some(header), Some(scheme)) => {
                if !is_http_header_name(header) {
                    return fail(format!(
                        "signature_header '{header}' is not an HTTP header name"
                    ));
                }
                if !is_slug(&scheme.to_ascii_lowercase()) {
                    return fail(format!(
                        "signature_scheme '{scheme}' is not a scheme token (letters, digits, \
                         '-' or '_')"
                    ));
                }
            }
            (None, None) => {}
        }
        let mut events = HashSet::new();
        for event in &self.events {
            if event.trim().is_empty() || event.chars().any(char::is_whitespace) {
                return fail(format!(
                    "events entry '{event}' is empty or contains whitespace"
                ));
            }
            if !events.insert(event.as_str()) {
                return fail(format!("events lists '{event}' more than once"));
            }
        }
        if let Some(workflow) = &self.default_workflow {
            if !is_slug(workflow) {
                return fail(format!(
                    "default_workflow '{workflow}' is not a lowercase slug"
                ));
            }
        }
        Ok(())
    }
}

/// The parsed `extra.toml` manifest — the typed model.
///
/// This is exactly the on-disk document; [`Extension`] wraps it with a content
/// address and version identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionManifest {
    /// Short stable identifier for the Extension.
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

    /// The optional `[setup]` table: a setup prompt the user may run after
    /// installation, as a setup session under a narrow profile
    /// (`specs/Extensions.md` § "`[setup]`: adapting an Extension after
    /// installation"). It is not an install hook: nothing runs at install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<crate::setup::SetupSection>,

    /// Optional author-side deprecation hint: a reference or URL of the
    /// replacement Extension. Complements the admin-side removal remediation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,

    /// `[[skills]]` — agent-native skill files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<Skill>,

    /// `[[mcp_servers]]` — MCP servers contributed by the Extension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServer>,

    /// `[[credentials]]` — vault-backed secrets the Extension requires.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<Credential>,

    /// `[[executor_credentials]]` — a `saas-connector`'s write-scoped
    /// credentials, which only the server's executor of an approved
    /// write-gated call binds, never a session
    /// (`specs/Department-SaaS-Connectors.md` § "Extension Manifest Schema",
    /// "The executor's write credential"; the write-scopes decision, option
    /// (b), 2026-11-19).
    ///
    /// They are a separate table, not a flag on `[[credentials]]`, so every
    /// session path (translation, injection, the session's egress broker, the
    /// cross-Extension target check) that walks
    /// [`credentials`](Self::credentials) cannot materialize one: a session
    /// never sees them by construction. The executor reads them through
    /// [`crate::approved_call::plan_approved_call`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub executor_credentials: Vec<Credential>,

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

    /// `[[schedules]]` — schedule templates the server materializes as
    /// practice-owned scheduled tasks in every instantiation scope where the
    /// Extension is effective (`specs/Extensions.md` § "`[[schedules]]`",
    /// [`crate::owned_parts`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schedules: Vec<crate::owned_parts::SchedulePart>,

    /// `[[options]]` — the typed, user-settable options schema; values
    /// interpolate into pieces via `${options.<key>}`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ExtensionOption>,

    /// Whether the Extension affects agent sessions. **Derived** by default (see
    /// [`affects_sessions`](Self::affects_sessions)); an explicit declaration
    /// overrides the derivation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affects_sessions: Option<bool>,

    /// `[requires]` — capability facets the Extension needs.
    #[serde(default)]
    pub requires: Requires,

    /// `[pricing]` — optional PAID declaration (EX9). Present only for a paid
    /// Extension; its `sku` gates install/launch through the platform entitlement.
    /// A free / skills-only Extension omits it (`None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<Pricing>,

    /// `categories` — presentation labels from [`REGISTERED_CATEGORIES`]
    /// (`practice`, `workspace-template`, `saas-connector`, `department-preset`), filtered on by `ah extensions list --category`. A category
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

    /// `[connector_policy]` — the structural tool tiers, destination lock and
    /// shielded data of a Department SaaS Connector
    /// (`specs/Department-SaaS-Connectors.md`). Present if and only if
    /// `categories` contains `saas-connector`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_policy: Option<ConnectorPolicy>,

    /// `[[trigger_adapters]]` — authenticated webhook and polling adapters a
    /// `saas-connector` Extension contributes
    /// (`specs/Department-SaaS-Connectors.md`, `specs/Trigger-Bindings.md`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trigger_adapters: Vec<TriggerAdapterSpec>,

    /// `gate_schema` — the revision of the `gate_*` tables below
    /// (`specs/Department-SaaS-Connectors.md`, Drop-In Gated Executors). Present
    /// if and only if `categories` contains `gated-executor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_schema: Option<u32>,

    /// `[[gate_routes]]` — HTTP requests mapped to connector operations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gate_routes: Vec<crate::gate::GateRoute>,

    /// `[[gate_graphql]]` — GraphQL endpoints and their root-field maps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gate_graphql: Vec<crate::gate::GateGraphql>,

    /// `[[gate_batches]]` — endpoints that carry several operations in one request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gate_batches: Vec<crate::gate::GateBatch>,

    /// `[[gate_clis]]` — command-line tools dropped in as proxied clients or shims.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gate_clis: Vec<crate::gate::GateCli>,

    /// `[[gate_commands]]` — command lines of a shimmed CLI mapped to operations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gate_commands: Vec<crate::gate::GateCommand>,

    /// `[[gate_mcp_tools]]` — a wrapped upstream MCP server's tools mapped to operations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gate_mcp_tools: Vec<crate::gate::GateMcpTool>,

    /// `[[commands]]` — user-defined slash commands, the manifest form of
    /// `agent-config.commands.<name>` (`specs/Shared-Agent-Configuration/README.md`
    /// § "One translator", [`crate::agent_config_pieces`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<crate::agent_config_pieces::CommandPiece>,

    /// `[[instructions]]` — scoped instruction rules, the manifest form of
    /// `agent-config.rules.<name>` (the `[[rules]]` name belongs to Active
    /// Proxy packages).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instructions: Vec<crate::agent_config_pieces::InstructionPiece>,

    /// `[[subagents]]` — custom subagents, the manifest form of
    /// `agent-config.subagents.<name>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<crate::agent_config_pieces::SubagentPiece>,

    /// `[[hooks]]` — lifecycle hooks, the manifest form of
    /// `[[agent-config.hooks]]`. Code-bearing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<crate::agent_config_pieces::HookPiece>,

    /// `[[site_packs]]` — packaged knowledge of web sites: run-scripts plus the
    /// descriptor of SITE-AREQ1 (`specs/Extensions.md` § "Site packs",
    /// [`crate::site_pack`]). Code-bearing: a pack's scripts run in a
    /// credentialed browser, so the Extension is privileged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub site_packs: Vec<crate::site_pack::SitePack>,
}

impl ExtensionManifest {
    /// Apply semantic validation beyond what serde enforces:
    ///
    /// - `name`, `version`, and `description` are non-empty.
    /// - Skill payload paths are non-empty, relative, and stay under the
    ///   Extension root (no absolute paths or `..` traversal).
    /// - MCP server names are unique within the Extension and their transport
    ///   fields are consistent.
    /// - Credential names are unique within the Extension, and no two credentials
    ///   inject into the same target.
    /// - Plugin names are unique within the Extension.
    pub fn validate(&self) -> Result<(), ExtensionError> {
        self.validate_inner()
    }

    /// Whether this Extension is **security-critical / privileged** for the purposes
    /// of the layered-defaults monotonic policy floor
    /// (`specs/Configuration.md` §"Security-critical keys and the
    /// monotonic policy floor" and `specs/Extensions.md` §"Layered, but
    /// security-monotonic").
    ///
    /// An Extension is privileged when its payload requests sensitive access —
    /// concretely, when it carries **any** of:
    ///
    /// - a `[[credentials]]` entry (requests secret access — a vault-backed
    ///   secret injected into the sandbox), OR
    /// - an `[[mcp_servers]]` entry (an MCP server is unsandboxed: `http`/`sse`
    ///   transports reach the network, and `stdio`/`local` transports execute an
    ///   arbitrary command), OR
    /// - any code-bearing `[[plugins]]`, `[[ui_plugins]]`,
    ///   `[[active_proxy_plugins]]`, `[[project_materializers]]` or
    ///   `[[site_packs]]` entry, or a
    ///   `[[prompt_fragments]]` entry in the `program` form (requests code
    ///   execution: a prompt program runs on the launching host when the
    ///   session's prompt is assembled), OR
    /// - a `[[hooks]]` entry, or a `[[commands]]` entry whose template may run
    ///   a shell command (`!{…}`, or a `prompt_file` the manifest check cannot
    ///   read) — Shared Agent Configuration's code-bearing pieces.
    ///
    /// This warning never grants execution, broker access or response mutation.
    ///
    /// A **non-privileged / repo-appropriate** Extension is therefore one that
    /// carries only skill files (and/or a bare `[requires]` demand): pure
    /// context a repo scope may freely add. A lower-trust scope may add a
    /// non-privileged Extension freely, but may only add a privileged one if the
    /// user/org floor already permits it.
    pub fn is_privileged(&self) -> bool {
        !self.credentials.is_empty()
            || !self.executor_credentials.is_empty()
            || !self.mcp_servers.is_empty()
            || !self.plugins.is_empty()
            || !self.ui_plugins.is_empty()
            || !self.active_proxy_plugins.is_empty()
            || !self.project_materializers.is_empty()
            || !self.site_packs.is_empty()
            || self.prompt_fragments.iter().any(|fragment| fragment.program.is_some())
            || self.agent_config_pieces().bear_code()
    }

    /// The Shared Agent Configuration pieces (`[[commands]]`,
    /// `[[instructions]]`, `[[subagents]]`, `[[hooks]]`), borrowed.
    pub fn agent_config_pieces(&self) -> crate::agent_config_pieces::AgentConfigPieces<'_> {
        crate::agent_config_pieces::AgentConfigPieces {
            commands: &self.commands,
            instructions: &self.instructions,
            subagents: &self.subagents,
            hooks: &self.hooks,
        }
    }

    /// The platform entitlement SKU this Extension requires when it is a **paid**
    /// Extension (declares `[pricing]`), else `None` for a free / skills-only Extension
    /// (EX9). The launch-time entitlement gate ([`crate::entitlement`]) consults
    /// the [`EntitlementSource`](crate::entitlement::EntitlementSource) exactly
    /// when this is `Some`.
    pub fn paid_sku(&self) -> Option<&str> {
        self.pricing.as_ref().map(|p| p.sku.as_str())
    }

    /// Whether this Extension affects agent sessions — the classification the
    /// resolver consumes to decide where the Extension is selectable
    /// (per-task/per-role vs per-workspace; see `specs/Extensions.md`
    /// §"Enablement Resolution").
    ///
    /// **Derived** when [`affects_sessions`](Self::affects_sessions) is unset:
    /// `true` iff the Extension contributes any agent-affecting piece — a
    /// `[[skills]]`, `[[mcp_servers]]`, `[[credentials]]`, or agent-native
    /// `[[plugins]]` entry. An Active Proxy part and a `[[prompt_fragments]]`
    /// part always affect sessions and reject an explicit `false` (a fragment
    /// only takes effect in a session, and deriving `true` is what makes a
    /// fragment-only Extension selectable per role). A pure `[[ui_plugins]]`-only Extension is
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
                    || self.agent_config_pieces().any()
            })
    }

    /// Resolve the effective `${options.<key>}` value map for this Extension from a
    /// set of per-scope/per-task `overrides`, filling in declared defaults.
    ///
    /// - An override for a key the Extension does not declare is an error (an
    ///   unknown option key).
    /// - A declared option with neither an override nor a default that is
    ///   `required` is an error (a missing required option).
    /// - A declared, non-required option with no value is simply omitted (a
    ///   `${options.<key>}` reference to it then fails at interpolation).
    pub fn resolve_options(
        &self,
        overrides: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, ExtensionError> {
        let declared: HashSet<&str> = self.options.iter().map(|o| o.key.as_str()).collect();
        for key in overrides.keys() {
            if !declared.contains(key.as_str()) {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': unknown option key '{}'",
                    self.name, key
                )));
            }
        }

        let mut resolved = BTreeMap::new();
        for opt in &self.options {
            // A `json` option has no string form, so it never takes part in
            // `${options.<key>}` interpolation; its value is read from its
            // trusted scope by the consumer that declared it.
            if opt.option_type == OptionType::Json {
                continue;
            }
            if let Some(value) = overrides.get(&opt.key) {
                resolved.insert(opt.key.clone(), value.clone());
            } else if let Some(default) = &opt.default {
                resolved.insert(opt.key.clone(), default.as_interpolation_string());
            } else if opt.required {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': required option '{}' has no value and no default",
                    self.name, opt.key
                )));
            }
        }
        Ok(resolved)
    }

    /// The declared `[[options]]` entry for `key`, if any.
    pub fn option(&self, key: &str) -> Option<&ExtensionOption> {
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
    pub fn validate_option_value(&self, key: &str, value: &str) -> Result<(), ExtensionError> {
        let opt = self.option(key).ok_or_else(|| {
            ExtensionError::Validation(format!(
                "extra '{}': unknown option key '{}'",
                self.name, key
            ))
        })?;
        match opt.option_type {
            OptionType::Bool => {
                if value != "true" && value != "false" {
                    return Err(ExtensionError::Validation(format!(
                        "extra '{}': option '{}' is a bool but value '{}' is not 'true'/'false'",
                        self.name, key, value
                    )));
                }
            }
            OptionType::Int => {
                if value.parse::<i64>().is_err() {
                    return Err(ExtensionError::Validation(format!(
                        "extra '{}': option '{}' is an int but value '{}' is not an integer",
                        self.name, key, value
                    )));
                }
            }
            OptionType::Enum => {
                if !opt.enum_values.iter().any(|v| v == value) {
                    return Err(ExtensionError::Validation(format!(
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
                    return Err(ExtensionError::Validation(format!(
                        "extra '{}': option '{}' must not be empty",
                        self.name, key
                    )));
                }
            }
            OptionType::Duration => {
                if let Err(error) = ah_config_types::duration::parse_config_duration(value) {
                    return Err(ExtensionError::Validation(format!(
                        "extra '{}': option '{}' is a duration but value '{}' is not one: \
                         {error}",
                        self.name, key, value
                    )));
                }
            }
            OptionType::Json => {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': option '{}' is a json option, which cannot be set from a \
                     string value yet",
                    self.name, key
                )));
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

    fn validate_inner(&self) -> Result<(), ExtensionError> {
        if self.name.trim().is_empty() {
            return Err(ExtensionError::Validation(
                "extra.name must not be empty".to_string(),
            ));
        }
        if self.version.trim().is_empty() {
            return Err(ExtensionError::Validation(format!(
                "extra '{}': version must not be empty",
                self.name
            )));
        }
        if self.description.trim().is_empty() {
            return Err(ExtensionError::Validation(format!(
                "extra '{}': description must not be empty",
                self.name
            )));
        }

        for value in [&self.name, &self.version] {
            crate::payload::validate_registry_component(value)
                .map_err(|error| ExtensionError::Validation(error.to_string()))?;
        }
        // The `[extensions]` section's own keys share the table the
        // per-Extension keys live in (`extensions.<name>.enabled`), so an
        // Extension may not take one of their names (`specs/Extensions.md`
        // §"Reserved names").
        // Every Extension is addressed by one configuration key segment
        // (`extensions.<name>.enabled`), so a `.` would split it into two.
        if self.name.contains('.') {
            return Err(ExtensionError::Validation(format!(
                "extension name '{}' contains '.', so `extensions.{}.enabled` would name a \
                 different key; use letters, digits, '-' or '_'",
                self.name, self.name
            )));
        }
        if !crate::is_extension_name(&self.name) {
            return Err(ExtensionError::Validation(format!(
                "extension name '{}' may have only ASCII letters, digits, '-' and '_', and \
                 begins with a letter or a digit",
                self.name
            )));
        }
        if ah_config_types::extensions::is_reserved_extension_name(&self.name) {
            return Err(ExtensionError::Validation(format!(
                "extension name '{}' is reserved: [extensions] uses `{}` for its own key, so \
                 `extensions.{}.*` cannot name an Extension's keys (reserved names: {})",
                self.name,
                self.name,
                self.name,
                ah_config_types::extensions::RESERVED_EXTENSION_NAMES.join(", ")
            )));
        }
        // The resolved `[agent-config]` section is handed to the translator as
        // an implicit Extension of this name, so no installed Extension may
        // take it (`specs/Shared-Agent-Configuration/README.md` § "One
        // translator").
        if self.name == crate::agent_config_pieces::IMPLICIT_EXTENSION_NAME {
            return Err(ExtensionError::Validation(format!(
                "extension name '{}' is reserved: it names the implicit Extension the \
                 [agent-config] configuration section becomes at launch",
                self.name
            )));
        }
        self.agent_config_pieces().validate(&self.name)?;
        self.validate_practice_fields()?;
        crate::owned_parts::validate_schedule_parts(self)?;
        self.validate_workspace_template()?;
        self.validate_saas_connector()?;
        self.validate_gate()?;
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
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': an mcp server has an empty name",
                    self.name
                )));
            }
            if !mcp_names.insert(server.name.as_str()) {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': mcp server name '{}' is not unique within the extra",
                    self.name, server.name
                )));
            }
            server.validate()?;
        }

        let mut cred_names = HashSet::new();
        let mut inject_targets = HashSet::new();
        let mut executor_targets = HashSet::new();
        // The session's credentials and the executor's share one name space
        // (a vault entry is either the session's or the executor's), but not
        // one target space: the two are never given to the same process, so an
        // executor credential may inject into its session twin's variable.
        let declared = self
            .credentials
            .iter()
            .map(|credential| (credential, false))
            .chain(self.executor_credentials.iter().map(|credential| (credential, true)));
        for (credential, executor) in declared {
            let inject_targets = if executor {
                if !matches!(credential.inject_as, InjectTarget::Env(_)) {
                    return Err(ExtensionError::Validation(format!(
                        "extra '{}': executor credential '{}' must inject as an environment \
                         variable (`inject_as = {{ env = \"…\" }}`): the approved-call executor \
                         writes no file or keychain entry",
                        self.name, credential.name
                    )));
                }
                &mut executor_targets
            } else {
                &mut inject_targets
            };
            if credential.name.trim().is_empty() {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': a credential has an empty name",
                    self.name
                )));
            }
            if !cred_names.insert(credential.name.as_str()) {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': credential name '{}' is not unique within the extra",
                    self.name, credential.name
                )));
            }
            if let Some(service) = &credential.service {
                if !is_valid_broker_ref_component(service) {
                    return Err(ExtensionError::Validation(format!(
                        "extra '{}': credential '{}' service '{service}' is not a vault service \
                         name: 1 to {MAX_BROKER_REF_COMPONENT_LEN} ASCII letters, digits, '_' \
                         or '-'",
                        self.name, credential.name
                    )));
                }
            }
            if matches!(&credential.inject_as, InjectTarget::Env(var) if var == crate::approved_call::APPROVED_CALL_ENV)
            {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': credential '{}' must not inject into {}, which only the \
                     approved-call executor sets",
                    self.name,
                    credential.name,
                    crate::approved_call::APPROVED_CALL_ENV
                )));
            }
            let target = credential.inject_as.target_key();
            if !inject_targets.insert(target.clone()) {
                return Err(ExtensionError::Validation(format!(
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

        // A `[pricing]` declaration (a paid Extension) must carry a non-empty `sku`
        // so the launch-time entitlement gate has a catalog key to check.
        if let Some(pricing) = &self.pricing {
            if pricing.sku.trim().is_empty() {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': [pricing] sku must not be empty",
                    self.name
                )));
            }
        }

        let mut plugin_names = HashSet::new();
        for plugin in &self.plugins {
            if plugin.name.trim().is_empty() {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': a plugin has an empty name",
                    self.name
                )));
            }
            if !plugin_names.insert(plugin.name.as_str()) {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': plugin name '{}' is not unique within the extra",
                    self.name, plugin.name
                )));
            }
        }

        // `[[ui_plugins]]` — each `path` is an extra-relative directory that
        // must stay under the Extension root; duplicate references are rejected.
        let mut ui_plugin_paths = HashSet::new();
        for ui_plugin in &self.ui_plugins {
            validate_relative_payload_path(
                &format!("extra '{}': ui_plugin path", self.name),
                &ui_plugin.path,
            )?;
            if !ui_plugin_paths.insert(ui_plugin.path.as_str()) {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': ui_plugin path '{}' is referenced more than once",
                    self.name, ui_plugin.path
                )));
            }
        }

        self.validate_prompt_fragments()?;
        crate::site_pack::validate_site_packs(&self.name, &self.site_packs)?;

        if !self.active_proxy_plugins.is_empty() && self.affects_sessions == Some(false) {
            return Err(ExtensionError::Validation(
                "Active Proxy parts require affects_sessions = true".into(),
            ));
        }
        let mut active_ids = HashSet::new();
        let mut active_paths = HashSet::new();
        for part in &self.active_proxy_plugins {
            crate::capability::validate_identifier(&part.id)
                .map_err(|e| ExtensionError::Validation(e.to_string()))?;
            validate_relative_payload_path("active_proxy_plugins manifest", &part.manifest)?;
            if !active_ids.insert(&part.id)
                || !active_paths.insert(part.manifest.to_ascii_lowercase())
            {
                return Err(ExtensionError::Validation(
                    "duplicate Active Proxy ID or manifest path".into(),
                ));
            }
        }

        // `[[project_materializers]]` — IDs are registry keys (lowercase, no
        // dots, unique here) and each executable stays under the Extension root.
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
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': project materializer id '{}' must be lowercase letters, digits, '-' or '_'",
                    self.name, part.id
                )));
            }
            if !materializer_ids.insert(part.id.as_str()) {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': project materializer id '{}' is not unique within the extra",
                    self.name, part.id
                )));
            }
            validate_relative_payload_path(
                &format!("extra '{}': project materializer executable", self.name),
                &part.executable,
            )?;
            if part.protocol_version == 0 {
                return Err(ExtensionError::Validation(format!(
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
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': an option has an empty key",
                    self.name
                )));
            }
            if !option_keys.insert(option.key.as_str()) {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': option key '{}' is not unique within the extra",
                    self.name, option.key
                )));
            }
            if option.option_type == OptionType::Enum {
                if option.enum_values.is_empty() {
                    return Err(ExtensionError::Validation(format!(
                        "extra '{}': option '{}' has type = enum but declares no 'enum' values",
                        self.name, option.key
                    )));
                }
                if let Some(OptionValue::Str(default)) = &option.default {
                    if !option.enum_values.contains(default) {
                        return Err(ExtensionError::Validation(format!(
                            "extra '{}': option '{}' default '{}' is not one of its enum values",
                            self.name, option.key, default
                        )));
                    }
                }
            } else if !option.enum_values.is_empty() {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': option '{}' declares 'enum' values but its type is not enum",
                    self.name, option.key
                )));
            }
            match (option.option_type, &option.schema) {
                (OptionType::Json, _) if option.default.is_some() => {
                    return Err(ExtensionError::Validation(format!(
                        "extra '{}': option '{}' is a json option, which takes no default: \
                         its value comes only from a configuration scope",
                        self.name, option.key
                    )));
                }
                (OptionType::Json, Some(schema)) if !schema.is_object() => {
                    return Err(ExtensionError::Validation(format!(
                        "extra '{}': option '{}' schema is not a JSON Schema object",
                        self.name, option.key
                    )));
                }
                (OptionType::Json, _) | (_, None) => {}
                (_, Some(_)) => {
                    return Err(ExtensionError::Validation(format!(
                        "extra '{}': option '{}' declares a schema but its type is not json",
                        self.name, option.key
                    )));
                }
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
                            return Err(ExtensionError::Validation(format!(
                                "extra '{}': option '{}' default '{raw}' is not a duration: \
                                 {error}",
                                self.name, option.key
                            )));
                        }
                    }
                    Some(other) => {
                        return Err(ExtensionError::Validation(format!(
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
    fn validate_prompt_fragments(&self) -> Result<(), ExtensionError> {
        if self.prompt_fragments.is_empty() {
            return Ok(());
        }
        let fail = |message: String| {
            Err(ExtensionError::Validation(format!(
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
    fn validate_workspace_template(&self) -> Result<(), ExtensionError> {
        match (
            self.has_category(WORKSPACE_TEMPLATE_CATEGORY),
            &self.workspace_template,
        ) {
            (true, None) => Err(ExtensionError::Validation(format!(
                "extra '{}': category '{WORKSPACE_TEMPLATE_CATEGORY}' requires a \
                 [workspace_template] table",
                self.name
            ))),
            (false, Some(_)) => Err(ExtensionError::Validation(format!(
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

    /// The categories and the connector tables travel together:
    ///
    /// - a `saas-connector` Extension must declare `[connector_policy]`, and
    ///   only a `saas-connector` may declare `[connector_policy]` or
    ///   `[[trigger_adapters]]` (the tool tiers are structural, so a connector
    ///   with no policy has no consent boundary, and a policy on anything else
    ///   would never be enforced);
    /// - a `department-preset` Extension is a pure bundle: it must name at
    ///   least one `depends_on` Extension and is exclusive with
    ///   `saas-connector`;
    /// - trigger adapter ids are unique, and each adapter and the policy
    ///   itself validate ([`ConnectorPolicy`], [`TriggerAdapterSpec`]);
    /// - the connector's name and the connector and tool capabilities it
    ///   derives obey the "derived names" rule
    ///   ([`crate::capability_set::validate_derived_names`]).
    fn validate_saas_connector(&self) -> Result<(), ExtensionError> {
        let connector = self.has_category(SAAS_CONNECTOR_CATEGORY);
        let preset = self.has_category(DEPARTMENT_PRESET_CATEGORY);
        if connector && preset {
            return Err(ExtensionError::Validation(format!(
                "extra '{}': categories '{SAAS_CONNECTOR_CATEGORY}' and \
                 '{DEPARTMENT_PRESET_CATEGORY}' are mutually exclusive: a connector carries \
                 its own tool policy, a preset only bundles connectors",
                self.name
            )));
        }
        if preset && self.depends_on.is_empty() {
            return Err(ExtensionError::Validation(format!(
                "extra '{}': category '{DEPARTMENT_PRESET_CATEGORY}' requires a non-empty \
                 depends_on naming the Extensions it enables",
                self.name
            )));
        }
        match (connector, &self.connector_policy) {
            (true, None) => {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': category '{SAAS_CONNECTOR_CATEGORY}' requires a \
                     [connector_policy] table",
                    self.name
                )));
            }
            (false, Some(_)) => {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': [connector_policy] requires categories = \
                     [\"{SAAS_CONNECTOR_CATEGORY}\"]",
                    self.name
                )));
            }
            (true, Some(policy)) => policy.validate(&self.name, &self.options)?,
            (false, None) => {}
        }
        if connector {
            self.validate_connector_credentials()?;
        }
        self.validate_executor_credentials(connector)?;
        if !connector && !self.trigger_adapters.is_empty() {
            return Err(ExtensionError::Validation(format!(
                "extra '{}': [[trigger_adapters]] requires categories = \
                 [\"{SAAS_CONNECTOR_CATEGORY}\"]",
                self.name
            )));
        }
        let mut ids = HashSet::new();
        for adapter in &self.trigger_adapters {
            adapter.validate(&self.name)?;
            if !ids.insert(adapter.id.as_str()) {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': trigger_adapters id '{}' is not unique within the extra",
                    self.name, adapter.id
                )));
            }
        }
        // The names its connector and tool capabilities derive, checked last
        // because the derivation reads the tools, rules and adapters the
        // checks above have accepted.
        if self.connector_policy.is_some() {
            crate::capability_set::validate_derived_names(self).map_err(|message| {
                ExtensionError::Validation(format!(
                    "extra '{}': connector_policy: {message}",
                    self.name
                ))
            })?;
        }
        Ok(())
    }

    /// Operator decision H (`specs/Department-SaaS-Connectors.md` §"Manifest
    /// Validation Rules"): every credential of a `saas-connector` names the
    /// vault service it is sealed under, and both that service and the
    /// credential name are placeholder components, because the session
    /// receives `ah_broker_ref:<service>:<name>` and the broker binds the
    /// vault entry `(name, service)`. Without a declared service nothing could
    /// say which vault entry a placeholder names. The service's own format is
    /// checked with every credential in `validate`; here only its presence
    /// and the name's format.
    fn validate_connector_credentials(&self) -> Result<(), ExtensionError> {
        for credential in self.credentials.iter().chain(&self.executor_credentials) {
            if credential.service.is_none() {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': credential '{}' of a '{SAAS_CONNECTOR_CATEGORY}' must declare \
                     `service`, the vault service it is sealed under (`ah credentials add \
                     --service <service> --credential {}`) and its broker placeholder names",
                    self.name, credential.name, credential.name
                )));
            }
            if !is_valid_broker_ref_component(&credential.name) {
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': credential name '{}' of a '{SAAS_CONNECTOR_CATEGORY}' is not a \
                     broker placeholder component: 1 to {MAX_BROKER_REF_COMPONENT_LEN} ASCII \
                     letters, digits, '_' or '-'",
                    self.name, credential.name
                )));
            }
        }
        Ok(())
    }

    /// The write-scopes decision (option (b), 2026-11-19;
    /// `specs/Department-SaaS-Connectors.md` § "Manifest Validation Rules",
    /// `[[executor_credentials]]`): only a `saas-connector` with at least one
    /// write-gated tool declares executor credentials, since only the executor
    /// of an approved write-gated call ever binds one. Their names, services,
    /// placeholder components and `env` targets are checked with every
    /// credential in [`Self::validate`] and
    /// [`Self::validate_connector_credentials`].
    fn validate_executor_credentials(&self, connector: bool) -> Result<(), ExtensionError> {
        let Some(first) = self.executor_credentials.first() else {
            return Ok(());
        };
        if !connector {
            return Err(ExtensionError::Validation(format!(
                "extra '{}': [[executor_credentials]] ('{}') requires categories = \
                 [\"{SAAS_CONNECTOR_CATEGORY}\"]: only a connector's approved calls use one",
                self.name, first.name
            )));
        }
        let write_gated = self
            .connector_policy
            .as_ref()
            .is_some_and(|policy| !policy.write_gated_tools.is_empty());
        if !write_gated {
            return Err(ExtensionError::Validation(format!(
                "extra '{}': executor credential '{}' needs at least one write_gated_tools rule: \
                 only the executor of an approved write-gated call binds it",
                self.name, first.name
            )));
        }
        Ok(())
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
    ) -> Result<WorkspaceTemplateSpec, ExtensionError> {
        let template = self.workspace_template.as_ref().ok_or_else(|| {
            ExtensionError::Validation(format!(
                "extra '{}' declares no [workspace_template]",
                self.name
            ))
        })?;
        for (key, value) in overrides {
            self.validate_option_value(key, value)?;
        }
        let values = self.resolve_options(overrides)?;
        let fail = |message: String| {
            Err(ExtensionError::Validation(format!(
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
    fn validate_practice_fields(&self) -> Result<(), ExtensionError> {
        let unique = |field: &str, values: &[String]| -> Result<(), ExtensionError> {
            let mut seen = HashSet::new();
            for value in values {
                if !seen.insert(value.as_str()) {
                    return Err(ExtensionError::Validation(format!(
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
                return Err(ExtensionError::Validation(format!(
                    "extra '{}': unknown category '{category}' (registered categories: {})",
                    self.name,
                    REGISTERED_CATEGORIES.join(", ")
                )));
            }
        }
        for slot in &self.provides {
            if crate::slots::slot(slot).is_none() {
                return Err(ExtensionError::Validation(format!(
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
                    ExtensionError::Validation(format!(
                        "extra '{}': {field} entry '{name}' is not an Extension name: {error}",
                        self.name
                    ))
                })?;
                if name == &self.name {
                    return Err(ExtensionError::Validation(format!(
                        "extra '{}': {field} names the Extension itself",
                        self.name
                    )));
                }
            }
        }
        if let Some(both) = self.depends_on.iter().find(|name| self.conflicts.contains(name)) {
            return Err(ExtensionError::Validation(format!(
                "extra '{}': '{both}' is in both depends_on and conflicts",
                self.name
            )));
        }
        Ok(())
    }
}

/// Interpolate `${options.<key>}` references in `template` against a resolved
/// option-value map (see [`ExtensionManifest::resolve_options`]).
///
/// A reference to a key absent from `values` (undeclared, or a declared but
/// unset non-required option with no default) is a reported error rather than a
/// silent empty substitution. Used by the EX2 translator seam so an option
/// value reaches the materialized skill / MCP-server artifact.
pub fn interpolate_options(
    template: &str,
    values: &BTreeMap<String, String>,
) -> Result<String, ExtensionError> {
    const MARKER: &str = "${options.";
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(pos) = rest.find(MARKER) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + MARKER.len()..];
        let end = after.find('}').ok_or_else(|| {
            ExtensionError::Validation(format!(
                "unterminated '${{options.…}}' reference in '{template}'"
            ))
        })?;
        let key = &after[..end];
        let value = values.get(key).ok_or_else(|| {
            ExtensionError::Validation(format!(
                "reference to unknown or unset option '{key}' in '{template}'"
            ))
        })?;
        out.push_str(value);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// A blake3-derived version identity for provenance, combining an Extension's
/// `name`, `version`, and content hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionIdentity {
    /// Extension name.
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

/// A parsed, validated Extension: the typed [`ExtensionManifest`] plus a content
/// address and version identity for provenance.
#[derive(Clone, Debug)]
pub struct Extension {
    /// The parsed manifest (the typed model).
    pub manifest: ExtensionManifest,
    content_address: String,
    raw_manifest: String,
    active_proxy_inspection: Vec<ah_domain_types::active_proxy::ActiveProxyInspection>,
    /// Each UI plugin's intent-form requests, by its `path`, captured from its
    /// `ah-plugin.json` (`crate::intent_requests`).
    ui_plugin_intents:
        std::collections::BTreeMap<String, Vec<crate::capability::CapabilityRequest>>,
    /// Each UI plugin's `ah-plugin.json` `id`, by its `path`: the id the
    /// plugin host runs it under.
    ui_plugin_ids: std::collections::BTreeMap<String, String>,
}

impl Extension {
    pub(crate) fn from_captured(
        manifest: ExtensionManifest,
        raw_manifest: String,
        content_address: String,
        active_proxy_inspection: Vec<ah_domain_types::active_proxy::ActiveProxyInspection>,
        ui_plugin_intents: std::collections::BTreeMap<
            String,
            Vec<crate::capability::CapabilityRequest>,
        >,
        ui_plugin_ids: std::collections::BTreeMap<String, String>,
    ) -> Self {
        Self {
            manifest,
            raw_manifest,
            content_address,
            active_proxy_inspection,
            ui_plugin_intents,
            ui_plugin_ids,
        }
    }

    /// Each UI plugin's `ah-plugin.json` `id`, keyed by the plugin's `path`
    /// (its part id); empty for a manifest-only parse.
    pub fn ui_plugin_ids(&self) -> &std::collections::BTreeMap<String, String> {
        &self.ui_plugin_ids
    }

    /// The intent-form requests the UI plugin at `path` declares in its
    /// `ah-plugin.json` (`specs/Intents.md` § Capabilities); empty for a
    /// manifest-only parse.
    pub fn ui_plugin_intent_requests(&self, path: &str) -> &[crate::capability::CapabilityRequest] {
        self.ui_plugin_intents.get(path).map(Vec::as_slice).unwrap_or_default()
    }

    /// Parse an Extension from a manifest TOML string (no payload). The content
    /// address is computed over the manifest bytes only; use [`load_extension`]
    /// when payload files should be folded into the address.
    ///
    /// Follows the parse-then-`validate()` two-step of the recipe schema.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(toml_str: &str) -> Result<Self, ExtensionError> {
        let manifest: ExtensionManifest = toml::from_str(toml_str)?;
        manifest.validate()?;
        let content_address = compute_content_address(toml_str, []);
        Ok(Extension {
            manifest,
            content_address,
            raw_manifest: toml_str.to_string(),
            active_proxy_inspection: Vec::new(),
            ui_plugin_intents: std::collections::BTreeMap::new(),
            ui_plugin_ids: std::collections::BTreeMap::new(),
        })
    }

    /// The Extension's name.
    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    /// The Extension's declared version.
    pub fn version(&self) -> &str {
        &self.manifest.version
    }

    /// The blake3 hex content address over the manifest (and payload, when the
    /// Extension was produced by [`load_extension`]).
    pub fn content_address(&self) -> &str {
        &self.content_address
    }

    /// The raw manifest text this Extension was parsed from.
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

    /// Whether this Extension is security-critical / privileged for the monotonic
    /// policy floor — see [`ExtensionManifest::is_privileged`].
    pub fn is_privileged(&self) -> bool {
        self.manifest.is_privileged()
    }

    /// The paid-Extension entitlement SKU, if any — see [`ExtensionManifest::paid_sku`].
    /// `None` for a free / skills-only Extension.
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
/// a local directory into the typed [`Extension`] model.
///
/// This is the first-class primitive EX5 `--from` and the EX6 Marketplace
/// download reduce to (fetch to a dir, then add from it). It:
///
/// 1. reads and parses `<dir>/extension.toml`, or `<dir>/extra.toml` when that
///    is the only manifest, refusing a directory with both (parse-then-validate);
/// 2. captures declared skills, readme and complete UI trees through bounded,
///    no-follow handle-relative reads (never executing a plugin);
/// 3. folds the captured bytes and portable executable intent into the address.
pub fn load_extension<P: AsRef<Path>>(dir: P) -> Result<Extension, ExtensionError> {
    crate::payload::PayloadSnapshot::capture(dir.as_ref())
        .map(|snapshot| snapshot.extra().clone())
        .map_err(|error| match error.downcast::<ExtensionError>() {
            Ok(typed) => typed,
            Err(error) => {
                ExtensionError::Validation(format!("invalid Extension payload: {error:#}"))
            }
        })
}

/// [`load_extension`], also answering the payload bytes it captured, keyed by
/// Extension-relative path.
///
/// Prompt assembly reads a fragment file's text from these bytes rather than
/// reopening the file, so the text it assembles is exactly the text the
/// Extension's content address covers (`specs/Enabled-Practices.md`: the system
/// text is a function of the configuration, the Extension set and the asset
/// versions).
pub fn load_extension_payload<P: AsRef<Path>>(
    dir: P,
) -> Result<(Extension, std::collections::BTreeMap<String, Vec<u8>>), ExtensionError> {
    crate::payload::PayloadSnapshot::capture(dir.as_ref())
        .map(|snapshot| (snapshot.extra().clone(), snapshot.files().clone()))
        .map_err(|error| match error.downcast::<ExtensionError>() {
            Ok(typed) => typed,
            Err(error) => {
                ExtensionError::Validation(format!("invalid Extension payload: {error:#}"))
            }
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
fn validate_fragment_reference(
    extension: &str,
    id: &str,
    path: &str,
) -> Result<(), ExtensionError> {
    let field = format!("extra '{extension}': prompt fragment '{id}' path");
    if let Some(asset) = path.strip_prefix("ah-lib://") {
        let traverses = asset.split('/').any(|segment| segment == ".." || segment == ".");
        if asset.is_empty() || asset.starts_with('/') || asset.contains('\\') || traverses {
            return Err(ExtensionError::Validation(format!(
                "{field} = '{path}' must name an ah-lib asset by a relative path without '..'"
            )));
        }
        return Ok(());
    }
    if let Some(virtual_file) = path.strip_prefix("ah-db://") {
        if virtual_file.trim().is_empty() {
            return Err(ExtensionError::Validation(format!(
                "{field} = '{path}' names no virtual file"
            )));
        }
        return Ok(());
    }
    if path.contains("://") {
        return Err(ExtensionError::Validation(format!(
            "{field} = '{path}' uses an unsupported scheme; use a path inside the extension, \
             ah-lib:// or ah-db://"
        )));
    }
    validate_relative_payload_path(&field, path)
}

/// Validate a payload path is a non-empty, recipe-relative path that stays
/// under the Extension root (no absolute paths or `..` traversal, POSIX
/// separators).
fn validate_relative_payload_path(field: &str, value: &str) -> Result<(), ExtensionError> {
    crate::payload::validate_path(value).map_err(|error| ExtensionError::Validation(format!(
        "{field} = '{value}' must stay under the extra root with unambiguous POSIX '/' separators: {error}"
    )))
}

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

    fn parse(text: &str) -> Result<ExtensionManifest, ExtensionError> {
        let manifest: ExtensionManifest = toml::from_str(text)?;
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

#[cfg(test)]
mod connector_policy_tests {
    //! Department SaaS Connector manifest tests
    //! (`specs/Department-SaaS-Connectors.md` §"Extension Manifest Schema").
    //! Pure parse/validate over the spec's own example manifest: no mocks, no
    //! I/O, nothing stubbed.
    use super::*;

    /// The spec's `stripe-finance` example manifest, verbatim in shape, so the
    /// tests track the documented schema.
    const STRIPE: &str = r#"
name = "stripe-finance"
version = "1.0.0"
title = "Stripe Finance & Billing Connector"
description = "Read-only Stripe ledger, subscriptions, MRR/churn telemetry, and write-gated refund/credit-note proposals."
readme = "README.md"
categories = ["saas-connector"]

[[skills]]
path = "skills/stripe-reconciliation.md"

[[mcp_servers]]
name = "stripe"
type = "stdio"
command = "ah-mcp-connector"
args = ["stripe", "--mode", "${options.access_mode}"]

[[credentials]]
name = "stripe-restricted-key"
service = "stripe"
kind = "api_key"
scopes = ["charges:read", "invoices:read", "subscriptions:read", "balance_transactions:read"]
inject_as = { env = "STRIPE_API_KEY" }

[[options]]
key = "access_mode"
type = "enum"
enum = ["read-only", "write-gated"]
default = "write-gated"
label = "Connector access policy mode"

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.stripe.com", "files.stripe.com"]
shield_patterns = ["stripe_live_key", "iban", "routing_number", "crm_contact_pii"]
read_only_tools = [
  { tool = "stripe.balance.get", capability = "payments.read" },
  { tool = "stripe.balance_transactions.list", capability = "payments.read" },
  { tool = "stripe.customers.get", capability = "payments.read" },
  { tool = "stripe.invoices.list", capability = "payments.read" },
  { tool = "stripe.invoices.get", capability = "payments.read" },
  { tool = "stripe.subscriptions.list", capability = "payments.read" },
  { tool = "stripe.disputes.list", capability = "payments.read" },
  { tool = "stripe.events.list", capability = "payments.read" },
]
write_gated_tools = [
  { tool = "stripe.refunds.create", capability = "payments.refund", amount_field = "$.amount_usd", artifact_dir = "departments/finance/outbox/refunds" },
  { tool = "stripe.credit_notes.create", capability = "billing.credit_note.issue", amount_field = "$.amount_usd", artifact_dir = "departments/finance/outbox/credit-notes" },
  { tool = "stripe.disputes.submit_evidence", capability = "disputes.evidence.submit", artifact_dir = "departments/finance/outbox/disputes" },
]
forbidden_tools = [
  "stripe.payouts.create",
  "stripe.transfers.create",
  "stripe.accounts.delete",
]

[[trigger_adapters]]
id = "stripe-webhook"
source = "http-webhook"
capability = "payments.read"
signature_header = "Stripe-Signature"
signature_scheme = "stripe-v1-hmac-sha256"
events = [
  "invoice.payment_failed",
  "charge.dispute.created",
  "customer.subscription.deleted",
  "radar.early_fraud_warning.created",
]
default_workflow = "finance-dispute-and-dunning-triage"

[requires]
mcp = true
skills = true
credentials = true
"#;

    /// A minimal read-only treasury connector: `forbidden_tools = ["*"]` as the
    /// spec's `mercury-brex-treasury` row declares.
    const TREASURY: &str = r#"
name = "mercury-brex-treasury"
version = "1.0.0"
description = "Read-only treasury connector."
categories = ["saas-connector"]

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.mercury.com"]
read_only_tools = [
  { tool = "mercury.accounts.list", capability = "treasury.read" },
  { tool = "mercury.transactions.list", capability = "treasury.read" },
]
forbidden_tools = ["*"]
"#;

    fn parse(text: &str) -> Result<ExtensionManifest, ExtensionError> {
        let manifest: ExtensionManifest = toml::from_str(text)?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// `STRIPE` with `from` replaced by `to`, asserting the replacement
    /// matched so a stale edit cannot turn a negative test vacuous.
    fn stripe_with(from: &str, to: &str) -> String {
        assert!(STRIPE.contains(from), "fixture lost {from:?}");
        STRIPE.replacen(from, to, 1)
    }

    fn rejection(text: &str) -> String {
        match parse(text) {
            Ok(_) => panic!("expected a rejection for:\n{text}"),
            Err(error) => error.to_string(),
        }
    }

    /// `CredentialKind::as_str` is the serde (manifest) spelling of every
    /// kind. `Credential::add_command` prints it as `--kind`, where the
    /// `ah workspace init --with` hint used to print the serde value, so this
    /// pins the hint's text to what it was before the generator moved here.
    #[test]
    fn credential_kind_as_str_is_its_manifest_spelling() {
        for kind in [
            CredentialKind::ApiKey,
            CredentialKind::OauthSubscription,
            CredentialKind::BearerToken,
        ] {
            assert_eq!(
                serde_json::to_value(kind).expect("serializes"),
                serde_json::Value::String(kind.as_str().to_string()),
                "{kind:?}"
            );
        }
    }

    /// Operator decision H: a connector credential names its vault service,
    /// which is the `<svc>` of its broker placeholder, so a connector
    /// credential without one is refused naming the credential; the service
    /// and (for a connector) the credential name obey the placeholder
    /// component rule; and a non-connector may omit `service`.
    #[test]
    fn a_connector_credential_must_declare_its_vault_service() {
        let manifest = parse(STRIPE).expect("the spec's example declares its service");
        assert_eq!(manifest.credentials[0].service.as_deref(), Some("stripe"));

        let missing = rejection(&stripe_with("service = \"stripe\"\n", ""));
        assert!(
            missing.contains("credential 'stripe-restricted-key'")
                && missing.contains("must declare `service`"),
            "{missing}"
        );

        for bad in ["", "stripe.com", "str ipe", "a:b", &"s".repeat(65)] {
            let error = rejection(&stripe_with(
                "service = \"stripe\"",
                &format!("service = {bad:?}"),
            ));
            assert!(
                error.contains("is not a vault service name"),
                "{bad:?}: {error}"
            );
        }
        assert!(
            parse(&stripe_with(
                "service = \"stripe\"",
                &format!("service = {:?}", "s".repeat(64))
            ))
            .is_ok()
        );

        let dotted_name = rejection(&stripe_with(
            "name = \"stripe-restricted-key\"",
            "name = \"stripe.restricted-key\"",
        ));
        assert!(
            dotted_name.contains("is not a broker placeholder component"),
            "{dotted_name}"
        );

        // Outside a connector the field is optional, and validated when given.
        let plain = r#"
name = "figma-wireframing"
version = "1.0.0"
description = "Figma."

[[credentials]]
name = "figma.pat"
kind = "bearer_token"
inject_as = { env = "FIGMA_API_KEY" }
"#;
        assert_eq!(
            parse(plain).expect("no service outside a connector").credentials[0].service,
            None
        );
        let with_service = plain.replace("kind = ", "service = \"figma\"\nkind = ");
        assert_eq!(
            parse(&with_service).expect("a declared service").credentials[0]
                .service
                .as_deref(),
            Some("figma")
        );
        let bad_service = plain.replace("kind = ", "service = \"fig ma\"\nkind = ");
        assert!(rejection(&bad_service).contains("is not a vault service name"));
    }

    /// The write-scopes decision (option (b), 2026-11-19): a connector with
    /// write-gated tools may declare `[[executor_credentials]]`, which share
    /// the name space of its `[[credentials]]` but may inject into the session
    /// credential's own variable; each declares a service, injects into an
    /// environment variable, and appears only on a connector that has a
    /// write-gated tool. A rule may declare `idempotent = true`.
    #[test]
    fn executor_credentials_are_a_write_gated_connectors_own() {
        const WRITE: &str = r#"
[[executor_credentials]]
name = "stripe-write-key"
service = "stripe"
kind = "api_key"
scopes = ["refunds:write"]
inject_as = { env = "STRIPE_API_KEY" }
"#;
        let with = format!("{STRIPE}{WRITE}");
        let manifest = parse(&with).expect("an executor credential in its session twin's variable");
        assert_eq!(manifest.executor_credentials.len(), 1);
        assert_eq!(
            manifest.credentials.len(),
            1,
            "the session's credentials are unchanged"
        );
        assert_eq!(
            manifest.executor_credentials[0].service.as_deref(),
            Some("stripe")
        );
        assert!(manifest.is_privileged());

        let same_name = format!(
            "{STRIPE}{}",
            WRITE.replace("stripe-write-key", "stripe-restricted-key")
        );
        assert!(
            rejection(&same_name).contains("is not unique within the extra"),
            "a vault entry is the session's or the executor's, not both"
        );
        let no_service = format!("{STRIPE}{}", WRITE.replace("service = \"stripe\"\n", ""));
        assert!(rejection(&no_service).contains("must declare `service`"));
        let file = format!(
            "{STRIPE}{}",
            WRITE.replace(
                "{ env = \"STRIPE_API_KEY\" }",
                "{ file = \".config/stripe\" }"
            )
        );
        assert!(
            rejection(&file).contains("must inject as an environment variable"),
            "{}",
            rejection(&file)
        );
        let twice = format!(
            "{STRIPE}{WRITE}{}",
            WRITE.replace("stripe-write-key", "stripe-write-key-2")
        );
        assert!(rejection(&twice).contains("inject into the same target"));

        // Only a connector with a write-gated tool: a read-only connector's
        // approved call never happens, and nothing else is ever executed.
        let read_only = with.replacen("write_gated_tools = [", "write_gated_tools_unused = [", 1);
        let start = read_only.find("write_gated_tools_unused").unwrap();
        let end = start + read_only[start..].find("]\n").unwrap() + 2;
        let read_only = format!("{}{}", &read_only[..start], &read_only[end..]);
        assert!(
            rejection(&read_only).contains("needs at least one write_gated_tools rule"),
            "{}",
            rejection(&read_only)
        );
        let plain = r#"
name = "figma-wireframing"
version = "1.0.0"
description = "Figma."

[[executor_credentials]]
name = "figma-pat"
service = "figma"
kind = "bearer_token"
inject_as = { env = "FIGMA_API_KEY" }
"#;
        assert!(rejection(plain).contains("requires categories"));

        // `idempotent` on a rule, false by default.
        let idempotent = stripe_with(
            "artifact_dir = \"departments/finance/outbox/disputes\" }",
            "artifact_dir = \"departments/finance/outbox/disputes\", idempotent = true }",
        );
        let policy = parse(&idempotent).unwrap().connector_policy.unwrap();
        assert!(!policy.write_gated_tools[0].idempotent);
        assert!(policy.write_gated_tools[2].idempotent);
    }

    /// Department SaaS Connectors M4/M5 (approved execution): only the
    /// approved-call executor sets `AH_CONNECTOR_APPROVED_CALL`, so no
    /// manifest may give it to a server, as a declared variable or as a
    /// credential's target, the session's or the executor's.
    #[test]
    fn no_manifest_sets_the_approved_call_variable() {
        let var = crate::approved_call::APPROVED_CALL_ENV;
        let server_env = stripe_with(
            "args = [\"stripe\", \"--mode\", \"${options.access_mode}\"]",
            &format!(
                "args = [\"stripe\", \"--mode\", \"${{options.access_mode}}\"]\nenv = {{ {var} = \"prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B\" }}"
            ),
        );
        assert!(
            rejection(&server_env).contains("only the approved-call executor sets"),
            "{}",
            rejection(&server_env)
        );
        let credential = stripe_with(
            "inject_as = { env = \"STRIPE_API_KEY\" }",
            &format!("inject_as = {{ env = \"{var}\" }}"),
        );
        assert!(
            rejection(&credential).contains("only the approved-call executor sets"),
            "{}",
            rejection(&credential)
        );
        let executor = format!(
            "{STRIPE}\n[[executor_credentials]]\nname = \"stripe-write-key\"\nservice = \"stripe\"\nkind = \"api_key\"\ninject_as = {{ env = \"{var}\" }}\n"
        );
        assert!(
            rejection(&executor).contains("only the approved-call executor sets"),
            "{}",
            rejection(&executor)
        );
    }

    #[test]
    fn test_connector_policy_manifest_parses_and_rejects_overlapping_tool_tiers() {
        // The spec's example parses, validates and round-trips its tables.
        let manifest = parse(STRIPE).expect("the spec's stripe-finance manifest validates");
        assert!(manifest.has_category(SAAS_CONNECTOR_CATEGORY));
        let policy = manifest.connector_policy.as_ref().expect("[connector_policy] parsed");
        assert_eq!(policy.department, "finance");
        assert_eq!(
            policy.allowed_egress_hosts,
            ["api.stripe.com", "files.stripe.com"]
        );
        assert_eq!(policy.shield_patterns.len(), 4);
        assert_eq!(policy.read_only_tools.len(), 8);
        assert_eq!(policy.forbidden_tools.len(), 3);
        assert_eq!(policy.write_gated_tools.len(), 3);
        assert_eq!(policy.write_gated_tools[0].tool, "stripe.refunds.create");
        assert_eq!(policy.write_gated_tools[0].capability, "payments.refund");
        assert_eq!(
            policy.write_gated_tools[0].approval_category(),
            Some("spend.approve")
        );
        assert_eq!(policy.read_only_tools[0].tool, "stripe.balance.get");
        assert_eq!(policy.read_only_tools[0].capability, "payments.read");
        assert_eq!(policy.read_only_tools[0].artifact_dir, None);
        assert_eq!(
            policy.write_gated_tools[0].amount_field.as_deref(),
            Some("$.amount_usd")
        );
        assert_eq!(policy.write_gated_tools[2].amount_field, None);
        assert_eq!(
            policy.write_gated_tools[0].artifact_dir,
            "departments/finance/outbox/refunds"
        );
        assert_eq!(manifest.trigger_adapters.len(), 1);
        let adapter = &manifest.trigger_adapters[0];
        assert_eq!(adapter.id, "stripe-webhook");
        assert_eq!(adapter.source, "http-webhook");
        assert_eq!(adapter.capability, "payments.read");
        assert_eq!(
            adapter.signature_header.as_deref(),
            Some("Stripe-Signature")
        );
        assert_eq!(
            adapter.signature_scheme.as_deref(),
            Some("stripe-v1-hmac-sha256")
        );
        assert_eq!(adapter.events.len(), 4);
        assert_eq!(
            adapter.default_workflow.as_deref(),
            Some("finance-dispute-and-dunning-triage")
        );
        let reparsed: ExtensionManifest =
            toml::from_str(&toml::to_string(&manifest).expect("serializes")).expect("reparses");
        assert_eq!(reparsed, manifest);
        assert!(
            manifest.is_privileged(),
            "a connector carries credentials and an MCP server"
        );

        // A tool in two tiers is refused, for every pair of tiers.
        let read_and_gated = rejection(&stripe_with(
            "read_only_tools = [\n",
            "read_only_tools = [\n  { tool = \"stripe.refunds.create\", capability = \"payments.read\" },\n",
        ));
        assert!(
            read_and_gated.contains(
                "'stripe.refunds.create' is in both read_only_tools and write_gated_tools"
            ),
            "{read_and_gated}"
        );
        let read_and_forbidden = rejection(&stripe_with(
            "forbidden_tools = [\n",
            "forbidden_tools = [\n  \"stripe.balance.get\",\n",
        ));
        assert!(
            read_and_forbidden
                .contains("'stripe.balance.get' is in both read_only_tools and forbidden_tools"),
            "{read_and_forbidden}"
        );
        let gated_and_forbidden = rejection(&stripe_with(
            "forbidden_tools = [\n",
            "forbidden_tools = [\n  \"stripe.refunds.create\",\n",
        ));
        assert!(
            gated_and_forbidden.contains(
                "'stripe.refunds.create' is in both write_gated_tools and forbidden_tools"
            ),
            "{gated_and_forbidden}"
        );
        // A repeat inside one tier is refused as well.
        let repeated = rejection(&stripe_with(
            "\"stripe.payouts.create\",\n",
            "\"stripe.payouts.create\",\n  \"stripe.payouts.create\",\n",
        ));
        assert!(
            repeated.contains("forbidden_tools lists 'stripe.payouts.create' more than once"),
            "{repeated}"
        );
    }

    #[test]
    fn connector_policy_rejects_unknown_fields_at_every_level() {
        // `deny_unknown_fields` on ConnectorPolicy, WriteGatedToolRule and
        // TriggerAdapterSpec: a typo is an error, not a silently ignored key.
        for (from, to) in [
            (
                "department = \"finance\"\n",
                "department = \"finance\"\nread_write_tools = []\n",
            ),
            (
                "artifact_dir = \"departments/finance/outbox/refunds\"",
                "artifact_dir = \"departments/finance/outbox/refunds\", approver = \"x\"",
            ),
            (
                "source = \"http-webhook\"\n",
                "source = \"http-webhook\"\nsecret = \"x\"\n",
            ),
            // ReadOnlyToolEntry and CapabilityEscalation.
            (
                "{ tool = \"stripe.balance.get\", capability = \"payments.read\" }",
                "{ tool = \"stripe.balance.get\", capability = \"payments.read\", approver = \"x\" }",
            ),
            (
                "artifact_dir = \"departments/finance/outbox/disputes\" }",
                "artifact_dir = \"departments/finance/outbox/disputes\", escalate = [{ field = \"$.a\", in_option = \"o\", capability = \"x.y\", when = \"z\" }] }",
            ),
        ] {
            let error = rejection(&stripe_with(from, to));
            assert!(error.contains("unknown field"), "{error}");
        }
        // Operator decision G (2026-11-15): every connector credential is
        // brokered, so `broker_only` is not a field. A manifest declaring it is
        // refused, not read as an opt-out.
        let error = rejection(&stripe_with(
            "department = \"finance\"\n",
            "department = \"finance\"\nbroker_only = false\n",
        ));
        assert!(
            error.contains("unknown field") && error.contains("broker_only"),
            "{error}"
        );
    }

    #[test]
    fn read_only_treasury_connector_forbids_every_unlisted_tool() {
        let manifest = parse(TREASURY).expect("forbidden_tools = [\"*\"] validates");
        let policy = manifest.connector_policy.unwrap();
        // The catch-all does not overlap the read-only tier it exempts.
        assert_eq!(policy.forbidden_tools, ["*"]);
        assert_eq!(policy.read_only_tools.len(), 2);

        // Forbidding everything leaves nothing to gate.
        let gated = format!(
            "{TREASURY}\n[[connector_policy.write_gated_tools]]\ntool = \"mercury.transfers.create\"\n\
             capability = \"ledger.categorize\"\nartifact_dir = \"departments/finance/outbox/x\"\n"
        );
        // (TOML keeps `[connector_policy]` keys together; the sub-table form is the same table.)
        let error = rejection(&gated);
        assert!(error.contains("write_gated_tools must be empty"), "{error}");

        // "*" is a forbid-all marker only; it is not a tool in the other tiers.
        for tier in [
            "{ tool = \"*\", capability = \"treasury.read\" },\n",
            "{ tool = \"mercury.accounts.list\", capability = \"treasury.read\" },\n  \
             { tool = \"*\", capability = \"treasury.read\" },\n",
        ] {
            let bad = TREASURY.replace(
                "{ tool = \"mercury.accounts.list\", capability = \"treasury.read\" },\n",
                tier,
            );
            assert_ne!(bad, TREASURY);
            let error = rejection(&bad);
            assert!(error.contains("not a tool name"), "{error}");
        }
        // And a repeated "*" is a duplicate.
        let twice = TREASURY.replace(
            "forbidden_tools = [\"*\"]",
            "forbidden_tools = [\"*\", \"*\"]",
        );
        assert!(rejection(&twice).contains("more than once"));
    }

    #[test]
    fn allowed_egress_hosts_must_be_exact_dns_host_names() {
        for good in [
            "api.stripe.com",
            "files.stripe.com",
            "a.b",
            "xn--bcher-kva.example",
            "api-1.example.co.uk",
            &format!("{}.com", "a".repeat(63)),
        ] {
            validate_egress_host(good).unwrap_or_else(|reason| panic!("{good}: {reason}"));
        }
        let overlong_label = format!("{}.com", "a".repeat(64));
        let overlong_name = format!("{}.com", vec!["a".repeat(60); 5].join("."));
        assert!(overlong_name.len() > 253);
        for (bad, needle) in [
            ("", "is empty"),
            ("https://api.stripe.com", "URL scheme"),
            ("api.stripe.com/v1", "path"),
            ("api.stripe.com?x=1", "path or query"),
            ("api.stripe.com#frag", "path or query"),
            ("user@api.stripe.com", "userinfo"),
            ("api.stripe.com:443", "port"),
            ("[::1]", "port or is an IPv6"),
            ("*.stripe.com", "wildcard"),
            ("api.*.com", "wildcard"),
            (".stripe.com", "empty label"),
            ("api.stripe.com.", "empty label"),
            ("api..stripe.com", "empty label"),
            ("localhost", "single label"),
            ("127.0.0.1", "IP address"),
            ("10.0.0.1", "IP address"),
            ("-api.stripe.com", "starting or ending with '-'"),
            ("api-.stripe.com", "starting or ending with '-'"),
            ("API.stripe.com", "lowercase"),
            ("api_x.stripe.com", "lowercase"),
            ("api stripe.com", "lowercase"),
            ("b\u{fc}cher.example", "lowercase"),
            ("${options.host}.example.com", "lowercase"),
            (overlong_label.as_str(), "at most 63"),
            (overlong_name.as_str(), "at most 253"),
        ] {
            let reason = validate_egress_host(bad).expect_err(bad);
            assert!(reason.contains(needle), "{bad:?}: {reason}");
        }

        // The manifest check names the offending entry and rejects an empty or
        // repeated allowlist.
        let error = rejection(&stripe_with("\"files.stripe.com\"", "\"*.stripe.com\""));
        assert!(
            error.contains("allowed_egress_hosts entry '*.stripe.com'"),
            "{error}"
        );
        let error = rejection(&stripe_with(
            "allowed_egress_hosts = [\"api.stripe.com\", \"files.stripe.com\"]",
            "allowed_egress_hosts = []",
        ));
        assert!(error.contains("must list at least one host"), "{error}");
        let error = rejection(&stripe_with("\"files.stripe.com\"", "\"api.stripe.com\""));
        assert!(error.contains("more than once"), "{error}");
    }

    /// A refund rule with `capability` replaced (and its `amount_field`
    /// dropped when `amount` is false).
    fn refund_rule(capability: &str, amount: bool, extra: &str) -> String {
        let amount = if amount {
            "amount_field = \"$.amount_usd\", "
        } else {
            ""
        };
        stripe_with(
            REFUND_RULE,
            &format!(
                "capability = \"{capability}\", {amount}artifact_dir = \"departments/finance/outbox/refunds\"{extra}"
            ),
        )
    }

    const REFUND_RULE: &str = "capability = \"payments.refund\", amount_field = \"$.amount_usd\", artifact_dir = \"departments/finance/outbox/refunds\"";

    /// The removed `approval_category` is refused, naming the capability to
    /// use in its place, and a rule without `capability` is refused.
    #[test]
    fn a_rule_naming_approval_category_is_refused_with_the_capability_to_use() {
        let error = rejection(&stripe_with(
            REFUND_RULE,
            "approval_category = \"spend.approve\", amount_field = \"$.amount_usd\", artifact_dir = \"departments/finance/outbox/refunds\"",
        ));
        assert!(
            error.contains("approval_category is replaced by capability")
                && error.contains("capability = ")
                && error.contains("payments.refund")
                && error.contains("'spend.approve' bundle"),
            "{error}"
        );
        // Both keys at once are refused the same way: approval_category is
        // not an alias.
        let error = rejection(&stripe_with(
            REFUND_RULE,
            &format!("{REFUND_RULE}, approval_category = \"spend.approve\""),
        ));
        assert!(
            error.contains("approval_category is replaced by capability"),
            "{error}"
        );
        // A category that is not a bundle still gets the instruction.
        let error = rejection(&stripe_with(
            REFUND_RULE,
            "approval_category = \"task.create\", artifact_dir = \"departments/finance/outbox/refunds\"",
        ));
        assert!(
            error.contains("approval_category is replaced by capability")
                && error.contains("a registered connector capability"),
            "{error}"
        );
        let error = rejection(&stripe_with(
            REFUND_RULE,
            "amount_field = \"$.amount_usd\", artifact_dir = \"departments/finance/outbox/refunds\"",
        ));
        assert!(error.contains("missing field `capability`"), "{error}");
    }

    /// A bare-string read entry is refused with an error naming the table
    /// form, and a read entry needs its capability.
    #[test]
    fn a_bare_string_read_entry_is_refused_naming_the_table_form() {
        let error = rejection(&stripe_with(
            "{ tool = \"stripe.balance.get\", capability = \"payments.read\" }",
            "\"stripe.balance.get\"",
        ));
        assert!(
            error.contains("read_only_tools entry \"stripe.balance.get\" is a bare tool name")
                && error.contains("{ tool = \"stripe.balance.get\", capability = "),
            "{error}"
        );
        let error = rejection(&stripe_with(
            "{ tool = \"stripe.balance.get\", capability = \"payments.read\" }",
            "{ tool = \"stripe.balance.get\" }",
        ));
        assert!(error.contains("missing field `capability`"), "{error}");
        // An optional artifact_dir is accepted, and must be safe.
        let with_dir = stripe_with(
            "{ tool = \"stripe.balance.get\", capability = \"payments.read\" }",
            "{ tool = \"stripe.balance.get\", capability = \"payments.read\", artifact_dir = \"departments/finance/inbox/stripe/reads\" }",
        );
        let policy = parse(&with_dir).unwrap().connector_policy.unwrap();
        assert_eq!(
            policy.read_only_tools[0].artifact_dir.as_deref(),
            Some("departments/finance/inbox/stripe/reads")
        );
        let error = rejection(&stripe_with(
            "{ tool = \"stripe.balance.get\", capability = \"payments.read\" }",
            "{ tool = \"stripe.balance.get\", capability = \"payments.read\", artifact_dir = \"../x\" }",
        ));
        assert!(
            error.contains("read_only_tools 'stripe.balance.get' artifact_dir"),
            "{error}"
        );
    }

    /// Only a `read` or `local` capability is accepted in `read_only_tools`,
    /// and an unknown name is refused there.
    #[test]
    fn the_read_tier_accepts_only_read_and_local_capabilities() {
        for capability in ["ledger.read", "cms.preview", "contracts.diff"] {
            parse(&stripe_with(
                "{ tool = \"stripe.balance.get\", capability = \"payments.read\" }",
                &format!("{{ tool = \"stripe.balance.get\", capability = \"{capability}\" }}"),
            ))
            .unwrap_or_else(|error| panic!("{capability}: {error}"));
        }
        for (capability, class) in [
            ("payments.refund", "spend"),
            ("cms.draft.create", "draft"),
            ("crm.record.update", "record"),
            ("cms.publish.public", "outward"),
            ("contracts.send", "binding"),
        ] {
            let error = rejection(&stripe_with(
                "{ tool = \"stripe.balance.get\", capability = \"payments.read\" }",
                &format!("{{ tool = \"stripe.balance.get\", capability = \"{capability}\" }}"),
            ));
            assert!(
                error.contains(&format!(
                    "read_only_tools 'stripe.balance.get': capability '{capability}' is of class \
                     '{class}'"
                )) && error.contains("only a read or local capability runs in the session"),
                "{capability}: {error}"
            );
        }
        for unknown in [
            "payments.reads",
            "spend.approve",
            "Payments.read",
            "payments",
        ] {
            let error = rejection(&stripe_with(
                "{ tool = \"stripe.balance.get\", capability = \"payments.read\" }",
                &format!("{{ tool = \"stripe.balance.get\", capability = \"{unknown}\" }}"),
            ));
            assert!(
                error.contains(&format!(
                    "read_only_tools 'stripe.balance.get': capability '{unknown}' is not a \
                     registered connector capability"
                )),
                "{unknown}: {error}"
            );
        }
    }

    /// The write tier: unknown capabilities and `local` ones are refused; a
    /// `read` one needs `idempotent = true` and no `amount_field`.
    #[test]
    fn write_gated_rules_name_a_registered_capability_that_fits_the_tier() {
        let error = rejection(&refund_rule("payments.refunds", true, ""));
        assert!(
            error.contains(
                "write_gated_tools 'stripe.refunds.create': capability 'payments.refunds' is not \
                 a registered connector capability"
            ),
            "{error}"
        );
        for local in ["cms.preview", "contracts.diff"] {
            let error = rejection(&refund_rule(local, false, ", idempotent = true"));
            assert!(
                error.contains(&format!(
                    "write_gated_tools 'stripe.refunds.create': capability '{local}' is of class \
                     'local'"
                )),
                "{local}: {error}"
            );
        }
        // A read capability in the write tier (a connector whose reads are
        // write-gated) is idempotent and has no amount.
        parse(&refund_rule("ledger.read", false, ", idempotent = true"))
            .expect("a write-gated idempotent read validates");
        let error = rejection(&refund_rule("ledger.read", false, ""));
        assert!(
            error.contains("capability 'ledger.read' is of class 'read'")
                && error.contains("needs idempotent = true"),
            "{error}"
        );
        let error = rejection(&refund_rule("ledger.read", true, ", idempotent = true"));
        assert!(
            error.contains("capability 'ledger.read' is of class 'read'")
                && error.contains("takes no amount_field"),
            "{error}"
        );
        // Every write class is accepted where its amount rule is met.
        for (capability, amount) in [
            ("payments.refund", true),
            ("billing.draft.create", true),
            ("ledger.categorize", false),
            ("cms.draft.create", false),
            ("crm.record.update", false),
            ("disputes.evidence.submit", false),
            ("contracts.send", false),
        ] {
            parse(&refund_rule(capability, amount, ""))
                .unwrap_or_else(|error| panic!("{capability}: {error}"));
        }
    }

    /// `amount_field` is allowed only where the capability takes the amount
    /// limit fields, and required on every rule of such a capability.
    #[test]
    fn amount_field_follows_the_capability_amount_limits() {
        let error = rejection(&refund_rule("payments.refund", false, ""));
        assert!(
            error.contains(
                "write_gated_tools 'stripe.refunds.create': capability 'payments.refund' takes \
                 amount limits, so the rule needs an amount_field"
            ),
            "{error}"
        );
        let error = rejection(&refund_rule("ledger.categorize", true, ""));
        assert!(
            error.contains(
                "write_gated_tools 'stripe.refunds.create': capability 'ledger.categorize' takes \
                 no amount limits, so the rule must not declare an amount_field"
            ),
            "{error}"
        );
        // The rule is per rule: a second rule of the same capability without
        // the amount is refused too.
        let error = rejection(&stripe_with(
            "capability = \"billing.credit_note.issue\", amount_field = \"$.amount_usd\", ",
            "capability = \"payments.refund\", ",
        ));
        assert!(
            error.contains(
                "'stripe.credit_notes.create': capability 'payments.refund' takes amount limits"
            ),
            "{error}"
        );
    }

    /// A Google Docs-like connector whose suggestion rule escalates on the
    /// target folder (the section's example).
    const DOCS: &str = r#"
name = "docs-escalation"
version = "1.0.0"
description = "d"
categories = ["saas-connector"]

[[options]]
key = "legal_folder_ids"
type = "json"
schema = { type = "array", items = { type = "string" } }

[[options]]
key = "folder_label"
type = "string"

[[options]]
key = "folder_map"
type = "json"
schema = { type = "object" }

[connector_policy]
department = "legal"
allowed_egress_hosts = ["docs.googleapis.com"]
read_only_tools = [
  { tool = "gdocs.documents.markdown", capability = "docs.read" },
]
write_gated_tools = [
  { tool = "gdocs.suggestions.create", capability = "docs.suggest", artifact_dir = "departments/legal/outbox/suggestions", escalate = [
    { field = "$.folder_id", in_option = "legal_folder_ids", capability = "docs.suggest.legal" },
  ] },
]
"#;

    const ESCALATION: &str = "{ field = \"$.folder_id\", in_option = \"legal_folder_ids\", capability = \"docs.suggest.legal\" }";

    fn docs_with(from: &str, to: &str) -> String {
        assert!(DOCS.contains(from), "fixture lost {from:?}");
        DOCS.replacen(from, to, 1)
    }

    /// The "derived names" rule: a connector's name is lowercase ASCII
    /// letters, digits and `-`, since its connector segment replaces each `-`
    /// by `_` and a `_` of its own could make two connectors' segments equal.
    #[test]
    fn a_connector_whose_name_is_not_lowercase_letters_digits_and_dashes_is_refused() {
        for bad in ["docs_escalation", "Docs-escalation"] {
            let error = rejection(&docs_with(
                "name = \"docs-escalation\"",
                &format!("name = \"{bad}\""),
            ));
            assert!(
                error.contains(&format!("extra '{bad}'"))
                    && error.contains(&format!("connector name '{bad}'"))
                    && error.contains("lowercase ASCII letters, digits and '-'"),
                "{error}"
            );
        }
    }

    /// Two tools of one connector, read or write, never share a tool
    /// segment, so they never share a tool capability.
    #[test]
    fn a_connector_two_of_whose_tools_share_a_tool_segment_is_refused() {
        // Two reads.
        let error = rejection(&docs_with(
            "  { tool = \"gdocs.documents.markdown\", capability = \"docs.read\" },\n",
            "  { tool = \"gdocs.documents.markdown\", capability = \"docs.read\" },\n  \
             { tool = \"gdocs_documents.markdown\", capability = \"docs.read\" },\n",
        ));
        assert!(
            error.contains("extra 'docs-escalation'")
                && error.contains("'gdocs.documents.markdown'")
                && error.contains("'gdocs_documents.markdown'")
                && error.contains("tool segment 'gdocs_documents_markdown'"),
            "{error}"
        );
        // A read and a write, under different capabilities.
        let error = rejection(&docs_with(
            "  { tool = \"gdocs.documents.markdown\", capability = \"docs.read\" },\n",
            "  { tool = \"gdocs.documents.markdown\", capability = \"docs.read\" },\n  \
             { tool = \"gdocs.suggestions_create\", capability = \"docs.read\" },\n",
        ));
        assert!(
            error.contains("'gdocs.suggestions_create'")
                && error.contains("'gdocs.suggestions.create'")
                && error.contains("tool segment 'gdocs_suggestions_create'"),
            "{error}"
        );
    }

    /// A derived connector or tool capability keeps every part of the
    /// registry's naming rule but the length: lowercase ASCII letters, digits
    /// and `_` per segment, and no segment `approve`.
    #[test]
    fn a_connector_whose_derived_capability_breaks_the_naming_rule_is_refused() {
        for (tool, derived) in [
            (
                "gdocs.Documents.markdown",
                "docs.read.docs_escalation.gdocs_Documents_markdown",
            ),
            (
                "gdocs.documents-markdown",
                "docs.read.docs_escalation.gdocs_documents-markdown",
            ),
            ("approve", "docs.read.docs_escalation.approve"),
        ] {
            let error = rejection(&docs_with(
                "tool = \"gdocs.documents.markdown\"",
                &format!("tool = \"{tool}\""),
            ));
            assert!(
                error.contains("extra 'docs-escalation'")
                    && error.contains(&format!("derived capability '{derived}'"))
                    && error.contains("naming rule"),
                "{error}"
            );
        }
    }

    /// A derived name never equals a registered one: a connector named
    /// `legal` with a `docs.suggest` rule would derive `docs.suggest.legal`.
    #[test]
    fn a_connector_whose_derived_capability_equals_a_registered_name_is_refused() {
        let error = rejection(&docs_with("name = \"docs-escalation\"", "name = \"legal\""));
        assert!(
            error.contains("extra 'legal'")
                && error.contains("derived capability 'docs.suggest.legal'")
                && error.contains("equals the registered capability 'docs.suggest.legal'"),
            "{error}"
        );
    }

    /// `escalate`: a restricted field path, a declared json option whose
    /// schema is an array of strings, and a capability that refines the
    /// rule's.
    #[test]
    fn escalate_conditions_can_only_make_a_call_stricter() {
        let manifest = parse(DOCS).expect("the section's escalate example validates");
        let rule = &manifest.connector_policy.as_ref().unwrap().write_gated_tools[0];
        assert_eq!(rule.escalate.len(), 1);
        assert_eq!(rule.escalate[0].field, "$.folder_id");
        assert_eq!(rule.escalate[0].in_option, "legal_folder_ids");
        assert_eq!(rule.escalate[0].capability, "docs.suggest.legal");
        assert_eq!(rule.approval_category(), Some("publication.approve"));
        let reparsed: ExtensionManifest =
            toml::from_str(&toml::to_string(&manifest).expect("serializes")).expect("reparses");
        assert_eq!(reparsed, manifest);

        for bad in ["folder_id", "$.folders[0]", "$..folder_id", "$.*"] {
            let error = rejection(&docs_with("\"$.folder_id\"", &format!("\"{bad}\"")));
            assert!(
                error.contains(&format!(
                    "write_gated_tools 'gdocs.suggestions.create': escalate field '{bad}' is not a \
                     field path"
                )),
                "{bad}: {error}"
            );
        }
        // A capability that does not refine the rule's would let a condition
        // loosen or sideline the call: refused, as is the reverse direction.
        for (capability, why) in [
            ("docs.read", "does not refine 'docs.suggest'"),
            ("contracts.send", "does not refine 'docs.suggest'"),
            ("docs.suggest", "does not refine 'docs.suggest'"),
            (
                "docs.suggest.lega",
                "is not a registered connector capability",
            ),
        ] {
            let error = rejection(&docs_with(
                "capability = \"docs.suggest.legal\"",
                &format!("capability = \"{capability}\""),
            ));
            assert!(
                error.contains(&format!("escalate capability '{capability}' {why}")),
                "{capability}: {error}"
            );
        }
        let reversed = docs_with(
            "capability = \"docs.suggest\", artifact_dir",
            "capability = \"docs.suggest.legal\", artifact_dir",
        )
        .replacen(
            "capability = \"docs.suggest.legal\" }",
            "capability = \"docs.suggest\" }",
            1,
        );
        let error = rejection(&reversed);
        assert!(
            error.contains(
                "escalate capability 'docs.suggest' does not refine 'docs.suggest.legal'"
            ),
            "{error}"
        );
        // The option must be declared, of type json, with an array-of-strings
        // schema.
        for (option, why) in [
            ("legal_folders", "is not a declared option"),
            (
                "folder_label",
                "is not a json option whose schema is an array of strings",
            ),
            (
                "folder_map",
                "is not a json option whose schema is an array of strings",
            ),
        ] {
            let error = rejection(&docs_with(
                "in_option = \"legal_folder_ids\"",
                &format!("in_option = \"{option}\""),
            ));
            assert!(
                error.contains(&format!("escalate in_option '{option}' {why}")),
                "{option}: {error}"
            );
        }
        // A json option without a schema is not known to hold strings.
        let error = rejection(&docs_with(
            "schema = { type = \"array\", items = { type = \"string\" } }\n",
            "",
        ));
        assert!(
            error.contains("is not a json option whose schema is an array of strings"),
            "{error}"
        );
        // Several conditions are kept in order.
        let two = docs_with(
            ESCALATION,
            &format!(
                "{ESCALATION},\n    {}",
                ESCALATION.replace("$.folder_id", "$.parent.folder_id")
            ),
        );
        let policy = parse(&two).unwrap().connector_policy.unwrap();
        let fields: Vec<&str> =
            policy.write_gated_tools[0].escalate.iter().map(|e| e.field.as_str()).collect();
        assert_eq!(fields, ["$.folder_id", "$.parent.folder_id"]);
    }

    /// The minimal `json` option declaration: `schema` only on json, no
    /// default, never resolved for interpolation, not settable from a string.
    #[test]
    fn json_options_are_declared_with_a_schema_and_no_string_form() {
        let manifest = parse(DOCS).unwrap();
        let option = manifest.option("legal_folder_ids").unwrap();
        assert_eq!(option.option_type, OptionType::Json);
        assert_eq!(OptionType::Json.token(), "json");
        assert!(option.is_string_array_json());
        assert!(!manifest.option("folder_map").unwrap().is_string_array_json());
        assert!(!manifest.option("folder_label").unwrap().is_string_array_json());
        let error = rejection(&docs_with(
            "key = \"folder_label\"\ntype = \"string\"\n",
            "key = \"folder_label\"\ntype = \"string\"\nschema = { type = \"string\" }\n",
        ));
        assert!(
            error.contains("declares a schema but its type is not json"),
            "{error}"
        );
        let error = rejection(&docs_with(
            "key = \"folder_map\"\ntype = \"json\"\n",
            "key = \"folder_map\"\ntype = \"json\"\ndefault = \"x\"\n",
        ));
        assert!(
            error.contains("is a json option, which takes no default"),
            "{error}"
        );
        let error = rejection(&docs_with(
            "schema = { type = \"object\" }",
            "schema = \"object\"",
        ));
        assert!(
            error.contains("schema is not a JSON Schema object"),
            "{error}"
        );
        let mut overrides = BTreeMap::new();
        overrides.insert("legal_folder_ids".to_string(), "[\"a\"]".to_string());
        let resolved = manifest.resolve_options(&overrides).unwrap();
        assert!(!resolved.contains_key("legal_folder_ids"), "{resolved:?}");
        let error = manifest
            .validate_option_value("legal_folder_ids", "[\"a\"]")
            .unwrap_err()
            .to_string();
        assert!(error.contains("json option"), "{error}");
    }

    /// Every trigger adapter names a registered capability of class `read`.
    #[test]
    fn trigger_adapters_carry_a_read_capability() {
        let error = rejection(&stripe_with(
            "capability = \"payments.read\"\nsignature_header",
            "signature_header",
        ));
        assert!(error.contains("missing field `capability`"), "{error}");
        for (capability, why) in [
            ("payments.reads", "is not a registered connector capability"),
            ("cms.preview", "is of class 'local'"),
            ("payments.refund", "is of class 'spend'"),
        ] {
            let error = rejection(&stripe_with(
                "capability = \"payments.read\"\nsignature_header",
                &format!("capability = \"{capability}\"\nsignature_header"),
            ));
            assert!(
                error.contains(&format!(
                    "trigger_adapters 'stripe-webhook': capability '{capability}' {why}"
                )),
                "{capability}: {error}"
            );
        }
        let manifest = parse(STRIPE).unwrap();
        assert_eq!(
            manifest.trigger_adapters[0].capability_entry().map(|c| c.name),
            Some("payments.read")
        );
    }

    #[test]
    fn write_gated_rules_need_safe_field_paths_and_directories() {
        // amount_field: the restricted `$.key[.key]` form only.
        parse(&stripe_with("\"$.amount_usd\"", "\"$.invoice.total_usd\""))
            .expect("nested key path");
        for bad in [
            "amount_usd",
            "$",
            "$.",
            "$..amount",
            "$.items[0].amount",
            "$.*",
            "$.a-b",
            "$.amount_usd ",
        ] {
            let error = rejection(&stripe_with("\"$.amount_usd\"", &format!("\"{bad}\"")));
            assert!(error.contains("not a field path"), "{bad:?}: {error}");
        }
        // artifact_dir: workspace-relative and contained.
        for bad in [
            "/etc/proposals",
            "../outside",
            "departments/../../x",
            "departments//x",
            "",
        ] {
            let error = rejection(&stripe_with(
                "\"departments/finance/outbox/refunds\"",
                &format!("\"{bad}\""),
            ));
            assert!(error.contains("artifact_dir"), "{bad:?}: {error}");
        }
        // Tool names are dotted identifiers.
        for bad in [
            "",
            "stripe..create",
            ".stripe",
            "stripe.refunds.",
            "stripe refunds",
            "stripe.refunds.*",
        ] {
            let error = rejection(&stripe_with(
                "\"stripe.payouts.create\"",
                &format!("\"{bad}\""),
            ));
            assert!(error.contains("not a tool name"), "{bad:?}: {error}");
        }
    }

    #[test]
    fn category_and_tables_travel_together() {
        // A connector without a policy has no consent boundary.
        let error = rejection(
            "name = \"x-connector\"\nversion = \"1.0.0\"\ndescription = \"d\"\ncategories = [\"saas-connector\"]\n",
        );
        assert!(
            error.contains("requires a [connector_policy] table"),
            "{error}"
        );
        // A policy, or trigger adapters, on a non-connector are never enforced.
        let without_category = stripe_with("categories = [\"saas-connector\"]\n", "");
        assert!(rejection(&without_category).contains("[connector_policy] requires categories"));
        let adapters_only = "name = \"x\"\nversion = \"1.0.0\"\ndescription = \"d\"\n\
             [[trigger_adapters]]\nid = \"a\"\nsource = \"poll\"\ncapability = \"payments.read\"\n";
        assert!(rejection(adapters_only).contains("[[trigger_adapters]] requires categories"));
        // A department preset only bundles: it needs depends_on, and is not a connector.
        let preset = "name = \"finance-suite\"\nversion = \"1.0.0\"\ndescription = \"d\"\n\
             categories = [\"department-preset\"]\ndepends_on = [\"stripe-finance\", \"accounting-operations\"]\n";
        let manifest = parse(preset).expect("a preset validates");
        assert!(manifest.has_category(DEPARTMENT_PRESET_CATEGORY));
        assert!(!manifest.is_privileged());
        let empty = preset.replace(
            "depends_on = [\"stripe-finance\", \"accounting-operations\"]\n",
            "",
        );
        assert!(rejection(&empty).contains("requires a non-empty depends_on"));
        let both = preset.replace(
            "[\"department-preset\"]",
            "[\"department-preset\", \"saas-connector\"]",
        );
        assert!(rejection(&both).contains("mutually exclusive"));
        let policy_on_preset = format!(
            "{preset}\n[connector_policy]\ndepartment = \"finance\"\nallowed_egress_hosts = [\"api.stripe.com\"]\n"
        );
        assert!(rejection(&policy_on_preset).contains("[connector_policy] requires categories"));
        // Both categories are registered, and `ah extensions list --category` accepts them.
        assert!(REGISTERED_CATEGORIES.contains(&"saas-connector"));
        assert!(REGISTERED_CATEGORIES.contains(&"department-preset"));
    }

    #[test]
    fn trigger_adapters_are_authenticated_and_unique() {
        // A webhook must say how its deliveries are authenticated.
        let unsigned = stripe_with(
            "signature_header = \"Stripe-Signature\"\nsignature_scheme = \"stripe-v1-hmac-sha256\"\n",
            "",
        );
        assert!(
            rejection(&unsigned).contains("must declare signature_header and signature_scheme")
        );
        // Header and scheme come as a pair, for any source.
        let half = stripe_with("signature_scheme = \"stripe-v1-hmac-sha256\"\n", "");
        assert!(rejection(&half).contains("must be declared together"));
        // A polling adapter needs no signature.
        let polling = stripe_with(
            "signature_header = \"Stripe-Signature\"\nsignature_scheme = \"stripe-v1-hmac-sha256\"\n",
            "",
        )
        .replace("source = \"http-webhook\"", "source = \"poll\"");
        parse(&polling).expect("a polling adapter validates without a signature");
        // Malformed header, scheme, id, event, workflow.
        let bad_header = stripe_with("\"Stripe-Signature\"", "\"Stripe Signature\"");
        assert!(rejection(&bad_header).contains("not an HTTP header name"));
        let bad_scheme = stripe_with("\"stripe-v1-hmac-sha256\"", "\"hmac sha256\"");
        assert!(rejection(&bad_scheme).contains("not a scheme token"));
        let bad_id = stripe_with("id = \"stripe-webhook\"", "id = \"Stripe Webhook\"");
        assert!(rejection(&bad_id).contains("id is not a lowercase slug"));
        let bad_event = stripe_with("\"charge.dispute.created\"", "\"charge dispute\"");
        assert!(rejection(&bad_event).contains("events entry"));
        let repeated_event =
            stripe_with("\"charge.dispute.created\"", "\"invoice.payment_failed\"");
        assert!(
            rejection(&repeated_event)
                .contains("events lists 'invoice.payment_failed' more than once")
        );
        let bad_workflow = stripe_with("finance-dispute-and-dunning-triage", "Finance Triage");
        assert!(rejection(&bad_workflow).contains("default_workflow"));
        // Ids are unique within the Extension.
        let duplicated = format!(
            "{STRIPE}\n[[trigger_adapters]]\nid = \"stripe-webhook\"\nsource = \"poll\"\ncapability = \"payments.read\"\n"
        );
        assert!(
            rejection(&duplicated).contains("trigger_adapters id 'stripe-webhook' is not unique")
        );
    }

    #[test]
    fn department_and_shield_patterns_are_slugs() {
        let error = rejection(&stripe_with(
            "department = \"finance\"",
            "department = \"Finance Dept\"",
        ));
        assert!(
            error.contains("department 'Finance Dept' is not a lowercase slug"),
            "{error}"
        );
        let error = rejection(&stripe_with("\"iban\"", "\"IBAN\""));
        assert!(error.contains("shield_patterns entry 'IBAN'"), "{error}");
        let error = rejection(&stripe_with("\"iban\"", "\"routing_number\""));
        assert!(
            error.contains("shield_patterns lists 'routing_number' more than once"),
            "{error}"
        );
    }
}
