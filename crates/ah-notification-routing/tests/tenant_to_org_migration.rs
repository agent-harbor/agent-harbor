// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_notification_routing::{
    FanoutMode, ListRoutesFilter, MatchFilter, NewNotificationRoute, NotificationStore, OwnerScope,
    SinkKind, store::MIGRATION_SQL,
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
async fn released_notification_schema_upgrades_to_org_without_losing_relationships() {
    let mut log = TestLog::new("notification-tenant-to-org-upgrade");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("released.sqlite")).await;

    let mut connection = pool.acquire().await.expect("acquire released schema connection");
    connection
        .execute(MIGRATION_SQL)
        .await
        .expect("apply immutable released notification schema");
    drop(connection);

    let route_id = uuid::Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO notification_routes (
            id, tenant_id, owner_scope, owner_id, name, match_filter,
            sink_kind, sink_config, priority, fanout, enabled, created_at, updated_at
        ) VALUES (?, 'org-released', 'user', 'user-released', 'released route',
                  ?, 'webui_inbox', ?, 5, 'first_available', 1,
                  '2026-07-20T00:00:00Z', '2026-07-20T00:00:00Z')
        "#,
    )
    .bind(route_id.to_string())
    .bind(serde_json::to_vec(&MatchFilter::default()).expect("serialize match filter"))
    .bind(serde_json::to_vec(&serde_json::json!({})).expect("serialize sink config"))
    .execute(&pool)
    .await
    .expect("insert released notification route");

    let notification_id = uuid::Uuid::new_v4();
    let delivery_id = uuid::Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO notifications (
            id, tenant_id, recipient_kind, recipient_id, kind, urgency,
            source_kind, payload, expect_response, state, created_at
        ) VALUES (?, 'org-released', 'user', 'user-released', 'approval',
                  'medium', 'system', ?, 0, 'pending', '2026-07-20T00:00:00Z')
        "#,
    )
    .bind(notification_id.to_string())
    .bind(b"{}".as_slice())
    .execute(&pool)
    .await
    .expect("insert released notification");
    sqlx::query(
        "INSERT INTO notification_deliveries \
         (id, notification_id, sink_id, state) VALUES (?, ?, 'webui', 'pending')",
    )
    .bind(delivery_id.to_string())
    .bind(notification_id.to_string())
    .execute(&pool)
    .await
    .expect("insert released notification delivery");
    log.record("seeded released tenant_id notification schema with route and delivery data");

    let store = NotificationStore::new(pool.clone());
    store.run_migrations().await.expect("upgrade released notification schema");
    store.run_migrations().await.expect("notification migration must be idempotent");

    assert_current_schema(&pool).await;

    let released = store
        .get_route("org-released", route_id)
        .await
        .expect("read migrated released route");
    assert_eq!(released.org_id, "org-released");
    let current = store
        .create_route("org-current", sample_route())
        .await
        .expect("write current org-scoped route");
    assert_eq!(current.org_id, "org-current");
    assert_eq!(
        store
            .list_routes("org-released", &ListRoutesFilter::default())
            .await
            .expect("list released org routes")
            .len(),
        1
    );
    assert_eq!(
        store
            .list_routes("org-current", &ListRoutesFilter::default())
            .await
            .expect("list current org routes")
            .len(),
        1
    );

    let delivery_relationship: (String, String) = sqlx::query_as(
        "SELECT n.org_id, d.notification_id \
         FROM notification_deliveries d \
         JOIN notifications n ON n.id = d.notification_id \
         WHERE d.id = ?",
    )
    .bind(delivery_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("read migrated notification delivery relationship");
    assert_eq!(
        delivery_relationship,
        ("org-released".to_string(), notification_id.to_string())
    );

    log.record("upgrade preserved rows, delivery FK, indexes, and org-scoped CRUD isolation");

    let fresh_pool = open_pool(&temp.path().join("fresh.sqlite")).await;
    let fresh_store = NotificationStore::new(fresh_pool.clone());
    fresh_store.run_migrations().await.expect("migrate fresh notification schema");
    assert_current_schema(&fresh_pool).await;
    assert_eq!(
        schema_snapshot(&pool).await,
        schema_snapshot(&fresh_pool).await,
        "upgraded and fresh notification schemas diverged"
    );
    log.record("fresh and upgraded notification schemas matched exactly");
}

