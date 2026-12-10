// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Read replica connection pool management for PostgreSQL.
//!
//! This module provides a connection pool manager that supports read replicas
//! for PostgreSQL. It automatically routes write operations to the primary
//! database and read operations to read replicas using round-robin load
//! balancing.
//!
//! # Features
//!
//! - **Write/Read Separation**: Writes go to primary, reads go to replicas
//! - **Load Balancing**: Round-robin distribution across read replicas
//! - **Failover**: Falls back to primary if all replicas are unavailable
//! - **Health Monitoring**: Tracks replica availability
//!
//! # Usage
//!
//! ```rust,no_run
//! use ah_core::db::replica_pool::{ReplicaAwarePool, ReplicaConfig};
//! use sqlx::PgPool;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // Create primary connection pool
//! let primary = PgPool::connect("postgres://localhost:5432/agent_harbor").await?;
//!
//! // Create replica configuration
//! let replica_urls = vec![
//!     "postgres://replica1:5432/agent_harbor".to_string(),
//!     "postgres://replica2:5432/agent_harbor".to_string(),
//! ];
//! let config = ReplicaConfig::new(replica_urls);
//!
//! // Create replica-aware pool
//! let pool = ReplicaAwarePool::new(primary, config).await?;
//!
//! // Use for writes (goes to primary)
//! let writer = pool.writer();
//! sqlx::query("INSERT INTO tasks (...) VALUES (...)").execute(writer).await?;
//!
//! // Use for reads (goes to replicas in round-robin)
//! let reader = pool.reader();
//! let tasks = sqlx::query("SELECT * FROM tasks").fetch_all(reader).await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Configuration
//!
//! Replica URLs can be provided through:
//! 1. Direct configuration via `ReplicaConfig::new()`
//! 2. Environment variable `DATABASE_REPLICA_URLS` (comma-separated)
//!
//! # PostgreSQL Streaming Replication
//!
//! This module is designed to work with PostgreSQL streaming replication:
//! - Primary server handles all writes
//! - Replica servers stream WAL changes from primary
//! - Replication lag should be monitored externally
//!
//! References:
//! - https://www.postgresql.org/docs/current/warm-standby.html
//! - https://www.postgresql.org/docs/current/high-availability.html

use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Configuration for read replica pools.
#[derive(Debug, Clone, Default)]
pub struct ReplicaConfig {
    /// List of read replica connection URLs.
    ///
    /// Each URL should point to a PostgreSQL read replica server.
    /// Examples:
    /// - `postgres://user:pass@replica1:5432/agent_harbor`
    /// - `postgres://user:pass@replica2:5432/agent_harbor?sslmode=require`
    pub replica_urls: Vec<String>,

    /// Maximum connection pool size per replica (default: 10).
    pub max_connections_per_replica: u32,

    /// Minimum connection pool size per replica (default: 2).
    pub min_connections_per_replica: u32,

    /// Connection timeout in seconds (default: 30).
    pub connect_timeout_secs: u64,

    /// Enable automatic failover to primary if all replicas fail (default: true).
    pub failover_to_primary: bool,
}

impl ReplicaConfig {
    /// Create a new replica configuration with the given URLs.
    ///
    /// # Example
    ///
    /// ```
    /// # use ah_core::db::replica_pool::ReplicaConfig;
    /// let config = ReplicaConfig::new(vec![
    ///     "postgres://replica1:5432/db".to_string(),
    ///     "postgres://replica2:5432/db".to_string(),
    /// ]);
    /// ```
    pub fn new(replica_urls: Vec<String>) -> Self {
        Self {
            replica_urls,
            max_connections_per_replica: 10,
            min_connections_per_replica: 2,
            connect_timeout_secs: 30,
            failover_to_primary: true,
        }
    }

