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
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::str::FromStr;
    use std::time::Duration;

    /// The parent tables `create_tenant_partition` provisions, in its order.
    const PARENTS: [&str; 5] = [
        "tasks",
        "sessions",
        "events",
        "fs_snapshots",
        "audit_events",
    ];

    /// A database created for one test and dropped when the test ends, so
    /// tests that create parent tables in `public` cannot see each other.
    struct ScratchDb {
        admin: PgPool,
        pool: PgPool,
        name: String,
    }

    impl ScratchDb {
        /// Create a fresh database on the `TEST_DATABASE_URL` server, or
        /// `None` when no PostgreSQL test server is configured.
        async fn create() -> Option<Self> {
            let admin = get_test_pool().await?;
            let name = format!("ah_partitions_{}", uuid::Uuid::new_v4().simple());
            // `name` is a fixed prefix plus 32 hex digits: a safe identifier.
            sqlx::query(&format!("CREATE DATABASE {name}"))
                .execute(&admin)
                .await
                .expect("CREATE DATABASE for the partition test");
            let url = std::env::var("TEST_DATABASE_URL").ok()?;
            let options = PgConnectOptions::from_str(&url)
                .expect("TEST_DATABASE_URL parses")
                .database(&name);
            let pool = PgPoolOptions::new()
                .max_connections(2)
                .connect_with(options)
                .await
                .expect("connect to the scratch database");
            Some(Self { admin, pool, name })
        }

        /// Create every parent table, partitioned by `LIST (tenant_id)`
        /// unless it is named in `unpartitioned`.
        async fn create_parents(&self, unpartitioned: &[&str]) {
            self.create_parents_keyed(|table| {
                (!unpartitioned.contains(&table)).then_some("tenant_id")
            })
            .await;
        }

        /// Create every parent table, partitioned by `LIST` on the column
        /// `key_for` names for it, or not partitioned when it names none.
        async fn create_parents_keyed(&self, key_for: impl Fn(&str) -> Option<&'static str>) {
            for table in PARENTS {
                let clause = key_for(table)
                    .map(|key| format!(" PARTITION BY LIST ({key})"))
                    .unwrap_or_default();
                sqlx::query(&format!(
                    "CREATE TABLE {table} (id bigint, tenant_id text, org_id text, kind text){clause}"
                ))
                .execute(&self.pool)
                .await
                .expect("create parent table");
            }
        }

        /// The partition bound of `child` if it is a partition of `parent`
        /// (both in `public`), read from `pg_inherits`.
        async fn partition_bound(&self, parent: &str, child: &str) -> Option<String> {
            sqlx::query_scalar::<_, String>(
                "SELECT pg_get_expr(c.relpartbound, c.oid)
                   FROM pg_inherits i
                   JOIN pg_class c ON c.oid = i.inhrelid
                   JOIN pg_namespace n ON n.oid = c.relnamespace
                  WHERE i.inhparent = format('public.%I', $1::text)::regclass
                    AND n.nspname = 'public' AND c.relname = $2",
            )
            .bind(parent)
            .bind(child)
            .fetch_optional(&self.pool)
            .await
            .expect("read pg_inherits")
        }

        async fn drop(self) {
            self.pool.close().await;
            sqlx::query(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.name
            ))
            .execute(&self.admin)
            .await
            .expect("drop the scratch database");
        }
    }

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
    ///
    /// `None` only when no PostgreSQL test server is configured. A server
    /// that is configured but unreachable fails the test: skipping then
    /// would report the database tests as passed without running them.
    async fn get_test_pool() -> Option<PgPool> {
        if !is_postgres_test_env() {
            return None;
        }

        let url = std::env::var("TEST_DATABASE_URL").ok()?;
        Some(
            PgPool::connect(&url)
                .await
                .expect("TEST_DATABASE_URL is set but PostgreSQL is unreachable"),
        )
    }

    /// Regression: the tenant id used to be bound as `$1` of a `DO` block,
    /// which takes no parameters, so the first partitioned parent failed
    /// with "there is no parameter $1". Every child must now exist in
    /// `pg_inherits` with the tenant UUID as its literal bound.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_create_tenant_partition_on_partitioned_parents() {
        let Some(db) = ScratchDb::create().await else {
            eprintln!(
                "Skipping PostgreSQL partition test: TEST_DATABASE_URL not set or not PostgreSQL"
            );
            return;
        };
        db.create_parents(&[]).await;

        let uuid = uuid::Uuid::new_v4().hyphenated().to_string();
        let org_id = TenantId::new(uuid.clone()).unwrap();

        let result = create_tenant_partition(&db.pool, &org_id).await;
        assert!(
            result.is_ok(),
            "create_tenant_partition failed: {:?}",
            result
        );

        let expected_bound = format!("FOR VALUES IN ('{uuid}')");
        for table in PARENTS {
            let child = partition_name_for_tenant(&org_id, table);
            let bound = db.partition_bound(table, &child).await;
            assert_eq!(
                bound.as_deref(),
                Some(expected_bound.as_str()),
                "{child} must be a partition of {table} for the tenant"
            );
        }

        // A row of the tenant is routed to its partition.
        sqlx::query("INSERT INTO tasks (id, tenant_id) VALUES (1, $1)")
            .bind(&uuid)
            .execute(&db.pool)
            .await
            .expect("insert a row for the provisioned tenant");

        // Provisioning is idempotent.
        let result = create_tenant_partition(&db.pool, &org_id).await;
        assert!(
            result.is_ok(),
            "second create_tenant_partition failed: {:?}",
            result
        );

        let result = drop_tenant_partition(&db.pool, &org_id).await;
        assert!(result.is_ok(), "drop_tenant_partition failed: {:?}", result);
        for table in PARENTS {
            let child = partition_name_for_tenant(&org_id, table);
            assert_eq!(
                db.partition_bound(table, &child).await,
                None,
                "{child} dropped"
            );
        }

        db.drop().await;
    }

    /// A tenant id that is not a UUID (reachable through `Deserialize`,
    /// which does not validate) is refused before any SQL runs. The pool
    /// points at a port nothing listens on and is lazy: any attempt to run
    /// SQL would surface as a connection error, not as the validation error.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_create_tenant_partition_refuses_non_uuid_before_sql() {
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(2))
            .connect_lazy("postgres://nobody@127.0.0.1:1/none")
            .expect("lazy pool");

        for bad in ["x') ; DROP TABLE tasks; --", "not-a-uuid", ""] {
            let org_id: TenantId =
                serde_json::from_value(serde_json::Value::String(bad.to_string()))
                    .expect("TenantId deserializes without validation");
            let err = create_tenant_partition(&pool, &org_id)
                .await
                .expect_err("a non-UUID tenant id must be refused");
            let message = err.to_string();
            assert!(
                message.contains("not a UUID"),
                "expected a validation error for {bad:?}, got: {message}"
            );
        }
        assert_eq!(pool.size(), 0, "no connection may be opened");
    }

    /// A parent that is missing or not partitioned fails the call, names the
    /// parent, and leaves no partition of any other parent behind.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_create_tenant_partition_missing_or_unpartitioned_parent() {
        let Some(db) = ScratchDb::create().await else {
            eprintln!(
                "Skipping PostgreSQL partition test: TEST_DATABASE_URL not set or not PostgreSQL"
            );
            return;
        };
        let org_id = TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap();

        // No parent exists: the first one is named.
        let err = create_tenant_partition(&db.pool, &org_id)
            .await
            .expect_err("a missing parent must fail the call");
        assert!(err.to_string().contains("public.tasks"), "got: {err}");

        // `sessions` exists but is not partitioned.
        db.create_parents(&["sessions"]).await;
        let err = create_tenant_partition(&db.pool, &org_id)
            .await
            .expect_err("an unpartitioned parent must fail the call");
        assert!(err.to_string().contains("public.sessions"), "got: {err}");

        // The `tasks` partition created before the failure was rolled back.
        let child = partition_name_for_tenant(&org_id, "tasks");
        assert_eq!(db.partition_bound("tasks", &child).await, None);

        db.drop().await;
    }

    /// Only a `LIST` key on `tenant_id` or `org_id` isolates tenants: a
    /// parent partitioned on another column fails the call and is named,
    /// and leaves no partition behind; a parent keyed on `org_id` is served.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_create_tenant_partition_partition_key_column() {
        let Some(db) = ScratchDb::create().await else {
            eprintln!(
                "Skipping PostgreSQL partition test: TEST_DATABASE_URL not set or not PostgreSQL"
            );
            return;
        };
        let org_id = TenantId::new("eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee").unwrap();

        db.create_parents_keyed(|table| {
            Some(if table == "events" {
                "kind"
            } else {
                "tenant_id"
            })
        })
        .await;
        let err = create_tenant_partition(&db.pool, &org_id)
            .await
            .expect_err("a parent keyed on a non-tenant column must fail the call");
        assert!(err.to_string().contains("public.events"), "got: {err}");
        for table in PARENTS {
            let child = partition_name_for_tenant(&org_id, table);
            assert_eq!(
                db.partition_bound(table, &child).await,
                None,
                "{child} rolled back"
            );
        }
        db.drop().await;

        let Some(db) = ScratchDb::create().await else {
            return;
        };
        db.create_parents_keyed(|_| Some("org_id")).await;
        let result = create_tenant_partition(&db.pool, &org_id).await;
        assert!(
            result.is_ok(),
            "org_id-keyed parents must be served: {result:?}"
        );
        let expected_bound = format!("FOR VALUES IN ('{}')", org_id.as_str());
        for table in PARENTS {
            let child = partition_name_for_tenant(&org_id, table);
            assert_eq!(
                db.partition_bound(table, &child).await.as_deref(),
                Some(expected_bound.as_str()),
                "{child} must be a partition of {table} for the tenant"
            );
        }
        db.drop().await;
    }

    /// An ordinary table that already has a partition's name is not taken
    /// for the partition: the call fails and names it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_create_tenant_partition_same_named_ordinary_table() {
        let Some(db) = ScratchDb::create().await else {
            eprintln!(
                "Skipping PostgreSQL partition test: TEST_DATABASE_URL not set or not PostgreSQL"
            );
            return;
        };
        db.create_parents(&[]).await;
        let org_id = TenantId::new("dddddddd-dddd-dddd-dddd-dddddddddddd").unwrap();
        let child = partition_name_for_tenant(&org_id, "events");
        sqlx::query(&format!("CREATE TABLE {child} (id bigint, tenant_id text)"))
            .execute(&db.pool)
            .await
            .expect("create the impostor table");

        let err = create_tenant_partition(&db.pool, &org_id)
            .await
            .expect_err("an ordinary table must not be taken for the partition");
        assert!(err.to_string().contains(&child), "got: {err}");

        db.drop().await;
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
        let Some(db) = ScratchDb::create().await else {
            eprintln!(
                "Skipping PostgreSQL partition test: TEST_DATABASE_URL not set or not PostgreSQL"
            );
            return;
        };
        db.create_parents(&[]).await;

        let org_id = TenantId::new("cccccccc-cccc-cccc-cccc-cccccccccccc").unwrap();

        // Create partitions
        let result = create_tenant_partition(&db.pool, &org_id).await;
        assert!(result.is_ok(), "Failed to create partitions: {:?}", result);

        // Drop partitions
        let result = drop_tenant_partition(&db.pool, &org_id).await;
        assert!(result.is_ok(), "Failed to drop partitions: {:?}", result);

        db.drop().await;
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
