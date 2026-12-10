// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! axum handlers for the `/api/v1/notification-routes` REST surface.
//!
//! Wiring is performed by [`router`] which produces an
//! `axum::Router<NotificationRoutesState>` ready to be `nest`-ed under
//! `/api/v1` by the ah-rest-server.
//!
//! Tenant scoping: every handler extracts the tenant id from a
//! request-extension value of type [`TenantId`].  ah-rest-server inserts
//! that extension via its existing tenant-isolation middleware
//! (`TenantContext`); see `wire.rs` in the rest-server crate for the
//! glue that converts `TenantContext` → `TenantId`.

use crate::model::{
    Delivery, NewNotification, NewNotificationRoute, Notification, NotificationId,
    NotificationKind, NotificationKindMatcher, NotificationRecipient, NotificationRoute,
    NotificationRoutePatch, NotificationState, OwnerScope, ResponsePayload, RouteId,
};
use crate::person_answer::{
    PersonAnswerVia, PersonCredential, record_person_answer, redact_person_only_extras,
    requires_person_answer,
};
use crate::publish_await::PendingAwaitRegistry;
use crate::resolver::RouteResolver;
use crate::router::{
    BasicNotificationRouter, NotificationRouter, RouterError, record_level_triggered_response,
    record_response,
};
use crate::sink::SinkRegistry;
use crate::store::{ListNotificationsFilters, ListRoutesFilter, NotificationStore, StoreError};
use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

/// Tenant id pulled out of the request's auth context.  ah-rest-server
/// inserts this into request extensions via the tenant middleware; in
/// this crate it's intentionally a plain newtype so we don't take a
/// build-time dep on `ah-local-db::TenantContext`.
#[derive(Debug, Clone)]
pub struct TenantId(pub String);

/// Identifier of the AH user making the request, when available.
/// `None` in single-user mode or when the auth source doesn't expose a
/// user id.  Required for tighter authorization on `User`-scoped
/// routes; `Tenant`-scoped routes only need the tenant id.
#[derive(Debug, Clone, Default)]
pub struct CallingUser {
    pub user_id: Option<String>,
}

/// Application state held by the notification-routes handlers.
#[derive(Clone)]
pub struct NotificationRoutesState {
    pub store: Arc<NotificationStore>,
}

impl NotificationRoutesState {
    pub fn new(store: Arc<NotificationStore>) -> Self {
        Self { store }
    }
}

/// Build the `Router` exposing the A.1 endpoints.  Mount under
/// `/api/v1` from the rest-server's router builder.
pub fn router(state: NotificationRoutesState) -> Router {
    Router::new()
        .route("/notification-routes", post(create_route))
        .route("/notification-routes", get(list_routes))
        .route("/notification-routes/:id", get(get_route))
        .route("/notification-routes/:id", patch(update_route))
        .route("/notification-routes/:id", delete(delete_route))
        .with_state(state)
}

// ============================================================================
// Error envelope
// ============================================================================

/// JSON error body returned to the caller.  Mirrors the
/// `application/problem+json` shape the rest-server uses elsewhere so
/// existing client tooling can deserialize it without a special case.
#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
    detail: String,
    /// The refusal behind a coded error, when it has one of its own (a
    /// `ResponsibilityRefusal` with its candidates or last holder).
    #[serde(skip_serializing_if = "Option::is_none")]
    refusal: Option<serde_json::Value>,
}

/// A refusal with a machine-readable `code` of its own, beside the status:
/// the codes of `specs/Session-Handles.md` SH-AREQ9 for a responsibility
/// that names no session, and those of `specs/Notification-Routing.md`
/// § Publish from outside the substrate for a source token's refusals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodedRefusal {
    pub(crate) code: String,
    pub(crate) detail: String,
    pub(crate) refusal: Option<serde_json::Value>,
}

impl CodedRefusal {
    pub(crate) fn new(code: &str, detail: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            detail: detail.into(),
            refusal: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum HandlerError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("internal: {0}")]
    Internal(String),
    /// `401`: no credential, or one that authenticates nothing (a source
    /// token).
    #[error("unauthorized: {}", .0.detail)]
    Unauthorized(CodedRefusal),
    /// `403` with a code naming what was refused.
    #[error("forbidden: {}", .0.detail)]
    CodedForbidden(CodedRefusal),
    /// `404` with a code (`responsibility_not_bound`, `session_not_found`).
    #[error("not found: {}", .0.detail)]
    CodedNotFound(CodedRefusal),
    /// `409` (`ambiguous_responsibility`, `idempotency_key_in_use`, …).
    #[error("conflict: {}", .0.detail)]
    Conflict(CodedRefusal),
    /// `410` (`responsibility_without_live_holder`).
    #[error("gone: {}", .0.detail)]
    Gone(CodedRefusal),
    /// `422` (`responsibility_names_a_person`, `digest_needs_a_responsibility`).
    #[error("unprocessable: {}", .0.detail)]
    Unprocessable(CodedRefusal),
    /// `503`: the hub cannot do this at all (no session resolver wired).
    #[error("unavailable: {0}")]
    ServiceUnavailable(String),
}

impl IntoResponse for HandlerError {
    fn into_response(self) -> Response {
        let plain = |status: StatusCode, code: &str, detail: String| {
            (
                status,
                CodedRefusal {
                    code: code.to_string(),
                    detail,
                    refusal: None,
                },
            )
        };
        let (status, coded) = match self {
            Self::NotFound(d) => plain(StatusCode::NOT_FOUND, "not_found", d),
            Self::Forbidden(d) => plain(StatusCode::FORBIDDEN, "forbidden", d),
            Self::BadRequest(d) => plain(StatusCode::BAD_REQUEST, "bad_request", d),
            Self::Internal(d) => plain(StatusCode::INTERNAL_SERVER_ERROR, "internal", d),
            Self::ServiceUnavailable(d) => plain(StatusCode::SERVICE_UNAVAILABLE, "unavailable", d),
            Self::Unauthorized(c) => (StatusCode::UNAUTHORIZED, c),
            Self::CodedForbidden(c) => (StatusCode::FORBIDDEN, c),
            Self::CodedNotFound(c) => (StatusCode::NOT_FOUND, c),
            Self::Conflict(c) => (StatusCode::CONFLICT, c),
            Self::Gone(c) => (StatusCode::GONE, c),
            Self::Unprocessable(c) => (StatusCode::UNPROCESSABLE_ENTITY, c),
        };
        let body = ErrorBody {
            error: coded.code,
            detail: coded.detail,
            refusal: coded.refusal,
        };
        let mut response = (status, Json(body)).into_response();
        if status == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                axum::http::header::WWW_AUTHENTICATE,
                axum::http::HeaderValue::from_static("Bearer"),
            );
        }
        response
    }
}

