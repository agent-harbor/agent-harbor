// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Legacy-database detection and recreation (`docs/Database-Migrations.md`).
//!
//! A database migrated by the retired incremental chain is recognisable by
//! SQLx's `_sqlx_migrations` tracking table (or by product tables without any
//! tracking table). Opening one must delete/drop it and recreate it from the
//! genesis migration — loudly, but automatically — while a database created
//! from genesis (tracked by `ah_schema_migrations`) must never be touched.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::connection::{Database, PoolConfig, PostgresConfig};
use ah_local_db::migrations::{
    LEGACY_SQLX_MIGRATIONS_TABLE, SCHEMA_MIGRATIONS_TABLE, SQLITE_MIGRATOR,
    recreate_legacy_postgres_database,
};
use sqlx::postgres::PgConnectOptions;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, Executor};
use std::path::Path;
use std::str::FromStr;
use test_log::TestLog;

/// The shape of a database the retired chain left behind: SQLx's tracking
/// table with a few recorded versions, the product's first tables, and a
/// marker table that only a *preserved* database could still have.
const LEGACY_SQLITE_SPECIMEN: &str = r#"
CREATE TABLE _sqlx_migrations (
    version BIGINT PRIMARY KEY,
    description TEXT NOT NULL,
    installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    success BOOLEAN NOT NULL,
    checksum BLOB NOT NULL,
    execution_time BIGINT NOT NULL
);
INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
VALUES (20260208000001, 'initial schema', 1, x'00', 0),
       (20260919000001, 'backfill legacy session obligations', 1, x'01', 0);
CREATE TABLE tasks (id TEXT PRIMARY KEY, prompt TEXT NOT NULL);
CREATE TABLE sessions (id TEXT PRIMARY KEY, task_id TEXT REFERENCES tasks(id), status TEXT NOT NULL);
CREATE TABLE legacy_only_marker (id INTEGER PRIMARY KEY);
INSERT INTO tasks (id, prompt) VALUES ('legacy-task', 'old data');
"#;

const LEGACY_POSTGRES_SPECIMEN: &str = r#"
CREATE TABLE _sqlx_migrations (
    version BIGINT PRIMARY KEY,
    description TEXT NOT NULL,
    installed_on TIMESTAMPTZ NOT NULL DEFAULT now(),
    success BOOLEAN NOT NULL,
    checksum BYTEA NOT NULL,
    execution_time BIGINT NOT NULL
);
INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
VALUES (20260208000001, 'initial schema', TRUE, '\x00', 0),
       (20260919000001, 'backfill legacy session obligations', TRUE, '\x01', 0);
CREATE TABLE tasks (id TEXT PRIMARY KEY, prompt TEXT NOT NULL);
CREATE TABLE sessions (id TEXT PRIMARY KEY, task_id TEXT REFERENCES tasks(id), status TEXT NOT NULL);
CREATE TABLE legacy_only_marker (id INTEGER PRIMARY KEY);
INSERT INTO tasks (id, prompt) VALUES ('legacy-task', 'old data');
"#;

async fn sqlite_tables(path: &Path) -> Vec<String> {
    // Not `read_only`: a WAL database needs a writable `-shm` to be read at
    // all, and a legacy specimen left by a "crashed" writer has none.
    let mut connection =
        SqliteConnectOptions::new().filename(path).connect().await.expect("open sqlite");
    let tables =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .fetch_all(&mut connection)
            .await
            .expect("list tables");
    connection.close().await.expect("close");
    tables
}

