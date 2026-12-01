// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST contract types for the Department Connector catalog:
//! `GET /api/v1/extensions?category=saas-connector` and
//! `GET /api/v1/extensions?category=department-preset`
//! (`specs/REST-Service/API.md` §"Extensions",
//! `specs/Department-SaaS-Connectors.md` §"WebUI Surface", milestone M6).
//!
//! The catalog is a projection of each Extension's manifest: its identity,
//! its `depends_on`, and for a `saas-connector` the `[connector_policy]`
//! summary the WebUI **Department Connectors** tab shows (department, tool
//! tiers, allowed egress hosts) with the access-policy mode its connector
//! server is started in, and the credentials the manifest declares (session
//! and executor) with the `ah credentials add` command that seals each, for
//! the **Configure Credentials** wizard. It reports no credential's state:
//! whether a connector's credentials are sealed, expired or missing is the
//! separate per-Extension credential status
//! (`GET /api/v1/extensions/{name}/credential-status`, operator decision R),
//! whose types are below and which never carries a secret or token. That
//! status covers the credentials of both roles, each tagged with its
//! [`DeclaredCredentialRole`] (the operator's ruling of 2026-11-23 on M4's
//! QuickBooks credential-card question).

use serde::{Deserialize, Serialize};

use crate::org::{ExtensionCatalogSource, WorkspaceTemplateCatalogResponse};

/// One `write_gated_tools` rule of a connector's `[connector_policy]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConnectorWriteGatedToolNode {
    /// The tool name (`stripe.refunds.create`).
    pub tool: String,
    /// The request category whose escalation chain approves a proposal of it
    /// (`spend.approve`, `publication.approve`, `legal.approve`).
    pub approval_category: String,
    /// The argument path carrying the amount checked against spend envelopes
    /// (`$.amount_usd`), when the tool has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_field: Option<String>,
    /// The workspace-relative directory proposal artifacts are written to.
    pub artifact_dir: String,
}

/// The `[connector_policy]` of a `saas-connector` Extension, as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConnectorPolicyNode {
    /// The department the connector serves (`finance`, `legal`, …).
    pub department: String,
    /// The exact hosts its credentials may be sent to.
    pub allowed_egress_hosts: Vec<String>,
    /// The outbound shielding pattern names applied to its data.
    pub shield_patterns: Vec<String>,
    /// Tools that run without interruption.
    pub read_only_tools: Vec<String>,
    /// Tools held as approval proposals.
    pub write_gated_tools: Vec<ConnectorWriteGatedToolNode>,
    /// Tools refused regardless of grants (`*`: every tool not read-only).
    pub forbidden_tools: Vec<String>,
}

/// The access-policy mode (`read-only` or `write-gated`) a connector's
/// `ah-mcp-connector` server is started with: the value of its `--mode`
/// argument.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConnectorAccessModeNode {
    /// The mode a launch uses when no option overrides it: the literal
    /// argument, or the default of the option it references. Absent when it
    /// references an option that declares no default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// The `[[options]]` key the argument references (`access_mode`), when the
    /// mode is selectable; absent when the manifest fixes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
    /// The modes that can be selected: the option's `enum` values, or the one
    /// fixed mode.
    pub values: Vec<String>,
}

/// One credential a connector's manifest declares (`[[credentials]]` or
/// `[[executor_credentials]]`), as written, with the command that seals it.
/// The manifest's facts only: nothing here is read from the vault, and the
/// declaration holds no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConnectorDeclaredCredentialNode {
    /// The credential name (`--credential`).
    pub name: String,
    /// The vault service it is sealed under (`--service`, operator decision
    /// H); absent only outside `saas-connector`s, which always declare one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// `api_key`, `oauth_subscription` or `bearer_token` (`--kind`).
    pub kind: String,
    /// The scopes the manifest declares for it, in manifest order.
    pub scopes: Vec<String>,
    /// The `ah credentials add` command that seals it: the same text the
    /// `ah workspace init --with` setup hint prints. It carries no secret.
    pub add_command: String,
}

