// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The migration policy (`docs/Database-Migrations.md`) as executable checks.
//!
//! 1. **Genesis equivalence.** The genesis migration was generated from the
//!    retired 2026-02-08 .. 2026-09-19 incremental chain. Before that chain was
//!    deleted, both were applied to empty databases and their normalized schema
//!    snapshots compared line by line (`tests/support/schema_snapshot.rs`); the
//!    chain's snapshots were then pinned under `fixtures/schema/`. The tests
//!    here re-derive the genesis snapshot on every run and compare it with the
//!    pinned chain snapshot, so the proof stays in force after the chain is
//!    gone and a later edit to the genesis file (which the pin below also
//!    refuses) cannot silently change what a fresh database looks like.
//!
//! 2. **Immutability and forward-only numbering.** `fixtures/migration_checksums.sha384`
//!    pins the SHA-384 of every migration file in the workspace's migration
//!    roots. Adding a migration appends one line and bumps the manifest's own
//!    pinned hash; changing or deleting an existing file fails here (and in the
//!    `migrations-append-only` pre-commit hook). Versions must strictly
//!    increase in file order, so a new migration can never be numbered below an
//!    existing one — the runner refuses to apply such a file at runtime, and
//!    this test refuses to let it into the tree at all.

#[path = "support/schema_snapshot.rs"]
mod schema_snapshot;
#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::migrations::{
    POSTGRES_MIGRATOR, SQLITE_MIGRATOR, run_postgres_migrations, run_sqlite_migrations,
};
use sha2::{Digest, Sha384};
use sqlx::migrate::Migrator;
use sqlx::postgres::PgConnectOptions;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use test_log::TestLog;

/// Version of the genesis migration for both backends.
const GENESIS_VERSION: i64 = 20260921000001;

/// Pinned normalized snapshots of the schema the retired chain produced.
const CHAIN_SQLITE_SNAPSHOT: &str = include_str!("fixtures/schema/chain-sqlite.snapshot");
const CHAIN_POSTGRES_SNAPSHOT: &str = include_str!("fixtures/schema/chain-postgres.snapshot");

/// The manifest pinning every migration file (and the two chain snapshots).
const MIGRATION_CHECKSUM_MANIFEST: &str = include_str!("fixtures/migration_checksums.sha384");
/// SHA-384 of `MIGRATION_CHECKSUM_MANIFEST` itself. Appending a migration
/// changes the manifest, so this constant moves with it in the same commit,
/// which makes every manifest change a visible, reviewable act.
const MIGRATION_CHECKSUM_MANIFEST_SHA384: &str = "6deb01aa16463279dde0142def544c51ada6fbc4d28b3e0b09165d5352c74db309faed403a9c2399804171d8d7989d6c";

/// Repository-relative directories whose `.sql` files the manifest must pin
/// completely, with the versioning convention their runner expects.
const PINNED_MIGRATION_ROOTS: &[PinnedRoot] = &[
    PinnedRoot {
        path: "crates/ah-local-db/migrations",
        naming: Naming::SqlxReversible,
    },
    PinnedRoot {
        path: "crates/ah-notification-routing/migrations",
        naming: Naming::Sequential,
    },
];

/// Pinned files outside the migration roots: the chain snapshots the genesis
/// equivalence tests compare against. They are the recorded proof and must
/// never be regenerated.
const PINNED_FIXTURES: &[&str] = &[
    "crates/ah-local-db/tests/fixtures/schema/chain-sqlite.snapshot",
    "crates/ah-local-db/tests/fixtures/schema/chain-postgres.snapshot",
];

