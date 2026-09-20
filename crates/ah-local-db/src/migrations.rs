// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Schema migration runner and legacy-database detection.
//!
//! # Why not `sqlx::migrate!(..).run()`
//!
//! The migration *files* are still resolved and embedded by [`sqlx::migrate!`]
//! (versions, descriptions, SQL and SHA-384 checksums), but they are applied by
//! this module rather than by SQLx's `Migrator::run`. The workspace is pinned to
//! sqlx 0.8.0 (see the `sqlx-core` patch note in the root `Cargo.toml`: the
//! `rookie`/`rusqlite`/`libsqlite3-sys` link constraint keeps every 0.8.x above
//! 0.8.0 out of the graph), and that release hard-codes the `_sqlx_migrations`
//! tracking table. A different table name is the whole point:
//!
//! * `_sqlx_migrations` now *identifies* a database migrated by the retired
//!   incremental chain (2026-02-08 .. 2026-09-19). Those databases predate the
//!   product's first release, hold no data anyone needs, and are recreated from
//!   the genesis migration automatically (see [`SchemaGeneration::Legacy`] and
//!   `connection.rs`).
//! * [`SCHEMA_MIGRATIONS_TABLE`] tracks every database created from the genesis
//!   migration onward.
//!
//! The runner keeps SQLx's contract — apply pending migrations in version order,
//! each in its own transaction together with its tracking row, and refuse a
//! database whose recorded checksums no longer match the embedded files — and
//! adds the forward-only rule from `docs/Database-Migrations.md`: a pending
//! migration whose version is below an already-applied one is refused instead of
//! being applied out of order.

use sqlx::migrate::{Migration, Migrator};
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection, Executor, PgConnection, SqliteConnection};
use std::fmt;
use std::future::Future;
use std::pin::Pin;

/// A boxed, `Send` future — the shape the runner entry points return.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Tracking table for databases created from the genesis migration onward.
pub const SCHEMA_MIGRATIONS_TABLE: &str = "ah_schema_migrations";

/// Tracking table SQLx created for the retired incremental migration chain.
/// Its presence is the primary marker of a legacy database.
pub const LEGACY_SQLX_MIGRATIONS_TABLE: &str = "_sqlx_migrations";

/// Product tables that every database migrated by the retired chain contains
/// from its very first migration. A database that has them but has neither
/// tracking table is a legacy database whose metadata was lost.
const LEGACY_PRODUCT_MARKER_TABLES: [&str; 2] = ["sessions", "tasks"];

/// The embedded SQLite migration set (`crates/ah-local-db/migrations`).
pub static SQLITE_MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// The embedded PostgreSQL migration set
/// (`crates/ah-local-db/migrations/postgres`).
pub static POSTGRES_MIGRATOR: Migrator = sqlx::migrate!("./migrations/postgres");

/// Why a database was classified as legacy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyEvidence {
    /// The database carries SQLx's `_sqlx_migrations` table, i.e. it was
    /// migrated by the retired incremental chain.
    SqlxMigrationsTable,
    /// The database has the product's core tables but no tracking table at
    /// all: a chain-era database whose migration metadata was lost.
    UntrackedProductTables,
}

impl fmt::Display for LegacyEvidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SqlxMigrationsTable => write!(
                f,
                "it has the retired `{LEGACY_SQLX_MIGRATIONS_TABLE}` tracking table"
            ),
            Self::UntrackedProductTables => write!(
                f,
                "it has product tables ({}) but no `{SCHEMA_MIGRATIONS_TABLE}` tracking table",
                LEGACY_PRODUCT_MARKER_TABLES.join(", ")
            ),
        }
    }
}

/// Which generation of the schema a database carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaGeneration {
    /// No product schema and no tracking table: a fresh database, or one
    /// holding only foreign (for example platform-owned) objects.
    Empty,
    /// Tracked by [`SCHEMA_MIGRATIONS_TABLE`]. Never recreated automatically.
    Current,
    /// Migrated by the retired chain. Recreated from genesis before use.
    Legacy(LegacyEvidence),
}

