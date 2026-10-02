// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wiring glue between the rest-server's tenant/auth middleware and the
//! [`ah_notification_routing`] crate's REST handlers.
//!
//! `ah-notification-routing` intentionally doesn't depend on
//! `ah-local-db` (so it can be embedded in non-REST contexts), so it
//! ingests the caller's tenant id via a request-extension newtype
//! ([`ah_notification_routing::TenantId`]).  This module owns the
//! one-line middleware that translates the rest-server's
//! [`ah_local_db::TenantContext`] into that newtype.
//!
//! Returns an `Option<Router>` because the notification-routing store
//! isn't wired in non-SQLite deployments (see
//! [`crate::dependencies::DefaultServerDependencies::build`]); the
//! server's router-construction code mounts the router only when
//! present.

use crate::config::ServerConfig;
use crate::middleware::tenant::{TenantMiddlewareConfig, create_tenant_layer, tenant_middleware};
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_notification_routing::{
    CallingUser, NotificationApiState, NotificationRoutesState, TenantId, notifications_router,
    routes_router,
};
use axum::{
    Router, body::Body, extract::Request, http::StatusCode, middleware::Next,
    response::IntoResponse,
};

/// Build the inner notification router (fully-stated, `Router<()>`)
/// with no path prefix.  Merges both:
///   * The CRUD `/notification-routes*` surface (A.1).
///   * The publish/list/acknowledge `/notifications*` surface (A.2).
///
/// Returns `None` when the notification store wasn't initialized (e.g.
/// Postgres deployment).
///
/// `server.rs` calls [`build_nested_router`] instead, which wraps this
/// with the `/api/v1` prefix.
pub fn build_inner_router(state: &AppState) -> Option<Router> {
    let store = state.notification_routes.clone()?;
    let nr_state = NotificationRoutesState::new(store.clone());
    // Notification-Routing A.3: prefer the resolver wired at boot
    // (carries the built-in default routes); fall back to a fresh
    // resolver derived from the store when, for any reason, the deps
    // builder produced a `None` (shouldn't happen given the store is
    // `Some(_)` here, but we keep the fallback so the route surface
    // doesn't 503 on an unrelated dependency-wiring bug).
    let api_state = if let Some(resolver) = state.notification_resolver.clone() {
        NotificationApiState::with_resolver_and_awaiters(
            store,
            state.notification_sinks.clone(),
            resolver,
            state.notification_awaiters.clone(),
        )
    } else {
        // Without a resolver, threading the awaiters through still
        // matters — the `publish_and_await` REST path uses the same
        // registry whether or not the resolver was wired.  We build
        // a fresh resolver from the store so callers don't see a
        // mismatch.
        let resolver = std::sync::Arc::new(ah_notification_routing::RouteResolver::new(
            state.notification_routes.clone().expect("store present"),
        ));
        NotificationApiState::with_resolver_and_awaiters(
            store,
            state.notification_sinks.clone(),
            resolver,
            state.notification_awaiters.clone(),
        )
    };
    let routes = routes_router(nr_state);
    let inbox = notifications_router(api_state);
    Some(routes.merge(inbox).layer(axum::middleware::from_fn(inject_tenant_id)))
}

/// Build the notification-routes router pre-nested under `/api/v1`,
/// with the tenant middleware applied so the handlers see the same
/// `TenantContext` extension as the rest of the API.
///
/// Returns a fully-stated [`Router`] that the rest-server can `merge`
/// into the main app after the main router has been collapsed to
/// `Router<()>` via `.with_state(state)`.  Returns `None` when the
/// store wasn't initialized.
///
/// The tenant middleware is layered here (rather than relying on the
/// outer middleware stack) because this router is merged AFTER the
/// outer `.layer(middleware_stack)` call — see `server.rs` for the
/// rationale (`nest` requires identical state types; we lift the
/// router AFTER the parent has been collapsed to `Router<()>`).
pub fn build_nested_router(
    state: &AppState,
    config: &ServerConfig,
    hosted_request_pool: Option<sqlx::AnyPool>,
) -> Option<Router> {
    let inner = build_inner_router(state)?;
    let nested: Router = Router::new().nest("/api/v1", inner);

    // Apply the same tenant middleware that the rest of the API uses.
    // Without this layer, requests would never have `TenantContext`
    // injected and our `inject_tenant_id` middleware would 500.
    let tenant_config = TenantMiddlewareConfig {
        deployment_mode: config.deployment_mode,
        auth_config: crate::auth::AuthConfig {
            api_key: config.api_key.clone(),
            api_keys: config.api_keys.clone(),
            jwt_secret: config.jwt_secret.clone(),
            jwt_issuers: config.jwt_issuers.clone(),
            jwt_audiences: config.jwt_audiences.clone(),
        },
        hosted_platform: Some(state.hosted_platform.clone()),
        hosted_request_pool,
        sdk_tokens: Some(state.sdk_tokens.clone()),
    };
    Some(nested.layer(axum::middleware::from_fn_with_state(
        create_tenant_layer(tenant_config),
        tenant_middleware,
    )))
}

/// Middleware that pulls the [`TenantContext`] inserted by the tenant
/// middleware (see `crate::middleware::tenant`) and re-exposes it as
/// [`TenantId`] so the notification-routing handlers can extract it
/// without taking a build-time dep on `ah-local-db`.
///
/// Also injects a best-effort [`CallingUser`].  In single-user mode the
/// rest-server doesn't yet carry an explicit user-id extension separate
/// from the tenant context, so A.2's inbox endpoints accept an
/// explicit `?recipient_user=` query parameter as the recipient id.
/// When the rest-server gains an explicit user-id extension this
/// middleware should be extended to forward it via
/// [`CallingUser::user_id`].
async fn inject_tenant_id(mut req: Request<Body>, next: Next) -> axum::response::Response {
    let Some(ctx) = req.extensions().get::<TenantContext>().cloned() else {
        // No tenant context means the request bypassed our middleware
        // stack — fail closed.
        return (StatusCode::INTERNAL_SERVER_ERROR, "missing tenant context").into_response();
    };
    let org_id = TenantId(ctx.org_id().as_str().to_string());
    req.extensions_mut().insert(org_id);
    req.extensions_mut().insert(CallingUser::default());
    next.run(req).await
}