#[tokio::test]
async fn short_lived_org_schema_remains_readable_and_idempotent() {
    let mut log = TestLog::new("notification-short-lived-org-schema");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("short-lived-org.sqlite")).await;

    // e7d62955a briefly shipped 0001 with these two identifiers rewritten
    // in place. Reconstruct that exact schema shape from the immutable SQL
    // so the fixture cannot drift independently from the released schema.
    let short_lived_schema = MIGRATION_SQL.replace("tenant_id", "org_id");
    let mut connection = pool.acquire().await.expect("acquire short-lived schema connection");
    connection
        .execute(short_lived_schema.as_str())
        .await
        .expect("apply short-lived org_id notification schema");
    drop(connection);

    let route_id = uuid::Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO notification_routes (
            id, org_id, owner_scope, owner_id, name, match_filter,
            sink_kind, sink_config, priority, fanout, enabled, created_at, updated_at
        ) VALUES (?, 'org-short-lived', 'user', 'user-short-lived', 'short-lived route',
                  ?, 'webui_inbox', ?, 5, 'first_available', 1,
                  '2026-07-22T00:00:00Z', '2026-07-22T00:00:00Z')
        "#,
    )
    .bind(route_id.to_string())
    .bind(serde_json::to_vec(&MatchFilter::default()).expect("serialize match filter"))
    .bind(serde_json::to_vec(&serde_json::json!({})).expect("serialize sink config"))
    .execute(&pool)
    .await
    .expect("insert short-lived org route");

    let store = NotificationStore::new(pool.clone());
    store.run_migrations().await.expect("accept short-lived org schema");
    store
        .run_migrations()
        .await
        .expect("short-lived schema migration is idempotent");
    assert_current_schema(&pool).await;

    let route = store
        .get_route("org-short-lived", route_id)
        .await
        .expect("read route created by short-lived schema");
    assert_eq!(route.org_id, "org-short-lived");
    assert!(
        store.get_route("org-other", route_id).await.is_err(),
        "short-lived route leaked across org isolation"
    );
    log.record("short-lived org_id schema preserved indexes, data, and isolation");
}

#[tokio::test]
async fn malformed_short_lived_org_schema_is_rejected_without_mutation() {
    let mut log = TestLog::new("notification-short-lived-schema-validation");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("malformed-short-lived.sqlite")).await;
    let short_lived_schema = MIGRATION_SQL.replace("tenant_id", "org_id");
    let mut connection = pool.acquire().await.expect("acquire malformed schema connection");
    connection
        .execute(short_lived_schema.as_str())
        .await
        .expect("apply exact short-lived org_id notification schema");
    connection
        .execute("DROP INDEX notification_routes_tenant")
        .await
        .expect("remove one required short-lived index");
    drop(connection);
    let before = schema_snapshot(&pool).await;

    let store = NotificationStore::new(pool.clone());
    let error = store
        .run_migrations()
        .await
        .expect_err("malformed short-lived notification schema must be rejected");
    assert!(
        error.to_string().contains("missing required index notification_routes_tenant"),
        "unexpected malformed-schema error: {error}"
    );
    assert_eq!(
        schema_snapshot(&pool).await,
        before,
        "short-lived schema rejection mutated sqlite_master"
    );
    log.record("short-lived org schema missing a required index was rejected atomically");
}

#[tokio::test]
async fn mixed_notification_schema_is_rejected_without_mutation() {
    let mut log = TestLog::new("notification-mixed-schema");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("mixed.sqlite")).await;
    let mut connection = pool.acquire().await.expect("acquire mixed schema connection");
    connection
        .execute(MIGRATION_SQL)
        .await
        .expect("apply released notification schema");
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
async fn failed_notification_rename_rolls_back_both_tables() {
    let mut log = TestLog::new("notification-rename-atomicity");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("atomicity.sqlite")).await;
    let mut connection = pool.acquire().await.expect("acquire atomicity schema connection");
    connection
        .execute(MIGRATION_SQL)
        .await
        .expect("apply released notification schema");
    connection
        .execute(
            r#"
            CREATE TABLE migration_other (org_id TEXT);
            CREATE TRIGGER reject_route_rename
            AFTER INSERT ON notification_routes
            BEGIN
                SELECT org_id FROM notification_routes JOIN migration_other;
            END;
            "#,
        )
        .await
        .expect("install valid trigger that becomes ambiguous after route rename");
    drop(connection);
    let before = schema_snapshot(&pool).await;

    let store = NotificationStore::new(pool.clone());
    let error = store
        .run_migrations()
        .await
        .expect_err("second rename must fail on ambiguous trigger");
    assert!(
        error.to_string().contains("ambiguous column name: org_id"),
        "unexpected rename failure: {error}"
    );

    for table in ["notifications", "notification_routes"] {
        let columns: Vec<String> = sqlx::query(&format!("PRAGMA table_info({table})"))
            .fetch_all(&pool)
            .await
            .unwrap_or_else(|inspect_error| panic!("inspect rolled-back {table}: {inspect_error}"))
            .iter()
            .map(|row| row.get("name"))
            .collect();
        assert!(
            columns.iter().any(|column| column == "tenant_id"),
            "{table} did not roll back: {columns:?}"
        );
        assert!(
            columns.iter().all(|column| column != "org_id"),
            "{table} retained a partial rename: {columns:?}"
        );
    }
    assert_eq!(
        schema_snapshot(&pool).await,
        before,
        "failed rename did not restore the exact schema"
    );
    log.record("failed second rename restored the exact pre-migration schema atomically");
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
