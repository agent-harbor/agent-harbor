// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor Tenant Self-Service Portal Backend API (M31).
//!
//! # Why this lives inside `ah-admin-api`
//!
//! The portal and the admin dashboard are two *views* of one dataset: the same
//! `orgs` rows, the same `api_keys` table, the same quota block in
//! `orgs.settings`, the same usage counters. Splitting the portal into its own
//! crate would either duplicate that storage layer or make the new crate depend
//! on this one anyway — and duplicated key-minting/revocation code is precisely
//! the kind of drift that produces a security hole (one copy gets an org scope
//! fix, the other does not). Keeping both here means
//! [`crate::api_keys::insert_api_key_on`], [`crate::api_keys::revoke_api_key_scoped_on`],
//! [`crate::usage::compute_usage_stats`], and [`crate::quotas::read_quotas`]
//! have exactly one implementation each, shared by both surfaces.
//!
//! The frontend contract already assumes this layout: both
//! `webui/app/src/services/portal/api.ts` and its `types.ts` point at
//! `/crates/ah-admin-api/src/lib.rs` and `/crates/ah-admin-api/src/models.rs`
//! for the backend implementation and canonical types.
//!
//! # What is *not* shared
//!
//! The router and the authentication middleware. [`create_portal_router`]
//! builds a router that contains only `/portal/*` routes and is wrapped in
//! [`auth::require_portal_auth`]; [`crate::create_admin_router_with_auth`]
//! builds a disjoint router wrapped in [`crate::auth::require_admin_auth`].
//! Mounting both in one process does not create a path between them: an admin
//! bearer token is not in the portal's credential set and a portal credential
//! is not in the admin's, so neither can be replayed against the other surface.
//!
//! # Route table
//!
//! | Method | Path | Purpose |
//! |--------|------|---------|
//! | GET    | `/portal/tenant`            | The caller's own org |
//! | GET    | `/portal/api-keys`          | List the caller's keys |
//! | POST   | `/portal/api-keys`          | Mint a key for the caller's org |
//! | DELETE | `/portal/api-keys/{key_id}` | Revoke one of the caller's keys |
//! | GET    | `/portal/usage`             | The caller's usage counters |
//! | GET    | `/portal/quotas`            | The caller's quota limits |
//! | POST   | `/portal/support/tickets`   | Open a support ticket |
//!
//! Note what is absent: no route takes an org id. That is the milestone's
//! central security property, enforced structurally rather than by validation.

pub mod api_keys;
pub mod audit;
pub mod auth;
pub mod models;
pub mod support;
pub mod tenant;
pub mod usage;

pub use auth::{
    PORTAL_ACCEPT_API_KEYS_ENV, PORTAL_SESSION_TOKENS_ENV, PortalActor, PortalAuthConfig,
    PortalAuthConfigError, PortalAuthLayerState,
};

use crate::tenants::AdminApiState;
use axum::{
    Router, middleware,
    routing::{delete, get, post},
};
use std::sync::Arc;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

/// OpenAPI documentation for the Portal API.
///
/// Kept separate from [`crate::ApiDoc`] on purpose: the portal's published
/// contract must not advertise admin operations, and the two documents are
/// served behind their own respective auth middleware.
#[derive(OpenApi)]
#[openapi(
    paths(
        tenant::get_tenant_info,
        api_keys::list_api_keys,
        api_keys::create_api_key,
        api_keys::revoke_api_key,
        usage::get_usage_stats,
        usage::get_quotas,
        support::create_support_ticket,
    ),
    components(
        schemas(
            models::PortalTenantInfo,
            models::PortalApiKey,
            models::PortalApiKeyListResponse,
            models::PortalUsageStats,
            models::PortalQuotas,
            models::SupportTicketPriority,
            models::SupportTicketCategory,
            models::CreateSupportTicketRequest,
            models::CreateSupportTicketResponse,
            // Request/response bodies shared verbatim with the admin API.
            crate::models::CreateApiKeyRequest,
            crate::models::CreateApiKeyResponse,
            crate::models::ErrorResponse,
        )
    ),
    tags(
        (name = "portal", description = "Tenant self-service portal endpoints")
    ),
    info(
        title = "Agent Harbor Portal API",
        version = "0.1.0",
        description = "Tenant-scoped self-service REST API. Every endpoint is \
                       scoped to the authenticated tenant; no endpoint accepts a \
                       tenant identifier.",
        license(
            name = "AGPL-3.0-only",
            url = "https://www.gnu.org/licenses/agpl-3.0.html"
        )
    )
)]
pub struct PortalApiDoc;

