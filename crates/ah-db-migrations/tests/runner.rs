// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The runner against real databases, parameterized the way a second consumer
//! (the billing database) would parameterize it: its own tracking table, its
//! own product marker tables, its own legacy tracking tables, and — for a
//! consumer sharing a database with another — a tracking table distinct from
//! the other consumer's (`docs/Database-Migrations.md`).

#[path = "support/test_log.rs"]
mod test_log;

use ah_db_migrations::{
    DEFAULT_TRACKING_TABLE, Error, LegacyEvidence, MigrationConfig, RawChecksumTransition,
    SQLITE_SIBLING_SUFFIXES, SchemaGeneration, TransitionPolicy, checksum,
    delete_legacy_sqlite_database, postgres_schema_generation, recreate_legacy_postgres_database,
    run_postgres_migrations, run_sqlite_migrations, sqlite_migrations_are_current,
    sqlite_schema_generation, sqlite_schema_markers,
};
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::postgres::PgConnectOptions;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, Executor, PgConnection, SqliteConnection};
use std::borrow::Cow;
use std::path::Path;
use std::str::FromStr;
use test_log::TestLog;

fn migrator(migrations: &[(i64, &'static str, &'static str)]) -> Migrator {
    Migrator {
        migrations: Cow::Owned(
            migrations
                .iter()
                .map(|(version, description, sql)| {
                    Migration::new(
                        *version,
                        Cow::Borrowed(*description),
                        MigrationType::Simple,
                        Cow::Borrowed(*sql),
                        false,
                    )
                })
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
}

/// A billing-shaped consumer: its own tracking table and marker tables.
const BILLING: MigrationConfig<'static> = MigrationConfig::new(&["customers", "subscriptions"])
    .with_tracking_table("billing_schema_migrations");

fn billing_migrator() -> Migrator {
    migrator(&[
        (
            1,
            "customers",
            "CREATE TABLE customers (id TEXT PRIMARY KEY); -- billing genesis\n",
        ),
        (
            2,
            "subscriptions",
            "CREATE TABLE subscriptions (id TEXT PRIMARY KEY, customer_id TEXT NOT NULL);\n",
        ),
    ])
}

/// The other consumer of the same file, on the default tracking table.
const PRODUCT: MigrationConfig<'static> = MigrationConfig::new(&["sessions", "tasks"]);

fn product_migrator() -> Migrator {
    migrator(&[(
        20260921000001,
        "genesis",
        "CREATE TABLE tasks (id TEXT PRIMARY KEY);\nCREATE TABLE sessions (id TEXT PRIMARY KEY);\n",
    )])
}

// ---------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------

async fn sqlite_connect(path: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .connect()
        .await
        .expect("open sqlite")
}

async fn sqlite_tables(connection: &mut SqliteConnection) -> Vec<String> {
    sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .fetch_all(connection)
        .await
        .expect("list tables")
}

async fn sqlite_history(connection: &mut SqliteConnection, table: &str) -> Vec<(i64, Vec<u8>)> {
    sqlx::query_as(&format!(
        "SELECT version, checksum FROM {table} ORDER BY version"
    ))
    .fetch_all(connection)
    .await
    .expect("read history")
}

#[tokio::test]
async fn sqlite_records_in_the_configured_tracking_table_and_is_idempotent() {
    let mut log = TestLog::new("sqlite-custom-tracking-table");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("billing.sqlite");
    let mut connection = sqlite_connect(&path).await;
    let set = billing_migrator();

    assert_eq!(
        sqlite_schema_generation(&mut connection, &BILLING).await.unwrap(),
        SchemaGeneration::Empty
    );
    run_sqlite_migrations(&mut connection, &set, &BILLING).await.expect("first run");
    let tables = sqlite_tables(&mut connection).await;
    log.record(format!("tables after first run: {tables:?}"));
    assert_eq!(
        tables,
        vec!["billing_schema_migrations", "customers", "subscriptions"]
    );
    assert!(
        !tables.iter().any(|table| table == DEFAULT_TRACKING_TABLE),
        "the default tracking table must not be created for a consumer that chose its own"
    );
    let history = sqlite_history(&mut connection, "billing_schema_migrations").await;
    let expected: Vec<(i64, Vec<u8>)> =
        set.iter().map(|m| (m.version, checksum(&m.sql).to_vec())).collect();
    assert_eq!(history, expected, "normalized checksums recorded");
    assert_eq!(
        sqlite_schema_generation(&mut connection, &BILLING).await.unwrap(),
        SchemaGeneration::Current
    );

    // Second run: nothing pending, nothing changed.
    run_sqlite_migrations(&mut connection, &set, &BILLING)
        .await
        .expect("second run");
    assert_eq!(
        sqlite_history(&mut connection, "billing_schema_migrations").await,
        expected
    );

    // A comment-only edit of an applied migration is not a modification;
    // a meat edit is refused and leaves the history untouched.
    let reworded = migrator(&[
        (
            1,
            "customers",
            "/* reworded */ CREATE TABLE customers (id TEXT PRIMARY KEY);\n",
        ),
        (
            2,
            "subscriptions",
            "CREATE TABLE subscriptions (id TEXT PRIMARY KEY, customer_id TEXT NOT NULL);\n",
        ),
    ]);
    run_sqlite_migrations(&mut connection, &reworded, &BILLING)
        .await
        .expect("reworded");
    let meat = migrator(&[
        (
            1,
            "customers",
            "CREATE TABLE customers (id INTEGER PRIMARY KEY);\n",
        ),
        (
            2,
            "subscriptions",
            "CREATE TABLE subscriptions (id TEXT PRIMARY KEY, customer_id TEXT NOT NULL);\n",
        ),
    ]);
    let error = run_sqlite_migrations(&mut connection, &meat, &BILLING).await.unwrap_err();
    log.record(format!("meat edit refused: {error}"));
    assert!(matches!(error, Error::History(_)), "{error}");
    assert!(error.to_string().contains("has been modified"), "{error}");
    assert_eq!(
        sqlite_history(&mut connection, "billing_schema_migrations").await,
        expected
    );
}

/// Class `ahead` (`specs/Local-State-Classes.md`): a database a newer build
/// migrated past this build's newest migration opens without applying or
/// rewriting anything, and stays writable, so the previous fleet pin's build
/// can take a daemon over again after a failed hand-over
/// (`specs/Live-Upgrades.md` LU-AREQ7).
#[tokio::test]
async fn sqlite_opens_a_database_a_newer_build_migrated() {
    let mut log = TestLog::new("sqlite-newer-build");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("billing.sqlite");
    let mut connection = sqlite_connect(&path).await;
    let older = billing_migrator();
    let newer = migrator(&[
        (
            1,
            "customers",
            "CREATE TABLE customers (id TEXT PRIMARY KEY); -- billing genesis\n",
        ),
        (
            2,
            "subscriptions",
            "CREATE TABLE subscriptions (id TEXT PRIMARY KEY, customer_id TEXT NOT NULL);\n",
        ),
        (
            3,
            "invoices",
            "CREATE TABLE invoices (id TEXT PRIMARY KEY);\n",
        ),
    ]);
    run_sqlite_migrations(&mut connection, &newer, &BILLING)
        .await
        .expect("the newer build migrates");
    let migrated = sqlite_history(&mut connection, "billing_schema_migrations").await;

    // The older build: nothing to do, so its unserialized opens skip the lock,
    // and the run changes nothing.
    assert!(
        sqlite_migrations_are_current(&mut connection, &older, &BILLING)
            .await
            .expect("classify"),
        "a newer build's database needs nothing from the older build"
    );
    run_sqlite_migrations(&mut connection, &older, &BILLING)
        .await
        .expect("the older build opens the newer build's database");
    assert_eq!(
        sqlite_history(&mut connection, "billing_schema_migrations").await,
        migrated
    );
    sqlx::query("INSERT INTO customers (id) VALUES ('written-by-the-older-build')")
        .execute(&mut connection)
        .await
        .expect("the older build writes");
    log.record("older build opened and wrote the newer build's database");

    // And the newer build opens it again.
    run_sqlite_migrations(&mut connection, &newer, &BILLING)
        .await
        .expect("the newer build again");
    assert_eq!(
        sqlite_history(&mut connection, "billing_schema_migrations").await,
        migrated
    );
}

#[tokio::test]
async fn two_consumers_share_one_sqlite_file_with_distinct_tracking_tables() {
    let mut log = TestLog::new("sqlite-shared-file-two-consumers");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shared.sqlite");
    let mut connection = sqlite_connect(&path).await;
    let product = product_migrator();
    let billing = billing_migrator();

    run_sqlite_migrations(&mut connection, &product, &PRODUCT)
        .await
        .expect("product");
    // The product's tables are present, but they are not billing's markers
    // and the product's tracking table is not billing's: still empty for it.
    assert_eq!(
        sqlite_schema_generation(&mut connection, &BILLING).await.unwrap(),
        SchemaGeneration::Empty
    );
    run_sqlite_migrations(&mut connection, &billing, &BILLING)
        .await
        .expect("billing");
    let tables = sqlite_tables(&mut connection).await;
    log.record(format!("tables: {tables:?}"));
    assert_eq!(
        tables,
        vec![
            DEFAULT_TRACKING_TABLE,
            "billing_schema_migrations",
            "customers",
            "sessions",
            "subscriptions",
            "tasks",
        ]
    );
    // Each history only knows its own versions, so both re-open cleanly.
    run_sqlite_migrations(&mut connection, &product, &PRODUCT)
        .await
        .expect("product again");
    run_sqlite_migrations(&mut connection, &billing, &BILLING)
        .await
        .expect("billing again");
    assert_eq!(
        sqlite_history(&mut connection, DEFAULT_TRACKING_TABLE).await.len(),
        1
    );
    assert_eq!(
        sqlite_history(&mut connection, "billing_schema_migrations").await.len(),
        2
    );

    // The rule the shared-database guidance exists for: billing recorded in
    // the product's table would be refused on the product's next open as an
    // unknown version, and vice versa.
    let billing_on_default = BILLING.with_tracking_table(DEFAULT_TRACKING_TABLE);
    let error = run_sqlite_migrations(&mut connection, &billing, &billing_on_default)
        .await
        .unwrap_err();
    log.record(format!("shared tracking table refused: {error}"));
    assert!(
        error.to_string().contains("missing in the resolved migrations"),
        "{error}"
    );
}

#[tokio::test]
async fn sqlite_classifies_legacy_databases_by_the_configured_markers() {
    let mut log = TestLog::new("sqlite-legacy-classification");
    let dir = tempfile::tempdir().expect("tempdir");

    // Marker tables without any tracking table: legacy, named after the
    // consumer's own markers and tracking table.
    let mut untracked = sqlite_connect(&dir.path().join("untracked.sqlite")).await;
    untracked
        .execute("CREATE TABLE customers (id TEXT); CREATE TABLE subscriptions (id TEXT);")
        .await
        .unwrap();
    let generation = sqlite_schema_generation(&mut untracked, &BILLING).await.unwrap();
    log.record(format!("untracked: {generation:?}"));
    assert_eq!(
        generation,
        SchemaGeneration::Legacy(LegacyEvidence::UntrackedProductTables {
            marker_tables: vec!["customers".into(), "subscriptions".into()],
            tracking_table: "billing_schema_migrations".into(),
        })
    );
    // Only one of the markers: not enough evidence.
    let mut partial = sqlite_connect(&dir.path().join("partial.sqlite")).await;
    partial.execute("CREATE TABLE customers (id TEXT);").await.unwrap();
    assert_eq!(
        sqlite_schema_generation(&mut partial, &BILLING).await.unwrap(),
        SchemaGeneration::Empty
    );
    // The runner refuses a legacy database instead of migrating over it.
    let error = run_sqlite_migrations(&mut untracked, &billing_migrator(), &BILLING)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Legacy(_)), "{error}");
    assert!(error.to_string().contains("refusing to migrate"), "{error}");

    // A configured legacy tracking table, custom name included.
    let mut legacy = sqlite_connect(&dir.path().join("legacy.sqlite")).await;
    legacy
        .execute("CREATE TABLE old_billing_migrations (version BIGINT);")
        .await
        .unwrap();
    assert_eq!(
        sqlite_schema_generation(&mut legacy, &BILLING).await.unwrap(),
        SchemaGeneration::Empty,
        "a table the configuration does not list is foreign"
    );
    let custom =
        BILLING.with_legacy_tracking_tables(&["_sqlx_migrations", "old_billing_migrations"]);
    let markers = sqlite_schema_markers(&mut legacy, &custom).await.unwrap();
    assert_eq!(
        markers.legacy_tracking_tables_present,
        vec!["old_billing_migrations"]
    );
    assert_eq!(
        markers.classify(&custom).unwrap(),
        SchemaGeneration::Legacy(LegacyEvidence::LegacyTrackingTable(
            "old_billing_migrations".into()
        ))
    );
    // Both the current and a legacy tracking table: refused, not guessed.
    legacy
        .execute("CREATE TABLE billing_schema_migrations (version BIGINT);")
        .await
        .unwrap();
    let error = sqlite_schema_generation(&mut legacy, &custom).await.unwrap_err();
    log.record(format!("both: {error}"));
    assert!(matches!(error, Error::Legacy(_)), "{error}");
    assert!(error.to_string().contains("both"), "{error}");
}