/// Build a legacy SQLite specimen in WAL mode so `-wal`/`-shm` siblings exist,
/// exactly like the daemon databases the chain produced.
async fn write_legacy_sqlite_specimen(path: &Path) {
    let mut connection = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .connect()
        .await
        .expect("create legacy specimen");
    connection
        .execute(LEGACY_SQLITE_SPECIMEN)
        .await
        .expect("populate legacy specimen");
    let file_name = path.file_name().unwrap().to_str().unwrap();
    let siblings: Vec<_> = ["-wal", "-shm"]
        .iter()
        .map(|suffix| path.with_file_name(format!("{file_name}{suffix}")))
        .collect();
    assert!(
        siblings.iter().all(|sibling| sibling.exists()),
        "specimen must have -wal and -shm siblings while open: {siblings:?}"
    );
    // Do not close cleanly: a clean close checkpoints and removes the WAL.
    // Dropping without `close()` leaves the WAL/SHM behind like a crashed
    // process would. (The exact sibling set the deletion removes is covered
    // by the `delete_legacy_sqlite_database` test in
    // `crates/ah-db-migrations/tests/runner.rs`; SQLite itself rewrites
    // siblings on every open, so an integration test cannot observe them
    // reliably.)
    drop(connection);
}

#[cfg(unix)]
fn inode(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).expect("metadata").ino()
}

#[cfg(not(unix))]
fn inode(path: &Path) -> u64 {
    // Windows has no inode; fall back to the modification time in nanos.
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or_default()
}

#[tokio::test]
async fn legacy_sqlite_database_is_deleted_and_recreated_from_genesis() {
    let mut log = TestLog::new("legacy-sqlite-recreated");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    write_legacy_sqlite_specimen(&path).await;
    let before = sqlite_tables(&path).await;
    log.record(format!("legacy specimen tables: {before:?}"));
    assert!(before.iter().any(|table| table == LEGACY_SQLX_MIGRATIONS_TABLE));
    assert!(before.iter().any(|table| table == "legacy_only_marker"));
    let legacy_inode = inode(&path);

    let database = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("legacy database must be recreated and opened");

    // The current binary can use it: the genesis tables exist and the
    // default org seed row is present.
    let org_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM orgs")
        .fetch_one(database.pool())
        .await
        .unwrap();
    assert_eq!(org_count, 1, "genesis seed row must exist");
    database.close().await;

    let after = sqlite_tables(&path).await;
    log.record(format!(
        "recreated tables: {} (inode {legacy_inode} -> {})",
        after.len(),
        inode(&path)
    ));
    assert_ne!(
        inode(&path),
        legacy_inode,
        "the legacy file must have been deleted and a new file created in its place"
    );
    assert!(
        after.iter().any(|table| table == SCHEMA_MIGRATIONS_TABLE),
        "recreated database must be tracked by {SCHEMA_MIGRATIONS_TABLE}: {after:?}"
    );
    assert!(
        !after.iter().any(|table| table == LEGACY_SQLX_MIGRATIONS_TABLE),
        "the legacy tracking table must be gone: {after:?}"
    );
    assert!(
        !after.iter().any(|table| table == "legacy_only_marker"),
        "the old file's tables must be gone, i.e. the file was deleted, not migrated: {after:?}"
    );
    let recorded: Vec<i64> = {
        let mut connection = SqliteConnectOptions::new().filename(&path).connect().await.unwrap();
        let versions = sqlx::query_scalar(&format!(
            "SELECT version FROM {SCHEMA_MIGRATIONS_TABLE} ORDER BY version"
        ))
        .fetch_all(&mut connection)
        .await
        .unwrap();
        connection.close().await.unwrap();
        versions
    };
    assert_eq!(
        recorded,
        SQLITE_MIGRATOR
            .iter()
            .filter(|migration| migration.migration_type.is_up_migration())
            .map(|migration| migration.version)
            .collect::<Vec<i64>>(),
        "genesis and every later embedded migration must be recorded as applied"
    );
    log.record("legacy SQLite database was deleted and recreated from genesis");
}

