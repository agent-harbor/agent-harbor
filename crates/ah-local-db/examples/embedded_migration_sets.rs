// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Print the migration sets this build of `ah-local-db` embedded, as one JSON
//! document on stdout.
//!
//! For each root it reports both what the build script compiled in (the
//! values `ah health` prints: `head_version`, `file_count`, `digest`) and the
//! same three computed from what `sqlx::migrate!` actually embedded
//! (`migrator_*`). `just test-incremental-migration-embedding` builds this
//! example, changes migration files without touching a Rust source, rebuilds
//! and checks that both move together with the tree
//! (specs/Database-Promotion-Gates.md § Rules, rule 4).
//!
//! ```text
//! cargo run -p ah-local-db --example embedded_migration_sets
//! ```

use ah_local_db::migrations::{
    EMBEDDED_MIGRATION_SETS, MigrationSetListing, POSTGRES_MIGRATOR, SQLITE_MIGRATOR,
};
use std::io::Write as _;

fn main() -> std::io::Result<()> {
    let migrators = [&SQLITE_MIGRATOR, &POSTGRES_MIGRATOR];
    let sets: Vec<_> = EMBEDDED_MIGRATION_SETS
        .iter()
        .zip(migrators)
        .map(|(set, migrator)| {
            let embedded = MigrationSetListing::from_migrator(set.root, migrator);
            serde_json::json!({
                "root": set.root,
                "head_version": set.head_version,
                "file_count": set.file_count,
                "digest": set.digest_hex,
                "migrator_head_version": embedded.head_version(),
                "migrator_file_count": embedded.file_count(),
                "migrator_digest": embedded.digest_hex(),
            })
        })
        .collect();
    let document = serde_json::json!({ "migration_roots": sets });
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{document}")
}