/// A `saas-connector` or `department-preset` Extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConnectorCatalogExtension {
    /// The Extension name (`--with <name>`).
    pub name: String,
    /// Display title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Extension version.
    pub version: String,
    /// One-line description.
    pub description: String,
    /// The Extension's categories.
    pub categories: Vec<String>,
    /// Built in or installed.
    pub source: ExtensionCatalogSource,
    /// The Extensions it depends on, in declaration order (a preset's
    /// members).
    pub depends_on: Vec<String>,
    /// The connector policy; present for a `saas-connector`, absent for a
    /// `department-preset`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_policy: Option<ConnectorPolicyNode>,
    /// The access-policy mode of its connector server; absent when no
    /// `ah-mcp-connector` server of the manifest takes a `--mode` argument.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<ConnectorAccessModeNode>,
    /// A connector's session credentials (`[[credentials]]`), in manifest
    /// order; omitted when it declares none, and for a preset.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<ConnectorDeclaredCredentialNode>,
    /// A connector's executor credentials (`[[executor_credentials]]`): the
    /// write-scoped credentials only the server's executor of an approved
    /// call binds, never a session; in manifest order, omitted when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub executor_credentials: Vec<ConnectorDeclaredCredentialNode>,
}

/// `GET /api/v1/extensions?category=saas-connector|department-preset`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConnectorCatalogResponse {
    /// The Extensions of the category, sorted by name (an installed Extension
    /// shadows a built-in of its name).
    pub extensions: Vec<ConnectorCatalogExtension>,
    /// One line per Extension whose manifest could not be read (reported,
    /// never dropped).
    pub problems: Vec<String>,
}

/// The answer of `GET /api/v1/extensions`: with `?category=…` its shape is the
/// requested category's, and without one it is the listing of every offered
/// Extension. Serialized without a tag, so the document is exactly
/// the category's own response; a client knows which category it asked for
/// and reads that type ([`WorkspaceTemplateCatalogResponse`] or
/// [`ConnectorCatalogResponse`]), so this enum is not deserialized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum ExtensionCategoryCatalogResponse {
    /// `category=workspace-template`.
    WorkspaceTemplates(WorkspaceTemplateCatalogResponse),
    /// `category=saas-connector` or `category=department-preset`.
    Connectors(ConnectorCatalogResponse),
    /// No `category`: every offered Extension and its enablement.
    Listing(crate::types::ExtensionsListResponse),
}

// ---------------------------------------------------------------------------
// Credential status: `GET /api/v1/extensions/{name}/credential-status`
// (operator decision R)
// ---------------------------------------------------------------------------

/// Whether the daemon could read its device vault for a credential status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum CredentialVaultState {
    /// The vault was read (or not needed: the Extension declares no
    /// credentials).
    Readable,
    /// No vault is enrolled on the daemon's device: nothing is sealed.
    Absent,
    /// The daemon could not unlock the vault (no or a wrong passphrase, no OS
    /// keystore entry).
    Locked,
    /// A sealed service credential did not open or parse.
    Unreadable,
}

/// Where a declared credential stands in the vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum DeclaredCredentialState {
    /// Exactly one vault service credential carries the declared name.
    Sealed,
    /// None does.
    Missing,
    /// Several do; a launch refuses the ambiguity.
    Ambiguous,
    /// The vault could not be read (see [`CredentialVaultState`]).
    Unknown,
}

/// Who uses a declared credential (`specs/REST-Service/API.md`
/// §"Extensions", the credential status's `role`).
///
/// Added within `/api/v1` as an additive field: a server always sends it,
/// and an entry without it, from a server that predates it, is a session
/// credential ([`Default`]), so a client of this crate reads such an answer
/// unchanged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum DeclaredCredentialRole {
    /// A `[[credentials]]` entry: a launch gives the agent's session its
    /// placeholder.
    #[default]
    Session,
    /// An `[[executor_credentials]]` entry: only the executor of an approved
    /// write-gated call binds it, never a session.
    Executor,
}

/// The secret-free facts of a sealed OAuth bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CredentialOAuthStatus {
    /// When the sealed access token expires, Unix seconds; absent when the
    /// bundle records no expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Whether `expires_at` is at or before the server's clock.
    pub expired: bool,
    /// Whether a refresh token is sealed beside the access token (whether,
    /// never which).
    pub refresh_token_stored: bool,
}

