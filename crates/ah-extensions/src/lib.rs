// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-extras` — the source-format-neutral **Extension** model (EX0 of the
//! Extensions initiative).
//!
//! An *Extension* is a named, versioned bundle a user declares once and reuses
//! across machines, workspaces, and agents. A single Extension can carry skill
//! files, MCP servers, plugins/extensions, and the credentials those pieces
//! require. This crate implements the foundation that EX2 (per-agent
//! translation) and EX3 (layered config) build on:
//!
//! - [`schema`] mirrors the `extension.toml` manifest format defined in
//!   [`specs/Extensions.md`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Extensions.md)
//!   (`name`, `version`, `description`, `[[skills]]`, `[[mcp_servers]]`,
//!   `[[credentials]]`, `[[plugins]]`, `[requires]`). All structs use
//!   `#[serde(deny_unknown_fields)]` so typos surface as errors, and the
//!   credential `kind` is constrained to the registered set via
//!   [`schema::CredentialKind`].
//! - [`Extension`] is the parsed, validated model plus a blake3 content address
//!   and a [`VersionIdentity`] combining `name` + `version` + content hash.
//! - [`load_extension`] is the first-class **add-from-file** primitive: it reads
//!   an `extension.toml` (or a legacy `extra.toml`) *plus its payload* (the
//!   referenced skill files) from a
//!   local directory, validating that referenced payload paths exist. EX5
//!   `--from` and the EX6 Marketplace download both reduce to this.
//! - [`resolve`] turns a list of Extensions into a deduplicated, ordered
//!   *effective Extension set*, reporting conflicts (a clashing MCP server name
//!   or credential injection target) rather than silently merging.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod active_proxy;
pub mod agent_config_pieces;
pub mod approved_call;
pub mod audit;
pub mod builtin;
pub mod capability;
pub mod capability_set;
pub mod connector_capability;
pub mod enablement;
pub mod entitlement;
pub mod floor;
pub mod fragment;
pub mod gate;
pub mod gate_mcp;
pub mod gateway_launch;
pub mod grants;
pub mod handoff;
pub mod install;
pub mod intent_requests;
pub mod manage;
pub mod market;
pub mod options;
pub mod org;
pub mod owned_parts;
pub mod part_requests;
mod payload;
pub mod proposal;
pub mod provenance;
pub mod replacement;
pub mod resolver;
mod revision;
pub mod revocation;
pub mod role;
pub mod runtime_grant_projection;
pub mod schema;
pub mod site_pack;
pub mod site_pack_promotion;
pub mod slots;
pub mod status_bar_widgets;
pub mod store;
pub(crate) mod store_lock;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod trust_root;
pub mod update;
pub mod update_policy;
pub mod version_order;
pub mod with_selection;

pub use ah_org_context;
pub use enablement::{
    DisabledExclusion, EntitlementRefusal, ExtensionFacts, ResolvedEnablement, resolve_enablement,
};
pub use entitlement::{
    EntitlementDecision, EntitlementSource, InMemoryEntitlementSource, enforce_entitlement,
    parse_entitlement_response,
};
pub use fragment::{
    DisabledExtension, ExtensionsFragment, RemovalRemediation, apply_removed_disabled, clear_all,
    clear_disabled, disabled_extensions, effective_enabled_set, enabled_flags, has_enabled_key,
    option_value, remove_enabled,
};
pub use grants::{
    ApprovalStatus, GrantBinding, GrantError, GrantLayer, GrantRole, PartGrant, PartGrantState,
    RepositoryNarrowing, ResolvedPart, RuntimeSupport, TrustedGrants, TrustedScope, resolve_part,
};
pub use install::{
    FileFragmentStore, FragmentDocument, FragmentGeneration, FragmentStore, InstallError,
    InstallOutcome, InstallRequest, JournalRead, LoadedFragment, PendingEntry, PendingInstall,
    RecoveryReport, RegrantRequest, UI_PLUGINS_KEY, UiPluginLink, UnresolvedJournal,
    forget_installed, install_verified_extension, install_verified_extension_with,
    installed_part_envelopes, pending_installs, recover_interrupted_installs, regrant_installed,
    ui_plugin_link,
};
pub use manage::{
    ExtensionCredentialSummary, ExtensionInfoData, ExtensionMcpSummary, ExtensionsScope,
    extension_info, installed_extensions, list_installed,
};
pub use market::{
    PublishedArtifact, PublishedExtension, PublisherDesignation, PublisherIdentity, Registry,
    VerifiedArtifact, VerifiedFetch,
};
pub use options::{WithSelector, parse_with_selector};
pub use org::OrgContext;
pub use part_requests::{PartRequests, derive_part_requests};
pub use provenance::{ExtensionProvenance, InstallSource, TrustClass};
pub use replacement::{
    ContinuityBreak, InstallScope, InstallerRole, ReleaseFacts, Replacement, ReplacementError,
    ReplacementRequest, check_replacement, continuity_breaks,
};
pub use resolver::{EffectiveExtensionSet, ExtensionRef, resolve};
pub use revocation::{Revocation, RevocationList};
pub use role::{
    ResolvedRoleExtensions, ReviewAgent, RoleExtensions, RoleIneligibleExtension, parse_role_with,
    parse_role_without, resolve_role_extensions,
};
pub use runtime_grant_projection::{
    BrokeredUse, CollectingGrantAudit, DenialCause, GrantAuditSink, GrantReceipt, GrantState,
    LayeredGrantState, RuntimeGrant, RuntimeGrantBroker, RuntimeGrantError, RuntimeGrantProjection,
    UseDecision,
};
pub use schema::{
    AH_LIB_INCLUDE_MARKER, ActiveProxyPlugin, AutonomyMode, ConnectorPolicy, Credential,
    CredentialKind, DEPARTMENT_PRESET_CATEGORY, Extension, ExtensionError, ExtensionManifest,
    ExtensionOption, FORBID_ALL_TOOLS, InjectTarget, McpServer, OptionType, OptionValue,
    PROMPT_TIERS, Plugin, Pricing, ProjectMaterializerPart, PromptFragment, PromptFragmentTarget,
    Requires, SAAS_CONNECTOR_CATEGORY, Skill, TemplateDirectorySpec, TemplateRoleSpec,
    TemplateScheduleSpec, TemplateTriggerSpec, TriggerAdapterSpec, UiPlugin, VersionIdentity,
    WORKSPACE_TEMPLATE_CATEGORY, WorkspaceTemplateSpec, WriteGatedToolRule, interpolate_options,
    load_extension, load_extension_payload, validate_egress_host,
};
pub use store::{DirExtensionStore, ExtensionStore, extensions_store_root, extensions_store_roots};
pub use trust_root::{
    BUILTIN_FIRST_PARTY, NeedsTrustDecision, PinOutcome, PublisherTrust, TRUST_ROOT_FILE,
    TrustRoot, TrustRootScope, key_fingerprint, pin_publisher,
};
pub use update::{
    InstalledRecordError, PlannedUpdate, UpdateError, apply_update, installed_revision, plan_update,
};
pub use update_policy::{ExtensionRevision, ReleaseRelation, UpdatePolicy};
pub use with_selection::{
    MAX_WITH_SELECTIONS, WithSelectionError, describe_known_extensions, expand_connector_selection,
    expand_connector_selection_in,
};
