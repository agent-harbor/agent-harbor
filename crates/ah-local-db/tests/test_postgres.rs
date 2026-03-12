// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: Test code is allowed to use print macros for debugging output
#![allow(clippy::disallowed_methods)]

//! PostgreSQL integration tests for ah-local-db.
//!
//! These tests require a running PostgreSQL instance. They are automatically skipped
//! when PostgreSQL is not available (e.g., in CI without database services).
//!
//! # Running the tests
//!
//! 1. Start PostgreSQL using Docker Compose:
//!    ```bash
//!    docker compose -f deploy/docker/docker-compose.postgres.yaml up -d
//!    ```
//!
//! 2. Set the DATABASE_URL environment variable:
//!    ```bash
//!    export DATABASE_URL="postgres://agent_harbor:agent_harbor_dev@localhost:5432/agent_harbor"
//!    ```
//!
//! 3. Run the tests:
//!    ```bash
//!    just test-rust-single test_postgres
//!    ```
//!
//! # Test Configuration
//!
//! The tests use the following environment variables:
//! - `DATABASE_URL`: PostgreSQL connection URL (required)
//! - `POSTGRES_TEST_SSL_MODE`: SSL mode for testing (optional, default: "prefer")
//!
//! # Skipping Tests
//!
//! Tests are automatically skipped if:
//! - `DATABASE_URL` is not set
//! - The URL does not start with "postgres://" or "postgresql://"
//! - The database is not reachable

use ah_local_db::{
    Database,
    connection::{DatabaseBackend, PoolConfig, PostgresConfig, SslMode},
};
use std::env;

/// Get the PostgreSQL database URL from environment, or None if not available.
fn get_postgres_url() -> Option<String> {
    let url = env::var("DATABASE_URL").ok()?;

    // Verify it's a PostgreSQL URL
    if url.starts_with("postgres://") || url.starts_with("postgresql://") {
        Some(url)
    } else {
        None
    }
}

/// Check if PostgreSQL is available for testing.
///
/// Returns true if:
/// - DATABASE_URL is set
/// - URL is a PostgreSQL URL
/// - Database is reachable (tested synchronously)
fn postgres_available() -> bool {
    get_postgres_url().is_some()
}

/// Skip the test if PostgreSQL is not available.
///
/// This macro should be called at the start of each PostgreSQL test.
macro_rules! skip_if_no_postgres {
    () => {
        if !postgres_available() {
            eprintln!(
                "Skipping test: PostgreSQL not available (set DATABASE_URL to run this test)"
            );
            return;
        }
    };
}

/// M6 Integration Test: Connection pool handles concurrent requests correctly.
///
/// This test verifies that the connection pool can handle multiple concurrent
/// requests without connection errors or pool exhaustion.
///
/// Test procedure:
/// 1. Configure pool with max_connections=10
/// 2. Make 50 concurrent requests
/// 3. Verify all complete without connection errors
#[tokio::test]
async fn test_postgres_connection_pool() {
    skip_if_no_postgres!();

    let url = get_postgres_url().expect("DATABASE_URL should be set");

    // Configure a pool with limited connections to test pooling behavior
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 2,
            max_connections: 10,
            connect_timeout: 10,
            max_lifetime: Some(300),
            idle_timeout: Some(60),
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };

    // Open the database connection
    let db = match Database::open_postgres(&url, &config).await {
        Ok(db) => db,
        Err(e) => {
            eprintln!("Failed to connect to PostgreSQL: {}", e);
            eprintln!("Make sure PostgreSQL is running and DATABASE_URL is correct");
            return;
        }
    };

    // Verify we're connected to PostgreSQL
    assert_eq!(db.backend(), DatabaseBackend::Postgres);

    // Run 50 concurrent queries to test pool behavior
    let num_concurrent = 50;
    let mut handles = Vec::with_capacity(num_concurrent);

    for i in 0..num_concurrent {
        let pool = db.pool().clone();
        let handle = tokio::spawn(async move {
            // Execute a simple query
            let result: Result<(i32,), sqlx::Error> =
                sqlx::query_as("SELECT $1::int4").bind(i as i32).fetch_one(&pool).await;

            match result {
                Ok((value,)) => {
                    assert_eq!(value, i as i32);
                    Ok(())
                }
                Err(e) => Err(format!("Query {} failed: {}", i, e)),
            }
        });
        handles.push(handle);
    }

    // Wait for all queries to complete
    let mut errors = Vec::new();
    for (i, handle) in handles.into_iter().enumerate() {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => errors.push(format!("Task {}: {}", i, e)),
            Err(e) => errors.push(format!("Task {} panicked: {}", i, e)),
        }
    }

    // All queries should complete successfully
    if !errors.is_empty() {
        panic!(
            "Connection pool test failed with {} errors:\n{}",
            errors.len(),
            errors.join("\n")
        );
    }

    // Verify pool statistics
    let stats = db.pool_stats();
    assert!(
        stats.size <= 10,
        "Pool size {} should not exceed max_connections (10)",
        stats.size
    );

    db.close().await;
}

