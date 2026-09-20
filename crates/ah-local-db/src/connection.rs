// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database connection management with sqlx.
//!
//! This module provides database connection pooling and configuration for both
//! SQLite and PostgreSQL backends. The backend is selected automatically based
//! on the database URL format.
//!
//! # PostgreSQL Production Configuration
//!
//! For production PostgreSQL deployments, this module supports:
//! - SSL/TLS encryption with configurable modes (prefer, require, verify-ca, verify-full)
//! - Connection pool tuning (min/max connections, timeouts)
//! - Statement timeout configuration
//! - Health check functionality for monitoring
//!
//! See `PostgresConfig` for production-specific settings.
//!
//! # Security Notes
//!
//! - In production mode (`require_ssl = true`), non-SSL connections are rejected
//! - SSL certificates can be verified via `SslMode::VerifyCa` or `SslMode::VerifyFull`
//! - Connection strings should never be logged with credentials included

use fs2::FileExt;
use sha2::{Digest, Sha384};
use sqlx::{
    Any, AnyPool, ConnectOptions, Connection, Transaction,
    any::{AnyConnectOptions, AnyPoolOptions, install_default_drivers},
    migrate::{Migration, Migrator},
    postgres::{PgConnectOptions, PgPool, PgPoolOptions, PgSslMode},
    sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions},
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Once};
use std::time::Duration;

// Ensure sqlx drivers are installed exactly once
static INSTALL_DRIVERS: Once = Once::new();

const SQLITE_MIGRATION_ACQUIRE_TIMEOUT_FLOOR_SECS: u64 = 240;
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(60);
/// Durability policy for every physical SQLite connection this crate opens.
///
/// `synchronous = FULL`, not `NORMAL`. A session supervision obligation that
/// this process has acknowledged must still be there after the *machine* dies,
/// not merely after this process exits. Under WAL, `NORMAL` does not fsync the
/// WAL on each commit, so an OS crash or power loss can lose transactions that
/// were already reported as committed — the documentation states this outright
/// ("a transaction committed in WAL mode with synchronous=NORMAL might roll
/// back following a power loss or system crash"). `FULL` syncs the WAL on every
/// commit, which is the guarantee the supervision ledger is built on. The cost
/// is one fsync per write transaction, paid by every SQLite user of this crate;
/// that is accepted deliberately, because a supervision obligation that can
/// vanish is worse than a slower one. Batch writes into fewer transactions
/// rather than relaxing this.
///
/// `fullfsync = ON` escalates those syncs to macOS `F_FULLFSYNC`, which asks the
/// drive to flush its own write cache rather than only the OS page cache. It is
/// effective on macOS/HFS+/APFS only; on Windows and Linux the pragma is
/// accepted and reads back as enabled but has no effect. It is set
/// unconditionally so the policy is one value everywhere and is readable as
/// such, instead of being platform-conditional configuration.
///
/// `journal_mode` is deliberately absent: file databases inherit the persistent
/// WAL mode established once under the migration lock, and in-memory databases
/// must keep their native MEMORY journal.
///
/// <https://www.sqlite.org/pragma.html#pragma_synchronous>
/// <https://www.sqlite.org/pragma.html#pragma_fullfsync>
const SQLITE_RUNTIME_CONNECTION_PRAGMAS: [(&str, &str); 4] = [
    ("busy_timeout", "PRAGMA busy_timeout = 60000"),
    ("synchronous", "PRAGMA synchronous = FULL"),
    ("fullfsync", "PRAGMA fullfsync = ON"),
    ("wal_autocheckpoint", "PRAGMA wal_autocheckpoint = 100"),
];

#[derive(Debug, Clone, Copy)]
struct MigrationChecksumRewrite {
    version: i64,
    description: &'static str,
    label: &'static str,
    legacy_sqlite_checksum_hex: &'static str,
    legacy_postgres_checksum_hex: &'static str,
    current_sqlite_sql: &'static [u8],
    current_postgres_sql: &'static [u8],
}

impl MigrationChecksumRewrite {
    fn legacy_sqlite_checksum(self) -> Vec<u8> {
        decode_checksum_hex(self.legacy_sqlite_checksum_hex)
    }

    fn legacy_postgres_checksum(self) -> Vec<u8> {
        decode_checksum_hex(self.legacy_postgres_checksum_hex)
    }

    fn current_sqlite_checksum(self) -> Vec<u8> {
        sha384_checksum(self.current_sqlite_sql)
    }

    fn current_postgres_checksum(self) -> Vec<u8> {
        sha384_checksum(self.current_postgres_sql)
    }
}

const PLATFORM_SCHEMA_REWRITE: MigrationChecksumRewrite = MigrationChecksumRewrite {
    version: 20260419000001,
    description: "platform schema",
    label: "platform-schema",
    legacy_sqlite_checksum_hex: "c171123d554f55bd8c0ca9f8b15eb32c42d9f42e023a4908ebf1912e6fe843298b4219f0a3a1587e834ba77252a38cdc",
    legacy_postgres_checksum_hex: "eb7044191bf2a53327c2eb4525f6e4b454d562025e99875ca2c30ecc2b7f16617768bea76c0af15392c4818e3415d113",
    current_sqlite_sql: include_bytes!("../migrations/20260419000001_platform_schema.up.sql"),
    current_postgres_sql: include_bytes!(
        "../migrations/postgres/20260419000001_platform_schema.up.sql"
    ),
};

const VAULT_DEVICES_REWRITE: MigrationChecksumRewrite = MigrationChecksumRewrite {
    version: 20260616000001,
    description: "add vault devices",
    label: "vault-devices",
    legacy_sqlite_checksum_hex: "7b9b9763ac26f440161fd8cf8c485dcccb0d5489fe68bb331dae0fdd9c6130d97e918b81500dfb9bffdb5b0ec87652e0",
    legacy_postgres_checksum_hex: "4cc6f9c050e17536f6acc705e0cc2cdef1d29f4f0cd0f4f096ea5786b23a3ead77de06d161788e5cf08564ff8efea99d",
    current_sqlite_sql: include_bytes!("../migrations/20260616000001_add_vault_devices.up.sql"),
    current_postgres_sql: include_bytes!(
        "../migrations/postgres/20260616000001_add_vault_devices.up.sql"
    ),
};

const VAULT_OBJECTS_REWRITE: MigrationChecksumRewrite = MigrationChecksumRewrite {
    version: 20260616000002,
    description: "add vault objects",
    label: "vault-objects",
    legacy_sqlite_checksum_hex: "c643c392257f0c019b89a0e56d439b25cdc427f4912ef5c293b7f82b6757ac5d5c7f2cc120fc25a3c98bfed8729a1f41",
    legacy_postgres_checksum_hex: "151c1dcfa118bf934444f8cc0ddad615a22d46b99b111359d31a48140515737b53fe9525e9899cd3f821372bbd22415a",
    current_sqlite_sql: include_bytes!("../migrations/20260616000002_add_vault_objects.up.sql"),
    current_postgres_sql: include_bytes!(
        "../migrations/postgres/20260616000002_add_vault_objects.up.sql"
    ),
};

/// `20260903000001_add_session_supervision_ledger` shipped with a BACK-DATED
/// version: it entered the tree on 2026-09-18 (commit 2680732463) numbered
/// below `20260914000001_rename_session_agentharborfs_branch`, which had
/// entered it on 2026-09-14 (commit 942626f6c6). Its trailing legacy backfill
/// read `sessions.agentfs_branch_id`, so on every installation that upgraded
/// between those two dates — rename applied, supervision ledger still pending —
/// the next upgrade ran the lower, still-pending version against the renamed
/// schema and aborted with `no such column: agentfs_branch_id`. That failure is
/// raised by `Database::open`, so the local state database could not be opened
/// at all and the CLI was unusable.
///
/// The repair is structural rather than conditional, because SQLite migrations
/// cannot branch on a column name: the backfill moved to
/// `20260919000001_backfill_legacy_session_obligations`, which sorts strictly
/// after the rename and therefore always sees `agentharborfs_branch_id`.
///
/// Relocating it changed this file's bytes, so databases that DID apply the
/// original (anything created fresh from 2026-09-18 onward, where the two
/// migrations ran in version order and the old backfill succeeded) hold its
/// original SHA-384 in `_sqlx_migrations`. This entry rewrites exactly that one
/// recorded checksum to the current one before the migrator validates it, which
/// is the same mechanism the platform-schema and vault rewrites below use. Any
/// other recorded checksum is left untouched and still fails closed.
const SESSION_SUPERVISION_LEDGER_REWRITE: MigrationChecksumRewrite = MigrationChecksumRewrite {
    version: 20260903000001,
    description: "add session supervision ledger",
    label: "session-supervision-ledger",
    legacy_sqlite_checksum_hex: "84680d2fc66d358ed7fbd99eda6acdcfa95ad559fd8356565e6d78c111e264d8e59837017043deee7b1022222f73486d",
    legacy_postgres_checksum_hex: "ee945a63ebcf0e02260fd2de20ceb0cb1d671a7ac59225d33cad64356f2260bcaee910185c6e377b3a77f30919ff2ded",
    current_sqlite_sql: include_bytes!(
        "../migrations/20260903000001_add_session_supervision_ledger.up.sql"
    ),
    current_postgres_sql: include_bytes!(
        "../migrations/postgres/20260903000001_add_session_supervision_ledger.up.sql"
    ),
};

const KNOWN_MIGRATION_CHECKSUM_REWRITES: &[MigrationChecksumRewrite] = &[
    PLATFORM_SCHEMA_REWRITE,
    VAULT_DEVICES_REWRITE,
    VAULT_OBJECTS_REWRITE,
    SESSION_SUPERVISION_LEDGER_REWRITE,
];

/// A whole manifest of recorded checksums that must be rewritten to the current
/// checksum of the same migration, keyed by migration filename.
///
/// This is the data-driven counterpart of [`MigrationChecksumRewrite`]. A
/// hand-written constant per version is the right shape when one or two files
/// were deliberately changed; it is the wrong shape when a mechanical edit
/// touched dozens of files at once, because each constant is another place for
/// one file to be forgotten. Here the migration set, not this source file, is
/// the source of truth for the *current* checksum: every entry is resolved
/// against the compiled-in migrator at open time, and the manifest only records
/// the *old* checksum that deployed databases hold.
///
/// Per-backend tables are the point, not a limitation: a version can exist in
/// only one of the two migration directories (`20260608000001` is SQLite-only,
/// `20260709000001` was rewritten on PostgreSQL only), and a byte state that
/// SQLx recorded for one backend says nothing about the other.
#[derive(Debug, Clone, Copy)]
struct RecordedChecksumRewriteManifest {
    /// Label used in log lines and errors; names the commit whose bytes the
    /// recorded checksums came from.
    manifest_name: &'static str,
    manifest: &'static str,
    /// SHA-384 of `manifest` itself. The manifest decides which recorded
    /// checksums are rewritten, so an edited manifest must fail every open
    /// rather than silently accept different history.
    manifest_sha384: &'static str,
    entries: usize,
}

/// Commit 401c94800 ("refactor(specs): restructure specs directory",
/// 2026-09-18) rewrote `-- Related spec:` / `-- See specs/...` comment lines
/// inside 48 already-issued migration files (32 SQLite, 16 PostgreSQL). SQLx
/// records the SHA-384 of a migration's bytes at apply time and validates it on
/// every later open, so the edit was not cosmetic: every database that had
/// applied the issued bytes failed `Database::open` with
/// `migration <v> was previously applied but has been modified`. The repair for
/// those databases is to put the issued bytes back, which commit b1c0098f74 did
/// for 16 files and this change does for the remaining 32.
///
/// Restoring the bytes creates the mirror-image population: databases that
/// were created, or first applied one of these versions, while the rewritten
/// bytes were in the tree recorded the *rewritten* checksums, and the restore
/// breaks them in exactly the same way. These manifests hold the rewritten
/// checksums (`sha384(git show 401c94800:<path>)`) so that population is mapped
/// forward to the issued checksum at open time. A recorded checksum matching
/// neither state is left untouched and still fails closed in SQLx.
///
/// All 48 up migrations are listed, including the 16 whose bytes b1c0098f74
/// restored without such an entry, because their rewritten-checksum population
/// was left unopenable by that restore.
const REWRITTEN_401C94800_SQLITE_MANIFEST: RecordedChecksumRewriteManifest =
    RecordedChecksumRewriteManifest {
        manifest_name: "401c94800 rewritten-checksum",
        manifest: include_str!("../migration-compatibility/401c94800-sqlite.sha384"),
        manifest_sha384: "0fb8efce1a067d9d7ec2366c819cd5ba906a782c1dfe3cb0a4b11f5c28abc1c829322b172c21a55b0e6e02f4c53113a5",
        entries: 32,
    };

const REWRITTEN_401C94800_POSTGRES_MANIFEST: RecordedChecksumRewriteManifest =
    RecordedChecksumRewriteManifest {
        manifest_name: "401c94800 rewritten-checksum",
        manifest: include_str!("../migration-compatibility/401c94800-postgres.sha384"),
        manifest_sha384: "a0d7a77ced14a67a3a0116b88250541fa6d4b00ddc164f26c1ed0d40f169858fdced384bd91b371227218a8cabfbd561",
        entries: 16,
    };

/// Every manifest-driven rewrite table, per backend. Append here when a future
/// mass edit of issued migrations has to be undone the same way; never edit an
/// existing manifest, since a deployed database can still hold its checksums.
const KNOWN_REWRITTEN_MIGRATION_CHECKSUM_MANIFESTS_SQLITE: &[RecordedChecksumRewriteManifest] =
    &[REWRITTEN_401C94800_SQLITE_MANIFEST];
const KNOWN_REWRITTEN_MIGRATION_CHECKSUM_MANIFESTS_POSTGRES: &[RecordedChecksumRewriteManifest] =
    &[REWRITTEN_401C94800_POSTGRES_MANIFEST];

const TENANT_TO_ORG_MIGRATION_VERSION: i64 = 20260721000001;
const E7D_SQLITE_CHECKSUM_MANIFEST: &str =
    include_str!("../migration-compatibility/e7d62955a-sqlite.sha384");
const E7D_POSTGRES_CHECKSUM_MANIFEST: &str =
    include_str!("../migration-compatibility/e7d62955a-postgres.sha384");
const E7D_SQLITE_CHECKSUM_MANIFEST_SHA384: &str = "dfa228404462734cc018075d3679b189cf5978126106a02421ce9ebe9c9812f81503b14bf1b09d09745e627386058da4";
const E7D_POSTGRES_CHECKSUM_MANIFEST_SHA384: &str = "f7f3fb8d45f172f5655b260780e2e0528741bf8dcdb83a62182670d561e2321ef6700576f1660a14245a04b44ae87bf7";

const E7D_SQLITE_ORG_COLUMN_TABLES: &[&str] = &[
    "agents",
    "audit_events",
    "channel_messages",
    "channel_secrets",
    "channels",
    "chat_org_installs",
    "chat_project_bindings",
    "chat_rbac_mappings",
    "chat_room_bindings",
    "chat_user_bindings",
    "cloud_image_intents",
    "delegated_agent_cost_ledger",
    "delegated_agent_outbound_counters",
    "delegated_agent_workspace_templates",
    "delegated_agents",
    "drafts",
    "events",
    "executor_gateways",
    "feedback_requests",
    "fs_snapshots",
    "hosted_executor_assignments",
    "image_gc_reconciliation_runs",
    "instance_leases",
    "login_requests",
    "repos",
    "repository_catalog",
    "runtimes",
    "scheduled_task_run_extras",
    "scheduled_task_runs",
    "scheduled_tasks",
    "scheduled_tasks_wakeup_signals",
    "session_suggestions",
    "sessions",
    "share_grants",
    "start_token_uses",
    "starting_points",
    "task_launch_params",
    "tasks",
    "tenant_data_keys",
    "vault_devices",
    "vault_objects",
    "vault_team_members",
    "workspaces",
];

const E7D_POSTGRES_ORG_COLUMN_TABLES: &[&str] = &[
    "agents",
    "audit_events",
    "cloud_image_intents",
    "drafts",
    "events",
    "executor_gateways",
    "feedback_requests",
    "fs_snapshots",
    "hosted_executor_assignments",
    "image_gc_reconciliation_runs",
    "instance_leases",
    "login_requests",
    "repos",
    "runtimes",
    "session_suggestions",
    "sessions",
    "share_grants",
    "starting_points",
    "task_launch_params",
    "tasks",
    "vault_devices",
    "vault_objects",
    "vault_team_members",
    "workspaces",
];

