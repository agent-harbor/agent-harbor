// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Audit log query API handlers.
//!
//! This module provides endpoints for querying audit logs with filtering
//! and pagination. Audit logs track security-relevant events like filesystem
//! access decisions, API calls, and administrative actions.

use crate::auth::AdminActor;
use crate::models::{AuditLogEntry, AuditLogQuery, AuditLogResponse};
use crate::tenants::{AdminApiError, AdminApiState};
use ah_local_db::{AuditEventType, CreateAuditEventParams, FsOperation, TenantId};
use axum::{
    Json,
    extract::{Query, State},
};
use sqlx::Row;
use std::sync::Arc;
use tracing::info;
use validator::Validate;

/// Persist a redacted audit event for a sensitive admin API operation.
///
/// The details object intentionally records a stable admin token fingerprint
/// rather than the bearer token itself. Callers should pass only identifiers and
/// field names needed for traceability, not secrets, hashes, descriptions, or
/// customer-provided free-form values.
pub async fn record_admin_audit_event(
    state: &AdminApiState,
    org_id: &str,
    actor: &AdminActor,
    operation: &str,
    resource_path: String,
    extra_details: serde_json::Value,
) -> Result<(), AdminApiError> {
    let mut tx = state.begin_tenant_operation(org_id).await?;
    record_admin_audit_event_on(
        state,
        tx.as_mut(),
        org_id,
        actor,
        operation,
        resource_path,
        extra_details,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Transaction-aware form used when the audited mutation and its audit record
/// must commit atomically under one signed organization context.
pub(crate) async fn record_admin_audit_event_on(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    actor: &AdminActor,
    operation: &str,
    resource_path: String,
    extra_details: serde_json::Value,
) -> Result<(), AdminApiError> {
    let mut details = serde_json::Map::new();
    details.insert(
        "actor_token_id".to_string(),
        serde_json::Value::String(actor.token_id().to_string()),
    );
    details.insert(
        "operation".to_string(),
        serde_json::Value::String(operation.to_string()),
    );
    details.insert(
        "org_id".to_string(),
        serde_json::Value::String(org_id.to_string()),
    );

    if let serde_json::Value::Object(extra) = extra_details {
        details.extend(extra);
    }

    insert_audit_event_on(
        state,
        conn,
        org_id,
        &CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::ApiAccess,
            path: resource_path,
            operation: FsOperation::Other(operation.to_string()),
            pid: 0,
            allowed: true,
            reason: None,
            details: Some(serde_json::Value::Object(details)),
        },
    )
    .await?;

    Ok(())
}

/// Insert an audit row on a caller-owned signed transaction.
///
/// Keeping this primitive in the Admin API avoids opening a second pool-backed
/// transaction through `AuditEventStore`: a portal mutation and the event that
/// explains it either both commit or both roll back.
pub(crate) async fn insert_audit_event_on(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    event: &CreateAuditEventParams,
) -> Result<(), AdminApiError> {
    let details = event.details.as_ref().map(serde_json::to_string).transpose()?;
    let sql = state.portable_sql_conn(
        conn,
        "INSERT INTO audit_events (
             org_id, session_id, timestamp, event_type, path, operation, pid,
             allowed, reason, details
         ) VALUES (@UUID@, ?, ?, ?, ?, ?, ?, ?, ?, @JSON@)",
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(&event.session_id)
        .bind(event.timestamp)
        .bind(event.event_type.to_string())
        .bind(&event.path)
        .bind(event.operation.to_string())
        .bind(event.pid)
        .bind(event.allowed)
        .bind(&event.reason)
        .bind(&details)
        .execute(conn)
        .await?;
    Ok(())
}

/// Query audit logs with filtering.
///
/// # Security
/// Requires admin role authentication.
///
/// # Filtering
/// The following filters are supported:
/// - org_id: Filter by tenant UUID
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

    // Hosted audit history is either one explicitly named organization under
    // its signed context, or a separately authorized maintenance read. The
    // standalone hosted binary does not carry maintenance authority yet, so an
    // unfiltered cross-org query fails closed. SQLite keeps the local operator
    // behavior through `begin_global_operation`.
    let mut tx = if let Some(org_id) = query.org_id.as_deref() {
        TenantId::new(org_id)?;
        state.begin_tenant_operation(org_id).await?
    } else {
        state.begin_global_operation("audit history query").await?
    };

    // Build WHERE clause based on filters
    let mut conditions = Vec::new();
    let mut params: Vec<String> = Vec::new();

    if let Some(org_id) = &query.org_id {
        conditions.push("CAST(org_id AS TEXT) = ?");
        params.push(org_id.clone());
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
        // Both PostgreSQL and SQLite accept the SQL boolean literal; the
        // underlying columns are BOOLEAN and INTEGER respectively.
        conditions.push("allowed = FALSE");
    }

    if let Some(start_time) = query.start_time {
        conditions.push("timestamp >= @BIGINT@");
        params.push(start_time.to_string());
    }

    if let Some(end_time) = query.end_time {
        conditions.push("timestamp <= @BIGINT@");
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

    let count_query = state.portable_sql_conn(tx.as_mut(), &count_query);
    let mut count_q = sqlx::query(&count_query);
    for param in &params {
        count_q = count_q.bind(param);
    }
    let total_row = count_q.fetch_one(tx.as_mut()).await?;
    let total: i64 = total_row.get("count");

    // Query audit events
    // Security note: Using parameterized queries to prevent SQL injection.
    // The limit and offset are added as bound parameters, not string interpolation.
    let select_query = format!(
        "SELECT id, CAST(org_id AS TEXT) AS org_id, session_id, timestamp,
                event_type, path, operation,
                pid, CASE WHEN allowed THEN 1 ELSE 0 END AS allowed,
                reason, CAST(details AS TEXT) AS details,
                CAST(created_at AS TEXT) AS created_at
         FROM audit_events
         {}
         ORDER BY timestamp DESC
         LIMIT ? OFFSET ?",
        where_clause
    );

    let select_query = state.portable_sql_conn(tx.as_mut(), &select_query);
    let mut select_q = sqlx::query(&select_query);
    for param in &params {
        select_q = select_q.bind(param);
    }
    // Bind limit and offset as parameters to prevent SQL injection
    select_q = select_q.bind(query.limit as i64);
    select_q = select_q.bind(query.offset as i64);

    let rows = select_q.fetch_all(tx.as_mut()).await?;
    tx.commit().await?;

    let entries: Vec<AuditLogEntry> = rows
        .iter()
        .map(|row| {
            let allowed_int: i64 = row.get("allowed");
            let details_str: Option<String> = row.try_get("details").ok().flatten();

            AuditLogEntry {
                id: row.get::<i64, _>("id") as u64,
                org_id: row.get("org_id"),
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
