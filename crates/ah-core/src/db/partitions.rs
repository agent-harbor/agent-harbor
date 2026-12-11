// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PostgreSQL partition management for tenant isolation.
//!
//! This module provides functions for creating and managing PostgreSQL table
//! partitions for tenant data isolation. Each tenant's data is stored in a
//! separate partition to improve query performance and enable efficient
//! tenant-specific operations like data export, backup, or deletion.
//!
//! # Partition Naming Convention
//!
//! Partitions follow the naming pattern: `{table}_tenant_{sanitized_tenant_id}`
//!
//! For example:
//! - Tenant ID: `123e4567-e89b-12d3-a456-426614174000`
//! - Sanitized: `123e4567e89b12d3a456426614174000` (hyphens removed)
//! - Partition name: `tasks_tenant_123e4567e89b12d3a456426614174000`
//!
//! # Security
//!
//! - [`create_tenant_partition`] and [`drop_tenant_partition`] validate the
//!   tenant ID as a UUID, and canonicalise it, before any SQL runs:
//!   [`TenantId`]'s `Deserialize` does not validate, so a value read from
//!   outside cannot be trusted to be one. [`sanitize_tenant_id`] and
//!   [`partition_name_for_tenant`] do not validate; their output is a safe
//!   identifier only for a UUID.
//! - The partition DDL of both is built by PostgreSQL's `format()`:
//!   identifiers with `%I` under a fixed `public.` schema, the partition
//!   bound with `%L` of the UUID. The value never reaches the DDL as a bind
//!   parameter, which neither a `DO` block nor a partition bound accepts
//!   (`specs/Durable-Execution-State-and-HA.md`, production database
//!   requirements).
//! - Both run in one transaction and act only on a relation that
//!   `pg_inherits` shows to be the tenant's partition of the expected parent.
//! - Cross-partition access is prevented at the database level
//!
//! # Usage
//!
//! ```rust,no_run
//! use ah_core::db::partitions::{create_tenant_partition, partition_name_for_tenant};
//! use ah_local_db::TenantId;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000")?;
//! let pool = sqlx::PgPool::connect("postgres://localhost/agent_harbor").await?;
//!
//! // Get partition name for a tenant
//! let partition_name = partition_name_for_tenant(&org_id, "tasks");
//! println!("Partition name: {}", partition_name);
//!
//! // Create partitions for a new tenant
//! create_tenant_partition(&pool, &org_id).await?;
//! # Ok(())
//! # }
//! ```
//!
//! # PostgreSQL Partitioning
//!
//! This implementation uses PostgreSQL's native partitioning feature with the
//! LIST partitioning strategy. Each tenant gets its own partition based on the
//! org_id column.
//!
//! References:
//! - https://www.postgresql.org/docs/current/ddl-partitioning.html
//! - https://www.postgresql.org/docs/current/sql-createtable.html

use ah_local_db::TenantId;
use sqlx::PgPool;

/// The parent tables a tenant gets a partition of, in provisioning order.
const PARTITIONED_TABLES: [&str; 5] = [
    "tasks",
    "sessions",
    "events",
    "fs_snapshots",
    "audit_events",
];

/// Validate `org_id` as a UUID and return it in canonical form (lowercase,
/// hyphenated), so the partition names and bounds derived from it are the
/// same whichever form of the UUID the caller holds.
fn canonical_tenant_id(org_id: &TenantId) -> crate::Result<TenantId> {
    let uuid = uuid::Uuid::parse_str(org_id.as_str())
        .map_err(|e| crate::Error::generic(format!("tenant id is not a UUID: {e}")))?;
    TenantId::new(uuid.hyphenated().to_string())
        .map_err(|e| crate::Error::generic(format!("tenant id is not a UUID: {e}")))
}

