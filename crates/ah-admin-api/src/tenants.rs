// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tenant CRUD API handlers.
//!
//! This module provides REST API endpoints for managing tenants in the
//! multi-tenant system. All operations require admin role authentication.

use crate::{
    audit::record_admin_audit_event_on,
    auth::AdminActor,
    credential_resolver::{
        HostedApiKeyCredentialResolver, HostedDatabaseIdentity, hosted_database_identity,
    },
    models::{
        CreateTenantRequest, ErrorResponse, PaginationQuery, TenantListResponse, TenantResponse,
        TenantStatus, UpdateTenantRequest,
    },
};
use ah_local_db::{
    Database, DatabaseBackend, TenantId, TenantTransactionContext, db_time::conn_is_postgres,
    dialect::portable_conn,
};
use ah_platform_api::{
    schema::PgNames,
    security::{
        OrgContextSigner, assert_connected_principal_safe_in, assert_hosted_db_safe_in,
        verify_org_context_signer,
    },
};
use async_trait::async_trait;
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
    request_scoped: bool,
    hosted_names: Option<PgNames>,
    hosted_database_identity: Option<HostedDatabaseIdentity>,
    api_key_credential_resolver: Option<Arc<HostedApiKeyCredentialResolver>>,
}

#[derive(Debug)]
struct PlatformTenantTransactionContext {
    signer: OrgContextSigner,
}

#[async_trait]
impl TenantTransactionContext for PlatformTenantTransactionContext {
    async fn establish(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        org_id: &str,
    ) -> Result<(), sqlx::Error> {
        ah_platform_api::security::set_org_context(tx, &self.signer, org_id).await
    }
}

impl AdminApiState {
    /// Construct explicit local compatibility state.
    ///
    /// This path intentionally supports SQLite only. PostgreSQL serving must
    /// use [`Self::for_database`] so a caller cannot accidentally turn an
    /// owner or migration pool into unrestricted request state.
    pub fn new(db: Database) -> Result<Self, AdminApiError> {
        if db.backend() != DatabaseBackend::Sqlite {
            return Err(AdminApiError::Configuration(
                "local Admin API compatibility state requires a SQLite database; PostgreSQL must use the validated production constructor"
                    .to_string(),
            ));
        }
        Ok(Self {
            db,
            request_scoped: false,
            hosted_names: None,
            hosted_database_identity: None,
            api_key_credential_resolver: None,
        })
    }

    /// Construct production request state from an explicit platform signer.
    ///
    /// The signer is a required typed argument rather than optional state
    /// inferred from the environment or previously attached to `db`. This
    /// constructor owns attaching it to the request-role pool; every tenant
    /// operation therefore reaches PostgreSQL through the same authenticated
    /// transaction path. SQLite callers must use [`Self::new`] explicitly.
    pub async fn for_database(
        db: Database,
        signer: OrgContextSigner,
        names: PgNames,
    ) -> Result<Self, AdminApiError> {
        if db.backend() != DatabaseBackend::Postgres {
            db.pool().close().await;
            return Err(AdminApiError::Configuration(
                "hosted Admin API state requires a PostgreSQL request-role database".to_string(),
            ));
        }

        let validation = async {
            // A PostgreSQL URL is not, by itself, request authority. Reuse the
            // platform's canonical connected-principal assertion so an owner,
            // migrator, SET ROLE surrogate, cross-plane role, or privileged login
            // is rejected before a router can retain the pool.
            let principal = assert_connected_principal_safe_in(db.pool(), &names, &names.request)
                .await
                .map_err(|error| {
                    AdminApiError::Configuration(format!(
                        "could not validate hosted Admin API database principal: {error}"
                    ))
                })?;
            if !principal.is_safe() {
                return Err(AdminApiError::Configuration(principal.describe()));
            }

            // Validate the complete prepared RLS/security posture independently
            // of the migration that was expected to create it. This is read-only
            // and catches drift such as a disabled policy or an unsafe owner.
            let catalog = assert_hosted_db_safe_in(db.pool(), &names).await.map_err(|error| {
                AdminApiError::Configuration(format!(
                    "could not validate hosted Admin API security catalog: {error}"
                ))
            })?;
            if !catalog.is_safe() {
                return Err(AdminApiError::Configuration(catalog.describe()));
            }

            match verify_org_context_signer(db.pool(), &signer).await {
                Ok(true) => {}
                Ok(false) => {
                    return Err(AdminApiError::Configuration(
                        "organization-context signer does not match the prepared database verifier"
                            .to_string(),
                    ));
                }
                Err(error) => {
                    return Err(AdminApiError::Configuration(format!(
                        "could not verify hosted Admin API organization-context signer: {error}"
                    )));
                }
            }

            hosted_database_identity(db.pool()).await
        }
        .await;

        let database_identity = match validation {
            Ok(identity) => identity,
            Err(error) => {
                db.pool().close().await;
                return Err(error);
            }
        };

        Ok(Self {
            db: db.with_tenant_transaction_context(Arc::new(PlatformTenantTransactionContext {
                signer,
            })),
            request_scoped: true,
            hosted_names: Some(names),
            hosted_database_identity: Some(database_identity),
            api_key_credential_resolver: None,
        })
    }