#[tokio::test]
async fn sqlite_transition_rewrites_a_raw_byte_checksum_once() {
    let mut log = TestLog::new("sqlite-raw-checksum-transition");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut connection = sqlite_connect(&dir.path().join("transition.sqlite")).await;
    let set = billing_migrator();
    let genesis = &set.migrations[0];
    run_sqlite_migrations(&mut connection, &set, &BILLING).await.expect("apply");

    // Pretend a retired runner recorded SQLx's raw-byte checksum for version 1.
    let raw: &[u8] = genesis.checksum.as_ref();
    sqlx::query("UPDATE billing_schema_migrations SET checksum = ? WHERE version = ?")
        .bind(raw)
        .bind(genesis.version)
        .execute(&mut connection)
        .await
        .unwrap();

    // Without a transition policy the row is a modification.
    let error = run_sqlite_migrations(&mut connection, &set, &BILLING).await.unwrap_err();
    assert!(error.to_string().contains("has been modified"), "{error}");

    // With one, it is rewritten to the normalized checksum exactly once.
    let transitions = [RawChecksumTransition {
        version: genesis.version,
        raw_checksums_hex: &[],
    }];
    let config = BILLING.with_transition(TransitionPolicy::new(&transitions));
    run_sqlite_migrations(&mut connection, &set, &config).await.expect("transition");
    let history = sqlite_history(&mut connection, "billing_schema_migrations").await;
    log.record(format!("history after transition: {history:?}"));
    assert_eq!(history[0].1, checksum(&genesis.sql).to_vec());
    // And the plain configuration opens it from now on.
    run_sqlite_migrations(&mut connection, &set, &BILLING)
        .await
        .expect("after transition");
}