#[tokio::test]
async fn legacy_sqlite_database_without_tracking_table_is_recreated() {
    let mut log = TestLog::new("legacy-sqlite-untracked-recreated");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    let mut connection = SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true)
        .connect()
        .await
        .unwrap();
    connection
        .execute(
            "CREATE TABLE tasks (id TEXT PRIMARY KEY); \
             CREATE TABLE sessions (id TEXT PRIMARY KEY); \
             CREATE TABLE legacy_only_marker (id INTEGER PRIMARY KEY);",
        )
        .await
        .unwrap();
    connection.close().await.unwrap();

    let database = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("untracked legacy database must be recreated");
    database.close().await;
    let after = sqlite_tables(&path).await;
    log.record(format!("recreated tables: {after:?}"));
    assert!(after.iter().any(|table| table == SCHEMA_MIGRATIONS_TABLE));
    assert!(!after.iter().any(|table| table == "legacy_only_marker"));
}

#[tokio::test]
async fn current_sqlite_database_is_never_recreated() {
    let mut log = TestLog::new("current-sqlite-preserved");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");

    let database = Database::open_sqlite_path(&path, &PoolConfig::default()).await.unwrap();
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ('org-keep', 'Keep', 'keep')")
        .execute(database.pool())
        .await
        .expect("write a row into the new database");
    database.close().await;

    // Reopen several times: the row (and therefore the file) must survive.
    for round in 0..3 {
        let database = Database::open_sqlite_path(&path, &PoolConfig::default()).await.unwrap();
        let name: String = sqlx::query_scalar("SELECT name FROM orgs WHERE id = 'org-keep'")
            .fetch_one(database.pool())
            .await
            .expect("row written before reopen must survive");
        assert_eq!(name, "Keep");
        database.close().await;
        log.record(format!("round {round}: row survived reopen"));
    }
    let tables = sqlite_tables(&path).await;
    assert!(tables.iter().any(|table| table == SCHEMA_MIGRATIONS_TABLE));
    assert!(!tables.iter().any(|table| table == LEGACY_SQLX_MIGRATIONS_TABLE));
}

#[tokio::test]
async fn sqlite_database_with_both_tracking_tables_is_refused() {
    let mut log = TestLog::new("sqlite-both-tracking-tables-refused");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    let database = Database::open_sqlite_path(&path, &PoolConfig::default()).await.unwrap();
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ('org-keep', 'Keep', 'keep')")
        .execute(database.pool())
        .await
        .unwrap();
    sqlx::query(&format!(
        "CREATE TABLE {LEGACY_SQLX_MIGRATIONS_TABLE} (version BIGINT PRIMARY KEY)"
    ))
    .execute(database.pool())
    .await
    .unwrap();
    database.close().await;

    let error = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect_err("a database with both tracking tables must be refused, never recreated")
        .to_string();
    log.record(&error);
    assert!(error.contains("both"), "{error}");
    // Refused means untouched: the row is still there.
    let mut connection = SqliteConnectOptions::new().filename(&path).connect().await.unwrap();
    let name: String = sqlx::query_scalar("SELECT name FROM orgs WHERE id = 'org-keep'")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(name, "Keep");
}

// ---------------------------------------------------------------------------
// PostgreSQL
// ---------------------------------------------------------------------------

fn admin_options() -> PgConnectOptions {
    let admin_url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    );
    PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL")
}

async fn create_database(admin: &PgConnectOptions, name: &str) {
    let mut connection = admin.connect().await.expect("connect admin");
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut connection)
        .await
        .unwrap();
    connection.close().await.unwrap();
}

async fn drop_database(admin: &PgConnectOptions, name: &str) {
    let mut connection = admin.connect().await.expect("connect admin");
    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(&mut connection)
        .await;
    connection.close().await.unwrap();
}

async fn postgres_tables(options: &PgConnectOptions) -> Vec<String> {
    let mut connection = options.connect().await.expect("connect");
    let tables = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = current_schema() AND c.relkind = 'r' ORDER BY 1",
    )
    .fetch_all(&mut connection)
    .await
    .unwrap();
    connection.close().await.unwrap();
    tables
}

async fn seed_legacy_postgres(options: &PgConnectOptions) {
    let mut connection = options.connect().await.expect("connect specimen");
    connection
        .execute(LEGACY_POSTGRES_SPECIMEN)
        .await
        .expect("seed legacy specimen");
    connection.close().await.unwrap();
}

