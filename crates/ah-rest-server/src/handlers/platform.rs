// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform capabilities endpoint
//!
//! Returns the platform feature capabilities based on the server configuration.
//! In local/OSS mode (platform.enabled=false), all capabilities are false.

use crate::config::DeploymentMode;
use crate::state::AppState;
use ah_config_types::sharing::{ShareScope, SharingConfig};
use axum::Json;
use axum::extract::State;
use serde::Serialize;

/// Server-driven session-sharing scope policy surfaced to the WebUI Share
/// control (Session-Sharing WS9).
///
/// Mirrors the operator's `sharing.default-scope` / `sharing.max-scope`
/// (`ah_config_types::sharing::SharingConfig`) so the Share menu's scope options
/// and pre-selection are driven by the server rather than an app-supplied
/// default. Scope values are the snake_case `ShareScope` vocabulary
/// (`org_members` / `signed_in` / `anyone_with_link`) matching the WebUI
/// `ShareScope` strings.
///
/// When a config value is unset we fall back to the conservative OSS default
/// (`org_members` for both), keeping *Anyone with the link* an explicit opt-in
/// and leaving behavior unchanged when unconfigured.
#[derive(Debug, Serialize)]
pub struct SharingCapabilities {
    /// The scope pre-selected in the Share menu (`sharing.default-scope`).
    #[serde(rename = "defaultScope")]
    pub default_scope: ShareScope,
    /// The broadest scope the operator permits; menu options are capped here
    /// (`sharing.max-scope`).
    #[serde(rename = "maxScope")]
    pub max_scope: ShareScope,
}

impl SharingCapabilities {
    /// Derive the surfaced policy from the operator's [`SharingConfig`],
    /// applying the conservative `org_members` default when a value is unset.
    fn from_config(config: &SharingConfig) -> Self {
        SharingCapabilities {
            default_scope: config.default_scope.unwrap_or(ShareScope::OrgMembers),
            max_scope: config.max_scope.unwrap_or(ShareScope::OrgMembers),
        }
    }
}

/// Platform capabilities response.
///
/// Tells the WebUI which platform features are available in this deployment.
#[derive(Debug, Serialize)]
pub struct PlatformCapabilitiesResponse {
    /// Deployment mode: "local", "self_hosted", or "hosted"
    pub mode: String,
    /// Whether authentication (login/signup) is available
    pub auth: bool,
    /// Whether billing features are available
    pub billing: bool,
    /// Whether team management is available
    pub teams: bool,
    /// Whether managed executor provisioning is available
    #[serde(rename = "managedExecutors")]
    pub managed_executors: bool,
    /// Whether operator-supplied executor enrollment and task placement is available.
    #[serde(rename = "byoExecutors")]
    pub byo_executors: bool,
    /// Whether the commercial org/people/grants configuration editor is available
    /// (Configuration-System-Reform CFG5). Gates the SolidJS org-fragment editor
    /// (`<PlatformOnly feature="orgAccess">`) and its read/write endpoints. `false`
    /// in local / OSS mode, where the WebUI shows the upgrade stub.
    #[serde(rename = "orgAccess")]
    pub org_access: bool,
    /// Whether server-side PDF conversation export is configured
    #[serde(rename = "pdfExport")]
    pub pdf_export: bool,
    /// The server-driven session-sharing scope policy (Session-Sharing WS9),
    /// mirroring `sharing.default-scope` / `sharing.max-scope`.
    pub sharing: SharingCapabilities,
}

/// GET /api/v1/platform/capabilities
///
/// Returns the platform feature capabilities for the current deployment.
pub async fn get_capabilities(State(state): State<AppState>) -> Json<PlatformCapabilitiesResponse> {
    let config = &state.config;

    if !config.platform.enabled {
        return Json(PlatformCapabilitiesResponse {
            mode: "local".to_string(),
            auth: false,
            billing: false,
            teams: false,
            managed_executors: false,
            byo_executors: false,
            org_access: false,
            pdf_export: state.pdf_renderer.is_some(),
            sharing: SharingCapabilities::from_config(&config.sharing),
        });
    }

    // When platform is enabled, determine mode from deployment configuration
    let mode = match config.deployment_mode {
        DeploymentMode::MultiTenant => "hosted".to_string(),
        DeploymentMode::SingleUser => "self_hosted".to_string(),
    };

    Json(PlatformCapabilitiesResponse {
        mode,
        auth: true,
        billing: config.platform.billing_service_url.is_some(),
        teams: true,
        managed_executors: config.platform.managed_executor_enabled,
        byo_executors: config.platform.byo_executor_enabled,
        // The org/people/grants editor is available whenever platform mode is on
        // (it edits the org/team `org` configuration fragment, which the hosted
        // and self-hosted planes both back).
        org_access: true,
        pdf_export: state.pdf_renderer.is_some(),
        sharing: SharingCapabilities::from_config(&config.sharing),
    })
}
