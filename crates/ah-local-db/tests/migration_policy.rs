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
//! 2. **Immutable meat and forward-only numbering.** `fixtures/migration_checksums.sha384`
//!    pins the SHA-384 of the *normalized* SQL of every migration file in the
//!    workspace's migration roots (`ah_db_migrations::checksum`, re-exported as
//!    `ah_local_db::migrations::migration_checksum`: comments stripped,
//!    whitespace collapsed, literals kept verbatim — the same checksum the
//!    runner records and validates). Adding a migration
//!    appends one line and bumps the manifest's own pinned hash; a comment-only
//!    edit to an existing file passes, while changing a statement, literal or
//!    identifier, or deleting the file, fails here (and, for a file in the
//!    freeze set, in the `migrations-append-only` pre-commit hook and the
//!    promotion gate's range check, `specs/Database-Promotion-Gates.md`).
//!    This test checks one tree for self-consistency, on every branch; the
//!    range check compares trees and assumes it. Versions must strictly
//!    increase in file order, so a new migration can never be numbered below an
//!    existing one — the runner refuses to apply such a file at runtime, and
//!    this test refuses to let it into the tree at all.
//!
//! 3. **One definition of "comment".** The hook decides comment-only-ness with
//!    a Python port of the normalizer. `tests/fixtures/sql-normalization/`
//!    holds the shared corpus both implementations must reproduce byte for
//!    byte; the Rust half of that agreement lives with the normalizer
//!    (`crates/ah-db-migrations/tests/sql_normalization_corpus.rs`), the
//!    Python half in `scripts/test_check_migrations_append_only.py`, and the
//!    last test below closes the loop over the real migration files.

use ah_process_output::ReliableOutput;
#[path = "support/schema_snapshot.rs"]
mod schema_snapshot;
#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::migrations::{
    GENESIS_VERSION, POSTGRES_MIGRATOR, SQLITE_MIGRATOR, migration_checksum_hex,
    run_postgres_migrations, run_sqlite_migrations,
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

/// Pinned normalized snapshots of the schema the retired chain produced.
const CHAIN_SQLITE_SNAPSHOT: &str = include_str!("fixtures/schema/chain-sqlite.snapshot");
const CHAIN_POSTGRES_SNAPSHOT: &str = include_str!("fixtures/schema/chain-postgres.snapshot");

/// The manifest pinning every migration file (and the two chain snapshots).
const MIGRATION_CHECKSUM_MANIFEST: &str = include_str!("fixtures/migration_checksums.sha384");
/// SHA-384 of `MIGRATION_CHECKSUM_MANIFEST` itself. Appending a migration
/// changes the manifest, so this constant moves with it in the same commit,
/// which makes every manifest change a visible, reviewable act.
const MIGRATION_CHECKSUM_MANIFEST_SHA384: &str = "5189eee6aadd3ee54efc2130c41e827a77dc73fb433013a69e3d38d1e5ed2fd79cddb114be4a776d1f0c8796013edb1e";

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
/// never be regenerated. Not SQL, so they are pinned by their raw bytes.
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