impl From<StoreError> for HandlerError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::RouteNotFound(id) => Self::NotFound(format!("route {id} not found")),
            StoreError::RouteTenantMismatch(_) => {
                // Don't disclose existence to other tenants; surface as 404
                // here.  Cross-tenant attempts to MODIFY (PATCH/DELETE) go
                // through a separate code path below that surfaces as 403
                // after a successful tenant-scoped lookup.
                Self::NotFound("route not found".to_string())
            }
            StoreError::UnknownSinkKind(s) => Self::BadRequest(format!("unknown sink_kind: {s}")),
            StoreError::UnknownFanout(s) => Self::BadRequest(format!("unknown fanout: {s}")),
            StoreError::UnknownOwnerScope(s) => {
                Self::BadRequest(format!("unknown owner_scope: {s}"))
            }
            StoreError::Blob(msg) => Self::Internal(format!("blob (de)serialization: {msg}")),
            StoreError::NotificationNotFound(id) => {
                Self::NotFound(format!("notification {id} not found"))
            }
            StoreError::DeliveryNotFound(id) => Self::NotFound(format!("delivery {id} not found")),
            StoreError::UnknownEnum { column, value } => {
                Self::Internal(format!("unknown enum value in {column}: {value}"))
            }
            StoreError::SourceTokenNameTaken(name) => Self::Conflict(CodedRefusal::new(
                "source_token_name_taken",
                format!("a source token named `{name}` is already issued"),
            )),
            StoreError::Db(e) => Self::Internal(format!("database: {e}")),
        }
    }
}

// ============================================================================
// Authorization helpers
// ============================================================================

/// Enforce CRUD authorization on a route body for the calling user.
///
///   * `User` scope: `owner_id` must equal the calling user id; in
///     single-user mode (no user id), all `User` routes are allowed
///     (back-compat with the existing single-user surface).
///   * `Tenant` scope: any caller in the tenant may CRUD (admin gating
///     lives at the middleware layer; A.1 doesn't introduce a new
///     role).
///   * `DelegatedAgent` scope: the calling user must own the delegated
///     agent.  The full ownership check requires the Delegated-Agent
///     layer; until then any caller in the tenant may CRUD (the spec
///     notes the deeper check arrives with that layer).
///   * `BuiltInDefault` scope: NOT writable from REST — built-ins are
///     shipped in code (see A.3).
fn authorize_route_mutation(
    scope: OwnerScope,
    owner_id: &str,
    caller: &CallingUser,
) -> Result<(), HandlerError> {
    match scope {
        OwnerScope::User => {
            if let Some(uid) = caller.user_id.as_deref() {
                if uid != owner_id {
                    return Err(HandlerError::Forbidden(
                        "cannot modify another user's route".to_string(),
                    ));
                }
            }
            Ok(())
        }
        OwnerScope::Tenant | OwnerScope::DelegatedAgent => {
            // Tenant gate is enforced by the tenant middleware; deeper
            // delegated-agent ownership check lands with the Delegated
            // Agent layer.
            Ok(())
        }
        OwnerScope::BuiltInDefault => Err(HandlerError::Forbidden(
            "BuiltInDefault routes are not writable via REST".to_string(),
        )),
    }
}

// ============================================================================
// Handlers
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct ListRoutesQuery {
    /// `scope=user|tenant|delegated_agent|builtin`
    pub scope: Option<String>,
    pub owner_id: Option<String>,
    pub enabled: Option<bool>,
}