/// One `[[credentials]]` or `[[executor_credentials]]` entry of the manifest
/// and its state in the vault. Carries no secret and nothing derived from
/// one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DeclaredCredentialStatus {
    /// The declared credential name (the vault entry's sealed name).
    pub name: String,
    /// Which table declares it. Always sent; absent from an older server's
    /// answer, which then reads as [`DeclaredCredentialRole::Session`].
    #[serde(default)]
    #[cfg_attr(feature = "utoipa", schema(required = true))]
    pub role: DeclaredCredentialRole,
    /// The declared kind: `api_key`, `oauth_subscription` or `bearer_token`.
    pub kind: String,
    /// Its state in the vault.
    pub state: DeclaredCredentialState,
    /// The vault service of the matched entry; present only when `sealed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// Present when the matched entry is an OAuth bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<CredentialOAuthStatus>,
    /// For a sealed credential of a `saas-connector`: the hosts the egress
    /// broker would release it to (the sealed list intersected with the
    /// manifest's `allowed_egress_hosts`). Empty: released nowhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intersected_hosts: Option<Vec<String>>,
}

/// `GET /api/v1/extensions/{name}/credential-status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionCredentialStatusResponse {
    /// The Extension name.
    pub name: String,
    /// Whether the vault could be read.
    pub vault: CredentialVaultState,
    /// Why the vault is `locked` or `unreadable`; never a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_problem: Option<String>,
    /// Each declared credential: the session credentials, then the
    /// executor credentials, each in manifest order.
    pub credentials: Vec<DeclaredCredentialStatus>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire spelling of the connector catalog: camelCase fields, the
    /// kebab-case source, absent optional fields omitted, and the untagged
    /// category response serializing as the category's own document. No mocks:
    /// the JSON below is the document a client receives.
    #[test]
    fn connector_catalog_wire_shape_round_trips() {
        let wire = serde_json::json!({
            "extensions": [
                {
                    "name": "stripe-finance",
                    "version": "1.0.0",
                    "description": "d",
                    "categories": ["saas-connector"],
                    "source": "built-in",
                    "dependsOn": [],
                    "connectorPolicy": {
                        "department": "finance",
                        "allowedEgressHosts": ["api.stripe.com"],
                        "shieldPatterns": ["iban"],
                        "readOnlyTools": ["stripe.balance.get"],
                        "writeGatedTools": [{
                            "tool": "stripe.refunds.create",
                            "approvalCategory": "spend.approve",
                            "amountField": "$.amount_usd",
                            "artifactDir": "departments/finance/outbox/refunds"
                        }],
                        "forbiddenTools": ["stripe.payouts.create"]
                    },
                    "accessMode": {
                        "default": "write-gated",
                        "option": "access_mode",
                        "values": ["read-only", "write-gated"]
                    },
                    "credentials": [{
                        "name": "stripe-restricted-key",
                        "service": "stripe",
                        "kind": "api_key",
                        "scopes": ["balance:read"],
                        "addCommand": "ah credentials add --service stripe --credential stripe-restricted-key --kind api_key"
                    }],
                    "executorCredentials": [{
                        "name": "stripe-write-key",
                        "service": "stripe",
                        "kind": "api_key",
                        "scopes": ["refunds:write"],
                        "addCommand": "ah credentials add --service stripe --credential stripe-write-key --kind api_key"
                    }]
                },
                {
                    "name": "legal-suite",
                    "title": "Legal",
                    "version": "1.0.0",
                    "description": "d",
                    "categories": ["department-preset"],
                    "source": "installed",
                    "dependsOn": ["docusign-pandadoc-legal"]
                }
            ],
            "problems": ["bad manifest"]
        });
        let parsed: ConnectorCatalogResponse =
            serde_json::from_value(wire.clone()).expect("parses");
        assert_eq!(parsed.extensions[0].source, ExtensionCatalogSource::BuiltIn);
        assert!(parsed.extensions[1].connector_policy.is_none());
        assert!(parsed.extensions[1].access_mode.is_none());
        assert_eq!(
            parsed.extensions[0].executor_credentials[0].name,
            "stripe-write-key"
        );
        assert!(
            parsed.extensions[1].credentials.is_empty()
                && parsed.extensions[1].executor_credentials.is_empty(),
            "absent credential lists read as empty"
        );
        assert_eq!(serde_json::to_value(&parsed).expect("serializes"), wire);
        assert_eq!(
            serde_json::to_value(ExtensionCategoryCatalogResponse::Connectors(parsed))
                .expect("serializes"),
            wire,
            "the category response carries no tag"
        );
    }

    /// The credential status's wire spelling: camelCase fields, kebab-case
    /// states and roles, absent optional fields omitted, `role` always
    /// present. No mocks: the JSON below is the document a client receives.
    #[test]
    fn credential_status_wire_shape_round_trips() {
        let wire = serde_json::json!({
            "name": "google-workspace-docs",
            "vault": "readable",
            "credentials": [
                {
                    "name": "google-workspace-oauth",
                    "role": "session",
                    "kind": "oauth_subscription",
                    "state": "sealed",
                    "service": "google-workspace",
                    "oauth": { "expiresAt": 1_763_380_800u64, "expired": false, "refreshTokenStored": true },
                    "intersectedHosts": ["www.googleapis.com"]
                },
                { "name": "other", "role": "session", "kind": "api_key", "state": "ambiguous" },
                { "name": "other-write", "role": "executor", "kind": "api_key", "state": "missing" }
            ]
        });
        let parsed: ExtensionCredentialStatusResponse =
            serde_json::from_value(wire.clone()).expect("parses");
        assert_eq!(parsed.vault, CredentialVaultState::Readable);
        assert_eq!(
            parsed.credentials[1].state,
            DeclaredCredentialState::Ambiguous
        );
        assert_eq!(parsed.credentials[0].role, DeclaredCredentialRole::Session);
        assert_eq!(parsed.credentials[2].role, DeclaredCredentialRole::Executor);
        assert_eq!(serde_json::to_value(&parsed).expect("serializes"), wire);

        let locked = serde_json::json!({
            "name": "stripe-finance",
            "vault": "locked",
            "vaultProblem": "the vault could not be unlocked",
            "credentials": [
                { "name": "stripe-restricted-key", "role": "session", "kind": "api_key", "state": "unknown" },
                { "name": "stripe-write-key", "role": "executor", "kind": "api_key", "state": "unknown" }
            ]
        });
        let parsed: ExtensionCredentialStatusResponse =
            serde_json::from_value(locked.clone()).expect("parses");
        assert_eq!(serde_json::to_value(&parsed).expect("serializes"), locked);
    }

    /// A server from before `role` (`specs/REST-Service/API.md`
    /// §"Extensions", "Versioning") sends entries without it: they parse,
    /// as session credentials, and are re-serialized with the field.
    #[test]
    fn credential_status_without_role_reads_as_session() {
        let older = serde_json::json!({
            "name": "stripe-finance",
            "vault": "readable",
            "credentials": [{ "name": "stripe-restricted-key", "kind": "api_key", "state": "missing" }]
        });
        let parsed: ExtensionCredentialStatusResponse =
            serde_json::from_value(older).expect("an older server's answer parses");
        assert_eq!(parsed.credentials[0].role, DeclaredCredentialRole::Session);
        assert_eq!(
            serde_json::to_value(&parsed.credentials[0]).expect("serializes")["role"],
            "session"
        );
    }

    /// The catalog types are published in the generated OpenAPI document.
    #[cfg(feature = "utoipa")]
    #[test]
    fn connector_catalog_types_are_in_the_generated_openapi_schema() {
        let schema = crate::openapi_schema();
        let components = schema.components.expect("components");
        for name in [
            "ConnectorCatalogResponse",
            "ConnectorCatalogExtension",
            "ConnectorPolicyNode",
            "ConnectorWriteGatedToolNode",
            "ConnectorAccessModeNode",
            "ConnectorDeclaredCredentialNode",
            "ExtensionCategoryCatalogResponse",
            "ExtensionCredentialStatusResponse",
            "DeclaredCredentialStatus",
            "DeclaredCredentialState",
            "DeclaredCredentialRole",
            "CredentialOAuthStatus",
            "CredentialVaultState",
        ] {
            assert!(
                components.schemas.contains_key(name),
                "{name} missing from the OpenAPI schema"
            );
        }
        // `role` is published, and required: a server always sends it.
        let status = serde_json::to_value(&components.schemas["DeclaredCredentialStatus"])
            .expect("serializes");
        assert!(status.pointer("/properties/role").is_some(), "{status}");
        assert!(
            status["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|field| field == "role")),
            "{status}"
        );
    }
}