/// Raw catalog facts the classification is derived from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaMarkers {
    pub has_schema_migrations_table: bool,
    pub has_legacy_sqlx_table: bool,
    pub has_product_marker_tables: bool,
}

impl SchemaMarkers {
    /// Classify a database from its catalog markers.
    ///
    /// A database that has the current tracking table is never legacy, even if
    /// a stray `_sqlx_migrations` table is also present; that combination is
    /// refused instead of guessed at, because it means two different migrators
    /// wrote to the same database and neither history can be trusted.
    pub fn classify(self) -> crate::Result<SchemaGeneration> {
        if self.has_schema_migrations_table {
            if self.has_legacy_sqlx_table {
                return Err(crate::Error::migration(format!(
                    "database has both `{SCHEMA_MIGRATIONS_TABLE}` and the retired \
                     `{LEGACY_SQLX_MIGRATIONS_TABLE}` tracking table; refusing to guess which \
                     history is authoritative. Drop the `{LEGACY_SQLX_MIGRATIONS_TABLE}` table \
                     manually if the current schema is known to be intact"
                )));
            }
            return Ok(SchemaGeneration::Current);
        }
        if self.has_legacy_sqlx_table {
            return Ok(SchemaGeneration::Legacy(
                LegacyEvidence::SqlxMigrationsTable,
            ));
        }
        if self.has_product_marker_tables {
            return Ok(SchemaGeneration::Legacy(
                LegacyEvidence::UntrackedProductTables,
            ));
        }
        Ok(SchemaGeneration::Empty)
    }
}

/// One row of the tracking table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    pub version: i64,
    pub description: String,
    pub success: bool,
    pub checksum: Vec<u8>,
}

/// Validate the recorded history against the embedded migration set and return
/// the up migrations that still have to be applied, in version order.
///
/// This is the pure core of the runner and mirrors SQLx's own checks so the
/// failure modes stay familiar:
///
/// * a row with `success = false` means a migration was interrupted midway
///   (SQLite and PostgreSQL both roll the DDL back, so this only happens when
///   the tracking row itself was written outside the runner) — refused;
/// * a recorded version the binary does not know — refused ("missing");
/// * a recorded checksum that differs from the embedded file — refused
///   ("modified");
/// * a pending migration numbered below an applied one — refused, because the
///   migration policy is forward-only and a back-dated file would otherwise run
///   against a schema newer than the one it was written for.
pub fn plan_pending_migrations<'m>(
    migrator: &'m Migrator,
    applied: &[AppliedMigration],
) -> crate::Result<Vec<&'m Migration>> {
    if let Some(dirty) = applied.iter().find(|record| !record.success) {
        return Err(crate::Error::migration(format!(
            "migration {} is partially applied (recorded as failed); the database needs manual \
             repair before it can be migrated",
            dirty.version
        )));
    }

    let known_up = |version: i64| {
        migrator.iter().find(|migration| {
            migration.version == version && migration.migration_type.is_up_migration()
        })
    };

    for record in applied {
        let Some(migration) = known_up(record.version) else {
            return Err(crate::Error::migration(format!(
                "migration {} was previously applied but is missing in the resolved migrations",
                record.version
            )));
        };
        if record.checksum.as_slice() != migration.checksum.as_ref() {
            return Err(crate::Error::migration(format!(
                "migration {} was previously applied but has been modified",
                record.version
            )));
        }
    }

    let max_applied = applied.iter().map(|record| record.version).max();
    let mut pending = Vec::new();
    for migration in migrator.iter() {
        if !migration.migration_type.is_up_migration()
            || applied.iter().any(|record| record.version == migration.version)
        {
            continue;
        }
        if let Some(max_applied) = max_applied {
            if migration.version < max_applied {
                return Err(crate::Error::migration(format!(
                    "migration {} is back-dated: version {} is already applied, and migrations \
                     are forward-only (see docs/Database-Migrations.md)",
                    migration.version, max_applied
                )));
            }
        }
        pending.push(migration);
    }
    Ok(pending)
}

