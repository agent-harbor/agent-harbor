// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one tolerated out-of-order migration (`BACK_DATED_ALLOWANCE`, operator
//! decision of 2026-11-13, b963761df1e).
//!
//! `20261107000500_spend_ledger` reached `agents` after
//! `20261111000100_recording_summaries` was already released, so a database
//! that applied the latter first must still be able to gain the spend tables
//! on an in-place upgrade. These tests run the production runner
//! (`MIGRATION_CONFIG`, with its allowance) against real SQLite files and real
//! PostgreSQL databases; no mock stands in for either backend.
//!
//! The databases are built by running the real migrators over the same
//! embedded files with one version filtered out, which is how a database
//! really reaches that state: the migration was not in the build that
//! applied the others.
//!
//! PostgreSQL needs `DATABASE_URL` (see `scripts/with-ephemeral-postgres.sh`).
//! Like `migration_policy.rs`, the test refuses to pass without it.

use ah_local_db::migrations::{
    BACK_DATED_ALLOWANCE, POSTGRES_MIGRATOR, SCHEMA_MIGRATIONS_TABLE, SQLITE_MIGRATOR,
    run_postgres_migrations, run_sqlite_migrations,
};
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{ConnectOptions, Connection};
use std::borrow::Cow;
use std::str::FromStr;

/// The allowed out-of-order migration: the spend ledger.
const SPEND_LEDGER: i64 = 20261107000500;
/// The migration it sorts below on agents.
const RECORDING_SUMMARIES: i64 = 20261111000100;
/// A different back-dated migration, which must still be refused: the
/// telemetry badge migration, numbered below the spend ledger.
const TELEMETRY_BADGE_ORGS: i64 = 20261107000400;
const SPEND_TABLES: [&str; 3] = [
    "spend_ledger_entries",
    "spend_window_rollups",
    "spend_budget_overrides",
];

/// The real migrator of a backend with the migration `version` removed, which
/// is how a build that predates that migration sees the embedded files.
fn without(migrator: &Migrator, version: i64) -> Migrator {
    let migrations: Vec<_> = migrator
        .iter()
        .filter(|migration| migration.version != version)
        .cloned()
        .collect();
    assert!(
        migrations.len() < migrator.iter().count(),
        "version {version} is not in the embedded set"
    );
    Migrator {
        migrations: Cow::Owned(migrations),
        ..Migrator::DEFAULT
    }
}

/// The migrations that change the spend tables after the spend ledger
/// created them. A build old enough to lack the spend ledger lacks these
/// too: each was written after the ledger reached `agents`.
const SPEND_LEDGER_DEPENDENTS: [i64; 1] = [
    // `20261120000500_spend_budget_override_approvals` (Spend-Circuit-Breakers
    // M5 round D) adds `spend_budget_overrides.approval_id`.
    20261120000500,
];

/// The migrations of a build that predates the spend ledger's landing, as
/// a database applied them: every embedded migration but the spend ledger,
/// the migrations that build on it, and every migration numbered after the
/// newest of those.
///
/// The last group matters as soon as a migration is added after the
/// dependents: a build that lacked the spend ledger was cut before the
/// dependents were written, so it lacked every later migration too. Leaving
/// one in would apply it to the "older" database, and the upgrade would then
/// see the dependent as back-dated, which no real database can be (the
/// runner allows only the spend ledger out of order).
fn older_build(migrator: &Migrator) -> Migrator {
    let newest_dependent = SPEND_LEDGER_DEPENDENTS
        .iter()
        .copied()
        .max()
        .expect("the spend ledger has a dependent");
    let without_ledger = SPEND_LEDGER_DEPENDENTS
        .iter()
        .fold(without(migrator, SPEND_LEDGER), |older, version| {
            without(&older, *version)
        });
    let migrations: Vec<_> = without_ledger
        .iter()
        .filter(|migration| migration.version < newest_dependent)
        .cloned()
        .collect();
    Migrator {
        migrations: Cow::Owned(migrations),
        ..Migrator::DEFAULT
    }
}

fn assert_allowance_is_the_spend_ledger_only() {
    assert_eq!(BACK_DATED_ALLOWANCE, &[SPEND_LEDGER]);
}

// ---------------------------------------------------------------- SQLite

async fn open_sqlite(path: &std::path::Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .connect()
        .await
        .expect("open sqlite")
}

async fn sqlite_table_exists(connection: &mut SqliteConnection, table: &str) -> bool {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
    )
    .bind(table)
    .fetch_one(&mut *connection)
    .await
    .expect("query sqlite_master")
        == 1
}

async fn sqlite_recorded_versions(connection: &mut SqliteConnection) -> Vec<i64> {
    sqlx::query_scalar::<_, i64>(&format!(
        "SELECT version FROM {SCHEMA_MIGRATIONS_TABLE} ORDER BY version"
    ))
    .fetch_all(&mut *connection)
    .await
    .expect("read the tracking table")
}

