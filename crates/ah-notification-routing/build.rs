// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Build script for ah-notification-routing: makes Cargo rebuild the crate
//! whenever a file under `migrations/` is added, edited or deleted, and
//! compiles in the set digest and head version of that root as
//! `store::NOTIFICATION_EMBEDDED_SET`
//! ([Database-Promotion-Gates.md § Rules](../../specs/Database-Promotion-Gates.md#rules),
//! rule 4; DBISO-AREQ11).
//!
//! This crate embeds its migrations with one `include_str!` per file
//! (`store::MIGRATION_FILES`) rather than `sqlx::migrate!`, so an added file is
//! never applied until the runner names it; `tests/embedded_set.rs` fails
//! until it does, because the digest of `MIGRATION_FILES` must equal the
//! digest of the tree.

fn main() {
    ah_db_migrations::build_script::run(&[
        ah_db_migrations::build_script::EmbeddedRoot {
            const_name: "NOTIFICATION_EMBEDDED_SET",
            root: "migrations",
        },
        // The PostgreSQL routing schema of the single-owner mode
        // (`postgres_routes`), a root of its own so the SQLite runner's set is
        // untouched.
        ah_db_migrations::build_script::EmbeddedRoot {
            const_name: "NOTIFICATION_POSTGRES_EMBEDDED_SET",
            root: "pg-migrations",
        },
    ]);
}