#[tokio::test]
async fn unsafe_tracking_table_name_is_refused_before_touching_the_database() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("unsafe.sqlite");
    let mut connection = sqlite_connect(&path).await;
    let config = BILLING.with_tracking_table("billing_schema_migrations; DROP TABLE customers");
    let error = run_sqlite_migrations(&mut connection, &billing_migrator(), &config)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error}");
    assert!(sqlite_tables(&mut connection).await.is_empty());
    let error = sqlite_schema_generation(&mut connection, &config).await.unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error}");
}

#[test]
fn delete_legacy_sqlite_database_removes_the_file_and_its_siblings_only() {
    let mut log = TestLog::new("sqlite-legacy-file-deletion");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("state.sqlite");
    std::fs::write(&db, b"db").unwrap();
    for suffix in SQLITE_SIBLING_SUFFIXES {
        std::fs::write(dir.path().join(format!("state.sqlite{suffix}")), b"sibling").unwrap();
    }
    let lock = dir.path().join("state.sqlite.migrate.lock");
    std::fs::write(&lock, b"").unwrap();
    // Neither another database nor a backup sharing the prefix is a sibling.
    let unrelated = [
        dir.path().join("other.sqlite"),
        dir.path().join("state.sqlite.bak"),
    ];
    for path in &unrelated {
        std::fs::write(path, b"other").unwrap();
    }

    let evidence = LegacyEvidence::LegacyTrackingTable("_sqlx_migrations".into());
    delete_legacy_sqlite_database(&db, &evidence).expect("delete");
    let remaining: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    log.record(format!("remaining: {remaining:?}"));
    assert!(!db.exists());
    for suffix in SQLITE_SIBLING_SUFFIXES {
        assert!(!dir.path().join(format!("state.sqlite{suffix}")).exists());
    }
    assert!(lock.exists(), "the lock sibling is never deleted");
    for path in &unrelated {
        assert!(path.exists(), "{} must be left alone", path.display());
    }

    // Missing siblings are not an error; a path without a file name is.
    delete_legacy_sqlite_database(&db, &evidence).expect("idempotent");
    let error = delete_legacy_sqlite_database(Path::new("/"), &evidence).unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error}");
}

