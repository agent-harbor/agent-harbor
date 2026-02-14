// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Usage statistics API handlers.
//!
//! This module provides endpoints for retrieving tenant usage statistics
//! including request counts, storage usage, active sessions, and executor counts.

use crate::models::UsageStatsResponse;
use crate::tenants::{AdminApiError, AdminApiState};
use ah_local_db::TenantId;
use axum::{
    Json,
    extract::{Path, State},
};
use std::sync::Arc;
use tracing::info;

/// Get usage statistics for a tenant.
///
/// # Security
/// Requires admin role authentication.
///
/// # Statistics Included
/// - requests_today: Number of API requests in the current day (UTC)
/// - storage_bytes_used: Total storage used by tenant data
/// - active_sessions: Number of currently running sessions
/// - executor_count: Total number of executors for this tenant
#[utoipa::path(
    get,
    path = "/admin/tenants/{id}/usage",
    params(
        ("id" = String, Path, description = "Tenant UUID")
    ),
    responses(
        (status = 200, description = "Usage statistics", body = UsageStatsResponse),
        (status = 404, description = "Tenant not found", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn get_usage_stats(
    State(state): State<Arc<AdminApiState>>,
    Path(id): Path<String>,
) -> Result<Json<UsageStatsResponse>, AdminApiError> {
    // Validate UUID format
    let _tenant_id = TenantId::new(&id)?;

    info!("Getting usage statistics for tenant: {}", id);

    // Check if tenant exists
    let tenant = sqlx::query("SELECT id FROM tenants WHERE id = ?")
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await?;

    if tenant.is_none() {
        return Err(AdminApiError::NotFound(format!("Tenant {} not found", id)));
    }

    // Calculate requests today
    // For this, we'd need a request log table, which doesn't exist yet
    // For now, return 0 as placeholder
    let requests_today = calculate_requests_today(&state, &id).await?;

    // Calculate storage usage
    // This would sum up sizes of all tenant data (tasks, sessions, events, etc.)
    let storage_bytes_used = calculate_storage_usage(&state, &id).await?;

    // Count active sessions
    let active_sessions = count_active_sessions(&state, &id).await?;

    // Count executors
    // This would query an executors table if it exists
    // For now, return 0 as placeholder
    let executor_count = 0;

    let computed_at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    Ok(Json(UsageStatsResponse {
        tenant_id: id,
        requests_today,
        storage_bytes_used,
        active_sessions,
        executor_count,
        computed_at,
    }))
}

/// Calculate the number of API requests made today by the tenant.
///
/// This would typically query a request_log table with timestamps.
/// For now, we return 0 as a placeholder until such a table is created.
async fn calculate_requests_today(
    _state: &Arc<AdminApiState>,
    _tenant_id: &str,
) -> Result<u64, AdminApiError> {
    // TODO: Implement request logging and counting
    // This would query something like:
    // SELECT COUNT(*) FROM request_log
    // WHERE tenant_id = ? AND timestamp >= ?
    // (start of current day in UTC)

    Ok(0)
}

/// Calculate storage usage for a tenant.
///
/// This estimates storage by counting records in various tables.
/// A more accurate implementation would sum actual data sizes.
async fn calculate_storage_usage(
    state: &Arc<AdminApiState>,
    tenant_id: &str,
) -> Result<u64, AdminApiError> {
    // Estimate storage by counting records and applying average sizes
    // This is a rough estimate - a better approach would be to track
    // actual sizes in the database

    let mut total_bytes = 0u64;

    // Count tasks (estimate 1KB per task)
    let task_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE tenant_id = ?")
        .bind(tenant_id)
        .fetch_one(state.db.pool())
        .await?;
    total_bytes += (task_count as u64) * 1024;

    // Count sessions (estimate 2KB per session)
    let session_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE tenant_id = ?")
            .bind(tenant_id)
            .fetch_one(state.db.pool())
            .await?;
    total_bytes += (session_count as u64) * 2048;

    // Count events (estimate 512 bytes per event)
    let event_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE tenant_id = ?")
        .bind(tenant_id)
        .fetch_one(state.db.pool())
        .await?;
    total_bytes += (event_count as u64) * 512;

    // Count audit events (estimate 512 bytes per event)
    let audit_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE tenant_id = ?")
            .bind(tenant_id)
            .fetch_one(state.db.pool())
            .await?;
    total_bytes += (audit_count as u64) * 512;

    Ok(total_bytes)
}

/// Count active sessions for a tenant.
///
/// Active sessions are those with status 'running' or 'paused'.
async fn count_active_sessions(
    state: &Arc<AdminApiState>,
    tenant_id: &str,
) -> Result<u32, AdminApiError> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions
         WHERE tenant_id = ? AND status IN ('running', 'paused')",
    )
    .bind(tenant_id)
    .fetch_one(state.db.pool())
    .await?;

    Ok(count as u32)
}