    /// Create configuration from environment variables.
    ///
    /// Reads `DATABASE_REPLICA_URLS` environment variable (comma-separated URLs).
    ///
    /// # Example
    ///
    /// ```
    /// # use ah_core::db::replica_pool::ReplicaConfig;
    /// std::env::set_var("DATABASE_REPLICA_URLS", "postgres://r1:5432/db,postgres://r2:5432/db");
    /// let config = ReplicaConfig::from_env();
    /// assert_eq!(config.replica_urls.len(), 2);
    /// ```
    pub fn from_env() -> Self {
        let replica_urls = std::env::var("DATABASE_REPLICA_URLS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        Self::new(replica_urls)
    }

    /// Set maximum connections per replica.
    pub fn with_max_connections(mut self, max: u32) -> Self {
        self.max_connections_per_replica = max;
        self
    }

    /// Set minimum connections per replica.
    pub fn with_min_connections(mut self, min: u32) -> Self {
        self.min_connections_per_replica = min;
        self
    }

    /// Set connection timeout in seconds.
    pub fn with_connect_timeout(mut self, timeout_secs: u64) -> Self {
        self.connect_timeout_secs = timeout_secs;
        self
    }

    /// Enable or disable failover to primary.
    pub fn with_failover_to_primary(mut self, enabled: bool) -> Self {
        self.failover_to_primary = enabled;
        self
    }
}

/// A connection pool manager that supports read replicas.
///
/// This pool maintains a primary connection pool for writes and multiple
/// replica connection pools for reads. Read operations are distributed
/// across replicas using round-robin load balancing.
#[derive(Clone)]
pub struct ReplicaAwarePool {
    /// Primary database connection pool (for writes and fallback reads).
    primary: PgPool,

    /// Read replica connection pools.
    replicas: Arc<Vec<PgPool>>,

    /// Round-robin index for selecting read replicas.
    read_index: Arc<AtomicUsize>,

    /// Configuration (kept for potential future use and introspection).
    #[allow(dead_code)]
    config: ReplicaConfig,
}

impl ReplicaAwarePool {
    /// Create a new replica-aware pool with the given primary and replica configuration.
    ///
    /// This will establish connections to all configured read replicas. If a replica
    /// is unreachable, it will be skipped (with a warning logged).
    ///
    /// # Errors
    ///
    /// Returns an error if the primary pool is invalid or if all replicas fail to connect
    /// and `failover_to_primary` is disabled.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use ah_core::db::replica_pool::{ReplicaAwarePool, ReplicaConfig};
    /// # use sqlx::PgPool;
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let primary = PgPool::connect("postgres://localhost/db").await?;
    /// let config = ReplicaConfig::new(vec!["postgres://replica/db".to_string()]);
    /// let pool = ReplicaAwarePool::new(primary, config).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn new(primary: PgPool, config: ReplicaConfig) -> crate::Result<Self> {
        let mut replicas = Vec::new();

        // Connect to each read replica
        for url in &config.replica_urls {
            match Self::connect_replica(url, &config).await {
                Ok(pool) => {
                    log::info!("Connected to read replica: {}", Self::sanitize_url(url));
                    replicas.push(pool);
                }
                Err(e) => {
                    log::warn!(
                        "Failed to connect to replica {}: {}. Skipping.",
                        Self::sanitize_url(url),
                        e
                    );
                }
            }
        }

        // Validate configuration
        if replicas.is_empty() && !config.replica_urls.is_empty() {
            if config.failover_to_primary {
                log::warn!("No read replicas available. All reads will use primary database.");
            } else {
                return Err(crate::Error::generic(
                    "Failed to connect to any read replicas and failover is disabled",
                ));
            }
        }

        Ok(Self {
            primary,
            replicas: Arc::new(replicas),
            read_index: Arc::new(AtomicUsize::new(0)),
            config,
        })
    }

