// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Genesis notification schema: fresh databases receive exactly the pinned
//! schema, current databases are validated (never silently repaired), and
//! pre-genesis `tenant_id` databases are refused without mutation.

use ah_notification_routing::{
    FanoutMode, MatchFilter, NewNotificationRoute, NotificationStore, OwnerScope, SinkKind,
    store::{MIGRATION_0002_SQL, MIGRATION_0003_SQL, MIGRATION_0004_SQL, MIGRATION_SQL},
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
    // 0002's additions: the trust label on every notification and the
    // agent session queue.  Asserted here rather than only in the runner so
    // a database that reached the current schema by the *upgrade* path and
    // one that reached it from empty are held to the same catalog.
    let notification_columns = columns_of(pool, "notifications").await;
    assert!(
        notification_columns.iter().any(|column| column == "trust"),
        "notifications is missing the trust column: {notification_columns:?}"
    );
    let event_columns = columns_of(pool, "agent_session_events").await;
    assert_eq!(
        event_columns,
        vec![
            "org_id",
            "session_id",
            "id",
            "ts",
            "kind",
            "severity",
            "source",
            "summary",
            "follow_up",
            "trust",
            "correlation_id",
            "retracted",
            // 0003: a retraction is itself an event, carrying the superseded
            // event's id.
            "supersedes",
        ],
        "agent_session_events schema drifted"
    );

    // 0003 also re-keyed the table so a session id is only ever interpreted
    // within its own organization. Asserted here as well as in the runner's
    // catalog check because a database that reached the current schema by the
    // upgrade path must be keyed exactly like one created from empty — an
    // organization missing from the key is what let one tenant squat
    // another's session id.
    let primary_key: Vec<String> = sqlx::query("PRAGMA table_info(agent_session_events)")
        .fetch_all(pool)
        .await
        .expect("inspect agent_session_events")
        .iter()
        .filter(|row| row.get::<i64, _>("pk") > 0)
        .map(|row| (row.get::<i64, _>("pk"), row.get::<String, _>("name")))
        .collect::<std::collections::BTreeMap<_, _>>()
        .into_values()
        .collect();
    assert_eq!(
        primary_key,
        vec!["org_id", "session_id", "id"],
        "agent_session_events must be keyed per organization"
    );

    // 0004: the persisted drain position of a hook-mediated reader, keyed per
    // organization like the queue it points into.
    assert_eq!(
        columns_of(pool, "agent_session_reader_cursors").await,
        vec!["org_id", "session_id", "reader", "last_id", "updated_at"],
        "agent_session_reader_cursors schema drifted"
    );
    let cursor_key: Vec<String> = sqlx::query("PRAGMA table_info(agent_session_reader_cursors)")
        .fetch_all(pool)
        .await
        .expect("inspect agent_session_reader_cursors")
        .iter()
        .filter(|row| row.get::<i64, _>("pk") > 0)
        .map(|row| (row.get::<i64, _>("pk"), row.get::<String, _>("name")))
        .collect::<std::collections::BTreeMap<_, _>>()
        .into_values()
        .collect();
    assert_eq!(
        cursor_key,
        vec!["org_id", "session_id", "reader"],
        "a reader cursor must be keyed per organization, session and reader"
    );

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

async fn columns_of(pool: &sqlx::SqlitePool, table: &str) -> Vec<String> {
    sqlx::query(&format!("PRAGMA table_info({table})"))
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("inspect {table}: {error}"))
        .iter()
        .map(|row| row.get("name"))
        .collect()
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

    // The equivalence proof is about the *genesis file*, so it compares the
    // genesis file applied alone — the same way `migration_policy.rs`
    // compares `genesis_only(&SQLITE_MIGRATOR)` against its chain snapshot.
    // Running the whole runner here instead would make the pinned snapshot
    // drift with every forward migration, i.e. would delete the proof the
    // fixture exists to keep.
    let genesis_pool = open_pool(&temp.path().join("genesis-only.sqlite")).await;
    let mut connection = genesis_pool.acquire().await.expect("acquire genesis connection");
    connection.execute(MIGRATION_SQL).await.expect("apply the genesis file alone");
    drop(connection);
    let actual = pinned_format_snapshot(&genesis_pool).await;
    let expected = include_str!("fixtures/chain-schema.snapshot");
    log.record(&actual);
    assert_eq!(
        actual, expected,
        "genesis notification schema no longer matches the pinned schema of the retired \
         0001+0002 history; the genesis file is immutable, append a new migration instead"
    );

    // And a fresh database driven through the runner lands on the *current*
    // schema — genesis plus every forward migration — idempotently.
    let pool = open_pool(&temp.path().join("fresh.sqlite")).await;
    let store = NotificationStore::new(pool.clone());
    store.run_migrations().await.expect("apply the schema to a fresh database");
    store.run_migrations().await.expect("migration is idempotent");
    assert_current_schema(&pool).await;
    log.record("fresh database matched the pinned chain schema snapshot");
}

