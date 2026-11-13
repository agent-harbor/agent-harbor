// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-backend runners: read the tracking table, plan, rewrite
//! transitional checksums, apply pending migrations one transaction each.

use crate::config::{MigrationConfig, SchemaGeneration, SchemaMarkers};
use crate::error::{Error, Result};
use crate::normalize::checksum;
use crate::plan::{AppliedMigration, ChecksumUpgrade, plan_migrations};
use sqlx::migrate::{Migration, Migrator};
use sqlx::{Executor, PgConnection, SqliteConnection};
use std::future::Future;
use std::pin::Pin;

/// A boxed, `Send` future — the shape the runner entry points return.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Generate the per-backend "execute one migration and its tracking row in a
/// single transaction" routine.
///
/// A macro rather than a generic function: the `for<'e> &'e mut C: Executor<'e>`
/// bound a generic version needs is exactly what rustc cannot prove for a
/// boxed `Send` future ("implementation of `Executor` is not general enough"),
/// while two monomorphic copies compile cleanly.
///
/// `BEGIN`/`COMMIT` are issued explicitly instead of through
/// `Connection::begin` for the same reason (the `Transaction` guard derefs to
/// the connection through such a lifetime), and keep the same atomicity — both
/// backends roll DDL back with the transaction. On any failure the transaction
/// is rolled back before the error is returned, so a failed migration leaves
/// neither schema fragments nor a tracking row behind.
macro_rules! define_apply_in_transaction {
    ($name:ident, $connection:ty, $backend:literal) => {
        async fn $name(
            connection: &mut $connection,
            migration: &Migration,
            record_sql: &str,
        ) -> Result<()> {
            let started = std::time::Instant::now();
            connection.execute(sqlx::raw_sql("BEGIN")).await.map_err(|error| {
                Error::database(
                    format!(
                        "failed to begin transaction for migration {}",
                        migration.version
                    ),
                    error,
                )
            })?;
            let executed = connection.execute(sqlx::raw_sql(&migration.sql)).await;
            if let Err(error) = executed {
                // Best effort: the connection may be unusable; the original
                // error is what the caller needs to see.
                let _ = connection.execute(sqlx::raw_sql("ROLLBACK")).await;
                return Err(Error::database(
                    format!(
                        "while executing migration {} ({})",
                        migration.version, migration.description
                    ),
                    error,
                ));
            }
            let elapsed = i64::try_from(started.elapsed().as_nanos()).unwrap_or(i64::MAX);
            let description: &str = &migration.description;
            let normalized_checksum: &[u8] = &checksum(&migration.sql);
            let recorded = sqlx::query(record_sql)
                .bind(migration.version)
                .bind(description)
                .bind(normalized_checksum)
                .bind(elapsed)
                .execute(&mut *connection)
                .await;
            if let Err(error) = recorded {
                let _ = connection.execute(sqlx::raw_sql("ROLLBACK")).await;
                return Err(Error::database(
                    format!("failed to record migration {}", migration.version),
                    error,
                ));
            }
            connection.execute(sqlx::raw_sql("COMMIT")).await.map_err(|error| {
                Error::database(
                    format!("failed to commit migration {}", migration.version),
                    error,
                )
            })?;
            tracing::info!(
                version = migration.version,
                description = %migration.description,
                concat!("applied ", $backend, " schema migration")
            );
            Ok(())
        }
    };
}

define_apply_in_transaction!(apply_sqlite_migration, SqliteConnection, "SQLite");
define_apply_in_transaction!(apply_postgres_migration, PgConnection, "PostgreSQL");