struct PinnedRoot {
    path: &'static str,
    naming: Naming,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Naming {
    /// `<version>_<description>.up.sql` + matching `.down.sql`, as
    /// `sqlx::migrate!` resolves them (both backends: the SQLite set directly
    /// in the root, the PostgreSQL set in `postgres/`).
    SqlxReversible,
    /// `<NNNN>_<description>.sql`, applied by a crate-local runner.
    Sequential,
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repository root")
}

fn sha384_hex(bytes: &[u8]) -> String {
    Sha384::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A migrator containing only the genesis version of `source`, so the
/// equivalence proof keeps comparing genesis alone against the chain even after
/// later migrations are appended.
fn genesis_only(source: &Migrator) -> Migrator {
    let migrations: Vec<_> = source
        .iter()
        .filter(|migration| migration.version == GENESIS_VERSION)
        .cloned()
        .collect();
    assert!(
        migrations.iter().any(|migration| migration.migration_type.is_up_migration()),
        "the genesis up migration {GENESIS_VERSION} must exist"
    );
    Migrator {
        migrations: Cow::Owned(migrations),
        ..Migrator::DEFAULT
    }
}

fn assert_snapshot_matches(log: &mut TestLog, backend: &str, expected: &str, actual: &str) {
    let actual_path = log.dir().join(format!(
        "genesis-{backend}-{}.snapshot",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(&actual_path, actual).expect("write actual snapshot");
    log.record(format!(
        "{backend}: {} pinned lines, {} actual lines, actual snapshot at {}",
        expected.lines().count(),
        actual.lines().count(),
        actual_path.display()
    ));
    let diff = schema_snapshot::snapshot_diff(expected, actual);
    log.record(&diff);
    assert!(
        expected == actual,
        "{backend} genesis migration no longer reproduces the schema of the retired migration \
         chain (actual snapshot: {}). The genesis file is immutable; ship schema changes as a \
         new forward migration instead.\n{diff}",
        actual_path.display()
    );
}

#[tokio::test]
async fn genesis_sqlite_reproduces_the_retired_chain_schema() {
    let mut log = TestLog::new("genesis-sqlite-equivalence");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut connection = SqliteConnectOptions::new()
        .filename(dir.path().join("genesis.sqlite"))
        .create_if_missing(true)
        .connect()
        .await
        .expect("open sqlite");
    run_sqlite_migrations(&mut connection, &genesis_only(&SQLITE_MIGRATOR))
        .await
        .expect("apply SQLite genesis");
    let actual = schema_snapshot::sqlite_snapshot(&mut connection).await;
    assert_snapshot_matches(&mut log, "sqlite", CHAIN_SQLITE_SNAPSHOT, &actual);
}

#[tokio::test]
async fn genesis_postgres_reproduces_the_retired_chain_schema() {
    let mut log = TestLog::new("genesis-postgres-equivalence");
    let admin_url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    );
    let admin = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
    let database = format!("genesis_{}", uuid::Uuid::new_v4().simple());
    let mut admin_connection = admin.connect().await.expect("connect admin");
    sqlx::query(&format!("CREATE DATABASE {database}"))
        .execute(&mut admin_connection)
        .await
        .expect("create database");
    log.record(format!("created {database}"));

    let mut connection = admin
        .clone()
        .database(&database)
        .connect()
        .await
        .expect("connect genesis database");
    run_postgres_migrations(&mut connection, &genesis_only(&POSTGRES_MIGRATOR))
        .await
        .expect("apply PostgreSQL genesis");
    let actual = schema_snapshot::postgres_snapshot(&mut connection).await;
    connection.close().await.expect("close");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_snapshot_matches(&mut log, "postgres", CHAIN_POSTGRES_SNAPSHOT, &actual);
    }));
    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&mut admin_connection)
        .await
        .expect("drop database");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// `(repository-relative path, sha384)` pairs of the manifest, in file order.
fn manifest_entries(manifest: &str) -> Vec<(&str, &str)> {
    manifest
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (checksum, path) = line
                .split_once("  ")
                .unwrap_or_else(|| panic!("manifest line must be `<sha384>  <path>`: {line:?}"));
            assert!(
                checksum.len() == 96 && checksum.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "invalid SHA-384 in manifest for {path}"
            );
            (path, checksum)
        })
        .collect()
}