/// The checksum the manifest pins for `path`: the normalized-SQL checksum for
/// a migration file, the raw-byte SHA-384 for anything else (the snapshots).
fn pinned_checksum_of(path: &str, bytes: &[u8]) -> String {
    let is_migration_file = path.ends_with(".sql")
        && PINNED_MIGRATION_ROOTS
            .iter()
            .any(|root| path.starts_with(&format!("{}/", root.path)));
    if is_migration_file {
        let sql = std::str::from_utf8(bytes)
            .unwrap_or_else(|error| panic!("migration file {path} is not UTF-8: {error}"));
        migration_checksum_hex(sql)
    } else {
        sha384_hex(bytes)
    }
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
         migration's normalized-SQL checksum on each open and a changed statement would make \
         every database unopenable (docs/Database-Migrations.md)"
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
        let actual =
            pinned_checksum_of(path, &std::fs::read(&canonical).expect("read pinned file"));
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
        "the meat of pinned migration file(s) changed on disk: {mismatched:?}. Comments and \
         whitespace may change, statements, literals and identifiers may not: restore them and \
         ship the change as a new forward migration (docs/Database-Migrations.md)"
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
             for each to fixtures/migration_checksums.sha384 (`python3 \
             scripts/hooks/check-migrations-append-only.py --checksum <file>`) and update \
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
    // migration corresponds to a pinned file with the same normalized SQL,
    // i.e. the checksum the runner will record is the pinned one.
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
            let embedded = migration_checksum_hex(&migration.sql);
            assert_eq!(
                &embedded, pinned_checksum,
                "embedded migration {path} does not hash like the pinned file"
            );
        }
    }
    log.record(format!("{} files pinned and verified", pinned.len()));
}

/// The root of [`PINNED_MIGRATION_ROOTS`] that holds `path`. Both backends of a
/// store share a root, so their versions share one space (rule 4 of
/// `docs/Database-Migrations.md`).
fn migration_root_of(path: &str) -> &'static str {
    PINNED_MIGRATION_ROOTS
        .iter()
        .map(|root| root.path)
        .find(|root| path.starts_with(&format!("{root}/")))
        .unwrap_or_else(|| panic!("{path} is not in a pinned migration root"))
}

/// Whether `path` is a migration file of one of the pinned roots.
fn is_pinned_migration_file(path: &str) -> bool {
    path.ends_with(".sql")
        && PINNED_MIGRATION_ROOTS
            .iter()
            .any(|root| path.starts_with(&format!("{}/", root.path)))
}

/// The added migration files that do not exceed the highest version the
/// baseline already pins in their root, as `(path, baseline maximum)`.
///
/// `baseline` is the list of migration files a reference history already
/// pinned; `added` are the ones the tree adds on top of it. A new migration
/// must sort above everything the history has released, or a database that
/// already applied the history's maximum would refuse it as back-dated
/// (`plan_migrations`).
fn back_dated_additions<'a>(baseline: &[&str], added: &[&'a str]) -> Vec<(&'a str, i64)> {
    added
        .iter()
        .filter_map(|path| {
            let root = migration_root_of(path);
            let highest = baseline
                .iter()
                .filter(|known| migration_root_of(known) == root)
                .map(|known| version_of(known))
                .max()?;
            (version_of(path) <= highest).then_some((*path, highest))
        })
        .collect()
}

/// The environment variable naming the reference history the back-dating check
/// compares against. Unset, it is [`DEFAULT_AGENTS_BASELINE_REF`].
const AGENTS_BASELINE_REF_ENV: &str = "AH_MIGRATION_BASELINE_REF";
/// The `agents` branch: where migrations land first, and where a back-dated
/// one landed unnoticed (`20261107000500_spend_ledger`; guarded since b963761df1e).
const DEFAULT_AGENTS_BASELINE_REF: &str = "origin/agents";
/// The manifest, as the reference history has it.
const MIGRATION_CHECKSUM_MANIFEST_PATH: &str =
    "crates/ah-local-db/tests/fixtures/migration_checksums.sha384";

/// Runs `git -C <repository_root> <args>`.
fn git(repository_root: &Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repository_root)
        .args(args)
        .reliable_output()
}

