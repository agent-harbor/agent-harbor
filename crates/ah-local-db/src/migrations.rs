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
//!
//! # What the checksum covers
//!
//! SQLx hashes the raw bytes of a migration file, so a comment-only edit is
//! indistinguishable from a schema change: after commit 401c94800 reworded
//! comments in an issued migration, every installation refused to open ("was
//! previously applied but has been modified"). The policy since 2026-09-22 is
//! that the *meat* of a migration is immutable while its explanatory comments
//! may change, so the checksum recorded in [`SCHEMA_MIGRATIONS_TABLE`] and
//! validated on every open is [`migration_checksum`]: the SHA-384 of
//! [`normalize_migration_sql`], never of the raw file. SQLx's raw-byte
//! `Migration::checksum` is only consulted for the one-time transition from
//! databases created by the 2026-09-21 runner (see [`ChecksumUpgrade`]).

use sha2::{Digest, Sha384};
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

// ---------------------------------------------------------------------------
// Checksums
// ---------------------------------------------------------------------------

/// Length in bytes of a migration checksum (SHA-384).
pub const MIGRATION_CHECKSUM_LEN: usize = 48;

/// Version of the genesis migration of both backends: the only migration the
/// 2026-09-21 runner could have recorded with a raw-byte checksum.
pub const GENESIS_VERSION: i64 = 20260921000001;

/// Raw-byte SHA-384 (hex) of the genesis **up** files exactly as committed in
/// eba16fe9d5, i.e. the checksums the 2026-09-21 runner recorded in
/// [`SCHEMA_MIGRATIONS_TABLE`] for the day it hashed raw bytes. The transition
/// in [`plan_migrations`] accepts them for [`GENESIS_VERSION`] even after a
/// comment-only edit changes the raw bytes of the current file, so those
/// databases keep opening no matter what the comments do later. Never extend
/// this list: no later runner ever recorded a raw-byte checksum.
const GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21: [&str; 2] = [
    // crates/ah-local-db/migrations/20260921000001_genesis.up.sql (SQLite)
    "0ccf36d4e64963195e0e7dbc47794f4354276a6d74465de14d7be260a140ff49a3a4367bdf2da8db0c4bf9f35cacdc9e",
    // crates/ah-local-db/migrations/postgres/20260921000001_genesis.up.sql (PostgreSQL)
    "9801d5e95123763554538ec792d6b29527a5ea47a503ded45dfab7d33cff0535d16a09bc2913ef8d5928c2daf7a8f3a9",
];

/// Whitespace outside literals: the ASCII set both SQLite and PostgreSQL skip
/// between tokens (SQLite additionally treats `\v` as space; PostgreSQL would
/// reject it, so including it can only make two invalid files compare equal).
/// Deliberately not Unicode whitespace, so the Python port in
/// `scripts/hooks/check-migrations-append-only.py` cannot drift from this.
const SQL_WHITESPACE: [u8; 6] = [b' ', b'\t', b'\n', b'\r', 0x0b, 0x0c];

/// A byte that can continue an unquoted identifier in PostgreSQL or SQLite:
/// ASCII alphanumerics, `_`, `$` (PostgreSQL) and every non-ASCII byte
/// (PostgreSQL allows letters with diacritics; SQLite allows any byte >= 0x80).
/// Used to decide whether an `E` or `$` starts a literal or ends an identifier.
fn continues_identifier(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80
}