/// One `<sha384>  <filename>` line of a recorded-checksum manifest under
/// `migration-compatibility/`: the SHA-384 SQLx recorded for `version` when it
/// applied a byte state of `filename` that is no longer the one in the tree.
#[derive(Debug)]
struct ManifestMigrationChecksum {
    version: i64,
    filename: &'static str,
    checksum: Vec<u8>,
}

#[derive(Debug)]
struct AppliedMigrationMetadata {
    description: String,
    success: bool,
    checksum: Vec<u8>,
}

#[derive(Debug)]
struct MigrationMetadataRewrite {
    version: i64,
    old_checksum: Vec<u8>,
    current_checksum: Vec<u8>,
}

#[derive(Debug)]
struct ShortLivedSchemaRepair {
    rewrites: Vec<MigrationMetadataRewrite>,
    rename_description: String,
    rename_checksum: Vec<u8>,
    insert_rename_record: bool,
}

/// Install sqlx::any drivers if not already installed.
///
/// This is required for sqlx::any to work properly. It installs all compiled-in
/// database drivers (SQLite and PostgreSQL in our case).
fn ensure_drivers_installed() {
    INSTALL_DRIVERS.call_once(|| {
        install_default_drivers();
    });
}

fn sha384_checksum(sql: &[u8]) -> Vec<u8> {
    Sha384::digest(sql).to_vec()
}

fn hex_nibble(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => panic!("invalid checksum hex literal"),
    }
}

fn decode_checksum_hex(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0, "checksum hex literal must be even");

    hex.as_bytes()
        .chunks_exact(2)
        .map(|pair| (hex_nibble(pair[0]) << 4) | hex_nibble(pair[1]))
        .collect()
}

/// Parse a recorded-checksum manifest (`migration-compatibility/*.sha384`).
///
/// The manifest is data that decides which recorded checksums get rewritten,
/// so it is authenticated against `expected_manifest_sha384` first: an edited
/// manifest fails every open instead of silently changing what is accepted.
/// `manifest_name` only labels errors (for example the e7d62955a one).
fn parse_migration_checksum_manifest(
    manifest: &'static str,
    expected_manifest_sha384: &str,
    expected_entries: usize,
    backend: &str,
    manifest_name: &str,
) -> crate::Result<Vec<ManifestMigrationChecksum>> {
    if sha384_checksum(manifest.as_bytes()) != decode_checksum_hex(expected_manifest_sha384) {
        return Err(crate::Error::migration(format!(
            "{backend} {manifest_name} manifest changed"
        )));
    }

    let mut entries = Vec::with_capacity(expected_entries);
    let mut previous_version = None;
    for line in manifest.lines().filter(|line| !line.is_empty() && !line.starts_with('#')) {
        let (checksum_hex, filename) = line.split_once("  ").ok_or_else(|| {
            crate::Error::migration(format!(
                "invalid {backend} {manifest_name} manifest line: {line:?}"
            ))
        })?;
        if checksum_hex.len() != 96 || !checksum_hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(crate::Error::migration(format!(
                "invalid SHA-384 in {backend} {manifest_name} manifest: {filename}"
            )));
        }
        let (version_text, _) = filename.split_once('_').ok_or_else(|| {
            crate::Error::migration(format!(
                "invalid migration filename in {backend} {manifest_name} manifest: {filename}"
            ))
        })?;
        if !filename.ends_with(".up.sql") {
            return Err(crate::Error::migration(format!(
                "non-up migration in {backend} {manifest_name} manifest: {filename}"
            )));
        }
        let version = version_text.parse::<i64>().map_err(|error| {
            crate::Error::migration(format!(
                "invalid migration version in {backend} {manifest_name} manifest ({filename}): \
                 {error}"
            ))
        })?;
        if previous_version.is_some_and(|previous| previous >= version) {
            return Err(crate::Error::migration(format!(
                "{backend} {manifest_name} manifest is not strictly version-sorted at {filename}"
            )));
        }
        previous_version = Some(version);
        entries.push(ManifestMigrationChecksum {
            version,
            filename,
            checksum: decode_checksum_hex(checksum_hex),
        });
    }

    if entries.len() != expected_entries {
        return Err(crate::Error::migration(format!(
            "{backend} {manifest_name} manifest has {} entries, expected {expected_entries}",
            entries.len()
        )));
    }
    Ok(entries)
}

fn current_up_migration<'a>(
    migrator: &'a Migrator,
    version: i64,
    backend: &str,
) -> crate::Result<&'a Migration> {
    migrator
        .iter()
        .find(|migration| {
            migration.version == version && migration.migration_type.is_up_migration()
        })
        .ok_or_else(|| {
            crate::Error::migration(format!(
                "{backend} migration {version} required by a recorded-checksum compatibility \
                 manifest is missing"
            ))
        })
}

/// Resolve one recorded-checksum manifest into `(old -> current)` rewrites.
///
/// The current checksum and description come from the compiled-in migrator, so
/// they move with the migration files. Every manifest entry must name a
/// migration that exists for this backend and whose description matches the
/// filename, otherwise the manifest is inconsistent with the migration set and
/// the open fails closed instead of guessing.
fn resolve_recorded_checksum_rewrites(
    migrator: &Migrator,
    table: RecordedChecksumRewriteManifest,
    backend: &str,
) -> crate::Result<Vec<MigrationMetadataRewrite>> {
    let entries = parse_migration_checksum_manifest(
        table.manifest,
        table.manifest_sha384,
        table.entries,
        backend,
        table.manifest_name,
    )?;
    entries
        .into_iter()
        .map(|entry| {
            let migration = current_up_migration(migrator, entry.version, backend)?;
            let expected_description = entry
                .filename
                .strip_suffix(".up.sql")
                .and_then(|name| name.split_once('_').map(|(_, description)| description))
                .expect("validated compatibility migration filename")
                .replace('_', " ");
            if migration.description != expected_description {
                return Err(crate::Error::migration(format!(
                    "{backend} {} manifest entry {} resolves to description {:?}, expected {:?}",
                    table.manifest_name,
                    entry.filename,
                    migration.description,
                    expected_description
                )));
            }
            Ok(MigrationMetadataRewrite {
                version: entry.version,
                old_checksum: entry.checksum,
                current_checksum: migration.checksum.to_vec(),
            })
        })
        .collect()
}

fn build_short_lived_schema_repair(
    migrator: &Migrator,
    manifest: &'static str,
    manifest_sha384: &str,
    expected_entries: usize,
    backend: &str,
    applied: &HashMap<i64, AppliedMigrationMetadata>,
    schema_is_org_only: bool,
) -> crate::Result<Option<ShortLivedSchemaRepair>> {
    let entries = parse_migration_checksum_manifest(
        manifest,
        manifest_sha384,
        expected_entries,
        backend,
        "e7d62955a compatibility",
    )?;
    let rename_migration =
        current_up_migration(migrator, TENANT_TO_ORG_MIGRATION_VERSION, backend)?;
    let rename_record = applied.get(&TENANT_TO_ORG_MIGRATION_VERSION);
    let short_lived_checksum_count = entries
        .iter()
        .filter(|entry| {
            applied
                .get(&entry.version)
                .is_some_and(|record| record.checksum == entry.checksum)
        })
        .count();
    let has_short_lived_checksum = short_lived_checksum_count > 0;

    if !schema_is_org_only {
        if has_short_lived_checksum || rename_record.is_some() {
            return Err(crate::Error::migration(format!(
                "{backend} migration metadata indicates an org schema, but the isolation root \
                 is not exactly orgs"
            )));
        }
        return Ok(None);
    }

    if let Some(record) = rename_record {
        if !record.success
            || record.description != rename_migration.description
            || record.checksum.as_slice() != rename_migration.checksum.as_ref()
        {
            return Err(crate::Error::migration(format!(
                "{backend} tenant-to-org migration metadata is inconsistent"
            )));
        }
        if !has_short_lived_checksum {
            return Ok(None);
        }
        return Err(crate::Error::migration(format!(
            "{backend} migration metadata mixes the applied tenant-to-org migration with \
             short-lived e7d62955a checksums"
        )));
    }

    let recognized_checksum_count = entries
        .iter()
        .filter(|entry| {
            let Some(record) = applied.get(&entry.version) else {
                return false;
            };
            let Ok(migration) = current_up_migration(migrator, entry.version, backend) else {
                return false;
            };
            record.checksum == entry.checksum
                || record.checksum.as_slice() == migration.checksum.as_ref()
        })
        .count();
    if short_lived_checksum_count > 0
        && short_lived_checksum_count < entries.len()
        && recognized_checksum_count == entries.len()
    {
        return Err(crate::Error::migration(format!(
            "{backend} migration metadata mixes short-lived e7d62955a and immutable checksums"
        )));
    }
    if short_lived_checksum_count == 0 {
        return Err(crate::Error::migration(format!(
            "{backend} org schema has no tenant-to-org migration record or complete \
             short-lived e7d62955a checksum set"
        )));
    }

    let mut rewrites = Vec::new();
    for entry in entries {
        let migration = current_up_migration(migrator, entry.version, backend)?;
        let expected_description = entry
            .filename
            .strip_suffix(".up.sql")
            .and_then(|name| name.split_once('_').map(|(_, description)| description))
            .expect("validated compatibility migration filename")
            .replace('_', " ");
        if migration.description != expected_description {
            return Err(crate::Error::migration(format!(
                "{backend} compatibility entry {} resolves to description {:?}, expected {:?}",
                entry.filename, migration.description, expected_description
            )));
        }

        let record = applied.get(&entry.version).ok_or_else(|| {
            crate::Error::migration(format!(
                "{backend} e7d62955a schema is missing applied migration {}",
                entry.version
            ))
        })?;
        if !record.success || record.description != migration.description {
            return Err(crate::Error::migration(format!(
                "{backend} applied migration {} has inconsistent status or description",
                entry.version
            )));
        }
        if record.checksum != entry.checksum {
            return Err(crate::Error::migration(format!(
                "{backend} applied migration {} has an unknown checksum",
                entry.version
            )));
        }
        rewrites.push(MigrationMetadataRewrite {
            version: entry.version,
            old_checksum: entry.checksum,
            current_checksum: migration.checksum.to_vec(),
        });
    }

    Ok(Some(ShortLivedSchemaRepair {
        rewrites,
        rename_description: rename_migration.description.to_string(),
        rename_checksum: rename_migration.checksum.to_vec(),
        insert_rename_record: rename_record.is_none(),
    }))
}

/// Serialize a native SQLite filename without interpreting path characters as
/// URI syntax. In particular, Windows' `\\?\` prefix and literal `%`/`#` are
/// path data, not a query, escape, or fragment. This performs no filesystem I/O.
/// Relative SQLite-special basenames are qualified with `./` so literal
/// `:memory:` and `file:...` names cannot select memory or a native SQLite URI.
/// See <https://www.sqlite.org/uri.html> and SQLx's SQLite connect options.
pub fn sqlite_url_from_path(path: &Path) -> crate::Result<String> {
    if path.as_os_str().is_empty() || path.to_str().is_none() {
        return Err(crate::Error::generic(
            "SQLite filename must be nonempty UTF-8",
        ));
    }
    let text = path.to_str().expect("UTF-8 checked above");
    let qualified;
    let filename = if text == ":memory:" || text.starts_with("file:") {
        qualified = Path::new(".").join(path);
        qualified.as_path()
    } else {
        path
    };
    Ok(SqliteConnectOptions::new()
        .filename(filename)
        .create_if_missing(true)
        .to_url_lossy()
        .to_string())
}

fn sqlite_file_path_from_url(url: &str) -> Option<PathBuf> {
    let raw_path = url.strip_prefix("sqlite:")?;
    let (raw_path, query) =
        raw_path.split_once('?').map_or((raw_path, ""), |(path, query)| (path, query));
    if query.split('&').any(|part| part == "mode=memory") {
        return None;
    }
    let raw_path = raw_path.strip_prefix("file:").unwrap_or(raw_path);
    if raw_path.is_empty() || raw_path == ":memory:" || raw_path.starts_with(":memory:?") {
        return None;
    }
    Some(PathBuf::from(raw_path))
}

fn sqlite_url_is_memory(url: &str) -> bool {
    let Some(raw_path) = url.strip_prefix("sqlite:") else {
        return false;
    };
    let (raw_path, query) =
        raw_path.split_once('?').map_or((raw_path, ""), |(path, query)| (path, query));
    if query.split('&').any(|part| part == "mode=memory") {
        return true;
    }
    let raw_path = raw_path.strip_prefix("file:").unwrap_or(raw_path);
    raw_path == ":memory:" || raw_path.starts_with(":memory:?")
}

fn unique_sqlite_memory_url() -> String {
    format!(
        "sqlite:file:ah-memory-{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4().as_simple()
    )
}

fn sqlite_migration_acquire_timeout(config: &PoolConfig) -> Duration {
    Duration::from_secs(config.connect_timeout.max(SQLITE_MIGRATION_ACQUIRE_TIMEOUT_FLOOR_SECS))
}

fn sqlite_migration_lock_path(db_path: &Path) -> PathBuf {
    let file_name = db_path.file_name().and_then(|name| name.to_str()).unwrap_or("state.db");
    db_path.with_file_name(format!("{file_name}.migrate.lock"))
}

async fn acquire_sqlite_migration_lock(url: &str) -> crate::Result<Option<std::fs::File>> {
    let Some(db_path) = sqlite_file_path_from_url(url) else {
        return Ok(None);
    };
    let lock_path = sqlite_migration_lock_path(&db_path);
    tokio::task::spawn_blocking(move || -> crate::Result<Option<std::fs::File>> {
        if let Some(parent) = lock_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    crate::Error::generic(format!(
                        "Failed to create SQLite migration lock directory {}: {}",
                        parent.display(),
                        e
                    ))
                })?;
            }
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| {
                crate::Error::generic(format!(
                    "Failed to open SQLite migration lock {}: {}",
                    lock_path.display(),
                    e
                ))
            })?;
        file.lock_exclusive().map_err(|e| {
            crate::Error::generic(format!(
                "Failed to lock SQLite migration lock {}: {}",
                lock_path.display(),
                e
            ))
        })?;
        Ok(Some(file))
    })
    .await
    .map_err(|e| crate::Error::generic(format!("SQLite migration lock task failed: {e}")))?
}

/// Put a file-backed database into WAL mode while the caller holds the
/// process-wide migration lock.
///
/// WAL is persistent in the database header. Reading the current mode first is
/// important: assigning `journal_mode = WAL`, even when WAL is already active,
/// can ask SQLite for an exclusive transition lock that its busy handler cannot
/// wait on. Normal opens therefore take only the read-only inspection path.
async fn ensure_sqlite_file_uses_wal(pool: &SqlitePool) -> crate::Result<()> {
    let current_mode: String =
        sqlx::query_scalar("PRAGMA journal_mode").fetch_one(pool).await.map_err(|e| {
            crate::Error::generic(format!(
                "Failed to inspect SQLite journal mode before migrations: {e}"
            ))
        })?;

    if !sqlite_journal_mode_requires_wal_transition(&current_mode) {
        return Ok(());
    }

    let applied_mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
        .fetch_one(pool)
        .await
        .map_err(|e| {
            crate::Error::generic(format!(
                "Failed to transition SQLite journal mode from {current_mode:?} to WAL under the migration lock: {e}"
            ))
        })?;

    if !applied_mode.eq_ignore_ascii_case("wal") {
        return Err(crate::Error::generic(format!(
            "SQLite refused the WAL journal-mode transition under the migration lock: previous mode {current_mode:?}, resulting mode {applied_mode:?}"
        )));
    }

    Ok(())
}

fn sqlite_journal_mode_requires_wal_transition(current_mode: &str) -> bool {
    !current_mode.eq_ignore_ascii_case("wal")
}

async fn repair_known_migration_checksums_for_sqlite(pool: &SqlitePool) -> crate::Result<()> {
    let migrations_table_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_one(pool)
    .await
    .map_err(|e| {
        crate::Error::generic(format!(
            "Failed to inspect SQLite migration metadata: {}",
            e
        ))
    })?;

    if migrations_table_count == 0 {
        return Ok(());
    }

    for rewrite in KNOWN_MIGRATION_CHECKSUM_REWRITES {
        repair_known_migration_checksum_for_sqlite(pool, *rewrite).await?;
    }

    let migrator = sqlx::migrate!("./migrations");
    for table in KNOWN_REWRITTEN_MIGRATION_CHECKSUM_MANIFESTS_SQLITE {
        repair_manifest_migration_checksums_for_sqlite(pool, &migrator, *table).await?;
    }

    Ok(())
}

