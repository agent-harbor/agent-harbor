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

use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_notification_routing::{
    CallingUser, NotificationApiState, NotificationRoutesState, OwnNotificationsOnly, TenantId,
    notifications_router, routes_router,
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
    // Publish from outside the substrate: a session recipient is resolved
    // once, at publish, by Session-Handles' resolver.
    let api_state =
        api_state.with_session_resolver(std::sync::Arc::new(SessionHandlesRecipientResolver {
            state: state.clone(),
        }));
    // Agent-Notification-Channel.md ANC-AREQ3: when the digests of a
    // responsibility change, the holder's daemon is sent its standing entry.
    let api_state = api_state.with_holder_feed(std::sync::Arc::new(
        crate::responsibility_feed::DaemonHolderFeed {
            state: state.clone(),
        },
    ));
    let routes = routes_router(nr_state);
    let inbox = notifications_router(api_state);
    // Notification-Routing A.10c: the push-subscription surface, served from
    // the same store (subscriptions are hub state, beside the inbox).
    let push = ah_notification_routing::push_router(ah_notification_routing::PushApiState::new(
        state.notification_routes.clone().expect("store present"),
        state.notification_webpush.clone(),
    ));
    // A.10b: the user's reach order.
    let preferences = ah_notification_routing::preferences_router(
        ah_notification_routing::PreferenceApiState::new(
            state.notification_routes.clone().expect("store present"),
        ),
    );
    // A.10a: client attention reports feed the live attention state.
    let attention = ah_notification_routing::attention_router(
        ah_notification_routing::AttentionApiState::new(state.notification_screens.clone()),
    );
    // A.10d: the live clients' notification streams.
    let screen = ah_notification_routing::screen_router(
        ah_notification_routing::ScreenApiState::new(state.notification_screen_hub.clone()),
    );
    Some(
        routes
            .merge(inbox)
            .merge(push)
            .merge(preferences)
            .merge(attention)
            .merge(screen)
            .layer(axum::middleware::from_fn(inject_tenant_id)),
    )
}

/// Build the notification-routes router pre-nested under `/api/v1`.
///
/// Returns a fully-stated [`Router`] that the rest-server merges into the
/// main app after the main router has been collapsed to `Router<()>` via
/// `.with_state(state)`, and **before** the main middleware stack is applied
/// (`server.rs`), so these routes are authenticated like every other route:
/// the data-auth layer refuses a session capability token here, the tenant
/// middleware resolves the caller (on a single-user daemon without REST
/// authentication, the unauthenticated tenant-zero path of
/// `specs/Sensitive-Data-Sources.md` § "Daemon authentication as
/// implemented"), and the SDK layer holds an SDK token to its route
/// allowlist, which names none of these routes. What a request only the
/// person answers additionally needs is the person's UI credential
/// ([`inject_person_credential`], checked by the handlers). Returns `None`
/// when the store wasn't initialized.
pub fn build_nested_router(state: &AppState) -> Option<Router> {
    let inner = build_inner_router(state)?;
    let nested: Router = Router::new().nest("/api/v1", inner);
    Some(nested.layer(axum::middleware::from_fn_with_state(
        state.clone(),
        inject_person_credential,
    )))
}

/// Mark a request that carries the person's UI credential
/// ([`crate::data_auth::person_ui_credential`]) with
/// [`ah_notification_routing::PersonCredential`], which the handlers require
/// to answer, or to read the secret of, a request only the person may answer
/// (a browser handoff; `ah_notification_routing::person_answer`). The request
/// then carries the single-user context the UI credential authenticates, as
/// on the other human-UI routes. A request without one (or with an invalid
/// one) is passed on unmarked: ordinary notifications keep their access, and
/// the handlers refuse it only what needs the person.
async fn inject_person_credential(
    axum::extract::State(state): axum::extract::State<AppState>,
    mut req: Request<Body>,
    next: Next,
) -> axum::response::Response {
    // The operator, who alone issues source tokens: on a hub whose REST
    // authentication validated the caller (the tenant middleware refused
    // anything else), a caller whose role administers the tenant (a
    // single-user hub's own keys resolve to its owner; a member of a
    // multi-tenant server needs an administrator's role), or the person's UI
    // credential below. Never a single-user hub's open tenant-zero path
    // (`ah_notification_routing::source_publish`).
    if crate::auth::AuthConfig::from_server_config(&state.config).requires_auth()
        && req
            .extensions()
            .get::<crate::middleware::tenant::AuthenticatedTenantPrincipal>()
            .is_some_and(crate::handlers::config_reload::principal_is_admin)
    {
        req.extensions_mut().insert(ah_notification_routing::OperatorCredential);
    }
    if let Some(credential) =
        crate::data_auth::person_ui_credential(&state, req.headers(), req.method())
    {
        req.extensions_mut().insert(ah_notification_routing::OperatorCredential);
        crate::data_auth::insert_single_user_context(
            &mut req,
            &crate::data_auth::DataPrincipal::HumanUi { credential },
        );
        req.extensions_mut().insert(ah_notification_routing::PersonCredential {
            responder: format!("ui:{}", credential.short()),
        });
    }
    next.run(req).await
}