#[tokio::test]
async fn legacy_postgres_database_is_dropped_and_recreated_from_genesis() {
    let mut log = TestLog::new("legacy-postgres-recreated");
    let admin = admin_options();
    let name = format!("legacy_{}", uuid::Uuid::new_v4().simple());
    create_database(&admin, &name).await;
    let target = admin.clone().database(&name);
    seed_legacy_postgres(&target).await;
    let before = postgres_tables(&target).await;
    log.record(format!("legacy specimen tables: {before:?}"));
    assert!(before.iter().any(|table| table == LEGACY_SQLX_MIGRATIONS_TABLE));

    let url = target.to_url_lossy().to_string();
    let cleanup_admin = admin.clone();
    let cleanup_name = name.clone();
    let outcome = async move {
        let database = Database::open_postgres(&url, &PostgresConfig::default())
            .await
            .expect("legacy PostgreSQL database must be dropped, recreated and migrated");
        let org_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM orgs")
            .fetch_one(database.pool())
            .await
            .unwrap();
        assert_eq!(org_count, 1, "genesis seed row must exist");
        database.close().await;

        let after = postgres_tables(&target).await;
        log.record(format!("recreated tables: {}", after.len()));
        assert!(
            after.iter().any(|table| table == SCHEMA_MIGRATIONS_TABLE),
            "{after:?}"
        );
        assert!(
            !after.iter().any(|table| table == LEGACY_SQLX_MIGRATIONS_TABLE),
            "{after:?}"
        );
        assert!(
            !after.iter().any(|table| table == "legacy_only_marker"),
            "the database must have been dropped, not migrated in place: {after:?}"
        );

        // Opening again is a no-op: the recreated database is current.
        let database = Database::open_postgres(&url, &PostgresConfig::default()).await.unwrap();
        sqlx::query("INSERT INTO orgs (id, name, slug) VALUES (gen_random_uuid(), 'Keep', 'keep')")
            .execute(database.pool())
            .await
            .unwrap();
        database.close().await;
        let database = Database::open_postgres(&url, &PostgresConfig::default()).await.unwrap();
        let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM orgs WHERE slug = 'keep'")
            .fetch_one(database.pool())
            .await
            .unwrap();
        assert_eq!(kept, 1, "a current database must never be recreated");
        database.close().await;
        log.record("legacy PostgreSQL database dropped, recreated, and then preserved");
    };
    let result = tokio::spawn(outcome).await;
    drop_database(&cleanup_admin, &cleanup_name).await;
    result.expect("test body");
}

#[tokio::test]
async fn current_postgres_database_is_never_recreated_by_open() {
    let mut log = TestLog::new("current-postgres-preserved");
    let admin = admin_options();
    let name = format!("current_{}", uuid::Uuid::new_v4().simple());
    create_database(&admin, &name).await;
    let target = admin.clone().database(&name);
    let url = target.to_url_lossy().to_string();
    let cleanup_admin = admin.clone();
    let cleanup_name = name.clone();
    let outcome = async move {
        let database = Database::open(&url, &PoolConfig::default()).await.unwrap();
        sqlx::query("INSERT INTO orgs (id, name, slug) VALUES (gen_random_uuid(), 'Keep', 'keep')")
            .execute(database.pool())
            .await
            .unwrap();
        database.close().await;
        for round in 0..2 {
            let database = Database::open(&url, &PoolConfig::default()).await.unwrap();
            let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM orgs WHERE slug = 'keep'")
                .fetch_one(database.pool())
                .await
                .unwrap();
            assert_eq!(kept, 1, "round {round}: row must survive reopen");
            database.close().await;
        }
        assert_eq!(
            recreate_legacy_postgres_database(&target).await.unwrap(),
            None,
            "the recreation helper must leave a current database alone"
        );
        log.record("current PostgreSQL database preserved across reopen");
    };
    let result = tokio::spawn(outcome).await;
    drop_database(&cleanup_admin, &cleanup_name).await;
    result.expect("test body");
}