fn migration_failure(context: &str, error: impl fmt::Display) -> crate::Error {
    crate::Error::migration(format!("{context}: {error}"))
}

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
        ) -> crate::Result<()> {
            let started = std::time::Instant::now();
            connection.execute(sqlx::raw_sql("BEGIN")).await.map_err(|error| {
                migration_failure(
                    &format!(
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
                return Err(migration_failure(
                    &format!(
                        "while executing migration {} ({})",
                        migration.version, migration.description
                    ),
                    error,
                ));
            }
            let elapsed = i64::try_from(started.elapsed().as_nanos()).unwrap_or(i64::MAX);
            let description: &str = &migration.description;
            let checksum: &[u8] = &migration.checksum;
            let recorded = sqlx::query(record_sql)
                .bind(migration.version)
                .bind(description)
                .bind(checksum)
                .bind(elapsed)
                .execute(&mut *connection)
                .await;
            if let Err(error) = recorded {
                let _ = connection.execute(sqlx::raw_sql("ROLLBACK")).await;
                return Err(migration_failure(
                    &format!("failed to record migration {}", migration.version),
                    error,
                ));
            }
            connection.execute(sqlx::raw_sql("COMMIT")).await.map_err(|error| {
                migration_failure(
                    &format!("failed to commit migration {}", migration.version),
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

// ---------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------

/// Read the catalog markers of a SQLite database.
pub async fn sqlite_schema_markers(
    connection: &mut SqliteConnection,
) -> crate::Result<SchemaMarkers> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN (?, ?, ?, ?)",
    )
    .bind(SCHEMA_MIGRATIONS_TABLE)
    .bind(LEGACY_SQLX_MIGRATIONS_TABLE)
    .bind(LEGACY_PRODUCT_MARKER_TABLES[0])
    .bind(LEGACY_PRODUCT_MARKER_TABLES[1])
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| migration_failure("failed to inspect SQLite schema markers", error))?;
    Ok(SchemaMarkers {
        has_schema_migrations_table: names.iter().any(|name| name == SCHEMA_MIGRATIONS_TABLE),
        has_legacy_sqlx_table: names.iter().any(|name| name == LEGACY_SQLX_MIGRATIONS_TABLE),
        has_product_marker_tables: LEGACY_PRODUCT_MARKER_TABLES
            .iter()
            .all(|table| names.iter().any(|name| name == table)),
    })
}

/// Classify a SQLite database. See [`SchemaMarkers::classify`].
pub async fn sqlite_schema_generation(
    connection: &mut SqliteConnection,
) -> crate::Result<SchemaGeneration> {
    sqlite_schema_markers(connection).await?.classify()
}

async fn sqlite_applied_migrations(
    connection: &mut SqliteConnection,
) -> crate::Result<Vec<AppliedMigration>> {
    let sql = format!(
        "SELECT version, description, success, checksum FROM {SCHEMA_MIGRATIONS_TABLE} \
         ORDER BY version"
    );
    let rows: Vec<(i64, String, bool, Vec<u8>)> = sqlx::query_as(&sql)
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| migration_failure("failed to read SQLite migration history", error))?;
    Ok(rows
        .into_iter()
        .map(
            |(version, description, success, checksum)| AppliedMigration {
                version,
                description,
                success,
                checksum,
            },
        )
        .collect())
}

/// Apply every pending migration of `migrator` to a SQLite database.
///
/// The caller serializes concurrent openers (the file lock in
/// `connection.rs`); SQLite itself has no advisory locks. A legacy database is
/// refused here as a last line of defence — `Database::open` recreates it
/// before ever reaching this function.
pub fn run_sqlite_migrations<'c>(
    connection: &'c mut SqliteConnection,
    migrator: &'c Migrator,
) -> BoxFuture<'c, crate::Result<()>> {
    // Boxed so callers can await it inside `Send` futures: the borrow through
    // `Transaction`'s `DerefMut` otherwise trips rustc's "implementation of
    // `Executor` is not general enough" when the caller's future is itself
    // boxed (`Database::open` returns one).
    Box::pin(run_sqlite_migrations_inner(connection, migrator))
}

async fn run_sqlite_migrations_inner(
    connection: &mut SqliteConnection,
    migrator: &Migrator,
) -> crate::Result<()> {
    if let SchemaGeneration::Legacy(evidence) = sqlite_schema_generation(connection).await? {
        return Err(crate::Error::migration(format!(
            "refusing to migrate a legacy SQLite database: {evidence}. Legacy databases are \
             deleted and recreated from the genesis migration by Database::open"
        )));
    }
    let create_table = format!(
        "CREATE TABLE IF NOT EXISTS {SCHEMA_MIGRATIONS_TABLE} (\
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
        .map_err(|error| migration_failure("failed to create SQLite migration table", error))?;

    let applied = sqlite_applied_migrations(connection).await?;
    for migration in plan_pending_migrations(migrator, &applied)? {
        let record = format!(
            "INSERT INTO {SCHEMA_MIGRATIONS_TABLE} \
                 (version, description, success, checksum, execution_time) \
             VALUES (?, ?, TRUE, ?, ?)"
        );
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
) -> crate::Result<SchemaMarkers> {
    // `pg_class` rather than `information_schema.tables`: the latter hides
    // tables the current role has no privilege on, which would let a
    // least-privilege runtime role misclassify a current database as legacy.
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = current_schema() AND c.relkind IN ('r', 'p') \
           AND c.relname = ANY($1::text[])",
    )
    .bind(vec![
        SCHEMA_MIGRATIONS_TABLE,
        LEGACY_SQLX_MIGRATIONS_TABLE,
        LEGACY_PRODUCT_MARKER_TABLES[0],
        LEGACY_PRODUCT_MARKER_TABLES[1],
    ])
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| migration_failure("failed to inspect PostgreSQL schema markers", error))?;
    Ok(SchemaMarkers {
        has_schema_migrations_table: names.iter().any(|name| name == SCHEMA_MIGRATIONS_TABLE),
        has_legacy_sqlx_table: names.iter().any(|name| name == LEGACY_SQLX_MIGRATIONS_TABLE),
        has_product_marker_tables: LEGACY_PRODUCT_MARKER_TABLES
            .iter()
            .all(|table| names.iter().any(|name| name == table)),
    })
}

/// Classify the connection's `current_schema()`. See [`SchemaMarkers::classify`].
pub async fn postgres_schema_generation(
    connection: &mut PgConnection,
) -> crate::Result<SchemaGeneration> {
    postgres_schema_markers(connection).await?.classify()
}

async fn postgres_applied_migrations(
    connection: &mut PgConnection,
) -> crate::Result<Vec<AppliedMigration>> {
    let sql = format!(
        "SELECT version, description, success, checksum FROM {SCHEMA_MIGRATIONS_TABLE} \
         ORDER BY version"
    );
    let rows: Vec<(i64, String, bool, Vec<u8>)> = sqlx::query_as(&sql)
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| migration_failure("failed to read PostgreSQL migration history", error))?;
    Ok(rows
        .into_iter()
        .map(
            |(version, description, success, checksum)| AppliedMigration {
                version,
                description,
                success,
                checksum,
            },
        )
        .collect())
}