/// Resolves a session recipient published from outside the substrate
/// (`specs/Notification-Routing.md` § Publish from outside the substrate,
/// "Which session") with Session-Handles' resolver, in the token's tenant
/// only, with that tenant's configured bindings and label sources
/// ([`crate::session_handles::ResponsibilityContext::of`]).
///
/// A responsibility that names no session answers SH-AREQ9's status and
/// code (`404` bound to nothing, `409` in several sources, `410` no live
/// holder, `422` a person) with the refusal as `refusal`. A session the
/// reference resolves to whose record is not the tenant's (a label's other
/// source may name anyone's) is `403`, checked before anything is written.
struct SessionHandlesRecipientResolver {
    state: AppState,
}

#[async_trait::async_trait]
impl ah_notification_routing::SessionRecipientResolver for SessionHandlesRecipientResolver {
    async fn resolve(
        &self,
        org_id: &str,
        reference: &str,
    ) -> Result<String, ah_notification_routing::SessionRefusal> {
        use crate::session_handles::SessionResolution;
        use ah_notification_routing::SessionRefusal;
        let unavailable = |error: String| SessionRefusal {
            status: 503,
            code: "session_store_unavailable".to_string(),
            detail: format!("the session store could not resolve `{reference}`: {error}"),
            body: None,
        };
        let tenant = ah_local_db::TenantId::new(org_id)
            .map(TenantContext::new)
            .map_err(|error| unavailable(error.to_string()))?;
        let context = crate::session_handles::ResponsibilityContext::of(&self.state, &tenant);
        let resolution = crate::session_handles::resolve_reference_with(
            &self.state.db,
            &tenant,
            reference,
            &context,
        )
        .await
        .map_err(|error| unavailable(error.to_string()))?;
        let session_id = match resolution {
            SessionResolution::Found {
                session_id,
                superseded: false,
            } => session_id,
            // A released handle names the session that held it last; a
            // publisher addresses a live holder only.
            SessionResolution::Found {
                session_id,
                superseded: true,
            } => {
                return Err(SessionRefusal {
                    status: 410,
                    code: "session_handle_superseded".to_string(),
                    detail: format!(
                        "`{reference}` no longer names a live session: {session_id} held it last"
                    ),
                    body: None,
                });
            }
            SessionResolution::Ambiguous(candidates) => {
                return Err(SessionRefusal {
                    status: 409,
                    code: "ambiguous_session_reference".to_string(),
                    detail: format!("`{reference}` names more than one session"),
                    body: serde_json::to_value(&candidates).ok(),
                });
            }
            SessionResolution::NotFound => {
                return Err(SessionRefusal {
                    status: 404,
                    code: "session_not_found".to_string(),
                    detail: format!("`{reference}` names no session of this tenant"),
                    body: None,
                });
            }
            SessionResolution::ResponsibilityRefused(refusal) => {
                let status =
                    ah_rest_api_contract::ResponsibilityRefusal::status_for_code(&refusal.code)
                        .unwrap_or(404);
                return Err(SessionRefusal {
                    status,
                    code: refusal.code.clone(),
                    detail: refusal.message.clone(),
                    body: serde_json::to_value(&*refusal).ok(),
                });
            }
        };
        match crate::session_handles::session_of_tenant(&self.state.db, &tenant, &session_id).await
        {
            Ok(true) => Ok(session_id),
            Ok(false) => Err(SessionRefusal {
                status: 403,
                code: "session_in_another_tenant".to_string(),
                detail: format!(
                    "`{reference}` resolves to a session whose record is not this tenant's"
                ),
                body: None,
            }),
            Err(error) => Err(unavailable(error.to_string())),
        }
    }
}

