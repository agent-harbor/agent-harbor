// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor REST API server binary

use ah_core::EventStoragePolicy;
use ah_domain_types::LogLevel;
use ah_logging::{Level, LogFormat, init};
use ah_rest_server::{Server, ServerConfig};
use clap::Parser;
use std::net::SocketAddr;

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Bind address for the server
    #[arg(short, long, default_value = "127.0.0.1:3001")]
    bind: SocketAddr,

    /// Database path (SQLite)
    #[arg(short, long, default_value = ":memory:")]
    database: String,

    /// Enable CORS for development
    #[arg(long)]
    cors: bool,

    /// Additional configuration file to load
    #[arg(long)]
    config: Option<String>,

    /// Log level
    #[arg(short, long, default_value = "info")]
    log_level: LogLevel,

    /// Event storage policy: ahr_only, sqlite_indexed, hybrid
    #[arg(
        long,
        env = "AH_EVENT_STORAGE_POLICY",
        default_value = "sqlite_indexed"
    )]
    event_storage_policy: EventStoragePolicy,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();

    // Initialize logging
    let default_level: Level = args.log_level.into();
    init("ah-rest-server", default_level, LogFormat::Plaintext)?;

    tracing::info!("Starting Agent Harbor REST API server");

    // Create base server configuration from command-line arguments
    let mut config = ServerConfig {
        bind_addr: args.bind,
        database_path: args.database,
        enable_cors: args.cors,
        config_file: args.config.clone(),
        event_storage_policy: args.event_storage_policy,
        ..Default::default()
    };

    // Load additional configuration from TOML file if specified
    if let Some(config_path) = &args.config {
        tracing::info!(config_file = %config_path, "Loading configuration file");
        config = config.load_toml_file(config_path).map_err(|e| {
            tracing::error!(error = %e, "Failed to load configuration file");
            e
        })?;

        // Log important configuration values
        if let Some(ref prefixes) = config.execution.allowed_workspace_prefixes {
            tracing::info!(
                allowed_prefixes = ?prefixes,
                "Workspace path safety guard enabled"
            );
        }
    }

    config = config.with_auth_env_fallbacks(
        std::env::var("AH_JWT_SECRET").ok(),
        std::env::var("AH_API_KEY").ok(),
    );

    tracing::info!(
        bind_addr = %config.bind_addr,
        acp_enabled = config.acp.enabled,
        sandbox_enabled = config.execution.sandbox_enabled,
        "Server configuration loaded"
    );

    // Create and start server
    let server = Server::new(config).await?;
    server.run().await?;

    Ok(())
}
