// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exact embedding for the notification schema (DBISO-M7;
//! `specs/Database-Promotion-Gates.md` § Rules, rule 4; DBISO-AREQ11).
//!
//! This crate embeds its migrations one `include_str!` at a time
//! (`store::MIGRATION_FILES`), so a file added to `migrations/` is not applied
//! until the runner names it. The digest of what the crate embeds must
//! therefore equal both the digest `build.rs` compiled in from the tree and
//! the digest of the tree now.

use ah_db_migrations::MigrationSetListing;
use ah_notification_routing::store::{MIGRATION_FILES, NOTIFICATION_EMBEDDED_SET};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Per-test log file; its path and size are printed only on failure.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-notification-routing-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create test log");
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

#[test]
fn embedded_notification_migrations_match_tree() {
    let mut log = TestLog::new("embedded_notification_migrations_match_tree");
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tree = MigrationSetListing::scan(manifest_dir, NOTIFICATION_EMBEDDED_SET.root)
        .expect("list the notification migration root");
    let embedded = MigrationSetListing::from_embedded_files("migrations", &MIGRATION_FILES)
        .expect("list the embedded notification migrations");
    log.record(format!("compiled: {NOTIFICATION_EMBEDDED_SET:?}"));
    log.record(format!("tree:\n{}", tree.digest_input()));
    log.record(format!("embedded:\n{}", embedded.digest_input()));

    assert_eq!(NOTIFICATION_EMBEDDED_SET.root, "migrations");
    assert!(
        NOTIFICATION_EMBEDDED_SET.matches(&tree),
        "build.rs compiled in a different set than the files on disk (log: {})",
        log.path.display()
    );
    // Entry by entry, so a file added without wiring it into the runner is
    // named in the failure.
    assert_eq!(
        embedded.entries(),
        tree.entries(),
        "store::MIGRATION_FILES does not embed exactly the files in migrations/ (log: {})",
        log.path.display()
    );
    // The runner applies MIGRATION_FILES in order; versions must increase.
    let versions: Vec<i64> = MIGRATION_FILES
        .iter()
        .map(|(path, _)| {
            let name = path.rsplit('/').next().expect("file name");
            name.split_once('_')
                .expect("version prefix")
                .0
                .parse()
                .expect("integer version")
        })
        .collect();
    assert!(
        versions.windows(2).all(|pair| pair[0] < pair[1]),
        "MIGRATION_FILES out of version order: {versions:?} (log: {})",
        log.path.display()
    );
    assert_eq!(
        NOTIFICATION_EMBEDDED_SET.head_version,
        versions.last().copied()
    );
}

/// The PostgreSQL routing schema of the single-owner mode (`pg-migrations/`)
/// is embedded the same way: one `include_str!` per file, equal to the tree and
/// to the digest `build.rs` compiled in.
#[test]
fn embedded_postgres_routing_migrations_match_tree() {
    use ah_notification_routing::postgres_routes::POSTGRES_MIGRATION_FILES;
    use ah_notification_routing::store::NOTIFICATION_POSTGRES_EMBEDDED_SET;

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tree = MigrationSetListing::scan(manifest_dir, NOTIFICATION_POSTGRES_EMBEDDED_SET.root)
        .expect("list the PostgreSQL routing migration root");
    let embedded =
        MigrationSetListing::from_embedded_files("pg-migrations", &POSTGRES_MIGRATION_FILES)
            .expect("list the embedded PostgreSQL routing migrations");
    assert_eq!(NOTIFICATION_POSTGRES_EMBEDDED_SET.root, "pg-migrations");
    assert!(
        NOTIFICATION_POSTGRES_EMBEDDED_SET.matches(&tree),
        "build.rs compiled in a different PostgreSQL set than the files on disk"
    );
    assert_eq!(
        embedded.entries(),
        tree.entries(),
        "postgres_routes::POSTGRES_MIGRATION_FILES does not embed exactly the files in pg-migrations/"
    );
    // The head is the last file's version, whatever the number of files: a
    // literal here went stale with every migration added after it.
    assert_eq!(
        NOTIFICATION_POSTGRES_EMBEDDED_SET.head_version,
        Some(i64::try_from(POSTGRES_MIGRATION_FILES.len()).expect("few migrations"))
    );
}