/// Middleware that pulls the [`TenantContext`] inserted by the tenant
/// middleware (see `crate::middleware::tenant`) and re-exposes it as
/// [`TenantId`] so the notification-routing handlers can extract it
/// without taking a build-time dep on `ah-local-db`.
///
/// Also injects the [`CallingUser`]: the authenticated user the tenant
/// middleware resolved ([`AuthenticatedTenantPrincipal::user_id`], else the
/// verified JWT subject in [`RequestPrincipal`]), the same precedence the
/// feedback endpoint uses to record who answered. `None` in single-user mode,
/// where nothing authenticates the caller — and that absence is reported as
/// such downstream rather than replaced by a guess. The `/respond` handler
/// names this user as the responder of a `notification.responded` pointer
/// (Agent Notification Channel M7); A.2's inbox endpoints still accept an
/// explicit `?recipient_user=` query parameter as the recipient id.
///
/// A caller whose role only reads is marked [`OwnNotificationsOnly`]: it
/// acknowledges what is addressed to it and nothing else.
async fn inject_tenant_id(mut req: Request<Body>, next: Next) -> axum::response::Response {
    let Some(ctx) = req.extensions().get::<TenantContext>().cloned() else {
        // No tenant context means the request bypassed our middleware
        // stack — fail closed.
        return (StatusCode::INTERNAL_SERVER_ERROR, "missing tenant context").into_response();
    };
    let org_id = TenantId(ctx.org_id().as_str().to_string());
    let user_id = calling_user_id(
        req.extensions().get::<AuthenticatedTenantPrincipal>(),
        req.extensions().get::<RequestPrincipal>(),
    );
    let role = req
        .extensions()
        .get::<AuthenticatedTenantPrincipal>()
        .and_then(|principal| principal.role.as_deref());
    if crate::read_only_roles::only_reads(role) {
        req.extensions_mut().insert(OwnNotificationsOnly);
    }
    req.extensions_mut().insert(org_id);
    req.extensions_mut().insert(CallingUser { user_id });
    next.run(req).await
}

/// The authenticated caller's user id, as the tenant middleware resolved it.
fn calling_user_id(
    authenticated: Option<&AuthenticatedTenantPrincipal>,
    principal: Option<&RequestPrincipal>,
) -> Option<String> {
    authenticated.and_then(|principal| principal.user_id.clone()).or_else(|| {
        principal
            .and_then(|RequestPrincipal(claims)| claims.as_ref().map(|claims| claims.sub.clone()))
    })
}

/// The [`NotificationRouter`](ah_notification_routing::NotificationRouter)
/// that in-process publishers send through for `org_id`: the router a test or
/// embedder injected ([`AppState::suggestion_notifier`]), else one built over
/// the wired notification store, resolver and awaiters. `None` when no
/// notification store is wired (the OSS default on PostgreSQL), so the
/// publisher can say why nothing was pushed.
pub(crate) fn in_process_router(
    state: &AppState,
    org_id: &str,
) -> Option<std::sync::Arc<dyn ah_notification_routing::NotificationRouter>> {
    if let Some(router) = state.suggestion_notifier.clone() {
        return Some(router);
    }
    let (store, resolver) = (
        state.notification_routes.clone()?,
        state.notification_resolver.clone()?,
    );
    Some(std::sync::Arc::new(
        ah_notification_routing::BasicNotificationRouter::with_resolver_and_awaiters(
            store,
            state.notification_sinks.clone(),
            resolver,
            state.notification_awaiters.clone(),
            org_id.to_string(),
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The responder a `/respond` names is the authenticated user, and is
    /// absent — not invented — when nothing authenticated the caller.
    #[test]
    #[serial_test::parallel(env)]
    fn the_calling_user_is_the_authenticated_principal_or_nobody() {
        let authenticated = AuthenticatedTenantPrincipal {
            user_id: Some("alice@acme.dev".to_string()),
            role: None,
        };
        assert_eq!(
            calling_user_id(Some(&authenticated), Some(&RequestPrincipal(None))),
            Some("alice@acme.dev".to_string())
        );
        assert_eq!(
            calling_user_id(
                Some(&AuthenticatedTenantPrincipal::default()),
                Some(&RequestPrincipal(None))
            ),
            None,
            "single-user mode authenticates nobody"
        );
        assert_eq!(calling_user_id(None, None), None);
    }
}
