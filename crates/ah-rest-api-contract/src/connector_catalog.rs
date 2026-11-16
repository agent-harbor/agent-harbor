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
//! server is started in. It reports nothing about credentials: whether a
//! connector's credentials are sealed, expired or missing is not part of
//! this listing.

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

/// The answer of `GET /api/v1/extensions?category=…`: its shape is the
/// requested category's. Serialized without a tag, so the document is exactly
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
                    }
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
        assert_eq!(serde_json::to_value(&parsed).expect("serializes"), wire);
        assert_eq!(
            serde_json::to_value(ExtensionCategoryCatalogResponse::Connectors(parsed))
                .expect("serializes"),
            wire,
            "the category response carries no tag"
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
            "ExtensionCategoryCatalogResponse",
        ] {
            assert!(
                components.schemas.contains_key(name),
                "{name} missing from the OpenAPI schema"
            );
        }
    }
}