/// Rewrite every recorded checksum listed in `table` that a successful applied
/// record still carries, so the migrator then sees the current checksum.
///
/// Only rows matching version, description, `success` and the exact old
/// checksum are touched; the `WHERE checksum = ?` guard makes each update a
/// compare-and-swap, so a concurrent opener cannot clobber a row that changed
/// under it. Rows recording an unknown checksum are left for SQLx to reject.
async fn repair_manifest_migration_checksums_for_sqlite(
    pool: &SqlitePool,
    migrator: &Migrator,
    table: RecordedChecksumRewriteManifest,
) -> crate::Result<()> {
    let rewrites = resolve_recorded_checksum_rewrites(migrator, table, "SQLite")?;
    let applied: Vec<(i64, String, i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, description, success, checksum FROM _sqlx_migrations")
            .fetch_all(pool)
            .await
            .map_err(|e| {
                crate::Error::generic(format!(
                    "Failed to inspect SQLite migration metadata for {} repair: {}",
                    table.manifest_name, e
                ))
            })?;
    let applied: HashMap<i64, (String, i64, Vec<u8>)> = applied
        .into_iter()
        .map(|(version, description, success, checksum)| {
            (version, (description, success, checksum))
        })
        .collect();

    for rewrite in rewrites {
        let Some((description, success, checksum)) = applied.get(&rewrite.version) else {
            continue;
        };
        let migration = current_up_migration(migrator, rewrite.version, "SQLite")?;
        if *description != migration.description
            || *success == 0
            || *checksum != rewrite.old_checksum
        {
            continue;
        }
        let result = sqlx::query(
            "UPDATE _sqlx_migrations SET checksum = ? WHERE version = ? AND checksum = ?",
        )
        .bind(&rewrite.current_checksum)
        .bind(rewrite.version)
        .bind(&rewrite.old_checksum)
        .execute(pool)
        .await
        .map_err(|e| {
            crate::Error::generic(format!(
                "Failed to repair SQLite migration {} checksum from {} manifest: {}",
                rewrite.version, table.manifest_name, e
            ))
        })?;
        if result.rows_affected() > 0 {
            tracing::warn!(
                version = rewrite.version,
                manifest = table.manifest_name,
                "repaired known SQLx checksum mismatch for rewritten SQLite migration"
            );
        }
    }

    Ok(())
}

async fn repair_known_migration_checksum_for_sqlite(
    pool: &SqlitePool,
    rewrite: MigrationChecksumRewrite,
) -> crate::Result<()> {
    let applied: Option<(String, i64, Vec<u8>)> = sqlx::query_as(
        "SELECT description, success, checksum FROM _sqlx_migrations WHERE version = ?",
    )
    .bind(rewrite.version)
    .fetch_optional(pool)
    .await
    .map_err(|e| {
        crate::Error::generic(format!(
            "Failed to inspect SQLite {} migration metadata: {}",
            rewrite.label, e
        ))
    })?;

    let Some((description, success, checksum)) = applied else {
        return Ok(());
    };

    if description != rewrite.description
        || success == 0
        || checksum != rewrite.legacy_sqlite_checksum()
    {
        return Ok(());
    }

    let current_checksum = rewrite.current_sqlite_checksum();
    let result =
        sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = ? AND checksum = ?")
            .bind(current_checksum)
            .bind(rewrite.version)
            .bind(checksum)
            .execute(pool)
            .await
            .map_err(|e| {
                crate::Error::generic(format!(
                    "Failed to repair SQLite {} migration checksum: {}",
                    rewrite.label, e
                ))
            })?;

    if result.rows_affected() > 0 {
        tracing::warn!(
            version = rewrite.version,
            migration = rewrite.label,
            "repaired known SQLx checksum mismatch for rewritten SQLite migration"
        );
    }

    Ok(())
}

async fn repair_known_migration_checksums_for_postgres(
    connection: &mut sqlx::PgConnection,
) -> crate::Result<()> {
    let migrations_table_name: Option<String> =
        sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations')::text")
            .fetch_one(&mut *connection)
            .await
            .map_err(|e| {
                crate::Error::generic(format!(
                    "Failed to inspect PostgreSQL migration metadata: {}",
                    e
                ))
            })?;

    if migrations_table_name.is_none() {
        return Ok(());
    }

    for rewrite in KNOWN_MIGRATION_CHECKSUM_REWRITES {
        repair_known_migration_checksum_for_postgres(connection, *rewrite).await?;
    }

    let migrator = sqlx::migrate!("./migrations/postgres");
    for table in KNOWN_REWRITTEN_MIGRATION_CHECKSUM_MANIFESTS_POSTGRES {
        repair_manifest_migration_checksums_for_postgres(connection, &migrator, *table).await?;
    }

    Ok(())
}

/// PostgreSQL counterpart of [`repair_manifest_migration_checksums_for_sqlite`].
/// Runs on the connection that already holds the SQLx migration advisory lock.
async fn repair_manifest_migration_checksums_for_postgres(
    connection: &mut sqlx::PgConnection,
    migrator: &Migrator,
    table: RecordedChecksumRewriteManifest,
) -> crate::Result<()> {
    let rewrites = resolve_recorded_checksum_rewrites(migrator, table, "PostgreSQL")?;
    let applied: Vec<(i64, String, bool, Vec<u8>)> =
        sqlx::query_as("SELECT version, description, success, checksum FROM _sqlx_migrations")
            .fetch_all(&mut *connection)
            .await
            .map_err(|e| {
                crate::Error::generic(format!(
                    "Failed to inspect PostgreSQL migration metadata for {} repair: {}",
                    table.manifest_name, e
                ))
            })?;
    let applied: HashMap<i64, (String, bool, Vec<u8>)> = applied
        .into_iter()
        .map(|(version, description, success, checksum)| {
            (version, (description, success, checksum))
        })
        .collect();

    for rewrite in rewrites {
        let Some((description, success, checksum)) = applied.get(&rewrite.version) else {
            continue;
        };
        let migration = current_up_migration(migrator, rewrite.version, "PostgreSQL")?;
        if *description != migration.description || !*success || *checksum != rewrite.old_checksum {
            continue;
        }
        let result = sqlx::query(
            "UPDATE _sqlx_migrations SET checksum = $1 WHERE version = $2 AND checksum = $3",
        )
        .bind(&rewrite.current_checksum)
        .bind(rewrite.version)
        .bind(&rewrite.old_checksum)
        .execute(&mut *connection)
        .await
        .map_err(|e| {
            crate::Error::generic(format!(
                "Failed to repair PostgreSQL migration {} checksum from {} manifest: {}",
                rewrite.version, table.manifest_name, e
            ))
        })?;
        if result.rows_affected() > 0 {
            tracing::warn!(
                version = rewrite.version,
                manifest = table.manifest_name,
                "repaired known SQLx checksum mismatch for rewritten PostgreSQL migration"
            );
        }
    }

    Ok(())
}

async fn repair_known_migration_checksum_for_postgres(
    connection: &mut sqlx::PgConnection,
    rewrite: MigrationChecksumRewrite,
) -> crate::Result<()> {
    let applied: Option<(String, bool, Vec<u8>)> = sqlx::query_as(
        "SELECT description, success, checksum FROM _sqlx_migrations WHERE version = $1",
    )
    .bind(rewrite.version)
    .fetch_optional(&mut *connection)
    .await
    .map_err(|e| {
        crate::Error::generic(format!(
            "Failed to inspect PostgreSQL {} migration metadata: {}",
            rewrite.label, e
        ))
    })?;

    let Some((description, success, checksum)) = applied else {
        return Ok(());
    };

    if description != rewrite.description
        || !success
        || checksum != rewrite.legacy_postgres_checksum()
    {
        return Ok(());
    }

    let current_checksum = rewrite.current_postgres_checksum();
    let result = sqlx::query(
        "UPDATE _sqlx_migrations SET checksum = $1 WHERE version = $2 AND checksum = $3",
    )
    .bind(current_checksum)
    .bind(rewrite.version)
    .bind(checksum)
    .execute(&mut *connection)
    .await
    .map_err(|e| {
        crate::Error::generic(format!(
            "Failed to repair PostgreSQL {} migration checksum: {}",
            rewrite.label, e
        ))
    })?;

    if result.rows_affected() > 0 {
        tracing::warn!(
            version = rewrite.version,
            migration = rewrite.label,
            "repaired known SQLx checksum mismatch for rewritten PostgreSQL migration"
        );
    }

    Ok(())
}

async fn repair_e7d_tenant_to_org_metadata_for_sqlite(pool: &SqlitePool) -> crate::Result<()> {
    let migrations_table_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_one(pool)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to inspect SQLite migration metadata for e7d62955a compatibility: {error}"
        ))
    })?;
    if migrations_table_count == 0 {
        return Ok(());
    }

    let migrator = sqlx::migrate!("./migrations");
    let mut transaction = pool.begin().await.map_err(|error| {
        crate::Error::migration(format!(
            "failed to begin SQLite e7d62955a compatibility transaction: {error}"
        ))
    })?;
    let rows: Vec<(i64, String, i64, Vec<u8>)> = sqlx::query_as(
        "SELECT version, description, success, checksum FROM _sqlx_migrations ORDER BY version",
    )
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to read SQLite migration metadata for e7d62955a compatibility: {error}"
        ))
    })?;
    let applied: HashMap<i64, AppliedMigrationMetadata> = rows
        .into_iter()
        .map(|(version, description, success, checksum)| {
            (
                version,
                AppliedMigrationMetadata {
                    description,
                    success: success != 0,
                    checksum,
                },
            )
        })
        .collect();
    let isolation_roots: (i64, i64) = sqlx::query_as(
        "SELECT \
             COUNT(*) FILTER (WHERE name = 'orgs'), \
             COUNT(*) FILTER (WHERE name = 'tenants') \
         FROM sqlite_master WHERE type = 'table'",
    )
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to inspect SQLite isolation root for e7d62955a compatibility: {error}"
        ))
    })?;
    let Some(repair) = build_short_lived_schema_repair(
        &migrator,
        E7D_SQLITE_CHECKSUM_MANIFEST,
        E7D_SQLITE_CHECKSUM_MANIFEST_SHA384,
        31,
        "SQLite",
        &applied,
        isolation_roots == (1, 0),
    )?
    else {
        transaction.rollback().await.map_err(|error| {
            crate::Error::migration(format!(
                "failed to close no-op SQLite e7d62955a compatibility transaction: {error}"
            ))
        })?;
        return Ok(());
    };

    let legacy_columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT objects.name, columns.name \
         FROM sqlite_master AS objects \
         JOIN pragma_table_info(objects.name) AS columns \
         WHERE objects.type = 'table' AND columns.name = 'tenant_id' \
         ORDER BY objects.name",
    )
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to inspect SQLite legacy columns for e7d62955a compatibility: {error}"
        ))
    })?;
    if !legacy_columns.is_empty() {
        return Err(crate::Error::migration(format!(
            "SQLite e7d62955a org schema still contains tenant_id columns: {legacy_columns:?}"
        )));
    }
    let org_column_tables: HashSet<String> = sqlx::query_scalar(
        "SELECT DISTINCT objects.name \
         FROM sqlite_master AS objects \
         JOIN pragma_table_info(objects.name) AS columns \
         WHERE objects.type = 'table' AND columns.name = 'org_id'",
    )
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to inspect SQLite org columns for e7d62955a compatibility: {error}"
        ))
    })?
    .into_iter()
    .collect();
    let missing_org_tables: Vec<&str> = E7D_SQLITE_ORG_COLUMN_TABLES
        .iter()
        .copied()
        .filter(|table| !org_column_tables.contains(*table))
        .collect();
    if !missing_org_tables.is_empty() {
        return Err(crate::Error::migration(format!(
            "SQLite e7d62955a org schema is missing org_id columns: {missing_org_tables:?}"
        )));
    }
    let tenant_foreign_keys: Vec<(String, String)> = sqlx::query_as(
        "SELECT objects.name, foreign_keys.\"from\" \
         FROM sqlite_master AS objects \
         JOIN pragma_foreign_key_list(objects.name) AS foreign_keys \
         WHERE objects.type = 'table' AND foreign_keys.\"table\" = 'tenants' \
         ORDER BY objects.name, foreign_keys.\"from\"",
    )
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to inspect SQLite foreign keys for e7d62955a compatibility: {error}"
        ))
    })?;
    if !tenant_foreign_keys.is_empty() {
        return Err(crate::Error::migration(format!(
            "SQLite e7d62955a org schema retains tenant foreign keys: {tenant_foreign_keys:?}"
        )));
    }

    for rewrite in &repair.rewrites {
        let result = sqlx::query(
            "UPDATE _sqlx_migrations SET checksum = ? \
             WHERE version = ? AND checksum = ? AND success = 1",
        )
        .bind(&rewrite.current_checksum)
        .bind(rewrite.version)
        .bind(&rewrite.old_checksum)
        .execute(&mut *transaction)
        .await
        .map_err(|error| {
            crate::Error::migration(format!(
                "failed to repair SQLite migration {} from e7d62955a: {error}",
                rewrite.version
            ))
        })?;
        if result.rows_affected() != 1 {
            return Err(crate::Error::migration(format!(
                "SQLite migration {} changed concurrently during e7d62955a repair",
                rewrite.version
            )));
        }
    }
    if repair.insert_rename_record {
        sqlx::query(
            "INSERT INTO _sqlx_migrations \
                 (version, description, success, checksum, execution_time) \
             VALUES (?, ?, 1, ?, 0)",
        )
        .bind(TENANT_TO_ORG_MIGRATION_VERSION)
        .bind(&repair.rename_description)
        .bind(&repair.rename_checksum)
        .execute(&mut *transaction)
        .await
        .map_err(|error| {
            crate::Error::migration(format!(
                "failed to record SQLite tenant-to-org migration for e7d62955a schema: {error}"
            ))
        })?;
    }

    for rewrite in &repair.rewrites {
        let checksum: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
                .bind(rewrite.version)
                .fetch_one(&mut *transaction)
                .await
                .map_err(|error| {
                    crate::Error::migration(format!(
                        "failed to verify repaired SQLite migration {}: {error}",
                        rewrite.version
                    ))
                })?;
        if checksum != rewrite.current_checksum {
            return Err(crate::Error::migration(format!(
                "SQLite migration {} did not reach its immutable checksum",
                rewrite.version
            )));
        }
    }
    let rename_record: (String, i64, Vec<u8>) = sqlx::query_as(
        "SELECT description, success, checksum FROM _sqlx_migrations WHERE version = ?",
    )
    .bind(TENANT_TO_ORG_MIGRATION_VERSION)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to verify SQLite tenant-to-org migration metadata: {error}"
        ))
    })?;
    if rename_record
        != (
            repair.rename_description.clone(),
            1,
            repair.rename_checksum.clone(),
        )
    {
        return Err(crate::Error::migration(
            "SQLite tenant-to-org migration metadata verification failed",
        ));
    }

    transaction.commit().await.map_err(|error| {
        crate::Error::migration(format!(
            "failed to commit SQLite e7d62955a compatibility repair: {error}"
        ))
    })?;
    tracing::warn!(
        repaired_migrations = repair.rewrites.len(),
        "repaired short-lived e7d62955a SQLite migration metadata"
    );
    Ok(())
}

