// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The connectors this build serves, by the name the binary is started with
//! (`ah-mcp-connector stripe --mode write-gated`).
//!
//! The list is compiled in: a connector is code reviewed with this crate, not
//! something a workspace or manifest can add. It holds the M4 finance
//! connectors, the M5 marketing and CRM connectors and the M6 legal and
//! knowledge connectors ([`crate::connectors`]). A build with the
//! `test-hooks` feature also serves the `fixture` connector of
//! [`crate::test_support`].

use std::sync::Arc;

use crate::handler::{AccessMode, ConnectorHandler};
use crate::http::{HttpClientConfig, HttpConfigError};

/// What a connector is constructed with.
#[derive(Clone, Debug)]
pub struct ConnectorContext {
    /// `--mode`.
    pub mode: AccessMode,
    /// The network configuration for its [`crate::SaasHttpClient`].
    pub http: HttpClientConfig,
}

/// Builds one connector's handler.
pub type Constructor = fn(&ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError>;

/// The production connectors.
const BUILTIN: &[(&str, Constructor)] = &[
    (
        crate::connectors::stripe::CONNECTOR,
        crate::connectors::stripe::build,
    ),
    (
        crate::connectors::quickbooks::CONNECTOR,
        crate::connectors::quickbooks::build,
    ),
    (
        crate::connectors::xero::CONNECTOR,
        crate::connectors::xero::build,
    ),
    (
        crate::connectors::mercury_brex::CONNECTOR,
        crate::connectors::mercury_brex::build,
    ),
    (
        crate::connectors::hubspot::CONNECTOR,
        crate::connectors::hubspot::build,
    ),
    (
        crate::connectors::salesforce::CONNECTOR,
        crate::connectors::salesforce::build,
    ),
    (
        crate::connectors::google_analytics::CONNECTOR,
        crate::connectors::google_analytics::build,
    ),
    (
        crate::connectors::cms_social::CONNECTOR,
        crate::connectors::cms_social::build,
    ),
    (
        crate::connectors::google_workspace::CONNECTOR,
        crate::connectors::google_workspace::build,
    ),
    (
        crate::connectors::notion::CONNECTOR,
        crate::connectors::notion::build,
    ),
    (
        crate::connectors::docusign_pandadoc::CONNECTOR,
        crate::connectors::docusign_pandadoc::build,
    ),
];

fn entries() -> Vec<(&'static str, Constructor)> {
    #[allow(unused_mut)] // only the test-hooks build adds an entry
    let mut entries = BUILTIN.to_vec();
    #[cfg(feature = "test-hooks")]
    entries.push((
        crate::test_support::FIXTURE_CONNECTOR,
        crate::test_support::build_fixture_connector,
    ));
    entries
}

/// The names this build serves, in a stable order.
pub fn connector_names() -> Vec<&'static str> {
    entries().into_iter().map(|(name, _)| name).collect()
}

/// The handler for `name`, or `None` when this build serves no such
/// connector. An error is a connector that exists but cannot be constructed
/// (its HTTP client configuration is unusable).
pub fn build_connector(
    name: &str,
    context: &ConnectorContext,
) -> Result<Option<Arc<dyn ConnectorHandler>>, HttpConfigError> {
    match entries().into_iter().find(|(known, _)| *known == name) {
        Some((_, constructor)) => constructor(context).map(Some),
        None => Ok(None),
    }
}
