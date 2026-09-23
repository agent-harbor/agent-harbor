// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Genesis notification schema: fresh databases receive exactly the pinned
//! schema, current databases are validated (never silently repaired), and
//! pre-genesis `tenant_id` databases are refused without mutation.

use ah_notification_routing::{
    FanoutMode, MatchFilter, NewNotificationRoute, NotificationStore, OwnerScope, SinkKind,
    store::MIGRATION_SQL,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Executor, Row};
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-notification-routing-test-logs");
        std::fs::create_dir_all(&dir).expect("create notification migration log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create notification migration log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write notification migration log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

async fn open_pool(path: &std::path::Path) -> sqlx::SqlitePool {
    let url = format!("sqlite:{}", path.display());
    SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .expect("parse notification SQLite URL")
                .create_if_missing(true)
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                .busy_timeout(Duration::from_secs(5))
                .foreign_keys(true),
        )
        .await
        .expect("open notification SQLite pool")
}

async fn assert_current_schema(pool: &sqlx::SqlitePool) {
    for table in ["notifications", "notification_routes"] {
        let columns: Vec<String> = sqlx::query(&format!("PRAGMA table_info({table})"))
            .fetch_all(pool)
            .await
            .unwrap_or_else(|error| panic!("inspect {table}: {error}"))
            .iter()
            .map(|row| row.get("name"))
            .collect();
        assert!(
            columns.iter().any(|column| column == "org_id"),
            "{table}: {columns:?}"
        );
        assert!(
            columns.iter().all(|column| column != "tenant_id"),
            "{table}: {columns:?}"
        );
    }

    for index in [
        "notifications_recipient",
        "notifications_idempotency",
        "notification_routes_tenant",
    ] {
        let sql: String = sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name = ?")
            .bind(index)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|error| panic!("inspect {index}: {error}"));
        assert!(sql.contains("org_id"), "{index} was not rewritten: {sql}");
        assert!(
            !sql.contains("tenant_id"),
            "{index} retained tenant_id: {sql}"
        );
    }

    let delivery_fk: String = sqlx::query_scalar(
        "SELECT \"table\" FROM pragma_foreign_key_list('notification_deliveries') \
         WHERE \"from\" = 'notification_id'",
    )
    .fetch_one(pool)
    .await
    .expect("inspect notification delivery foreign key");
    assert_eq!(delivery_fk, "notifications");
}

async fn schema_snapshot(pool: &sqlx::SqlitePool) -> Vec<(String, String, String, String)> {
    sqlx::query_as(
        r#"
        SELECT type, name, tbl_name, COALESCE(sql, '')
        FROM sqlite_master
        WHERE name NOT LIKE 'sqlite_%'
        ORDER BY type, name
        "#,
    )
    .fetch_all(pool)
    .await
    .expect("snapshot notification schema")
}

/// `sqlite_master` rendered one object per line in the format of
/// `fixtures/chain-schema.snapshot`, which was captured from the retired
/// two-step history (0001 with `tenant_id` + 0002 renaming it) before it was
/// flattened into the genesis file.
async fn pinned_format_snapshot(pool: &sqlx::SqlitePool) -> String {
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT type, name, tbl_name, sql FROM sqlite_master \
         WHERE name NOT LIKE 'sqlite_%' AND name <> 'ah_notification_migration_lock'",
    )
    .fetch_all(pool)
    .await
    .expect("snapshot notification schema");
    let mut lines: Vec<String> = rows
        .into_iter()
        .map(|(kind, name, table, sql)| {
            let sql = sql.unwrap_or_else(|| "<null>".to_string());
            format!(
                "{kind}|{name}|{table}|{}",
                sql.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r")
            )
        })
        .collect();
    lines.sort();
    lines.join("\n") + "\n"
}

/// The pre-genesis schema: the genesis file with its isolation column named
/// `tenant_id`, exactly as the retired 0001 created it.
fn legacy_tenant_schema() -> String {
    MIGRATION_SQL.replace("org_id", "tenant_id")
}

fn sample_route() -> NewNotificationRoute {
    NewNotificationRoute {
        owner_scope: OwnerScope::User,
        owner_id: "user-current".to_string(),
        name: Some("current route".to_string()),
        match_filter: MatchFilter::default(),
        sink_kind: SinkKind::WebUiInbox,
        sink_config: serde_json::json!({}),
        priority: 10,
        fanout: FanoutMode::FirstAvailable,
        failover: None,
        enabled: true,
    }
}

