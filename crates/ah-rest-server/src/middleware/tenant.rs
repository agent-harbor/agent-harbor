// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tenant isolation middleware for multi-tenant REST API.
//!
//! This middleware implements tenant resolution based on deployment mode:
//!
//! - **Single-User Mode** (default for SQLite): No JWT required, all requests
//!   automatically use the default tenant (tenant zero). This is the safety
//!   guardrail that prevents unauthenticated access to any tenant other than
//!   the default.
//!
//! - **Multi-Tenant Mode** (default for PostgreSQL): JWT required, tenant ID
//!   is extracted from the `tenant_id` claim. Requests without valid JWT are
//!   rejected with 401 Unauthorized. Requests with JWT but missing tenant_id
//!   claim are rejected with 403 Forbidden.
//!
//! # Security Model
//!
//! The middleware injects [`TenantContext`] into request extensions. All handlers
//! that access tenant-scoped data MUST extract this context and pass it to Store
//! operations. The Store layer then enforces tenant isolation at the database level.
//!
//! # Usage
//!
//! The middleware is applied at the server level in `server.rs`:
//!
//! ```ignore
//! let tenant_layer = TenantLayer::new(TenantMiddlewareConfig {
//!     deployment_mode: config.deployment_mode,
//!     auth_config: auth_config.clone(),
//! });
//!
//! let app = Router::new()
//!     .nest("/api/v1", api_routes)
//!     .layer(tenant_layer);
//! ```
//!
//! In handlers, extract TenantContext from extensions:
//!
//! ```ignore
//! async fn list_tasks(
//!     Extension(tenant_ctx): Extension<TenantContext>,
//!     State(state): State<AppState>,
//! ) -> Result<Json<TaskList>, ServerError> {
//!     let task_store = TaskStore::new(state.db.pool(), &tenant_ctx);
//!     let tasks = task_store.list(&Default::default()).await?;
//!     Ok(Json(tasks))
//! }
//! ```

use crate::auth::{AuthConfig, Claims};
use crate::config::DeploymentMode;
use ah_local_db::{TenantContext, TenantId};
use axum::{
    body::Body,
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

/// Configuration for the tenant middleware.
#[derive(Debug, Clone)]
pub struct TenantMiddlewareConfig {
    /// Deployment mode determines authentication requirements.
    pub deployment_mode: DeploymentMode,
    /// Authentication configuration for JWT validation.
    pub auth_config: AuthConfig,
}

impl Default for TenantMiddlewareConfig {
    fn default() -> Self {
        Self {
            deployment_mode: DeploymentMode::SingleUser,
            auth_config: AuthConfig::default(),
        }
    }
}

/// Wrapper for TenantMiddlewareConfig to make it shareable across requests.
///
/// This is used with `axum::middleware::from_fn_with_state` to inject the config.
pub type TenantLayer = Arc<TenantMiddlewareConfig>;

/// Create a TenantLayer (Arc-wrapped config) for use with axum middleware.
pub fn create_tenant_layer(config: TenantMiddlewareConfig) -> TenantLayer {
    Arc::new(config)
}

/// Axum middleware function for tenant isolation.
///
/// This is used with `axum::middleware::from_fn_with_state`:
/// ```ignore
/// let tenant_config = create_tenant_layer(TenantMiddlewareConfig { ... });
/// let app = Router::new()
///     .layer(axum::middleware::from_fn_with_state(tenant_config, tenant_middleware));
/// ```
pub async fn tenant_middleware(
    axum::extract::State(config): axum::extract::State<TenantLayer>,
    mut req: Request,
    next: Next,
) -> Response {
    // Skip tenant resolution for certain paths that don't require tenant context
    let path = req.uri().path();
    if is_tenant_exempt_path(path) {
        // Still inject a default tenant context for compatibility
        req.extensions_mut().insert(TenantContext::default());
        return next.run(req).await;
    }

    // Resolve tenant based on deployment mode
    match resolve_tenant_context(&req, &config) {
        Ok(tenant_ctx) => {
            // Inject TenantContext into request extensions for handlers to use
            req.extensions_mut().insert(tenant_ctx);
            next.run(req).await
        }
        Err(error_response) => {
            // Return the error response
            error_response.into_response()
        }
    }
}

/// Paths that are exempt from tenant resolution (health checks, docs, etc.)
///
/// These paths don't require tenant context and should work without authentication
/// in both single-user and multi-tenant modes.
fn is_tenant_exempt_path(path: &str) -> bool {
    // Health check endpoints (both with and without /api/v1 prefix)
    path == "/healthz"
        || path == "/api/v1/healthz"
        || path == "/readyz"
        || path == "/api/v1/readyz"
        || path == "/version"
        || path == "/api/v1/version"
        // OpenAPI documentation
        || path.starts_with("/docs/")
        || path == "/openapi.json"
        || path == "/api/v1/openapi.json"
        // Hosted platform public discovery and auth start routes.
        || path == "/"
        || path == "/api/v1/platform/capabilities"
        || path == "/api/v1/auth/signup"
        || path == "/api/v1/auth/signin"
        || path == "/api/v1/auth/oauth/github"
        || path == "/api/v1/auth/passkeys/authentication/options"
        || path == "/api/v1/auth/passkeys/authentication/verify"
        || is_public_sso_path(path)
        // Mock control for E2E tests
        || path.starts_with("/__mock__")
}

fn is_public_sso_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/auth/sso/") else {
        return false;
    };
    rest.ends_with("/oidc/start") || rest.ends_with("/saml/start") || rest.ends_with("/saml/acs")
}

