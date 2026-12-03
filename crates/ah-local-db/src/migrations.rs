// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Schema migrations of the product database: the embedded migration sets,
//! this crate's [`MigrationConfig`], and thin wrappers over the shared runner
//! in `ah-db-migrations` that translate its errors into [`crate::Error`].
//!
//! The runner itself — normalized-SQL checksums, forward-only planning, the
//! tracking table, legacy-database detection and recreation — lives in
//! `ah-db-migrations` and is shared with the billing database in the platform
//! repository; see that crate's documentation and
//! `docs/Database-Migrations.md` for the policy. What is specific to this
//! crate and therefore stays here:
//!
//! * the embedded migration sets ([`SQLITE_MIGRATOR`], [`POSTGRES_MIGRATOR`]);
//! * the legacy markers: `_sqlx_migrations` (the retired incremental chain,
//!   2026-02-08 .. 2026-09-19, ran under SQLx's own migrator) and the product
//!   tables every chain-era database had from its first migration;
//! * the tracking table, [`SCHEMA_MIGRATIONS_TABLE`] — the runner's default,
//!   because this crate owns its database outright;
//! * the one-time raw-byte checksum transition of the 2026-09-21 runner
//!   ([`GENESIS_VERSION`], [`GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21`]).

pub use ah_db_migrations::{
    AppliedMigration, BoxFuture, CHECKSUM_LEN as MIGRATION_CHECKSUM_LEN, ChecksumUpgrade,
    EmbeddedMigrationSet, LegacyEvidence, MigrationConfig, MigrationPlan, MigrationSetListing,
    PostgresDatabaseIdentity, RawChecksumTransition, SchemaGeneration, SchemaMarkers,
    TransitionPolicy, checksum as migration_checksum, checksum_hex as migration_checksum_hex,
    normalize_sql as normalize_migration_sql, verify_embedded_set,
};
use sqlx::migrate::Migrator;
use sqlx::postgres::PgConnectOptions;
use sqlx::{PgConnection, SqliteConnection};

/// Tracking table for databases created from the genesis migration onward.
/// The runner's default: this crate owns its database, so no other migration
/// set ever records into it (`docs/Database-Migrations.md`).
pub const SCHEMA_MIGRATIONS_TABLE: &str = ah_db_migrations::DEFAULT_TRACKING_TABLE;

/// Tracking table SQLx created for the retired incremental migration chain.
/// Its presence is the primary marker of a legacy database.
pub const LEGACY_SQLX_MIGRATIONS_TABLE: &str = ah_db_migrations::SQLX_MIGRATIONS_TABLE;

/// Product tables that every database migrated by the retired chain contains
/// from its very first migration. A database that has them but has neither
/// tracking table is a legacy database whose metadata was lost.
const LEGACY_PRODUCT_MARKER_TABLES: [&str; 2] = ["sessions", "tasks"];

/// The embedded SQLite migration set (`crates/ah-local-db/migrations`).
pub static SQLITE_MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// The embedded PostgreSQL migration set
/// (`crates/ah-local-db/migrations/postgres`).
pub static POSTGRES_MIGRATOR: Migrator = sqlx::migrate!("./migrations/postgres");

// `SQLITE_EMBEDDED_SET` and `POSTGRES_EMBEDDED_SET`: the root, head version,
// file count and set digest of the two migrators above, computed by `build.rs`
// from the files on disk (specs/Database-Promotion-Gates.md § Rules, rule 4).
// `build.rs` also makes Cargo rebuild this crate when a migration file is
// added, which `sqlx::migrate!` alone does not.
// `tests/embedded_set.rs` proves both agree with the tree and the migrators.
include!(concat!(env!("OUT_DIR"), "/embedded_migration_sets.rs"));

/// Every migration set this crate embeds, in the order `ah health` reports
/// them.
pub const EMBEDDED_MIGRATION_SETS: [EmbeddedMigrationSet; 2] =
    [SQLITE_EMBEDDED_SET, POSTGRES_EMBEDDED_SET];

/// Version of the genesis migration of both backends: the only migration the
/// 2026-09-21 runner could have recorded with a raw-byte checksum.
pub const GENESIS_VERSION: i64 = 20260921000001;

/// Raw-byte SHA-384 (hex) of the genesis **up** files exactly as committed in
/// eba16fe9d5, i.e. the checksums the 2026-09-21 runner recorded in
/// [`SCHEMA_MIGRATIONS_TABLE`] for the day it hashed raw bytes. The transition
/// accepts them for [`GENESIS_VERSION`] even after a comment-only edit changes
/// the raw bytes of the current file, so those databases keep opening no
/// matter what the comments do later. Never extend this list: no later runner
/// ever recorded a raw-byte checksum.
const GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21: [&str; 2] = [
    // crates/ah-local-db/migrations/20260921000001_genesis.up.sql (SQLite)
    "0ccf36d4e64963195e0e7dbc47794f4354276a6d74465de14d7be260a140ff49a3a4367bdf2da8db0c4bf9f35cacdc9e",
    // crates/ah-local-db/migrations/postgres/20260921000001_genesis.up.sql (PostgreSQL)
    "9801d5e95123763554538ec792d6b29527a5ea47a503ded45dfab7d33cff0535d16a09bc2913ef8d5928c2daf7a8f3a9",
];

