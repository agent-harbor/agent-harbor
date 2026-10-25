// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for PostgreSQL partition management.
//!
//! These tests require a running PostgreSQL instance and are only executed
//! when the test suite is run with the proper database configuration.

// Test code is allowed to use println!/eprintln! per Logging Guidelines
#![allow(clippy::disallowed_methods)]

#[cfg(test)]
mod tests {
    use crate::db::partitions::{
        create_tenant_partition, drop_tenant_partition, partition_name_for_tenant,
    };
    use ah_local_db::TenantId;
    use sqlx::PgPool;

    /// Helper to check if we're running in a PostgreSQL test environment.
    fn is_postgres_test_env() -> bool {
        std::env::var("TEST_DATABASE_URL")
            .ok()
            .and_then(|url| {
                if url.starts_with("postgres://") || url.starts_with("postgresql://") {
                    Some(true)
                } else {
                    None
                }
            })
            .unwrap_or(false)
    }

    /// Get PostgreSQL connection pool for testing.
    async fn get_test_pool() -> Option<PgPool> {
        if !is_postgres_test_env() {
            return None;
        }

        let url = std::env::var("TEST_DATABASE_URL").ok()?;
        PgPool::connect(&url).await.ok()
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_create_tenant_partition_no_partitioned_tables() {
        // Skip if not in PostgreSQL test environment
        let Some(pool) = get_test_pool().await else {
            eprintln!(
                "Skipping PostgreSQL partition test: TEST_DATABASE_URL not set or not PostgreSQL"
            );
            return;
        };

        let org_id = TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap();

        // This should succeed even if tables aren't partitioned yet
        // (the function checks if tables are partitioned before creating partitions)
        let result = create_tenant_partition(&pool, &org_id).await;
        assert!(
            result.is_ok(),
            "create_tenant_partition should succeed: {:?}",
            result
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_partition_name_generation() {
        let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();

        let tasks_partition = partition_name_for_tenant(&org_id, "tasks");
        assert_eq!(
            tasks_partition,
            "tasks_tenant_123e4567e89b12d3a456426614174000"
        );

        let sessions_partition = partition_name_for_tenant(&org_id, "sessions");
        assert_eq!(
            sessions_partition,
            "sessions_tenant_123e4567e89b12d3a456426614174000"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_drop_tenant_partition_idempotent() {
        // Skip if not in PostgreSQL test environment
        let Some(pool) = get_test_pool().await else {
            eprintln!(
                "Skipping PostgreSQL partition test: TEST_DATABASE_URL not set or not PostgreSQL"
            );
            return;
        };

        let org_id = TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap();

        // Dropping non-existent partitions should be idempotent (no error)
        let result = drop_tenant_partition(&pool, &org_id).await;
        assert!(
            result.is_ok(),
            "drop_tenant_partition should be idempotent: {:?}",
            result
        );

        // Dropping again should also succeed
        let result = drop_tenant_partition(&pool, &org_id).await;
        assert!(
            result.is_ok(),
            "drop_tenant_partition should be idempotent on second call: {:?}",
            result
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_create_and_drop_partition_lifecycle() {
        // Skip if not in PostgreSQL test environment
        let Some(pool) = get_test_pool().await else {
            eprintln!(
                "Skipping PostgreSQL partition test: TEST_DATABASE_URL not set or not PostgreSQL"
            );
            return;
        };

        let org_id = TenantId::new("cccccccc-cccc-cccc-cccc-cccccccccccc").unwrap();

        // Create partitions
        let result = create_tenant_partition(&pool, &org_id).await;
        assert!(result.is_ok(), "Failed to create partitions: {:?}", result);

        // Drop partitions
        let result = drop_tenant_partition(&pool, &org_id).await;
        assert!(result.is_ok(), "Failed to drop partitions: {:?}", result);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_partition_name_valid_postgres_identifier() {
        let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();
        let tables = vec![
            "tasks",
            "sessions",
            "events",
            "fs_snapshots",
            "audit_events",
        ];

        for table in tables {
            let partition_name = partition_name_for_tenant(&org_id, table);

            // Verify it's a valid PostgreSQL identifier:
            // - Starts with letter or underscore
            // - Contains only alphanumeric and underscore
            // - Length <= 63 characters
            assert!(
                partition_name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_'),
                "Partition name must start with letter or underscore: {}",
                partition_name
            );

            assert!(
                partition_name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "Partition name must contain only alphanumeric and underscore: {}",
                partition_name
            );

            assert!(
                partition_name.len() <= 63,
                "Partition name must be <= 63 characters: {} (length: {})",
                partition_name,
                partition_name.len()
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_default_tenant_partition() {
        let org_id = TenantId::default(); // 00000000-0000-0000-0000-000000000000
        let partition_name = partition_name_for_tenant(&org_id, "tasks");

        assert_eq!(
            partition_name,
            "tasks_tenant_00000000000000000000000000000000"
        );
    }
}
