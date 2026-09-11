// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Usage statistics API handlers.
//!
//! This module provides endpoints for retrieving tenant usage statistics
//! including request counts, storage usage, active sessions, and executor counts.

use crate::models::UsageStatsResponse;
use crate::tenants::{AdminApiError, AdminApiState, org_exists_on};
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

    let mut tx = state.begin_tenant_operation(&id).await?;
    if !org_exists_on(&state, tx.as_mut(), &id).await? {
        return Err(AdminApiError::NotFound(format!("Tenant {} not found", id)));
    }

    let stats = compute_usage_stats_on(&state, tx.as_mut(), &id).await?;
    tx.commit().await?;
    Ok(Json(stats))
}

/// Compute every usage counter for one org.
///
/// Shared by the admin dashboard and the tenant portal so both report the same
/// numbers from the same queries. Every counter here is scoped by `org_id`;
/// there is no unscoped variant, which is what keeps a portal caller from ever
/// observing another tenant's traffic.
pub(crate) async fn compute_usage_stats(
    state: &Arc<AdminApiState>,
    org_id: &str,
) -> Result<UsageStatsResponse, AdminApiError> {
    let mut tx = state.begin_tenant_operation(org_id).await?;
    let stats = compute_usage_stats_on(state, tx.as_mut(), org_id).await?;
    tx.commit().await?;
    Ok(stats)
}

pub(crate) async fn compute_usage_stats_on(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
) -> Result<UsageStatsResponse, AdminApiError> {
    // Count today's API requests recorded for this tenant
    let requests_today = calculate_requests_today(state, &mut *conn, org_id).await?;

    // Calculate storage usage
    // This would sum up sizes of all tenant data (tasks, sessions, events, etc.)
    let storage_bytes_used = calculate_storage_usage(state, &mut *conn, org_id).await?;

    // Count active sessions
    let active_sessions = count_active_sessions(state, &mut *conn, org_id).await?;

    // Count executors enrolled for this tenant
    let executor_count = count_executors(state, &mut *conn, org_id).await?;

    let computed_at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    Ok(UsageStatsResponse {
        org_id: org_id.to_string(),
        requests_today,
        storage_bytes_used,
        active_sessions,
        executor_count,
        computed_at,
    })
}

/// Calculate the number of API requests made today by the tenant.
///
/// `audit_events` is this deployment's request log: every API request that is
/// attributed to an org is recorded there with `event_type = 'api_access'` and
/// a Unix-seconds `timestamp` (see `ah_local_db::AuditEventStore`). The count
/// is therefore derived, not estimated.
///
/// Admin-plane events are excluded. `record_admin_audit_event` writes its
/// resource path as `admin:tenant:<id>...`; those rows describe operations an
/// operator performed *on* the tenant, not requests made *by* the tenant, and
/// counting them against `max_requests_per_day` (the tenant's rate-limit
/// ceiling) would be wrong.
///
/// The window is the current UTC day, matching the `requests_today` /
/// `max_requests_per_day` contract.
async fn calculate_requests_today(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
) -> Result<u64, AdminApiError> {
    let start_of_day = chrono::Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("midnight is a valid time on every date")
        .and_utc()
        .timestamp();

    let sql = state.portable_sql_conn(
        conn,
        "SELECT COUNT(*) FROM audit_events
         WHERE CAST(org_id AS TEXT) = ?
           AND event_type = 'api_access'
           AND timestamp >= ?
           AND path NOT LIKE 'admin:%'",
    );
    let count: i64 = sqlx::query_scalar(&sql)
        .bind(org_id)
        .bind(start_of_day)
        .fetch_one(&mut *conn)
        .await?;

    Ok(count.max(0) as u64)
}

/// Calculate storage usage for a tenant.
///
/// This estimates storage by counting records in various tables.
/// A more accurate implementation would sum actual data sizes.
async fn calculate_storage_usage(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
) -> Result<u64, AdminApiError> {
    // Estimate storage by counting records and applying average sizes
    // This is a rough estimate - a better approach would be to track
    // actual sizes in the database

    let mut total_bytes = 0u64;

    // Count tasks (estimate 1KB per task)
    let sql = state.portable_sql_conn(
        conn,
        "SELECT COUNT(*) FROM tasks WHERE CAST(org_id AS TEXT) = ?",
    );
    let task_count: i64 = sqlx::query_scalar(&sql).bind(org_id).fetch_one(&mut *conn).await?;
    total_bytes += (task_count as u64) * 1024;

    // Count sessions (estimate 2KB per session)
    let sql = state.portable_sql_conn(
        conn,
        "SELECT COUNT(*) FROM sessions WHERE CAST(org_id AS TEXT) = ?",
    );
    let session_count: i64 = sqlx::query_scalar(&sql).bind(org_id).fetch_one(&mut *conn).await?;
    total_bytes += (session_count as u64) * 2048;

    // Count events (estimate 512 bytes per event)
    let sql = state.portable_sql_conn(
        conn,
        "SELECT COUNT(*) FROM events WHERE CAST(org_id AS TEXT) = ?",
    );
    let event_count: i64 = sqlx::query_scalar(&sql).bind(org_id).fetch_one(&mut *conn).await?;
    total_bytes += (event_count as u64) * 512;

    // Count audit events (estimate 512 bytes per event)
    let sql = state.portable_sql_conn(
        conn,
        "SELECT COUNT(*) FROM audit_events WHERE CAST(org_id AS TEXT) = ?",
    );
    let audit_count: i64 = sqlx::query_scalar(&sql).bind(org_id).fetch_one(&mut *conn).await?;
    total_bytes += (audit_count as u64) * 512;

    Ok(total_bytes)
}

/// Count active sessions for a tenant.
///
/// Active sessions are those with status 'running' or 'paused'.
async fn count_active_sessions(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
) -> Result<u32, AdminApiError> {
    let sql = state.portable_sql_conn(
        conn,
        "SELECT COUNT(*) FROM sessions
         WHERE CAST(org_id AS TEXT) = ? AND status IN ('running', 'paused')",
    );
    let count: i64 = sqlx::query_scalar(&sql).bind(org_id).fetch_one(&mut *conn).await?;

    Ok(count as u32)
}

/// Count the executors enrolled for a tenant.
///
/// An executor "belongs to" an org when it holds a live (non-revoked) SVID
/// issuance for that org — a row in `issued_svids` with `tenant = <org id>`
/// and `revoked_at IS NULL`. This is exactly the predicate the placement
/// matcher uses for org-level executor selection (see
/// `ah_local_db::placement::PlacementScope`), so the number reported here is
/// the same population that `max_executors` is meant to cap.
///
/// `issued_svids` records one row per issuance, and an executor is re-issued
/// on certificate rotation, so the count is over DISTINCT `vm_id` (the logical
/// executor id) rather than over rows.
async fn count_executors(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
) -> Result<u32, AdminApiError> {
    let sql = state.portable_sql_conn(
        conn,
        "SELECT COUNT(DISTINCT vm_id) FROM issued_svids
         WHERE CAST(tenant AS TEXT) = ? AND revoked_at IS NULL",
    );
    let count: i64 = sqlx::query_scalar(&sql).bind(org_id).fetch_one(&mut *conn).await?;

    Ok(count.max(0) as u32)
}