    /// Attach the only cross-org authority accepted by the tenant portal.
    ///
    /// The resolver is already catalog/principal validated by its constructor.
    /// This second boundary binds it to the exact same [`PgNames`] as the request
    /// state and proves the two URLs did not authenticate as the same login.
    /// The resolver is closed before any attachment error is returned.
    pub async fn with_api_key_credential_resolver(
        mut self,
        resolver: HostedApiKeyCredentialResolver,
        expected_names: &PgNames,
    ) -> Result<Self, AdminApiError> {
        let validation = async {
            let Some(bound_names) = self.hosted_names.as_ref() else {
                return Err(AdminApiError::Configuration(
                    "a hosted API-key credential resolver cannot be attached to SQLite local compatibility state"
                        .to_string(),
                ));
            };
            if bound_names != expected_names || resolver.names() != bound_names {
                return Err(AdminApiError::Configuration(
                    "API-key credential resolver catalog identity does not match the hosted request catalog"
                        .to_string(),
                ));
            }
            if self.hosted_database_identity.as_ref() != Some(resolver.database_identity()) {
                return Err(AdminApiError::Configuration(
                    "API-key credential resolver database identity does not match the hosted request database"
                        .to_string(),
                ));
            }

            let request = assert_connected_principal_safe_in(
                self.db.pool(),
                bound_names,
                &bound_names.request,
            )
            .await
            .map_err(|error| {
                AdminApiError::Configuration(format!(
                    "could not revalidate hosted Admin API request principal: {error}"
                ))
            })?;
            if !request.is_safe() {
                return Err(AdminApiError::Configuration(request.describe()));
            }
            if request.session_user == resolver.session_user() {
                return Err(AdminApiError::Configuration(format!(
                    "API-key credential resolver and request pools authenticate as the same login `{}`; AH_MAINTENANCE_DATABASE_URL must use a distinct dedicated login",
                    request.session_user
                )));
            }
            Ok(())
        }
        .await;

        if let Err(error) = validation {
            resolver.close().await;
            self.db.pool().close().await;
            return Err(error);
        }
        self.api_key_credential_resolver = Some(Arc::new(resolver));
        Ok(self)
    }

    pub(crate) fn api_key_credential_resolver(&self) -> Option<&HostedApiKeyCredentialResolver> {
        self.api_key_credential_resolver.as_deref()
    }

    /// Close both database authorities retained by production state.
    ///
    /// SQLx pool close is idempotent across clones. Closing the maintenance pool
    /// first removes cross-org read authority before the request pool is drained.
    pub async fn close(&self) {
        if let Some(resolver) = &self.api_key_credential_resolver {
            resolver.close().await;
        }
        self.db.pool().close().await;
    }

