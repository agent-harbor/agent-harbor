// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive Login Request REST API endpoints
//!
//! Provides CRUD operations for login requests. Login requests are top-level,
//! tenant-scoped records — they are not bound to a specific task or session.
//!
//! Routes:
//! - POST /api/v1/login-requests - Create a login request
//! - GET /api/v1/login-requests - List login requests
//! - GET /api/v1/login-requests/{id} - Get login request details
//! - POST /api/v1/login-requests/{id}/complete - Mark as completed
//! - POST /api/v1/login-requests/{id}/withdraw - Withdraw the request

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use ah_domain_types::login_surface::{
    LoginSurfaceKind, LoginSurfaceRegistry, LoginSurfaceTransition,
};
use ah_local_db::{
    CreateLoginRequestParams, LoginRequestFilter, LoginRequestId, LoginRequestRecord,
    LoginRequestStore, LoginStatus, TenantContext,
};
use ah_rest_api_contract::{
    CompleteLoginResponse, CreateLoginRequest, CreateLoginResponse, LoginRequestFilterQuery,
    LoginRequestListResponse, LoginRequestResponse, WithdrawLoginResponse,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};

// =============================================================================
// Type conversions
// =============================================================================

fn db_to_contract_status(s: &LoginStatus) -> ah_rest_api_contract::LoginStatus {
    match s {
        LoginStatus::Pending => ah_rest_api_contract::LoginStatus::Pending,
        LoginStatus::Completed => ah_rest_api_contract::LoginStatus::Completed,
        LoginStatus::Expired => ah_rest_api_contract::LoginStatus::Expired,
        LoginStatus::Withdrawn => ah_rest_api_contract::LoginStatus::Withdrawn,
    }
}

fn record_to_response(record: &LoginRequestRecord) -> LoginRequestResponse {
    LoginRequestResponse {
        id: record.id.0.to_string(),
        provider: record.provider.clone(),
        task_id: record.task_id.clone(),
        session_id: record.session_id.clone(),
        profile_path: record.profile_path.clone(),
        status: db_to_contract_status(&record.status),
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
        expires_at: record.expires_at.clone(),
    }
}

fn parse_login_request_id(id: &str) -> ServerResult<LoginRequestId> {
    id.parse::<i64>()
        .map(LoginRequestId)
        .map_err(|_| ServerError::BadRequest(format!("Invalid login request ID: '{}'", id)))
}

/// Tear down the request-scoped login surface on a terminal transition.
///
/// The surface's lifetime is the request lifetime (Interactive-Login-Requests
/// M2): when a `LoginRequest` reaches any terminal state we remove its entry
/// from the request-id-keyed [`LoginSurfaceRegistry`] and signal the host PIDs
/// it owned (nested compositor, wayvnc, noVNC, browser). This is the *only*
/// teardown path — there is no clock/timeout-driven teardown.
pub(crate) fn teardown_login_surface(request_id: &str, transition: LoginSurfaceTransition) {
    let registry = LoginSurfaceRegistry::new();
    match registry.on_transition(request_id, transition) {
        Ok(pids) => signal_surface_pids(&pids),
        Err(err) => {
            tracing::warn!(%request_id, %err, "failed to tear down login surface entry");
        }
    }
}