/// Generate the per-backend "rewrite one raw-byte checksum row" routine of the
/// raw-byte → normalized-checksum transition. A macro for the same reason as
/// [`define_apply_in_transaction`]. The update is conditioned on the recorded
/// checksum, so it is idempotent and safe against a concurrent opener that
/// already rewrote the row (both callers hold the migration lock anyway).
macro_rules! define_upgrade_checksum {
    ($name:ident, $connection:ty, $backend:literal) => {
        async fn $name(
            connection: &mut $connection,
            upgrade: &ChecksumUpgrade,
            update_sql: &str,
        ) -> Result<()> {
            let to: &[u8] = &upgrade.to;
            let from: &[u8] = &upgrade.from;
            let result = sqlx::query(update_sql)
                .bind(to)
                .bind(upgrade.version)
                .bind(from)
                .execute(&mut *connection)
                .await
                .map_err(|error| {
                    Error::database(
                        format!(
                            "failed to rewrite the recorded checksum of migration {}",
                            upgrade.version
                        ),
                        error,
                    )
                })?;
            if result.rows_affected() != 1 {
                return Err(Error::History(format!(
                    "rewriting the recorded checksum of migration {} touched {} rows instead \
                     of 1; the tracking table changed underneath the runner",
                    upgrade.version,
                    result.rows_affected()
                )));
            }
            tracing::warn!(
                version = upgrade.version,
                from = %hex::encode(&upgrade.from),
                to = %hex::encode(upgrade.to),
                concat!(
                    "rewrote the recorded ",
                    $backend,
                    " migration checksum from the raw-byte form of a retired runner to the \
                     normalized form (one-time transition, docs/Database-Migrations.md)"
                )
            );
            Ok(())
        }
    };
}

define_upgrade_checksum!(upgrade_sqlite_checksum, SqliteConnection, "SQLite");
define_upgrade_checksum!(upgrade_postgres_checksum, PgConnection, "PostgreSQL");

fn applied_from_rows(rows: Vec<(i64, String, bool, Vec<u8>)>) -> Vec<AppliedMigration> {
    rows.into_iter()
        .map(
            |(version, description, success, checksum)| AppliedMigration {
                version,
                description,
                success,
                checksum,
            },
        )
        .collect()
}

/// Log a database a newer build migrated (class `ahead`,
/// `specs/Local-State-Classes.md`): it opens as usual, and the operator learns
/// which build is behind.
fn report_newer_build(backend: &str, newer: &[i64]) {
    if !newer.is_empty() {
        tracing::warn!(
            backend,
            newer_versions = ?newer,
            "the database was migrated by a newer build; opening it without applying anything \
             (class ahead, specs/Local-State-Classes.md)"
        );
    }
}