// ---------------------------------------------------------------------------
// PostgreSQL
// ---------------------------------------------------------------------------

/// Admin connect options from `DATABASE_URL`. A missing variable fails the
/// test: a vacuous pass would hide a broken PostgreSQL path.
fn postgres_admin() -> PgConnectOptions {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    );
    PgConnectOptions::from_str(&url).expect("parse DATABASE_URL")
}

struct PostgresDatabase {
    admin: PgConnectOptions,
    name: String,
}

impl PostgresDatabase {
    async fn create(prefix: &str) -> Self {
        let admin = postgres_admin();
        let name = format!("{prefix}_{}", uuid::Uuid::new_v4().simple());
        let mut connection = admin.connect().await.expect("connect admin");
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&mut connection)
            .await
            .expect("create database");
        connection.close().await.expect("close admin");
        Self { admin, name }
    }

    fn options(&self) -> PgConnectOptions {
        self.admin.clone().database(&self.name)
    }

    async fn connect(&self) -> PgConnection {
        self.options().connect().await.expect("connect test database")
    }

    async fn drop(self) {
        let mut connection = self.admin.connect().await.expect("connect admin");
        sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.name))
            .execute(&mut connection)
            .await
            .expect("drop database");
        connection.close().await.expect("close admin");
    }
}