/// Reduce a migration file to the text the database engine actually executes:
/// comments removed and inter-token whitespace canonicalized, with every
/// literal and quoted identifier preserved byte for byte.
///
/// This is the definition of "the meat" of a migration. Two files with the
/// same normalized form apply the same schema, so a change that leaves it
/// unchanged is by definition a comment or formatting edit and is allowed on
/// a committed migration (`docs/Database-Migrations.md`). The rules are
/// intentionally simple, backend-agnostic and byte-oriented, so the Python
/// port in `scripts/hooks/check-migrations-append-only.py` can implement them
/// verbatim; the shared corpus `tests/fixtures/sql-normalization/` proves both
/// implementations agree. Whenever the two lexers disagree on a construct, the
/// rule chosen is the one that classifies *more* text as immutable, never
/// less: a misclassification can then only refuse a harmless edit, never admit
/// a harmful one.
///
/// Outside literals:
///
/// * `-- ...` is a comment up to (not including) the end of the line;
/// * `/* ... */` is a comment up to the **first** `*/`. Block comments do not
///   nest: PostgreSQL nests them, SQLite does not, and the non-nesting rule is
///   the conservative one — text PostgreSQL would treat as the tail of a nested
///   comment is still treated as meat here, whereas the nesting rule would let
///   text SQLite executes be edited as if it were a comment. An unterminated
///   `/*` comments out the rest of the file (SQLite semantics; PostgreSQL would
///   reject the file, so nothing valid is affected);
/// * a comment counts as whitespace, and every run of whitespace (space, tab,
///   LF, CR, VT, FF) becomes exactly one space; leading and trailing
///   whitespace is removed. Nothing else is touched: keyword case, quoting
///   style and punctuation spacing all remain part of the meat.
///
/// Literals and quoted identifiers are copied verbatim, comment markers and
/// whitespace included:
///
/// * `'...'` with `''` as the escaped quote (both backends);
/// * `E'...'` / `e'...'` PostgreSQL escape strings, where a backslash escapes
///   the next byte (`\'` does not end the string) and `''` is still an escaped
///   quote. The prefix is only recognized when the `E` does not continue an
///   identifier (`CASE'x'` is the keyword `CASE` followed by a plain string);
/// * `$$...$$` and `$tag$...$tag$` PostgreSQL dollar quoting, where the tag is
///   `[A-Za-z_][A-Za-z0-9_]*` and the string ends at the first occurrence of the
///   same `$tag$`; a `$` that continues an identifier (`a$b$`) is not a tag.
///   Function bodies are dollar-quoted, so a comment *inside* a PL/pgSQL body
///   is part of the meat — the body is stored in the catalog and a changed
///   comment there really does change the database;
/// * `"..."` with `""` (both backends), `` `...` `` with ``` `` ``` and `[...]`
///   (SQLite's alternative identifier quotes; harmless for PostgreSQL, where
///   `[...]` only appears in array subscripts and is then merely kept
///   verbatim);
/// * an unterminated literal runs to the end of the file.
///
/// Known limitation, deliberately accepted: PostgreSQL joins two string
/// constants separated by a *newline* (`'a'\n'b'`) but not by a space; the
/// normalizer maps both to `'a' 'b'`, so such a reformat is judged
/// comment-only even though the second form fails to apply. Both genesis
/// equivalence tests apply the file, so the tree cannot carry it for long.
pub fn normalize_migration_sql(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let n = bytes.len();
    let mut out: Vec<u8> = Vec::with_capacity(n);
    // Whitespace or a comment was seen since the last emitted byte; it is
    // flushed as one space when the next token starts, and dropped at the
    // edges of the file.
    let mut pending_space = false;
    let mut i = 0;

    // Copy `bytes[start..end]` as the start of a token.
    let emit = |out: &mut Vec<u8>, pending_space: &mut bool, start: usize, end: usize| {
        if *pending_space && !out.is_empty() {
            out.push(b' ');
        }
        *pending_space = false;
        out.extend_from_slice(&bytes[start..end]);
    };

    // Index just past the closing quote of a `q`-delimited literal starting at
    // `start`, where `qq` is an escaped quote; `n` if unterminated.
    let end_of_doubled_quote = |start: usize, q: u8| -> usize {
        let mut j = start + 1;
        while j < n {
            if bytes[j] == q {
                if j + 1 < n && bytes[j + 1] == q {
                    j += 2;
                    continue;
                }
                return j + 1;
            }
            j += 1;
        }
        n
    };

    // Index just past the closing quote of an `E'...'` string whose opening
    // quote is at `quote`.
    let end_of_escape_string = |quote: usize| -> usize {
        let mut j = quote + 1;
        while j < n {
            match bytes[j] {
                b'\\' => j += 2,
                b'\'' => {
                    if j + 1 < n && bytes[j + 1] == b'\'' {
                        j += 2;
                        continue;
                    }
                    return j + 1;
                }
                _ => j += 1,
            }
        }
        n
    };

    // If a dollar-quote tag starts at `start`, the index just past it.
    let dollar_tag_end = |start: usize| -> Option<usize> {
        let mut j = start + 1;
        if j < n && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
            j += 1;
            while j < n && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
        }
        (j < n && bytes[j] == b'$').then_some(j + 1)
    };

    let find = |needle: &[u8], from: usize| -> Option<usize> {
        (from..n.saturating_sub(needle.len() - 1)).find(|&k| bytes[k..].starts_with(needle))
    };

    while i < n {
        let byte = bytes[i];
        let next = bytes.get(i + 1).copied();
        let after_identifier = i > 0 && continues_identifier(bytes[i - 1]);
        let dollar_tag_end =
            (byte == b'$' && !after_identifier).then(|| dollar_tag_end(i)).flatten();
        if SQL_WHITESPACE.contains(&byte) {
            pending_space = true;
            i += 1;
        } else if byte == b'-' && next == Some(b'-') {
            pending_space = true;
            i = find(b"\n", i + 2).unwrap_or(n);
        } else if byte == b'/' && next == Some(b'*') {
            pending_space = true;
            i = find(b"*/", i + 2).map_or(n, |k| k + 2);
        } else if byte == b'\'' || byte == b'"' || byte == b'`' {
            let end = end_of_doubled_quote(i, byte);
            emit(&mut out, &mut pending_space, i, end);
            i = end;
        } else if byte == b'[' {
            let end = find(b"]", i + 1).map_or(n, |k| k + 1);
            emit(&mut out, &mut pending_space, i, end);
            i = end;
        } else if (byte == b'E' || byte == b'e') && next == Some(b'\'') && !after_identifier {
            let end = end_of_escape_string(i + 1);
            emit(&mut out, &mut pending_space, i, end);
            i = end;
        } else if let Some(tag_end) = dollar_tag_end {
            let tag = &bytes[i..tag_end];
            let end = find(tag, tag_end).map_or(n, |k| k + tag.len());
            emit(&mut out, &mut pending_space, i, end);
            i = end;
        } else {
            emit(&mut out, &mut pending_space, i, i + 1);
            i += 1;
        }
    }
    // Only ASCII bytes are ever dropped or inserted, so multi-byte sequences
    // are copied whole and the result is valid UTF-8.
    String::from_utf8(out).expect("normalization preserves UTF-8")
}