/// Apply every pending migration of `migrator` to the connection's
/// `current_schema()`.
///
/// The caller must hold SQLx's PostgreSQL migration advisory lock on this
/// connection (`sqlx::migrate::Migrate::lock`); see
/// `connection::migrate_postgres_to_current`. A legacy database is refused here
/// as a last line of defence — the open paths recreate it first.
pub fn run_postgres_migrations<'c>(
    connection: &'c mut PgConnection,
    migrator: &'c Migrator,
) -> BoxFuture<'c, crate::Result<()>> {
    // Boxed for the same reason as `run_sqlite_migrations`.
    Box::pin(run_postgres_migrations_inner(connection, migrator))
}

async fn run_postgres_migrations_inner(
    connection: &mut PgConnection,
    migrator: &Migrator,
) -> crate::Result<()> {
    if let SchemaGeneration::Legacy(evidence) = postgres_schema_generation(connection).await? {
        return Err(crate::Error::migration(format!(
            "refusing to migrate a legacy PostgreSQL database: {evidence}. Legacy databases are \
             dropped and recreated from the genesis migration by Database::open / \
             Database::open_postgres (see docs/Database-Migrations.md)"
        )));
    }
    let create_table = format!(
        "CREATE TABLE IF NOT EXISTS {SCHEMA_MIGRATIONS_TABLE} (\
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
        .map_err(|error| migration_failure("failed to create PostgreSQL migration table", error))?;

    let applied = postgres_applied_migrations(connection).await?;
    for migration in plan_pending_migrations(migrator, &applied)? {
        let record = format!(
            "INSERT INTO {SCHEMA_MIGRATIONS_TABLE} \
                 (version, description, success, checksum, execution_time) \
             VALUES ($1, $2, TRUE, $3, $4)"
        );
        apply_postgres_migration(connection, migration, &record).await?;
    }
    Ok(())
}

/// Identity of a PostgreSQL database as needed to recreate it faithfully.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostgresDatabaseIdentity {
    pub name: String,
    pub owner: String,
    pub encoding: String,
    pub lc_collate: String,
    pub lc_ctype: String,
}