/// The migrations this crate may apply out of order: a pending version below
/// an already-recorded one, which the forward-only runner otherwise refuses as
/// back-dated.
///
/// `20261107000500_spend_ledger` landed on `agents` after
/// `20261111000100_recording_summaries` had already reached released
/// databases, so every database that applied the latter first sees the former
/// as back-dated. The migration cannot be renumbered (its SQL is pinned by the
/// manifest and the databases that recorded it hold its checksum), so the
/// operator tolerated the order on 2026-11-13 as an explicit exception to
/// `docs/Database-Migrations.md` rule 2. Introduced by b963761df1e.
///
/// `20261128000300_task_request_extensions_key` landed on `agents` after
/// `20261129000100_session_responsibilities` had already been applied to the
/// production fleet hub's database (pin 25.3, 2026-11-30), so that database
/// sees it as back-dated. It is a self-contained data rewrite (JSON keys in
/// `sessions.runtime_config` and `scheduled_tasks.target_spec_json`) that
/// depends on no other migration, so applying it after the later one is safe;
/// agent-upgrades allowed exactly this version on 2026-11-30, as a second
/// exception to rule 2.
///
/// Nothing else may be added here without the same explicit decision; any
/// other back-dated migration must still be refused.
pub const BACK_DATED_ALLOWANCE: &[i64] = &[20261107000500, 20261128000300];

/// Everything the shared runner needs to know about this crate's database.
pub const MIGRATION_CONFIG: MigrationConfig<'static> =
    MigrationConfig::new(&LEGACY_PRODUCT_MARKER_TABLES)
        .with_transition(TransitionPolicy::new(&[RawChecksumTransition {
            version: GENESIS_VERSION,
            raw_checksums_hex: &GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21,
        }]))
        .with_back_dated_allowance(BACK_DATED_ALLOWANCE);

impl From<ah_db_migrations::Error> for crate::Error {
    fn from(error: ah_db_migrations::Error) -> Self {
        match error {
            // A filesystem failure while deleting a legacy SQLite file is an
            // environment problem, not a migration-policy one.
            ah_db_migrations::Error::Io { .. } => Self::generic(error.to_string()),
            _ => Self::migration(error.to_string()),
        }
    }
}

/// Classify a SQLite database. See [`SchemaMarkers::classify`].
pub async fn sqlite_schema_generation(
    connection: &mut SqliteConnection,
) -> crate::Result<SchemaGeneration> {
    Ok(ah_db_migrations::sqlite_schema_generation(connection, &MIGRATION_CONFIG).await?)
}

/// Classify the connection's `current_schema()`. See [`SchemaMarkers::classify`].
pub async fn postgres_schema_generation(
    connection: &mut PgConnection,
) -> crate::Result<SchemaGeneration> {
    Ok(ah_db_migrations::postgres_schema_generation(connection, &MIGRATION_CONFIG).await?)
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
    Box::pin(async move {
        ah_db_migrations::run_sqlite_migrations(connection, migrator, &MIGRATION_CONFIG)
            .await
            .map_err(Into::into)
    })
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
    Box::pin(async move {
        ah_db_migrations::run_postgres_migrations(connection, migrator, &MIGRATION_CONFIG)
            .await
            .map_err(Into::into)
    })
}

