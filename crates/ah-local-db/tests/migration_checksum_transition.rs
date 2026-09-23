// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The normalized-SQL checksum at runtime (`docs/Database-Migrations.md`).
//!
//! * A database whose genesis row was recorded by the 2026-09-21 runner
//!   (SQLx's raw-byte SHA-384) opens, has the row rewritten to the normalized
//!   checksum once, and is never recreated.
//! * A database recorded from a genesis file with *different comments* opens
//!   (comment edits are allowed), while one recorded from a genesis with
//!   different statements is refused as modified — and is left untouched.
//! * Any other recorded checksum is refused as modified.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::connection::{Database, PoolConfig, PostgresConfig};
use ah_local_db::migrations::{
    GENESIS_VERSION, MIGRATION_CHECKSUM_LEN, POSTGRES_MIGRATOR, SCHEMA_MIGRATIONS_TABLE,
    SQLITE_MIGRATOR, migration_checksum, run_postgres_migrations, run_sqlite_migrations,
};
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::postgres::PgConnectOptions;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, PgConnection, SqliteConnection};
use std::borrow::Cow;
use std::path::Path;
use std::str::FromStr;
use test_log::TestLog;

/// Raw-byte SHA-384 of the SQLite genesis up file as committed on 2026-09-21
/// (eba16fe9d5): what that day's runner recorded. Kept literally here so the
/// test keeps proving the transition after any later comment edit to the file.
const SQLITE_GENESIS_RAW_2026_09_21: &str = "0ccf36d4e64963195e0e7dbc47794f4354276a6d74465de14d7be260a140ff49a3a4367bdf2da8db0c4bf9f35cacdc9e";
/// Same for the PostgreSQL genesis up file.
const POSTGRES_GENESIS_RAW_2026_09_21: &str = "9801d5e95123763554538ec792d6b29527a5ea47a503ded45dfab7d33cff0535d16a09bc2913ef8d5928c2daf7a8f3a9";

fn genesis_up(migrator: &Migrator) -> &Migration {
    migrator
        .iter()
        .find(|m| m.version == GENESIS_VERSION && m.migration_type.is_up_migration())
        .expect("embedded genesis up migration")
}

/// A migrator whose only migration is genesis with `sql` in place of the
/// embedded text: how a database created from a differently-commented (or
/// differently-worded) genesis file looks.
fn genesis_variant(source: &Migrator, sql: String) -> Migrator {
    let genesis = genesis_up(source);
    Migrator {
        migrations: Cow::Owned(vec![Migration::new(
            genesis.version,
            Cow::Owned(genesis.description.to_string()),
            MigrationType::ReversibleUp,
            Cow::Owned(sql),
            false,
        )]),
        ..Migrator::DEFAULT
    }
}

fn commented_variant(source: &Migrator) -> String {
    format!(
        "/* reworded header: the statements below are untouched */\n{}\n-- trailing note\n",
        genesis_up(source).sql.replace("--", "-- (edited) ")
    )
}

