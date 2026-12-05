// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! axum handlers for `/api/v1/push/*` (Notification-Routing A.10c;
//! `specs/Notification-Routing.md` § REST Surface → Push subscriptions).
//!
//! | Method | Path                                   |
//! |--------|----------------------------------------|
//! | GET    | `/push/vapid-public-key`               |
//! | POST   | `/push/subscriptions`                  |
//! | GET    | `/push/subscriptions`                  |
//! | DELETE | `/push/subscriptions/{id}`             |
//! | POST   | `/push/subscriptions/{id}/test`        |
//!
//! **Whose subscriptions.** The authenticated caller's
//! ([`CallingUser`]). On a single-user daemon nothing authenticates a user,
//! so — exactly as `GET /api/v1/notifications?recipient_user=` does there —
//! the request names the user (`user_id` in the body, `?user_id=` on the
//! query). An authenticated caller naming someone else is refused.

use crate::handlers::{CallingUser, TenantId};
use crate::sinks::push::{PushMessage, PushProvider, PushSendOutcome, WebPushProvider, topic_for};
use crate::store::{NewPushSubscription, NotificationStore, PushRegistration, PushSubscription};
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

/// State of the push routes.
#[derive(Clone)]
pub struct PushApiState {
    store: Arc<NotificationStore>,
    /// `None` when no VAPID key is configured: the key endpoint answers 503
    /// and subscriptions can still be listed and deleted.
    webpush: Option<Arc<WebPushProvider>>,
}

impl PushApiState {
    pub fn new(store: Arc<NotificationStore>, webpush: Option<Arc<WebPushProvider>>) -> Self {
        Self { store, webpush }
    }
}

/// Build the router for `/push/*`; mount under `/api/v1`.
pub fn push_router(state: PushApiState) -> Router {
    Router::new()
        .route("/push/vapid-public-key", get(vapid_public_key))
        .route("/push/subscriptions", post(register).get(list))
        .route("/push/subscriptions/:id", delete(remove))
        .route("/push/subscriptions/:id/test", post(test_push))
        .with_state(state)
}

#[derive(Debug)]
enum PushApiError {
    BadRequest(String),
    Forbidden(String),
    NotFound,
    Conflict(String),
    Unavailable(String),
    Internal(String),
}

impl IntoResponse for PushApiError {
    fn into_response(self) -> Response {
        let (status, code, detail) = match self {
            Self::BadRequest(d) => (StatusCode::BAD_REQUEST, "bad_request", d),
            Self::Forbidden(d) => (StatusCode::FORBIDDEN, "forbidden", d),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "no such subscription".to_string(),
            ),
            Self::Conflict(d) => (StatusCode::CONFLICT, "conflict", d),
            Self::Unavailable(d) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable", d),
            Self::Internal(d) => (StatusCode::INTERNAL_SERVER_ERROR, "internal", d),
        };
        (status, Json(json!({ "error": code, "detail": detail }))).into_response()
    }
}

fn internal(e: impl std::fmt::Display) -> PushApiError {
    PushApiError::Internal(e.to_string())
}

/// The user a request acts for: the authenticated caller, else the user the
/// request names (single-user daemon only).
fn acting_user(caller: &CallingUser, named: Option<&str>) -> Result<String, PushApiError> {
    match (caller.user_id.as_deref(), named) {
        (Some(me), Some(other)) if me != other => Err(PushApiError::Forbidden(
            "a user manages only their own push subscriptions".to_string(),
        )),
        (Some(me), _) => Ok(me.to_string()),
        (None, Some(named)) if valid_short(named) => Ok(named.to_string()),
        (None, Some(_)) => Err(PushApiError::BadRequest("invalid user_id".to_string())),
        (None, None) => Err(PushApiError::BadRequest(
            "no user: this server does not authenticate users, so name one with user_id"
                .to_string(),
        )),
    }
}

fn valid_short(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
}