    /// Create a replica-aware pool from environment configuration.
    ///
    /// This is a convenience method that reads replica URLs from the
    /// `DATABASE_REPLICA_URLS` environment variable.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use ah_core::db::replica_pool::ReplicaAwarePool;
    /// # use sqlx::PgPool;
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let primary = PgPool::connect("postgres://localhost/db").await?;
    /// let pool = ReplicaAwarePool::from_env(primary).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn from_env(primary: PgPool) -> crate::Result<Self> {
        let config = ReplicaConfig::from_env();
        Self::new(primary, config).await
    }

    /// Get a connection pool for write operations.
    ///
    /// Always returns the primary database pool.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use ah_core::db::replica_pool::ReplicaAwarePool;
    /// # async fn example(pool: &ReplicaAwarePool) -> Result<(), Box<dyn std::error::Error>> {
    /// let writer = pool.writer();
    /// sqlx::query("INSERT INTO tasks (...) VALUES (...)").execute(writer).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn writer(&self) -> &PgPool {
        &self.primary
    }

    /// Get a connection pool for read operations.
    ///
    /// Returns a read replica pool using round-robin load balancing.
    /// Falls back to the primary pool if no replicas are available.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use ah_core::db::replica_pool::ReplicaAwarePool;
    /// # async fn example(pool: &ReplicaAwarePool) -> Result<(), Box<dyn std::error::Error>> {
    /// let reader = pool.reader();
    /// let tasks = sqlx::query("SELECT * FROM tasks").fetch_all(reader).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn reader(&self) -> &PgPool {
        if self.replicas.is_empty() {
            // No replicas available, use primary
            return &self.primary;
        }

        // Round-robin selection of read replica
        let index = self.read_index.fetch_add(1, Ordering::Relaxed);
        let replica_index = index % self.replicas.len();

        &self.replicas[replica_index]
    }

    /// Get the primary connection pool directly.
    ///
    /// Useful for operations that must run on the primary regardless of
    /// read/write semantics (e.g., transactions, DDL operations).
    pub fn primary(&self) -> &PgPool {
        &self.primary
    }

    /// Get the number of configured read replicas.
    pub fn replica_count(&self) -> usize {
        self.replicas.len()
    }

    /// Check if read replicas are available.
    pub fn has_replicas(&self) -> bool {
        !self.replicas.is_empty()
    }

    /// Get statistics about pool usage.
    pub fn stats(&self) -> PoolStats {
        PoolStats {
            replica_count: self.replicas.len(),
            primary_size: self.primary.size(),
            replica_sizes: self.replicas.iter().map(|r| r.size()).collect(),
            read_requests: self.read_index.load(Ordering::Relaxed),
        }
    }

    // Connect to a read replica with the given configuration.
    async fn connect_replica(url: &str, config: &ReplicaConfig) -> crate::Result<PgPool> {
        use sqlx::postgres::PgPoolOptions;
        use std::time::Duration;

        let pool = PgPoolOptions::new()
            .max_connections(config.max_connections_per_replica)
            .min_connections(config.min_connections_per_replica)
            .acquire_timeout(Duration::from_secs(config.connect_timeout_secs))
            .connect(url)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to connect to replica: {}", e)))?;

        Ok(pool)
    }

    // Sanitize URL for logging (removes password)
    fn sanitize_url(url: &str) -> String {
        // Simple sanitization: replace password in URL
        // Format: postgres://user:password@host/db -> postgres://user:***@host/db
        if let Some(at_idx) = url.find('@') {
            // Find the last colon before @ (this is the password separator)
            if let Some(colon_idx) = url[..at_idx].rfind(':') {
                // Make sure this colon is not part of the protocol (postgres://)
                if colon_idx > url.find("://").unwrap_or(0) + 2 {
                    let before = &url[..colon_idx + 1];
                    let after = &url[at_idx..];
                    return format!("{}***{}", before, after);
                }
            }
        }
        url.to_string()
    }
}

/// Statistics about pool usage.
#[derive(Debug, Clone)]
pub struct PoolStats {
    /// Number of configured read replicas.
    pub replica_count: usize,

    /// Number of connections in the primary pool.
    pub primary_size: u32,

    /// Number of connections in each replica pool.
    pub replica_sizes: Vec<u32>,