/// Resolve TenantContext from request based on deployment mode.
///
/// Returns Ok(TenantContext) on success, or Err(TenantError) with appropriate
/// HTTP status code and error message on failure.
fn resolve_tenant_context(
    req: &Request<Body>,
    config: &TenantMiddlewareConfig,
) -> Result<TenantContext, TenantError> {
    match config.deployment_mode {
        DeploymentMode::SingleUser => {
            // In single-user mode, no JWT is required.
            // Safety guardrail: Always use the default tenant (tenant zero).
            // This ensures unauthenticated access is strictly limited to tenant zero.
            Ok(TenantContext::default())
        }
        DeploymentMode::MultiTenant => {
            // In multi-tenant mode, JWT is required with tenant_id claim.
            resolve_tenant_from_jwt(req, config)
        }
    }
}

/// Extract and validate tenant from JWT token.
fn resolve_tenant_from_jwt(
    req: &Request<Body>,
    config: &TenantMiddlewareConfig,
) -> Result<TenantContext, TenantError> {
    // Extract the Authorization header
    let auth_header = req.headers().get(header::AUTHORIZATION).and_then(|h| h.to_str().ok());

    let token = match auth_header {
        Some(auth) if auth.starts_with("Bearer ") => auth.trim_start_matches("Bearer "),
        Some(auth) if auth.starts_with("ApiKey ") => {
            // API key authentication - use default tenant for backwards compatibility
            // This is a transitional behavior; in the future, API keys may be bound to tenants
            if config.auth_config.validate_api_key(auth.trim_start_matches("ApiKey ")).is_ok() {
                return Ok(TenantContext::default());
            } else {
                return Err(TenantError::Unauthorized("Invalid API key".to_string()));
            }
        }
        Some(auth) if auth.starts_with("AhSdkToken ") => {
            // SDK credentials are validated and task-scoped by the SDK auth
            // middleware. They execute in the default tenant until tenant-bound
            // SDK tokens land.
            return Ok(TenantContext::default());
        }
        _ => {
            return Err(TenantError::Unauthorized(
                "Missing or invalid Authorization header. Multi-tenant mode requires Bearer JWT token.".to_string(),
            ));
        }
    };

    // Validate JWT and extract claims
    let claims = config
        .auth_config
        .validate_jwt(token)
        .map_err(|e| TenantError::Unauthorized(format!("Invalid JWT token: {}", e)))?;

    // Extract tenant_id from claims
    extract_tenant_from_claims(&claims)
}

/// Extract TenantContext from validated JWT claims.
fn extract_tenant_from_claims(claims: &Claims) -> Result<TenantContext, TenantError> {
    let tenant_id_str = claims.tenant_id.as_ref().ok_or_else(|| {
        TenantError::Forbidden(
            "JWT token is missing tenant_id claim. Multi-tenant access requires tenant binding."
                .to_string(),
        )
    })?;

    // Validate tenant_id format (must be valid UUID)
    let tenant_id = TenantId::new(tenant_id_str)
        .map_err(|e| TenantError::Forbidden(format!("Invalid tenant_id in JWT claims: {}", e)))?;

    Ok(TenantContext::new(tenant_id))
}

/// Error type for tenant resolution failures.
#[derive(Debug)]
pub enum TenantError {
    /// 401 Unauthorized - Authentication required but not provided or invalid
    Unauthorized(String),
    /// 403 Forbidden - Authenticated but missing tenant authorization
    Forbidden(String),
}