/// SIGTERM then (after a short grace) SIGKILL the surface host PIDs.
/// Sentinel/placeholder PIDs (`<= 1`) are skipped so we never signal init or the
/// whole process group.
#[cfg(unix)]
fn signal_surface_pids(pids: &[u32]) {
    for &pid in pids.iter().filter(|&&p| p > 1) {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(200));
    for &pid in pids.iter().filter(|&&p| p > 1) {
        unsafe {
            if libc::kill(pid as libc::pid_t, 0) == 0 {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
}

#[cfg(not(unix))]
fn signal_surface_pids(_pids: &[u32]) {}

// =============================================================================
// Handlers
// =============================================================================

/// Create a new login request.
///
/// POST /api/v1/login-requests
pub async fn create_login_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<CreateLoginRequest>,
) -> ServerResult<Json<CreateLoginResponse>> {
    request.validate_contract().map_err(ServerError::BadRequest)?;

    let params = CreateLoginRequestParams {
        provider: request.provider.clone(),
        task_id: request.task_id.clone(),
        session_id: request.session_id.clone(),
        profile_path: request.profile_path.clone(),
        expires_at: request.expires_at.clone(),
    };

    let store = LoginRequestStore::new(state.db.pool(), &tenant_ctx);
    let record = store.create(&params).await?;

    let id_str = record.id.0.to_string();
    let self_link = format!("/api/v1/login-requests/{}", id_str);

    Ok(Json(CreateLoginResponse {
        id: id_str,
        status: db_to_contract_status(&record.status),
        self_link,
    }))
}

/// List login requests.
///
/// GET /api/v1/login-requests
pub async fn list_login_requests(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(filters): Query<LoginRequestFilterQuery>,
) -> ServerResult<Json<LoginRequestListResponse>> {
    let store = LoginRequestStore::new(state.db.pool(), &tenant_ctx);

    let status_filter = filters.status.as_ref().and_then(|s| s.parse::<LoginStatus>().ok());

    let filter = LoginRequestFilter {
        status: status_filter,
        task_id: filters.task_id.clone(),
        session_id: filters.session_id.clone(),
        limit: filters.limit,
        offset: filters.offset,
    };

    let records = store.list(&filter).await?;
    let total = records.len() as i64;
    let items: Vec<LoginRequestResponse> = records.iter().map(record_to_response).collect();

    Ok(Json(LoginRequestListResponse { items, total }))
}

/// Get a specific login request.
///
/// GET /api/v1/login-requests/{id}
pub async fn get_login_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<LoginRequestResponse>> {
    let rid = parse_login_request_id(&id)?;
    let store = LoginRequestStore::new(state.db.pool(), &tenant_ctx);

    let record = store.get(rid).await?.ok_or_else(|| ServerError::LoginRequestNotFound(id))?;

    Ok(Json(record_to_response(&record)))
}

/// Mark a login request as completed.
///
/// POST /api/v1/login-requests/{id}/complete
pub async fn complete_login_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<CompleteLoginResponse>> {
    let rid = parse_login_request_id(&id)?;
    let store = LoginRequestStore::new(state.db.pool(), &tenant_ctx);

    let existing = store
        .get(rid)
        .await?
        .ok_or_else(|| ServerError::LoginRequestNotFound(id.clone()))?;

    if !existing.is_pending() {
        return Err(ServerError::BadRequest(format!(
            "Cannot complete login request in '{}' status",
            existing.status
        )));
    }

    let record = store.complete(rid).await?;

    // Terminal transition → the surface's lifetime ends with the request.
    teardown_login_surface(&record.id.0.to_string(), LoginSurfaceTransition::Completed);

    Ok(Json(CompleteLoginResponse {
        id: record.id.0.to_string(),
        status: db_to_contract_status(&record.status),
        message: Some("Login request completed successfully".to_string()),
    }))
}

/// Withdraw a login request.
///
/// POST /api/v1/login-requests/{id}/withdraw
pub async fn withdraw_login_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<WithdrawLoginResponse>> {
    let rid = parse_login_request_id(&id)?;
    let store = LoginRequestStore::new(state.db.pool(), &tenant_ctx);

    let existing = store
        .get(rid)
        .await?
        .ok_or_else(|| ServerError::LoginRequestNotFound(id.clone()))?;

    if existing.is_terminal() {
        return Err(ServerError::BadRequest(format!(
            "Cannot withdraw login request in '{}' status",
            existing.status
        )));
    }

    let record = store.withdraw(rid).await?;

    // Terminal transition → tear down the request-scoped surface.
    teardown_login_surface(&record.id.0.to_string(), LoginSurfaceTransition::Withdrawn);

    Ok(Json(WithdrawLoginResponse {
        id: record.id.0.to_string(),
        status: db_to_contract_status(&record.status),
        message: Some("Login request withdrawn successfully".to_string()),
    }))
}

/// Owner-authorized view of a request's login surface (Interactive-Login-Requests
/// M5). Returned only to the request owner (the tenant that raised it).
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoginSurfaceView {
    /// The owning request id.
    pub request_id: String,
    /// `remote_view` or `local_desktop`.
    pub kind: String,
    /// Whether a live surface host is currently registered for this request.
    pub active: bool,
    /// Same-origin, request-scoped noVNC embed URL for a RemoteView surface.
    /// Absent for a LocalDesktop surface (top-level window handoff).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embed_url: Option<String>,
}

/// The same-origin, request-scoped noVNC embed URL. Mirrors the WebUI card's
/// `loginSurfaceEmbedUrl` so the iframe + its VNC WebSocket stay same-origin and
/// are routed by the request-scoped proxy to the per-request upstream.
fn request_scoped_embed_url(request_id: &str) -> String {
    format!(
        "/novnc/{request_id}/vnc.html?path=novnc/{request_id}/websockify&autoconnect=1&resize=remote"
    )
}

/// Authorize the caller as the request owner and return the record.
///
/// Authorization is tenant-scoped: the store only returns a record when the
/// caller's tenant owns it, so a different tenant / WebUI session gets
/// `LoginRequestNotFound` (never learns the request even exists, let alone
/// reaches its surface).
async fn authorize_owner(
    store: &LoginRequestStore<'_>,
    id: LoginRequestId,
    id_str: &str,
) -> ServerResult<LoginRequestRecord> {
    store
        .get(id)
        .await?
        .ok_or_else(|| ServerError::LoginRequestNotFound(id_str.to_string()))
}

/// `GET /api/v1/login-requests/{id}/surface` — the owner's request-scoped
/// login surface (kind + same-origin embed URL). Only the request owner (via
/// their tenant-scoped session) may reach it.
pub async fn get_login_surface(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<LoginSurfaceView>> {
    let rid = parse_login_request_id(&id)?;
    let store = LoginRequestStore::new(state.db.pool(), &tenant_ctx);

    // Owner-only: cross-tenant callers get 404 here.
    let _record = authorize_owner(&store, rid, &id).await?;

    // Resolve the live surface for this request, if a host is registered.
    let surface = LoginSurfaceRegistry::new().get(&id);
    let (kind, active) = match &surface {
        Some(record) => (record.kind, true),
        // No host registered yet (surface not up): default to RemoteView, the
        // viewer-reachable kind, and report inactive.
        None => (LoginSurfaceKind::RemoteView, false),
    };

    let (kind_str, embed_url) = match kind {
        LoginSurfaceKind::RemoteView => ("remote_view", Some(request_scoped_embed_url(&id))),
        LoginSurfaceKind::LocalDesktop => ("local_desktop", None),
    };

    Ok(Json(LoginSurfaceView {
        request_id: id,
        kind: kind_str.to_string(),
        active,
        embed_url,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode},
        routing::{get, post},
    };
    use tower::ServiceExt;

    async fn build_test_router() -> Router {
        let state = crate::mock_dependencies::MockServerDependencies::new(
            crate::config::ServerConfig::default(),
        )
        .await
        .unwrap()
        .into_state();

        Router::new()
            .route("/login-requests", post(create_login_request))
            .route("/login-requests", get(list_login_requests))
            .route("/login-requests/:id", get(get_login_request))
            .route("/login-requests/:id/complete", post(complete_login_request))
            .route("/login-requests/:id/withdraw", post(withdraw_login_request))
            .with_state(state)
            .layer(Extension(TenantContext::default()))
    }

    #[tokio::test]
    async fn e2e_login_request_rest_resource() {
        let app = build_test_router().await;

        // Create a login request
        let create_body = serde_json::json!({
            "provider": "github",
            "profilePath": "/tmp/profiles/github"
        });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/login-requests")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_string(&create_body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "create should return 200");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let created: CreateLoginResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(created.status, ah_rest_api_contract::LoginStatus::Pending);
        let id = created.id.clone();

        // Get the login request
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/login-requests/{}", id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "get should return 200");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let got: LoginRequestResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(got.id, id);
        assert_eq!(got.provider, "github");
        assert_eq!(got.status, ah_rest_api_contract::LoginStatus::Pending);

        // List login requests
        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/login-requests").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "list should return 200");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let list: LoginRequestListResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(list.total, 1);

        // Complete the login request
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/login-requests/{}/complete", id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "complete should return 200");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let completed: CompleteLoginResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            completed.status,
            ah_rest_api_contract::LoginStatus::Completed
        );

        // Transition out of terminal state is rejected
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/login-requests/{}/withdraw", id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "withdraw on completed should return 400"
        );

        // GET of non-existent ID returns 404
        let resp = app
            .oneshot(Request::builder().uri("/login-requests/999999").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "missing id should return 404"
        );
    }

    #[tokio::test]
    async fn test_create_login_request_validation_rejects_missing_fields() {
        let app = build_test_router().await;

        // Missing provider
        let body = serde_json::json!({ "profilePath": "/tmp/p" });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/login-requests")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_string(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        // Missing required field: expect 400 or 422
        assert!(
            resp.status().is_client_error(),
            "missing provider should return 4xx, got {}",
            resp.status()
        );

        // Missing profilePath
        let body = serde_json::json!({ "provider": "github" });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/login-requests")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_string(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            resp.status().is_client_error(),
            "missing profilePath should return 4xx, got {}",
            resp.status()
        );

        // Invalid expiresAt
        let body = serde_json::json!({
            "provider": "github",
            "profilePath": "/tmp/p",
            "expiresAt": "not-a-timestamp"
        });
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/login-requests")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_string(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "invalid expiresAt should return 400"
        );
    }

    #[tokio::test]
    async fn test_get_login_request_invalid_id_returns_400() {
        let app = build_test_router().await;

        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/login-requests/not-a-number")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "non-numeric ID should return 400"
        );
    }

    #[tokio::test]
    async fn test_complete_on_withdrawn_is_rejected() {
        let app = build_test_router().await;

        // Create
        let body = serde_json::json!({ "provider": "github", "profilePath": "/tmp/p" });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/login-requests")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_string(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let created: CreateLoginResponse = serde_json::from_slice(&bytes).unwrap();
        let id = created.id;

        // Withdraw first
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/login-requests/{}/withdraw", id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Now try to complete — should fail
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/login-requests/{}/complete", id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "complete on withdrawn should return 400"
        );
    }

    #[tokio::test]
    async fn test_list_filter_by_status_query_param() {
        let app = build_test_router().await;

        // Create two requests
        for provider in &["github", "google"] {
            let body = serde_json::json!({ "provider": provider, "profilePath": "/tmp/p" });
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/login-requests")
                        .header("content-type", "application/json")
                        .body(Body::from(serde_json::to_string(&body).unwrap()))
                        .unwrap(),
                )
                .await
                .unwrap();
        }

        // List all — expect 2
        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/login-requests").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let list: LoginRequestListResponse = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(list.total, 2);

        // Filter by status=pending — expect 2 since none have been transitioned
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/login-requests?status=pending")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let list: LoginRequestListResponse = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(list.total, 2);

        // Filter by status=completed — expect 0
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/login-requests?status=completed")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let list: LoginRequestListResponse = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(list.total, 0);
    }

    /// M5: only the request owner (same tenant) may reach the login surface; a
    /// different tenant/session gets 404 (never learns the request exists).
    #[tokio::test]
    async fn test_login_surface_authorized_to_request_owner_only() {
        use ah_local_db::TenantId;

        let state = crate::mock_dependencies::MockServerDependencies::new(
            crate::config::ServerConfig::default(),
        )
        .await
        .unwrap()
        .into_state();

        let owner =
            TenantContext::new(TenantId::new("11111111-1111-1111-1111-111111111111").unwrap());
        let other =
            TenantContext::new(TenantId::new("22222222-2222-2222-2222-222222222222").unwrap());

        // The owner raises a login request.
        let created = create_login_request(
            Extension(owner.clone()),
            State(state.clone()),
            Json(CreateLoginRequest {
                provider: "chatgpt".to_string(),
                task_id: None,
                session_id: None,
                profile_path: "/tmp/profiles/chatgpt".to_string(),
                expires_at: None,
            }),
        )
        .await
        .expect("owner create")
        .0;
        let id = created.id;

        // The owner may reach the surface.
        let owner_view = get_login_surface(
            Extension(owner.clone()),
            State(state.clone()),
            Path(id.clone()),
        )
        .await;
        assert!(owner_view.is_ok(), "owner must reach their surface");
        assert_eq!(owner_view.unwrap().0.request_id, id);

        // A different tenant may NOT — resolves to 404 (owner-only isolation).
        let other_view =
            get_login_surface(Extension(other), State(state.clone()), Path(id.clone())).await;
        assert!(
            matches!(other_view, Err(ServerError::LoginRequestNotFound(_))),
            "a non-owner tenant must be denied the surface"
        );
    }
}