/// A database written by a binary that predates 0002 is upgraded in place,
/// keeping its rows, rather than refused or recreated.
#[tokio::test]
async fn genesis_only_database_is_upgraded_to_the_current_schema() {
    let mut log = TestLog::new("notification-forward-migration");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("genesis.sqlite")).await;
    let mut connection = pool.acquire().await.expect("acquire genesis connection");
    connection.execute(MIGRATION_SQL).await.expect("apply the genesis file alone");
    drop(connection);

    // A notification row written before `trust` existed.
    let notification_id = uuid::Uuid::now_v7();
    sqlx::query(
        r#"
        INSERT INTO notifications (
            id, org_id, recipient_kind, recipient_id, kind, urgency,
            source_kind, source_ref, payload, expect_response, state, created_at
        ) VALUES (?, 'org-existing', 'user', 'user-existing', 'General', 'Medium',
                  'infrastructure', NULL, ?, 0, 'pending', '2026-07-22T00:00:00Z')
        "#,
    )
    .bind(notification_id.to_string())
    .bind(
        serde_json::to_vec(&serde_json::json!({
            "title": "before trust existed",
            "body": null,
            "body_format": "text",
            "attachments": [],
            "extras": null
        }))
        .expect("serialize payload"),
    )
    .execute(&pool)
    .await
    .expect("insert pre-0002 notification");

    let store = NotificationStore::new(pool.clone());
    store.run_migrations().await.expect("upgrade a genesis-only database");
    store.run_migrations().await.expect("upgrade is idempotent");
    assert_current_schema(&pool).await;

    let trust: String = sqlx::query_scalar("SELECT trust FROM notifications WHERE id = ?")
        .bind(notification_id.to_string())
        .fetch_one(&pool)
        .await
        .expect("read the backfilled trust label");
    assert_eq!(
        trust, "external",
        "a row written before the label existed must read back as External: \
         an unaudited producer is treated as quoting hostile content, not as \
         substrate-generated"
    );
    log.record("genesis-only database upgraded and backfilled fail-closed");
}

/// A database written by a binary that had 0003 but not 0004 gains the reader
/// cursor table and keeps its queued events, so a hook reader attaching after
/// the upgrade still drains what was produced before it.
#[tokio::test]
async fn database_without_reader_cursors_is_upgraded_keeping_its_queue() {
    let mut log = TestLog::new("notification-0004-upgrade");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let pool = open_pool(&temp.path().join("pre-0004.sqlite")).await;
    let mut connection = pool.acquire().await.expect("acquire pre-0004 connection");
    for (sql, what) in [
        (MIGRATION_SQL, "genesis"),
        (MIGRATION_0002_SQL, "0002"),
        (MIGRATION_0003_SQL, "0003"),
    ] {
        connection
            .execute(sql)
            .await
            .unwrap_or_else(|error| panic!("apply {what}: {error}"));
    }
    drop(connection);
    sqlx::query(
        "INSERT INTO agent_session_events \
         (org_id, session_id, id, ts, kind, severity, source, summary, follow_up, trust, \
          correlation_id, retracted, supersedes) \
         VALUES ('org-a', 'ses-1', 1, '2026-10-16T00:00:00Z', 'session.finished', 'info', \
                 'executor:builder-02', 'queued before the upgrade', NULL, 'substrate', NULL, 0, NULL)",
    )
    .execute(&pool)
    .await
    .expect("queue an event before 0004");

    let store = NotificationStore::new(pool.clone());
    store.run_migrations().await.expect("upgrade a pre-0004 database");
    store.run_migrations().await.expect("upgrade is idempotent");
    assert_current_schema(&pool).await;
    let summary: String = sqlx::query_scalar(
        "SELECT summary FROM agent_session_events WHERE org_id = 'org-a' AND id = 1",
    )
    .fetch_one(&pool)
    .await
    .expect("the queued event survives the upgrade");
    assert_eq!(summary, "queued before the upgrade");
    log.record("pre-0004 database upgraded with its queue intact");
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
        .execute(MIGRATION_0002_SQL)
        .await
        .expect("apply the first forward migration");
    connection
        .execute(MIGRATION_0003_SQL)
        .await
        .expect("apply the second forward migration");
    connection
        .execute(MIGRATION_0004_SQL)
        .await
        .expect("apply the third forward migration");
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

/// The adversary of [`a_migration_waits_whichever_acquisition_a_concurrent_writer_lands_at`]:
/// a concurrent migration that holds the migration lock table uncommitted
/// until the store's `armed_at`-th pool acquisition, then commits it and lets
/// a second writer take the database's write lock.
struct ConcurrentWriter {
    /// The pool of the concurrent writers: a different pool on the same
    /// file, so the store under test never acquires their connections.
    writers: sqlx::SqlitePool,
    /// The uncommitted `CREATE TABLE ah_notification_migration_lock` of the
    /// concurrent migration; taken when it commits.
    blocker: tokio::sync::Mutex<Option<sqlx::pool::PoolConnection<sqlx::Sqlite>>>,
    /// The store's pool acquisitions since the scenario was armed (0: not
    /// armed yet, so the warm-up acquisition is not counted).
    acquisitions: std::sync::atomic::AtomicUsize,
    armed: std::sync::atomic::AtomicBool,
    armed_at: usize,
    /// The second writer's task: it holds the write lock for a while and
    /// then commits.
    holder: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl ConcurrentWriter {
    /// Commit the concurrent migration's lock table, if it has not been
    /// committed yet. Returns whether this call committed it.
    async fn release_blocker(&self) -> bool {
        let Some(mut blocker) = self.blocker.lock().await.take() else {
            return false;
        };
        sqlx::query("COMMIT")
            .execute(&mut *blocker)
            .await
            .expect("commit the concurrent migration's lock table");
        true
    }

    /// The store is about to be handed `connection` (its `before_acquire`).
    /// At the `armed_at`-th acquisition: commit the lock table, have that
    /// connection read the schema now holding it (as a connection that ran
    /// a statement since the commit has), and start a second writer that
    /// holds the write lock for 300 ms.
    async fn on_acquire(&self, connection: &mut sqlx::SqliteConnection) -> Result<(), sqlx::Error> {
        use std::sync::atomic::Ordering;
        if !self.armed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let acquisition = self.acquisitions.fetch_add(1, Ordering::SeqCst) + 1;
        if acquisition != self.armed_at || !self.release_blocker().await {
            return Ok(());
        }
        sqlx::query("SELECT COUNT(*) FROM sqlite_master")
            .execute(&mut *connection)
            .await?;
        let mut holder = self.writers.acquire().await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *holder).await?;
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            sqlx::query("COMMIT")
                .execute(&mut *holder)
                .await
                .expect("release the second writer's write lock");
        });
        *self.holder.lock().expect("holder lock") = Some(task);
        Ok(())
    }
}

