// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Read-only view of the caller's own org.

use crate::portal::auth::PortalActor;
use crate::portal::models::PortalTenantInfo;
use crate::tenants::{AdminApiError, AdminApiState};
use axum::{Extension, Json, extract::State};
use sqlx::Row;
use std::sync::Arc;
use tracing::debug;

/// Get the authenticated tenant's own information.
///
/// # Security
/// Requires portal authentication. The org is taken from the authenticated
/// identity; this route has no path, query, or body parameter, so there is
/// nothing a caller could set to ask about a different org.
#[utoipa::path(
    get,
    path = "/portal/tenant",
    responses(
        (status = 200, description = "The caller's own tenant", body = PortalTenantInfo),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "portal"
)]
pub async fn get_tenant_info(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<PortalActor>,
) -> Result<Json<PortalTenantInfo>, AdminApiError> {
    debug!("Portal: reading own tenant info");

    let row = sqlx::query("SELECT id, name, slug, created_at FROM orgs WHERE id = ?")
        .bind(actor.org_id())
        .fetch_optional(state.db.pool())
        .await?;

    // Authentication already established that this org exists and is active,
    // so a miss here means it was deleted mid-request. Report it without
    // echoing any identifier.
    let row = row.ok_or_else(|| AdminApiError::NotFound("Tenant not found".to_string()))?;

    Ok(Json(PortalTenantInfo {
        id: row.get("id"),
        name: row.get("name"),
        slug: row.get("slug"),
        created_at: row.get("created_at"),
    }))
}