impl PostgresDatabaseIdentity {
    fn quoted_name(&self) -> String {
        quote_ident(&self.name)
    }

    /// The exact statements that drop and recreate this database. They are
    /// what the runner executes, and what the operator is told to run when the
    /// runner's role may not.
    pub fn recreate_statements(&self) -> [String; 3] {
        [
            format!(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = {} \
                 AND pid <> pg_backend_pid();",
                quote_literal(&self.name)
            ),
            format!("DROP DATABASE {} WITH (FORCE);", self.quoted_name()),
            format!(
                "CREATE DATABASE {} WITH OWNER {} TEMPLATE template0 ENCODING {} LC_COLLATE {} \
                 LC_CTYPE {};",
                self.quoted_name(),
                quote_ident(&self.owner),
                quote_literal(&self.encoding),
                quote_literal(&self.lc_collate),
                quote_literal(&self.lc_ctype),
            ),
        ]
    }
}

fn quote_ident(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The error an operator sees when the runner's role may not recreate the
/// database: names the database, why it is legacy, and the exact SQL to run.
fn postgres_recreate_privilege_error(
    identity: &PostgresDatabaseIdentity,
    evidence: LegacyEvidence,
    error: impl fmt::Display,
) -> crate::Error {
    crate::Error::migration(format!(
        "PostgreSQL database {} is a legacy database ({evidence}) and must be dropped and \
         recreated from the genesis migration, but this role could not do it: {error}. Run the \
         following as a superuser (or the database owner with pg_signal_backend) while \
         connected to the maintenance database, then start again:\n{}",
        quote_ident(&identity.name),
        identity.recreate_statements().join("\n")
    ))
}

async fn postgres_database_identity(
    connection: &mut PgConnection,
) -> crate::Result<PostgresDatabaseIdentity> {
    let (name, owner, encoding, lc_collate, lc_ctype): (String, String, String, String, String) =
        sqlx::query_as(
            "SELECT datname::text, pg_get_userbyid(datdba)::text, \
                    pg_encoding_to_char(encoding)::text, datcollate::text, datctype::text \
             FROM pg_database WHERE datname = current_database()",
        )
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| {
            migration_failure("failed to read the PostgreSQL database identity", error)
        })?;
    Ok(PostgresDatabaseIdentity {
        name,
        owner,
        encoding,
        lc_collate,
        lc_ctype,
    })
}

