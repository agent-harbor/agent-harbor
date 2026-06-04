// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 (Telegram-Chat initiative) — Slice 3: REST endpoints for managing
//! the per-workspace `chat_rbac_mappings` table.
//!
//! Endpoints (all tenant-scoped via [`TenantContext`]):
//! - `GET /api/v1/chat/rbac/mappings?workspace_id=&channel_type=` — list.
//! - `POST /api/v1/chat/rbac/mappings` — create.
//! - `DELETE /api/v1/chat/rbac/mappings/{id}` — delete.
//!
//! The policy object (`ChatRbacPolicy`) reads from the same store on
//! every dispatcher call, so insertions and deletions take effect on
//! the next inbound — no bot restart required.  See
//! `crates/ah-rest-server/src/chat_rbac.rs` for the policy semantics.

use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{NewRbacMapping, RbacMapping};
use ah_local_db::TenantContext;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};

const ALLOWED_AH_ROLES: &[&str] = &["admin", "operator", "viewer", "deny"];

/// JSON view of [`RbacMapping`] for REST responses.
#[derive(Debug, Clone, Serialize)]
pub struct RbacMappingView {
    /// Auto-increment primary key.
    pub id: i64,
    /// Owning tenant.
    pub tenant_id: String,
    /// Workspace scope; `null` means tenant-wide.
    pub workspace_id: Option<String>,
    /// Network identifier (`"telegram"`, ...).
    pub channel_type: String,
    /// Platform role string (e.g. `"telegram:admin"`).
    pub platform_role: String,
    /// Resolved AH workspace role.
    pub ah_workspace_role: String,
    /// Creation timestamp.
    pub created_at: String,
}

impl From<RbacMapping> for RbacMappingView {
    fn from(m: RbacMapping) -> Self {
        Self {
            id: m.id,
            tenant_id: m.tenant_id,
            workspace_id: m.workspace_id,
            channel_type: m.channel_type,
            platform_role: m.platform_role,
            ah_workspace_role: m.ah_workspace_role,
            created_at: m.created_at,
        }
    }
}

/// Query parameters for `GET /api/v1/chat/rbac/mappings`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ListMappingsQuery {
    /// Workspace filter; when omitted, returns tenant-wide mappings.
    /// When set, returns rows for that workspace OR tenant-wide rows.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Optional channel-type filter (`"telegram"`, ...).
    #[serde(default)]
    pub channel_type: Option<String>,
    /// Optional tenant filter.  Defaults to the authed tenant.  When
    /// set, must equal the authed tenant id (otherwise 403).
    #[serde(default)]
    pub tenant_id: Option<String>,
}

/// Response from `GET /api/v1/chat/rbac/mappings`.
#[derive(Debug, Clone, Serialize)]
pub struct ListMappingsResponse {
    /// The matching mappings.
    pub mappings: Vec<RbacMappingView>,
}

/// `GET /api/v1/chat/rbac/mappings`.
pub async fn list_mappings(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Query(query): Query<ListMappingsQuery>,
) -> Result<Json<ListMappingsResponse>, ServerError> {
    let authed_tenant_id = tenant.tenant_id().as_str().to_string();
    if let Some(other) = query.tenant_id.as_deref() {
        if other != authed_tenant_id {
            return Err(ServerError::Forbidden(format!(
                "cannot list rbac mappings for tenant '{other}' from authed tenant '{authed_tenant_id}'"
            )));
        }
    }

    let mappings = state
        .chat_rbac_store
        .list_filtered(
            &authed_tenant_id,
            query.workspace_id.as_deref(),
            query.channel_type.as_deref(),
        )
        .await
        .map_err(|e| ServerError::Internal(format!("list rbac mappings: {e}")))?;
    Ok(Json(ListMappingsResponse {
        mappings: mappings.into_iter().map(RbacMappingView::from).collect(),
    }))
}

/// Request body for `POST /api/v1/chat/rbac/mappings`.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateMappingRequest {
    /// Tenant scope.  Defaults to the authed tenant; when set, must equal it.
    #[serde(default)]
    pub tenant_id: Option<String>,
    /// Workspace scope.  `null` = tenant-wide.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Network identifier (`"telegram"`, ...).
    pub channel_type: String,
    /// Platform role string (e.g. `"telegram:admin"`).
    pub platform_role: String,
    /// Resolved AH workspace role: `"admin" | "operator" | "viewer" | "deny"`.
    pub ah_workspace_role: String,
}

/// `POST /api/v1/chat/rbac/mappings`.
pub async fn create_mapping(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Json(req): Json<CreateMappingRequest>,
) -> Result<(StatusCode, Json<RbacMappingView>), ServerError> {
    let authed_tenant_id = tenant.tenant_id().as_str().to_string();
    let tenant_id = req.tenant_id.unwrap_or_else(|| authed_tenant_id.clone());
    if tenant_id != authed_tenant_id {
        return Err(ServerError::Forbidden(format!(
            "cannot create rbac mapping for tenant '{tenant_id}' from authed tenant '{authed_tenant_id}'"
        )));
    }

    if req.channel_type.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "channel_type cannot be empty".to_string(),
        ));
    }
    if req.platform_role.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "platform_role cannot be empty".to_string(),
        ));
    }
    if !ALLOWED_AH_ROLES.contains(&req.ah_workspace_role.as_str()) {
        return Err(ServerError::BadRequest(format!(
            "ah_workspace_role must be one of {ALLOWED_AH_ROLES:?}, got '{}'",
            req.ah_workspace_role
        )));
    }

    let inserted = state
        .chat_rbac_store
        .insert(NewRbacMapping {
            tenant_id,
            workspace_id: req.workspace_id,
            channel_type: req.channel_type,
            platform_role: req.platform_role,
            ah_workspace_role: req.ah_workspace_role,
        })
        .await
        .map_err(|e| ServerError::Internal(format!("insert rbac mapping: {e}")))?;
    Ok((StatusCode::CREATED, Json(RbacMappingView::from(inserted))))
}

/// `DELETE /api/v1/chat/rbac/mappings/{id}`.
pub async fn delete_mapping(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ServerError> {
    // Privacy: confirm the row belongs to the authed tenant before
    // deleting.  Cross-tenant rows surface as 404 to match the
    // chat_rooms.rs pattern.
    let existing = state
        .chat_rbac_store
        .get_by_id(id)
        .await
        .map_err(|e| ServerError::Internal(format!("get rbac mapping: {e}")))?;
    let Some(existing) = existing else {
        return Err(ServerError::NotFound("rbac mapping not found".to_string()));
    };
    if existing.tenant_id != tenant.tenant_id().as_str() {
        return Err(ServerError::NotFound("rbac mapping not found".to_string()));
    }

    state
        .chat_rbac_store
        .delete(id)
        .await
        .map_err(|e| ServerError::Internal(format!("delete rbac mapping: {e}")))?;
    Ok(StatusCode::NO_CONTENT)
}
