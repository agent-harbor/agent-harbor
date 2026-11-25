// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure Extra capability wire values. Validation and authority live in ah-extras.

use serde::{Deserialize, Serialize};

/// The closed part registry. A type change is an identity change, not a rename.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum PartType {
    /// A named vault credential.
    Credential,
    /// An MCP server.
    McpServer,
    /// A third-party agent's native plugin.
    AgentNative,
    /// A UI/service plugin.
    UiPlugin,
    /// A response-processing proxy plugin.
    ActiveProxy,
    /// Skills and other non-plugin package payload.
    Payload,
}

impl PartType {
    /// Whether a per-plugin update-policy override applies to this part.
    pub fn is_plugin(self) -> bool {
        matches!(self, Self::AgentNative | Self::UiPlugin | Self::ActiveProxy)
    }
}

/// Registry version 1 capability names. Read and write are unrelated authorities.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum CapabilityName {
    /// Read project-relative subtrees.
    #[serde(rename = "project.files.read")]
    ProjectRead,
    /// Write project-relative subtrees.
    #[serde(rename = "project.files.write")]
    ProjectWrite,
    /// Connect to explicit DNS host/port pairs.
    #[serde(rename = "network.connect")]
    NetworkConnect,
    /// Use named secrets through a broker.
    #[serde(rename = "secret.use")]
    SecretUse,
    /// Execute a verified executable identified by digest.
    #[serde(rename = "process.execute")]
    ProcessExecute,
    /// Read named UI data views.
    #[serde(rename = "ui.view.read")]
    UiViewRead,
    /// Inspect an exact tool argument field.
    #[serde(rename = "response.read.tool_arguments")]
    ToolArgumentsRead,
    /// Rewrite an exact tool argument field.
    #[serde(rename = "response.write.tool_arguments")]
    ToolArgumentsWrite,
    /// Inspect provider text.
    #[serde(rename = "response.read.text")]
    ResponseTextRead,
    /// Rewrite provider text.
    #[serde(rename = "response.write.text")]
    ResponseTextWrite,
    /// Run only this subject's verified packaged entrypoint, never ambient PATH.
    #[serde(rename = "plugin.execute")]
    PackagedCodeExecute,
    /// Admit a provider-neutral logical item kind.
    #[serde(rename = "response.item.read")]
    ItemRead,
    /// Participate in a correction role with exact static applicability.
    #[serde(rename = "response.rule.apply")]
    RuleApply,
    /// Read a pinned, brokered external grammar/catalog.
    #[serde(rename = "catalog.read")]
    CatalogRead,
    /// Read explicitly named plaintext secrets (not implied by secret.use).
    #[serde(rename = "secret.plaintext.read")]
    PlaintextRead,
    /// Request an ambient facility; never implicitly supplied to a child.
    #[serde(rename = "process.ambient")]
    ProcessAmbient,
    /// Maximum child resource consumption.
    #[serde(rename = "plugin.resources")]
    PluginResources,
    /// Run the open-a-page intent forms (`specs/Intents.md` § Open a page),
    /// scoped to one target (`task`, `account-limits`, `shared`, `portal`) per
    /// atom.
    #[serde(rename = "intent.open-page")]
    IntentOpenPage,
    /// Open a session's status-row popup (`specs/Intents.md` § Open a session
    /// popup).
    #[serde(rename = "intent.session.open-popup")]
    IntentSessionOpenPopup,
    /// Switch a session's provider account without confirmation
    /// (`specs/Intents.md` § Switch a session's account).
    #[serde(rename = "intent.account.switch")]
    IntentAccountSwitch,
    /// Prepare an input command in an input box, scoped to one command id per
    /// atom (`specs/Intents.md` § Prepare an input command).
    #[serde(rename = "intent.input-command.prepare")]
    IntentInputCommandPrepare,
}