/// Sanitize a tenant ID for use in SQL partition names.
///
/// This function removes hyphens from the UUID format to create a valid
/// PostgreSQL identifier. It does not validate: a [`TenantId`] built through
/// `Deserialize` can hold any string, and this function returns it with only
/// the hyphens removed. Code that puts the result into SQL must validate the
/// tenant ID as a UUID first, as [`create_tenant_partition`] and
/// [`drop_tenant_partition`] do.
///
/// # Examples
///
/// ```
/// # use ah_core::db::partitions::sanitize_tenant_id;
/// # use ah_local_db::TenantId;
/// let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();
/// let sanitized = sanitize_tenant_id(&org_id);
/// assert_eq!(sanitized, "123e4567e89b12d3a456426614174000");
/// ```
pub fn sanitize_tenant_id(org_id: &TenantId) -> String {
    // No validation here (see above): the caller owns that.
    org_id.as_str().replace('-', "")
}

/// Generate a partition name for a tenant and table.
///
/// The partition name follows the pattern: `{table}_tenant_{sanitized_tenant_id}`
///
/// # Examples
///
/// ```
/// # use ah_core::db::partitions::partition_name_for_tenant;
/// # use ah_local_db::TenantId;
/// let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();
/// let name = partition_name_for_tenant(&org_id, "tasks");
/// assert_eq!(name, "tasks_tenant_123e4567e89b12d3a456426614174000");
/// ```
pub fn partition_name_for_tenant(org_id: &TenantId, table_name: &str) -> String {
    format!("{}_tenant_{}", table_name, sanitize_tenant_id(org_id))
}

/// Create partitions for a new tenant.
///
/// This function creates partitions for all partitioned tables in the Agent Harbor
/// database. Currently, the following tables support partitioning:
///
/// - `tasks`
/// - `sessions`
/// - `events`
/// - `fs_snapshots`
/// - `audit_events`
///
/// No migration partitions these tables today; the call is for a deployment
/// that has made them `PARTITION BY LIST` on the tenant column. All five
/// partitions are created in one transaction: the call either provisions
/// every one of them or none.
///
/// # Errors
///
/// Returns an error, and creates nothing, if:
/// - The tenant ID is not a UUID (checked before any SQL runs)
/// - A parent table is missing from `public`, or is not partitioned by
///   `LIST` on one column (the error names the parent)
/// - A relation with a partition's name exists that is not that tenant's
///   partition of the parent (the error names it)
/// - The database connection fails or SQL execution fails
///
/// # Security
///
/// - The tenant ID is validated as a UUID and canonicalised before use
/// - The DDL is built by PostgreSQL's `format()`: `%I` for the table names,
///   `%L` for the UUID bound; no value is bound into the DDL
/// - Partition creation is idempotent (IF NOT EXISTS), and each partition is
///   checked in `pg_inherits` afterwards
///
/// # Example
///
/// ```rust,no_run
/// # use ah_core::db::partitions::create_tenant_partition;
/// # use ah_local_db::TenantId;
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000")?;
/// let pool = sqlx::PgPool::connect("postgres://localhost/agent_harbor").await?;
///
/// create_tenant_partition(&pool, &org_id).await?;
/// # Ok(())
/// # }
/// ```
pub async fn create_tenant_partition(pool: &PgPool, org_id: &TenantId) -> crate::Result<()> {
    // Refuse a non-UUID before touching the database.
    let tenant = canonical_tenant_id(org_id)?;
    // `tenant` is 32 hex digits and 4 hyphens, so this is the exact text
    // `pg_get_expr` gives for the bound `format('%L', …)` produces.
    let expected_bound = format!("FOR VALUES IN ('{}')", tenant.as_str());

    let mut tx = pool.begin().await.map_err(|e| {
        crate::Error::generic(format!("Failed to begin the partition transaction: {e}"))
    })?;

    for table in PARTITIONED_TABLES {
        let partition_name = partition_name_for_tenant(&tenant, table);
        let failed = |e: sqlx::Error| {
            crate::Error::generic(format!(
                "Failed to create partition public.{partition_name} of public.{table}: {e}"
            ))
        };

        // The parent must exist in `public` and be list-partitioned on one
        // column; anything else is a deployment the call cannot serve.
        let partitioned: Option<bool> = sqlx::query_scalar(
            "SELECT COALESCE(p.partstrat = 'l' AND p.partnatts = 1, false)
               FROM pg_class c
               JOIN pg_namespace n ON n.oid = c.relnamespace
               LEFT JOIN pg_partitioned_table p ON p.partrelid = c.oid
              WHERE n.nspname = 'public' AND c.relname = $1",
        )
        .bind(table)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        match partitioned {
            None => {
                return Err(crate::Error::generic(format!(
                    "Cannot create tenant partitions: parent table public.{table} does not exist"
                )));
            }
            Some(false) => {
                return Err(crate::Error::generic(format!(
                    "Cannot create tenant partitions: parent table public.{table} \
                     is not partitioned by LIST on one column"
                )));
            }
            Some(true) => {}
        }

        // PostgreSQL builds the DDL: `%I` quotes the identifiers and `%L`
        // the tenant UUID, which arrives as a typed `uuid` value. A `DO`
        // block takes no parameters and a partition bound cannot be one,
        // so the value must be a literal in the statement text.
        let ddl: String = sqlx::query_scalar(
            "SELECT format(
                 'CREATE TABLE IF NOT EXISTS public.%I PARTITION OF public.%I FOR VALUES IN (%L)',
                 $1::text, $2::text, $3::uuid)",
        )
        .bind(&partition_name)
        .bind(table)
        .bind(tenant.as_str())
        .fetch_one(&mut *tx)
        .await
        .map_err(failed)?;
        sqlx::query(&ddl).execute(&mut *tx).await.map_err(failed)?;

        // `IF NOT EXISTS` skips any relation of that name, so confirm it is
        // this tenant's partition of this parent.
        let bound: Option<String> = sqlx::query_scalar(
            "SELECT pg_get_expr(c.relpartbound, c.oid)
               FROM pg_inherits i
               JOIN pg_class c ON c.oid = i.inhrelid
               JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE i.inhparent = format('public.%I', $1::text)::regclass
                AND n.nspname = 'public' AND c.relname = $2",
        )
        .bind(table)
        .bind(&partition_name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        if bound.as_deref() != Some(expected_bound.as_str()) {
            return Err(crate::Error::generic(format!(
                "Cannot create tenant partitions: public.{partition_name} exists \
                 but is not the tenant's partition of public.{table}"
            )));
        }
    }

    tx.commit().await.map_err(|e| {
        crate::Error::generic(format!("Failed to commit the partition transaction: {e}"))
    })?;
    Ok(())
}

