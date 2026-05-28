// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tenant CRUD API handlers.
//!
//! This module provides REST API endpoints for managing tenants in the
//! multi-tenant system. All operations require admin role authentication.

use crate::{
    audit::record_admin_audit_event,
    auth::AdminActor,
    models::{
        CreateTenantRequest, ErrorResponse, PaginationQuery, TenantListResponse, TenantResponse,
        TenantStatus, UpdateTenantRequest,
    },
};
use ah_local_db::{Database, TenantId};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use sqlx::Row;
use std::sync::Arc;
use tracing::{error, info};
use validator::Validate;

// =============================================================================
// State
// =============================================================================

/// Shared application state for admin API handlers.
#[derive(Clone)]
pub struct AdminApiState {
    /// Database connection pool
    pub db: Database,
}

impl AdminApiState {
    /// Create a new AdminApiState.
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

// =============================================================================
// API Handlers
// =============================================================================

/// List all tenants (paginated).
///
/// # Security
/// Requires admin role authentication.
///
/// # Pagination
/// Uses cursor-based pagination. The `cursor` from the response should be
/// passed as the `cursor` query parameter for the next page.
#[utoipa::path(
    get,
    path = "/admin/tenants",
    params(PaginationQuery),
    responses(
        (status = 200, description = "List of tenants", body = TenantListResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn list_tenants(
    State(state): State<Arc<AdminApiState>>,
    Query(pagination): Query<PaginationQuery>,
) -> Result<Json<TenantListResponse>, AdminApiError> {
    // Validate pagination parameters
    pagination.validate()?;

    info!("Listing tenants with pagination: {:?}", pagination);

    // Parse cursor if provided
    let offset = if let Some(cursor) = &pagination.cursor {
        cursor
            .parse::<usize>()
            .map_err(|_| AdminApiError::BadRequest("Invalid cursor format".to_string()))?
    } else {
        0
    };

    // Query tenants from database
    // Security note: Using parameterized queries to prevent SQL injection.
    // The limit and offset values are validated by the Validate trait before reaching here.
    let limit_with_extra = (pagination.limit + 1) as i64;
    let offset_val = offset as i64;

    let rows = sqlx::query(
        "SELECT id, name, slug, status, settings, created_at, updated_at
         FROM tenants
         WHERE status != 'deleted'
         ORDER BY created_at DESC
         LIMIT ? OFFSET ?",
    )
    .bind(limit_with_extra)
    .bind(offset_val)
    .fetch_all(state.db.pool())
    .await?;

    // Check if there are more results
    let has_more = rows.len() > pagination.limit;
    let tenants: Vec<TenantResponse> = rows
        .iter()
        .take(pagination.limit)
        .map(|row| {
            let status_str: String = row.get("status");
            TenantResponse {
                id: row.get("id"),
                name: row.get("name"),
                slug: row.get("slug"),
                status: status_str.parse().unwrap_or(TenantStatus::Active),
                settings: row
                    .try_get::<Option<String>, _>("settings")
                    .ok()
                    .flatten()
                    .and_then(|s: String| serde_json::from_str(&s).ok()),
                created_at: row.get("created_at"),
                updated_at: row.get("updated_at"),
            }
        })
        .collect();

    // Get total count
    let total_row = sqlx::query("SELECT COUNT(*) as count FROM tenants WHERE status != 'deleted'")
        .fetch_one(state.db.pool())
        .await?;
    let total: i64 = total_row.get("count");

    let next_cursor = if has_more {
        Some((offset + pagination.limit).to_string())
    } else {
        None
    };

    Ok(Json(TenantListResponse {
        tenants,
        total: total as u64,
        next_cursor,
    }))
}

/// Get a specific tenant by ID.
///
/// # Security
/// Requires admin role authentication.
#[utoipa::path(
    get,
    path = "/admin/tenants/{id}",
    params(
        ("id" = String, Path, description = "Tenant UUID")
    ),
    responses(
        (status = 200, description = "Tenant details", body = TenantResponse),
        (status = 404, description = "Tenant not found", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn get_tenant(
    State(state): State<Arc<AdminApiState>>,
    Path(id): Path<String>,
) -> Result<Json<TenantResponse>, AdminApiError> {
    // Validate UUID format
    let _tenant_id = TenantId::new(&id)?;

    info!("Getting tenant: {}", id);

    let row = sqlx::query(
        "SELECT id, name, slug, status, settings, created_at, updated_at
         FROM tenants WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(state.db.pool())
    .await?;

    let row = row.ok_or(AdminApiError::NotFound(format!("Tenant {} not found", id)))?;

    let status_str: String = row.get("status");
    let tenant = TenantResponse {
        id: row.get("id"),
        name: row.get("name"),
        slug: row.get("slug"),
        status: status_str.parse().unwrap_or(TenantStatus::Active),
        settings: row
            .try_get::<Option<String>, _>("settings")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok()),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    };

    Ok(Json(tenant))
}

/// Create a new tenant.
///
/// # Security
/// Requires admin role authentication.
///
/// # Validation
/// - Name must be 1-255 characters
/// - Slug must be 1-64 characters, lowercase letters, numbers, and hyphens only
/// - Slug must be unique across all tenants
#[utoipa::path(
    post,
    path = "/admin/tenants",
    request_body = CreateTenantRequest,
    responses(
        (status = 201, description = "Tenant created", body = TenantResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 409, description = "Tenant slug already exists", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn create_tenant(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<AdminActor>,
    Json(request): Json<CreateTenantRequest>,
) -> Result<Response, AdminApiError> {
    // Validate request
    request.validate()?;

    info!(
        "Creating tenant: name={}, slug={}",
        request.name, request.slug
    );

    // Check if slug already exists
    let existing = sqlx::query("SELECT id FROM tenants WHERE slug = ?")
        .bind(&request.slug)
        .fetch_optional(state.db.pool())
        .await?;

    if existing.is_some() {
        return Err(AdminApiError::Conflict(format!(
            "Tenant with slug '{}' already exists",
            request.slug
        )));
    }

    // Generate new UUID for tenant
    let tenant_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    let settings_json = request.settings.as_ref().map(serde_json::to_string).transpose()?;

    // Insert tenant
    sqlx::query(
        "INSERT INTO tenants (id, name, slug, status, settings, created_at, updated_at)
         VALUES (?, ?, ?, 'active', ?, ?, ?)",
    )
    .bind(&tenant_id)
    .bind(&request.name)
    .bind(&request.slug)
    .bind(&settings_json)
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await?;

    info!("Created tenant {} ({})", tenant_id, request.slug);

    record_admin_audit_event(
        &state,
        &tenant_id,
        &actor,
        "create_tenant",
        format!("admin:tenant:{}", tenant_id),
        serde_json::json!({}),
    )
    .await?;

    // Return created tenant
    let tenant = TenantResponse {
        id: tenant_id,
        name: request.name,
        slug: request.slug,
        status: TenantStatus::Active,
        settings: request.settings,
        created_at: now.clone(),
        updated_at: now,
    };

    Ok((StatusCode::CREATED, Json(tenant)).into_response())
}

/// Update an existing tenant.
///
/// # Security
/// Requires admin role authentication.
///
/// # Validation
/// - If name is provided, must be 1-255 characters
/// - Status must be one of: active, suspended, deleted
#[utoipa::path(
    put,
    path = "/admin/tenants/{id}",
    params(
        ("id" = String, Path, description = "Tenant UUID")
    ),
    request_body = UpdateTenantRequest,
    responses(
        (status = 200, description = "Tenant updated", body = TenantResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 404, description = "Tenant not found", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn update_tenant(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<AdminActor>,
    Path(id): Path<String>,
    Json(request): Json<UpdateTenantRequest>,
) -> Result<Json<TenantResponse>, AdminApiError> {
    // Validate request
    request.validate()?;

    // Validate UUID format
    let _tenant_id = TenantId::new(&id)?;

    info!("Updating tenant: {}", id);

    // Check if tenant exists
    let existing = sqlx::query("SELECT id FROM tenants WHERE id = ?")
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await?;

    if existing.is_none() {
        return Err(AdminApiError::NotFound(format!("Tenant {} not found", id)));
    }

    // Build UPDATE query dynamically based on provided fields
    let mut updates = Vec::new();
    let mut query_params: Vec<String> = Vec::new();
    let mut audit_fields = Vec::new();

    if let Some(name) = &request.name {
        updates.push("name = ?");
        query_params.push(name.clone());
        audit_fields.push("name");
    }

    if let Some(status) = &request.status {
        updates.push("status = ?");
        query_params.push(status.to_string());
        audit_fields.push("status");
    }

    if let Some(settings) = &request.settings {
        updates.push("settings = ?");
        query_params.push(serde_json::to_string(settings)?);
        audit_fields.push("settings");
    }

    if updates.is_empty() {
        return Err(AdminApiError::BadRequest("No fields to update".to_string()));
    }

    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    updates.push("updated_at = ?");
    query_params.push(now.clone());

    let update_query = format!("UPDATE tenants SET {} WHERE id = ?", updates.join(", "));

    let mut query = sqlx::query(&update_query);
    for param in &query_params {
        query = query.bind(param);
    }
    query = query.bind(&id);

    query.execute(state.db.pool()).await?;

    info!("Updated tenant {}", id);

    record_admin_audit_event(
        &state,
        &id,
        &actor,
        "update_tenant",
        format!("admin:tenant:{}", id),
        serde_json::json!({ "updated_fields": audit_fields }),
    )
    .await?;

    // Fetch and return updated tenant
    let row = sqlx::query(
        "SELECT id, name, slug, status, settings, created_at, updated_at
         FROM tenants WHERE id = ?",
    )
    .bind(&id)
    .fetch_one(state.db.pool())
    .await?;

    let status_str: String = row.get("status");
    let tenant = TenantResponse {
        id: row.get("id"),
        name: row.get("name"),
        slug: row.get("slug"),
        status: status_str.parse().unwrap_or(TenantStatus::Active),
        settings: row
            .try_get::<Option<String>, _>("settings")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok()),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    };

    Ok(Json(tenant))
}

/// Soft-delete a tenant.
///
/// # Security
/// Requires admin role authentication.
///
/// # Behavior
/// This performs a soft delete by setting the tenant status to 'deleted'.
/// The tenant data is preserved for audit purposes but the tenant cannot
/// access the system. The audit trail is preserved.
#[utoipa::path(
    delete,
    path = "/admin/tenants/{id}",
    params(
        ("id" = String, Path, description = "Tenant UUID")
    ),
    responses(
        (status = 204, description = "Tenant deleted"),
        (status = 404, description = "Tenant not found", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn delete_tenant(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<AdminActor>,
    Path(id): Path<String>,
) -> Result<StatusCode, AdminApiError> {
    // Validate UUID format
    let _tenant_id = TenantId::new(&id)?;

    info!("Soft-deleting tenant: {}", id);

    // Check if tenant exists
    let existing = sqlx::query("SELECT id, status FROM tenants WHERE id = ?")
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await?;

    let row = existing.ok_or(AdminApiError::NotFound(format!("Tenant {} not found", id)))?;

    let current_status: String = row.get("status");
    if current_status == "deleted" {
        return Err(AdminApiError::BadRequest(
            "Tenant is already deleted".to_string(),
        ));
    }

    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    // Soft delete by updating status
    sqlx::query("UPDATE tenants SET status = 'deleted', updated_at = ? WHERE id = ?")
        .bind(&now)
        .bind(&id)
        .execute(state.db.pool())
        .await?;

    info!("Soft-deleted tenant {}", id);

    record_admin_audit_event(
        &state,
        &id,
        &actor,
        "delete_tenant",
        format!("admin:tenant:{}", id),
        serde_json::json!({}),
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

// =============================================================================
// Error Handling
// =============================================================================

/// Admin API error types.
#[derive(Debug, thiserror::Error)]
pub enum AdminApiError {
    #[error("Bad request: {0}")]
    BadRequest(String),

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("Conflict: {0}")]
    Conflict(String),

    #[error("Database error: {0}")]
    Database(#[from] ah_local_db::Error),

    #[error("Validation error: {0}")]
    Validation(#[from] validator::ValidationErrors),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("SQL error: {0}")]
    Sql(#[from] sqlx::Error),
}

impl IntoResponse for AdminApiError {
    fn into_response(self) -> Response {
        let (status, error_type, message) = match self {
            AdminApiError::BadRequest(msg) => (StatusCode::BAD_REQUEST, "bad_request", msg),
            AdminApiError::NotFound(msg) => (StatusCode::NOT_FOUND, "not_found", msg),
            AdminApiError::Conflict(msg) => (StatusCode::CONFLICT, "conflict", msg),
            AdminApiError::Validation(err) => (
                StatusCode::BAD_REQUEST,
                "validation_error",
                format!("Validation failed: {}", err),
            ),
            AdminApiError::Database(err) => {
                error!("Database error: {}", err);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "database_error",
                    "Internal server error".to_string(),
                )
            }
            AdminApiError::Json(err) => (
                StatusCode::BAD_REQUEST,
                "json_error",
                format!("JSON parsing error: {}", err),
            ),
            AdminApiError::Sql(err) => {
                error!("SQL error: {}", err);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "database_error",
                    "Internal server error".to_string(),
                )
            }
        };

        let body = Json(ErrorResponse {
            error: error_type.to_string(),
            message,
            details: None,
        });

        (status, body).into_response()
    }
}