async fn repair_e7d_tenant_to_org_metadata_for_postgres(
    connection: &mut sqlx::PgConnection,
) -> crate::Result<()> {
    let migrations_table_name: Option<String> =
        sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations')::text")
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| {
                crate::Error::migration(format!(
                    "failed to inspect PostgreSQL migration metadata for e7d62955a compatibility: \
                     {error}"
                ))
            })?;
    if migrations_table_name.is_none() {
        return Ok(());
    }

    let migrator = sqlx::migrate!("./migrations/postgres");
    let mut transaction = connection.begin().await.map_err(|error| {
        crate::Error::migration(format!(
            "failed to begin PostgreSQL e7d62955a compatibility transaction: {error}"
        ))
    })?;
    let rows: Vec<(i64, String, bool, Vec<u8>)> = sqlx::query_as(
        "SELECT version, description, success, checksum FROM _sqlx_migrations ORDER BY version",
    )
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to read PostgreSQL migration metadata for e7d62955a compatibility: {error}"
        ))
    })?;
    let applied: HashMap<i64, AppliedMigrationMetadata> = rows
        .into_iter()
        .map(|(version, description, success, checksum)| {
            (
                version,
                AppliedMigrationMetadata {
                    description,
                    success,
                    checksum,
                },
            )
        })
        .collect();
    let isolation_roots: (i64, i64) = sqlx::query_as(
        "SELECT \
             COUNT(*) FILTER (WHERE table_name = 'orgs'), \
             COUNT(*) FILTER (WHERE table_name = 'tenants') \
         FROM information_schema.tables WHERE table_schema = current_schema()",
    )
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to inspect PostgreSQL isolation root for e7d62955a compatibility: {error}"
        ))
    })?;
    if isolation_roots == (1, 1) {
        // The additive tenants/orgs rollout is authenticated by
        // `expand_legacy_org_schema` immediately after this narrowly-scoped
        // historical repair. A valid dual schema intentionally carries the
        // rename record after contract authorization, which the older
        // org-only repair must not misclassify as a corrupt isolation root.
        transaction.rollback().await.map_err(|error| {
            crate::Error::migration(format!(
                "failed to close no-op PostgreSQL e7d62955a compatibility transaction: {error}"
            ))
        })?;
        return Ok(());
    }
    let Some(repair) = build_short_lived_schema_repair(
        &migrator,
        E7D_POSTGRES_CHECKSUM_MANIFEST,
        E7D_POSTGRES_CHECKSUM_MANIFEST_SHA384,
        16,
        "PostgreSQL",
        &applied,
        isolation_roots == (1, 0),
    )?
    else {
        transaction.rollback().await.map_err(|error| {
            crate::Error::migration(format!(
                "failed to close no-op PostgreSQL e7d62955a compatibility transaction: {error}"
            ))
        })?;
        return Ok(());
    };

    let legacy_columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text \
         FROM information_schema.columns \
         WHERE table_schema = current_schema() AND column_name = 'tenant_id' \
         ORDER BY table_name",
    )
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to inspect PostgreSQL legacy columns for e7d62955a compatibility: {error}"
        ))
    })?;
    if !legacy_columns.is_empty() {
        return Err(crate::Error::migration(format!(
            "PostgreSQL e7d62955a org schema still contains tenant_id columns: {legacy_columns:?}"
        )));
    }
    let org_column_tables: HashSet<String> = sqlx::query_scalar(
        "SELECT DISTINCT table_name::text \
         FROM information_schema.columns \
         WHERE table_schema = current_schema() AND column_name = 'org_id'",
    )
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to inspect PostgreSQL org columns for e7d62955a compatibility: {error}"
        ))
    })?
    .into_iter()
    .collect();
    let missing_org_tables: Vec<&str> = E7D_POSTGRES_ORG_COLUMN_TABLES
        .iter()
        .copied()
        .filter(|table| !org_column_tables.contains(*table))
        .collect();
    if !missing_org_tables.is_empty() {
        return Err(crate::Error::migration(format!(
            "PostgreSQL e7d62955a org schema is missing org_id columns: {missing_org_tables:?}"
        )));
    }
    let legacy_constraints: Vec<(String, String)> = sqlx::query_as(
        "SELECT relation.relname::text, constraint_record.conname::text \
         FROM pg_constraint AS constraint_record \
         JOIN pg_class AS relation ON relation.oid = constraint_record.conrelid \
         JOIN pg_namespace AS namespace_record ON namespace_record.oid = relation.relnamespace \
         WHERE namespace_record.nspname = current_schema() \
           AND (constraint_record.conname IN ('tenants_pkey', 'tenants_slug_key') \
                OR constraint_record.conname LIKE '%_tenant_id_fkey') \
         ORDER BY relation.relname, constraint_record.conname",
    )
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to inspect PostgreSQL constraints for e7d62955a compatibility: {error}"
        ))
    })?;
    if !legacy_constraints.is_empty() {
        return Err(crate::Error::migration(format!(
            "PostgreSQL e7d62955a org schema retains tenant constraints: {legacy_constraints:?}"
        )));
    }

    for rewrite in &repair.rewrites {
        let result = sqlx::query(
            "UPDATE _sqlx_migrations SET checksum = $1 \
             WHERE version = $2 AND checksum = $3 AND success = TRUE",
        )
        .bind(&rewrite.current_checksum)
        .bind(rewrite.version)
        .bind(&rewrite.old_checksum)
        .execute(&mut *transaction)
        .await
        .map_err(|error| {
            crate::Error::migration(format!(
                "failed to repair PostgreSQL migration {} from e7d62955a: {error}",
                rewrite.version
            ))
        })?;
        if result.rows_affected() != 1 {
            return Err(crate::Error::migration(format!(
                "PostgreSQL migration {} changed concurrently during e7d62955a repair",
                rewrite.version
            )));
        }
    }
    if repair.insert_rename_record {
        sqlx::query(
            "INSERT INTO _sqlx_migrations \
                 (version, description, success, checksum, execution_time) \
             VALUES ($1, $2, TRUE, $3, 0)",
        )
        .bind(TENANT_TO_ORG_MIGRATION_VERSION)
        .bind(&repair.rename_description)
        .bind(&repair.rename_checksum)
        .execute(&mut *transaction)
        .await
        .map_err(|error| {
            crate::Error::migration(format!(
                "failed to record PostgreSQL tenant-to-org migration for e7d62955a schema: {error}"
            ))
        })?;
    }

    for rewrite in &repair.rewrites {
        let checksum: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = $1")
                .bind(rewrite.version)
                .fetch_one(&mut *transaction)
                .await
                .map_err(|error| {
                    crate::Error::migration(format!(
                        "failed to verify repaired PostgreSQL migration {}: {error}",
                        rewrite.version
                    ))
                })?;
        if checksum != rewrite.current_checksum {
            return Err(crate::Error::migration(format!(
                "PostgreSQL migration {} did not reach its immutable checksum",
                rewrite.version
            )));
        }
    }
    let rename_record: (String, bool, Vec<u8>) = sqlx::query_as(
        "SELECT description, success, checksum FROM _sqlx_migrations WHERE version = $1",
    )
    .bind(TENANT_TO_ORG_MIGRATION_VERSION)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| {
        crate::Error::migration(format!(
            "failed to verify PostgreSQL tenant-to-org migration metadata: {error}"
        ))
    })?;
    if rename_record
        != (
            repair.rename_description.clone(),
            true,
            repair.rename_checksum.clone(),
        )
    {
        return Err(crate::Error::migration(
            "PostgreSQL tenant-to-org migration metadata verification failed",
        ));
    }

    transaction.commit().await.map_err(|error| {
        crate::Error::migration(format!(
            "failed to commit PostgreSQL e7d62955a compatibility repair: {error}"
        ))
    })?;
    tracing::warn!(
        repaired_migrations = repair.rewrites.len(),
        "repaired short-lived e7d62955a PostgreSQL migration metadata"
    );
    Ok(())
}

/// Migrate an already-open PostgreSQL database through the complete current
/// product migration manifest.
///
/// Hosted production callers must invoke this only from the dedicated
/// migration process. In particular, this path records the tenants-to-orgs
/// rename metadata and is therefore deliberately distinct from
/// [`crate::expand_postgres_org_schema`], which leaves that metadata absent for
/// the OT8 old-binary restart/rollback window.
///
/// The caller owns the pool lifetime. Keeping pool construction outside this
/// function lets a one-shot migrator close and verify its privileged sessions
/// on success and every failure without ever passing a connection URL here.
async fn run_current_postgres_migration_manifest(
    connection: &mut sqlx::PgConnection,
) -> crate::Result<()> {
    let mut migrator = sqlx::migrate!("./migrations/postgres");
    migrator.set_locking(false);
    migrator
        .run_direct(connection)
        .await
        .map_err(|error| crate::Error::migration(format!("Failed to run migrations: {error}")))
}

pub async fn migrate_postgres_to_current(pool: &PgPool) -> crate::Result<()> {
    use sqlx::migrate::Migrate;

    let mut connection = pool.acquire().await.map_err(|error| {
        crate::Error::migration(format!(
            "failed to acquire PostgreSQL migration connection: {error}"
        ))
    })?;
    Migrate::lock(&mut *connection).await.map_err(|error| {
        crate::Error::migration(format!(
            "failed to acquire PostgreSQL migration advisory lock: {error}"
        ))
    })?;

    let migration_result = async {
        crate::org_schema_compatibility::authenticate_hosted_current_additive_pre_state(
            &mut connection,
        )
        .await?;
        crate::session_branch_compatibility::authenticate_before_current(&mut connection).await?;
        repair_known_migration_checksums_for_postgres(&mut connection).await?;
        repair_e7d_tenant_to_org_metadata_for_postgres(&mut connection).await?;
        crate::org_schema_compatibility::expand_legacy_org_schema(
            &mut connection,
            crate::org_schema_compatibility::ExpandMode::RecordRename,
        )
        .await?;
        crate::session_branch_compatibility::contract_before_current(&mut connection).await?;
        run_current_postgres_migration_manifest(&mut connection).await
    }
    .await;

    let unlock_result = Migrate::unlock(&mut *connection).await.map_err(|error| {
        crate::Error::migration(format!(
            "failed to release PostgreSQL migration advisory lock: {error}"
        ))
    });
    match (migration_result, unlock_result) {
        (Err(migration_error), Ok(())) => Err(migration_error),
        (Ok(()), Err(unlock_error)) => Err(unlock_error),
        (Err(migration_error), Err(unlock_error)) => Err(crate::Error::migration(format!(
            "{migration_error}; additionally, {unlock_error}"
        ))),
        (Ok(()), Ok(())) => Ok(()),
    }
}

/// Read-routing consistency requirement (Durable-Execution-State-and-HA §4,
/// the "Read routing policy" M8 deliverable).
///
/// The shared HA Postgres has a single **writer/primary** and zero or more
/// **read replicas** that may lag behind it. A read that requires the freshest
/// authoritative state MUST go to the primary; only reads the spec explicitly
/// declares stale-tolerant may be served from a replica.
///
/// This enum is the in-code statement of that requirement. Every store read
/// declares the consistency it needs, and [`Database::reader_pool`] enforces
/// it: a [`ReadConsistency::Strong`] read is ALWAYS routed to the writer pool —
/// it can never silently land on a replica — while a
/// [`ReadConsistency::StaleTolerant`] read may use the replica reader pool when
/// one is configured (falling back to the writer when none is).
///
/// Per §4 the strong-read set is: **authorization, membership, shard
/// ownership, lease/operation state, and anything read-after-write**. The
/// stale-tolerant set is **history/analytics** views only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadConsistency {
    /// Must observe the latest committed write. Routed to the writer/primary,
    /// never a replica. The default — a read is strong unless it explicitly
    /// opts into staleness, so a new read can never accidentally weaken
    /// consistency by omission.
    #[default]
    Strong,
    /// Explicitly tolerates replica lag (history/analytics). May be served
    /// from a configured read replica; falls back to the primary when no
    /// replica endpoint is configured.
    StaleTolerant,
}

impl ReadConsistency {
    /// Human-readable label for logs/metrics.
    pub fn as_str(self) -> &'static str {
        match self {
            ReadConsistency::Strong => "strong",
            ReadConsistency::StaleTolerant => "stale-tolerant",
        }
    }
}

/// A store type that declares the [`ReadConsistency`] its reads require, so the
/// read-routing policy is enforced in code rather than by convention.
///
/// The owning [`Database`] routes a store's pool with [`Database::store_pool`]
/// according to this constant: a `READ_CONSISTENCY = Strong` store can never be
/// handed a replica pool, while a `StaleTolerant` store may be. The constant is
/// the single source of truth for which plane a store reads from, and it is
/// asserted by the read-routing verification test.
pub trait RoutedReads {
    /// The consistency this store's reads require.
    const READ_CONSISTENCY: ReadConsistency;
}

/// Database backend type detected from URL
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseBackend {
    /// SQLite backend (for development and single-user deployments)
    Sqlite,
    /// PostgreSQL backend (for production multi-tenant deployments)
    Postgres,
}

impl DatabaseBackend {
    /// Detect backend type from database URL
    ///
    /// # Examples
    ///
    /// ```
    /// # use ah_local_db::connection::DatabaseBackend;
    /// assert_eq!(DatabaseBackend::from_url("sqlite::memory:"), Some(DatabaseBackend::Sqlite));
    /// assert_eq!(DatabaseBackend::from_url("sqlite:./db.sqlite"), Some(DatabaseBackend::Sqlite));
    /// assert_eq!(DatabaseBackend::from_url("postgres://localhost/db"), Some(DatabaseBackend::Postgres));
    /// assert_eq!(DatabaseBackend::from_url("postgresql://localhost/db"), Some(DatabaseBackend::Postgres));
    /// assert_eq!(DatabaseBackend::from_url("invalid://"), None);
    /// ```
    pub fn from_url(url: &str) -> Option<Self> {
        if url.starts_with("sqlite:") {
            Some(Self::Sqlite)
        } else if url.starts_with("postgres:") || url.starts_with("postgresql:") {
            Some(Self::Postgres)
        } else {
            None
        }
    }
}

/// SSL mode for PostgreSQL connections.
///
/// These modes correspond to PostgreSQL's libpq SSL mode settings.
/// See: https://www.postgresql.org/docs/current/libpq-ssl.html#LIBPQ-SSL-PROTECTION
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SslMode {
    /// Don't use SSL (only for development/testing)
    Disable,
    /// Try SSL first, fall back to non-SSL if unavailable
    #[default]
    Prefer,
    /// Require SSL but don't verify the server certificate
    Require,
    /// Require SSL and verify the server certificate against a CA
    VerifyCa,
    /// Require SSL, verify CA, and verify the server hostname matches the certificate
    VerifyFull,
}

impl SslMode {
    /// Convert to sqlx's PgSslMode
    fn to_pg_ssl_mode(self) -> PgSslMode {
        match self {
            SslMode::Disable => PgSslMode::Disable,
            SslMode::Prefer => PgSslMode::Prefer,
            SslMode::Require => PgSslMode::Require,
            SslMode::VerifyCa => PgSslMode::VerifyCa,
            SslMode::VerifyFull => PgSslMode::VerifyFull,
        }
    }

    /// Parse SSL mode from string (for environment variable configuration)
    ///
    /// # Examples
    ///
    /// ```
    /// # use ah_local_db::connection::SslMode;
    /// assert_eq!(SslMode::parse("require"), Some(SslMode::Require));
    /// assert_eq!(SslMode::parse("VERIFY-FULL"), Some(SslMode::VerifyFull));
    /// assert_eq!(SslMode::parse("invalid"), None);
    /// ```
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_lowercase().replace('_', "-").as_str() {
            "disable" | "disabled" => Some(Self::Disable),
            "prefer" => Some(Self::Prefer),
            "require" | "required" => Some(Self::Require),
            "verify-ca" | "verifyca" => Some(Self::VerifyCa),
            "verify-full" | "verifyfull" => Some(Self::VerifyFull),
            _ => None,
        }
    }
}

/// PostgreSQL-specific configuration for production deployments.
///
/// This configuration extends the base `PoolConfig` with PostgreSQL-specific
/// settings for SSL, statement timeouts, and other production requirements.
///
/// # Example
///
/// ```rust,no_run
/// # use ah_local_db::connection::{PostgresConfig, SslMode};
/// let config = PostgresConfig::production()
///     .with_ssl_mode(SslMode::VerifyFull)
///     .with_ssl_root_cert("/etc/ssl/certs/ca-bundle.crt")
///     .with_statement_timeout(30);
/// ```
#[derive(Debug, Clone)]
pub struct PostgresConfig {
    /// Base pool configuration (inherited)
    pub pool: PoolConfig,
    /// SSL mode for the connection
    pub ssl_mode: SslMode,
    /// Path to the SSL root certificate file (for VerifyCa/VerifyFull modes)
    pub ssl_root_cert: Option<String>,
    /// Statement timeout in seconds (0 = no timeout)
    pub statement_timeout: u64,
    /// Idle in transaction session timeout in seconds (0 = no timeout)
    pub idle_in_transaction_timeout: u64,
    /// Whether to require SSL connections (fails if SSL unavailable)
    /// This is a higher-level check than ssl_mode - if true, connection will
    /// be rejected if SSL negotiation fails even with Prefer mode
    pub require_ssl: bool,
    /// Application name to report to PostgreSQL (useful for monitoring)
    pub application_name: Option<String>,
}

impl Default for PostgresConfig {
    fn default() -> Self {
        Self {
            pool: PoolConfig::default(),
            ssl_mode: SslMode::Prefer,
            ssl_root_cert: None,
            statement_timeout: 30,
            idle_in_transaction_timeout: 60,
            require_ssl: false,
            application_name: Some("agent-harbor".to_string()),
        }
    }
}

impl PostgresConfig {
    /// Create a production-ready PostgreSQL configuration.
    ///
    /// This configuration:
    /// - Requires SSL connections
    /// - Uses larger connection pool (20-50 connections per M6 spec)
    /// - Sets appropriate timeouts
    pub fn production() -> Self {
        Self {
            pool: PoolConfig {
                min_connections: 5,
                max_connections: 50,
                connect_timeout: 10,
                max_lifetime: Some(1800), // 30 minutes
                idle_timeout: Some(600),  // 10 minutes
            },
            ssl_mode: SslMode::Require,
            ssl_root_cert: None,
            statement_timeout: 30,
            idle_in_transaction_timeout: 60,
            require_ssl: true,
            application_name: Some("agent-harbor".to_string()),
        }
    }

