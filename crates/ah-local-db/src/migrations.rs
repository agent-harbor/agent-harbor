// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database migration management.
//!
//! NOTE: This module is deprecated. Migrations are now handled by sqlx's built-in
//! migration system. See `migrations/` directory in the crate root.
//!
//! The sqlx migration system runs automatically when opening a database connection
//! via `Database::open()` in the connection module.

/// Database migration manager (deprecated).
///
/// Migrations are now handled automatically by sqlx when calling `Database::open()`.
/// This struct is kept for backward compatibility but should not be used in new code.
pub struct MigrationManager;

impl MigrationManager {
    /// Apply all pending migrations to the database (deprecated).
    ///
    /// This method is no longer needed. Migrations run automatically when opening
    /// a database connection via `Database::open()`.
    #[deprecated(note = "Migrations are now handled automatically by sqlx")]
    pub async fn migrate(_pool: &sqlx::AnyPool) -> crate::Result<()> {
        // Migrations are now handled by sqlx automatically in Database::open()
        Ok(())
    }

    /// Get the current schema version (deprecated).
    ///
    /// This method is no longer needed. sqlx tracks migration versions internally.
    #[deprecated(note = "Migration versions are now tracked by sqlx")]
    pub async fn current_version(_pool: &sqlx::AnyPool) -> crate::Result<Option<u32>> {
        // sqlx tracks migrations internally
        Ok(None)
    }
}