/// Drop partitions for a tenant.
///
/// This function drops the tenant's partition of each parent table the
/// tenant can have one of (the same five as [`create_tenant_partition`]).
/// This is typically used when a tenant is being deleted and all their data
/// should be removed. All five are dropped in one transaction: the call
/// either drops every one that exists or none.
///
/// # Warning
///
/// This operation is destructive and cannot be undone. All data in the tenant's
/// partitions will be permanently deleted.
///
/// # Errors
///
/// Returns an error, and drops nothing, if:
/// - The tenant ID is not a UUID (checked before any SQL runs)
/// - A relation with a partition's name exists in `public` that is not that
///   tenant's partition of the parent (the error names it)
/// - The database connection fails or SQL execution fails
///
/// A partition that does not exist is skipped, so the call is idempotent.
///
/// # Security
///
/// - The tenant ID is validated as a UUID and canonicalised before use
/// - Only a relation that `pg_inherits` shows to be the tenant's partition of
///   `public.{parent}` (bound `FOR VALUES IN ('<uuid>')`) is dropped
/// - The DDL is built by PostgreSQL's `format()`: `public.%I` for the
///   partition name; no value is spliced into the statement text by Rust
///
/// # Example
///
/// ```rust,no_run
/// # use ah_core::db::partitions::drop_tenant_partition;
/// # use ah_local_db::TenantId;
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000")?;
/// let pool = sqlx::PgPool::connect("postgres://localhost/agent_harbor").await?;
///
/// drop_tenant_partition(&pool, &org_id).await?;
/// # Ok(())
/// # }
/// ```
pub async fn drop_tenant_partition(pool: &PgPool, org_id: &TenantId) -> crate::Result<()> {
    // Refuse a non-UUID before touching the database: `TenantId`'s
    // `Deserialize` does not validate, and an unchecked `x, tasks` would
    // name a parent table among the relations to drop.
    let tenant = canonical_tenant_id(org_id)?;
    // The exact text `pg_get_expr` gives for the bound `create_tenant_partition`
    // writes (see there).
    let expected_bound = format!("FOR VALUES IN ('{}')", tenant.as_str());

    let mut tx = pool.begin().await.map_err(|e| {
        crate::Error::generic(format!("Failed to begin the partition transaction: {e}"))
    })?;

    for table in PARTITIONED_TABLES {
        let partition_name = partition_name_for_tenant(&tenant, table);
        let failed = |e: sqlx::Error| {
            crate::Error::generic(format!(
                "Failed to drop partition public.{partition_name} of public.{table}: {e}"
            ))
        };

        // A row: a relation of the partition's name exists in `public`. Its
        // value: that relation's partition bound if it is a partition of
        // `public.{table}`, NULL if it is anything else.
        let found: Option<Option<String>> = sqlx::query_scalar(
            "SELECT (SELECT pg_get_expr(c.relpartbound, c.oid)
                       FROM pg_inherits i
                       JOIN pg_class p ON p.oid = i.inhparent
                       JOIN pg_namespace pn ON pn.oid = p.relnamespace
                      WHERE i.inhrelid = c.oid
                        AND pn.nspname = 'public' AND p.relname = $2)
               FROM pg_class c
               JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = 'public' AND c.relname = $1",
        )
        .bind(&partition_name)
        .bind(table)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        match found {
            // Nothing of that name: already dropped, or never created.
            None => continue,
            Some(bound) if bound.as_deref() == Some(expected_bound.as_str()) => {}
            Some(_) => {
                return Err(crate::Error::generic(format!(
                    "Cannot drop tenant partitions: public.{partition_name} exists \
                     but is not the tenant's partition of public.{table}"
                )));
            }
        }

        // PostgreSQL builds the DDL: `%I` quotes the partition name, and the
        // schema is fixed, so `search_path` cannot redirect it.
        let ddl: String =
            sqlx::query_scalar("SELECT format('DROP TABLE public.%I CASCADE', $1::text)")
                .bind(&partition_name)
                .fetch_one(&mut *tx)
                .await
                .map_err(failed)?;
        sqlx::query(&ddl).execute(&mut *tx).await.map_err(failed)?;
    }

    tx.commit().await.map_err(|e| {
        crate::Error::generic(format!("Failed to commit the partition transaction: {e}"))
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn test_sanitize_tenant_id() {
        let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();
        let sanitized = sanitize_tenant_id(&org_id);
        assert_eq!(sanitized, "123e4567e89b12d3a456426614174000");
        assert!(!sanitized.contains('-'));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_sanitize_default_tenant() {
        let org_id = TenantId::default();
        let sanitized = sanitize_tenant_id(&org_id);
        assert_eq!(sanitized, "00000000000000000000000000000000");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_partition_name_for_tenant() {
        let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();

        assert_eq!(
            partition_name_for_tenant(&org_id, "tasks"),
            "tasks_tenant_123e4567e89b12d3a456426614174000"
        );

        assert_eq!(
            partition_name_for_tenant(&org_id, "sessions"),
            "sessions_tenant_123e4567e89b12d3a456426614174000"
        );

        assert_eq!(
            partition_name_for_tenant(&org_id, "audit_events"),
            "audit_events_tenant_123e4567e89b12d3a456426614174000"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_partition_name_for_default_tenant() {
        let org_id = TenantId::default();
        let name = partition_name_for_tenant(&org_id, "tasks");
        assert_eq!(name, "tasks_tenant_00000000000000000000000000000000");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_partition_name_is_valid_postgres_identifier() {
        let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();
        let name = partition_name_for_tenant(&org_id, "tasks");

        // PostgreSQL identifiers must:
        // - Start with a letter or underscore
        // - Contain only alphanumeric and underscore
        // - Be <= 63 characters (we're well under this)

        assert!(name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_'));
        assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        assert!(name.len() <= 63);
    }
}

// Integration tests are in a separate file due to PostgreSQL dependency
#[cfg(test)]
#[path = "partitions_test.rs"]
mod integration_tests;