async fn postgres_tables(connection: &mut PgConnection) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = current_schema() AND c.relkind IN ('r', 'p') ORDER BY 1",
    )
    .fetch_all(connection)
    .await
    .expect("list tables")
}

async fn postgres_history(connection: &mut PgConnection, table: &str) -> Vec<(i64, Vec<u8>)> {
    sqlx::query_as(&format!(
        "SELECT version, checksum FROM {table} ORDER BY version"
    ))
    .fetch_all(connection)
    .await
    .expect("read history")
}

#[tokio::test]
async fn postgres_records_in_the_configured_tracking_table_and_is_idempotent() {
    let mut log = TestLog::new("postgres-custom-tracking-table");
    let database = PostgresDatabase::create("dbmig").await;
    log.record(format!("created {}", database.name));
    let outcome = futures_catch(std::panic::AssertUnwindSafe(async {
        let mut connection = database.connect().await;
        let set = billing_migrator();
        assert_eq!(
            postgres_schema_generation(&mut connection, &BILLING).await.unwrap(),
            SchemaGeneration::Empty
        );
        run_postgres_migrations(&mut connection, &set, &BILLING)
            .await
            .expect("first run");
        let tables = postgres_tables(&mut connection).await;
        log.record(format!("tables after first run: {tables:?}"));
        assert_eq!(
            tables,
            vec!["billing_schema_migrations", "customers", "subscriptions"]
        );
        let expected: Vec<(i64, Vec<u8>)> =
            set.iter().map(|m| (m.version, checksum(&m.sql).to_vec())).collect();
        assert_eq!(
            postgres_history(&mut connection, "billing_schema_migrations").await,
            expected
        );
        assert_eq!(
            postgres_schema_generation(&mut connection, &BILLING).await.unwrap(),
            SchemaGeneration::Current
        );
        run_postgres_migrations(&mut connection, &set, &BILLING)
            .await
            .expect("second run");
        assert_eq!(
            postgres_history(&mut connection, "billing_schema_migrations").await,
            expected
        );

        // The product consumer on the same database keeps its own history.
        run_postgres_migrations(&mut connection, &product_migrator(), &PRODUCT)
            .await
            .expect("product on the same database");
        assert_eq!(
            postgres_history(&mut connection, DEFAULT_TRACKING_TABLE).await.len(),
            1
        );
        run_postgres_migrations(&mut connection, &set, &BILLING)
            .await
            .expect("billing again");

        // Recording billing in the product's table is refused as an unknown
        // version on the next open — the reason shared databases need
        // distinct tracking tables.
        let error = run_postgres_migrations(
            &mut connection,
            &set,
            &BILLING.with_tracking_table(DEFAULT_TRACKING_TABLE),
        )
        .await
        .unwrap_err();
        log.record(format!("shared tracking table refused: {error}"));
        assert!(
            error.to_string().contains("missing in the resolved migrations"),
            "{error}"
        );
        connection.close().await.expect("close");
    }))
    .await;
    database.drop().await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[tokio::test]
async fn postgres_recreates_a_legacy_database_marked_by_a_configured_legacy_table() {
    let mut log = TestLog::new("postgres-legacy-recreation");
    let database = PostgresDatabase::create("dbmiglegacy").await;
    log.record(format!("created {}", database.name));
    let outcome = futures_catch(std::panic::AssertUnwindSafe(async {
        let custom =
            BILLING.with_legacy_tracking_tables(&["_sqlx_migrations", "old_billing_migrations"]);
        {
            let mut connection = database.connect().await;
            connection
                .execute(
                    "CREATE TABLE old_billing_migrations (version BIGINT PRIMARY KEY); \
                     CREATE TABLE customers (id TEXT PRIMARY KEY); \
                     CREATE TABLE legacy_only_marker (id INTEGER PRIMARY KEY);",
                )
                .await
                .unwrap();
            // Not legacy for the default configuration: the table is foreign.
            assert_eq!(
                postgres_schema_generation(&mut connection, &BILLING).await.unwrap(),
                SchemaGeneration::Empty
            );
            assert_eq!(
                postgres_schema_generation(&mut connection, &custom).await.unwrap(),
                SchemaGeneration::Legacy(LegacyEvidence::LegacyTrackingTable(
                    "old_billing_migrations".into()
                ))
            );
            let error = run_postgres_migrations(&mut connection, &billing_migrator(), &custom)
                .await
                .unwrap_err();
            assert!(matches!(error, Error::Legacy(_)), "{error}");
            connection.close().await.unwrap();
        }
        // No connection open on the target: recreate it.
        let recreated = recreate_legacy_postgres_database(&database.options(), &custom)
            .await
            .expect("recreate");
        assert_eq!(
            recreated,
            Some(LegacyEvidence::LegacyTrackingTable(
                "old_billing_migrations".into()
            ))
        );
        let mut connection = database.connect().await;
        let tables = postgres_tables(&mut connection).await;
        log.record(format!("tables after recreation: {tables:?}"));
        assert!(tables.is_empty(), "{tables:?}");
        run_postgres_migrations(&mut connection, &billing_migrator(), &custom)
            .await
            .expect("migrate recreated database");
        assert_eq!(
            postgres_schema_generation(&mut connection, &custom).await.unwrap(),
            SchemaGeneration::Current
        );
        connection.close().await.unwrap();
        // A current database is never recreated.
        assert_eq!(
            recreate_legacy_postgres_database(&database.options(), &custom).await.unwrap(),
            None
        );
    }))
    .await;
    database.drop().await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// Run a future and capture a panic so the test database can be dropped
/// before the panic is propagated.
async fn futures_catch<F: std::future::Future<Output = ()>>(
    future: std::panic::AssertUnwindSafe<F>,
) -> Result<(), Box<dyn std::any::Any + Send>> {
    use std::pin::pin;
    use std::task::{Context, Poll};

    let mut future = pin!(future.0);
    std::future::poll_fn(|cx: &mut Context<'_>| {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| future.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(())) => Poll::Ready(Ok(())),
            Err(panic) => Poll::Ready(Err(panic)),
        }
    })
    .await
}
