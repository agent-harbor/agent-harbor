// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database health check module
//!
//! This module provides database health checking functionality for the `ah health` command.
//! It verifies database accessibility, schema version, and connection pool statistics.

use super::types::DatabaseHealthStatus;
use ah_local_db::{Database, DatabaseBackend, PoolConfig, schema::SCHEMA_VERSION};
use std::path::Path;
use tracing::{debug, info, warn};

/// Collect database health status.
///
/// This function performs a comprehensive health check on the Agent Harbor database:
/// 1. Checks if the database file exists (for SQLite)
/// 2. Attempts to open and connect to the database
/// 3. Runs a health check query to measure latency
/// 4. Queries the schema migration table to determine current version
/// 5. Compares against expected SCHEMA_VERSION to detect pending migrations
/// 6. Collects connection pool statistics
///
/// # Returns
///
/// A `DatabaseHealthStatus` struct containing the health check results.
pub async fn collect_database_health() -> DatabaseHealthStatus {
    info!("Starting database health check");

    // Get the default database path
    let db_path = match Database::default_path() {
        Ok(path) => path,
        Err(e) => {
            warn!("Failed to determine default database path: {}", e);
            return DatabaseHealthStatus::with_error(
                "SQLite".to_string(),
                "unknown".to_string(),
                format!("Failed to determine database path: {}", e),
            );
        }
    };

    let location = format_location(&db_path);
    debug!("Database path: {}", db_path.display());

    // Check if the database file exists
    if !db_path.exists() {
        info!("Database file does not exist at {}", db_path.display());
        return DatabaseHealthStatus::not_found("SQLite".to_string(), location, SCHEMA_VERSION);
    }

    // Try to open the database
    let db_url = format!("sqlite:{}", db_path.display());
    let db = match Database::open(&db_url, &PoolConfig::default()).await {
        Ok(db) => db,
        Err(e) => {
            warn!("Failed to open database: {}", e);
            return DatabaseHealthStatus::with_error(
                "SQLite".to_string(),
                location,
                format!("Failed to open database: {}", e),
            );
        }
    };

    let backend = match db.backend() {
        DatabaseBackend::Sqlite => "SQLite".to_string(),
        DatabaseBackend::Postgres => "PostgreSQL".to_string(),
    };

    // Perform health check
    let health_result = match db.health_check().await {
        Ok(result) => result,
        Err(e) => {
            warn!("Database health check failed: {}", e);
            return DatabaseHealthStatus::with_error(
                backend,
                location,
                format!("Health check failed: {}", e),
            );
        }
    };

    if !health_result.is_healthy() {
        warn!("Database is not healthy: {:?}", health_result.error);
        return DatabaseHealthStatus::with_error(
            backend,
            location,
            health_result.error.unwrap_or_else(|| "Unknown error".to_string()),
        );
    }

    // Query the migration table to get the current schema version
    // sqlx migrations are tracked in the _sqlx_migrations table
    let migration_count = match db.migration_count().await {
        Ok(count) => count,
        Err(e) => {
            warn!("Failed to query migrations: {}", e);
            // Database is accessible but we can't determine the schema version
            return DatabaseHealthStatus::new(backend, location, SCHEMA_VERSION)
                .with_latency(health_result.latency_ms())
                .with_pool_stats(health_result.pool_size, health_result.idle_connections)
                .with_note(format!("Could not determine schema version: {}", e));
        }
    };

    debug!(
        "Database has {} migrations applied, expected: {}",
        migration_count, SCHEMA_VERSION
    );

    let mut status = DatabaseHealthStatus::new(backend, location, SCHEMA_VERSION)
        .with_schema_version(migration_count)
        .with_latency(health_result.latency_ms())
        .with_pool_stats(health_result.pool_size, health_result.idle_connections);

    // Add notes based on migration status
    if migration_count < SCHEMA_VERSION {
        status = status.with_note(format!(
            "{} pending migrations need to be applied.",
            SCHEMA_VERSION - migration_count
        ));
    } else if migration_count > SCHEMA_VERSION {
        // This shouldn't normally happen, but handle it gracefully
        status = status.with_note(format!(
            "Database has more migrations ({}) than expected ({}). This may indicate a newer database version.",
            migration_count, SCHEMA_VERSION
        ));
    }

    info!("Database health check completed successfully");
    status
}

/// Format the database location for display.
///
/// For SQLite, this shows the path with ~ for the home directory.
/// For PostgreSQL, this would sanitize the connection string to hide credentials.
fn format_location(path: &Path) -> String {
    // Try to replace the home directory with ~
    if let Some(home) = dirs::home_dir() {
        if let Ok(relative) = path.strip_prefix(&home) {
            return format!("~/{}", relative.display());
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_location_with_home() {
        // Test that home directory is replaced with ~
        if let Some(home) = dirs::home_dir() {
            let path = home.join("test").join("path.db");
            let formatted = format_location(&path);
            assert!(
                formatted.starts_with("~/"),
                "Path should start with ~/ but got: {}",
                formatted
            );
            assert!(
                formatted.ends_with("test/path.db"),
                "Path should end with test/path.db but got: {}",
                formatted
            );
        }
    }

    #[test]
    fn test_format_location_without_home() {
        // Test paths outside home directory
        let path = Path::new("/tmp/test.db");
        let formatted = format_location(path);
        assert_eq!(formatted, "/tmp/test.db");
    }

    #[tokio::test]
    async fn test_database_health_status_creation() {
        // Test the status creation patterns
        let status = DatabaseHealthStatus::new("SQLite".to_string(), "test.db".to_string(), 12);
        assert!(status.healthy);
        assert!(status.exists);
        assert!(status.valid);
        assert_eq!(status.backend, "SQLite");
        assert_eq!(status.expected_schema_version, 12);
        assert!(!status.has_pending_migrations);

        // Test with schema version
        let status = status.with_schema_version(10);
        assert!(status.has_pending_migrations);
        assert_eq!(status.pending_migrations_count, Some(2));

        // Test error status
        let error_status = DatabaseHealthStatus::with_error(
            "SQLite".to_string(),
            "test.db".to_string(),
            "Connection failed".to_string(),
        );
        assert!(!error_status.healthy);
        assert!(error_status.error.is_some());
    }

    #[tokio::test]
    async fn test_database_health_not_found() {
        // Test the not_found status
        let status = DatabaseHealthStatus::not_found(
            "SQLite".to_string(),
            "~/path/to/db.sqlite".to_string(),
            12,
        );
        assert!(!status.healthy);
        assert!(!status.exists);
        assert!(!status.valid);
        assert_eq!(status.notes.len(), 1);
        assert!(status.notes[0].contains("new installation"));
    }
}