/// The checksum the runner records for a migration and validates on every
/// open: SHA-384 of [`normalize_migration_sql`], so only the meat counts.
pub fn migration_checksum(sql: &str) -> [u8; MIGRATION_CHECKSUM_LEN] {
    Sha384::digest(normalize_migration_sql(sql).as_bytes()).into()
}

/// [`migration_checksum`] as lowercase hex, the form used in
/// `tests/fixtures/migration_checksums.sha384`.
pub fn migration_checksum_hex(sql: &str) -> String {
    hex::encode(migration_checksum(sql))
}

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

/// A tracking row still carrying the raw-byte checksum the 2026-09-21 runner
/// recorded, to be rewritten to the normalized checksum before use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecksumUpgrade {
    pub version: i64,
    /// The recorded (raw-byte) checksum; the rewrite is conditioned on it so a
    /// row another process already upgraded is left alone.
    pub from: Vec<u8>,
    /// [`migration_checksum`] of the embedded file.
    pub to: [u8; MIGRATION_CHECKSUM_LEN],
}

/// What a runner has to do to bring a database's history up to date.
#[derive(Debug, Default)]
pub struct MigrationPlan<'m> {
    /// Rows to rewrite first (the one-time raw-byte → normalized transition).
    pub checksum_upgrades: Vec<ChecksumUpgrade>,
    /// Up migrations still to apply, in version order.
    pub pending: Vec<&'m Migration>,
}

/// Whether a recorded checksum is the raw-byte SHA-384 the 2026-09-21 runner
/// wrote for `migration` — either of the file as embedded right now (its bytes
/// unchanged since) or of the genesis file as it was committed that day
/// ([`GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21`], which survives later comment
/// edits). Only the genesis version is eligible: it was the sole migration
/// that runner ever applied.
fn is_transitional_raw_byte_checksum(migration: &Migration, recorded: &[u8]) -> bool {
    if migration.version != GENESIS_VERSION {
        return false;
    }
    if recorded == migration.checksum.as_ref() {
        return true;
    }
    let recorded_hex = hex::encode(recorded);
    GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21.contains(&recorded_hex.as_str())
}

