// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exact embedding (DBISO-M7; `specs/Database-Promotion-Gates.md` § Rules,
//! rule 4; DBISO-AREQ11): the migration sets this build embedded are exactly
//! the migration files on disk.
//!
//! Three listings of each root must agree:
//!
//! * the tree: the files on disk now, listed the way `sqlx::migrate!` resolves
//!   them ([`MigrationSetListing::scan`]);
//! * the build script's constants ([`SQLITE_EMBEDDED_SET`],
//!   [`POSTGRES_EMBEDDED_SET`]), which `ah health` reports;
//! * what `sqlx::migrate!` actually compiled into [`SQLITE_MIGRATOR`] and
//!   [`POSTGRES_MIGRATOR`].
//!
//! Cargo rebuilds this test whenever a migration file changes (the crate's
//! `build.rs` watches both roots), so a disagreement means the embedding is
//! stale or the digest is computed differently from the tree. Rebuilding
//! after adding, editing and deleting files is exercised end to end by
//! `just test-incremental-migration-embedding`.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::migrations::{
    EMBEDDED_MIGRATION_SETS, EmbeddedMigrationSet, MigrationSetListing, POSTGRES_EMBEDDED_SET,
    POSTGRES_MIGRATOR, SQLITE_EMBEDDED_SET, SQLITE_MIGRATOR, verify_embedded_set,
};
use sqlx::migrate::Migrator;
use std::path::Path;
use test_log::TestLog;

/// Each embedded set with the migrator `sqlx::migrate!` built from the same
/// root.
fn embedded_roots() -> [(&'static EmbeddedMigrationSet, &'static Migrator); 2] {
    [
        (&SQLITE_EMBEDDED_SET, &SQLITE_MIGRATOR),
        (&POSTGRES_EMBEDDED_SET, &POSTGRES_MIGRATOR),
    ]
}

fn describe(listing: &MigrationSetListing) -> String {
    format!(
        "root={} head={:?} files={} digest={}",
        listing.root(),
        listing.head_version(),
        listing.file_count(),
        listing.digest_hex()
    )
}

#[test]
fn embedded_migration_digest_matches_tree() {
    let mut log = TestLog::new("embedded_migration_digest_matches_tree");
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for (embedded, migrator) in embedded_roots() {
        let tree = MigrationSetListing::scan(manifest_dir, embedded.root)
            .unwrap_or_else(|error| panic!("list {}: {error}", embedded.root));
        let compiled = MigrationSetListing::from_migrator(embedded.root, migrator);
        log.record(format!("embedded: {embedded:?}"));
        log.record(format!("tree:     {}", describe(&tree)));
        log.record(format!("migrator: {}", describe(&compiled)));
        log.record(tree.digest_input());

        // Vacuity guard: a scan of the wrong directory would agree with an
        // equally wrong constant. Both roots hold at least the genesis pair.
        assert!(
            tree.file_count() >= 2,
            "{} lists {} files; expected at least the genesis up and down files (log: {})",
            embedded.root,
            tree.file_count(),
            log.path().display()
        );

        // The build script's constant and what sqlx::migrate! compiled in
        // must both be the tree; the error names the files that differ.
        if let Err(mismatch) = verify_embedded_set(manifest_dir, embedded, migrator) {
            panic!("{mismatch} (log: {})", log.path().display());
        }
        assert_eq!(
            embedded.head_version,
            migrator.iter().map(|migration| migration.version).max(),
            "head version of {} (log: {})",
            embedded.root,
            log.path().display()
        );
    }
}

/// The SQLite set is the files directly in `migrations/`; the PostgreSQL
/// files one level down are not part of it (sqlx does not recurse), so the
/// two digests differ and neither set contains the other's paths.
#[test]
fn embedded_sets_are_per_root() {
    let mut log = TestLog::new("embedded_sets_are_per_root");
    log.record(format!("{EMBEDDED_MIGRATION_SETS:?}"));
    assert_eq!(
        EMBEDDED_MIGRATION_SETS,
        [SQLITE_EMBEDDED_SET, POSTGRES_EMBEDDED_SET]
    );
    assert_eq!(SQLITE_EMBEDDED_SET.root, "migrations");
    assert_eq!(POSTGRES_EMBEDDED_SET.root, "migrations/postgres");
    assert_ne!(
        SQLITE_EMBEDDED_SET.digest_hex,
        POSTGRES_EMBEDDED_SET.digest_hex,
        "log: {}",
        log.path().display()
    );
    let sqlite = MigrationSetListing::from_migrator("migrations", &SQLITE_MIGRATOR);
    assert!(
        sqlite
            .entries()
            .iter()
            .all(|entry| !entry.path.starts_with("migrations/postgres/")),
        "log: {}",
        log.path().display()
    );
    for set in EMBEDDED_MIGRATION_SETS {
        assert_eq!(set.digest_hex.len(), 96, "{set:?}");
        assert!(
            set.digest_hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "{set:?}"
        );
    }
}