/// Detect a legacy PostgreSQL database behind `options` and, if it is one, drop
/// and recreate it so the genesis migration can be applied to it.
///
/// Returns the evidence when a database was recreated and `None` when the
/// database was left untouched (fresh or current). A database that already has
/// the current tracking table is never dropped.
///
/// Recreation connects to the maintenance database (`postgres`, or `template1`
/// when the target itself is `postgres`, matching `createdb`), terminates the
/// other sessions of the target, and issues `DROP DATABASE .. WITH (FORCE)` /
/// `CREATE DATABASE` preserving owner, encoding and locale. Every failure on
/// that path is reported with the exact statements an operator can run instead.
///
/// Callers must not hold any connection to the target database while this
/// runs (an open connection would make `DROP DATABASE` fail), which is why the
/// open paths call it before building their pools.
pub async fn recreate_legacy_postgres_database(
    options: &PgConnectOptions,
) -> crate::Result<Option<LegacyEvidence>> {
    let mut target = options
        .connect()
        .await
        .map_err(|error| migration_failure("failed to connect to PostgreSQL", error))?;
    let generation = postgres_schema_generation(&mut target).await?;
    let SchemaGeneration::Legacy(evidence) = generation else {
        target
            .close()
            .await
            .map_err(|error| migration_failure("failed to close PostgreSQL connection", error))?;
        return Ok(None);
    };
    let identity = postgres_database_identity(&mut target).await?;
    target
        .close()
        .await
        .map_err(|error| migration_failure("failed to close PostgreSQL connection", error))?;

    tracing::warn!(
        database = %identity.name,
        owner = %identity.owner,
        reason = %evidence,
        "dropping and recreating legacy PostgreSQL database: it was migrated by the retired \
         incremental migration chain and is recreated from the genesis migration \
         (docs/Database-Migrations.md)"
    );

    let maintenance_database = if identity.name == "postgres" {
        "template1"
    } else {
        "postgres"
    };
    let maintenance_options = options.clone().database(maintenance_database);
    let mut maintenance = maintenance_options.connect().await.map_err(|error| {
        postgres_recreate_privilege_error(
            &identity,
            evidence,
            format!("cannot connect to the maintenance database `{maintenance_database}`: {error}"),
        )
    })?;
    let statements = identity.recreate_statements();
    let result = async {
        for statement in &statements {
            maintenance.execute(sqlx::raw_sql(statement.as_str())).await.map_err(|error| {
                postgres_recreate_privilege_error(
                    &identity,
                    evidence,
                    format!("`{statement}` failed: {error}"),
                )
            })?;
        }
        Ok::<(), crate::Error>(())
    }
    .await;
    let close = maintenance
        .close()
        .await
        .map_err(|error| migration_failure("failed to close maintenance connection", error));
    result?;
    close?;

    tracing::warn!(
        database = %identity.name,
        "legacy PostgreSQL database dropped and recreated empty; applying the genesis migration"
    );
    Ok(Some(evidence))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::migrate::MigrationType;
    use std::borrow::Cow;

    fn migration(version: i64, sql: &'static str) -> Migration {
        Migration::new(
            version,
            Cow::Borrowed("test"),
            MigrationType::Simple,
            Cow::Borrowed(sql),
            false,
        )
    }

    fn migrator(migrations: Vec<Migration>) -> Migrator {
        Migrator {
            migrations: Cow::Owned(migrations),
            ..Migrator::DEFAULT
        }
    }

    fn applied(migration: &Migration, success: bool) -> AppliedMigration {
        AppliedMigration {
            version: migration.version,
            description: migration.description.to_string(),
            success,
            checksum: migration.checksum.to_vec(),
        }
    }

    #[test]
    fn classification_prefers_current_tracking_table() {
        assert_eq!(
            SchemaMarkers {
                has_schema_migrations_table: true,
                has_legacy_sqlx_table: false,
                has_product_marker_tables: true,
            }
            .classify()
            .unwrap(),
            SchemaGeneration::Current
        );
        assert_eq!(
            SchemaMarkers {
                has_schema_migrations_table: false,
                has_legacy_sqlx_table: true,
                has_product_marker_tables: true,
            }
            .classify()
            .unwrap(),
            SchemaGeneration::Legacy(LegacyEvidence::SqlxMigrationsTable)
        );
        assert_eq!(
            SchemaMarkers {
                has_schema_migrations_table: false,
                has_legacy_sqlx_table: false,
                has_product_marker_tables: true,
            }
            .classify()
            .unwrap(),
            SchemaGeneration::Legacy(LegacyEvidence::UntrackedProductTables)
        );
        assert_eq!(
            SchemaMarkers {
                has_schema_migrations_table: false,
                has_legacy_sqlx_table: false,
                has_product_marker_tables: false,
            }
            .classify()
            .unwrap(),
            SchemaGeneration::Empty
        );
        let both = SchemaMarkers {
            has_schema_migrations_table: true,
            has_legacy_sqlx_table: true,
            has_product_marker_tables: true,
        }
        .classify()
        .unwrap_err()
        .to_string();
        assert!(both.contains("both"), "{both}");
    }

    #[test]
    fn plan_applies_only_pending_in_order() {
        let first = migration(1, "SELECT 1");
        let second = migration(2, "SELECT 2");
        let set = migrator(vec![first.clone(), second.clone()]);
        let pending = plan_pending_migrations(&set, &[applied(&first, true)]).unwrap();
        assert_eq!(
            pending.iter().map(|m| m.version).collect::<Vec<_>>(),
            vec![2]
        );
        let none = plan_pending_migrations(&set, &[applied(&first, true), applied(&second, true)])
            .unwrap();
        assert!(none.is_empty());
    }

    #[test]
    fn plan_refuses_modified_missing_dirty_and_back_dated_history() {
        let first = migration(1, "SELECT 1");
        let second = migration(2, "SELECT 2");
        let set = migrator(vec![first.clone(), second.clone()]);

        let mut modified = applied(&first, true);
        modified.checksum[0] ^= 0xff;
        let error = plan_pending_migrations(&set, &[modified]).unwrap_err().to_string();
        assert!(error.contains("has been modified"), "{error}");

        let unknown = AppliedMigration {
            version: 3,
            description: "unknown".into(),
            success: true,
            checksum: vec![],
        };
        let error = plan_pending_migrations(&set, &[unknown]).unwrap_err().to_string();
        assert!(
            error.contains("missing in the resolved migrations"),
            "{error}"
        );

        let error = plan_pending_migrations(&set, &[applied(&first, false)])
            .unwrap_err()
            .to_string();
        assert!(error.contains("partially applied"), "{error}");

        // Version 1 pending while version 2 is applied: back-dated, refused.
        let error = plan_pending_migrations(&set, &[applied(&second, true)])
            .unwrap_err()
            .to_string();
        assert!(error.contains("back-dated"), "{error}");
    }

    #[test]
    fn recreate_statements_quote_every_identifier_and_literal() {
        let identity = PostgresDatabaseIdentity {
            name: "ah\"db".into(),
            owner: "own'er".into(),
            encoding: "UTF8".into(),
            lc_collate: "C".into(),
            lc_ctype: "en_US.UTF-8".into(),
        };
        let [terminate, drop, create] = identity.recreate_statements();
        assert_eq!(
            terminate,
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = 'ah\"db' AND \
             pid <> pg_backend_pid();"
        );
        assert_eq!(drop, "DROP DATABASE \"ah\"\"db\" WITH (FORCE);");
        assert_eq!(
            create,
            "CREATE DATABASE \"ah\"\"db\" WITH OWNER \"own'er\" TEMPLATE template0 ENCODING \
             'UTF8' LC_COLLATE 'C' LC_CTYPE 'en_US.UTF-8';"
        );
    }
}
