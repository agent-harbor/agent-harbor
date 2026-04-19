// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor Platform API
//!
//! REST endpoints for platform authentication (sign-up, sign-in, token refresh,
//! password reset, email verification).

pub mod auth_handlers;
pub mod org_handlers;

use ah_auth::{JwtConfig, RateLimiter};
use std::sync::{Arc, Mutex};

/// Shared state for all platform API handlers.
#[derive(Clone)]
pub struct PlatformApiState {
    /// Database connection pool (sqlx AnyPool).
    pub pool: sqlx::AnyPool,
    /// JWT configuration (secret, TTLs).
    pub jwt_config: JwtConfig,
    /// Auth-endpoint rate limiter.
    pub rate_limiter: Arc<Mutex<RateLimiter>>,
}

/// Build the platform auth router.
///
/// Mounts all `/api/v1/auth/*` endpoints under a nested Axum router.
pub fn auth_router() -> axum::Router<PlatformApiState> {
    use axum::routing::{get, post};

    axum::Router::new()
        .route("/api/v1/auth/signup", post(auth_handlers::signup))
        .route("/api/v1/auth/signin", post(auth_handlers::signin))
        .route("/api/v1/auth/refresh", post(auth_handlers::refresh))
        .route(
            "/api/v1/auth/reset-password",
            post(auth_handlers::reset_password),
        )
        .route(
            "/api/v1/auth/reset-password/confirm",
            post(auth_handlers::reset_password_confirm),
        )
        .route(
            "/api/v1/auth/verify-email/:token",
            get(auth_handlers::verify_email),
        )
}

/// Build the platform organization router.
///
/// Mounts all `/api/v1/orgs/*` endpoints under a nested Axum router.
pub fn org_router() -> axum::Router<PlatformApiState> {
    use axum::routing::post;

    axum::Router::new().route("/api/v1/orgs", post(org_handlers::create_org)).route(
        "/api/v1/orgs/:org_id/invitations",
        post(org_handlers::invite_members),
    )
}

/// Build the complete platform API router (auth + org routes).
pub fn platform_router() -> axum::Router<PlatformApiState> {
    auth_router().merge(org_router())
}