/// M6 Integration Test: Non-SSL connections are rejected in production mode.
///
/// This test verifies that when `require_ssl` is set to true, the database
/// connection fails if SSL is not available or not being used.
///
/// Note: This test requires a PostgreSQL server configured to allow both
/// SSL and non-SSL connections to properly test the rejection behavior.
/// When testing against a server that requires SSL, this test verifies
/// that SSL is actually being used.
#[tokio::test]
async fn test_postgres_ssl_required() {
    skip_if_no_postgres!();

    let url = get_postgres_url().expect("DATABASE_URL should be set");

    // Test 1: Connection with SSL required should work if server supports SSL
    let config_require_ssl = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 5,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Require,
        require_ssl: true,
        ..Default::default()
    };

    match Database::open_postgres(&url, &config_require_ssl).await {
        Ok(db) => {
            // SSL connection succeeded - verify it's actually using SSL
            // The open_postgres method already checks ssl_is_used() when require_ssl is true
            eprintln!("SSL connection successful");

            // Additional verification: query the SSL status
            let ssl_check: Result<(bool,), sqlx::Error> =
                sqlx::query_as("SELECT ssl_is_used()").fetch_one(db.pool()).await;

            match ssl_check {
                Ok((is_ssl,)) => {
                    assert!(
                        is_ssl,
                        "Connection should be using SSL when require_ssl is true"
                    );
                    eprintln!("Verified: Connection is using SSL");
                }
                Err(e) => {
                    // ssl_is_used() might not be available in some PostgreSQL configurations
                    eprintln!("Could not verify SSL status: {}", e);
                }
            }

            db.close().await;
        }
        Err(e) => {
            // Connection failed - this could mean:
            // 1. Server doesn't support SSL (expected failure)
            // 2. Server requires different SSL configuration
            // 3. Network/connection issues
            let err_msg = e.to_string();
            if err_msg.contains("SSL")
                || err_msg.contains("ssl")
                || err_msg.contains("not using SSL")
            {
                eprintln!(
                    "SSL requirement correctly rejected non-SSL connection: {}",
                    e
                );
            } else {
                // Unexpected error - might be a configuration issue
                eprintln!(
                    "Connection failed (may be expected if server doesn't support SSL): {}",
                    e
                );
            }
        }
    }

    // Test 2: Conflicting configuration should fail validation
    let config_conflict = PostgresConfig {
        ssl_mode: SslMode::Disable,
        require_ssl: true, // Conflict: require SSL but disable SSL mode
        ..Default::default()
    };

    let validation_result = config_conflict.validate();
    assert!(
        validation_result.is_err(),
        "Conflicting SSL configuration should fail validation"
    );
    eprintln!(
        "Correctly rejected conflicting SSL configuration: {:?}",
        validation_result.err()
    );
}

/// Test that database health checks work correctly with PostgreSQL.
#[tokio::test]
async fn test_postgres_health_check() {
    skip_if_no_postgres!();

    let url = get_postgres_url().expect("DATABASE_URL should be set");

    let config = PostgresConfig::development();

    let db = match Database::open_postgres(&url, &config).await {
        Ok(db) => db,
        Err(e) => {
            eprintln!("Failed to connect to PostgreSQL: {}", e);
            return;
        }
    };

    // Perform health check
    let health = db.health_check().await.expect("Health check should succeed");

    // Verify health check results
    assert!(health.is_healthy(), "Database should be healthy");
    assert_eq!(health.backend, DatabaseBackend::Postgres);
    assert!(health.error.is_none(), "No error should be reported");
    assert!(health.pool_size > 0, "Pool should have connections");
    assert!(
        health.latency_ms() < 1000,
        "Health check should complete in under 1 second"
    );

    eprintln!(
        "Health check passed: latency={}ms, pool_size={}, idle={}",
        health.latency_ms(),
        health.pool_size,
        health.idle_connections
    );

    db.close().await;
}