/// Validate the recorded history against the embedded migration set and return
/// the work left: checksum rows to upgrade and the up migrations that still
/// have to be applied, in version order.
///
/// This is the pure core of the runner and mirrors SQLx's own checks so the
/// failure modes stay familiar:
///
/// * a row with `success = false` means a migration was interrupted midway
///   (SQLite and PostgreSQL both roll the DDL back, so this only happens when
///   the tracking row itself was written outside the runner) — refused;
/// * a recorded version the binary does not know — refused ("missing");
/// * a recorded checksum that differs from [`migration_checksum`] of the
///   embedded file — refused ("modified"), with one exception: a genesis row
///   that carries the raw-byte checksum of the 2026-09-21 runner is scheduled
///   for rewrite instead (see [`is_transitional_raw_byte_checksum`]). Such a
///   database is provably on the committed genesis, and the alternative —
///   treating it as legacy and recreating it — would destroy a day-old
///   database for a change in bookkeeping;
/// * a pending migration numbered below an applied one — refused, because the
///   migration policy is forward-only and a back-dated file would otherwise run
///   against a schema newer than the one it was written for.
pub fn plan_migrations<'m>(
    migrator: &'m Migrator,
    applied: &[AppliedMigration],
) -> crate::Result<MigrationPlan<'m>> {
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

    let mut plan = MigrationPlan::default();
    for record in applied {
        let Some(migration) = known_up(record.version) else {
            return Err(crate::Error::migration(format!(
                "migration {} was previously applied but is missing in the resolved migrations",
                record.version
            )));
        };
        let expected = migration_checksum(&migration.sql);
        if record.checksum.as_slice() == expected {
            continue;
        }
        if is_transitional_raw_byte_checksum(migration, &record.checksum) {
            plan.checksum_upgrades.push(ChecksumUpgrade {
                version: record.version,
                from: record.checksum.clone(),
                to: expected,
            });
            continue;
        }
        return Err(crate::Error::migration(format!(
            "migration {} was previously applied but has been modified (its normalized SQL no \
             longer hashes like the recorded checksum; comments may change, the schema \
             statements may not — see docs/Database-Migrations.md)",
            record.version
        )));
    }

    let max_applied = applied.iter().map(|record| record.version).max();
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
        plan.pending.push(migration);
    }
    Ok(plan)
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
            let checksum: &[u8] = &migration_checksum(&migration.sql);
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