fn legacy_refusal(backend: &str, generation: &SchemaGeneration) -> Result<()> {
    if let SchemaGeneration::Legacy(evidence) = generation {
        return Err(Error::Legacy(format!(
            "refusing to migrate a legacy {backend} database: {evidence}. Recreate it from its \
             first migration before migrating (see docs/Database-Migrations.md)"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------

/// Read the catalog markers of a SQLite database.
pub async fn sqlite_schema_markers(
    connection: &mut SqliteConnection,
    config: &MigrationConfig<'_>,
) -> Result<SchemaMarkers> {
    config.validate()?;
    let names = config.catalog_names();
    let placeholders = vec!["?"; names.len()].join(", ");
    let sql =
        format!("SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ({placeholders})");
    let mut query = sqlx::query_scalar::<_, String>(&sql);
    for name in &names {
        query = query.bind(name);
    }
    let present = query
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| Error::database("failed to inspect SQLite schema markers", error))?;
    Ok(config.markers_from_present(&present))
}

/// Classify a SQLite database. See [`SchemaMarkers::classify`].
pub async fn sqlite_schema_generation(
    connection: &mut SqliteConnection,
    config: &MigrationConfig<'_>,
) -> Result<SchemaGeneration> {
    sqlite_schema_markers(connection, config).await?.classify(config)
}

async fn sqlite_applied_migrations(
    connection: &mut SqliteConnection,
    tracking_table: &str,
) -> Result<Vec<AppliedMigration>> {
    let sql = format!(
        "SELECT version, description, success, checksum FROM {tracking_table} ORDER BY version"
    );
    let rows: Vec<(i64, String, bool, Vec<u8>)> = sqlx::query_as(&sql)
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| Error::database("failed to read SQLite migration history", error))?;
    Ok(applied_from_rows(rows))
}

/// Whether the SQLite database behind `connection` is already at `migrator`'s
/// schema, read without writing anything: it is tracked by
/// `config.tracking_table` (not empty, not legacy), and planning against its
/// history finds no pending migration and no checksum to rewrite.
///
/// [`run_sqlite_migrations`] would then change nothing, so an opener may skip
/// the serialization it needs for real work. Any doubt (a history the plan
/// refuses, a read error) answers `false`, sending the caller down the
/// serialized path, which reports the problem.
pub async fn sqlite_migrations_are_current(
    connection: &mut SqliteConnection,
    migrator: &Migrator,
    config: &MigrationConfig<'_>,
) -> Result<bool> {
    if !matches!(
        sqlite_schema_generation(connection, config).await?,
        SchemaGeneration::Current
    ) {
        return Ok(false);
    }
    let applied = sqlite_applied_migrations(connection, config.tracking_table).await?;
    let Ok(plan) = plan_migrations(
        migrator,
        &applied,
        &config.transition,
        config.back_dated_allowance,
    ) else {
        return Ok(false);
    };
    let current = plan.pending.is_empty() && plan.checksum_upgrades.is_empty();
    if current {
        // Most opens of a database a newer build migrated end here, so this
        // is where they are reported.
        report_newer_build("SQLite", &plan.newer);
    }
    Ok(current)
}

/// Apply every pending migration of `migrator` to a SQLite database, recording
/// each in `config.tracking_table`.
///
/// The caller serializes concurrent openers (SQLite itself has no advisory
/// locks; `ah-local-db` uses a `flock` on a sibling file). A legacy database
/// is refused here as a last line of defence — recreate it first
/// ([`delete_legacy_sqlite_database`](crate::delete_legacy_sqlite_database)).
pub fn run_sqlite_migrations<'c>(
    connection: &'c mut SqliteConnection,
    migrator: &'c Migrator,
    config: &'c MigrationConfig<'c>,
) -> BoxFuture<'c, Result<()>> {
    // Boxed so callers can await it inside `Send` futures: the borrow through
    // `Transaction`'s `DerefMut` otherwise trips rustc's "implementation of
    // `Executor` is not general enough" when the caller's future is itself
    // boxed.
    Box::pin(run_sqlite_migrations_inner(connection, migrator, config))
}

async fn run_sqlite_migrations_inner(
    connection: &mut SqliteConnection,
    migrator: &Migrator,
    config: &MigrationConfig<'_>,
) -> Result<()> {
    legacy_refusal(
        "SQLite",
        &sqlite_schema_generation(connection, config).await?,
    )?;
    let table = config.tracking_table;
    let create_table = format!(
        "CREATE TABLE IF NOT EXISTS {table} (\
             version BIGINT PRIMARY KEY, \
             description TEXT NOT NULL, \
             installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP, \
             success BOOLEAN NOT NULL, \
             checksum BLOB NOT NULL, \
             execution_time BIGINT NOT NULL\
         )"
    );
    connection
        .execute(sqlx::raw_sql(&create_table))
        .await
        .map_err(|error| Error::database("failed to create SQLite migration table", error))?;

    let applied = sqlite_applied_migrations(connection, table).await?;
    let plan = plan_migrations(
        migrator,
        &applied,
        &config.transition,
        config.back_dated_allowance,
    )?;
    report_newer_build("SQLite", &plan.newer);
    let update = format!("UPDATE {table} SET checksum = ? WHERE version = ? AND checksum = ?");
    for upgrade in &plan.checksum_upgrades {
        upgrade_sqlite_checksum(connection, upgrade, &update).await?;
    }
    let record = format!(
        "INSERT INTO {table} (version, description, success, checksum, execution_time) \
         VALUES (?, ?, TRUE, ?, ?)"
    );
    for migration in plan.pending {
        apply_sqlite_migration(connection, migration, &record).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// PostgreSQL
// ---------------------------------------------------------------------------

/// Read the catalog markers of the connection's `current_schema()`.
pub async fn postgres_schema_markers(
    connection: &mut PgConnection,
    config: &MigrationConfig<'_>,
) -> Result<SchemaMarkers> {
    config.validate()?;
    // `pg_class` rather than `information_schema.tables`: the latter hides
    // tables the current role has no privilege on, which would let a
    // least-privilege runtime role misclassify a current database as legacy.
    let present: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = current_schema() AND c.relkind IN ('r', 'p') \
           AND c.relname = ANY($1::text[])",
    )
    .bind(config.catalog_names())
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| Error::database("failed to inspect PostgreSQL schema markers", error))?;
    Ok(config.markers_from_present(&present))
}

/// Classify the connection's `current_schema()`. See [`SchemaMarkers::classify`].
pub async fn postgres_schema_generation(
    connection: &mut PgConnection,
    config: &MigrationConfig<'_>,
) -> Result<SchemaGeneration> {
    postgres_schema_markers(connection, config).await?.classify(config)
}

async fn postgres_applied_migrations(
    connection: &mut PgConnection,
    tracking_table: &str,
) -> Result<Vec<AppliedMigration>> {
    let sql = format!(
        "SELECT version, description, success, checksum FROM {tracking_table} ORDER BY version"
    );
    let rows: Vec<(i64, String, bool, Vec<u8>)> = sqlx::query_as(&sql)
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| Error::database("failed to read PostgreSQL migration history", error))?;
    Ok(applied_from_rows(rows))
}

