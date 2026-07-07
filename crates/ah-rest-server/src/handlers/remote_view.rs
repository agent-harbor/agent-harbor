// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote-view status endpoint (retired global session).
//!
//! Historically this endpoint reported the state of a single, globally reachable
//! wayvnc/noVNC (or RustDesk) remote-view session persisted to a global
//! `ah-remote-view-state.json` state file. That ad-hoc, globally reachable path
//! was retired in Interactive-Login-Requests M6: there is no longer any global
//! remote-view session and no code path reads or writes the global state file.
//!
//! Every interactive-login surface is now **request-scoped**: it is owned by a
//! durable `LoginRequest`, keyed by the request id in the
//! [`ah_domain_types::login_surface::LoginSurfaceRegistry`], reached only through
//! the owner-authorized `GET /api/v1/login-requests/{id}/surface` endpoint and the
//! request-scoped `/novnc/{id}/…` proxy. This endpoint is retained only for
//! backward compatibility of the WebUI/REST client surface and always reports an
//! inactive global session — there is intentionally no global session to report.

use crate::ServerResult;
use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// JSON response describing the (retired) global remote-view session for the
/// WebUI. Always inactive: surfaces are request-scoped and reported through the
/// owner-authorized per-request surface endpoint, never a global session.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteViewStatusResponse {
    /// Whether a global remote-view host is currently running. Always `false`:
    /// the global session was retired (M6); surfaces are request-scoped.
    pub active: bool,
    /// Provider identity (`"rustdesk"` or `"wayvnc"`) when a session exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Connection state (`"disconnected"`, `"connecting"`, `"connected"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Number of active viewer connections.
    pub viewer_count: u32,
    /// Browser-ready URL for viewing/driving the session. Always absent for the
    /// global endpoint; the request-scoped surface endpoint returns per-request
    /// embed URLs instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_client_url: Option<String>,
}

impl RemoteViewStatusResponse {
    /// The response returned in all cases: there is no global session.
    fn inactive() -> Self {
        Self {
            active: false,
            provider: None,
            state: None,
            viewer_count: 0,
            web_client_url: None,
        }
    }
}

/// `GET /api/v1/desktop/remote-view` — retired global remote-view status.
///
/// Always reports an inactive global session. The globally reachable remote-view
/// session and its `ah-remote-view-state.json` state file were removed in M6;
/// interactive-login surfaces are request-scoped and reported through the
/// owner-authorized `GET /api/v1/login-requests/{id}/surface` endpoint.
#[utoipa::path(
    get,
    path = "/api/v1/desktop/remote-view",
    responses(
        (status = 200, description = "Retired global remote-view status (always inactive)", body = RemoteViewStatusResponse)
    ),
    tag = "desktop"
)]
pub async fn get_remote_view_status() -> ServerResult<Json<RemoteViewStatusResponse>> {
    Ok(Json(RemoteViewStatusResponse::inactive()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn global_remote_view_status_is_always_inactive() {
        // No global session exists post-M6: the endpoint reports inactive
        // regardless of environment, reading no global state file.
        let Json(resp) = get_remote_view_status().await.unwrap();
        assert!(!resp.active);
        assert_eq!(resp.provider, None);
        assert_eq!(resp.state, None);
        assert_eq!(resp.viewer_count, 0);
        assert_eq!(resp.web_client_url, None);
    }
}
