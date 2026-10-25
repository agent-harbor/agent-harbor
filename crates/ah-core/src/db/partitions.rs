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
//! - Tenant IDs are validated and sanitized before use in SQL
//! - Partition creation uses parameterized queries where possible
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

/// Sanitize a tenant ID for use in SQL partition names.
///
/// This function removes hyphens from the UUID format to create a valid
/// PostgreSQL identifier. The tenant ID is already validated by the TenantId
/// type, so we only need to remove hyphens.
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
    // TenantId is already validated as a UUID, so we just need to remove hyphens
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
/// Note: In the current implementation, tables are not yet partitioned by default.
/// This function prepares the infrastructure for future partitioning by ensuring
/// partition-ready naming and structure.
///
/// # Errors
///
/// Returns an error if:
/// - The database connection fails
/// - SQL execution fails
/// - The tenant ID is invalid
///
/// # Security
///
/// - The tenant ID is sanitized before use in SQL
/// - Partition creation is idempotent (IF NOT EXISTS)
/// - Partitions are automatically scoped to the tenant via PostgreSQL constraints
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
    let tenant_id_str = org_id.as_str();

    // List of tables that support tenant partitioning
    // Note: Currently, tables are not partitioned by default. This is prepared
    // for future use when we enable native PostgreSQL partitioning.
    let tables = vec![
        "tasks",
        "sessions",
        "events",
        "fs_snapshots",
        "audit_events",
    ];

    for table in tables {
        let partition_name = partition_name_for_tenant(org_id, table);

        // Create partition using PostgreSQL's native partitioning
        // We use EXECUTE format() to safely construct the partition DDL
        // The org_id is bound as a parameter to prevent SQL injection
        let sql = format!(
            r#"
            DO $$
            DECLARE
                table_exists boolean;
                is_partitioned boolean;
            BEGIN
                -- Check if the base table exists
                SELECT EXISTS (
                    SELECT 1 FROM information_schema.tables
                    WHERE table_schema = 'public' AND table_name = '{table}'
                ) INTO table_exists;

                -- Check if the base table is partitioned
                IF table_exists THEN
                    SELECT EXISTS (
                        SELECT 1 FROM pg_partitioned_table pt
                        JOIN pg_class c ON pt.partrelid = c.oid
                        WHERE c.relname = '{table}'
                    ) INTO is_partitioned;

                    -- Only create partition if the base table is partitioned
                    IF is_partitioned THEN
                        -- Check if partition already exists
                        IF NOT EXISTS (
                            SELECT 1 FROM pg_class
                            WHERE relname = '{partition_name}'
                        ) THEN
                            -- Create partition for this tenant
                            EXECUTE format(
                                'CREATE TABLE IF NOT EXISTS %I PARTITION OF {table} FOR VALUES IN ($1)',
                                '{partition_name}'
                            ) USING $1;
                        END IF;
                    END IF;
                END IF;
            END $$;
            "#,
            table = table,
            partition_name = partition_name
        );

        sqlx::query(&sql).bind(tenant_id_str).execute(pool).await.map_err(|e| {
            crate::Error::generic(format!("Failed to create partition for {}: {}", table, e))
        })?;
    }

    Ok(())
}

/// Drop partitions for a tenant.
///
/// This function drops all partitions associated with a tenant. This is typically
/// used when a tenant is being deleted and all their data should be removed.
///
/// # Warning
///
/// This operation is destructive and cannot be undone. All data in the tenant's
/// partitions will be permanently deleted.
///
/// # Errors
///
/// Returns an error if:
/// - The database connection fails
/// - SQL execution fails
/// - The tenant ID is invalid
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
    let tables = vec![
        "tasks",
        "sessions",
        "events",
        "fs_snapshots",
        "audit_events",
    ];

    for table in tables {
        let partition_name = partition_name_for_tenant(org_id, table);

        // Drop partition if it exists
        // PostgreSQL will handle CASCADE automatically for dependent objects
        let sql = format!("DROP TABLE IF EXISTS {} CASCADE", partition_name);

        sqlx::query(&sql).execute(pool).await.map_err(|e| {
            crate::Error::generic(format!(
                "Failed to drop partition {}: {}",
                partition_name, e
            ))
        })?;
    }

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
