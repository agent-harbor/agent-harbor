// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-service API key management for tenants.
//!
//! Storage is shared with the admin dashboard: the same `api_keys` table, the
//! same Argon2id hashing, the same soft-delete revocation. The only difference
//! is where the org comes from — an admin passes it in the path, a portal
//! caller cannot pass it at all.

use crate::api_keys::{insert_api_key_on, load_api_keys_for_org, revoke_api_key_scoped_on};
use crate::models::{CreateApiKeyRequest, CreateApiKeyResponse};
use crate::portal::audit::record_portal_audit_event_on;
use crate::portal::auth::PortalActor;
use crate::portal::models::{PortalApiKey, PortalApiKeyListResponse};
use crate::tenants::{AdminApiError, AdminApiState};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use std::sync::Arc;
use tracing::{debug, info};
use validator::Validate;

/// List the caller's own API keys.
///
/// # Security
/// Requires portal authentication. The listing is scoped to the authenticated
/// org, and the response omits `org_id` entirely (see
/// [`crate::portal::models`]) so it cannot carry an org identifier at all.
///
/// # Response
/// Key metadata only. Plaintext keys and stored hashes are never selected.
/// Revoked keys stay in the list with `is_active: false` so the tenant can see
/// their own key history.
#[utoipa::path(
    get,
    path = "/portal/api-keys",
    responses(
        (status = 200, description = "The caller's API keys", body = PortalApiKeyListResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "portal"
)]
pub async fn list_api_keys(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<PortalActor>,
) -> Result<Json<PortalApiKeyListResponse>, AdminApiError> {
    debug!("Portal: listing own API keys");

    let keys: Vec<PortalApiKey> = load_api_keys_for_org(&state, actor.org_id())
        .await?
        .into_iter()
        .map(PortalApiKey::from)
        .collect();
    let total = keys.len() as u64;

    Ok(Json(PortalApiKeyListResponse { keys, total }))
}

/// Create a new API key for the caller's own org.
///
/// # Security
/// Requires portal authentication. The new key is bound to the authenticated
/// org; a caller cannot mint a key into someone else's org because the request
/// body has no org field to abuse.
///
/// # Response
/// Returns the plaintext key. This is the ONLY time it is shown — only the
/// Argon2id hash is persisted.
#[utoipa::path(
    post,
    path = "/portal/api-keys",
    request_body = CreateApiKeyRequest,
    responses(
        (status = 201, description = "API key created", body = CreateApiKeyResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "portal"
)]
pub async fn create_api_key(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<PortalActor>,
    Json(request): Json<CreateApiKeyRequest>,
) -> Result<impl IntoResponse, AdminApiError> {
    request.validate()?;

    let mut tx = state.begin_tenant_operation(actor.org_id()).await?;
    let response: CreateApiKeyResponse =
        insert_api_key_on(&state, tx.as_mut(), actor.org_id(), request).await?;

    info!("Portal: created API key {}", response.id);

    record_portal_audit_event_on(
        &state,
        tx.as_mut(),
        &actor,
        "create_api_key",
        format!("portal:api_key:{}", response.id),
        serde_json::json!({ "api_key_id": response.id.clone() }),
    )
    .await?;
    tx.commit().await?;

    Ok((StatusCode::CREATED, Json(response)))
}

/// Revoke one of the caller's own API keys.
///
/// # Security
/// Requires portal authentication. The key id is resolved **scoped to the
/// authenticated org**, so a syntactically valid key id belonging to another
/// tenant resolves to nothing and yields 404 — the same response an entirely
/// made-up id gets. The error message names no identifier, so the endpoint
/// cannot be used to test whether a given key id exists somewhere else.
///
/// # Behavior
/// Soft delete: the row is preserved for audit and keeps appearing in the list
/// with `is_active: false`. Idempotent — re-revoking returns 204 and preserves
/// the original revocation timestamp.
#[utoipa::path(
    delete,
    path = "/portal/api-keys/{key_id}",
    params(
        ("key_id" = String, Path, description = "API key UUID owned by the caller")
    ),
    responses(
        (status = 204, description = "API key revoked"),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 404, description = "API key not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "portal"
)]
pub async fn revoke_api_key(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<PortalActor>,
    Path(key_id): Path<String>,
) -> Result<StatusCode, AdminApiError> {
    debug!("Portal: revoking own API key");

    let mut tx = state.begin_tenant_operation(actor.org_id()).await?;
    let revoked = revoke_api_key_scoped_on(&state, tx.as_mut(), actor.org_id(), &key_id).await?;
    if !revoked {
        return Err(AdminApiError::NotFound("API key not found".to_string()));
    }

    info!("Portal: revoked API key {}", key_id);

    record_portal_audit_event_on(
        &state,
        tx.as_mut(),
        &actor,
        "revoke_api_key",
        format!("portal:api_key:{}", key_id),
        serde_json::json!({ "api_key_id": key_id }),
    )
    .await?;
    tx.commit().await?;

    Ok(StatusCode::NO_CONTENT)
}