async fn vapid_public_key(
    State(state): State<PushApiState>,
) -> Result<Json<serde_json::Value>, PushApiError> {
    let provider = state.webpush.as_ref().ok_or_else(|| {
        PushApiError::Unavailable(
            "Web Push is not configured on this server (no VAPID key)".to_string(),
        )
    })?;
    Ok(Json(json!({ "key": provider.public_key() })))
}

#[derive(Debug, Deserialize)]
struct SubscriptionKeys {
    p256dh: String,
    auth: String,
}

#[derive(Debug, Deserialize)]
struct RegisterBody {
    endpoint: String,
    keys: SubscriptionKeys,
    device_id: String,
    device_label: Option<String>,
    platform: String,
    /// Single-user daemons only; see the module docs.
    user_id: Option<String>,
}

/// What a client sees of a subscription: never its keys.
#[derive(Debug, Serialize)]
struct SubscriptionView {
    id: Uuid,
    device_id: String,
    device_label: Option<String>,
    platform: String,
    created_at: chrono::DateTime<chrono::Utc>,
    last_success_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl From<&PushSubscription> for SubscriptionView {
    fn from(s: &PushSubscription) -> Self {
        Self {
            id: s.id,
            device_id: s.device_id.clone(),
            device_label: s.device_label.clone(),
            platform: s.platform.clone(),
            created_at: s.created_at,
            last_success_at: s.last_success_at,
        }
    }
}

async fn register(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<PushApiState>,
    Json(body): Json<RegisterBody>,
) -> Result<Response, PushApiError> {
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    let user_id = acting_user(&caller, body.user_id.as_deref())?;
    let endpoint = url::Url::parse(&body.endpoint)
        .map_err(|_| PushApiError::BadRequest("endpoint is not a URL".to_string()))?;
    // A push service is always HTTPS (RFC 8030 § 8); plain HTTP is accepted
    // for a loopback endpoint only, which is what a local test push service is.
    let loopback = matches!(
        endpoint.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    );
    if endpoint.scheme() != "https" && !(endpoint.scheme() == "http" && loopback) {
        return Err(PushApiError::BadRequest(
            "endpoint must be https".to_string(),
        ));
    }
    // Validate the keys now, so a bad subscription fails here and not at the
    // first push.
    let p256dh = crate::sinks::push::webpush_crypto::b64url_decode(&body.keys.p256dh)
        .map_err(|_| PushApiError::BadRequest("keys.p256dh is not base64url".to_string()))?;
    let auth = crate::sinks::push::webpush_crypto::b64url_decode(&body.keys.auth)
        .map_err(|_| PushApiError::BadRequest("keys.auth is not base64url".to_string()))?;
    if p256dh.len() != 65 || p256dh[0] != 0x04 || p256dh_is_not_a_point(&p256dh) {
        return Err(PushApiError::BadRequest(
            "keys.p256dh is not an uncompressed P-256 point".to_string(),
        ));
    }
    if auth.len() != 16 {
        return Err(PushApiError::BadRequest(
            "keys.auth must be 16 bytes".to_string(),
        ));
    }
    for (name, value) in [("device_id", &body.device_id), ("platform", &body.platform)] {
        if !valid_short(value) {
            return Err(PushApiError::BadRequest(format!("invalid {name}")));
        }
    }
    if body.device_label.as_deref().is_some_and(|l| !valid_short(l)) {
        return Err(PushApiError::BadRequest("invalid device_label".to_string()));
    }
    let new = NewPushSubscription {
        user_id,
        device_id: body.device_id,
        device_label: body.device_label,
        platform: body.platform,
        provider: "webpush".to_string(),
        endpoint: body.endpoint,
        p256dh: body.keys.p256dh,
        auth_secret: body.keys.auth,
    };
    match state
        .store
        .register_push_subscription(&tenant.0, &new)
        .await
        .map_err(internal)?
    {
        PushRegistration::Created(sub) => {
            Ok((StatusCode::CREATED, Json(json!({ "id": sub.id }))).into_response())
        }
        PushRegistration::Existing(sub) => {
            Ok((StatusCode::OK, Json(json!({ "id": sub.id }))).into_response())
        }
        PushRegistration::OwnedByAnotherUser => Err(PushApiError::Conflict(
            "this endpoint is registered to another user".to_string(),
        )),
    }
}

fn p256dh_is_not_a_point(point: &[u8]) -> bool {
    p256::PublicKey::from_sec1_bytes(point).is_err()
}

#[derive(Debug, Deserialize, Default)]
struct UserQuery {
    user_id: Option<String>,
}

async fn list(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<PushApiState>,
    Query(q): Query<UserQuery>,
) -> Result<Json<Vec<SubscriptionView>>, PushApiError> {
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    let user_id = acting_user(&caller, q.user_id.as_deref())?;
    let subs = state
        .store
        .list_push_subscriptions(&tenant.0, &user_id)
        .await
        .map_err(internal)?;
    Ok(Json(subs.iter().map(SubscriptionView::from).collect()))
}

async fn owned_subscription(
    state: &PushApiState,
    tenant: &TenantId,
    user_id: &str,
    id: Uuid,
) -> Result<PushSubscription, PushApiError> {
    match state.store.get_push_subscription(&tenant.0, id).await.map_err(internal)? {
        // Another user's subscription is reported as absent, not forbidden,
        // so ids cannot be probed.
        Some(sub) if sub.user_id == user_id => Ok(sub),
        _ => Err(PushApiError::NotFound),
    }
}

async fn remove(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<PushApiState>,
    Path(id): Path<Uuid>,
    Query(q): Query<UserQuery>,
) -> Result<StatusCode, PushApiError> {
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    let user_id = acting_user(&caller, q.user_id.as_deref())?;
    if state
        .store
        .delete_push_subscription(&tenant.0, Some(&user_id), id)
        .await
        .map_err(internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(PushApiError::NotFound)
    }
}

async fn test_push(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<PushApiState>,
    Path(id): Path<Uuid>,
    Query(q): Query<UserQuery>,
) -> Result<Response, PushApiError> {
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    let user_id = acting_user(&caller, q.user_id.as_deref())?;
    let sub = owned_subscription(&state, &tenant, &user_id, id).await?;
    let provider = state.webpush.as_ref().ok_or_else(|| {
        PushApiError::Unavailable(
            "Web Push is not configured on this server (no VAPID key)".to_string(),
        )
    })?;
    let test_id = Uuid::now_v7();
    let payload = serde_json::to_vec(&json!({
        "v": 1,
        // A kind the PWA's service worker shows (Phone-PWA.md § Push).
        "kind": "notification",
        "id": test_id.to_string(),
        "tag": test_id.to_string(),
        "title": "Agent Harbor test notification",
        "body": "Notifications reach this device.",
        "url": "/",
        "urgency": "low",
    }))
    .map_err(internal)?;
    let msg = PushMessage {
        payload,
        urgency: "normal",
        ttl_secs: 300,
        topic: topic_for(test_id),
    };
    let status = match provider.send(&sub, &msg).await {
        Ok(PushSendOutcome::Accepted) => {
            let _ = state.store.record_push_outcome(&tenant.0, sub.id, Ok(())).await;
            "accepted"
        }
        Ok(PushSendOutcome::Gone) => {
            let _ = state.store.delete_push_subscription(&tenant.0, None, sub.id).await;
            "gone"
        }
        Err(err) => {
            let message = err.to_string();
            let _ = state.store.record_push_outcome(&tenant.0, sub.id, Err(&message)).await;
            return Err(PushApiError::Unavailable(message));
        }
    };
    Ok((StatusCode::ACCEPTED, Json(json!({ "status": status }))).into_response())
}
