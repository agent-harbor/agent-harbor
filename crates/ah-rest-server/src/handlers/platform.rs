// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform capabilities endpoint
//!
//! Returns the platform feature capabilities based on the server configuration.
//! In local/OSS mode (platform.enabled=false), all capabilities are false.

use crate::config::DeploymentMode;
use crate::state::AppState;
use axum::Json;
use axum::extract::State;
use serde::Serialize;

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
    /// Whether server-side PDF conversation export is configured
    #[serde(rename = "pdfExport")]
    pub pdf_export: bool,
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
            pdf_export: state.pdf_renderer.is_some(),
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
        pdf_export: state.pdf_renderer.is_some(),
    })
}