/// Generate the per-backend "rewrite one raw-byte checksum row" routine of the
/// 2026-09-21 → normalized-checksum transition. A macro for the same reason as
/// [`define_apply_in_transaction`]. The update is conditioned on the recorded
/// checksum, so it is idempotent and safe against a concurrent opener that
/// already rewrote the row (both callers hold the migration lock anyway).
macro_rules! define_upgrade_checksum {
    ($name:ident, $connection:ty, $backend:literal) => {
        async fn $name(
            connection: &mut $connection,
            upgrade: &ChecksumUpgrade,
            update_sql: &str,
        ) -> crate::Result<()> {
            let to: &[u8] = &upgrade.to;
            let from: &[u8] = &upgrade.from;
            let result = sqlx::query(update_sql)
                .bind(to)
                .bind(upgrade.version)
                .bind(from)
                .execute(&mut *connection)
                .await
                .map_err(|error| {
                    migration_failure(
                        &format!(
                            "failed to rewrite the recorded checksum of migration {}",
                            upgrade.version
                        ),
                        error,
                    )
                })?;
            if result.rows_affected() != 1 {
                return Err(crate::Error::migration(format!(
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
                    " migration checksum from the raw-byte form of the 2026-09-21 runner to \
                     the normalized form (one-time transition, docs/Database-Migrations.md)"
                )
            );
            Ok(())
        }
    };
}

define_upgrade_checksum!(upgrade_sqlite_checksum, SqliteConnection, "SQLite");
define_upgrade_checksum!(upgrade_postgres_checksum, PgConnection, "PostgreSQL");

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
    let plan = plan_migrations(migrator, &applied)?;
    let update = format!(
        "UPDATE {SCHEMA_MIGRATIONS_TABLE} SET checksum = ? WHERE version = ? AND checksum = ?"
    );
    for upgrade in &plan.checksum_upgrades {
        upgrade_sqlite_checksum(connection, upgrade, &update).await?;
    }
    let record = format!(
        "INSERT INTO {SCHEMA_MIGRATIONS_TABLE} \
             (version, description, success, checksum, execution_time) \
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
    let plan = plan_migrations(migrator, &applied)?;
    let update = format!(
        "UPDATE {SCHEMA_MIGRATIONS_TABLE} SET checksum = $1 WHERE version = $2 AND checksum = $3"
    );
    for upgrade in &plan.checksum_upgrades {
        upgrade_postgres_checksum(connection, upgrade, &update).await?;
    }
    let record = format!(
        "INSERT INTO {SCHEMA_MIGRATIONS_TABLE} \
             (version, description, success, checksum, execution_time) \
         VALUES ($1, $2, TRUE, $3, $4)"
    );
    for migration in plan.pending {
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

    fn pending_versions(plan: &MigrationPlan<'_>) -> Vec<i64> {
        plan.pending.iter().map(|m| m.version).collect()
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
        let plan = plan_migrations(&set, &[applied(&first, true)]).unwrap();
        assert_eq!(pending_versions(&plan), vec![2]);
        assert!(plan.checksum_upgrades.is_empty());
        let none = plan_migrations(&set, &[applied(&first, true), applied(&second, true)]).unwrap();
        assert!(none.pending.is_empty());
        assert!(none.checksum_upgrades.is_empty());
    }

    #[test]
    fn plan_refuses_modified_missing_dirty_and_back_dated_history() {
        let first = migration(1, "SELECT 1");
        let second = migration(2, "SELECT 2");
        let set = migrator(vec![first.clone(), second.clone()]);

        let mut modified = applied(&first, true);
        modified.checksum[0] ^= 0xff;
        let error = plan_migrations(&set, &[modified]).unwrap_err().to_string();
        assert!(error.contains("has been modified"), "{error}");

        let unknown = AppliedMigration {
            version: 3,
            description: "unknown".into(),
            success: true,
            checksum: vec![],
        };
        let error = plan_migrations(&set, &[unknown]).unwrap_err().to_string();
        assert!(
            error.contains("missing in the resolved migrations"),
            "{error}"
        );

        let error = plan_migrations(&set, &[applied(&first, false)]).unwrap_err().to_string();
        assert!(error.contains("partially applied"), "{error}");

        // Version 1 pending while version 2 is applied: back-dated, refused.
        let error = plan_migrations(&set, &[applied(&second, true)]).unwrap_err().to_string();
        assert!(error.contains("back-dated"), "{error}");
    }

    #[test]
    fn plan_compares_normalized_sql_so_comment_edits_are_not_modifications() {
        // The row was recorded from the file before its comments were reworded.
        let issued = migration(1, "-- original wording\nCREATE TABLE a (id TEXT);\n");
        let reworded = migration(
            1,
            "/* new wording */\nCREATE   TABLE a\n  (id TEXT); -- trailing note\n",
        );
        assert_ne!(issued.checksum, reworded.checksum, "raw bytes differ");
        let set = migrator(vec![reworded]);
        let plan = plan_migrations(&set, &[applied(&issued, true)]).unwrap();
        assert!(plan.pending.is_empty());
        assert!(plan.checksum_upgrades.is_empty());

        // Changing the meat is still refused.
        let meat = migration(1, "-- original wording\nCREATE TABLE a (id INTEGER);\n");
        let error = plan_migrations(&migrator(vec![meat]), &[applied(&issued, true)])
            .unwrap_err()
            .to_string();
        assert!(error.contains("has been modified"), "{error}");
        assert!(error.contains("comments may change"), "{error}");
    }

    #[test]
    fn plan_upgrades_raw_byte_genesis_checksums_of_the_2026_09_21_runner() {
        let genesis = migration(GENESIS_VERSION, "CREATE TABLE a (id TEXT); -- genesis\n");
        let set = migrator(vec![genesis.clone()]);

        // Raw-byte checksum of the current file bytes: accepted and rewritten.
        let plan = plan_migrations(&set, &[applied_with_raw_byte_checksum(&genesis)]).unwrap();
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
            let plan = plan_migrations(&set, std::slice::from_ref(&recorded)).unwrap();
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
        let error = plan_migrations(&set, &[other]).unwrap_err().to_string();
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
    }

    #[test]
    fn normalization_strips_comments_and_collapses_whitespace() {
        assert_eq!(normalize_migration_sql(""), "");
        assert_eq!(normalize_migration_sql("   \n\t "), "");
        assert_eq!(normalize_migration_sql("-- only a comment"), "");
        assert_eq!(normalize_migration_sql("/* only */"), "");
        assert_eq!(
            normalize_migration_sql("  SELECT\t1 ;\r\n\r\n-- c\nSELECT   2;\n"),
            "SELECT 1 ; SELECT 2;"
        );
        assert_eq!(normalize_migration_sql("a/*x*/b"), "a b");
        assert_eq!(normalize_migration_sql("a--x\nb"), "a b");
        assert_eq!(normalize_migration_sql("a /* multi\nline */ b"), "a b");
        // Unterminated block comment: the rest of the file is a comment.
        assert_eq!(normalize_migration_sql("a /* never closed\nb"), "a");
        // Block comments do not nest (SQLite semantics, the conservative choice).
        assert_eq!(normalize_migration_sql("a /* x /* y */ z */ b"), "a z */ b");
        // Keyword case and punctuation spacing are meat.
        assert_ne!(
            normalize_migration_sql("CREATE TABLE a (id TEXT)"),
            normalize_migration_sql("create table a (id TEXT)")
        );
        assert_ne!(
            normalize_migration_sql("CREATE TABLE a (id TEXT)"),
            normalize_migration_sql("CREATE TABLE a(id TEXT)")
        );
        // Multi-byte content survives byte-oriented scanning.
        assert_eq!(
            normalize_migration_sql("SELECT 'ünïcödé' -- ü\n"),
            "SELECT 'ünïcödé'"
        );
    }

    #[test]
    fn normalization_preserves_literals_and_quoted_identifiers_verbatim() {
        // `--` and `/*` inside string literals are not comments.
        assert_eq!(
            normalize_migration_sql("SELECT '-- not a comment'"),
            "SELECT '-- not a comment'"
        );
        assert_eq!(
            normalize_migration_sql("SELECT '/* nor */ this'"),
            "SELECT '/* nor */ this'"
        );
        // `''` escapes a quote; whitespace inside stays.
        assert_eq!(
            normalize_migration_sql("SELECT 'it''s  -- still\tone' -- gone"),
            "SELECT 'it''s  -- still\tone'"
        );
        // Quoted identifiers, all three SQLite styles.
        assert_eq!(
            normalize_migration_sql("SELECT \"a -- b\"\"c\""),
            "SELECT \"a -- b\"\"c\""
        );
        assert_eq!(
            normalize_migration_sql("SELECT `a -- b`"),
            "SELECT `a -- b`"
        );
        assert_eq!(
            normalize_migration_sql("SELECT [a -- b]"),
            "SELECT [a -- b]"
        );
        // Dollar quoting, anonymous and tagged; the body keeps its comments.
        assert_eq!(
            normalize_migration_sql("AS $$\n  -- inside\n  RETURN 1;\n$$;"),
            "AS $$\n  -- inside\n  RETURN 1;\n$$;"
        );
        assert_eq!(
            normalize_migration_sql("AS $fn$ a $$ -- b $fn$ -- c"),
            "AS $fn$ a $$ -- b $fn$"
        );
        // A `$` continuing an identifier is not a tag.
        assert_eq!(normalize_migration_sql("SELECT a$b$ -- c"), "SELECT a$b$");
        // E-strings: a backslash-escaped quote does not end the string.
        assert_eq!(
            normalize_migration_sql("SELECT E'a\\'b -- c' -- d"),
            "SELECT E'a\\'b -- c'"
        );
        assert_eq!(
            normalize_migration_sql("SELECT e'x\\\\' -- d"),
            "SELECT e'x\\\\'"
        );
        // `CASE'x'`: the E continues an identifier, so it is a plain string.
        assert_eq!(normalize_migration_sql("CASE'a\\' -- x"), "CASE'a\\'");
        // Unterminated literal: the rest of the file is the literal.
        assert_eq!(
            normalize_migration_sql("SELECT 'open -- x\n"),
            "SELECT 'open -- x\n"
        );
    }

    #[test]
    fn checksum_is_stable_under_comment_edits_only() {
        let a = "CREATE TABLE a (id TEXT); -- v1\n";
        let b = "/* v2 */\nCREATE TABLE a (id TEXT);\n";
        let c = "CREATE TABLE a (id TEXT, x INT); -- v1\n";
        assert_eq!(migration_checksum(a), migration_checksum(b));
        assert_ne!(migration_checksum(a), migration_checksum(c));
        assert_eq!(
            migration_checksum_hex(a),
            hex::encode(migration_checksum(a))
        );
        assert_eq!(migration_checksum_hex(a).len(), MIGRATION_CHECKSUM_LEN * 2);
        // Sanity: the recorded checksum is not SQLx's raw-byte one.
        assert_ne!(
            migration_checksum(a).as_slice(),
            migration(1, a).checksum.as_ref()
        );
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