    /// Create a development PostgreSQL configuration.
    ///
    /// This configuration is suitable for local development:
    /// - SSL preferred but not required
    /// - Smaller connection pool
    /// - Shorter timeouts for faster feedback
    pub fn development() -> Self {
        Self {
            pool: PoolConfig {
                min_connections: 1,
                max_connections: 10,
                connect_timeout: 5,
                max_lifetime: Some(300), // 5 minutes
                idle_timeout: Some(60),  // 1 minute
            },
            ssl_mode: SslMode::Prefer,
            ssl_root_cert: None,
            statement_timeout: 30,
            idle_in_transaction_timeout: 60,
            require_ssl: false,
            application_name: Some("agent-harbor-dev".to_string()),
        }
    }

    /// Set the SSL mode for the connection.
    pub fn with_ssl_mode(mut self, mode: SslMode) -> Self {
        self.ssl_mode = mode;
        self
    }

    /// Set the path to the SSL root certificate file.
    pub fn with_ssl_root_cert(mut self, path: impl Into<String>) -> Self {
        self.ssl_root_cert = Some(path.into());
        self
    }

    /// Set the statement timeout in seconds.
    pub fn with_statement_timeout(mut self, seconds: u64) -> Self {
        self.statement_timeout = seconds;
        self
    }

    /// Set whether SSL is strictly required.
    pub fn with_require_ssl(mut self, require: bool) -> Self {
        self.require_ssl = require;
        self
    }

    /// Set the application name reported to PostgreSQL.
    pub fn with_application_name(mut self, name: impl Into<String>) -> Self {
        self.application_name = Some(name.into());
        self
    }

    /// Validate the PostgreSQL configuration.
    pub fn validate(&self) -> crate::Result<()> {
        // Validate base pool config first
        self.pool.validate()?;

        // Check SSL configuration consistency
        if self.require_ssl && self.ssl_mode == SslMode::Disable {
            return Err(crate::Error::generic(
                "require_ssl is true but ssl_mode is Disable - configuration conflict",
            ));
        }

        // VerifyCa and VerifyFull modes should have a root cert specified
        if matches!(self.ssl_mode, SslMode::VerifyCa | SslMode::VerifyFull)
            && self.ssl_root_cert.is_none()
        {
            // This is a warning, not an error - system certs may be used
            tracing::warn!(
                "SSL mode {:?} specified without ssl_root_cert - using system certificates",
                self.ssl_mode
            );
        }

        Ok(())
    }
}

/// Database connection pool configuration
#[derive(Debug, Clone)]
pub struct PoolConfig {
    /// Minimum number of connections in the pool
    pub min_connections: u32,
    /// Maximum number of connections in the pool
    pub max_connections: u32,
    /// Connection timeout in seconds
    pub connect_timeout: u64,
    /// Maximum lifetime of a connection in seconds
    pub max_lifetime: Option<u64>,
    /// Idle timeout in seconds
    pub idle_timeout: Option<u64>,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            min_connections: 1,
            max_connections: 10,
            connect_timeout: 30,
            max_lifetime: Some(1800), // 30 minutes
            idle_timeout: Some(600),  // 10 minutes
        }
    }
}

impl PoolConfig {
    /// Validate the pool configuration
    ///
    /// Returns an error if:
    /// - min_connections > max_connections
    /// - max_connections is 0
    /// - connect_timeout is 0
    pub fn validate(&self) -> crate::Result<()> {
        if self.max_connections == 0 {
            return Err(crate::Error::generic(
                "max_connections must be greater than 0",
            ));
        }
        if self.min_connections > self.max_connections {
            return Err(crate::Error::generic(
                "min_connections cannot exceed max_connections",
            ));
        }
        if self.connect_timeout == 0 {
            return Err(crate::Error::generic(
                "connect_timeout must be greater than 0",
            ));
        }
        Ok(())
    }
}

/// Database connection wrapper with connection pooling support.
///
/// This replaces the old rusqlite-based Database struct with sqlx's async
/// connection pooling. The backend (SQLite or PostgreSQL) is determined
/// automatically from the database URL.
/// Establishes the authenticated organization context on a caller-owned
/// transaction.
///
/// The persistence crate deliberately does not know how PostgreSQL proves an
/// organization context. Hosted serving supplies an implementation backed by
/// the platform's process-memory signer; local SQLite does not need one. The
/// transaction is opened here first so every query in a logical store operation
/// shares one transaction-local context and the provider cannot substitute a
/// different pool or credential.
#[async_trait::async_trait]
pub trait TenantTransactionContext: std::fmt::Debug + Send + Sync {
    async fn establish(
        &self,
        tx: &mut Transaction<'_, Any>,
        org_id: &str,
    ) -> std::result::Result<(), sqlx::Error>;
}

#[derive(Debug, Clone)]
pub struct Database {
    pool: AnyPool,
    backend: DatabaseBackend,
    /// Optional read-replica pool (the reader endpoint). When present,
    /// [`ReadConsistency::StaleTolerant`] reads are routed here; strong reads
    /// always use `pool` (the writer/primary). `None` means "no replica
    /// configured" and every read falls back to the primary — the safe
    /// default that can never serve a stale strong read.
    reader_pool: Option<AnyPool>,
    /// Explicit hosted request-context establisher. PostgreSQL tenant stores
    /// fail closed when this is absent; it is never inferred from environment,
    /// process globals, connection role, or owner credentials.
    tenant_transaction_context: Option<Arc<dyn TenantTransactionContext>>,
    /// Optional SQLite pool kept alive for shared memory databases.
    /// This is necessary because SQLite's shared memory mode only works
    /// while at least one connection remains open.
    _sqlite_pool_keeper: Option<SqlitePool>,
}

impl Database {
    /// Get the default agent-harbor base directory based on AH_HOME environment variable or platform defaults.
    ///
    /// This returns the base directory where agent-harbor stores its data files.
    /// Priority order (per State-Persistence.md):
    /// 1. AH_HOME environment variable (custom)
    /// 2. Platform-specific defaults:
    ///    - Linux: `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/`
    ///    - macOS: `~/Library/Application Support/agent-harbor/`
    ///    - Windows: `%LOCALAPPDATA%\agent-harbor/`
    ///
    /// In dev mode (`AH_DEV_MODE=1`), appends a worktree-specific suffix to ensure
    /// database isolation between worktrees. This prevents schema migration conflicts
    /// when multiple worktrees have different database versions.
    pub fn default_base_dir() -> crate::Result<PathBuf> {
        // Check AH_HOME first - if set, use it directly without worktree isolation
        // (assumes the user knows what they're doing with explicit configuration)
        if let Ok(ah_home) = std::env::var("AH_HOME") {
            return Ok(PathBuf::from(ah_home));
        }

        // Get platform-specific base directory
        let base_dir = Self::platform_base_dir()?;

        // In dev mode, add worktree isolation suffix
        if let Some(suffix) = ah_domain_types::get_worktree_suffix() {
            Ok(base_dir.join(suffix))
        } else {
            Ok(base_dir)
        }
    }