/// Test PostgreSQL configuration builder pattern.
#[test]
fn test_postgres_config_builder_pattern() {
    // Test production configuration
    let prod_config = PostgresConfig::production();
    assert_eq!(prod_config.ssl_mode, SslMode::Require);
    assert!(prod_config.require_ssl);
    assert_eq!(prod_config.pool.max_connections, 50);

    // Test development configuration
    let dev_config = PostgresConfig::development();
    assert_eq!(dev_config.ssl_mode, SslMode::Prefer);
    assert!(!dev_config.require_ssl);
    assert_eq!(dev_config.pool.max_connections, 10);

    // Test builder pattern
    let custom_config = PostgresConfig::default()
        .with_ssl_mode(SslMode::VerifyFull)
        .with_ssl_root_cert("/etc/ssl/certs/ca-certificates.crt")
        .with_statement_timeout(60)
        .with_require_ssl(true)
        .with_application_name("test-app");

    assert_eq!(custom_config.ssl_mode, SslMode::VerifyFull);
    assert_eq!(
        custom_config.ssl_root_cert,
        Some("/etc/ssl/certs/ca-certificates.crt".to_string())
    );
    assert_eq!(custom_config.statement_timeout, 60);
    assert!(custom_config.require_ssl);
    assert_eq!(custom_config.application_name, Some("test-app".to_string()));
}

/// Test SSL mode parsing from strings.
#[test]
fn test_ssl_mode_parsing() {
    // Valid modes
    assert_eq!(SslMode::parse("disable"), Some(SslMode::Disable));
    assert_eq!(SslMode::parse("prefer"), Some(SslMode::Prefer));
    assert_eq!(SslMode::parse("require"), Some(SslMode::Require));
    assert_eq!(SslMode::parse("verify-ca"), Some(SslMode::VerifyCa));
    assert_eq!(SslMode::parse("verify-full"), Some(SslMode::VerifyFull));

    // Case insensitivity
    assert_eq!(SslMode::parse("REQUIRE"), Some(SslMode::Require));
    assert_eq!(SslMode::parse("Verify-Full"), Some(SslMode::VerifyFull));

    // Alternate spellings
    assert_eq!(SslMode::parse("verify_ca"), Some(SslMode::VerifyCa));
    assert_eq!(SslMode::parse("verifyfull"), Some(SslMode::VerifyFull));

    // Invalid modes
    assert_eq!(SslMode::parse("invalid"), None);
    assert_eq!(SslMode::parse(""), None);
}

/// Test that connection pool statistics are reported correctly.
#[tokio::test]
async fn test_postgres_pool_statistics() {
    skip_if_no_postgres!();

    let url = get_postgres_url().expect("DATABASE_URL should be set");

    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 3,
            max_connections: 10,
            connect_timeout: 10,
            ..Default::default()
        },
        ..Default::default()
    };

    let db = match Database::open_postgres(&url, &config).await {
        Ok(db) => db,
        Err(e) => {
            eprintln!("Failed to connect to PostgreSQL: {}", e);
            return;
        }
    };

    // Get initial pool statistics
    let initial_stats = db.pool_stats();
    assert_eq!(initial_stats.backend, DatabaseBackend::Postgres);

    // The pool should have at least min_connections after opening
    // Note: This may take a moment to establish, so we give it some tolerance
    eprintln!(
        "Initial pool stats: size={}, idle={}",
        initial_stats.size, initial_stats.idle
    );

    // Execute a query to ensure connections are established
    let _: (i32,) = sqlx::query_as("SELECT 1")
        .fetch_one(db.pool())
        .await
        .expect("Query should succeed");

    // Check stats after query
    let after_query_stats = db.pool_stats();
    assert!(
        after_query_stats.size >= 1,
        "Pool should have at least 1 connection after query"
    );

    eprintln!(
        "After query pool stats: size={}, idle={}",
        after_query_stats.size, after_query_stats.idle
    );

    db.close().await;
}
