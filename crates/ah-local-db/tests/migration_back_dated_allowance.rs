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
//! embedded files with the versions an older build lacked filtered out,
//! which is how a database really reaches that state: those migrations were
//! not in the build that applied the others.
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
/// The first migration that needs [`TELEMETRY_BADGE_ORGS`]'s `org_id`
/// column: the renumbered badge observations (`e94e66232a`).
const FIRST_TELEMETRY_BADGE_ORGS_DEPENDENT: i64 = 20261204000200;

/// A database that has applied everything but [`TELEMETRY_BADGE_ORGS`], cut
/// by version before its first dependent: a migration that needs its
/// `org_id` column cannot run without it, so no database holds one. The
/// spend ledger and the recording summaries, which sort above it, are in.
fn without_telemetry_badge_orgs(migrator: &Migrator) -> Migrator {
    let migrations: Vec<_> = without(migrator, TELEMETRY_BADGE_ORGS)
        .iter()
        .filter(|migration| migration.version < FIRST_TELEMETRY_BADGE_ORGS_DEPENDENT)
        .cloned()
        .collect();
    assert!(
        migrations.iter().any(|migration| migration.version == RECORDING_SUMMARIES)
            && migrations.iter().any(|migration| migration.version == SPEND_LEDGER),
        "the cut keeps the migrations that make TELEMETRY_BADGE_ORGS back-dated"
    );
    Migrator {
        migrations: Cow::Owned(migrations),
        ..Migrator::DEFAULT
    }
}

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
/// a database applied them: every embedded migration numbered below the
/// first of [`SPEND_LEDGER_DEPENDENTS`], except the spend ledger itself.
///
/// The cut is by version, not by removing only the ledger and its
/// dependents: such a build also lacks every migration written after the
/// first dependent (`20261121000100_repository_fetcher_interests_keeps`,
/// for one). Keeping those would model a database no build ever left, one
/// holding a version above a still-pending dependent, which the production
/// runner rightly refuses as back-dated (`docs/Database-Migrations.md`;
/// only the spend ledger is in `BACK_DATED_ALLOWANCE`).
fn older_build(migrator: &Migrator) -> Migrator {
    let cutoff = SPEND_LEDGER_DEPENDENTS.iter().copied().min().expect("a dependent");
    let migrations: Vec<_> = without(migrator, SPEND_LEDGER)
        .iter()
        .filter(|migration| migration.version < cutoff)
        .cloned()
        .collect();
    assert!(
        migrations.iter().any(|migration| migration.version == RECORDING_SUMMARIES),
        "the older build includes recording_summaries"
    );
    Migrator {
        migrations: Cow::Owned(migrations),
        ..Migrator::DEFAULT
    }
}

/// The versions an in-place upgrade from [`older_build`] must apply: the
/// spend ledger and every migration from the first dependent on.
fn upgrade_versions(migrator: &Migrator) -> Vec<i64> {
    let older: Vec<i64> = older_build(migrator).iter().map(|m| m.version).collect();
    migrator
        .iter()
        .map(|m| m.version)
        .filter(|version| !older.contains(version))
        .collect()
}

/// The second tolerated version (2026-11-30): the task-request Extensions key
/// rewrite, numbered below `20261129000100_session_responsibilities`.
const TASK_REQUEST_EXTENSIONS_KEY: i64 = 20261128000300;

fn assert_allowance_is_exactly_the_approved_versions() {
    assert_eq!(
        BACK_DATED_ALLOWANCE,
        &[SPEND_LEDGER, TASK_REQUEST_EXTENSIONS_KEY]
    );
    assert!(!BACK_DATED_ALLOWANCE.contains(&TELEMETRY_BADGE_ORGS));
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
    assert_allowance_is_exactly_the_approved_versions();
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
    let upgrade = upgrade_versions(&SQLITE_MIGRATOR);
    for dependent in SPEND_LEDGER_DEPENDENTS {
        assert!(
            upgrade.contains(&dependent),
            "{dependent} is part of the upgrade"
        );
    }
    for version in upgrade {
        assert!(
            versions.contains(&version),
            "{version} is applied by the upgrade"
        );
    }
}

/// The production fleet hub's database after pin 25.3: every migration of
/// this tree applied except the task-request Extensions key rewrite, which
/// sorts below the applied `20261129000100_session_responsibilities`. An
/// in-place upgrade must apply it rather than refuse it as back-dated.
#[tokio::test]
async fn sqlite_database_at_pin_25_3_gains_the_task_request_extensions_key_rewrite() {
    assert_allowance_is_exactly_the_approved_versions();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut connection = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    run_sqlite_migrations(
        &mut connection,
        &without(&SQLITE_MIGRATOR, TASK_REQUEST_EXTENSIONS_KEY),
    )
    .await
    .expect("apply every migration but the Extensions key rewrite");
    let before = sqlite_recorded_versions(&mut connection).await;
    assert!(!before.contains(&TASK_REQUEST_EXTENSIONS_KEY));
    assert!(
        before.iter().any(|version| *version > TASK_REQUEST_EXTENSIONS_KEY),
        "a later version is applied, so the rewrite is back-dated"
    );

    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("an in-place upgrade applies the allowed back-dated rewrite");
    let after = sqlite_recorded_versions(&mut connection).await;
    assert!(after.contains(&TASK_REQUEST_EXTENSIONS_KEY));
    assert_eq!(
        after.len(),
        before.len() + 1,
        "only the rewrite was applied"
    );
}

#[tokio::test]
async fn sqlite_database_with_the_spend_ledger_recorded_is_left_unchanged() {
    assert_allowance_is_exactly_the_approved_versions();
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
    assert_allowance_is_exactly_the_approved_versions();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut connection = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    // Everything below its first dependent but the telemetry badge
    // migration: it is pending below the spend ledger and the recording
    // summaries, which are applied.
    run_sqlite_migrations(
        &mut connection,
        &without_telemetry_badge_orgs(&SQLITE_MIGRATOR),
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
    assert_allowance_is_exactly_the_approved_versions();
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
    let upgrade = upgrade_versions(&POSTGRES_MIGRATOR);
    for dependent in SPEND_LEDGER_DEPENDENTS {
        assert!(
            upgrade.contains(&dependent),
            "{dependent} is part of the upgrade"
        );
    }
    for version in upgrade {
        assert!(
            versions.contains(&version),
            "{version} is applied by the upgrade"
        );
    }

    drop_database(&admin, &database, connection).await;
}

#[tokio::test]
async fn postgres_database_with_the_spend_ledger_recorded_is_left_unchanged() {
    assert_allowance_is_exactly_the_approved_versions();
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
    assert_allowance_is_exactly_the_approved_versions();
    let (admin, database, mut connection) = fresh_postgres_database("refused").await;
    run_postgres_migrations(
        &mut connection,
        &without_telemetry_badge_orgs(&POSTGRES_MIGRATOR),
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
