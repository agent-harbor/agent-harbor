// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared schema-migration runner for Agent Harbor databases.
//!
//! One implementation of the migration policy in `docs/Database-Migrations.md`
//! for every product database (`ah-local-db`, and the billing database in the
//! platform repository): consumers keep their own migration files (embedded by
//! [`sqlx::migrate!`]), their own tracking-table choice and their own legacy
//! markers, and hand all of that to this crate as data.
//!
//! # Why not `sqlx::migrate!(..).run()`
//!
//! The migration *files* are resolved and embedded by [`sqlx::migrate!`]
//! (versions, descriptions, SQL and SHA-384 checksums), but they are applied by
//! this crate rather than by SQLx's `Migrator::run`. The workspace is pinned to
//! sqlx 0.8.0 (see the `sqlx-core` patch note in the root `Cargo.toml`), and
//! that release hard-codes the `_sqlx_migrations` tracking table. A different
//! table name is the whole point:
//!
//! * `_sqlx_migrations` now *identifies* a database migrated by a retired
//!   SQLx-driven chain; such databases are recreated from the consumer's first
//!   migration ([`SchemaGeneration::Legacy`], [`delete_legacy_sqlite_database`],
//!   [`recreate_legacy_postgres_database`]);
//! * the consumer's tracking table ([`DEFAULT_TRACKING_TABLE`] unless it shares
//!   a database, see there) tracks every database created since.
//!
//! The runner keeps SQLx's contract — apply pending migrations in version
//! order, each in its own transaction together with its tracking row, and
//! refuse a database whose recorded checksums no longer match the embedded
//! files — and adds the forward-only rule: a pending migration whose version is
//! below an already-applied one is refused instead of being applied out of
//! order.
//!
//! # What the checksum covers
//!
//! The checksum recorded and validated on every open is [`checksum`]: the
//! SHA-384 of [`normalize_sql`] (comments stripped, whitespace collapsed,
//! literals kept byte for byte), never of the raw file, so the explanatory
//! comments of a committed migration may still be improved. SQLx's raw-byte
//! `Migration::checksum` is only consulted for the one-time transition of a
//! consumer that once recorded raw-byte checksums ([`TransitionPolicy`]).
//!
//! # Using it
//!
//! ```no_run
//! use ah_db_migrations::{MigrationConfig, run_sqlite_migrations};
//! use sqlx::migrate::Migrator;
//!
//! static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
//! // Tables every pre-runner database of this product had: with those but no
//! // tracking table, a database is legacy and is recreated, not migrated.
//! const CONFIG: MigrationConfig<'static> = MigrationConfig::new(&["customers"]);
//!
//! async fn migrate(connection: &mut sqlx::SqliteConnection) -> ah_db_migrations::Result<()> {
//!     run_sqlite_migrations(connection, &MIGRATOR, &CONFIG).await
//! }
//! ```
//!
//! Consumers serialize concurrent migrators themselves (a file lock for
//! SQLite; SQLx's PostgreSQL advisory lock, `sqlx::migrate::Migrate::lock`),
//! and detect-and-recreate legacy databases *before* the runner sees them —
//! the runner only refuses them.

mod config;
mod error;
mod legacy;
mod normalize;
mod plan;
mod runner;

pub use config::{
    DEFAULT_LEGACY_TRACKING_TABLES, DEFAULT_TRACKING_TABLE, LegacyEvidence, MigrationConfig,
    RawChecksumTransition, SQLX_MIGRATIONS_TABLE, SchemaGeneration, SchemaMarkers,
    TransitionPolicy,
};
pub use error::{Error, Result};
pub use legacy::{
    PostgresDatabaseIdentity, SQLITE_SIBLING_SUFFIXES, delete_legacy_sqlite_database,
    recreate_legacy_postgres_database,
};
pub use normalize::{CHECKSUM_LEN, checksum, checksum_hex, normalize_sql};
pub use plan::{AppliedMigration, ChecksumUpgrade, MigrationPlan, plan_migrations};
pub use runner::{
    BoxFuture, postgres_schema_generation, postgres_schema_markers, run_postgres_migrations,
    run_sqlite_migrations, sqlite_schema_generation, sqlite_schema_markers,
};