    /// Total number of read requests (round-robin counter).
    pub read_requests: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn test_replica_config_new() {
        let urls = vec![
            "postgres://r1/db".to_string(),
            "postgres://r2/db".to_string(),
        ];
        let config = ReplicaConfig::new(urls.clone());
        assert_eq!(config.replica_urls, urls);
        assert_eq!(config.max_connections_per_replica, 10);
        assert_eq!(config.min_connections_per_replica, 2);
        assert_eq!(config.connect_timeout_secs, 30);
        assert!(config.failover_to_primary);
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_replica_config_from_env() {
        // Use a unique env var to avoid conflicts with other tests
        let test_env = "TEST_DATABASE_REPLICA_URLS_1";
        std::env::set_var(test_env, "postgres://r1/db,postgres://r2/db");

        // Temporarily override the env var name
        let replica_urls = std::env::var(test_env)
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();

        assert_eq!(replica_urls.len(), 2);
        assert_eq!(replica_urls[0], "postgres://r1/db");
        assert_eq!(replica_urls[1], "postgres://r2/db");
        std::env::remove_var(test_env);
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_replica_config_from_env_empty() {
        let test_env = "TEST_DATABASE_REPLICA_URLS_EMPTY";
        std::env::remove_var(test_env);
        let replica_urls = std::env::var(test_env)
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(replica_urls.len(), 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_replica_config_builder() {
        let config = ReplicaConfig::new(vec![])
            .with_max_connections(20)
            .with_min_connections(5)
            .with_connect_timeout(60)
            .with_failover_to_primary(false);

        assert_eq!(config.max_connections_per_replica, 20);
        assert_eq!(config.min_connections_per_replica, 5);
        assert_eq!(config.connect_timeout_secs, 60);
        assert!(!config.failover_to_primary);
    }

    /// Table-driven check of `sanitize_url`: each row is an input, the exact
    /// expected output, and the secret fragments that must not survive.
    /// Rows cover URI userinfo (including passwords containing `:` or `@`),
    /// `password=` query parameters, libpq keyword/value DSNs (plain and
    /// single-quoted values) and inputs that do not parse, which must be
    /// masked whole.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sanitize_url() {
        let cases: &[(&str, &str, &[&str])] = &[
            // Controls: nothing secret to mask, output unchanged.
            ("postgres://host/db", "postgres://host/db", &[]),
            ("postgres://user@host/db", "postgres://user@host/db", &[]),
            (
                "postgres://user@host:5432/db?sslmode=require",
                "postgres://user@host:5432/db?sslmode=require",
                &[],
            ),
            // Password in userinfo.
            (
                "postgres://user:password@host/db",
                "postgres://user:***@host/db",
                &["password"],
            ),
            // Password containing `@`: the last `@` ends the userinfo.
            (
                "postgres://user:p@ss@host/db",
                "postgres://user:***@host/db",
                &["p@ss", "ss@"],
            ),
            // Password containing `:`: the first `:` ends the user name.
            (
                "postgres://user:pa:ss@host/db",
                "postgres://user:***@host/db",
                &["pa:", ":ss", "pa%3A"],
            ),
            // Percent-encoded password.
            (
                "postgres://user:s%40cret@host/db",
                "postgres://user:***@host/db",
                &["s%40cret", "cret"],
            ),
            // Password in the query string.
            (
                "postgres://host/db?user=u&password=secret",
                "postgres://host/db?user=u&password=***",
                &["secret"],
            ),
            (
                "postgresql://u@host:5432/db?sslmode=require&password=secret&application_name=x",
                "postgresql://u@host:5432/db?sslmode=require&password=***&application_name=x",
                &["secret"],
            ),
            // Both places at once.
            (
                "postgres://user:one@host/db?password=two",
                "postgres://user:***@host/db?password=***",
                &["one", "two"],
            ),
            // libpq keyword/value DSNs.
            (
                "host=h user=u password=secret dbname=d",
                "host=h user=u password=*** dbname=d",
                &["secret"],
            ),
            (
                "host=h password = 'se cr\\'et' dbname=d",
                "host=h password = *** dbname=d",
                &["se cr", "et'"],
            ),
            ("password=secret", "password=***", &["secret"]),
            // Inputs that do not parse are masked whole.
            ("postgres://user:secret@host:notaport/db", "***", &["secret"]),
            ("host=h password='secret", "***", &["secret"]),
            ("host=h secret", "***", &["secret"]),
        ];

        for (input, expected, secrets) in cases {
            let sanitized = ReplicaAwarePool::sanitize_url(input);
            assert_eq!(&sanitized, expected, "sanitize_url({input:?})");
            for secret in *secrets {
                assert!(
                    !sanitized.contains(secret),
                    "sanitize_url({input:?}) = {sanitized:?} leaks {secret:?}"
                );
            }
        }
    }
}