    /// Get the platform-specific base directory without worktree isolation.
    fn platform_base_dir() -> crate::Result<PathBuf> {
        #[cfg(target_os = "linux")]
        {
            let xdg_state_home =
                std::env::var("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|_| {
                    let home = std::env::var("HOME").expect("HOME environment variable not set");
                    PathBuf::from(home).join(".local").join("state")
                });
            Ok(xdg_state_home.join("agent-harbor"))
        }

        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME").expect("HOME environment variable not set");
            Ok(PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("agent-harbor"))
        }

        #[cfg(target_os = "windows")]
        {
            let local_appdata =
                std::env::var("LOCALAPPDATA").expect("LOCALAPPDATA environment variable not set");
            Ok(PathBuf::from(local_appdata).join("agent-harbor"))
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            // Fallback for other platforms
            let home = std::env::var("HOME").expect("HOME environment variable not set");
            Ok(PathBuf::from(home).join(".agent-harbor"))
        }
    }

    /// Get the default database path based on AH_HOME environment variable or platform defaults.
    ///
    /// Priority order (per State-Persistence.md):
    /// 1. AH_HOME environment variable (custom)
    /// 2. Platform-specific defaults:
    ///    - Linux: `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/state.db`
    ///    - macOS: `~/Library/Application Support/agent-harbor/state.db`
    ///    - Windows: `%LOCALAPPDATA%\agent-harbor\state.db`
    pub fn default_path() -> crate::Result<PathBuf> {
        Ok(Self::default_base_dir()?.join("state.db"))
    }

    /// Get the unified daemon/server database path.
    ///
    /// Resource lifecycles that are reconciled by the daemon must use this
    /// database rather than [`Self::default_path`]. Otherwise a CLI process can
    /// durably record an allocation in `state.db` while the daemon scans
    /// `daemon.sqlite`, making the write-ahead record invisible to recovery.
    pub fn default_daemon_path() -> crate::Result<PathBuf> {
        if let Ok(path) = std::env::var("AH_DAEMON_DB_PATH") {
            return Ok(PathBuf::from(path));
        }
        if let Ok(ah_home) = std::env::var("AH_HOME") {
            return Ok(PathBuf::from(ah_home).join("daemon.sqlite"));
        }

        let base = daemon_data_dir();
        let app_dir = base.join("agent-harbor");
        let app_dir = match ah_domain_types::get_worktree_suffix() {
            Some(suffix) => app_dir.join(suffix),
            None => app_dir,
        };
        Ok(app_dir.join("daemon.sqlite"))
    }

    /// Open the database at the default path with default pool configuration.
    pub async fn open_default() -> crate::Result<Self> {
        let path = Self::default_path()?;
        let url = format!("sqlite:{}", path.display());
        Self::open(&url, &PoolConfig::default()).await
    }

    /// Open the unified daemon/server database with default pool settings.
    pub async fn open_daemon_default() -> crate::Result<Self> {
        let path = Self::default_daemon_path()?;
        let url = format!("sqlite:{}", path.display());
        Self::open(&url, &PoolConfig::default()).await
    }

    /// Open a known native SQLite filename, preserving literal URI characters.
    /// URL/configuration callers should continue using [`Self::open`] instead.
    pub async fn open_sqlite_path(path: &Path, config: &PoolConfig) -> crate::Result<Self> {
        Self::open(&sqlite_url_from_path(path)?, config).await
    }

    /// Open a new database connection with the specified URL and pool configuration.
    ///
    /// The database backend (SQLite or PostgreSQL) is automatically detected from the URL:
    /// - SQLite: `sqlite:./path/to/db.sqlite` or `sqlite::memory:`
    /// - PostgreSQL: `postgres://user:pass@host/db` or `postgresql://user:pass@host/db`
    ///
    /// If the path doesn't exist (for SQLite), the database will be created.
    pub fn open(
        url: &str,
        config: &PoolConfig,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::Result<Self>> + Send + 'static>>
    {
        let url = url.to_string();
        let config = config.clone();
        Box::pin(async move {
            let url = url.as_str();
            let config = &config;
            // Ensure sqlx::any drivers are installed
            ensure_drivers_installed();

            // Validate configuration
            config.validate()?;

            // Detect backend
            let backend = DatabaseBackend::from_url(url).ok_or_else(|| {
                crate::Error::generic(format!("Unsupported database URL: {}", url))
            })?;

            // For SQLite file paths, ensure parent directory exists
            if backend == DatabaseBackend::Sqlite && !url.ends_with(":memory:") {
                if let Some(path_str) = url.strip_prefix("sqlite:") {
                    let path = Path::new(path_str);
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| {
                            crate::Error::generic(format!(
                                "Failed to create database directory {}: {}",
                                parent.display(),
                                e
                            ))
                        })?;
                    }
                }
            }

            // For SQLite, we need to run migrations on a SQLite-specific pool first,
            // then open the AnyPool connection. This is because sqlx::migrate! macro
            // doesn't work with AnyPool.
            //
            // For in-memory databases, we use SQLite's shared memory mode to ensure
            // the database persists across connections. The format is:
            // "sqlite:file::memory:?mode=memory&cache=shared"
            let is_in_memory = backend == DatabaseBackend::Sqlite && sqlite_url_is_memory(url);

            let migration_url = if backend == DatabaseBackend::Sqlite {
                if is_in_memory {
                    // Use one named shared-memory database per open. A stable
                    // `file::memory:?cache=shared` name makes every in-process
                    // test database share the same cache; a unique name still lets
                    // the migration pool and runtime AnyPool share this database
                    // without leaking rows across independent server instances.
                    if url.ends_with(":memory:") {
                        unique_sqlite_memory_url()
                    } else {
                        url.to_string()
                    }
                } else {
                    url.to_string()
                }
            } else {
                url.to_string()
            };

            let _sqlite_migration_lock = if backend == DatabaseBackend::Sqlite && !is_in_memory {
                acquire_sqlite_migration_lock(&migration_url).await?
            } else {
                None
            };

            let sqlite_pool_keeper = if backend == DatabaseBackend::Sqlite {
                // Create a SQLite pool for migrations.
                //
                // File databases are transitioned to WAL explicitly below,
                // after connecting without a journal-mode assignment. WAL is
                // persistent, so an existing WAL database must not re-request
                // that lock-taking transition on each open. In-memory SQLite
                // keeps its native MEMORY journal mode.
                //
                // - `busy_timeout(60s)` lets a contending writer wait for an
                //   active write transaction to drain instead of failing
                //   immediately with SQLITE_BUSY (errno 5, the "database is
                //   locked" surface). This is installed by SQLite before SQLx
                //   executes connection PRAGMAs.
                //
                // - `wal_autocheckpoint(100)` (pages) bounds WAL growth during
                //   migrations. One hundred default-sized pages is roughly
                //   400 KiB: frequent enough to avoid a large migration WAL,
                //   without paying a checkpoint cost for every statement.
                //
                // - `synchronous = FULL` and `fullfsync = ON` are the same
                //   durability policy the runtime pool applies; see
                //   `SQLITE_RUNTIME_CONNECTION_PRAGMAS`. Migrations are the one
                //   place that rewrites schema, so a torn upgrade is the worst
                //   thing a crash here can leave behind; the policy must not
                //   start only once migrations are done. `busy_timeout` stays
                //   the native builder call so SQLite installs the busy handler
                //   before SQLx executes any of these PRAGMAs.
                let sqlite_options = SqliteConnectOptions::from_str(&migration_url)
                    .map_err(|e| crate::Error::generic(format!("Invalid SQLite URL: {}", e)))?
                    .create_if_missing(true)
                    .busy_timeout(SQLITE_BUSY_TIMEOUT)
                    .pragma("synchronous", "FULL")
                    .pragma("fullfsync", "ON")
                    .pragma("wal_autocheckpoint", "100");

                // Keep a 240s floor above sqlx's default 30s budget when
                // pre-establishing `min_connections`, and honor a larger
                // caller-provided `PoolConfig.connect_timeout`. Under
                // `just test-rust` parallel load the first SQLite open can
                // stall on disk-saturated fsyncs from sibling test daemons;
                // too-small budgets surface as "pool timed out while waiting
                // for an open connection" before the WAL header can be written.
                let sqlite_pool = SqlitePoolOptions::new()
                    .min_connections(1)
                    .max_connections(1)
                    .acquire_timeout(sqlite_migration_acquire_timeout(config))
                    .connect_with(sqlite_options)
                    .await
                    .map_err(|e| {
                        crate::Error::generic(format!(
                            "Failed to connect SQLite pool for migrations: {}",
                            e
                        ))
                    })?;

                if !is_in_memory {
                    ensure_sqlite_file_uses_wal(&sqlite_pool).await?;
                }

                repair_known_migration_checksums_for_sqlite(&sqlite_pool).await?;
                repair_e7d_tenant_to_org_metadata_for_sqlite(&sqlite_pool).await?;

                // Run migrations on the SQLite pool
                sqlx::migrate!("./migrations").run(&sqlite_pool).await.map_err(|e| {
                    crate::Error::migration(format!("Failed to run migrations: {}", e))
                })?;

                // For in-memory databases, keep the pool alive to maintain the shared memory database
                // For file-based databases, we can close it
                if is_in_memory {
                    Some(sqlite_pool)
                } else {
                    sqlite_pool.close().await;
                    None
                }
            } else {
                // PostgreSQL: the `sqlx::migrate!` macro does not work against an
                // `AnyPool`, so run the PostgreSQL-flavoured migration set on a
                // throwaway `PgPool` first, exactly as `open_postgres` does. The
                // default `./migrations` set is the SQLite dialect (its
                // `initial_schema` uses `INTEGER PRIMARY KEY AUTOINCREMENT`, which
                // PostgreSQL rejects); the durable-HA tables live in the
                // portable `./migrations/postgres` set.
                let pg_options = PgConnectOptions::from_str(url)
                    .map_err(|e| crate::Error::generic(format!("Invalid PostgreSQL URL: {}", e)))?;
                let pg_pool = PgPoolOptions::new()
                    .min_connections(1)
                    .max_connections(1)
                    .acquire_timeout(Duration::from_secs(config.connect_timeout))
                    .connect_with(pg_options)
                    .await
                    .map_err(|e| {
                        crate::Error::generic(format!(
                            "Failed to connect PostgreSQL pool for migrations: {}",
                            e
                        ))
                    })?;

                migrate_postgres_to_current(&pg_pool).await?;

                pg_pool.close().await;
                None
            };

            // Now create the AnyPool connection
            // Use the same migration URL to ensure we connect to the same database
            let final_url = if backend == DatabaseBackend::Sqlite && url.ends_with(":memory:") {
                &migration_url
            } else {
                url
            };

            let mut connect_options = AnyConnectOptions::from_str(final_url)
                .map_err(|e| crate::Error::generic(format!("Invalid database URL: {}", e)))?;

            // Disable statement logging for better performance
            connect_options = connect_options.disable_statement_logging();

            // Configure pool
            let mut pool_options = AnyPoolOptions::new()
                .min_connections(config.min_connections)
                .max_connections(config.max_connections)
                .acquire_timeout(Duration::from_secs(config.connect_timeout));

            if let Some(max_lifetime) = config.max_lifetime {
                pool_options = pool_options.max_lifetime(Duration::from_secs(max_lifetime));
            }

            if let Some(idle_timeout) = config.idle_timeout {
                pool_options = pool_options.idle_timeout(Duration::from_secs(idle_timeout));
            }

            // SQLite per-connection PRAGMA hook.
            //
            // `busy_timeout`, `synchronous`, `fullfsync` and `wal_autocheckpoint`
            // are per-connection settings, so the durability policy has to be
            // reapplied on every physical connection the pool establishes — the
            // migration keeper's copy does not carry over, and a connection
            // opened later to satisfy `min_connections`/growth would otherwise
            // run on SQLite's defaults. WAL itself is deliberately absent here:
            // file databases inherit the persistent mode established under the
            // migration lock, while in-memory databases retain MEMORY mode.
            //
            // The earlier attempt to set this via URL query string
            // (`?_busy_timeout=5000&_journal_mode=WAL`, commit 8fbc74d0d) was
            // rejected by `AnyConnectOptions::from_str`'s strict allowlist —
            // sqlx::any does not forward SQLite-specific query params to
            // `SqliteConnectOptions` — and had to be reverted (745dbf6aa).
            // The correct mechanism, called out in that revert as a follow-up, is
            // the `after_connect` hook. Raw SQL is required because SQLx's Any
            // connection options do not expose SQLite-specific structured options.
            //
            // `wal_autocheckpoint` must also be set here, on the *runtime* pool —
            // not only on the migration keeper above. For on-disk databases the
            // keeper is closed right after migrations, so the keeper's
            // `wal_autocheckpoint(100)` no longer applies once requests start; the
            // AnyPool connections that actually serve traffic would otherwise use
            // SQLite's default 1,000-page threshold, allowing the WAL to grow much
            // larger during sustained writes.
            if backend == DatabaseBackend::Sqlite {
                use sqlx::Executor;
                pool_options = pool_options.after_connect(|conn, _meta| {
                    Box::pin(async move {
                        // Install the busy handler first so any subsequent pragma
                        // that touches database state observes the production
                        // contention budget.
                        for (name, statement) in SQLITE_RUNTIME_CONNECTION_PRAGMAS {
                            conn.execute(statement).await.map_err(|error| {
                                sqlx::Error::Protocol(format!(
                                    "failed to configure SQLite runtime {name}: {error}"
                                ))
                            })?;
                        }
                        Ok(())
                    })
                });
            }

            // Create pool
            let pool = pool_options.connect_with(connect_options).await.map_err(|e| {
                crate::Error::generic(format!("Failed to connect to database: {}", e))
            })?;

            Ok(Self {
                pool,
                backend,
                reader_pool: None,
                tenant_transaction_context: None,
                _sqlite_pool_keeper: sqlite_pool_keeper,
            })
        })
    }

    /// Connect to an already-migrated PostgreSQL database without attempting
    /// schema changes.
    ///
    /// Dedicated gateway/worker processes use a least-privilege runtime role;
    /// they must never require the migration-capable credential held by the HTTP
    /// boot path. Startup therefore verifies connectivity to the existing schema
    /// but leaves migration ownership entirely with the designated migrator.
    pub async fn connect_existing_postgres(url: &str, config: &PoolConfig) -> crate::Result<Self> {
        ensure_drivers_installed();
        config.validate()?;
        let backend = DatabaseBackend::from_url(url)
            .ok_or_else(|| crate::Error::generic(format!("Unsupported database URL: {url}")))?;
        if backend != DatabaseBackend::Postgres {
            return Err(crate::Error::generic(
                "connect_existing_postgres requires a PostgreSQL URL",
            ));
        }

        let connect_options = AnyConnectOptions::from_str(url)
            .map_err(|error| crate::Error::generic(format!("Invalid PostgreSQL URL: {error}")))?
            .disable_statement_logging();
        let mut pool_options = AnyPoolOptions::new()
            .min_connections(config.min_connections)
            .max_connections(config.max_connections)
            .acquire_timeout(Duration::from_secs(config.connect_timeout));
        if let Some(max_lifetime) = config.max_lifetime {
            pool_options = pool_options.max_lifetime(Duration::from_secs(max_lifetime));
        }
        if let Some(idle_timeout) = config.idle_timeout {
            pool_options = pool_options.idle_timeout(Duration::from_secs(idle_timeout));
        }
        let pool = pool_options.connect_with(connect_options).await.map_err(|error| {
            crate::Error::generic(format!(
                "Failed to connect to existing PostgreSQL database: {error}"
            ))
        })?;
        sqlx::query("SELECT 1").execute(&pool).await.map_err(|error| {
            crate::Error::generic(format!("PostgreSQL readiness failed: {error}"))
        })?;

        Ok(Self {
            pool,
            backend,
            reader_pool: None,
            tenant_transaction_context: None,
            _sqlite_pool_keeper: None,
        })
    }

    /// Open an in-memory SQLite database for testing.
    ///
    /// Uses a single pooled connection. An in-memory SQLite DB lives entirely
    /// in the `cache=shared` region, reached over the pool's connections; with
    /// more than one connection, back-to-back queries can land on *different*
    /// connections whose shared-cache table locks race, so a query may observe
    /// a stale view (e.g. a row this process just revoked still appears active)
    /// or hit a transient lock. The on-disk `wal_autocheckpoint` mitigation
    /// does not help here because `:memory:` silently uses the MEMORY journal,
    /// not WAL. Single-threaded callers only trip this when the host is heavily
    /// loaded and the pool spreads work across connections — which is exactly
    /// why such tests pass in isolation but flake under full-suite load. One
    /// connection serializes all access to the single shared in-memory DB,
    /// which is correct and what an in-memory test database wants (it gains
    /// nothing from pool concurrency).
    pub async fn open_in_memory() -> crate::Result<Self> {
        let config = PoolConfig {
            min_connections: 1,
            max_connections: 1,
            ..PoolConfig::default()
        };
        Self::open("sqlite::memory:", &config).await
    }

    /// Get a reference to the underlying connection pool.
    ///
    /// This is the **writer/primary** pool. Strong reads and all writes use it.
    /// Stale-tolerant history/analytics reads should instead route through
    /// [`Database::reader_pool`] so they can use a replica when one is
    /// configured.
    pub fn pool(&self) -> &AnyPool {
        &self.pool
    }

    /// Attach a read-replica (reader endpoint) pool to this `Database`.
    ///
    /// Once set, [`ReadConsistency::StaleTolerant`] reads route to this pool
    /// while [`ReadConsistency::Strong`] reads (authz, membership, shard
    /// ownership, lease/operation state, read-after-write) keep using the
    /// primary. Consumes + returns `self` for builder-style wiring. When this
    /// is never called, every read transparently falls back to the primary —
    /// the safe default.
    pub fn with_reader_pool(mut self, reader: AnyPool) -> Self {
        self.reader_pool = Some(reader);
        self
    }

    /// Attach the only authority allowed to establish PostgreSQL request org
    /// context. Hosted serving wires this from typed platform state.
    pub fn with_tenant_transaction_context(
        mut self,
        context: Arc<dyn TenantTransactionContext>,
    ) -> Self {
        self.tenant_transaction_context = Some(context);
        self
    }

    /// Whether hosted request org-context authority is attached.
    pub fn has_tenant_transaction_context(&self) -> bool {
        self.tenant_transaction_context.is_some()
    }

    /// Begin one logical tenant-store operation and establish its authenticated
    /// org context before returning the transaction to the store.
    ///
    /// PostgreSQL always requires an explicit provider and fails closed when it
    /// is absent. SQLite remains the explicit local/single-user compatibility
    /// path and simply receives a normal transaction.
    pub async fn begin_tenant_tx(&self, org_id: &str) -> crate::Result<Transaction<'_, Any>> {
        let mut tx = self.pool.begin().await?;
        match (&self.backend, &self.tenant_transaction_context) {
            (DatabaseBackend::Postgres, Some(context)) => {
                context.establish(&mut tx, org_id).await?;
            }
            (DatabaseBackend::Postgres, None) => {
                return Err(crate::Error::generic(
                    "PostgreSQL tenant transaction refused: no explicit org-context provider",
                ));
            }
            (DatabaseBackend::Sqlite, Some(context)) => {
                context.establish(&mut tx, org_id).await?;
            }
            (DatabaseBackend::Sqlite, None) => {}
        }
        Ok(tx)
    }

    /// Whether a replica reader endpoint is configured.
    pub fn has_reader(&self) -> bool {
        self.reader_pool.is_some()
    }

    /// Route a read to the correct pool for its required consistency
    /// (Durable-Execution-State-and-HA §4 read-routing policy).
    ///
    /// - [`ReadConsistency::Strong`] → **always** the writer/primary pool. A
    ///   strong read can NEVER be served from a replica, so there is no path by
    ///   which an authz/membership/shard-ownership/lease-state/read-after-write
    ///   read silently observes a lagging replica.
    /// - [`ReadConsistency::StaleTolerant`] → the replica reader pool when one
    ///   is configured, otherwise the primary (safe fallback).
    ///
    /// Stores call this with the consistency each read requires, so the routing
    /// policy is enforced in code rather than relying on convention.
    pub fn reader_pool(&self, consistency: ReadConsistency) -> &AnyPool {
        match consistency {
            // Strong reads are pinned to the primary — the load-bearing
            // invariant of the read-routing policy.
            ReadConsistency::Strong => &self.pool,
            ReadConsistency::StaleTolerant => self.reader_pool.as_ref().unwrap_or(&self.pool),
        }
    }

    /// Route the connection pool for a store `S` according to its declared
    /// [`RoutedReads::READ_CONSISTENCY`]. This is how callers obtain the
    /// correct pool to build a store from: a strong-read store
    /// (authz/membership/shard ownership/lease/operation state) always gets
    /// the primary; a stale-tolerant store may get the replica reader.
    ///
    /// Because the consistency is a type-level constant, the routing decision
    /// is fixed by the store type and cannot be overridden at the call site —
    /// you cannot accidentally route an authorization read at a replica.
    pub fn store_pool<S: RoutedReads>(&self) -> &AnyPool {
        self.reader_pool(S::READ_CONSISTENCY)
    }

    /// Get the database backend type.
    pub fn backend(&self) -> DatabaseBackend {
        self.backend
    }

    /// Close the database connection pool.
    pub async fn close(self) {
        self.pool.close().await;
    }

    /// Open a PostgreSQL database connection with production-ready configuration.
    ///
    /// This method provides enhanced PostgreSQL support with:
    /// - SSL/TLS configuration
    /// - Statement timeouts
    /// - Optimized pool settings for production
    ///
    /// # Arguments
    ///
    /// * `url` - PostgreSQL connection URL (postgres:// or postgresql://)
    /// * `config` - PostgreSQL-specific configuration
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use ah_local_db::connection::{Database, PostgresConfig, SslMode};
    /// # async fn example() -> ah_local_db::Result<()> {
    /// let config = PostgresConfig::production()
    ///     .with_ssl_mode(SslMode::VerifyFull);
    /// let db = Database::open_postgres("postgres://localhost/mydb", &config).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn open_postgres(url: &str, config: &PostgresConfig) -> crate::Result<Self> {
        // Ensure sqlx::any drivers are installed
        ensure_drivers_installed();

        // Validate configuration
        config.validate()?;

        // Verify this is a PostgreSQL URL
        let backend = DatabaseBackend::from_url(url)
            .ok_or_else(|| crate::Error::generic(format!("Unsupported database URL: {}", url)))?;

        if backend != DatabaseBackend::Postgres {
            return Err(crate::Error::generic(
                "open_postgres requires a PostgreSQL URL (postgres:// or postgresql://)",
            ));
        }

        // Parse the base URL and apply PostgreSQL-specific options
        let pg_options = PgConnectOptions::from_str(url)
            .map_err(|e| crate::Error::generic(format!("Invalid PostgreSQL URL: {}", e)))?
            .ssl_mode(config.ssl_mode.to_pg_ssl_mode())
            .statement_cache_capacity(100);

        // Apply SSL root certificate if specified
        let pg_options = if let Some(ref cert_path) = config.ssl_root_cert {
            pg_options.ssl_root_cert(cert_path)
        } else {
            pg_options
        };

        // Apply application name if specified
        let pg_options = if let Some(ref app_name) = config.application_name {
            pg_options.application_name(app_name)
        } else {
            pg_options
        };

        // Disable statement logging for better performance
        let pg_options = pg_options.disable_statement_logging();

        // Configure pool for PostgreSQL
        let mut pool_options = PgPoolOptions::new()
            .min_connections(config.pool.min_connections)
            .max_connections(config.pool.max_connections)
            .acquire_timeout(Duration::from_secs(config.pool.connect_timeout));

        if let Some(max_lifetime) = config.pool.max_lifetime {
            pool_options = pool_options.max_lifetime(Duration::from_secs(max_lifetime));
        }

        if let Some(idle_timeout) = config.pool.idle_timeout {
            pool_options = pool_options.idle_timeout(Duration::from_secs(idle_timeout));
        }

        // Create PgPool first for migrations, then convert to AnyPool
        let pg_pool = pool_options.connect_with(pg_options).await.map_err(|e| {
            crate::Error::generic(format!("Failed to connect to PostgreSQL: {}", e))
        })?;

        // If require_ssl is set, verify SSL is actually being used
        if config.require_ssl {
            let ssl_in_use: bool = sqlx::query_scalar("SELECT ssl_is_used()")
                .fetch_one(&pg_pool)
                .await
                .map_err(|e| crate::Error::generic(format!("Failed to check SSL status: {}", e)))?;

            if !ssl_in_use {
                pg_pool.close().await;
                return Err(crate::Error::generic(
                    "SSL is required but connection is not using SSL",
                ));
            }
        }

        // Set statement timeout if configured (in milliseconds)
        if config.statement_timeout > 0 {
            let timeout_ms = config.statement_timeout * 1000;
            sqlx::query(&format!("SET statement_timeout = {}", timeout_ms))
                .execute(&pg_pool)
                .await
                .map_err(|e| {
                    crate::Error::generic(format!("Failed to set statement_timeout: {}", e))
                })?;
        }

        // Set idle in transaction timeout if configured
        if config.idle_in_transaction_timeout > 0 {
            let timeout_ms = config.idle_in_transaction_timeout * 1000;
            sqlx::query(&format!(
                "SET idle_in_transaction_session_timeout = {}",
                timeout_ms
            ))
            .execute(&pg_pool)
            .await
            .map_err(|e| {
                crate::Error::generic(format!(
                    "Failed to set idle_in_transaction_session_timeout: {}",
                    e
                ))
            })?;
        }

        // Run PostgreSQL migrations.
        //
        // The default `./migrations` set is the SQLite dialect: its
        // `initial_schema` uses `INTEGER PRIMARY KEY AUTOINCREMENT`, which
        // PostgreSQL rejects (`syntax error at or near "AUTOINCREMENT"`).
        // The PostgreSQL-flavoured set lives in `./migrations/postgres` and
        // carries the durable-HA tables (instance_leases, server_nodes,
        // shards, operations, executor_accepted_epochs, executor_gateways,
        // commands, executor_command_journal, session_events,
        // session_event_cursors) plus the vault/device/pkce schema, all in
        // portable TEXT/INTEGER types so the `Any`-driver stores bind
        // identically across both backends.
        migrate_postgres_to_current(&pg_pool).await?;

        // Convert PgPool to AnyPool for uniform interface
        // We need to close the PgPool and reopen as AnyPool
        pg_pool.close().await;

        // Reopen as AnyPool
        let mut connect_options = AnyConnectOptions::from_str(url)
            .map_err(|e| crate::Error::generic(format!("Invalid database URL: {}", e)))?;
        connect_options = connect_options.disable_statement_logging();

        let mut pool_options = AnyPoolOptions::new()
            .min_connections(config.pool.min_connections)
            .max_connections(config.pool.max_connections)
            .acquire_timeout(Duration::from_secs(config.pool.connect_timeout));

        if let Some(max_lifetime) = config.pool.max_lifetime {
            pool_options = pool_options.max_lifetime(Duration::from_secs(max_lifetime));
        }

        if let Some(idle_timeout) = config.pool.idle_timeout {
            pool_options = pool_options.idle_timeout(Duration::from_secs(idle_timeout));
        }

        let pool = pool_options
            .connect_with(connect_options)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to connect to database: {}", e)))?;

        Ok(Self {
            pool,
            backend,
            reader_pool: None,
            tenant_transaction_context: None,
            _sqlite_pool_keeper: None,
        })
    }

    /// Perform a health check on the database connection.
    ///
    /// This method checks:
    /// - Connection pool is operational
    /// - Database can be queried
    /// - Returns pool statistics
    ///
    /// Use this for /healthz/db endpoints in production deployments.
    ///
    /// # Returns
    ///
    /// Returns a `HealthCheckResult` with pool statistics and connection status.
    pub async fn health_check(&self) -> crate::Result<HealthCheckResult> {
        let start = std::time::Instant::now();

        // Execute a simple query to verify the connection is working
        let query_result = match self.backend {
            DatabaseBackend::Sqlite => sqlx::query("SELECT 1").execute(self.pool()).await,
            DatabaseBackend::Postgres => sqlx::query("SELECT 1").execute(self.pool()).await,
        };

        let latency = start.elapsed();

        match query_result {
            Ok(_) => {
                // Get pool statistics
                let pool_size = self.pool.size();
                let idle_connections = self.pool.num_idle() as u32;

                Ok(HealthCheckResult {
                    healthy: true,
                    backend: self.backend,
                    latency,
                    pool_size,
                    idle_connections,
                    error: None,
                })
            }
            Err(e) => Ok(HealthCheckResult {
                healthy: false,
                backend: self.backend,
                latency,
                pool_size: self.pool.size(),
                idle_connections: self.pool.num_idle() as u32,
                error: Some(format!("Health check query failed: {}", e)),
            }),
        }
    }

    /// Get current connection pool statistics.
    ///
    /// Useful for monitoring and debugging connection pool behavior.
    pub fn pool_stats(&self) -> PoolStats {
        PoolStats {
            size: self.pool.size(),
            idle: self.pool.num_idle() as u32,
            backend: self.backend,
        }
    }
}

