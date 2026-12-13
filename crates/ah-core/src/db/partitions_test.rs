// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for PostgreSQL partition management.
//!
//! The PostgreSQL tests need the server the canonical `just test-*` targets
//! provide (`scripts/with-ephemeral-postgres.sh` exports a superuser
//! `DATABASE_URL`). They follow the repo's panic-not-skip discipline: without
//! a PostgreSQL `DATABASE_URL` they fail instead of passing vacuously. The
//! tests that need no server (name generation, the non-UUID refusals) run
//! everywhere.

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
        /// Create a fresh database on the `DATABASE_URL` server. Panics
        /// when no PostgreSQL test server is configured.
        async fn create() -> Self {
            let url = test_database_url();
            let admin = PgPool::connect(&url)
                .await
                .unwrap_or_else(|e| panic!("connect to the DATABASE_URL PostgreSQL: {e}"));
            let name = format!("ah_partitions_{}", uuid::Uuid::new_v4().simple());
            // `name` is a fixed prefix plus 32 hex digits: a safe identifier.
            sqlx::query(&format!("CREATE DATABASE {name}"))
                .execute(&admin)
                .await
                .expect("CREATE DATABASE for the partition test");
            let options =
                PgConnectOptions::from_str(&url).expect("DATABASE_URL parses").database(&name);
            let pool = PgPoolOptions::new()
                .max_connections(2)
                .connect_with(options)
                .await
                .expect("connect to the scratch database");
            Self { admin, pool, name }
        }

        /// Create every parent table, partitioned by `LIST (tenant_id)`
        /// unless it is named in `unpartitioned`.
        async fn create_parents(&self, unpartitioned: &[&str]) {
            for table in PARENTS {
                let clause = if unpartitioned.contains(&table) {
                    ""
                } else {
                    " PARTITION BY LIST (tenant_id)"
                };
                sqlx::query(&format!(
                    "CREATE TABLE {table} (id bigint, tenant_id text){clause}"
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

        /// Whether a relation named `name` exists in `public`.
        async fn relation_exists(&self, name: &str) -> bool {
            sqlx::query_scalar::<_, bool>(
                "SELECT to_regclass(format('public.%I', $1::text)) IS NOT NULL",
            )
            .bind(name)
            .fetch_one(&self.pool)
            .await
            .expect("read to_regclass")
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

    /// The PostgreSQL server the canonical `just test-*` targets provide
    /// (`scripts/with-ephemeral-postgres.sh`). A missing or non-PostgreSQL
    /// `DATABASE_URL` fails the test instead of passing it vacuously.
    fn test_database_url() -> String {
        let url = std::env::var("DATABASE_URL")
            .expect("just test-rust-package must provide an ephemeral PostgreSQL DATABASE_URL");
        assert!(
            url.starts_with("postgres://") || url.starts_with("postgresql://"),
            "partition test DATABASE_URL must target PostgreSQL"
        );
        url
    }

    /// A pool that points at a port nothing listens on and is lazy: any
    /// attempt to run SQL surfaces as a connection error.
    fn unreachable_pool() -> PgPool {
        PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(2))
            .connect_lazy("postgres://nobody@127.0.0.1:1/none")
            .expect("lazy pool")
    }

    /// Regression: the tenant id used to be bound as `$1` of a `DO` block,
    /// which takes no parameters, so the first partitioned parent failed
    /// with "there is no parameter $1". Every child must now exist in
    /// `pg_inherits` with the tenant UUID as its literal bound.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_create_tenant_partition_on_partitioned_parents() {
        let db = ScratchDb::create().await;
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
        let pool = unreachable_pool();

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

    /// `drop_tenant_partition` refuses a tenant id that is not a UUID
    /// (reachable through `Deserialize`) before any SQL runs. `x, tasks` is
    /// the case that mattered: the old drop spliced the raw id into
    /// `DROP TABLE IF EXISTS tasks_tenant_x, tasks CASCADE`, which drops the
    /// parent `tasks` with every tenant's partition.
    ///
    /// Falsifying mutation: derive the names from the raw `org_id` instead of
    /// `canonical_tenant_id(org_id)?` in `drop_tenant_partition` (or restore
    /// the old body). The call then tries the unreachable pool and fails with
    /// a connection error, not "not a UUID".
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_drop_tenant_partition_refuses_non_uuid_before_sql() {
        let pool = unreachable_pool();

        for bad in ["x, tasks", "x') ; DROP TABLE tasks; --", "not-a-uuid"] {
            let org_id: TenantId =
                serde_json::from_value(serde_json::Value::String(bad.to_string()))
                    .expect("TenantId deserializes without validation");
            let err = drop_tenant_partition(&pool, &org_id)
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
        let db = ScratchDb::create().await;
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

    /// An ordinary table that already has a partition's name is not taken
    /// for the partition: the call fails and names it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_create_tenant_partition_same_named_ordinary_table() {
        let db = ScratchDb::create().await;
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

    /// Dropping partitions that do not exist succeeds, with no parents and
    /// with partitioned parents, and leaves the parents in place.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_drop_tenant_partition_idempotent() {
        let db = ScratchDb::create().await;
        let org_id = TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap();

        // No parent exists: nothing to drop.
        let result = drop_tenant_partition(&db.pool, &org_id).await;
        assert!(
            result.is_ok(),
            "drop_tenant_partition should be idempotent: {:?}",
            result
        );

        // The parents exist but the tenant has no partitions.
        db.create_parents(&[]).await;
        for _ in 0..2 {
            let result = drop_tenant_partition(&db.pool, &org_id).await;
            assert!(
                result.is_ok(),
                "drop_tenant_partition should be idempotent: {:?}",
                result
            );
        }
        for table in PARENTS {
            assert!(db.relation_exists(table).await, "parent {table} kept");
        }

        db.drop().await;
    }

    /// A relation with a partition's name that is not the tenant's partition
    /// of the parent is not dropped: the call fails, names it, and drops
    /// nothing, not even the tenant's real partitions of the parents before it.
    ///
    /// Falsifying mutations: drop without the `pg_inherits` check (the
    /// ordinary table is dropped and the call succeeds), or run each `DROP`
    /// outside the transaction (the `tasks` partition, dropped before the
    /// refusal, stays dropped).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_drop_tenant_partition_refuses_same_named_ordinary_table() {
        let db = ScratchDb::create().await;
        db.create_parents(&[]).await;
        let uuid = "eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee";
        let org_id = TenantId::new(uuid).unwrap();

        // The tenant's real partition of `tasks`, the first parent visited.
        let tasks_child = partition_name_for_tenant(&org_id, "tasks");
        sqlx::query(&format!(
            "CREATE TABLE {tasks_child} PARTITION OF tasks FOR VALUES IN ('{uuid}')"
        ))
        .execute(&db.pool)
        .await
        .expect("create the tenant's tasks partition");
        // An ordinary table with the name of the tenant's `events` partition.
        let impostor = partition_name_for_tenant(&org_id, "events");
        sqlx::query(&format!(
            "CREATE TABLE {impostor} (id bigint, tenant_id text)"
        ))
        .execute(&db.pool)
        .await
        .expect("create the impostor table");

        let err = drop_tenant_partition(&db.pool, &org_id)
            .await
            .expect_err("an ordinary table must not be dropped as the partition");
        assert!(err.to_string().contains(&impostor), "got: {err}");

        assert!(db.relation_exists(&impostor).await, "{impostor} kept");
        assert_eq!(
            db.partition_bound("tasks", &tasks_child).await.as_deref(),
            Some(format!("FOR VALUES IN ('{uuid}')").as_str()),
            "the tasks partition dropped before the refusal was rolled back"
        );
        for table in PARENTS {
            assert!(db.relation_exists(table).await, "parent {table} kept");
        }

        db.drop().await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_create_and_drop_partition_lifecycle() {
        let db = ScratchDb::create().await;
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