/// `(installed_on, checksum)` of one tracking row, to show it was not rewritten.
async fn sqlite_tracking_row(connection: &mut SqliteConnection, version: i64) -> (String, Vec<u8>) {
    sqlx::query_as::<_, (String, Vec<u8>)>(&format!(
        "SELECT CAST(installed_on AS TEXT), checksum FROM {SCHEMA_MIGRATIONS_TABLE} WHERE version = ?"
    ))
    .bind(version)
    .fetch_one(&mut *connection)
    .await
    .expect("read the tracking row")
}

#[tokio::test]
async fn sqlite_database_at_recording_summaries_gains_the_spend_tables_on_upgrade() {
    assert_allowance_is_the_spend_ledger_only();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut connection = open_sqlite(&dir.path().join("daemon.sqlite")).await;

    // The database as an older build left it: everything but the spend ledger
    // (and what builds on it).
    run_sqlite_migrations(&mut connection, &older_build(&SQLITE_MIGRATOR))
        .await
        .expect("apply the migrations of the older build");
    assert!(
        sqlite_recorded_versions(&mut connection).await.contains(&RECORDING_SUMMARIES),
        "the database is at recording_summaries"
    );
    for table in SPEND_TABLES {
        assert!(
            !sqlite_table_exists(&mut connection, table).await,
            "{table} exists before"
        );
    }

    // The in-place upgrade the bug broke: it must apply the spend ledger.
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("an in-place upgrade applies the allowed back-dated spend ledger");
    for table in SPEND_TABLES {
        assert!(
            sqlite_table_exists(&mut connection, table).await,
            "{table} missing after"
        );
    }
    assert!(
        sqlite_recorded_versions(&mut connection).await.contains(&SPEND_LEDGER),
        "the spend ledger is recorded"
    );
    let versions = sqlite_recorded_versions(&mut connection).await;
    for dependent in SPEND_LEDGER_DEPENDENTS {
        assert!(
            versions.contains(&dependent),
            "{dependent} is applied after the ledger"
        );
    }
}

#[tokio::test]
async fn sqlite_database_with_the_spend_ledger_recorded_is_left_unchanged() {
    assert_allowance_is_the_spend_ledger_only();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut connection = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("apply every migration");
    let before = sqlite_tracking_row(&mut connection, SPEND_LEDGER).await;
    let versions_before = sqlite_recorded_versions(&mut connection).await;

    // Opening it again: nothing is pending, nothing is re-applied, no error.
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("a database that already recorded the spend ledger opens");

    assert_eq!(
        sqlite_tracking_row(&mut connection, SPEND_LEDGER).await,
        before
    );
    assert_eq!(
        sqlite_recorded_versions(&mut connection).await,
        versions_before
    );
    for table in SPEND_TABLES {
        assert!(
            sqlite_table_exists(&mut connection, table).await,
            "{table} still present"
        );
    }
}

#[tokio::test]
async fn sqlite_other_back_dated_migrations_are_still_refused() {
    assert_allowance_is_the_spend_ledger_only();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut connection = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    // Everything but the telemetry badge migration: it is pending below the
    // spend ledger and the recording summaries, which are applied.
    run_sqlite_migrations(
        &mut connection,
        &without(&SQLITE_MIGRATOR, TELEMETRY_BADGE_ORGS),
    )
    .await
    .expect("apply the other migrations");

    let error = run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect_err("a back-dated migration outside the allowance is refused");
    let message = error.to_string();
    assert!(
        message.contains(&format!("migration {TELEMETRY_BADGE_ORGS} is back-dated")),
        "{message}"
    );
    assert!(
        !sqlite_recorded_versions(&mut connection).await.contains(&TELEMETRY_BADGE_ORGS),
        "a refused migration leaves no tracking row"
    );
}

// ------------------------------------------------------------ PostgreSQL

fn admin_options() -> PgConnectOptions {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    );
    PgConnectOptions::from_str(&url).expect("parse DATABASE_URL")
}

/// Creates an empty database for one test and returns a connection to it.
/// Dropped by [`drop_database`].
async fn fresh_postgres_database(name: &str) -> (PgConnectOptions, String, PgConnection) {
    let admin = admin_options();
    let database = format!("back_dated_{name}_{}", uuid::Uuid::new_v4().simple());
    let mut admin_connection = admin.clone().connect().await.expect("connect admin");
    sqlx::query(&format!("CREATE DATABASE {database}"))
        .execute(&mut admin_connection)
        .await
        .expect("create database");
    let connection = admin
        .clone()
        .database(&database)
        .connect()
        .await
        .expect("connect to the test database");
    (admin, database, connection)
}