fn meat_variant(source: &Migrator) -> String {
    format!(
        "{}\nCREATE TABLE extra_meat (id TEXT PRIMARY KEY);\n",
        genesis_up(source).sql
    )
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

async fn sqlite_recorded_checksum(path: &Path) -> Vec<u8> {
    let mut connection = sqlite_connect(path).await;
    let checksum: Vec<u8> = sqlx::query_scalar(&format!(
        "SELECT checksum FROM {SCHEMA_MIGRATIONS_TABLE} WHERE version = ?"
    ))
    .bind(GENESIS_VERSION)
    .fetch_one(&mut connection)
    .await
    .expect("genesis row");
    connection.close().await.expect("close");
    checksum
}

async fn sqlite_set_recorded_checksum(path: &Path, checksum: &[u8]) {
    let mut connection = sqlite_connect(path).await;
    let updated = sqlx::query(&format!(
        "UPDATE {SCHEMA_MIGRATIONS_TABLE} SET checksum = ? WHERE version = ?"
    ))
    .bind(checksum)
    .bind(GENESIS_VERSION)
    .execute(&mut connection)
    .await
    .expect("rewrite checksum")
    .rows_affected();
    assert_eq!(updated, 1);
    connection.close().await.expect("close");
}

async fn sqlite_seed_and_close(path: &Path) {
    let database = Database::open_sqlite_path(path, &PoolConfig::default()).await.unwrap();
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ('org-keep', 'Keep', 'keep')")
        .execute(database.pool())
        .await
        .expect("seed row");
    database.close().await;
}

async fn sqlite_assert_seed_survives(path: &Path) {
    let database = Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("database must open");
    let name: String = sqlx::query_scalar("SELECT name FROM orgs WHERE id = 'org-keep'")
        .fetch_one(database.pool())
        .await
        .expect("seed row must survive");
    assert_eq!(name, "Keep");
    database.close().await;
}

#[tokio::test]
async fn sqlite_raw_byte_genesis_checksum_is_upgraded_once_and_the_database_kept() {
    let mut log = TestLog::new("sqlite-raw-checksum-transition");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    sqlite_seed_and_close(&path).await;
    let normalized = migration_checksum(&genesis_up(&SQLITE_MIGRATOR).sql).to_vec();
    assert_eq!(sqlite_recorded_checksum(&path).await, normalized);

    for (label, raw) in [
        (
            "raw bytes of the embedded file",
            genesis_up(&SQLITE_MIGRATOR).checksum.to_vec(),
        ),
        (
            "raw bytes of the 2026-09-21 file",
            hex::decode(SQLITE_GENESIS_RAW_2026_09_21).unwrap(),
        ),
    ] {
        assert_eq!(raw.len(), MIGRATION_CHECKSUM_LEN);
        assert_ne!(raw, normalized, "{label}: the two forms must differ");
        sqlite_set_recorded_checksum(&path, &raw).await;
        log.record(format!("{label}: recorded {}", hex::encode(&raw)));

        sqlite_assert_seed_survives(&path).await;
        let after = sqlite_recorded_checksum(&path).await;
        log.record(format!("{label}: rewritten to {}", hex::encode(&after)));
        assert_eq!(
            after, normalized,
            "{label}: row must be rewritten to the normalized checksum"
        );

        // Idempotent: a second open finds nothing to rewrite and keeps it.
        sqlite_assert_seed_survives(&path).await;
        assert_eq!(sqlite_recorded_checksum(&path).await, normalized);
    }
}

#[tokio::test]
async fn sqlite_unknown_recorded_checksum_is_refused_and_the_database_untouched() {
    let mut log = TestLog::new("sqlite-unknown-checksum-refused");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    sqlite_seed_and_close(&path).await;
    let mut bogus = migration_checksum(&genesis_up(&SQLITE_MIGRATOR).sql).to_vec();
    bogus[0] ^= 0xff;
    sqlite_set_recorded_checksum(&path, &bogus).await;

    let error = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect_err("a foreign checksum must be refused")
        .to_string();
    log.record(&error);
    assert!(error.contains("has been modified"), "{error}");
    assert!(error.contains(&GENESIS_VERSION.to_string()), "{error}");
    // Refused means untouched: the row and the file are still there.
    assert_eq!(sqlite_recorded_checksum(&path).await, bogus);
    let mut connection = sqlite_connect(&path).await;
    let name: String = sqlx::query_scalar("SELECT name FROM orgs WHERE id = 'org-keep'")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(name, "Keep");
    connection.close().await.unwrap();
}

#[tokio::test]
async fn sqlite_database_created_from_a_recommented_genesis_opens_but_a_reworded_one_does_not() {
    let mut log = TestLog::new("sqlite-comment-vs-meat-at-runtime");
    let dir = tempfile::tempdir().expect("tempdir");

    // Comment-only variant of genesis: a database created from it must open
    // with the embedded genesis, i.e. a comment edit never bricks anything.
    let commented = dir.path().join("commented.sqlite");
    {
        let mut connection = sqlite_connect(&commented).await;
        let variant = genesis_variant(&SQLITE_MIGRATOR, commented_variant(&SQLITE_MIGRATOR));
        assert_ne!(
            genesis_up(&variant).checksum,
            genesis_up(&SQLITE_MIGRATOR).checksum,
            "raw bytes differ"
        );
        run_sqlite_migrations(&mut connection, &variant).await.expect("apply variant");
        connection.close().await.unwrap();
    }
    let recorded = sqlite_recorded_checksum(&commented).await;
    assert_eq!(
        recorded,
        migration_checksum(&genesis_up(&SQLITE_MIGRATOR).sql).to_vec(),
        "same normalized SQL, same recorded checksum"
    );
    let database = Database::open_sqlite_path(&commented, &PoolConfig::default())
        .await
        .expect("a database created from a re-commented genesis must open");
    database.close().await;
    log.record("re-commented genesis: opened");

    // Meat variant: refused as modified, and left alone.
    let reworded = dir.path().join("reworded.sqlite");
    {
        let mut connection = sqlite_connect(&reworded).await;
        let variant = genesis_variant(&SQLITE_MIGRATOR, meat_variant(&SQLITE_MIGRATOR));
        run_sqlite_migrations(&mut connection, &variant).await.expect("apply variant");
        connection.close().await.unwrap();
    }
    let error = Database::open_sqlite_path(&reworded, &PoolConfig::default())
        .await
        .expect_err("a database created from a differently-worded genesis must be refused")
        .to_string();
    log.record(&error);
    assert!(error.contains("has been modified"), "{error}");
    let mut connection = sqlite_connect(&reworded).await;
    let extra: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'extra_meat'",
    )
    .fetch_one(&mut connection)
    .await
    .unwrap();
    assert_eq!(extra, 1, "refused means untouched");
    connection.close().await.unwrap();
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

async fn postgres_recorded_checksum(target: &PgConnectOptions) -> Vec<u8> {
    let mut connection: PgConnection = target.connect().await.expect("connect");
    let checksum: Vec<u8> = sqlx::query_scalar(&format!(
        "SELECT checksum FROM {SCHEMA_MIGRATIONS_TABLE} WHERE version = $1"
    ))
    .bind(GENESIS_VERSION)
    .fetch_one(&mut connection)
    .await
    .expect("genesis row");
    connection.close().await.unwrap();
    checksum
}

async fn postgres_set_recorded_checksum(target: &PgConnectOptions, checksum: &[u8]) {
    let mut connection: PgConnection = target.connect().await.expect("connect");
    let updated = sqlx::query(&format!(
        "UPDATE {SCHEMA_MIGRATIONS_TABLE} SET checksum = $1 WHERE version = $2"
    ))
    .bind(checksum)
    .bind(GENESIS_VERSION)
    .execute(&mut connection)
    .await
    .expect("rewrite checksum")
    .rows_affected();
    assert_eq!(updated, 1);
    connection.close().await.unwrap();
}

async fn postgres_assert_seed_survives(url: &str) {
    let database = Database::open_postgres(url, &PostgresConfig::default())
        .await
        .expect("database must open");
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM orgs WHERE slug = 'keep'")
        .fetch_one(database.pool())
        .await
        .unwrap();
    assert_eq!(kept, 1, "seed row must survive");
    database.close().await;
}

#[tokio::test]
async fn postgres_raw_byte_genesis_checksum_is_upgraded_once_and_the_database_kept() {
    let mut log = TestLog::new("postgres-raw-checksum-transition");
    let admin = admin_options();
    let name = format!("transition_{}", uuid::Uuid::new_v4().simple());
    create_database(&admin, &name).await;
    let target = admin.clone().database(&name);
    let url = target.to_url_lossy().to_string();
    let cleanup_admin = admin.clone();
    let cleanup_name = name.clone();
    let outcome = async move {
        let database = Database::open_postgres(&url, &PostgresConfig::default()).await.unwrap();
        sqlx::query("INSERT INTO orgs (id, name, slug) VALUES (gen_random_uuid(), 'Keep', 'keep')")
            .execute(database.pool())
            .await
            .unwrap();
        database.close().await;
        let normalized = migration_checksum(&genesis_up(&POSTGRES_MIGRATOR).sql).to_vec();
        assert_eq!(postgres_recorded_checksum(&target).await, normalized);

        for (label, raw) in [
            (
                "raw bytes of the embedded file",
                genesis_up(&POSTGRES_MIGRATOR).checksum.to_vec(),
            ),
            (
                "raw bytes of the 2026-09-21 file",
                hex::decode(POSTGRES_GENESIS_RAW_2026_09_21).unwrap(),
            ),
        ] {
            assert_ne!(raw, normalized, "{label}: the two forms must differ");
            postgres_set_recorded_checksum(&target, &raw).await;
            log.record(format!("{label}: recorded {}", hex::encode(&raw)));
            postgres_assert_seed_survives(&url).await;
            let after = postgres_recorded_checksum(&target).await;
            log.record(format!("{label}: rewritten to {}", hex::encode(&after)));
            assert_eq!(after, normalized, "{label}: row must be rewritten");
            postgres_assert_seed_survives(&url).await;
            assert_eq!(postgres_recorded_checksum(&target).await, normalized);
        }

        // A foreign checksum is refused, and the database is left untouched.
        let mut bogus = normalized.clone();
        bogus[0] ^= 0xff;
        postgres_set_recorded_checksum(&target, &bogus).await;
        let error = Database::open_postgres(&url, &PostgresConfig::default())
            .await
            .expect_err("a foreign checksum must be refused")
            .to_string();
        log.record(&error);
        assert!(error.contains("has been modified"), "{error}");
        assert_eq!(postgres_recorded_checksum(&target).await, bogus);
        let mut connection: PgConnection = target.connect().await.unwrap();
        let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM orgs WHERE slug = 'keep'")
            .fetch_one(&mut connection)
            .await
            .unwrap();
        assert_eq!(kept, 1, "refused means untouched");
        connection.close().await.unwrap();
    };
    let result = tokio::spawn(outcome).await;
    drop_database(&cleanup_admin, &cleanup_name).await;
    result.expect("test body");
}

#[tokio::test]
async fn postgres_database_created_from_a_recommented_genesis_opens_but_a_reworded_one_does_not() {
    let mut log = TestLog::new("postgres-comment-vs-meat-at-runtime");
    let admin = admin_options();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let commented_name = format!("commented_{suffix}");
    let reworded_name = format!("reworded_{suffix}");
    create_database(&admin, &commented_name).await;
    create_database(&admin, &reworded_name).await;
    let commented = admin.clone().database(&commented_name);
    let reworded = admin.clone().database(&reworded_name);
    let cleanup_admin = admin.clone();
    let cleanup = [commented_name.clone(), reworded_name.clone()];
    let outcome = async move {
        {
            let mut connection: PgConnection = commented.connect().await.unwrap();
            let variant =
                genesis_variant(&POSTGRES_MIGRATOR, commented_variant(&POSTGRES_MIGRATOR));
            run_postgres_migrations(&mut connection, &variant).await.expect("apply variant");
            connection.close().await.unwrap();
        }
        assert_eq!(
            postgres_recorded_checksum(&commented).await,
            migration_checksum(&genesis_up(&POSTGRES_MIGRATOR).sql).to_vec()
        );
        let database = Database::open_postgres(
            commented.to_url_lossy().as_ref(),
            &PostgresConfig::default(),
        )
        .await
        .expect("a database created from a re-commented genesis must open");
        database.close().await;
        log.record("re-commented genesis: opened");

        {
            let mut connection: PgConnection = reworded.connect().await.unwrap();
            let variant = genesis_variant(&POSTGRES_MIGRATOR, meat_variant(&POSTGRES_MIGRATOR));
            run_postgres_migrations(&mut connection, &variant).await.expect("apply variant");
            connection.close().await.unwrap();
        }
        let error =
            Database::open_postgres(reworded.to_url_lossy().as_ref(), &PostgresConfig::default())
                .await
                .expect_err("a database created from a differently-worded genesis must be refused")
                .to_string();
        log.record(&error);
        assert!(error.contains("has been modified"), "{error}");
        let mut connection: PgConnection = reworded.connect().await.unwrap();
        let extra: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = current_schema() AND c.relname = 'extra_meat'",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap();
        assert_eq!(extra, 1, "refused means untouched");
        connection.close().await.unwrap();
    };
    let result = tokio::spawn(outcome).await;
    for name in &cleanup {
        drop_database(&cleanup_admin, name).await;
    }
    result.expect("test body");
}
