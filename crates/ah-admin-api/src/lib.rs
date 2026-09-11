// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor Admin Dashboard and Tenant Portal Backend API
//!
//! This crate provides REST API endpoints for administering a multi-tenant
//! Agent Harbor deployment. It includes tenant management, quota configuration,
//! API key generation, usage statistics, and audit log querying.
//!
//! It also hosts the tenant-facing self-service portal ([`portal`]), which is a
//! second, disjoint router over the *same* storage layer. See that module for
//! why the two live together and how they are kept apart.
//!
//! # Security
//!
//! All admin endpoints require admin bearer-token authentication. The admin API
//! is designed to be used by a separate admin dashboard frontend or
//! administrative tools.
//!
//! Portal endpoints authenticate as a *tenant* and derive the org from the
//! credential; they never accept an org identifier. An admin credential does
//! not authenticate against the portal and a portal credential does not
//! authenticate against the admin API.
//!
//! # API Documentation
//!
//! OpenAPI/Swagger documentation is automatically generated from endpoint
//! annotations and available at `/admin/docs/swagger-ui` and
//! `/portal/api-docs/swagger-ui`.

pub mod api_keys;
pub mod audit;
pub mod auth;
mod credential_resolver;
pub mod models;
pub mod portal;
pub mod quotas;
pub mod tenants;
pub mod usage;

#[cfg(test)]
mod request_role_pg_tests;

pub use auth::{ADMIN_BEARER_TOKENS_ENV, AdminAuthConfig, AdminAuthConfigError};
pub use credential_resolver::HostedApiKeyCredentialResolver;

/// Prefix used when the standalone server announces its listening port.
///
/// Format: `[ah-admin-api] Server listening on port {PORT}`
///
/// This follows the same convention as `ah-rest-server` and `llm-api-proxy`
/// (see `docs/contributors/how-to-solve-test-concurrency-issues.md`) so a test
/// harness can spawn the binary with `--port 0`, let the OS pick a free port,
/// and discover the bound port by scanning stdout. Harnesses must never
/// pre-allocate a port and hand it to a separately spawned child — that is the
/// TOCTOU pattern the convention exists to avoid.
pub const PORT_ANNOUNCEMENT_PREFIX: &str = "[ah-admin-api] Server listening on port ";
pub use portal::{
    PORTAL_ACCEPT_API_KEYS_ENV, PORTAL_SESSION_TOKENS_ENV, PortalActor, PortalAuthConfig,
    PortalAuthConfigError, create_portal_router, create_portal_router_with_auth,
};
pub use tenants::{AdminApiError, AdminApiState};

use axum::{
    Router, middleware,
    routing::{delete, get, post, put},
};
use std::sync::Arc;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

/// OpenAPI documentation for the Admin API.
#[derive(OpenApi)]
#[openapi(
    paths(
        // Tenant endpoints
        tenants::list_tenants,
        tenants::get_tenant,
        tenants::create_tenant,
        tenants::update_tenant,
        tenants::delete_tenant,
        // Quota endpoints
        quotas::get_quotas,
        quotas::update_quotas,
        // API key endpoints
        api_keys::list_api_keys,
        api_keys::create_api_key,
        api_keys::revoke_api_key,
        // Usage statistics
        usage::get_usage_stats,
        // Audit logs
        audit::query_audit_logs,
    ),
    components(
        schemas(
            // Tenant models
            models::CreateTenantRequest,
            models::UpdateTenantRequest,
            models::TenantStatus,
            models::TenantResponse,
            models::TenantListResponse,
            models::PaginationQuery,
            // Quota models
            models::QuotasRequest,
            models::QuotasResponse,
            // API key models
            models::CreateApiKeyRequest,
            models::CreateApiKeyResponse,
            models::ApiKeyResponse,
            models::ApiKeyListResponse,
            // Usage statistics
            models::UsageStatsResponse,
            // Audit logs
            models::AuditLogQuery,
            models::AuditLogEntry,
            models::AuditLogResponse,
            // Error response
            models::ErrorResponse,
        )
    ),
    tags(
        (name = "admin", description = "Admin API endpoints for tenant management")
    ),
    info(
        title = "Agent Harbor Admin API",
        version = "0.1.0",
        description = "REST API for administering multi-tenant Agent Harbor deployments",
        license(
            name = "AGPL-3.0-only",
            url = "https://www.gnu.org/licenses/agpl-3.0.html"
        )
    )
)]
pub struct ApiDoc;

