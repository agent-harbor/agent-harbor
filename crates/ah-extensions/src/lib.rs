// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-extras` — the source-format-neutral **Extra** model (EX0 of the
//! Extras initiative).
//!
//! An *Extra* is a named, versioned bundle a user declares once and reuses
//! across machines, workspaces, and agents. A single Extra can carry skill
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
//! - [`Extra`] is the parsed, validated model plus a blake3 content address
//!   and a [`VersionIdentity`] combining `name` + `version` + content hash.
//! - [`load_extra`] is the first-class **add-from-file** primitive: it reads
//!   an `extension.toml` (or a legacy `extra.toml`) *plus its payload* (the
//!   referenced skill files) from a
//!   local directory, validating that referenced payload paths exist. EX5
//!   `--from` and the EX6 Marketplace download both reduce to this.
//! - [`resolve`] turns a list of Extras into a deduplicated, ordered
//!   *effective Extra set*, reporting conflicts (a clashing MCP server name
//!   or credential injection target) rather than silently merging.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod active_proxy;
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
pub mod gateway_launch;
pub mod grants;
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
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod update;
pub mod update_policy;
pub mod with_selection;

pub use ah_org_context;
pub use enablement::{
    DisabledExclusion, EntitlementRefusal, ExtensionFacts, ExtraFacts, ResolvedEnablement,
    resolve_enablement,
};
pub use entitlement::{
    EntitlementDecision, EntitlementSource, InMemoryEntitlementSource, enforce_entitlement,
    parse_entitlement_response,
};
pub use fragment::{
    DisabledExtension, DisabledExtra, ExtensionsFragment, ExtrasFragment, RemovalRemediation,
    apply_removed_disabled, clear_all, clear_disabled, disabled_extensions, disabled_extras,
    effective_enabled_set, enabled_flags, has_enabled_key, option_value, remove_enabled,
};
pub use grants::{
    ApprovalStatus, GrantBinding, GrantError, GrantLayer, GrantRole, PartGrant, PartGrantState,
    RepositoryNarrowing, ResolvedPart, RuntimeSupport, TrustedGrants, TrustedScope, resolve_part,
};
pub use install::{
    FileFragmentStore, FragmentDocument, FragmentGeneration, FragmentStore, InstallError,
    InstallOutcome, InstallRequest, JournalRead, LoadedFragment, PendingEntry, PendingInstall,
    RecoveryReport, RegrantRequest, UI_PLUGINS_KEY, UiPluginLink, UnresolvedJournal,
    forget_installed, install_verified_extension, install_verified_extra, installed_part_envelopes,
    pending_installs, recover_interrupted_installs, regrant_installed, ui_plugin_link,
};
pub use manage::{
    ExtensionCredentialSummary, ExtensionInfoData, ExtensionMcpSummary, ExtensionsScope,
    ExtraCredentialSummary, ExtraInfoData, ExtraMcpSummary, ExtrasScope, extension_info,
    extra_info, list_installed, list_installed_extensions,
};
pub use market::{
    PublishedArtifact, PublishedExtension, PublishedExtra, PublisherDesignation, PublisherIdentity,
    Registry, VerifiedArtifact, VerifiedFetch,
};
pub use options::{WithSelector, parse_with_selector};
pub use org::OrgContext;
pub use part_requests::{PartRequests, derive_part_requests};
pub use provenance::{ExtensionProvenance, ExtraProvenance, InstallSource, TrustClass};
pub use resolver::{EffectiveExtensionSet, EffectiveExtraSet, ExtensionRef, ExtraRef, resolve};
pub use revocation::{Revocation, RevocationList};
pub use role::{
    ResolvedRoleExtensions, ResolvedRoleExtras, ReviewAgent, RoleExtensions, RoleExtras,
    RoleIneligibleExtension, RoleIneligibleExtra, parse_role_with, parse_role_without,
    resolve_role_extensions, resolve_role_extras,
};
pub use runtime_grant_projection::{
    BrokeredUse, CollectingGrantAudit, DenialCause, GrantAuditSink, GrantReceipt, GrantState,
    LayeredGrantState, RuntimeGrant, RuntimeGrantBroker, RuntimeGrantError, RuntimeGrantProjection,
    UseDecision,
};
pub use schema::{
    AH_LIB_INCLUDE_MARKER, ActiveProxyPlugin, AutonomyMode, ConnectorPolicy, Credential,
    CredentialKind, DEPARTMENT_PRESET_CATEGORY, Extension, ExtensionError, ExtensionManifest,
    ExtensionOption, Extra, ExtraError, ExtraManifest, ExtraOption, FORBID_ALL_TOOLS, InjectTarget,
    McpServer, OptionType, OptionValue, PROMPT_TIERS, Plugin, Pricing, ProjectMaterializerPart,
    PromptFragment, PromptFragmentTarget, Requires, SAAS_CONNECTOR_CATEGORY, Skill,
    TemplateDirectorySpec, TemplateRoleSpec, TemplateScheduleSpec, TemplateTriggerSpec,
    TriggerAdapterSpec, UiPlugin, VersionIdentity, WORKSPACE_TEMPLATE_CATEGORY,
    WorkspaceTemplateSpec, WriteGatedToolRule, interpolate_options, load_extension,
    load_extension_payload, load_extra, validate_egress_host,
};
pub use store::{
    DirExtensionStore, DirExtraStore, ExtensionStore, ExtraStore, extensions_store_root,
    extensions_store_roots, extras_store_root, extras_store_roots,
};
pub use update::{
    InstalledRecordError, PlannedUpdate, UpdateError, apply_update, installed_revision, plan_update,
};
pub use update_policy::{ExtensionRevision, ExtraRevision, UpdatePolicy};
pub use with_selection::{
    MAX_WITH_SELECTIONS, WithSelectionError, describe_known_extensions, expand_connector_selection,
    expand_connector_selection_in,
};