/// Which sessions an intent capability reaches (`specs/Intents.md` § The
/// first intent forms). `any` covers `viewed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum IntentSessionReach {
    /// Only the session the widget's viewer shows (the session the plugin was
    /// told in `contribution/open`).
    Viewed,
    /// Any session of the tenant the Extension may read.
    Any,
}

/// One structured scope atom, never a glob, shell command, or arbitrary JSON.
///
/// Project paths use portable, case-sensitive `/` components. Absolute paths,
/// dot components, backslashes, device names, and platform-ambiguous characters
/// are rejected instead of being rewritten into a potentially broader grant.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum CapabilityScope {
    /// A project-root-relative subtree, including all descendants.
    ProjectSubtree {
        /// Non-empty portable path; the project root itself is not expressible.
        path: String,
    },
    /// An exact ASCII DNS host and TCP port (no wildcards/IP/URL syntax).
    NetworkEndpoint {
        /// Case-insensitive DNS name, canonicalized to lowercase.
        host: String,
        /// Explicit non-zero TCP port.
        port: u16,
    },
    /// An exact registry identifier, for a secret or UI view.
    Named {
        /// Case-sensitive identifier.
        id: String,
    },
    /// An exact content digest, not a path resolved through PATH.
    ExecutableDigest {
        /// 32-byte hexadecimal digest, canonicalized to lowercase.
        digest: String,
    },
    /// An exact field. Parent pointers do not imply descendant field authority.
    ToolField {
        /// Exact tool name.
        tool: String,
        /// Non-root RFC 6901 pointer, with valid `~0`/`~1` escapes only.
        pointer: String,
    },
    /// Provider text as a whole; does not include credentials or tool arguments.
    // Keep this a struct variant: Serde's internally tagged unit variants ignore
    // additional map keys, even with enum-level deny_unknown_fields.
    ResponseText {},
    /// Own immutable entrypoint authority, bound by the envelope's typed subject.
    PackagedCode {},
    /// Exact provider-neutral kind.
    ItemKind {
        /// Kind admitted for inspection.
        item: crate::active_proxy::ItemKind,
    },
    /// Rule identity, role and exact applicability (empty filter sets mean all).
    Rule {
        /// Stable rule identifier, not its code revision.
        id: String,
        /// Rule authority.
        role: crate::active_proxy::RuleRole,
        /// Static filters.
        applicability: crate::active_proxy::Applicability,
        /// Inspection targets bound to this rule's identity and filters.
        read_set: Vec<crate::active_proxy::ResponseTarget>,
        /// Mutation targets bound to this rule's identity and filters.
        write_set: Vec<crate::active_proxy::ResponseTarget>,
        /// Explicit composition constraints are part of the request maximum.
        composes_after: Vec<String>,
        /// Risk, failure, resource and evidence/executable requirements.
        policy: Box<crate::active_proxy::RulePolicy>,
    },
    /// External catalog identity and exact content digest.
    CatalogDigest {
        /// Trusted catalog identifier.
        id: String,
        /// Blake3 content digest.
        digest: String,
    },
    /// Explicit ambient facility.
    Ambient {
        /// Facility the owner must separately approve and confine.
        facility: crate::active_proxy::AmbientFacility,
    },
    /// The sessions an intent capability reaches.
    IntentSessions {
        /// `viewed` or `any`.
        sessions: IntentSessionReach,
    },
    /// Requested resource/concurrency maximum, not an effective runtime limit.
    ResourceBudget {
        /// Requested ceiling.
        limits: crate::active_proxy::ResourceLimits,
        /// Requested concurrency contract.
        concurrency: crate::active_proxy::Concurrency,
    },
}

/// A version-1 manifest request. Display reasons do not affect authorization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CapabilityRequest {
    /// Exact registered capability.
    pub name: CapabilityName,
    /// Structured scope compatible with that capability.
    pub scope: CapabilityScope,
    /// A part cannot run unless the entire required scope is effective.
    pub required: bool,
    /// Human-facing explanation only, excluded from semantic equality.
    pub reason: String,
}