#[tokio::test]
async fn fresh_database_receives_the_pinned_genesis_schema() {
    let mut log = TestLog::new("notification-genesis-snapshot");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("fresh.sqlite")).await;
    let store = NotificationStore::new(pool.clone());
    store.run_migrations().await.expect("apply genesis schema to a fresh database");
    store.run_migrations().await.expect("genesis migration is idempotent");
    assert_current_schema(&pool).await;

    let actual = pinned_format_snapshot(&pool).await;
    let expected = include_str!("fixtures/chain-schema.snapshot");
    log.record(&actual);
    assert_eq!(
        actual, expected,
        "genesis notification schema no longer matches the pinned schema of the retired \
         0001+0002 history; the genesis file is immutable, append a new migration instead"
    );
    log.record("fresh database matched the pinned chain schema snapshot");
}

#[tokio::test]
async fn current_schema_remains_readable_and_idempotent() {
    let mut log = TestLog::new("notification-current-schema");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("current.sqlite")).await;

    // A database created by an earlier binary from the same genesis file.
    let mut connection = pool.acquire().await.expect("acquire schema connection");
    connection
        .execute(MIGRATION_SQL)
        .await
        .expect("apply genesis notification schema");
    drop(connection);

    let route_id = uuid::Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO notification_routes (
            id, org_id, owner_scope, owner_id, name, match_filter,
            sink_kind, sink_config, priority, fanout, enabled, created_at, updated_at
        ) VALUES (?, 'org-existing', 'user', 'user-existing', 'existing route',
                  ?, 'webui_inbox', ?, 5, 'first_available', 1,
                  '2026-07-22T00:00:00Z', '2026-07-22T00:00:00Z')
        "#,
    )
    .bind(route_id.to_string())
    .bind(serde_json::to_vec(&MatchFilter::default()).expect("serialize match filter"))
    .bind(serde_json::to_vec(&serde_json::json!({})).expect("serialize sink config"))
    .execute(&pool)
    .await
    .expect("insert existing route");

    let store = NotificationStore::new(pool.clone());
    store.run_migrations().await.expect("accept current schema");
    store.run_migrations().await.expect("current schema migration is idempotent");
    assert_current_schema(&pool).await;

    let route = store
        .get_route("org-existing", route_id)
        .await
        .expect("read route created before this process");
    assert_eq!(route.org_id, "org-existing");
    assert!(
        store.get_route("org-other", route_id).await.is_err(),
        "route leaked across org isolation"
    );
    let created = store.create_route("org-existing", sample_route()).await.expect("create route");
    assert_eq!(created.org_id, "org-existing");
    log.record("current schema preserved indexes, data, and isolation");
}

#[tokio::test]
async fn malformed_current_schema_is_rejected_without_mutation() {
    let mut log = TestLog::new("notification-current-schema-validation");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("malformed.sqlite")).await;
    let mut connection = pool.acquire().await.expect("acquire malformed schema connection");
    connection
        .execute(MIGRATION_SQL)
        .await
        .expect("apply genesis notification schema");
    connection
        .execute("DROP INDEX notification_routes_tenant")
        .await
        .expect("remove one required index");
    drop(connection);
    let before = schema_snapshot(&pool).await;

    let store = NotificationStore::new(pool.clone());
    let error = store
        .run_migrations()
        .await
        .expect_err("malformed notification schema must be rejected");
    assert!(
        error.to_string().contains("missing required index notification_routes_tenant"),
        "unexpected malformed-schema error: {error}"
    );
    assert_eq!(
        schema_snapshot(&pool).await,
        before,
        "schema rejection mutated sqlite_master"
    );
    log.record("current schema missing a required index was rejected atomically");
}