#[cfg(target_os = "windows")]
fn daemon_data_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(target_os = "macos")]
fn daemon_data_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Library")
        .join("Application Support")
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn daemon_data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .map(|home| home.join(".local").join("share"))
        })
        .unwrap_or_else(|| PathBuf::from(".").join(".local").join("share"))
}

/// Result of a database health check.
///
/// This struct provides detailed information about the database connection status,
/// suitable for returning from health check endpoints.
#[derive(Debug, Clone)]
pub struct HealthCheckResult {
    /// Whether the database is healthy and responsive
    pub healthy: bool,
    /// The database backend type
    pub backend: DatabaseBackend,
    /// Time taken to execute the health check query
    pub latency: Duration,
    /// Total number of connections in the pool
    pub pool_size: u32,
    /// Number of idle (available) connections
    pub idle_connections: u32,
    /// Error message if the health check failed
    pub error: Option<String>,
}

impl HealthCheckResult {
    /// Check if the database is healthy.
    pub fn is_healthy(&self) -> bool {
        self.healthy
    }

    /// Get the latency as milliseconds for metrics reporting.
    pub fn latency_ms(&self) -> u64 {
        self.latency.as_millis() as u64
    }
}

/// Connection pool statistics.
#[derive(Debug, Clone)]
pub struct PoolStats {
    /// Total number of connections in the pool
    pub size: u32,
    /// Number of idle (available) connections
    pub idle: u32,
    /// The database backend type
    pub backend: DatabaseBackend,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::Instant;

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-local-db-test-logs");
            std::fs::create_dir_all(&dir).expect("create test log directory");
            let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let file = std::fs::File::create(&path).expect("create test log file");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct RuntimeSqlitePragmas {
        journal_mode: String,
        synchronous: i64,
        fullfsync: i64,
        busy_timeout: i64,
        wal_autocheckpoint: i64,
    }

    async fn read_runtime_sqlite_pragmas(
        connection: &mut sqlx::AnyConnection,
    ) -> RuntimeSqlitePragmas {
        RuntimeSqlitePragmas {
            journal_mode: sqlx::query_scalar("PRAGMA journal_mode")
                .fetch_one(&mut *connection)
                .await
                .expect("read runtime journal mode"),
            synchronous: sqlx::query_scalar("PRAGMA synchronous")
                .fetch_one(&mut *connection)
                .await
                .expect("read runtime synchronous setting"),
            fullfsync: sqlx::query_scalar("PRAGMA fullfsync")
                .fetch_one(&mut *connection)
                .await
                .expect("read runtime fullfsync setting"),
            busy_timeout: sqlx::query_scalar("PRAGMA busy_timeout")
                .fetch_one(&mut *connection)
                .await
                .expect("read runtime busy timeout"),
            wal_autocheckpoint: sqlx::query_scalar("PRAGMA wal_autocheckpoint")
                .fetch_one(&mut *connection)
                .await
                .expect("read runtime WAL autocheckpoint"),
        }
    }

    fn assert_runtime_sqlite_pragmas(actual: &RuntimeSqlitePragmas, expected_journal_mode: &str) {
        assert_eq!(
            actual.journal_mode.to_ascii_lowercase(),
            expected_journal_mode,
            "runtime connection must inherit the expected journal mode"
        );
        assert_eq!(actual.synchronous, 2, "synchronous must be FULL");
        assert_eq!(
            actual.fullfsync, 1,
            "fullfsync must be requested (policy, not a hardware guarantee off macOS)"
        );
        assert_eq!(
            actual.busy_timeout, 60_000,
            "busy timeout must be 60 seconds"
        );
        assert_eq!(
            actual.wal_autocheckpoint, 100,
            "runtime WAL autocheckpoint must be 100 pages"
        );
    }

    #[test]
    fn test_database_url_parsing() {
        // Test SQLite URL detection
        assert_eq!(
            DatabaseBackend::from_url("sqlite::memory:"),
            Some(DatabaseBackend::Sqlite)
        );
        assert_eq!(
            DatabaseBackend::from_url("sqlite:./db.sqlite"),
            Some(DatabaseBackend::Sqlite)
        );
        assert_eq!(
            DatabaseBackend::from_url("sqlite:/absolute/path/db.sqlite"),
            Some(DatabaseBackend::Sqlite)
        );

        // Test PostgreSQL URL detection
        assert_eq!(
            DatabaseBackend::from_url("postgres://localhost/db"),
            Some(DatabaseBackend::Postgres)
        );
        assert_eq!(
            DatabaseBackend::from_url("postgresql://user:pass@host:5432/db"),
            Some(DatabaseBackend::Postgres)
        );

        // Test invalid URLs
        assert_eq!(DatabaseBackend::from_url("invalid://"), None);
        assert_eq!(DatabaseBackend::from_url("mysql://localhost/db"), None);
        assert_eq!(DatabaseBackend::from_url(""), None);
    }