async fn drop_database(admin: &PgConnectOptions, database: &str, connection: PgConnection) {
    connection.close().await.expect("close");
    let mut admin_connection = admin.clone().connect().await.expect("connect admin");
    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&mut admin_connection)
        .await
        .expect("drop database");
}

async fn postgres_table_exists(connection: &mut PgConnection, table: &str) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_name = $1)",
    )
    .bind(table)
    .fetch_one(&mut *connection)
    .await
    .expect("query information_schema.tables")
}

async fn postgres_recorded_versions(connection: &mut PgConnection) -> Vec<i64> {
    sqlx::query_scalar::<_, i64>(&format!(
        "SELECT version FROM {SCHEMA_MIGRATIONS_TABLE} ORDER BY version"
    ))
    .fetch_all(&mut *connection)
    .await
    .expect("read the tracking table")
}

async fn postgres_tracking_row(connection: &mut PgConnection, version: i64) -> (String, Vec<u8>) {
    sqlx::query_as::<_, (String, Vec<u8>)>(&format!(
        "SELECT installed_on::text, checksum FROM {SCHEMA_MIGRATIONS_TABLE} WHERE version = $1"
    ))
    .bind(version)
    .fetch_one(&mut *connection)
    .await
    .expect("read the tracking row")
}

#[tokio::test]
async fn postgres_database_at_recording_summaries_gains_the_spend_tables_on_upgrade() {
    assert_allowance_is_the_spend_ledger_only();
    let (admin, database, mut connection) = fresh_postgres_database("upgrade").await;

    run_postgres_migrations(&mut connection, &older_build(&POSTGRES_MIGRATOR))
        .await
        .expect("apply the migrations of the older build");
    assert!(postgres_recorded_versions(&mut connection).await.contains(&RECORDING_SUMMARIES));
    for table in SPEND_TABLES {
        assert!(
            !postgres_table_exists(&mut connection, table).await,
            "{table} exists before"
        );
    }

    run_postgres_migrations(&mut connection, &POSTGRES_MIGRATOR)
        .await
        .expect("an in-place upgrade applies the allowed back-dated spend ledger");
    for table in SPEND_TABLES {
        assert!(
            postgres_table_exists(&mut connection, table).await,
            "{table} missing after"
        );
    }
    assert!(postgres_recorded_versions(&mut connection).await.contains(&SPEND_LEDGER));
    let versions = postgres_recorded_versions(&mut connection).await;
    for dependent in SPEND_LEDGER_DEPENDENTS {
        assert!(
            versions.contains(&dependent),
            "{dependent} is applied after the ledger"
        );
    }

    drop_database(&admin, &database, connection).await;
}

#[tokio::test]
async fn postgres_database_with_the_spend_ledger_recorded_is_left_unchanged() {
    assert_allowance_is_the_spend_ledger_only();
    let (admin, database, mut connection) = fresh_postgres_database("unchanged").await;
    run_postgres_migrations(&mut connection, &POSTGRES_MIGRATOR)
        .await
        .expect("apply every migration");
    let before = postgres_tracking_row(&mut connection, SPEND_LEDGER).await;
    let versions_before = postgres_recorded_versions(&mut connection).await;

    run_postgres_migrations(&mut connection, &POSTGRES_MIGRATOR)
        .await
        .expect("a database that already recorded the spend ledger opens");

    assert_eq!(
        postgres_tracking_row(&mut connection, SPEND_LEDGER).await,
        before
    );
    assert_eq!(
        postgres_recorded_versions(&mut connection).await,
        versions_before
    );
    for table in SPEND_TABLES {
        assert!(
            postgres_table_exists(&mut connection, table).await,
            "{table} still present"
        );
    }

    drop_database(&admin, &database, connection).await;
}

#[tokio::test]
async fn postgres_other_back_dated_migrations_are_still_refused() {
    assert_allowance_is_the_spend_ledger_only();
    let (admin, database, mut connection) = fresh_postgres_database("refused").await;
    run_postgres_migrations(
        &mut connection,
        &without(&POSTGRES_MIGRATOR, TELEMETRY_BADGE_ORGS),
    )
    .await
    .expect("apply the other migrations");

    let error = run_postgres_migrations(&mut connection, &POSTGRES_MIGRATOR)
        .await
        .expect_err("a back-dated migration outside the allowance is refused");
    let message = error.to_string();
    assert!(
        message.contains(&format!("migration {TELEMETRY_BADGE_ORGS} is back-dated")),
        "{message}"
    );
    assert!(
        !postgres_recorded_versions(&mut connection)
            .await
            .contains(&TELEMETRY_BADGE_ORGS),
        "a refused migration leaves no tracking row"
    );

    drop_database(&admin, &database, connection).await;
}
