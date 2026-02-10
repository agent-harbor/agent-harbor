// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Audit log query API handlers.
//!
//! This module provides endpoints for querying audit logs with filtering
//! and pagination. Audit logs track security-relevant events like filesystem
//! access decisions, API calls, and administrative actions.

use crate::models::{AuditLogEntry, AuditLogQuery, AuditLogResponse};
use crate::tenants::{AdminApiError, AdminApiState};
use axum::{
    extract::{Query, State},
    Json,
};
use sqlx::Row;
use std::sync::Arc;
use tracing::info;
use validator::Validate;

/// Query audit logs with filtering.
///
/// # Security
/// Requires admin role authentication.
///
/// # Filtering
/// The following filters are supported:
/// - tenant_id: Filter by tenant UUID
/// - session_id: Filter by session ID
/// - event_type: Filter by event type (e.g., "fs_access_decision")
/// - path: Filter by path (contains match)
/// - denied_only: Show only denied events (allowed=false)
/// - start_time: Filter events after this Unix timestamp
/// - end_time: Filter events before this Unix timestamp
///
/// # Pagination
/// Use limit and offset parameters for pagination.
/// Maximum limit is 1000 entries per request.
#[utoipa::path(
    get,
    path = "/admin/audit-logs",
    params(AuditLogQuery),
    responses(
        (status = 200, description = "Audit log entries", body = AuditLogResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn query_audit_logs(
    State(state): State<Arc<AdminApiState>>,
    Query(query): Query<AuditLogQuery>,
) -> Result<Json<AuditLogResponse>, AdminApiError> {
    // Validate query parameters
    query.validate()?;

    info!("Querying audit logs with filters: {:?}", query);

    // Build WHERE clause based on filters
    let mut conditions = Vec::new();
    let mut params: Vec<String> = Vec::new();

    if let Some(tenant_id) = &query.tenant_id {
        conditions.push("tenant_id = ?");
        params.push(tenant_id.clone());
    }

    if let Some(session_id) = &query.session_id {
        conditions.push("session_id = ?");
        params.push(session_id.clone());
    }

    if let Some(event_type) = &query.event_type {
        conditions.push("event_type = ?");
        params.push(event_type.clone());
    }

    if let Some(path) = &query.path {
        conditions.push("path LIKE ?");
        params.push(format!("%{}%", path));
    }

    if query.denied_only {
        conditions.push("allowed = 0"); // SQLite uses 0 for false
    }

    if let Some(start_time) = query.start_time {
        conditions.push("timestamp >= ?");
        params.push(start_time.to_string());
    }

    if let Some(end_time) = query.end_time {
        conditions.push("timestamp <= ?");
        params.push(end_time.to_string());
    }

    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };

    // Get total count
    let count_query = format!(
        "SELECT COUNT(*) as count FROM audit_events {}",
        where_clause
    );

    let mut count_q = sqlx::query(&count_query);
    for param in &params {
        count_q = count_q.bind(param);
    }
    let total_row = count_q.fetch_one(state.db.pool()).await?;
    let total: i64 = total_row.get("count");

    // Query audit events
    // Security note: Using parameterized queries to prevent SQL injection.
    // The limit and offset are added as bound parameters, not string interpolation.
    let select_query = format!(
        "SELECT id, tenant_id, session_id, timestamp, event_type, path, operation,
                pid, allowed, reason, details, created_at
         FROM audit_events
         {}
         ORDER BY timestamp DESC
         LIMIT ? OFFSET ?",
        where_clause
    );

    let mut select_q = sqlx::query(&select_query);
    for param in &params {
        select_q = select_q.bind(param);
    }
    // Bind limit and offset as parameters to prevent SQL injection
    select_q = select_q.bind(query.limit as i64);
    select_q = select_q.bind(query.offset as i64);

    let rows = select_q.fetch_all(state.db.pool()).await?;

    let entries: Vec<AuditLogEntry> = rows
        .iter()
        .map(|row| {
            let allowed_int: i64 = row.get("allowed");
            let details_str: Option<String> = row.try_get("details").ok().flatten();

            AuditLogEntry {
                id: row.get::<i64, _>("id") as u64,
                tenant_id: row.get("tenant_id"),
                session_id: row.try_get("session_id").ok().flatten(),
                timestamp: row.get::<i64, _>("timestamp"),
                event_type: row.get("event_type"),
                path: row.get("path"),
                operation: row.get("operation"),
                pid: row.get::<i64, _>("pid") as i32,
                allowed: allowed_int != 0,
                reason: row.try_get("reason").ok().flatten(),
                details: details_str.and_then(|s| serde_json::from_str(&s).ok()),
                created_at: row.get("created_at"),
            }
        })
        .collect();

    Ok(Json(AuditLogResponse {
        entries,
        total: total as u64,
    }))
}