    #[test]
    fn test_pool_config_validation() {
        // Valid configuration
        let config = PoolConfig::default();
        assert!(config.validate().is_ok());

        // Invalid: max_connections is 0
        let config = PoolConfig {
            max_connections: 0,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Invalid: min_connections > max_connections
        let config = PoolConfig {
            min_connections: 10,
            max_connections: 5,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Invalid: connect_timeout is 0
        let config = PoolConfig {
            connect_timeout: 0,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Valid: min_connections == max_connections
        let config = PoolConfig {
            min_connections: 5,
            max_connections: 5,
            ..Default::default()
        };
        assert!(config.validate().is_ok());
    }

    #[test]
    fn sqlite_migration_acquire_timeout_honors_larger_pool_budget() {
        let default_timeout = sqlite_migration_acquire_timeout(&PoolConfig::default());
        assert_eq!(
            default_timeout,
            Duration::from_secs(SQLITE_MIGRATION_ACQUIRE_TIMEOUT_FLOOR_SECS),
            "default SQLite migration startup keeps the full-suite 240s floor"
        );

        let configured_timeout = sqlite_migration_acquire_timeout(&PoolConfig {
            connect_timeout: 240,
            ..PoolConfig::default()
        });
        assert_eq!(
            configured_timeout,
            Duration::from_secs(240),
            "larger caller startup budgets must apply to the migration pool, \
             not only the final AnyPool"
        );
    }

    #[test]
    fn test_backend_detection_from_url() {
        // This is the same as test_database_url_parsing but with a different name
        // to match the test name in the status file
        assert_eq!(
            DatabaseBackend::from_url("sqlite::memory:"),
            Some(DatabaseBackend::Sqlite)
        );
        assert_eq!(
            DatabaseBackend::from_url("postgres://localhost/db"),
            Some(DatabaseBackend::Postgres)
        );
    }

    #[tokio::test]
    async fn test_open_in_memory() {
        let db = Database::open_in_memory().await.unwrap();
        assert_eq!(db.backend(), DatabaseBackend::Sqlite);

        // Verify migrations ran by checking if tables exist
        let result: Result<(i64,), sqlx::Error> = sqlx::query_as(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='tasks'",
        )
        .fetch_one(db.pool())
        .await;

        match result {
            Ok((count,)) => {
                assert_eq!(count, 1, "tasks table should exist after migrations");
            }
            Err(e) => {
                panic!("Failed to query sqlite_master: {}", e);
            }
        }

        db.close().await;
    }

    #[tokio::test]
    async fn concurrent_file_backed_sqlite_opens_serialize_migrations() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("concurrent.sqlite");
        let db_url = format!("sqlite:{}", db_path.display());
        let first_config = PoolConfig::default();
        let second_config = PoolConfig::default();

        let (first, second) = tokio::join!(
            Database::open(&db_url, &first_config),
            Database::open(&db_url, &second_config)
        );
        let first = first.expect("first concurrent open should migrate");
        let second = second.expect("second concurrent open should wait for migrations");

        for db in [&first, &second] {
            let task_table_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='tasks'",
            )
            .fetch_one(db.pool())
            .await
            .expect("query migrated schema");
            assert_eq!(task_table_count, 1, "tasks table should exist");
        }

        first.close().await;
        second.close().await;
    }

    /// Runtime connections must configure only per-connection settings, with
    /// the busy handler installed before settings that may inspect DB state.
    ///
    /// @tag database
    /// @tag regression
    #[test]
    fn runtime_sqlite_pragmas_exclude_journal_mode_transitions() {
        let mut log = TestLog::new("runtime-sqlite-pragmas");
        log.record(format!(
            "configured pragmas: {SQLITE_RUNTIME_CONNECTION_PRAGMAS:?}"
        ));

        assert_eq!(
            SQLITE_RUNTIME_CONNECTION_PRAGMAS,
            [
                ("busy_timeout", "PRAGMA busy_timeout = 60000"),
                ("synchronous", "PRAGMA synchronous = FULL"),
                ("fullfsync", "PRAGMA fullfsync = ON"),
                ("wal_autocheckpoint", "PRAGMA wal_autocheckpoint = 100"),
            ],
            "runtime SQLite configuration must stay ordered and must not reassert persistent WAL mode"
        );
    }

    /// Persistent WAL databases take the inspection-only migration path. This
    /// decision is the lowest-level regression guard for avoiding a redundant
    /// lock-taking `journal_mode` assignment on every open.
    ///
    /// @tag database
    /// @tag regression
    #[test]
    fn existing_wal_mode_does_not_require_a_transition() {
        let mut log = TestLog::new("existing-wal-transition-decision");

        for existing_wal in ["wal", "WAL", "Wal"] {
            let requires_transition = sqlite_journal_mode_requires_wal_transition(existing_wal);
            log.record(format!(
                "current_mode={existing_wal:?} requires_transition={requires_transition}"
            ));
            assert!(
                !requires_transition,
                "existing WAL mode {existing_wal:?} must use the inspection-only path"
            );
        }

        for legacy_mode in ["delete", "truncate", "persist", "memory", "off"] {
            let requires_transition = sqlite_journal_mode_requires_wal_transition(legacy_mode);
            log.record(format!(
                "current_mode={legacy_mode:?} requires_transition={requires_transition}"
            ));
            assert!(
                requires_transition,
                "legacy file journal mode {legacy_mode:?} must be transitioned to WAL"
            );
        }
    }

    /// A newly created file DB is transitioned to WAL once, and every runtime
    /// pool connection receives the required per-connection settings.
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn fresh_file_database_initializes_wal_and_runtime_pragmas() {
        let mut log = TestLog::new("fresh-file-wal-runtime-pragmas");
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("fresh.sqlite");
        let db_url = format!("sqlite:{}", db_path.display());
        let config = PoolConfig {
            min_connections: 2,
            max_connections: 2,
            ..PoolConfig::default()
        };

        let db = Database::open(&db_url, &config).await.expect("open fresh database");
        let mut first = db.pool().acquire().await.expect("acquire first runtime connection");
        let mut second = db.pool().acquire().await.expect("acquire second runtime connection");
        let first_pragmas = read_runtime_sqlite_pragmas(&mut first).await;
        let second_pragmas = read_runtime_sqlite_pragmas(&mut second).await;
        log.record(format!("first runtime connection: {first_pragmas:?}"));
        log.record(format!("second runtime connection: {second_pragmas:?}"));

        assert_runtime_sqlite_pragmas(&first_pragmas, "wal");
        assert_runtime_sqlite_pragmas(&second_pragmas, "wal");

        drop(second);
        drop(first);
        db.close().await;
    }

    /// A pre-existing rollback-journal DB is upgraded to persistent WAL mode
    /// before migrations run, without losing its existing contents.
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn legacy_delete_journal_database_transitions_to_wal() {
        let mut log = TestLog::new("legacy-delete-to-wal");
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("legacy.sqlite");
        let db_url = format!("sqlite:{}", db_path.display());
        let legacy_options = SqliteConnectOptions::from_str(&db_url)
            .expect("parse legacy database URL")
            .create_if_missing(true);
        let legacy_pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .connect_with(legacy_options)
            .await
            .expect("create legacy database");
        let legacy_mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
            .fetch_one(&legacy_pool)
            .await
            .expect("force legacy rollback journal mode");
        assert_eq!(legacy_mode.to_ascii_lowercase(), "delete");
        sqlx::query("CREATE TABLE legacy_marker (value TEXT NOT NULL)")
            .execute(&legacy_pool)
            .await
            .expect("create legacy marker table");
        sqlx::query("INSERT INTO legacy_marker (value) VALUES ('preserved')")
            .execute(&legacy_pool)
            .await
            .expect("insert legacy marker");
        legacy_pool.close().await;
        log.record("legacy database created in DELETE mode");

        let db = Database::open(&db_url, &PoolConfig::default())
            .await
            .expect("open and migrate legacy database");
        let mut connection = db.pool().acquire().await.expect("acquire runtime connection");
        let pragmas = read_runtime_sqlite_pragmas(&mut connection).await;
        let marker: String = sqlx::query_scalar("SELECT value FROM legacy_marker")
            .fetch_one(&mut *connection)
            .await
            .expect("read preserved legacy marker");
        log.record(format!("migrated runtime connection: {pragmas:?}"));

        assert_runtime_sqlite_pragmas(&pragmas, "wal");
        assert_eq!(
            marker, "preserved",
            "legacy contents must survive WAL initialization"
        );

        drop(connection);
        db.close().await;
    }

    /// Existing WAL databases must reopen within a bounded interval while a
    /// long-lived runtime pool connection has an active read snapshot. The
    /// transition-decision unit test above guards the exact no-assignment rule;
    /// this test verifies that rule remains correctly wired through
    /// `Database::open`, migrations, migration-pool teardown, and AnyPool setup.
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn existing_wal_database_open_is_bounded_with_active_reader() {
        const OPEN_BOUND: Duration = Duration::from_secs(5);

        let mut log = TestLog::new("existing-wal-open-active-reader");
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("active-reader.sqlite");
        let db_url = format!("sqlite:{}", db_path.display());
        let config = PoolConfig {
            min_connections: 1,
            max_connections: 1,
            ..PoolConfig::default()
        };

        let first = Database::open(&db_url, &config).await.expect("open first database");
        sqlx::query("CREATE TABLE contention_probe (id INTEGER PRIMARY KEY)")
            .execute(first.pool())
            .await
            .expect("create contention probe table");
        sqlx::query("INSERT INTO contention_probe (id) VALUES (1)")
            .execute(first.pool())
            .await
            .expect("seed contention probe table");

        let mut reader = first.pool().acquire().await.expect("acquire active reader");
        sqlx::query("BEGIN DEFERRED")
            .execute(&mut *reader)
            .await
            .expect("begin active read transaction");
        let observed: i64 = sqlx::query_scalar("SELECT id FROM contention_probe WHERE id = 1")
            .fetch_one(&mut *reader)
            .await
            .expect("establish read snapshot");
        assert_eq!(observed, 1, "reader must hold the seeded snapshot");
        log.record("active read snapshot established");

        let started = Instant::now();
        let second = tokio::time::timeout(OPEN_BOUND, Database::open(&db_url, &config))
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "opening an existing WAL database exceeded {OPEN_BOUND:?} with an active reader"
                )
            })
            .expect("existing WAL database should reopen while the reader remains active");
        let elapsed = started.elapsed();
        log.record(format!("second open completed in {elapsed:?}"));
        assert!(
            elapsed < OPEN_BOUND,
            "second open took {elapsed:?}, expected less than {OPEN_BOUND:?}"
        );

        sqlx::query("ROLLBACK")
            .execute(&mut *reader)
            .await
            .expect("release active read transaction");
        drop(reader);
        second.close().await;
        first.close().await;
    }

    /// Named in-memory databases retain SQLite's MEMORY journal while still
    /// receiving all safe per-connection runtime settings.
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn in_memory_database_preserves_memory_journal_runtime_pragmas() {
        let mut log = TestLog::new("memory-journal-runtime-pragmas");
        let db = Database::open_in_memory().await.expect("open in-memory database");
        let mut connection = db.pool().acquire().await.expect("acquire runtime connection");
        let pragmas = read_runtime_sqlite_pragmas(&mut connection).await;
        log.record(format!("in-memory runtime connection: {pragmas:?}"));

        assert_runtime_sqlite_pragmas(&pragmas, "memory");

        drop(connection);
        db.close().await;
    }

    #[tokio::test]
    async fn open_in_memory_uses_isolated_named_shared_cache() {
        let first = Database::open_in_memory().await.expect("open first memory db");
        let second = Database::open_in_memory().await.expect("open second memory db");

        sqlx::query("CREATE TABLE memory_isolation_marker (id INTEGER PRIMARY KEY)")
            .execute(first.pool())
            .await
            .expect("create marker table in first db");
        sqlx::query("INSERT INTO memory_isolation_marker (id) VALUES (1)")
            .execute(first.pool())
            .await
            .expect("insert marker in first db");

        let missing_in_second =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_isolation_marker")
                .fetch_one(second.pool())
                .await
                .expect_err("second memory db must not share the first db's schema");

        assert!(
            missing_in_second.to_string().contains("no such table")
                || missing_in_second.to_string().contains("no such table: memory_isolation_marker"),
            "unexpected query error: {missing_in_second}"
        );

        first.close().await;
        second.close().await;
    }

    async fn create_sqlx_migration_metadata_table(pool: &SqlitePool) {
        sqlx::query(
            "CREATE TABLE _sqlx_migrations (
                version BIGINT PRIMARY KEY,
                description TEXT NOT NULL,
                installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                success BOOLEAN NOT NULL,
                checksum BLOB NOT NULL,
                execution_time BIGINT NOT NULL
            )",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn platform_schema_checksum_repair_accepts_legacy_sqlite_checksum() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        create_sqlx_migration_metadata_table(&pool).await;

        sqlx::query(
            "INSERT INTO _sqlx_migrations
                (version, description, success, checksum, execution_time)
             VALUES (?, ?, 1, ?, 0)",
        )
        .bind(PLATFORM_SCHEMA_REWRITE.version)
        .bind(PLATFORM_SCHEMA_REWRITE.description)
        .bind(PLATFORM_SCHEMA_REWRITE.legacy_sqlite_checksum())
        .execute(&pool)
        .await
        .unwrap();

        repair_known_migration_checksums_for_sqlite(&pool).await.unwrap();

        let repaired_checksum: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
                .bind(PLATFORM_SCHEMA_REWRITE.version)
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(
            repaired_checksum,
            PLATFORM_SCHEMA_REWRITE.current_sqlite_checksum()
        );
    }

    #[tokio::test]
    async fn platform_schema_checksum_repair_keeps_unknown_sqlite_checksum() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        create_sqlx_migration_metadata_table(&pool).await;

        let unknown_checksum = vec![0x42; 48];
        sqlx::query(
            "INSERT INTO _sqlx_migrations
                (version, description, success, checksum, execution_time)
             VALUES (?, ?, 1, ?, 0)",
        )
        .bind(PLATFORM_SCHEMA_REWRITE.version)
        .bind(PLATFORM_SCHEMA_REWRITE.description)
        .bind(unknown_checksum.clone())
        .execute(&pool)
        .await
        .unwrap();

        repair_known_migration_checksums_for_sqlite(&pool).await.unwrap();

        let stored_checksum: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
                .bind(PLATFORM_SCHEMA_REWRITE.version)
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(stored_checksum, unknown_checksum);
    }

    #[tokio::test]
    async fn vault_devices_checksum_repair_accepts_legacy_sqlite_checksum() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        create_sqlx_migration_metadata_table(&pool).await;

        sqlx::query(
            "INSERT INTO _sqlx_migrations
                (version, description, success, checksum, execution_time)
             VALUES (?, ?, 1, ?, 0)",
        )
        .bind(VAULT_DEVICES_REWRITE.version)
        .bind(VAULT_DEVICES_REWRITE.description)
        .bind(VAULT_DEVICES_REWRITE.legacy_sqlite_checksum())
        .execute(&pool)
        .await
        .unwrap();

        repair_known_migration_checksums_for_sqlite(&pool).await.unwrap();

        let repaired_checksum: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
                .bind(VAULT_DEVICES_REWRITE.version)
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(
            repaired_checksum,
            VAULT_DEVICES_REWRITE.current_sqlite_checksum()
        );
    }

    #[tokio::test]
    async fn vault_objects_checksum_repair_accepts_legacy_sqlite_checksum() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        create_sqlx_migration_metadata_table(&pool).await;

        sqlx::query(
            "INSERT INTO _sqlx_migrations
                (version, description, success, checksum, execution_time)
             VALUES (?, ?, 1, ?, 0)",
        )
        .bind(VAULT_OBJECTS_REWRITE.version)
        .bind(VAULT_OBJECTS_REWRITE.description)
        .bind(VAULT_OBJECTS_REWRITE.legacy_sqlite_checksum())
        .execute(&pool)
        .await
        .unwrap();

        repair_known_migration_checksums_for_sqlite(&pool).await.unwrap();

        let repaired_checksum: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
                .bind(VAULT_OBJECTS_REWRITE.version)
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(
            repaired_checksum,
            VAULT_OBJECTS_REWRITE.current_sqlite_checksum()
        );
    }

    /// Every 401c94800 manifest entry must resolve against the compiled-in
    /// migrator (a stale entry would fail every open) and must map to a
    /// *different* current checksum -- an equal pair means the file in the tree
    /// still carries the rewritten bytes, which is the incomplete restore this
    /// mechanism exists to finish.
    #[test]
    fn rewritten_401c94800_manifests_resolve_against_both_migrators() {
        for (table, migrator, backend) in [
            (
                REWRITTEN_401C94800_SQLITE_MANIFEST,
                sqlx::migrate!("./migrations"),
                "SQLite",
            ),
            (
                REWRITTEN_401C94800_POSTGRES_MANIFEST,
                sqlx::migrate!("./migrations/postgres"),
                "PostgreSQL",
            ),
        ] {
            let rewrites = resolve_recorded_checksum_rewrites(&migrator, table, backend)
                .unwrap_or_else(|error| panic!("{backend} 401c94800 manifest: {error}"));
            assert_eq!(rewrites.len(), table.entries);
            for rewrite in rewrites {
                assert_ne!(
                    rewrite.old_checksum, rewrite.current_checksum,
                    "{backend} migration {} still has the 401c94800-rewritten bytes",
                    rewrite.version
                );
            }
        }
    }

    #[test]
    fn rewritten_checksum_manifest_with_changed_bytes_fails_closed() {
        let tampered = RecordedChecksumRewriteManifest {
            manifest_sha384: PLATFORM_SCHEMA_REWRITE.legacy_sqlite_checksum_hex,
            ..REWRITTEN_401C94800_SQLITE_MANIFEST
        };
        let Err(error) =
            resolve_recorded_checksum_rewrites(&sqlx::migrate!("./migrations"), tampered, "SQLite")
        else {
            panic!("a manifest whose bytes moved must be rejected");
        };
        assert!(
            error.to_string().contains("401c94800 rewritten-checksum manifest changed"),
            "unexpected error: {error}"
        );
    }

    /// A database holding the rewritten checksum of every touched SQLite
    /// migration is repaired in one pass, while rows that do not match exactly
    /// -- unknown checksum, failed application, foreign description -- are left
    /// for SQLx to judge.
    #[tokio::test]
    async fn rewritten_401c94800_checksum_repair_rewrites_only_exact_sqlite_matches() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        create_sqlx_migration_metadata_table(&pool).await;
        let migrator = sqlx::migrate!("./migrations");
        let rewrites = resolve_recorded_checksum_rewrites(
            &migrator,
            REWRITTEN_401C94800_SQLITE_MANIFEST,
            "SQLite",
        )
        .unwrap();
        let description_of = |version: i64| {
            current_up_migration(&migrator, version, "SQLite")
                .unwrap()
                .description
                .to_string()
        };

        let insert = "INSERT INTO _sqlx_migrations \
                      (version, description, success, checksum, execution_time) \
                      VALUES (?, ?, ?, ?, 0)";
        let unknown_checksum = vec![0x42; 48];
        let [failed, foreign, unknown] = [&rewrites[0], &rewrites[1], &rewrites[2]];
        sqlx::query(insert)
            .bind(failed.version)
            .bind(description_of(failed.version))
            .bind(0)
            .bind(&failed.old_checksum)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(insert)
            .bind(foreign.version)
            .bind("some other migration")
            .bind(1)
            .bind(&foreign.old_checksum)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(insert)
            .bind(unknown.version)
            .bind(description_of(unknown.version))
            .bind(1)
            .bind(&unknown_checksum)
            .execute(&pool)
            .await
            .unwrap();
        for rewrite in &rewrites[3..] {
            sqlx::query(insert)
                .bind(rewrite.version)
                .bind(description_of(rewrite.version))
                .bind(1)
                .bind(&rewrite.old_checksum)
                .execute(&pool)
                .await
                .unwrap();
        }

        repair_known_migration_checksums_for_sqlite(&pool).await.unwrap();

        let stored: HashMap<i64, Vec<u8>> =
            sqlx::query_as::<_, (i64, Vec<u8>)>("SELECT version, checksum FROM _sqlx_migrations")
                .fetch_all(&pool)
                .await
                .unwrap()
                .into_iter()
                .collect();
        assert_eq!(stored.len(), rewrites.len());
        assert_eq!(stored[&failed.version], failed.old_checksum);
        assert_eq!(stored[&foreign.version], foreign.old_checksum);
        assert_eq!(stored[&unknown.version], unknown_checksum);
        for rewrite in &rewrites[3..] {
            assert_eq!(
                stored[&rewrite.version], rewrite.current_checksum,
                "migration {} was not mapped to its issued checksum",
                rewrite.version
            );
        }
    }

    #[test]
    fn test_ssl_mode_parse() {
        // Test valid SSL mode parsing
        assert_eq!(SslMode::parse("disable"), Some(SslMode::Disable));
        assert_eq!(SslMode::parse("disabled"), Some(SslMode::Disable));
        assert_eq!(SslMode::parse("prefer"), Some(SslMode::Prefer));
        assert_eq!(SslMode::parse("require"), Some(SslMode::Require));
        assert_eq!(SslMode::parse("required"), Some(SslMode::Require));
        assert_eq!(SslMode::parse("verify-ca"), Some(SslMode::VerifyCa));
        assert_eq!(SslMode::parse("verifyca"), Some(SslMode::VerifyCa));
        assert_eq!(SslMode::parse("verify_ca"), Some(SslMode::VerifyCa));
        assert_eq!(SslMode::parse("verify-full"), Some(SslMode::VerifyFull));
        assert_eq!(SslMode::parse("verifyfull"), Some(SslMode::VerifyFull));

        // Test case insensitivity
        assert_eq!(SslMode::parse("REQUIRE"), Some(SslMode::Require));
        assert_eq!(SslMode::parse("Verify-Full"), Some(SslMode::VerifyFull));

        // Test invalid values
        assert_eq!(SslMode::parse("invalid"), None);
        assert_eq!(SslMode::parse(""), None);
    }

    #[test]
    fn test_postgres_config_defaults() {
        let config = PostgresConfig::default();
        assert_eq!(config.ssl_mode, SslMode::Prefer);
        assert!(!config.require_ssl);
        assert_eq!(config.statement_timeout, 30);
        assert_eq!(config.idle_in_transaction_timeout, 60);
        assert!(config.application_name.is_some());
    }

    #[test]
    fn test_postgres_config_production() {
        let config = PostgresConfig::production();
        assert_eq!(config.ssl_mode, SslMode::Require);
        assert!(config.require_ssl);
        assert_eq!(config.pool.min_connections, 5);
        assert_eq!(config.pool.max_connections, 50);
    }

    #[test]
    fn test_postgres_config_development() {
        let config = PostgresConfig::development();
        assert_eq!(config.ssl_mode, SslMode::Prefer);
        assert!(!config.require_ssl);
        assert_eq!(config.pool.min_connections, 1);
        assert_eq!(config.pool.max_connections, 10);
    }

    #[test]
    fn test_postgres_config_builder() {
        let config = PostgresConfig::default()
            .with_ssl_mode(SslMode::VerifyFull)
            .with_ssl_root_cert("/path/to/cert.pem")
            .with_statement_timeout(60)
            .with_require_ssl(true)
            .with_application_name("my-app");

        assert_eq!(config.ssl_mode, SslMode::VerifyFull);
        assert_eq!(config.ssl_root_cert, Some("/path/to/cert.pem".to_string()));
        assert_eq!(config.statement_timeout, 60);
        assert!(config.require_ssl);
        assert_eq!(config.application_name, Some("my-app".to_string()));
    }

    #[test]
    fn test_postgres_config_validation() {
        // Valid configuration
        let config = PostgresConfig::default();
        assert!(config.validate().is_ok());

        // Invalid: require_ssl with ssl_mode = Disable
        let config = PostgresConfig {
            require_ssl: true,
            ssl_mode: SslMode::Disable,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Valid: require_ssl with ssl_mode = Require
        let config = PostgresConfig {
            require_ssl: true,
            ssl_mode: SslMode::Require,
            ..Default::default()
        };
        assert!(config.validate().is_ok());
    }

    #[tokio::test]
    async fn test_health_check_sqlite() {
        let db = Database::open_in_memory().await.unwrap();

        let health = db.health_check().await.unwrap();
        assert!(health.is_healthy());
        assert_eq!(health.backend, DatabaseBackend::Sqlite);
        assert!(health.error.is_none());
        assert!(health.pool_size > 0);

        db.close().await;
    }

    #[tokio::test]
    async fn test_pool_stats() {
        let db = Database::open_in_memory().await.unwrap();

        let stats = db.pool_stats();
        assert_eq!(stats.backend, DatabaseBackend::Sqlite);
        assert!(stats.size > 0);

        db.close().await;
    }

    #[test]
    fn test_health_check_result_methods() {
        let result = HealthCheckResult {
            healthy: true,
            backend: DatabaseBackend::Postgres,
            latency: Duration::from_millis(15),
            pool_size: 10,
            idle_connections: 5,
            error: None,
        };

        assert!(result.is_healthy());
        assert_eq!(result.latency_ms(), 15);

        let unhealthy_result = HealthCheckResult {
            healthy: false,
            backend: DatabaseBackend::Sqlite,
            latency: Duration::from_millis(100),
            pool_size: 1,
            idle_connections: 0,
            error: Some("Connection failed".to_string()),
        };

        assert!(!unhealthy_result.is_healthy());
    }
}