/// A migration file the tree adds above the reference history's maximum is
/// back-dated, whichever branch it was written on. The pin test above only
/// checks that the tree itself is in order, which a file inserted in the
/// middle of an already-released sequence passes.
///
/// The reference is `origin/agents` unless `AH_MIGRATION_BASELINE_REF` names
/// another. A checkout without that ref (a shallow CI clone, say) cannot
/// compare, so the check is recorded as not run; an explicitly named ref must
/// resolve. Git history is the only record of what `agents` released, which is
/// why this reads the reference's manifest rather than a list kept in the tree.
#[test]
fn new_migrations_are_not_back_dated_against_the_agents_history() {
    let mut log = TestLog::new("migration-agents-history");
    let repository_root = repository_root();
    let explicit = std::env::var(AGENTS_BASELINE_REF_ENV).ok();
    let reference = explicit.clone().unwrap_or_else(|| DEFAULT_AGENTS_BASELINE_REF.to_owned());
    let commit_spec = format!("{reference}^{{commit}}");
    let resolved = git(
        &repository_root,
        &["rev-parse", "--verify", "--quiet", &commit_spec],
    )
    .ok()
    .filter(|output| output.status.success())
    .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned());
    let Some(commit) = resolved else {
        assert!(
            explicit.is_none(),
            "{AGENTS_BASELINE_REF_ENV}={reference} does not name a commit in this checkout"
        );
        log.record(format!(
            "{reference} is not in this checkout, so the back-dating check against the agents \
             history did not run; fetch the branch (git fetch origin agents) to run it"
        ));
        return;
    };
    log.record(format!("baseline {reference} = {commit}"));

    let manifest_spec = format!("{commit}:{MIGRATION_CHECKSUM_MANIFEST_PATH}");
    let shown = git(&repository_root, &["show", &manifest_spec])
        .expect("run git show for the baseline manifest");
    assert!(
        shown.status.success(),
        "{reference} has no {MIGRATION_CHECKSUM_MANIFEST_PATH}: {}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let baseline_text = String::from_utf8(shown.stdout).expect("baseline manifest is UTF-8");

    let baseline: Vec<&str> = manifest_entries(&baseline_text)
        .into_iter()
        .map(|(path, _)| path)
        .filter(|path| is_pinned_migration_file(path))
        .collect();
    let current: Vec<&str> = manifest_entries(MIGRATION_CHECKSUM_MANIFEST)
        .into_iter()
        .map(|(path, _)| path)
        .filter(|path| is_pinned_migration_file(path))
        .collect();
    // What the reference released is what its tree holds, pinned or not: a
    // migration that reached `agents` without its manifest line (as
    // `20261204001000_llm_proxy_usage_records` did, landed before
    // `20261205000100`) was released in its place in the sequence, and pinning
    // it afterwards adds no back-dated file.
    let listed = git(
        &repository_root,
        &["ls-tree", "-r", "--name-only", &commit, "--", "crates"],
    )
    .expect("run git ls-tree for the baseline's migration files");
    assert!(
        listed.status.success(),
        "git ls-tree {commit}: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let baseline_tree = String::from_utf8(listed.stdout).expect("git ls-tree output is UTF-8");
    let mut known: BTreeSet<&str> = baseline.iter().copied().collect();
    known.extend(
        baseline_tree
            .lines()
            .map(str::trim)
            .filter(|path| is_pinned_migration_file(path)),
    );
    let added: Vec<&str> = current.iter().copied().filter(|path| !known.contains(path)).collect();
    log.record(format!(
        "{} migration files in the baseline, {} added on top of it: {added:?}",
        baseline.len(),
        added.len()
    ));

    let refused = back_dated_additions(&baseline, &added);
    for (path, highest) in &refused {
        log.record(format!("back-dated: {path} (baseline maximum {highest})"));
    }
    assert!(
        refused.is_empty(),
        "migration(s) added below the highest version {reference} already has: {refused:?}. \
         A database that applied the baseline's maximum would refuse them as back-dated. Renumber \
         each above it (rule 3, docs/Database-Migrations.md); the one tolerated exception is \
         ah_local_db::migrations::BACK_DATED_ALLOWANCE"
    );
}

#[test]
fn a_migration_below_the_agents_maximum_is_back_dated_and_one_above_it_is_not() {
    let baseline = [
        "crates/ah-local-db/migrations/20261107000400_telemetry_badge_orgs.up.sql",
        "crates/ah-local-db/migrations/20261111000100_recording_summaries.up.sql",
        "crates/ah-local-db/migrations/postgres/20261111000100_recording_summaries.up.sql",
        "crates/ah-notification-routing/migrations/0001_init.sql",
    ];
    // The spend ledger landed on agents after recording_summaries: back-dated.
    let spend_ledger = "crates/ah-local-db/migrations/20261107000500_spend_ledger.up.sql";
    // The same version on the PostgreSQL side is back-dated too: both
    // backends of a root share one version space.
    let postgres_spend_ledger =
        "crates/ah-local-db/migrations/postgres/20261107000500_spend_ledger.up.sql";
    let next = "crates/ah-local-db/migrations/20261112000100_next.up.sql";
    // Another root has its own sequence: its low number is not back-dated.
    let other_root = "crates/ah-notification-routing/migrations/0002_next.sql";

    assert_eq!(
        back_dated_additions(&baseline, &[spend_ledger]),
        vec![(spend_ledger, 20261111000100)]
    );
    assert_eq!(
        back_dated_additions(&baseline, &[postgres_spend_ledger]),
        vec![(postgres_spend_ledger, 20261111000100)]
    );
    assert!(back_dated_additions(&baseline, &[next, other_root]).is_empty());
    // A version equal to a released one collides with it, so it is refused too.
    let equal = "crates/ah-local-db/migrations/20261111000100_again.up.sql";
    assert_eq!(
        back_dated_additions(&baseline, &[equal]),
        vec![(equal, 20261111000100)]
    );
}

/// The pin test proves the manifest matches the Rust normalizer; the Python
/// test proves it matches the Python one. This test closes the loop from the
/// Rust side by running the hook's `--checksum` mode over the real migration
/// files and comparing with `migration_checksum_hex`, so the two normalizers
/// are shown to agree on the production files and not only on the corpus.
#[test]
fn python_hook_computes_the_same_checksums_for_the_real_migration_files() {
    let mut log = TestLog::new("python-rust-checksum-agreement");
    let repository_root = repository_root();
    let hook = repository_root.join("scripts/hooks/check-migrations-append-only.py");
    let mut files: Vec<String> = Vec::new();
    for root in PINNED_MIGRATION_ROOTS {
        files.extend(sql_files_on_disk(&repository_root, root.path));
    }
    assert!(!files.is_empty());
    // The pinned roots alone are already tens of KB of relative paths, which
    // crosses Windows' ~32,767-character CreateProcess command-line limit
    // when passed as plain argv (`ERROR_FILENAME_EXCED_RANGE` from
    // `std::process::Command`). `@listfile` is the hook's argparse
    // `fromfile_prefix_chars` escape: one path per line, read instead of argv.
    let list_file = log.path().with_extension("filelist.txt");
    std::fs::write(&list_file, files.join("\n")).expect("write the checksum file list");
    let output = std::process::Command::new("python3")
        .arg(&hook)
        .arg("--checksum")
        .arg(format!("@{}", list_file.display()))
        .current_dir(&repository_root)
        .reliable_output()
        .expect("run the migrations hook in --checksum mode (python3 must be on PATH)");
    log.record(String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "hook --checksum failed: {}",
        log.path().display()
    );
    let stdout = String::from_utf8(output.stdout).expect("hook output is UTF-8");
    let python: BTreeMap<&str, &str> = manifest_entries(&stdout).into_iter().collect();
    assert_eq!(python.len(), files.len(), "one line per file: {stdout}");
    for path in &files {
        let sql = std::fs::read_to_string(repository_root.join(path)).expect("read migration");
        let rust = migration_checksum_hex(&sql);
        let python = python
            .get(path.as_str())
            .unwrap_or_else(|| panic!("hook printed no checksum for {path}: {stdout}"));
        log.record(format!("{path}: rust={rust} python={python}"));
        assert_eq!(
            &rust, python,
            "Rust and Python normalizers disagree on {path}"
        );
    }
}
