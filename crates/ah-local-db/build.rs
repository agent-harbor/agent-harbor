// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Build script for ah-local-db: makes Cargo rebuild the crate whenever a
//! migration file is added, edited or deleted, and compiles in the digest and
//! head version of each embedded migration set
//! ([Database-Promotion-Gates.md § Rules](../../specs/Database-Promotion-Gates.md#rules),
//! rule 4; DBISO-AREQ11).
//!
//! Without it, `sqlx::migrate!` (sqlx-macros-core 0.8.0) embeds only the files
//! that existed when it last expanded: it tracks the files it read, but not
//! the directory, so a migration added without touching a Rust source was
//! silently left out of an incremental build. The constants land in
//! `src/migrations.rs` as `SQLITE_EMBEDDED_SET` and `POSTGRES_EMBEDDED_SET`.

fn main() {
    // The roots are the paths `src/migrations.rs` passes to `sqlx::migrate!`.
    ah_db_migrations::build_script::run(&[
        ah_db_migrations::build_script::EmbeddedRoot {
            const_name: "SQLITE_EMBEDDED_SET",
            root: "migrations",
        },
        ah_db_migrations::build_script::EmbeddedRoot {
            const_name: "POSTGRES_EMBEDDED_SET",
            root: "migrations/postgres",
        },
    ]);
}