async fn create_route(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<NotificationRoutesState>,
    Json(body): Json<NewNotificationRoute>,
) -> Result<(StatusCode, Json<NotificationRoute>), HandlerError> {
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    if body.owner_id.is_empty() {
        return Err(HandlerError::BadRequest(
            "owner_id must not be empty".to_string(),
        ));
    }
    authorize_route_mutation(body.owner_scope, &body.owner_id, &caller)?;
    let created = state.store.create_route(&tenant.0, body).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn list_routes(
    Extension(tenant): Extension<TenantId>,
    State(state): State<NotificationRoutesState>,
    Query(q): Query<ListRoutesQuery>,
) -> Result<Json<Vec<NotificationRoute>>, HandlerError> {
    let owner_scope = match q.scope.as_deref() {
        None => None,
        Some(s) => Some(
            OwnerScope::from_str_db(s)
                .ok_or_else(|| HandlerError::BadRequest(format!("unknown scope: {s}")))?,
        ),
    };
    let filter = ListRoutesFilter {
        owner_scope,
        owner_id: q.owner_id,
        enabled: q.enabled,
    };
    let routes = state.store.list_routes(&tenant.0, &filter).await?;
    Ok(Json(routes))
}

async fn get_route(
    Extension(tenant): Extension<TenantId>,
    State(state): State<NotificationRoutesState>,
    Path(id_str): Path<String>,
) -> Result<Json<NotificationRoute>, HandlerError> {
    let id = parse_route_id(&id_str)?;
    let route = state.store.get_route(&tenant.0, id).await?;
    Ok(Json(route))
}

async fn update_route(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<NotificationRoutesState>,
    Path(id_str): Path<String>,
    Json(patch): Json<NotificationRoutePatch>,
) -> Result<Json<NotificationRoute>, HandlerError> {
    let id = parse_route_id(&id_str)?;
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    // Load existing for the auth check.  Map tenant mismatch → 403
    // (existence WAS confirmed in another tenant).
    let existing = match state.store.get_route(&tenant.0, id).await {
        Ok(r) => r,
        Err(StoreError::RouteTenantMismatch(_)) => {
            return Err(HandlerError::Forbidden(
                "route belongs to another tenant".to_string(),
            ));
        }
        Err(e) => return Err(HandlerError::from(e)),
    };
    authorize_route_mutation(existing.owner_scope, &existing.owner_id, &caller)?;
    let updated = state.store.update_route(&tenant.0, id, patch).await?;
    Ok(Json(updated))
}

async fn delete_route(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<NotificationRoutesState>,
    Path(id_str): Path<String>,
) -> Result<StatusCode, HandlerError> {
    let id = parse_route_id(&id_str)?;
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    let existing = match state.store.get_route(&tenant.0, id).await {
        Ok(r) => r,
        Err(StoreError::RouteTenantMismatch(_)) => {
            return Err(HandlerError::Forbidden(
                "route belongs to another tenant".to_string(),
            ));
        }
        Err(e) => return Err(HandlerError::from(e)),
    };
    authorize_route_mutation(existing.owner_scope, &existing.owner_id, &caller)?;
    state.store.delete_route(&tenant.0, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn parse_route_id(s: &str) -> Result<RouteId, HandlerError> {
    Uuid::parse_str(s).map_err(|_| HandlerError::BadRequest(format!("invalid route id: {s}")))
}

fn parse_notification_id(s: &str) -> Result<NotificationId, HandlerError> {
    Uuid::parse_str(s)
        .map_err(|_| HandlerError::BadRequest(format!("invalid notification id: {s}")))
}

/// Whether `caller` may read or act on a notification addressed to
/// `recipient` (Security: notification recipient check).
///
/// An authenticated caller reads and acts on the notifications addressed to
/// them only: a notification addressed to another user is not theirs to list,
/// read, acknowledge, answer or reassign. A single-user daemon authenticates
/// no user (`user_id` is `None`); there the request names the recipient, as
/// `?recipient_user=` does (`specs/Notification-Routing.md` § Push
/// subscriptions), so nothing narrows it. A role, service or session
/// recipient is not a user's own inbox, and the calling user carries no role
/// to compare it with; those stay with the tenant gate (and a person-answered
/// request with the person's credential, `crate::person_answer`). The spec
/// states no admin rule for these routes, so none is granted here.
fn caller_may_access(caller: &CallingUser, recipient: &NotificationRecipient) -> bool {
    match (caller.user_id.as_deref(), recipient) {
        (None, _) => true,
        (Some(me), NotificationRecipient::User(user)) => me == user,
        (
            Some(_),
            NotificationRecipient::Role { .. }
            | NotificationRecipient::Service { .. }
            | NotificationRecipient::Session { .. },
        ) => true,
    }
}

/// Load notification `id` of `org_id` for `caller`: `404` when it does not
/// exist, and the same `404` when it is another user's
/// ([`caller_may_access`]), so an id never tells a caller that someone else's
/// notification exists (as another user's push subscription id is answered,
/// `specs/Notification-Routing.md` § Push subscriptions). The refusal is
/// audited.
async fn load_notification_for_caller(
    state: &NotificationApiState,
    org_id: &str,
    id: NotificationId,
    caller: &CallingUser,
    operation: &'static str,
) -> Result<Notification, HandlerError> {
    let not_found = || HandlerError::NotFound(format!("notification {id} not found"));
    let notif = state.store.get_notification(org_id, id).await?.ok_or_else(not_found)?;
    if !caller_may_access(caller, &notif.recipient) {
        tracing::warn!(
            target: "ah_audit",
            event = "notification_recipient_refused",
            notification_id = %id,
            operation,
            "refused a caller access to a notification addressed to another user"
        );
        return Err(not_found());
    }
    Ok(notif)
}

// ============================================================================
// A.2 — /api/v1/notifications surface
// ============================================================================

impl From<RouterError> for HandlerError {
    fn from(err: RouterError) -> Self {
        match err {
            RouterError::Store(s) => HandlerError::from(s),
            RouterError::AllSinksFailed(msg) => HandlerError::Internal(msg),
            RouterError::NoSinkSelected(id) => {
                HandlerError::Internal(format!("no sink selected for notification {id}"))
            }
            RouterError::Resolver(msg) => HandlerError::Internal(format!("route resolver: {msg}")),
            RouterError::Timeout(id) => {
                HandlerError::BadRequest(format!("publish_and_await timeout for notification {id}"))
            }
            RouterError::Cancelled(msg) => {
                HandlerError::BadRequest(format!("publish_and_await cancelled: {msg}"))
            }
            RouterError::ExpectResponseRequired(id) => HandlerError::BadRequest(format!(
                "publish_and_await requires expect_response=true (notification {id})"
            )),
            error @ RouterError::PersonAnswerRequired(_) => {
                HandlerError::Forbidden(error.to_string())
            }
            RouterError::PersonAnswerUnavailable(msg) => {
                HandlerError::BadRequest(format!("cannot record the person's answer: {msg}"))
            }
        }
    }
}

/// Application state for the `/api/v1/notifications*` endpoints.
///
/// Bundles the store + sink registry + resolver + awaiters registry so
/// handlers can build a `BasicNotificationRouter` per request without
/// threading dependencies through the function signatures.  Cheap to
/// clone — every field is `Arc`-shared.
#[derive(Clone)]
pub struct NotificationApiState {
    pub store: Arc<NotificationStore>,
    pub registry: SinkRegistry,
    /// A.3 route resolver.  When `None`, the [`BasicNotificationRouter`]
    /// constructed per request falls back to its own resolver built from
    /// the store.  Tests that want to drive the resolver with a custom
    /// built-in route set can wire a resolver here.
    pub resolver: Option<Arc<RouteResolver>>,
    /// A.6 in-flight `publish_and_await` registry.  Shared between every
    /// `BasicNotificationRouter` instance the handlers construct, so a
    /// `/respond` arriving on one request can resolve a
    /// `publish_and_await` future started on another.  When `None`, the
    /// REST surface still works for fire-and-forget publishes; only
    /// `publish_and_await` callers see awareness of awaiter resolution.
    pub awaiters: Arc<PendingAwaitRegistry>,
    /// Resolves a session recipient's reference at publish
    /// ([`crate::source_publish`]). `None`: a session recipient is refused
    /// `503`, as on a hub that serves no session store.
    pub session_resolver: Option<Arc<dyn crate::source_publish::SessionRecipientResolver>>,
    /// Told when the digests of a responsibility change (one published,
    /// acknowledged or answered), so the holder's standing entry is restated
    /// (Agent-Notification-Channel.md ANC-AREQ3,
    /// [`crate::agent_session_duties`]). `None`: the digest stays `pending`
    /// on the hub and reaches no queue.
    pub holder_feed: Option<Arc<dyn crate::agent_session_duties::HolderFeed>>,
}

impl NotificationApiState {
    /// This state, resolving session recipients with `resolver`.
    #[must_use]
    pub fn with_session_resolver(
        mut self,
        resolver: Arc<dyn crate::source_publish::SessionRecipientResolver>,
    ) -> Self {
        self.session_resolver = Some(resolver);
        self
    }

    /// This state, restating a responsibility's standing entry through
    /// `feed` when its digests change.
    #[must_use]
    pub fn with_holder_feed(
        mut self,
        feed: Arc<dyn crate::agent_session_duties::HolderFeed>,
    ) -> Self {
        self.holder_feed = Some(feed);
        self
    }

    /// Build a state with the default resolver (the router will build
    /// one from the store on each publish) and a fresh awaiters
    /// registry.
    pub fn new(store: Arc<NotificationStore>, registry: SinkRegistry) -> Self {
        Self {
            store,
            registry,
            resolver: None,
            awaiters: Arc::new(PendingAwaitRegistry::new()),
            session_resolver: None,
            holder_feed: None,
        }
    }

    /// Build a state with an explicit resolver.  Used by the rest-server
    /// boot path so resolver construction (including built-in route
    /// vector allocation) happens once at startup rather than per
    /// request.
    pub fn with_resolver(
        store: Arc<NotificationStore>,
        registry: SinkRegistry,
        resolver: Arc<RouteResolver>,
    ) -> Self {
        Self {
            store,
            registry,
            resolver: Some(resolver),
            awaiters: Arc::new(PendingAwaitRegistry::new()),
            session_resolver: None,
            holder_feed: None,
        }
    }

    /// Build a state with an explicit resolver + awaiters registry —
    /// used by the rest-server boot path so the registry shared between
    /// in-process `publish_and_await` callers and the REST `/respond`
    /// handler is the same `Arc`.
    pub fn with_resolver_and_awaiters(
        store: Arc<NotificationStore>,
        registry: SinkRegistry,
        resolver: Arc<RouteResolver>,
        awaiters: Arc<PendingAwaitRegistry>,
    ) -> Self {
        Self {
            store,
            registry,
            resolver: Some(resolver),
            awaiters,
            session_resolver: None,
            holder_feed: None,
        }
    }
}

/// Build the axum router for `/api/v1/notifications*`.  Mount with the
/// same prefix the route-config router uses.
pub fn notifications_router(state: NotificationApiState) -> Router {
    Router::new()
        .route("/notifications", post(create_notification))
        .route("/notifications", get(list_notifications))
        .route("/notifications/:id", get(get_notification))
        .route(
            "/notifications/:id/deliveries",
            get(get_notification_deliveries),
        )
        .route(
            "/notifications/:id/correlated",
            get(get_correlated_notifications),
        )
        .route(
            "/notifications/:id/acknowledge",
            post(acknowledge_notification),
        )
        // A.6: typed response + reassign endpoints.
        .route("/notifications/:id/respond", post(respond_notification))
        .route("/notifications/:id/reassign", post(reassign_notification))
        // Publish from outside the substrate: the operator's source tokens.
        .route(
            "/notification-source-tokens",
            post(crate::source_publish::create_source_token),
        )
        .route(
            "/notification-source-tokens",
            get(crate::source_publish::list_source_tokens),
        )
        .route(
            "/notification-source-tokens/:name",
            delete(crate::source_publish::revoke_source_token),
        )
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Response envelope shapes
// ---------------------------------------------------------------------------

/// Single-notification GET envelope: notification + embedded deliveries.
#[derive(Debug, Serialize)]
struct NotificationWithDeliveries {
    #[serde(flatten)]
    notification: Notification,
    deliveries: Vec<Delivery>,
}

/// Query parameters for `GET /api/v1/notifications`.
#[derive(Debug, Default, Deserialize)]
pub struct ListNotificationsQuery {
    /// RFC3339 timestamp (inclusive lower bound on `created_at`).
    pub since: Option<DateTime<Utc>>,
    /// RFC3339 timestamp (exclusive upper bound on `created_at`).
    pub until: Option<DateTime<Utc>>,
    /// One of: `pending|routing|delivering|awaiting_response|completed|failed|expired`.
    pub state: Option<String>,
    /// NotificationKind variant names (PascalCase, matches the JSON wire
    /// format), comma-separated: rows of any of them. Applied before
    /// `limit`.
    pub kind: Option<String>,
    /// `true`: only notifications still open (not completed, failed,
    /// expired or retracted). Applied before `limit`, so a client listing
    /// what waits (the WebUI's and `ah inbox list`'s handoffs) is not
    /// crowded out by answered rows.
    #[serde(default)]
    pub open: bool,
    /// Override the default page size ([`crate::DEFAULT_LIST_LIMIT`]).
    pub limit: Option<u32>,
    /// Recipient user id override.  Defaults to the calling user.  In
    /// A.2's single-user mode we accept the explicit query parameter so
    /// integration tests can list a different user's inbox without an
    /// auth handshake.
    pub recipient_user: Option<String>,
    /// List the inbox of a role of the caller's organization instead of a
    /// user's (`operator`: where browser handoffs and the other
    /// operator-facing requests are addressed). The person's signed-in WebUI
    /// lists the handoffs it shows this way; the rows are redacted as for
    /// any other caller without the person's credential.
    pub recipient_role: Option<String>,
}

/// Optional body for `POST /api/v1/notifications/{id}/acknowledge`.
#[derive(Debug, Default, Deserialize)]
pub struct AcknowledgeBody {
    /// Hint identifying which delivery to acknowledge when a
    /// notification was fanned out across multiple sinks.  When
    /// omitted, the store picks the first non-terminal `Delivered`
    /// row.
    pub sink_id_hint: Option<String>,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn create_notification(
    Extension(tenant): Extension<TenantId>,
    State(state): State<NotificationApiState>,
    headers: axum::http::HeaderMap,
    Json(mut body): Json<NewNotification>,
) -> Result<(StatusCode, Json<Notification>), HandlerError> {
    // Authentication authorizes publishing, not claiming that AH authored the
    // payload. The request's source and trust fields are both caller-controlled.
    // Only internal Rust publishers can vouch for substrate-authored prose.
    body.trust = crate::model::Trust::External;
    // Publish from outside the substrate: a session recipient, or any
    // request presenting a source token, goes through the token's checks
    // (`crate::source_publish`), which need a token even on tenant zero's
    // open path.
    let token = crate::source_publish::authenticate_presented(&state, &tenant.0, &headers).await?;
    if token.is_some() || matches!(body.recipient, NotificationRecipient::Session { .. }) {
        return crate::source_publish::publish_from_outside(&state, &tenant.0, token, body).await;
    }
    // Without a token, nothing may claim to be one, and a kind that must
    // never page a person is refused for a person's recipient.
    if matches!(
        body.source,
        crate::model::NotificationSource::ExternalService { .. }
    ) {
        return Err(HandlerError::BadRequest(
            "source external_service is set by the hub from a source token, never by the body"
                .to_string(),
        ));
    }
    if body.kind.default_expiry().is_some() {
        return Err(HandlerError::Unprocessable(CodedRefusal::new(
            "digest_needs_a_responsibility",
            format!(
                "`{}` is published with a source token to `responsibility:<label>` only",
                crate::store::notification_kind_as_str(body.kind)
            ),
        )));
    }
    let router = build_router(&state, &tenant.0);
    let notif = router.publish(body).await?;
    Ok((StatusCode::CREATED, Json(notif)))
}

/// Build a per-request [`BasicNotificationRouter`] from the shared
/// [`NotificationApiState`].  Threads the awaiters registry through so
/// in-process `publish_and_await` callers + the REST `/respond` handler
/// hit the same `Arc`.
pub(crate) fn build_router(state: &NotificationApiState, org_id: &str) -> BasicNotificationRouter {
    match state.resolver.as_ref() {
        Some(resolver) => BasicNotificationRouter::with_resolver_and_awaiters(
            state.store.clone(),
            state.registry.clone(),
            resolver.clone(),
            state.awaiters.clone(),
            org_id.to_string(),
        ),
        None => {
            let resolver = Arc::new(RouteResolver::new(state.store.clone()));
            BasicNotificationRouter::with_resolver_and_awaiters(
                state.store.clone(),
                state.registry.clone(),
                resolver,
                state.awaiters.clone(),
                org_id.to_string(),
            )
        }
    }
}

async fn list_notifications(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    person: Option<Extension<PersonCredential>>,
    State(state): State<NotificationApiState>,
    Query(q): Query<ListNotificationsQuery>,
) -> Result<Json<Vec<Notification>>, HandlerError> {
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();

    // Resolve recipient: prefer explicit ?recipient_user= query param;
    // else fall back to the calling user; else fail with 400 (we don't
    // surface a tenant-wide inbox at A.2's scope — would leak rows).
    let recipient = match (q.recipient_role.as_deref(), q.recipient_user.clone()) {
        (Some(_), Some(_)) => {
            return Err(HandlerError::BadRequest(
                "supply ?recipient_role= or ?recipient_user=, not both".to_string(),
            ));
        }
        (Some(role), None) => {
            if role.is_empty() || role.len() > 64 || role.chars().any(char::is_control) {
                return Err(HandlerError::BadRequest(format!("invalid role: {role:?}")));
            }
            NotificationRecipient::Role {
                org_id: tenant.0.clone(),
                role: role.to_string(),
            }
        }
        (None, user) => {
            // An authenticated caller lists their own inbox only: naming
            // another user is refused, as on the push routes
            // ([`caller_may_access`]).
            if let (Some(me), Some(named)) = (caller.user_id.as_deref(), user.as_deref()) {
                if me != named {
                    tracing::warn!(
                        target: "ah_audit",
                        event = "notification_recipient_refused",
                        operation = "list",
                        "refused a caller the listing of another user's inbox"
                    );
                    return Err(HandlerError::Forbidden(
                        "a user lists only their own notifications".to_string(),
                    ));
                }
            }
            let recipient_id = user.or_else(|| caller.user_id.clone()).ok_or_else(|| {
                HandlerError::BadRequest(
                    "no recipient: supply ?recipient_user=<id>, ?recipient_role=<role> or \
                     authenticate as a user"
                        .to_string(),
                )
            })?;
            NotificationRecipient::User(recipient_id)
        }
    };

    let state_filter = match q.state.as_deref() {
        None => None,
        Some(s) => Some(
            NotificationState::from_str_db(s)
                .ok_or_else(|| HandlerError::BadRequest(format!("unknown state: {s}")))?,
        ),
    };
    let kind_filter = match q.kind.as_deref() {
        None => None,
        Some(s) => {
            let kinds = s
                .split(',')
                .map(str::trim)
                .filter(|kind| !kind.is_empty())
                .map(parse_kind)
                .collect::<Result<Vec<_>, _>>()?;
            if kinds.is_empty() {
                return Err(HandlerError::BadRequest("empty ?kind=".to_string()));
            }
            Some(NotificationKindMatcher::AnyOf(kinds))
        }
    };

    let filters = ListNotificationsFilters {
        since: q.since,
        until: q.until,
        state: state_filter,
        open_only: q.open,
        kind: kind_filter,
        limit: q.limit,
        any_session_of_reference: false,
    };
    let mut rows = state.store.list_notifications(&tenant.0, &recipient, &filters).await?;
    if person.is_none() {
        // The handoff secret (the remote view's token) reaches the person's
        // delivery only (crate::person_answer).
        rows.iter_mut().for_each(redact_person_only_extras);
    }
    Ok(Json(rows))
}

async fn get_notification(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    person: Option<Extension<PersonCredential>>,
    State(state): State<NotificationApiState>,
    Path(id_str): Path<String>,
) -> Result<Json<NotificationWithDeliveries>, HandlerError> {
    let id = parse_notification_id(&id_str)?;
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    let mut notif = load_notification_for_caller(&state, &tenant.0, id, &caller, "get").await?;
    if person.is_none() {
        redact_person_only_extras(&mut notif);
    }
    let deliveries = state.store.list_deliveries(id).await?;
    Ok(Json(NotificationWithDeliveries {
        notification: notif,
        deliveries,
    }))
}

/// `GET /api/v1/notifications/{id}/correlated`: the notification and the
/// earlier ones printed with it that are still open, oldest first. For a
/// session recipient those are every one of its kind addressed to the same
/// reference (Agent-Notification-Channel.md ANC-AREQ3: every unacknowledged
/// digest of the responsibility, before and after a relaunch); otherwise
/// those of its correlation (same recipient, same `correlation_id`), and
/// just the notification when it has no `correlation_id`. What `ah notify show` prints
/// (`specs/Notification-Routing.md` § Publish from outside the substrate,
/// "What the agent sees"). Reads only.
async fn get_correlated_notifications(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    person: Option<Extension<PersonCredential>>,
    State(state): State<NotificationApiState>,
    Path(id_str): Path<String>,
) -> Result<Json<Vec<Notification>>, HandlerError> {
    let id = parse_notification_id(&id_str)?;
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    // The earlier rows listed below share this one's recipient, so the
    // check on it covers them.
    let notif = load_notification_for_caller(&state, &tenant.0, id, &caller, "correlated").await?;
    // The earlier open notifications printed with it: for a session
    // recipient, every one of its kind addressed to the same reference,
    // whichever session the reference resolved to then (ANC-AREQ3: "every
    // unacknowledged digest of that responsibility", including those
    // published before its holder was relaunched); otherwise those of the
    // same correlation. Bounded by `until` in SQL, so a page of newer rows
    // never hides an older one.
    let is_session = matches!(notif.recipient, NotificationRecipient::Session { .. });
    let correlation = notif.correlation_id.clone();
    let mut rows = if !is_session && correlation.is_none() {
        vec![notif]
    } else {
        let filters = ListNotificationsFilters {
            open_only: true,
            until: Some(notif.created_at + chrono::Duration::milliseconds(1)),
            kind: is_session.then(|| NotificationKindMatcher::AnyOf(vec![notif.kind])),
            limit: Some(crate::DEFAULT_LIST_LIMIT),
            any_session_of_reference: is_session,
            ..ListNotificationsFilters::default()
        };
        let mut earlier: Vec<Notification> = state
            .store
            .list_notifications(&tenant.0, &notif.recipient, &filters)
            .await?
            .into_iter()
            .filter(|row| {
                row.id != notif.id
                    && row.created_at <= notif.created_at
                    && (is_session || row.correlation_id == correlation)
            })
            .collect();
        earlier.push(notif);
        earlier.sort_by_key(|row| (row.created_at, row.id));
        earlier
    };
    if person.is_none() {
        rows.iter_mut().for_each(redact_person_only_extras);
    }
    Ok(Json(rows))
}

async fn get_notification_deliveries(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<NotificationApiState>,
    Path(id_str): Path<String>,
) -> Result<Json<Vec<Delivery>>, HandlerError> {
    let id = parse_notification_id(&id_str)?;
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    // Existence check (also enforces tenant and recipient scoping).
    load_notification_for_caller(&state, &tenant.0, id, &caller, "deliveries").await?;
    let deliveries = state.store.list_deliveries(id).await?;
    Ok(Json(deliveries))
}

async fn acknowledge_notification(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    person: Option<Extension<PersonCredential>>,
    State(state): State<NotificationApiState>,
    Path(id_str): Path<String>,
    body: Option<Json<AcknowledgeBody>>,
) -> Result<StatusCode, HandlerError> {
    let id = parse_notification_id(&id_str)?;
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    // Existence check first so we don't ack a missing row silently, nor
    // another user's.
    let notif = load_notification_for_caller(&state, &tenant.0, id, &caller, "acknowledge").await?;
    // Acknowledging moves a delivery to a terminal state: on a request only
    // the person answers, that would take it out of the person's inbox, so
    // it is the person's to do.
    if requires_person_answer(&notif) && person.is_none() {
        tracing::warn!(
            target: "ah_audit",
            event = "person_answer_acknowledge_refused",
            notification_id = %id,
            "refused to acknowledge a person-answered request without the person's credential"
        );
        return Err(HandlerError::Forbidden(
            "this request is the person's: acknowledge it from the signed-in inbox".to_string(),
        ));
    }
    let hint = body.and_then(|Json(b)| b.sink_id_hint);
    state
        .store
        .acknowledge_notification(&tenant.0, id, caller.user_id.as_deref(), hint.as_deref())
        .await?;
    // An acknowledged digest leaves its responsibility's count: the holder's
    // standing entry is replaced with the new count, or retracted at zero
    // (Agent-Notification-Channel.md ANC-AREQ3).
    if let (Some(feed), Some(reference)) = (
        state.holder_feed.as_ref(),
        crate::agent_session_duties::digest_reference(&notif),
    ) {
        feed.restate(&tenant.0, reference);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Parse a NotificationKind from the PascalCase wire form (matches the
/// derive(Serialize) output).  Lives in handlers because the store
/// layer doesn't deal in user-supplied strings.
fn parse_kind(s: &str) -> Result<NotificationKind, HandlerError> {
    serde_json::from_value::<NotificationKind>(serde_json::Value::String(s.to_string()))
        .map_err(|_| HandlerError::BadRequest(format!("unknown notification kind: {s}")))
}

// ============================================================================
// A.6 — typed response + reassignment endpoints
// ============================================================================

/// Body for `POST /api/v1/notifications/{id}/reassign`.
#[derive(Debug, Deserialize)]
pub struct ReassignBody {
    pub recipient: NotificationRecipient,
}

/// `POST /api/v1/notifications/{id}/respond` — typed response handler.
///
/// 1. Validates the body against the notification's `response_schema`
///    (when present) via [`crate::handlers::validate_response_payload`].
/// 2. Calls [`record_response`] to transition the responder delivery
///    to Responded, retract siblings, and transition the parent to
///    Completed.
/// 3. Resolves any pending `publish_and_await` future for this
///    notification id.
///
/// Returns 200 with the resolved notification + response; 400 when
/// schema validation fails; 409 when the notification is already
/// terminal.
async fn respond_notification(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    person: Option<Extension<PersonCredential>>,
    State(state): State<NotificationApiState>,
    Path(id_str): Path<String>,
    Json(body): Json<ResponsePayload>,
) -> Result<Response, HandlerError> {
    let id = parse_notification_id(&id_str)?;

    // Existence check: and only the recipient answers it.
    let calling = caller.as_ref().map(|Extension(c)| c.clone()).unwrap_or_default();
    let notif = load_notification_for_caller(&state, &tenant.0, id, &calling, "respond").await?;

    // Schema validation when the notification carries a response_schema.
    if let Some(schema) = notif.response_schema.as_ref() {
        validate_response_payload(schema, &body)
            .map_err(|msg| HandlerError::BadRequest(format!("response schema mismatch: {msg}")))?;
    }

    // Run the state machine transition.  Level-triggered items (e.g.
    // `ResourceCleanupSuggested`) are a live mirror of a standing
    // condition: a response is an action on the *current* condition, not a
    // terminal acknowledgement, so the parent must NOT be driven to
    // `Completed` — it persists as the mirror of the remaining condition
    // (the daemon-side consumer that owns the substrate providers picks up
    // the recorded response, executes it, and republishes the remainder).
    let resolved = if requires_person_answer(&notif) {
        // A request only the person answers (a browser handoff): the REST
        // layer must have authenticated a person's UI credential. An agent's
        // credential (session or SDK token), or none at all, is refused and
        // audited, and the request stays open (crate::person_answer).
        let Some(Extension(person)) = person else {
            tracing::warn!(
                target: "ah_audit",
                event = "person_answer_refused",
                notification_id = %id,
                "refused /respond without a person's credential on a request only the person answers"
            );
            return Err(HandlerError::Forbidden(format!(
                "notification {id} is answered only by the person: sign in to the inbox (the \
                 desktop app, or `ah webui --open`) and answer it there, or finish in the live \
                 page's remote view"
            )));
        };
        record_person_answer(
            state.store.as_ref(),
            &state.registry,
            &tenant.0,
            id,
            body,
            PersonAnswerVia::Inbox,
            &person.responder,
        )
        .await?
    } else if notif.kind.is_level_triggered() {
        record_level_triggered_response(
            state.store.as_ref(),
            &state.registry,
            &tenant.0,
            id,
            body,
            None,
        )
        .await?
    } else {
        record_response(
            state.store.as_ref(),
            &state.registry,
            &tenant.0,
            id,
            body,
            None,
        )
        .await?
    };
    let Some(resolved) = resolved else {
        // Notification already in terminal state.
        return Ok((
            StatusCode::CONFLICT,
            Json(ErrorBody {
                error: "conflict".to_string(),
                refusal: None,
                detail: format!(
                    "notification {id} is already in a terminal state and cannot accept a response"
                ),
            }),
        )
            .into_response());
    };

    // A digest answered here leaves its responsibility's count, as an
    // acknowledged one does (Agent-Notification-Channel.md ANC-AREQ3).
    if let (Some(feed), Some(reference)) = (
        state.holder_feed.as_ref(),
        crate::agent_session_duties::digest_reference(&notif),
    ) {
        feed.restate(&tenant.0, reference);
    }

    // Wake the in-flight publish_and_await awaiter (no-op when no
    // awaiter is registered for this id).
    let consumed_by_awaiter = state.awaiters.resolve(id, resolved.clone());

    // Agent Notification Channel M7, class 3: a human's response to a
    // notification an agent raised is a message addressed to that agent.
    // When an awaiter consumed it, the raising command is still blocked on
    // it and hands the answer back itself, so a pointer on the queue would
    // tell the agent twice. Otherwise nothing else will ever tell it — the
    // response would sit in `notification_deliveries` unread — so the
    // raising session's queue gets a pointer: who, which notification, and
    // the command that reads the response. Never the response itself.
    if !consumed_by_awaiter {
        let responder = crate::agent_event_pointer::Responder::from_user_id(
            caller.as_ref().and_then(|Extension(caller)| caller.user_id.as_deref()),
        );
        match crate::agent_session_inbound::publish_response_to_raising_session(
            state.store.as_ref(),
            &tenant.0,
            &resolved,
            responder,
        )
        .await
        {
            Ok(Some(event)) => tracing::debug!(
                component = "ah-notification-routing",
                operation = "respond_notification",
                notification_id = %id,
                event_id = event.id,
                "published notification.responded to the raising session"
            ),
            Ok(None) => {}
            // Recording the response is the work; a failed pointer must not
            // turn an answered notification into a failed request.
            Err(error) => tracing::warn!(
                component = "ah-notification-routing",
                operation = "respond_notification",
                notification_id = %id,
                "could not publish notification.responded to the raising session: {error}"
            ),
        }
    }

    // Body: include the resolved notification + response for
    // observability.  The notification subset already carries `state =
    // completed`; the response field round-trips the caller's body
    // (handy when the caller wants to confirm what was recorded).
    let body = serde_json::json!({
        "notification": resolved.notification,
        "response": resolved.response,
        "responded_via_sink": resolved.responded_via_sink,
        "responded_at": resolved.responded_at,
    });
    Ok((StatusCode::OK, Json(body)).into_response())
}

/// `POST /api/v1/notifications/{id}/reassign` — recipient transfer.
///
/// 1. Loads the notification.  Errors with 409 when it's already
///    terminal.
/// 2. Updates the notification's recipient via the store.
/// 3. Marks every non-terminal Delivery as Superseded.
/// 4. Re-runs the resolver against the new recipient, creates fresh
///    Delivery rows for each picked sink, and calls `Sink::deliver`.
/// 5. Returns the refreshed notification (with the new recipient) so
///    the WebUI can deep-link to the new deliveries list.
async fn reassign_notification(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    person: Option<Extension<PersonCredential>>,
    State(state): State<NotificationApiState>,
    Path(id_str): Path<String>,
    Json(body): Json<ReassignBody>,
) -> Result<Response, HandlerError> {
    let id = parse_notification_id(&id_str)?;
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    // Only the current recipient hands a notification on.
    let notif = load_notification_for_caller(&state, &tenant.0, id, &caller, "reassign").await?;
    // Moving a request only the person answers moves its deliveries, and the
    // response below carries the request: only the person may do it, as only
    // they may answer it (crate::person_answer). Otherwise any caller could
    // send it to a recipient whose routes it wrote, or read the secret back.
    if requires_person_answer(&notif) && person.is_none() {
        tracing::warn!(
            target: "ah_audit",
            event = "person_answer_reassign_refused",
            notification_id = %id,
            "refused /reassign without a person's credential on a request only the person answers"
        );
        return Err(HandlerError::Forbidden(format!(
            "notification {id} is answered only by the person: only they can reassign it, from \
             the signed-in inbox"
        )));
    }
    // A session recipient is set at publish only, by a source token, and a
    // notification addressed to a session never moves to a person (it must
    // never page one): refuse both directions.
    if matches!(notif.recipient, NotificationRecipient::Session { .. })
        || matches!(body.recipient, NotificationRecipient::Session { .. })
    {
        return Err(HandlerError::BadRequest(
            "a session recipient is set only when a source token publishes, and is never \
             reassigned"
                .to_string(),
        ));
    }
    if matches!(
        notif.state,
        NotificationState::Completed | NotificationState::Failed | NotificationState::Expired
    ) {
        return Ok((
            StatusCode::CONFLICT,
            Json(ErrorBody {
                error: "conflict".to_string(),
                refusal: None,
                detail: format!(
                    "notification {id} is already in a terminal state and cannot be reassigned"
                ),
            }),
        )
            .into_response());
    }

    // Update the recipient.  The store helper writes both the
    // discriminator + id columns in one statement.
    state.store.set_recipient(&tenant.0, id, &body.recipient).await?;

    // Supersede every non-terminal delivery so the inbox view fades
    // them out.  This is a separate concern from sink retraction; the
    // reassign action doesn't call `Sink::retract` (the original
    // delivery is best-effort, but the typical use is a manual
    // hand-off where the original delivery's sink has already done
    // its job).
    let deliveries = state.store.list_deliveries(id).await?;
    for d in deliveries {
        if !crate::state_machine::is_terminal_delivery(d.state) {
            let _ = state
                .store
                .update_delivery_state(d.id, crate::model::DeliveryState::Superseded, None)
                .await;
        }
    }

    // Re-run the resolver + fanout for the new recipient.  Build a
    // notification view with the new recipient so the resolver picks
    // routes against the right user.
    let mut refreshed = state
        .store
        .get_notification(&tenant.0, id)
        .await?
        .ok_or_else(|| HandlerError::NotFound(format!("notification {id} not found")))?;
    refreshed.recipient = body.recipient.clone();

    let router = build_router(&state, &tenant.0);
    // Re-issue the deliveries.  We deliberately go through the same
    // `select_sinks → apply_fanout → Sink::deliver` path as `publish`
    // by issuing a synthetic re-publish step against the existing
    // notification id.  The cleanest entry point is the public
    // helper.
    router.reassign_deliveries(&refreshed).await?;

    // Cancel any pending publish_and_await awaiter so the source
    // caller can re-issue against the new recipient.
    state.awaiters.cancel(id, crate::publish_await::AwaitCancellation::Reassigned);

    // Reload to surface the latest state to the caller.
    let final_view = state
        .store
        .get_notification(&tenant.0, id)
        .await?
        .ok_or_else(|| HandlerError::NotFound(format!("notification {id} not found")))?;
    let deliveries = state.store.list_deliveries(id).await?;
    let body = serde_json::json!({
        "notification": final_view,
        "deliveries": deliveries,
    });
    Ok((StatusCode::OK, Json(body)).into_response())
}

/// Validate a [`ResponsePayload`] against a JSON Schema.  Returns
/// `Ok(())` on success and `Err(msg)` on failure.  The schema is the
/// `response_schema` JSON value persisted on the parent notification;
/// the payload is the body the caller POSTed to `/respond`.
///
/// We serialize the typed payload into a flat JSON shape that's most
/// schema-friendly: for `Structured { value }` we validate `value`
/// directly; for `Acknowledge` an empty object; for the simple wraps
/// (Boolean, Text, Selection, DraftDecision) we serialize the
/// adjacently-tagged form.  Sources that ship a schema typically use
/// `Structured` and ship a real JSON Schema for the inner value; we
/// honour that path explicitly so the schema author doesn't have to
/// encode the discriminator wrapper.
pub fn validate_response_payload(
    schema: &serde_json::Value,
    payload: &ResponsePayload,
) -> Result<(), String> {
    let validator = jsonschema::validator_for(schema)
        .map_err(|e| format!("invalid response_schema on notification: {e}"))?;
    // For Structured payloads, validate the inner value directly —
    // that's what the schema author actually ships.  For other
    // variants, validate the serde-serialized form (the
    // discriminator+content shape).
    let target: serde_json::Value = match payload {
        ResponsePayload::Structured { value } => value.clone(),
        other => {
            serde_json::to_value(other).map_err(|e| format!("internal serialization error: {e}"))?
        }
    };
    let mut errors: Vec<String> = Vec::new();
    for err in validator.iter_errors(&target) {
        errors.push(err.to_string());
        if errors.len() >= 5 {
            break;
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}