/// Detect a legacy PostgreSQL database behind `options` and, if it is one, drop
/// and recreate it so the genesis migration can be applied to it. See
/// [`ah_db_migrations::recreate_legacy_postgres_database`] for the mechanics;
/// callers must not hold any connection to the target database while this
/// runs, which is why the open paths call it before building their pools.
pub async fn recreate_legacy_postgres_database(
    options: &PgConnectOptions,
) -> crate::Result<Option<LegacyEvidence>> {
    Ok(ah_db_migrations::recreate_legacy_postgres_database(options, &MIGRATION_CONFIG).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_db_migrations::plan_migrations;
    use sqlx::migrate::{Migration, MigrationType};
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
            checksum: migration_checksum(&migration.sql).to_vec(),
        }
    }

    /// A tracking row as the 2026-09-21 runner wrote it: SQLx's raw-byte hash.
    fn applied_with_raw_byte_checksum(migration: &Migration) -> AppliedMigration {
        AppliedMigration {
            checksum: migration.checksum.to_vec(),
            ..applied(migration, true)
        }
    }

    #[test]
    fn migration_config_is_valid_and_uses_the_default_tracking_table() {
        MIGRATION_CONFIG.validate().expect("valid configuration");
        assert_eq!(MIGRATION_CONFIG.tracking_table, SCHEMA_MIGRATIONS_TABLE);
        assert_eq!(SCHEMA_MIGRATIONS_TABLE, "ah_schema_migrations");
        assert_eq!(
            MIGRATION_CONFIG.legacy_tracking_tables,
            &[LEGACY_SQLX_MIGRATIONS_TABLE]
        );
        assert_eq!(LEGACY_SQLX_MIGRATIONS_TABLE, "_sqlx_migrations");
        assert_eq!(
            MIGRATION_CONFIG.product_marker_tables,
            &["sessions", "tasks"]
        );
    }

    #[test]
    fn plan_upgrades_raw_byte_genesis_checksums_of_the_2026_09_21_runner() {
        let transition = &MIGRATION_CONFIG.transition;
        let genesis = migration(GENESIS_VERSION, "CREATE TABLE a (id TEXT); -- genesis\n");
        let set = migrator(vec![genesis.clone()]);

        // Raw-byte checksum of the current file bytes: accepted and rewritten.
        let plan = plan_migrations(
            &set,
            &[applied_with_raw_byte_checksum(&genesis)],
            transition,
            &[],
        )
        .unwrap();
        assert!(plan.pending.is_empty());
        assert_eq!(
            plan.checksum_upgrades,
            vec![ChecksumUpgrade {
                version: GENESIS_VERSION,
                from: genesis.checksum.to_vec(),
                to: migration_checksum(&genesis.sql),
            }]
        );

        // The raw-byte checksums recorded from the files committed on
        // 2026-09-21 are accepted even though the file has since changed
        // (here: does not resemble them at all).
        for pinned in GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21 {
            let recorded = AppliedMigration {
                checksum: hex::decode(pinned).expect("pinned raw checksum is hex"),
                ..applied(&genesis, true)
            };
            assert_eq!(recorded.checksum.len(), MIGRATION_CHECKSUM_LEN);
            let plan =
                plan_migrations(&set, std::slice::from_ref(&recorded), transition, &[]).unwrap();
            assert_eq!(plan.checksum_upgrades.len(), 1);
            assert_eq!(plan.checksum_upgrades[0].from, recorded.checksum);
            assert_eq!(
                plan.checksum_upgrades[0].to,
                migration_checksum(&genesis.sql)
            );
        }

        // Any other checksum is a modification, transition or not.
        let mut other = applied_with_raw_byte_checksum(&genesis);
        other.checksum[47] ^= 0x01;
        let error = plan_migrations(&set, &[other], transition, &[]).unwrap_err().to_string();
        assert!(error.contains("has been modified"), "{error}");

        // Only genesis is eligible: a later migration recorded with a raw-byte
        // checksum can only come from a tampered tracking table.
        let later = migration(GENESIS_VERSION + 1, "CREATE TABLE b (id TEXT); -- later\n");
        let set = migrator(vec![genesis.clone(), later.clone()]);
        let error = plan_migrations(
            &set,
            &[
                applied(&genesis, true),
                applied_with_raw_byte_checksum(&later),
            ],
            transition,
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("has been modified"), "{error}");
    }

    #[test]
    fn pinned_raw_byte_genesis_checksums_are_well_formed_and_distinct() {
        for pinned in GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21 {
            assert_eq!(pinned.len(), MIGRATION_CHECKSUM_LEN * 2, "{pinned}");
            assert!(pinned.bytes().all(|b| b.is_ascii_hexdigit()), "{pinned}");
        }
        assert_ne!(
            GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21[0],
            GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21[1]
        );
        assert_eq!(
            MIGRATION_CONFIG
                .transition
                .for_version(GENESIS_VERSION)
                .map(|t| t.raw_checksums_hex),
            Some(&GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21[..])
        );
        assert!(MIGRATION_CONFIG.transition.for_version(GENESIS_VERSION + 1).is_none());
    }

    #[test]
    fn runner_errors_map_onto_this_crate_error_variants() {
        let policy: crate::Error = ah_db_migrations::Error::History("x".into()).into();
        assert!(matches!(policy, crate::Error::Migration { .. }));
        assert_eq!(policy.to_string(), "Migration error: x");
        let io: crate::Error = ah_db_migrations::Error::Io {
            context: "unlink".into(),
            source: std::io::Error::other("denied"),
        }
        .into();
        assert!(matches!(io, crate::Error::Generic(_)));
        assert_eq!(io.to_string(), "Generic database error: unlink: denied");
    }
}