#[tokio::test]
async fn legacy_tenant_schema_is_refused_without_mutation() {
    let mut log = TestLog::new("notification-legacy-tenant-schema");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("legacy.sqlite")).await;
    let mut connection = pool.acquire().await.expect("acquire legacy schema connection");
    connection
        .execute(legacy_tenant_schema().as_str())
        .await
        .expect("apply pre-genesis tenant_id notification schema");
    drop(connection);
    let before = schema_snapshot(&pool).await;

    let store = NotificationStore::new(pool.clone());
    let error = store
        .run_migrations()
        .await
        .expect_err("pre-genesis notification schema must be refused, not upgraded");
    assert!(
        error.to_string().contains("legacy notification schema"),
        "unexpected legacy-schema error: {error}"
    );
    for table in ["notifications", "notification_routes"] {
        let columns: Vec<String> = sqlx::query(&format!("PRAGMA table_info({table})"))
            .fetch_all(&pool)
            .await
            .unwrap_or_else(|inspect_error| panic!("inspect refused {table}: {inspect_error}"))
            .iter()
            .map(|row| row.get("name"))
            .collect();
        assert!(
            columns.iter().any(|column| column == "tenant_id"),
            "{table} was upgraded despite refusal: {columns:?}"
        );
    }
    assert_eq!(
        schema_snapshot(&pool).await,
        before,
        "legacy-schema refusal mutated sqlite_master"
    );
    log.record("pre-genesis tenant_id schema was refused with an exact schema rollback");
}

#[tokio::test]
async fn mixed_notification_schema_is_rejected_without_mutation() {
    let mut log = TestLog::new("notification-mixed-schema");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("mixed.sqlite")).await;
    let mut connection = pool.acquire().await.expect("acquire mixed schema connection");
    connection
        .execute(legacy_tenant_schema().as_str())
        .await
        .expect("apply pre-genesis notification schema");
    connection
        .execute("ALTER TABLE notifications RENAME COLUMN tenant_id TO org_id")
        .await
        .expect("create mixed isolation-key schema");
    drop(connection);
    let before = schema_snapshot(&pool).await;

    let store = NotificationStore::new(pool.clone());
    let error = store
        .run_migrations()
        .await
        .expect_err("mixed notification schema must be rejected");
    assert!(
        error.to_string().contains("inconsistent notification isolation schema"),
        "unexpected mixed-schema error: {error}"
    );

    let notification_columns: Vec<String> = sqlx::query("PRAGMA table_info(notifications)")
        .fetch_all(&pool)
        .await
        .expect("inspect rejected notifications schema")
        .iter()
        .map(|row| row.get("name"))
        .collect();
    let route_columns: Vec<String> = sqlx::query("PRAGMA table_info(notification_routes)")
        .fetch_all(&pool)
        .await
        .expect("inspect rejected route schema")
        .iter()
        .map(|row| row.get("name"))
        .collect();
    assert!(notification_columns.iter().any(|column| column == "org_id"));
    assert!(route_columns.iter().any(|column| column == "tenant_id"));
    assert_eq!(
        schema_snapshot(&pool).await,
        before,
        "mixed-state rejection mutated sqlite_master"
    );
    log.record("mixed org_id/tenant_id state was rejected with an exact schema rollback");
}

#[tokio::test]
async fn concurrent_notification_migrations_wait_and_both_succeed() {
    let mut log = TestLog::new("notification-concurrent-migrations");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("concurrent.sqlite")).await;
    let mut blocker = pool.begin().await.expect("begin SQLite write blocker");
    blocker
        .execute(
            r#"
            CREATE TABLE ah_notification_migration_lock (
                id INTEGER PRIMARY KEY CHECK (id = 1)
            );
            INSERT INTO ah_notification_migration_lock (id) VALUES (1);
            "#,
        )
        .await
        .expect("reserve SQLite migration write lock");
    let first_store = NotificationStore::new(pool.clone());
    let second_store = NotificationStore::new(pool.clone());
    let first = tokio::spawn(async move { first_store.run_migrations().await });
    let second = tokio::spawn(async move { second_store.run_migrations().await });

    tokio::time::sleep(Duration::from_millis(100)).await;
    blocker.commit().await.expect("release SQLite migration write lock");

    first
        .await
        .expect("first migration task panicked")
        .expect("first concurrent migration failed");
    second
        .await
        .expect("second migration task panicked")
        .expect("second concurrent migration failed");
    assert_current_schema(&pool).await;
    let lock_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ah_notification_migration_lock")
        .fetch_one(&pool)
        .await
        .expect("inspect durable notification migration lock row");
    assert_eq!(
        lock_rows, 1,
        "concurrent migrations created extra lock rows"
    );
    log.record("two blocked startup migrations serialized and both reached current schema");
}