impl IntoResponse for TenantError {
    fn into_response(self) -> Response<Body> {
        match self {
            TenantError::Unauthorized(msg) => {
                let body = serde_json::json!({
                    "error": "unauthorized",
                    "message": msg,
                });
                Response::builder()
                    .status(StatusCode::UNAUTHORIZED)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap()
            }
            TenantError::Forbidden(msg) => {
                let body = serde_json::json!({
                    "error": "forbidden",
                    "message": msg,
                });
                Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request as HttpRequest;

    // ==========================================================================
    // Unit Tests for Deployment Mode Detection
    // ==========================================================================

    #[test]
    fn test_single_user_mode_uses_default_tenant() {
        // In single-user mode, we should get the default tenant without any JWT
        let config = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::SingleUser,
            auth_config: AuthConfig::default(),
        };

        let req = HttpRequest::builder().uri("/api/v1/tasks").body(Body::empty()).unwrap();

        let result = resolve_tenant_context(&req, &config);
        assert!(result.is_ok());
        let tenant_ctx = result.unwrap();
        assert_eq!(
            tenant_ctx.tenant_id().as_str(),
            ah_local_db::DEFAULT_TENANT_ID
        );
    }

    #[test]
    fn test_multi_tenant_requires_jwt() {
        // In multi-tenant mode, requests without JWT should fail
        let config = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            auth_config: AuthConfig::default(),
        };

        let req = HttpRequest::builder().uri("/api/v1/tasks").body(Body::empty()).unwrap();

        let result = resolve_tenant_context(&req, &config);
        assert!(result.is_err());
        match result {
            Err(TenantError::Unauthorized(_)) => {} // Expected
            _ => panic!("Expected Unauthorized error"),
        }
    }

    #[test]
    fn test_exempt_paths() {
        // Health check endpoints (without prefix)
        assert!(is_tenant_exempt_path("/healthz"));
        assert!(is_tenant_exempt_path("/readyz"));
        assert!(is_tenant_exempt_path("/version"));
        // Health check endpoints (with /api/v1 prefix)
        assert!(is_tenant_exempt_path("/api/v1/healthz"));
        assert!(is_tenant_exempt_path("/api/v1/readyz"));
        assert!(is_tenant_exempt_path("/api/v1/version"));
        // OpenAPI documentation
        assert!(is_tenant_exempt_path("/docs/"));
        assert!(is_tenant_exempt_path("/docs/swagger"));
        assert!(is_tenant_exempt_path("/openapi.json"));
        assert!(is_tenant_exempt_path("/api/v1/openapi.json"));
        // Mock control for E2E tests
        assert!(is_tenant_exempt_path("/__mock__/control"));

        // API endpoints require tenant context
        assert!(!is_tenant_exempt_path("/api/v1/tasks"));
        assert!(!is_tenant_exempt_path("/api/v1/sessions"));
    }

    #[test]
    fn test_extract_tenant_from_claims_valid() {
        let claims = Claims {
            sub: "user-123".to_string(),
            exp: 9999999999,
            iss: None,
            aud: None,
            tenant_id: Some("123e4567-e89b-12d3-a456-426614174000".to_string()),
            project_id: None,
            roles: vec![],
        };

        let result = extract_tenant_from_claims(&claims);
        assert!(result.is_ok());
        let tenant_ctx = result.unwrap();
        assert_eq!(
            tenant_ctx.tenant_id().as_str(),
            "123e4567-e89b-12d3-a456-426614174000"
        );
    }

    #[test]
    fn test_extract_tenant_from_claims_missing() {
        let claims = Claims {
            sub: "user-123".to_string(),
            exp: 9999999999,
            iss: None,
            aud: None,
            tenant_id: None,
            project_id: None,
            roles: vec![],
        };

        let result = extract_tenant_from_claims(&claims);
        assert!(result.is_err());
        match result {
            Err(TenantError::Forbidden(msg)) => {
                assert!(msg.contains("missing tenant_id"));
            }
            _ => panic!("Expected Forbidden error"),
        }
    }

    #[test]
    fn test_extract_tenant_from_claims_invalid_uuid() {
        let claims = Claims {
            sub: "user-123".to_string(),
            exp: 9999999999,
            iss: None,
            aud: None,
            tenant_id: Some("not-a-valid-uuid".to_string()),
            project_id: None,
            roles: vec![],
        };

        let result = extract_tenant_from_claims(&claims);
        assert!(result.is_err());
        match result {
            Err(TenantError::Forbidden(msg)) => {
                assert!(msg.contains("Invalid tenant_id"));
            }
            _ => panic!("Expected Forbidden error"),
        }
    }

    #[test]
    fn test_tenant_error_unauthorized_response() {
        let error = TenantError::Unauthorized("test message".to_string());
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn test_tenant_error_forbidden_response() {
        let error = TenantError::Forbidden("test message".to_string());
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
}