    pub(crate) async fn begin_tenant_operation(
        &self,
        org_id: &str,
    ) -> Result<sqlx::Transaction<'_, sqlx::Any>, AdminApiError> {
        if self.request_scoped {
            Ok(self.db.begin_tenant_tx(org_id).await?)
        } else {
            Ok(self.db.pool().begin().await?)
        }
    }

    /// Open an operation that is allowed to span organizations.
    ///
    /// The hosted binary deliberately carries only the request-role database.
    /// Cross-org reads require a separately provisioned, typed maintenance/JIT
    /// authority, and creating an organization requires a separately reviewed
    /// global write path. Until either is wired, hosted global operations fail
    /// closed instead of falling back to the request or migration identity.
    pub(crate) async fn begin_global_operation(
        &self,
        operation: &'static str,
    ) -> Result<sqlx::Transaction<'_, sqlx::Any>, AdminApiError> {
        if self.request_scoped {
            return Err(AdminApiError::Unavailable(format!(
                "hosted {operation} requires a separately authorized global admin path"
            )));
        }
        Ok(self.db.pool().begin().await?)
    }

    /// Whether this state is the explicit local/SQLite compatibility path.
    pub(crate) fn is_local_compatibility(&self) -> bool {
        !self.request_scoped
    }

    /// Adapt SQL on the same caller-owned tenant transaction that will execute
    /// it. This avoids an unsigned side-pool probe and keeps typed bind markers
    /// portable between local SQLite and hosted PostgreSQL.
    pub(crate) fn portable_sql_conn(&self, conn: &mut sqlx::AnyConnection, sql: &str) -> String {
        let sql = if sql.contains("@UUID@")
            || sql.contains("@JSON@")
            || sql.contains("@TIMESTAMP@")
            || sql.contains("@BIGINT@")
        {
            let postgres = conn_is_postgres(conn);
            sql.replace("@UUID@", if postgres { "?::uuid" } else { "?" })
                .replace("@JSON@", if postgres { "?::jsonb" } else { "?" })
                .replace("@TIMESTAMP@", if postgres { "?::timestamptz" } else { "?" })
                .replace("@BIGINT@", if postgres { "?::bigint" } else { "?" })
        } else {
            sql.to_string()
        };
        portable_conn(conn, &sql)
    }
}