/// Every `.sql` file under `root`, repository-relative with `/` separators.
fn sql_files_on_disk(repository_root: &Path, root: &str) -> BTreeSet<String> {
    fn walk(directory: &Path, relative: &str, out: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(directory)
            .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
        {
            let entry = entry.expect("directory entry");
            let name = entry.file_name();
            let name = name.to_str().expect("migration file names are UTF-8");
            let relative = format!("{relative}/{name}");
            if entry.file_type().expect("entry type").is_dir() {
                walk(&entry.path(), &relative, out);
            } else if name.ends_with(".sql") {
                out.insert(relative);
            }
        }
    }
    let mut files = BTreeSet::new();
    walk(&repository_root.join(root), root, &mut files);
    files
}

/// Parse `<version>_<description>` from a migration file name.
fn version_of(path: &str) -> i64 {
    let file_name = path.rsplit('/').next().expect("file name");
    let (version, _) = file_name
        .split_once('_')
        .unwrap_or_else(|| panic!("migration file name must be `<version>_<description>`: {path}"));
    version
        .parse()
        .unwrap_or_else(|error| panic!("migration version must be numeric ({path}): {error}"))
}

#[test]
fn migration_files_are_pinned_immutable_and_forward_only() {
    let mut log = TestLog::new("migration-checksum-pins");
    let repository_root = repository_root();

    assert_eq!(
        sha384_hex(MIGRATION_CHECKSUM_MANIFEST.as_bytes()),
        MIGRATION_CHECKSUM_MANIFEST_SHA384,
        "fixtures/migration_checksums.sha384 changed. Adding a migration appends one line and \
         updates MIGRATION_CHECKSUM_MANIFEST_SHA384 to the manifest's new SHA-384; an existing \
         line is never edited or removed, because the runner validates every applied \
         migration's checksum on each open and a changed file would make every database \
         unopenable (docs/Database-Migrations.md)"
    );

    let mut pinned: BTreeMap<&str, &str> = BTreeMap::new();
    let mut manifest_order: Vec<&str> = Vec::new();
    for (path, checksum) in manifest_entries(MIGRATION_CHECKSUM_MANIFEST) {
        assert!(
            pinned.insert(path, checksum).is_none(),
            "duplicate manifest entry: {path}"
        );
        manifest_order.push(path);
    }

    // Every pinned file must exist and hash the same.
    let mut mismatched = Vec::new();
    for (path, expected) in &pinned {
        let full = repository_root.join(path);
        let canonical = full
            .canonicalize()
            .unwrap_or_else(|error| panic!("pinned file {path} is missing or unreadable: {error}"));
        assert!(
            canonical.starts_with(&repository_root),
            "pinned path escapes the repository: {path}"
        );
        let actual = sha384_hex(&std::fs::read(&canonical).expect("read pinned file"));
        let status = if actual == *expected {
            "ok"
        } else {
            "MISMATCH"
        };
        log.record(format!("{status} {actual}  {path}"));
        if actual != *expected {
            mismatched.push(*path);
        }
    }
    assert!(
        mismatched.is_empty(),
        "pinned migration file(s) changed on disk: {mismatched:?}. Restore the committed bytes and \
         ship the change as a new forward migration"
    );

    // Every file in every root must be pinned, and the manifest must list the
    // root's files in strictly increasing version order (append-only).
    for root in PINNED_MIGRATION_ROOTS {
        let on_disk = sql_files_on_disk(&repository_root, root.path);
        let unpinned: Vec<&String> =
            on_disk.iter().filter(|path| !pinned.contains_key(path.as_str())).collect();
        assert!(
            unpinned.is_empty(),
            "migration file(s) without a manifest entry: {unpinned:?}. Append `<sha384>  <path>` \
             for each to fixtures/migration_checksums.sha384 and update \
             MIGRATION_CHECKSUM_MANIFEST_SHA384"
        );
        let stale: Vec<&&str> = pinned
            .keys()
            .filter(|path| {
                path.starts_with(&format!("{}/", root.path)) && !on_disk.contains(**path)
            })
            .collect();
        assert!(stale.is_empty(), "manifest pins deleted file(s): {stale:?}");

        // Group by directory so the SQLite and PostgreSQL sets are each
        // checked for monotonic versions in manifest order.
        let mut by_directory: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for path in &manifest_order {
            if path.starts_with(&format!("{}/", root.path)) {
                let directory = path.rsplit_once('/').map(|(dir, _)| dir).expect("directory");
                by_directory.entry(directory).or_default().push(path);
            }
        }
        for (directory, paths) in by_directory {
            let mut versions: Vec<i64> = Vec::new();
            for path in &paths {
                let version = version_of(path);
                if let Some(previous) = versions.last() {
                    assert!(
                        version >= *previous,
                        "{directory}: {path} (version {version}) is listed after version \
                         {previous}; migrations are forward-only, so a new migration must be \
                         appended with a version above every existing one"
                    );
                }
                versions.push(version);
            }
            match root.naming {
                Naming::SqlxReversible => {
                    let ups: BTreeSet<&str> =
                        paths.iter().filter_map(|path| path.strip_suffix(".up.sql")).collect();
                    let downs: BTreeSet<&str> =
                        paths.iter().filter_map(|path| path.strip_suffix(".down.sql")).collect();
                    assert_eq!(
                        ups, downs,
                        "{directory}: every `.up.sql` needs a matching `.down.sql` and vice versa"
                    );
                    assert!(
                        paths
                            .iter()
                            .all(|path| path.ends_with(".up.sql") || path.ends_with(".down.sql")),
                        "{directory}: only `.up.sql`/`.down.sql` files are allowed"
                    );
                    let distinct: BTreeSet<i64> = versions.iter().copied().collect();
                    assert_eq!(
                        distinct.len() * 2,
                        versions.len(),
                        "{directory}: each version must appear exactly once as up and once as down"
                    );
                    assert_eq!(
                        distinct.iter().next().copied(),
                        Some(GENESIS_VERSION),
                        "{directory}: the genesis migration must be the lowest version"
                    );
                }
                Naming::Sequential => {
                    let distinct: BTreeSet<i64> = versions.iter().copied().collect();
                    assert_eq!(
                        distinct.len(),
                        versions.len(),
                        "{directory}: sequential migration numbers must be unique"
                    );
                }
            }
            log.record(format!(
                "{directory}: {} pinned files, versions {:?}",
                paths.len(),
                versions
            ));
        }
    }

    for fixture in PINNED_FIXTURES {
        assert!(
            pinned.contains_key(fixture),
            "chain schema snapshot {fixture} must be pinned in the manifest"
        );
    }

    // The embedded migrators must agree with the tree: every embedded up
    // migration corresponds to a pinned file with the same bytes.
    for (migrator, directory) in [
        (&SQLITE_MIGRATOR, "crates/ah-local-db/migrations"),
        (&POSTGRES_MIGRATOR, "crates/ah-local-db/migrations/postgres"),
    ] {
        for migration in migrator.iter().filter(|m| m.migration_type.is_up_migration()) {
            let path = format!(
                "{directory}/{}_{}.up.sql",
                migration.version,
                migration.description.replace(' ', "_")
            );
            let pinned_checksum = pinned
                .get(path.as_str())
                .unwrap_or_else(|| panic!("embedded migration {path} is not pinned"));
            let embedded =
                migration.checksum.iter().map(|b| format!("{b:02x}")).collect::<String>();
            assert_eq!(
                &embedded, pinned_checksum,
                "embedded migration {path} does not hash like the pinned file"
            );
        }
    }
    log.record(format!("{} files pinned and verified", pinned.len()));
}