#[tokio::test]
async fn legacy_postgres_database_without_drop_privilege_fails_with_the_exact_sql() {
    let mut log = TestLog::new("legacy-postgres-privilege-error");
    let admin = admin_options();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("legacy_np_{suffix}");
    let role = format!("legacy_np_role_{suffix}");
    create_database(&admin, &name).await;
    let target = admin.clone().database(&name);
    seed_legacy_postgres(&target).await;
    {
        let mut connection = admin.connect().await.unwrap();
        sqlx::query(&format!(
            "CREATE ROLE {role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD 'pw'"
        ))
        .execute(&mut connection)
        .await
        .unwrap();
        connection.close().await.unwrap();
    }
    let restricted = target.clone().username(&role).password("pw");
    let cleanup_admin = admin.clone();
    let cleanup_name = name.clone();
    let cleanup_role = role.clone();
    let outcome = async move {
        let error = recreate_legacy_postgres_database(&restricted)
            .await
            .expect_err("a role that may not drop the database must fail, not silently continue")
            .to_string();
        log.record(&error);
        assert!(error.contains("legacy database"), "{error}");
        assert!(
            error.contains(&format!("DROP DATABASE \"{name}\" WITH (FORCE);")),
            "error must print the exact DROP statement: {error}"
        );
        assert!(
            error.contains(&format!("CREATE DATABASE \"{name}\" WITH OWNER")),
            "error must print the exact CREATE statement: {error}"
        );
        assert!(
            error.contains("pg_terminate_backend"),
            "error must print the session-termination statement: {error}"
        );
        // And the database is untouched.
        let tables = postgres_tables(&target).await;
        assert!(
            tables.iter().any(|table| table == "legacy_only_marker"),
            "{tables:?}"
        );

        // The same failure surfaces through the open path.
        let open_error = Database::open_postgres(
            restricted.to_url_lossy().as_ref(),
            &PostgresConfig::default(),
        )
        .await
        .expect_err("open must fail the same way")
        .to_string();
        assert!(open_error.contains("DROP DATABASE"), "{open_error}");
    };
    let result = tokio::spawn(outcome).await;
    drop_database(&cleanup_admin, &cleanup_name).await;
    {
        let mut connection = cleanup_admin.connect().await.unwrap();
        let _ = sqlx::query(&format!("DROP ROLE IF EXISTS {cleanup_role}"))
            .execute(&mut connection)
            .await;
        connection.close().await.unwrap();
    }
    result.expect("test body");
}

#[tokio::test]
async fn postgres_database_with_both_tracking_tables_is_refused() {
    let mut log = TestLog::new("postgres-both-tracking-tables-refused");
    let admin = admin_options();
    let name = format!("both_{}", uuid::Uuid::new_v4().simple());
    create_database(&admin, &name).await;
    let target = admin.clone().database(&name);
    let url = target.to_url_lossy().to_string();
    let cleanup_admin = admin.clone();
    let cleanup_name = name.clone();
    let outcome = async move {
        let database = Database::open(&url, &PoolConfig::default()).await.unwrap();
        sqlx::query(&format!(
            "CREATE TABLE {LEGACY_SQLX_MIGRATIONS_TABLE} (version BIGINT PRIMARY KEY)"
        ))
        .execute(database.pool())
        .await
        .unwrap();
        database.close().await;
        let error = Database::open(&url, &PoolConfig::default())
            .await
            .expect_err("both tracking tables must be refused")
            .to_string();
        log.record(&error);
        assert!(error.contains("both"), "{error}");
        let tables = postgres_tables(&target).await;
        assert!(
            tables.iter().any(|table| table == "orgs"),
            "refused means untouched: {tables:?}"
        );
    };
    let result = tokio::spawn(outcome).await;
    drop_database(&cleanup_admin, &cleanup_name).await;
    result.expect("test body");
}
