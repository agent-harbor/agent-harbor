// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Quota management API handlers.
//!
//! This module provides endpoints for managing tenant resource quotas.
//! Quotas control limits like max requests per day, storage, concurrent sessions, etc.

use crate::tenants::{AdminApiError, AdminApiState, org_exists_on};
use crate::{
    audit::record_admin_audit_event_on,
    auth::AdminActor,
    models::{QuotasRequest, QuotasResponse},
};
use ah_local_db::TenantId;
use axum::{
    Extension, Json,
    extract::{Path, State},
};
use sqlx::Row;
use std::sync::Arc;
use tracing::info;
use validator::Validate;

/// Get tenant quotas.
///
/// # Security
/// Requires admin role authentication.
#[utoipa::path(
    get,
    path = "/admin/tenants/{id}/quotas",
    params(
        ("id" = String, Path, description = "Tenant UUID")
    ),
    responses(
        (status = 200, description = "Tenant quotas", body = QuotasResponse),
        (status = 404, description = "Tenant not found", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn get_quotas(
    State(state): State<Arc<AdminApiState>>,
    Path(id): Path<String>,
) -> Result<Json<QuotasResponse>, AdminApiError> {
    // Validate UUID format
    let _tenant_id = TenantId::new(&id)?;

    info!("Getting quotas for tenant: {}", id);

    let mut tx = state.begin_tenant_operation(&id).await?;
    if !org_exists_on(&state, tx.as_mut(), &id).await? {
        return Err(AdminApiError::NotFound(format!("Tenant {} not found", id)));
    }

    let quotas = read_quotas_on(&state, tx.as_mut(), &id).await?;
    tx.commit().await?;
    Ok(Json(quotas))
}

/// Read the quota block out of one org's `settings` JSON.
///
/// Quotas live in `orgs.settings` rather than a dedicated table (see
/// [`update_quotas`]). Both the admin dashboard and the read-only portal view
/// go through here so the two never disagree about which keys are quotas.
///
/// Returns `None` for any quota the org has not been given, which the API
/// serialises as an absent field meaning "unlimited".
pub(crate) async fn read_quotas(
    state: &Arc<AdminApiState>,
    org_id: &str,
) -> Result<QuotasResponse, AdminApiError> {
    let mut tx = state.begin_tenant_operation(org_id).await?;
    let quotas = read_quotas_on(state, tx.as_mut(), org_id).await?;
    tx.commit().await?;
    Ok(quotas)
}

pub(crate) async fn read_quotas_on(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
) -> Result<QuotasResponse, AdminApiError> {
    let sql = state.portable_sql_conn(
        conn,
        "SELECT CAST(settings AS TEXT) AS settings FROM orgs \
             WHERE CAST(id AS TEXT) = ?",
    );
    let row = sqlx::query(&sql).bind(org_id).fetch_one(&mut *conn).await?;

    let settings_str: Option<String> = row.try_get("settings").ok().flatten();
    let settings: serde_json::Value = settings_str
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(serde_json::Value::Object(serde_json::Map::new()));

    Ok(QuotasResponse {
        org_id: org_id.to_string(),
        max_requests_per_day: settings.get("max_requests_per_day").and_then(|v| v.as_u64()),
        max_storage_bytes: settings.get("max_storage_bytes").and_then(|v| v.as_u64()),
        max_concurrent_sessions: settings
            .get("max_concurrent_sessions")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32),
        max_executors: settings.get("max_executors").and_then(|v| v.as_u64()).map(|v| v as u32),
    })
}

/// Update tenant quotas.
///
/// # Security
/// Requires admin role authentication.
///
/// # Behavior
/// Only provided quota fields are updated. Omitted fields are left unchanged.
/// Setting a quota to null removes the limit (unlimited).
#[utoipa::path(
    put,
    path = "/admin/tenants/{id}/quotas",
    params(
        ("id" = String, Path, description = "Tenant UUID")
    ),
    request_body = QuotasRequest,
    responses(
        (status = 200, description = "Quotas updated", body = QuotasResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 404, description = "Tenant not found", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn update_quotas(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<AdminActor>,
    Path(id): Path<String>,
    Json(request): Json<QuotasRequest>,
) -> Result<Json<QuotasResponse>, AdminApiError> {
    // Validate UUID format
    let _tenant_id = TenantId::new(&id)?;

    // Validate request
    request.validate()?;

    info!("Updating quotas for tenant: {}", id);

    let mut tx = state.begin_tenant_operation(&id).await?;
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "SELECT CAST(settings AS TEXT) AS settings FROM orgs \
             WHERE CAST(id AS TEXT) = ?",
    );
    let tenant = sqlx::query(&sql).bind(&id).fetch_optional(tx.as_mut()).await?;

    let tenant = tenant.ok_or(AdminApiError::NotFound(format!("Tenant {} not found", id)))?;

    // Get current settings
    let settings_str: Option<String> = tenant.try_get("settings").ok().flatten();
    let mut settings: serde_json::Map<String, serde_json::Value> =
        settings_str.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();

    // Update quota fields
    let mut audit_fields = Vec::new();
    if let Some(max_requests) = request.max_requests_per_day {
        settings.insert(
            "max_requests_per_day".to_string(),
            serde_json::Value::Number(max_requests.into()),
        );
        audit_fields.push("max_requests_per_day");
    }

    if let Some(max_storage) = request.max_storage_bytes {
        settings.insert(
            "max_storage_bytes".to_string(),
            serde_json::Value::Number(max_storage.into()),
        );
        audit_fields.push("max_storage_bytes");
    }

    if let Some(max_sessions) = request.max_concurrent_sessions {
        settings.insert(
            "max_concurrent_sessions".to_string(),
            serde_json::Value::Number(max_sessions.into()),
        );
        audit_fields.push("max_concurrent_sessions");
    }

    if let Some(max_execs) = request.max_executors {
        settings.insert(
            "max_executors".to_string(),
            serde_json::Value::Number(max_execs.into()),
        );
        audit_fields.push("max_executors");
    }

    let settings_json = serde_json::to_string(&settings)?;
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    // Update tenant settings
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "UPDATE orgs SET settings = @JSON@, updated_at = @TIMESTAMP@ \
             WHERE CAST(id AS TEXT) = ?",
    );
    sqlx::query(&sql)
        .bind(&settings_json)
        .bind(&now)
        .bind(&id)
        .execute(tx.as_mut())
        .await?;

    info!("Updated quotas for tenant {}", id);

    record_admin_audit_event_on(
        &state,
        tx.as_mut(),
        &id,
        &actor,
        "update_quotas",
        format!("admin:tenant:{}:quotas", id),
        serde_json::json!({ "updated_fields": audit_fields }),
    )
    .await?;
    tx.commit().await?;

    // Return updated quotas
    let quotas = QuotasResponse {
        org_id: id,
        max_requests_per_day: request.max_requests_per_day,
        max_storage_bytes: request.max_storage_bytes,
        max_concurrent_sessions: request.max_concurrent_sessions,
        max_executors: request.max_executors,
    };

    Ok(Json(quotas))
}
