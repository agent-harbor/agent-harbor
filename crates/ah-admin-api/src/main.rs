// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor Admin API Server
//!
//! This binary runs the Admin Dashboard Backend API as a standalone HTTP server.
//! It provides REST endpoints for tenant management, quota configuration, API key
//! generation, usage statistics, and audit log querying.
//!
//! # Usage
//!
//! ```bash
//! # Using environment variables (recommended for production)
//! export DATABASE_URL="postgresql://user:pass@localhost/agent_harbor"
//! ah-admin-api --bind 0.0.0.0 --port 3001
//!
//! # Using command-line arguments
//! ah-admin-api --database-url "sqlite:./admin.db" --port 3001
//! ```
//!
//! # Environment Variables
//!
//! - `DATABASE_URL`: Database connection URL (PostgreSQL or SQLite)
//! - `ADMIN_API_BEARER_TOKENS`: Comma-separated admin bearer token(s)
//! - `BIND_ADDRESS`: Address to bind to (default: 127.0.0.1)
//! - `PORT`: Port to listen on (default: 3001)
//! - `RUST_LOG`: Log level (default: info)

use std::net::SocketAddr;
use std::sync::Arc;

use ah_admin_api::{AdminApiState, AdminAuthConfig, create_admin_router_with_auth};
use ah_local_db::{Database, PoolConfig};
use clap::Parser;
use tokio::net::TcpListener;
use tracing::info;

/// Agent Harbor Admin API Server
///
/// REST API for administering multi-tenant Agent Harbor deployments.
/// Provides endpoints for tenant management, quotas, API keys, usage stats,
/// and audit logs.
#[derive(Parser, Debug)]
#[command(name = "ah-admin-api")]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Address to bind the server to
    #[arg(long, env = "BIND_ADDRESS", default_value = "127.0.0.1")]
    bind: String,

    /// Port to listen on
    #[arg(long, short, env = "PORT", default_value = "3001")]
    port: u16,

    /// Database connection URL (PostgreSQL or SQLite)
    ///
    /// Examples:
    /// - PostgreSQL: postgresql://user:pass@localhost/agent_harbor
    /// - SQLite: sqlite:./admin.db
    #[arg(long, env = "DATABASE_URL")]
    database_url: String,

    /// Maximum database connections in pool
    #[arg(long, env = "DB_MAX_CONNECTIONS", default_value = "10")]
    db_max_connections: u32,

    /// Minimum database connections in pool
    #[arg(long, env = "DB_MIN_CONNECTIONS", default_value = "1")]
    db_min_connections: u32,

    /// Comma-separated admin bearer token(s) accepted in Authorization headers
    #[arg(long, env = "ADMIN_API_BEARER_TOKENS", value_delimiter = ',')]
    admin_bearer_tokens: Vec<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Initialize tracing subscriber for logging
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // Parse command-line arguments
    let args = Args::parse();

    info!(
        bind = %args.bind,
        port = %args.port,
        "Starting Agent Harbor Admin API server"
    );

    // Connect to database
    let pool_config = PoolConfig {
        max_connections: args.db_max_connections,
        min_connections: args.db_min_connections,
        ..Default::default()
    };

    info!(database_url = %mask_password(&args.database_url), "Connecting to database");
    // Database::open() automatically runs migrations via sqlx
    let db = Database::open(&args.database_url, &pool_config).await?;
    info!("Database connection established (migrations applied automatically)");

    // Create application state
    let state = Arc::new(AdminApiState::new(db));
    let auth_config = AdminAuthConfig::new(args.admin_bearer_tokens)?;

    // Build the router
    let app = create_admin_router_with_auth(state, auth_config);

    // Add health check endpoints at root level
    let app = app
        .route("/healthz", axum::routing::get(health_check))
        .route("/readyz", axum::routing::get(ready_check));

    // Start the server
    let addr: SocketAddr = format!("{}:{}", args.bind, args.port).parse()?;
    let listener = TcpListener::bind(addr).await?;

    info!(
        address = %addr,
        swagger_ui = %format!("http://{}/admin/docs/swagger-ui", addr),
        "Server listening"
    );

    axum::serve(listener, app).await?;

    Ok(())
}

/// Health check endpoint - returns 200 if the server is running
async fn health_check() -> &'static str {
    "ok"
}

/// Readiness check endpoint - returns 200 if the server is ready to serve requests
async fn ready_check() -> &'static str {
    // In the future, this could check database connectivity
    "ok"
}

/// Mask password in database URL for logging
fn mask_password(url: &str) -> String {
    // Handle PostgreSQL/Postgres URLs: protocol://user:password@host/db
    // Find the protocol separator
    let Some(protocol_end) = url.find("://") else {
        return url.to_string();
    };
    let credentials_start = protocol_end + 3;

    // Find the @ that separates credentials from host (use rfind in case password contains @)
    let Some(at_pos) = url.rfind('@') else {
        return url.to_string();
    };

    // The credentials section is between :// and @
    let credentials = &url[credentials_start..at_pos];

    // Find the colon that separates username from password
    let Some(colon_pos) = credentials.find(':') else {
        return url.to_string();
    };

    let username = &credentials[..colon_pos];
    let prefix = &url[..credentials_start];
    let suffix = &url[at_pos..];

    format!("{}{}:***{}", prefix, username, suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mask_password() {
        assert_eq!(
            mask_password("postgresql://user:secret@localhost/db"),
            "postgresql://user:***@localhost/db"
        );
        assert_eq!(
            mask_password("postgres://admin:p@ssw0rd@host:5432/mydb"),
            "postgres://admin:***@host:5432/mydb"
        );
        // SQLite URLs should pass through unchanged
        assert_eq!(mask_password("sqlite:./test.db"), "sqlite:./test.db");
    }
}