/// Create the admin API router with all endpoints.
///
/// # Arguments
/// * `state` - Shared application state containing database connection
///
/// # Returns
/// An Axum router with all admin API endpoints mounted under `/admin`
///
/// # Example
/// ```no_run
/// use ah_admin_api::{AdminApiState, AdminAuthConfig, create_admin_router_with_auth};
/// use ah_local_db::Database;
/// use std::sync::Arc;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let db = Database::open_in_memory().await?;
/// let state = Arc::new(AdminApiState::new(db)?);
/// let auth = AdminAuthConfig::new(["test-admin-token"])?;
/// let router = create_admin_router_with_auth(state, auth);
/// # Ok(())
/// # }
/// ```
pub fn create_admin_router(state: Arc<AdminApiState>) -> Router {
    create_admin_router_with_auth(state, AdminAuthConfig::deny_all())
}

/// Create the admin API router with explicit admin authentication.
pub fn create_admin_router_with_auth(
    state: Arc<AdminApiState>,
    auth_config: AdminAuthConfig,
) -> Router {
    // Create API routes
    let api_routes = Router::new()
        // Tenant CRUD
        .route("/tenants", get(tenants::list_tenants))
        .route("/tenants", post(tenants::create_tenant))
        .route("/tenants/:id", get(tenants::get_tenant))
        .route("/tenants/:id", put(tenants::update_tenant))
        .route("/tenants/:id", delete(tenants::delete_tenant))
        // Quota management
        .route("/tenants/:id/quotas", get(quotas::get_quotas))
        .route("/tenants/:id/quotas", put(quotas::update_quotas))
        // API key management
        .route("/tenants/:id/api-keys", get(api_keys::list_api_keys))
        .route("/tenants/:id/api-keys", post(api_keys::create_api_key))
        .route(
            "/tenants/:id/api-keys/:key_id",
            delete(api_keys::revoke_api_key),
        )
        // Usage statistics
        .route("/tenants/:id/usage", get(usage::get_usage_stats))
        // Audit logs
        .route("/audit-logs", get(audit::query_audit_logs))
        .with_state(state);

    // Create Swagger UI for API documentation
    let swagger =
        SwaggerUi::new("/admin/docs/swagger-ui").url("/admin/docs/openapi.json", ApiDoc::openapi());

    // Combine API routes with Swagger UI and protect every mounted admin route.
    Router::new().nest("/admin", api_routes).merge(swagger).route_layer(
        middleware::from_fn_with_state(auth_config, auth::require_admin_auth),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::Database;

    #[tokio::test]
    async fn test_create_router() {
        // Test that the router can be created without panicking
        let db = Database::open_in_memory().await.unwrap();
        let state = Arc::new(AdminApiState::new(db).expect("SQLite local Admin API state"));
        let auth_config = AdminAuthConfig::new(["test-admin-token"]).unwrap();
        let _router = create_admin_router_with_auth(state, auth_config);
    }

    #[test]
    fn test_openapi_schema_generation() {
        // Test that OpenAPI schema can be generated
        let openapi = ApiDoc::openapi();
        assert_eq!(openapi.info.title, "Agent Harbor Admin API");
        assert_eq!(openapi.info.version, "0.1.0");

        // Verify paths are registered
        assert!(openapi.paths.paths.contains_key("/admin/tenants"));
        assert!(openapi.paths.paths.contains_key("/admin/tenants/{id}"));
        assert!(openapi.paths.paths.contains_key("/admin/tenants/{id}/quotas"));
        assert!(openapi.paths.paths.contains_key("/admin/tenants/{id}/api-keys"));
        assert!(openapi.paths.paths.contains_key("/admin/tenants/{id}/usage"));
        assert!(openapi.paths.paths.contains_key("/admin/audit-logs"));
    }
}