/// A migration started while a concurrent migration holds the (uncommitted)
/// lock table waits for the database's writer and succeeds, wherever among
/// the migration's pool acquisitions that concurrent migration commits and
/// another writer takes the write lock.
///
/// The interleaving is the one behind
/// `concurrent_notification_migrations_wait_and_both_succeed`'s rare
/// "database is locked" (issue of 2026-11-26), made deterministic: a
/// migration that saw the lock table absent, then began a deferred
/// transaction on a connection whose schema already held the table, ran
/// `CREATE TABLE IF NOT EXISTS` as a READ, held a read snapshot, and had its
/// `INSERT`'s lock upgrade refused at once with `SQLITE_BUSY` while another
/// writer held the lock (<https://www.sqlite.org/lang_transaction.html>).
/// The migration's transaction must start with `BEGIN IMMEDIATE`, which
/// waits through the busy handler (`specs/State-Persistence.md`
/// § Concurrency and Locking).
#[tokio::test]
async fn a_migration_waits_whichever_acquisition_a_concurrent_writer_lands_at() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let mut log = TestLog::new("notification-migration-adversarial-acquisitions");
    // More acquisitions than any migration path makes: past the last one,
    // the test releases the lock table itself and the migration must still
    // have waited for it.
    for armed_at in 1..=4 {
        let temp = tempfile::tempdir().expect("create notification migration tempdir");
        let path = temp.path().join("adversarial.sqlite");
        let writers = open_pool(&path).await;
        let mut blocker = writers.acquire().await.expect("acquire the concurrent migration");
        blocker
            .execute(
                r#"
                BEGIN IMMEDIATE;
                CREATE TABLE ah_notification_migration_lock (
                    id INTEGER PRIMARY KEY CHECK (id = 1)
                );
                INSERT INTO ah_notification_migration_lock (id) VALUES (1);
                "#,
            )
            .await
            .expect("hold the uncommitted migration lock table");

        let adversary = Arc::new(ConcurrentWriter {
            writers: writers.clone(),
            blocker: tokio::sync::Mutex::new(Some(blocker)),
            acquisitions: AtomicUsize::new(0),
            armed: AtomicBool::new(false),
            armed_at,
            holder: std::sync::Mutex::new(None),
        });
        let hook = Arc::clone(&adversary);
        // One connection, opened before the scenario is armed: sqlx runs
        // `before_acquire` only on a connection that was idle, so every
        // acquisition of the migration goes through the hook.
        let store_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .before_acquire(move |connection, _| {
                let hook = Arc::clone(&hook);
                Box::pin(async move {
                    hook.on_acquire(connection).await?;
                    Ok(true)
                })
            })
            .connect_with(
                SqliteConnectOptions::from_str(&format!("sqlite:{}", path.display()))
                    .expect("parse notification SQLite URL")
                    .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                    .busy_timeout(Duration::from_secs(5))
                    .foreign_keys(true),
            )
            .await
            .expect("open the store's pool");
        drop(store_pool.acquire().await.expect("warm the store's connection"));
        adversary.armed.store(true, Ordering::SeqCst);

        let store = NotificationStore::new(store_pool.clone());
        let migration = tokio::spawn(async move { store.run_migrations().await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let released_by_test = adversary.release_blocker().await;

        let outcome = migration.await.expect("migration task panicked");
        let holder = adversary.holder.lock().expect("holder lock").take();
        if let Some(holder) = holder {
            holder.await.expect("second writer panicked");
        }
        log.record(format!(
            "armed_at={armed_at} acquisitions={} released_by_test={released_by_test} \
             outcome={outcome:?}",
            adversary.acquisitions.load(Ordering::SeqCst)
        ));
        outcome.unwrap_or_else(|error| {
            panic!("migration with a concurrent writer at acquisition {armed_at} failed: {error:?}")
        });
        assert_current_schema(&writers).await;
        let lock_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ah_notification_migration_lock")
                .fetch_one(&writers)
                .await
                .expect("inspect the migration lock row");
        assert_eq!(lock_rows, 1, "the migration created extra lock rows");
        store_pool.close().await;
        writers.close().await;
    }
    log.record("the migration waited for the writer at every acquisition");
}

/// Opening the store over an ALREADY-MIGRATED database succeeds while another
/// connection holds the write lock, rather than failing with `SQLITE_BUSY`.
/// The open takes no write lock at all when the schema is current, so it does
/// not wait for the writer either (`open_under_daemon_write_lock.rs`).
///
/// This is the case every producer that opens the daemon's own ledger is in:
/// `ah review` (and any CLI command publishing to a supervisor) calls
/// `NotificationStore::open_at_url` against a `daemon.sqlite` the running
/// daemon writes to constantly. The migration lock used to be taken with
/// `CREATE TABLE IF NOT EXISTS …; INSERT …` as the transaction's first
/// statements — and on a database where the lock table already exists, the
/// `CREATE` only READS the schema. The transaction then held a read snapshot
/// and had to promote it for the `INSERT`, which SQLite refuses immediately
/// while another connection holds the write lock (or has committed since the
/// snapshot), without consulting the busy handler
/// (<https://www.sqlite.org/isolation.html>, "BEGIN DEFERRED"). The producer
/// logged "could not open the notification store … database is locked" and
/// published nothing — a review run that finished with no `session.finished`.
///
/// The blocker here writes to a DIFFERENT table, as the daemon does: what is
/// contended is the database's single writer lock, not the migration-lock row.
#[tokio::test]
async fn migrations_over_a_current_database_wait_for_an_unrelated_writer() {
    let mut log = TestLog::new("notification-migration-unrelated-writer");
    let temp = tempfile::tempdir().expect("create notification migration tempdir");
    let path = temp.path().join("busy-ledger.sqlite");
    let pool = open_pool(&path).await;
    NotificationStore::new(pool.clone())
        .run_migrations()
        .await
        .expect("bring the database to the current schema first");
    pool.execute("CREATE TABLE daemon_owned (id INTEGER PRIMARY KEY, value TEXT)")
        .await
        .expect("create a table standing in for the daemon's own");

    // The daemon: a writer holding the database's write lock across the
    // moment the producer opens its store.
    let mut blocker = pool.acquire().await.expect("acquire the blocking connection");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *blocker)
        .await
        .expect("take the SQLite write lock");
    sqlx::query("INSERT INTO daemon_owned (value) VALUES ('in flight')")
        .execute(&mut *blocker)
        .await
        .expect("stage the daemon's write");
    log.record("held the write lock with an unrelated uncommitted write");

    // The producer, on a pool of its own as `open_at_url` builds one.
    let url = format!("sqlite:{}", path.display());
    let producer = tokio::spawn(async move { NotificationStore::open_at_url(&url).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    sqlx::query("COMMIT")
        .execute(&mut *blocker)
        .await
        .expect("release the write lock");
    drop(blocker);

    let opened = producer.await.expect("producer task panicked");
    if let Err(error) = &opened {
        log.record(format!("open_at_url failed: {error:#}"));
    }
    let store = opened.unwrap_or_else(|error| {
        panic!(
            "opening the notification store over a database another connection was writing \
             must wait for the writer (busy_timeout), not fail: {error}"
        )
    });
    assert_current_schema(store.pool()).await;
    log.record("the producer waited for the writer and opened a current store");
}