/// Check one organization on the caller-owned organization transaction.
pub(crate) async fn org_exists_on(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
) -> Result<bool, AdminApiError> {
    let sql = state.portable_sql_conn(
        conn,
        "SELECT CAST(id AS TEXT) AS id FROM orgs WHERE CAST(id AS TEXT) = ?",
    );
    Ok(sqlx::query(&sql).bind(org_id).fetch_optional(conn).await?.is_some())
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
    let mut tx = state.begin_global_operation("tenant listing").await?;

    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "SELECT CAST(id AS TEXT) AS id, name, slug, status,
                    CAST(settings AS TEXT) AS settings,
                    CAST(created_at AS TEXT) AS created_at,
                    CAST(updated_at AS TEXT) AS updated_at
         FROM orgs
         WHERE status != 'deleted'
         ORDER BY created_at DESC
         LIMIT ? OFFSET ?",
    );
    let rows = sqlx::query(&sql)
        .bind(limit_with_extra)
        .bind(offset_val)
        .fetch_all(tx.as_mut())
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
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "SELECT COUNT(*) as count FROM orgs WHERE status != 'deleted'",
    );
    let total_row = sqlx::query(&sql).fetch_one(tx.as_mut()).await?;
    let total: i64 = total_row.get("count");

    let next_cursor = if has_more {
        Some((offset + pagination.limit).to_string())
    } else {
        None
    };

    let response = TenantListResponse {
        tenants,
        total: total as u64,
        next_cursor,
    };
    tx.commit().await?;
    Ok(Json(response))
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

    let mut tx = state.begin_tenant_operation(&id).await?;
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "SELECT CAST(id AS TEXT) AS id, name, slug, status,
                    CAST(settings AS TEXT) AS settings,
                    CAST(created_at AS TEXT) AS created_at,
                    CAST(updated_at AS TEXT) AS updated_at
         FROM orgs WHERE CAST(id AS TEXT) = ?",
    );
    let row = sqlx::query(&sql).bind(&id).fetch_optional(tx.as_mut()).await?;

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

    tx.commit().await?;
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

    let mut tx = state.begin_global_operation("tenant creation").await?;

    // Check if slug already exists
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "SELECT CAST(id AS TEXT) AS id FROM orgs WHERE slug = ?",
    );
    let existing = sqlx::query(&sql).bind(&request.slug).fetch_optional(tx.as_mut()).await?;

    if existing.is_some() {
        return Err(AdminApiError::Conflict(format!(
            "Tenant with slug '{}' already exists",
            request.slug
        )));
    }

    // Generate new UUID for tenant
    let org_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    let settings_json = request.settings.as_ref().map(serde_json::to_string).transpose()?;

    // Insert tenant
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "INSERT INTO orgs (id, name, slug, status, settings, created_at, updated_at)
         VALUES (@UUID@, ?, ?, 'active', @JSON@, @TIMESTAMP@, @TIMESTAMP@)",
    );
    sqlx::query(&sql)
        .bind(&org_id)
        .bind(&request.name)
        .bind(&request.slug)
        .bind(&settings_json)
        .bind(&now)
        .bind(&now)
        .execute(tx.as_mut())
        .await?;

    info!("Created tenant {} ({})", org_id, request.slug);

    record_admin_audit_event_on(
        &state,
        tx.as_mut(),
        &org_id,
        &actor,
        "create_tenant",
        format!("admin:tenant:{}", org_id),
        serde_json::json!({}),
    )
    .await?;
    tx.commit().await?;

    // Return created tenant
    let tenant = TenantResponse {
        id: org_id,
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

    let mut tx = state.begin_tenant_operation(&id).await?;

    // Check if tenant exists
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "SELECT CAST(id AS TEXT) AS id FROM orgs WHERE CAST(id AS TEXT) = ?",
    );
    let existing = sqlx::query(&sql).bind(&id).fetch_optional(tx.as_mut()).await?;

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
        updates.push("settings = @JSON@");
        query_params.push(serde_json::to_string(settings)?);
        audit_fields.push("settings");
    }

    if updates.is_empty() {
        return Err(AdminApiError::BadRequest("No fields to update".to_string()));
    }

    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    updates.push("updated_at = @TIMESTAMP@");
    query_params.push(now.clone());

    let update_query = format!(
        "UPDATE orgs SET {} WHERE CAST(id AS TEXT) = ?",
        updates.join(", ")
    );
    let update_query = state.portable_sql_conn(tx.as_mut(), &update_query);

    let mut query = sqlx::query(&update_query);
    for param in &query_params {
        query = query.bind(param);
    }
    query = query.bind(&id);

    query.execute(tx.as_mut()).await?;

    info!("Updated tenant {}", id);

    record_admin_audit_event_on(
        &state,
        tx.as_mut(),
        &id,
        &actor,
        "update_tenant",
        format!("admin:tenant:{}", id),
        serde_json::json!({ "updated_fields": audit_fields }),
    )
    .await?;

    // Fetch and return updated tenant
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "SELECT CAST(id AS TEXT) AS id, name, slug, status,
                    CAST(settings AS TEXT) AS settings,
                    CAST(created_at AS TEXT) AS created_at,
                    CAST(updated_at AS TEXT) AS updated_at
         FROM orgs WHERE CAST(id AS TEXT) = ?",
    );
    let row = sqlx::query(&sql).bind(&id).fetch_one(tx.as_mut()).await?;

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

    tx.commit().await?;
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

    let mut tx = state.begin_tenant_operation(&id).await?;

    // Check if tenant exists
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "SELECT CAST(id AS TEXT) AS id, status FROM orgs WHERE CAST(id AS TEXT) = ?",
    );
    let existing = sqlx::query(&sql).bind(&id).fetch_optional(tx.as_mut()).await?;

    let row = existing.ok_or(AdminApiError::NotFound(format!("Tenant {} not found", id)))?;

    let current_status: String = row.get("status");
    if current_status == "deleted" {
        return Err(AdminApiError::BadRequest(
            "Tenant is already deleted".to_string(),
        ));
    }

    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    // Soft delete by updating status
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "UPDATE orgs SET status = 'deleted', updated_at = @TIMESTAMP@ \
             WHERE CAST(id AS TEXT) = ?",
    );
    sqlx::query(&sql).bind(&now).bind(&id).execute(tx.as_mut()).await?;

    info!("Soft-deleted tenant {}", id);

    record_admin_audit_event_on(
        &state,
        tx.as_mut(),
        &id,
        &actor,
        "delete_tenant",
        format!("admin:tenant:{}", id),
        serde_json::json!({}),
    )
    .await?;
    tx.commit().await?;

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

    #[error("Service unavailable: {0}")]
    Unavailable(String),

    #[error("Configuration error: {0}")]
    Configuration(String),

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
            AdminApiError::Unavailable(msg) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "operation_unavailable",
                msg,
            ),
            AdminApiError::Configuration(msg) => {
                error!("Admin API configuration error: {}", msg);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "configuration_error",
                    "Internal server error".to_string(),
                )
            }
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