/// Create the portal API router with a fail-closed default.
///
/// Equivalent to [`create_portal_router_with_auth`] with
/// [`PortalAuthConfig::deny_all`]: useful for wiring tests that only need the
/// routes to exist.
pub fn create_portal_router(state: Arc<AdminApiState>) -> Router {
    create_portal_router_with_auth(state, PortalAuthConfig::deny_all())
}

/// Create the portal API router with explicit tenant authentication.
///
/// # Arguments
/// * `state` - Shared application state containing the database connection
/// * `auth_config` - Which portal credentials are accepted
///
/// # Example
/// ```no_run
/// use ah_admin_api::{AdminApiState, portal::{PortalAuthConfig, create_portal_router_with_auth}};
/// use ah_local_db::Database;
/// use std::sync::Arc;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let db = Database::open_in_memory().await?;
/// let state = Arc::new(AdminApiState::new(db)?);
/// // Accept tenant API keys as the portal credential.
/// let router = create_portal_router_with_auth(state, PortalAuthConfig::api_keys_only());
/// # Ok(())
/// # }
/// ```
pub fn create_portal_router_with_auth(
    state: Arc<AdminApiState>,
    auth_config: PortalAuthConfig,
) -> Router {
    let api_routes = Router::new()
        // Tenant info (read-only)
        .route("/tenant", get(tenant::get_tenant_info))
        // Self-service API keys
        .route("/api-keys", get(api_keys::list_api_keys))
        .route("/api-keys", post(api_keys::create_api_key))
        .route("/api-keys/:key_id", delete(api_keys::revoke_api_key))
        // Usage and quotas (read-only)
        .route("/usage", get(usage::get_usage_stats))
        .route("/quotas", get(usage::get_quotas))
        // Support
        .route("/support/tickets", post(support::create_support_ticket))
        .with_state(state.clone());

    // Served under `/portal/api-docs` rather than `/portal/docs`: the latter is
    // a client-side route in the portal SPA (`/portal/docs` renders the
    // interactive documentation page), and shadowing it here would break that
    // page wherever the SPA and the API share an origin.
    let swagger = SwaggerUi::new("/portal/api-docs/swagger-ui")
        .url("/portal/api-docs/openapi.json", PortalApiDoc::openapi());

    // Every mounted portal route — including the API docs — sits behind portal
    // auth. `route_layer` (rather than `layer`) means unmatched paths fall
    // through to whatever else the process serves instead of being answered
    // with a portal 401.
    Router::new().nest("/portal", api_routes).merge(swagger).route_layer(
        middleware::from_fn_with_state(
            PortalAuthLayerState::new(auth_config, state),
            auth::require_portal_auth,
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::Database;

    #[tokio::test]
    async fn test_create_portal_router() {
        let db = Database::open_in_memory().await.unwrap();
        let state = Arc::new(AdminApiState::new(db).expect("SQLite local portal state"));
        let _router = create_portal_router_with_auth(state, PortalAuthConfig::api_keys_only());
    }

    #[test]
    fn test_portal_openapi_schema_generation() {
        let openapi = PortalApiDoc::openapi();
        assert_eq!(openapi.info.title, "Agent Harbor Portal API");

        for path in [
            "/portal/tenant",
            "/portal/api-keys",
            "/portal/api-keys/{key_id}",
            "/portal/usage",
            "/portal/quotas",
            "/portal/support/tickets",
        ] {
            assert!(
                openapi.paths.paths.contains_key(path),
                "portal OpenAPI is missing {path}"
            );
        }

        // The portal contract must never advertise an org-parameterised route,
        // nor any admin operation.
        for path in openapi.paths.paths.keys() {
            assert!(
                !path.starts_with("/admin"),
                "portal doc leaks admin path {path}"
            );
            assert!(
                !path.contains("{id}") && !path.contains("tenants/"),
                "portal doc exposes a tenant-parameterised path: {path}"
            );
        }
    }
}