/// Apply every pending migration of `migrator` to the connection's
/// `current_schema()`, recording each in `config.tracking_table`.
///
/// The caller must hold SQLx's PostgreSQL migration advisory lock on this
/// connection (`sqlx::migrate::Migrate::lock`) or serialize migrators some
/// other way. A legacy database is refused here as a last line of defence —
/// recreate it first
/// ([`recreate_legacy_postgres_database`](crate::recreate_legacy_postgres_database)).
pub fn run_postgres_migrations<'c>(
    connection: &'c mut PgConnection,
    migrator: &'c Migrator,
    config: &'c MigrationConfig<'c>,
) -> BoxFuture<'c, Result<()>> {
    // Boxed for the same reason as `run_sqlite_migrations`.
    Box::pin(run_postgres_migrations_inner(connection, migrator, config))
}

async fn run_postgres_migrations_inner(
    connection: &mut PgConnection,
    migrator: &Migrator,
    config: &MigrationConfig<'_>,
) -> Result<()> {
    legacy_refusal(
        "PostgreSQL",
        &postgres_schema_generation(connection, config).await?,
    )?;
    let table = config.tracking_table;
    let create_table = format!(
        "CREATE TABLE IF NOT EXISTS {table} (\
             version BIGINT PRIMARY KEY, \
             description TEXT NOT NULL, \
             installed_on TIMESTAMPTZ NOT NULL DEFAULT now(), \
             success BOOLEAN NOT NULL, \
             checksum BYTEA NOT NULL, \
             execution_time BIGINT NOT NULL\
         )"
    );
    connection
        .execute(sqlx::raw_sql(&create_table))
        .await
        .map_err(|error| Error::database("failed to create PostgreSQL migration table", error))?;

    let applied = postgres_applied_migrations(connection, table).await?;
    let plan = plan_migrations(
        migrator,
        &applied,
        &config.transition,
        config.back_dated_allowance,
    )?;
    report_newer_build("PostgreSQL", &plan.newer);
    let update = format!("UPDATE {table} SET checksum = $1 WHERE version = $2 AND checksum = $3");
    for upgrade in &plan.checksum_upgrades {
        upgrade_postgres_checksum(connection, upgrade, &update).await?;
    }
    let record = format!(
        "INSERT INTO {table} (version, description, success, checksum, execution_time) \
         VALUES ($1, $2, TRUE, $3, $4)"
    );
    for migration in plan.pending {
        apply_postgres_migration(connection, migration, &record).await?;
    }
    Ok(())
}
