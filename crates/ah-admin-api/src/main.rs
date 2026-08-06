// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor Admin API Server
//!
//! This binary runs the Admin Dashboard Backend API as a standalone HTTP server.
//! It provides REST endpoints for tenant management, quota configuration, API key
//! generation, usage statistics, and audit log querying.
//!
//! It can additionally serve the tenant self-service portal (`/portal/*`) over
//! the same database. The portal is opt-in: unless portal credentials are
//! configured the routes are not mounted at all.
//!
//! # Usage
//!
//! ```bash
//! # Hosted PostgreSQL uses a separately prepared request-role login and signer.
//! export AH_SERVING_DATABASE_URL="postgresql://ah_request:pass@localhost/agent_harbor"
//! export AH_ORG_CONTEXT_HMAC_KEY="<exact-32-byte-hex-or-base64-key>"
//! export ADMIN_API_BEARER_TOKENS="<admin-token>"
//! ah-admin-api --bind 0.0.0.0 --port 3001
//!
//! # Explicit local/single-user compatibility mode
//! ah-admin-api --database-url "sqlite:./admin.db" --port 3001
//!
//! # The restricted hosted role supports explicitly org-bound portal sessions.
//! export PORTAL_API_SESSION_TOKENS="<portal-token>=<org-uuid>"
//! ```
//!
//! # Environment Variables
//!
//! - `AH_SERVING_DATABASE_URL`: Prepared request-role PostgreSQL URL
//! - `AH_ORG_CONTEXT_HMAC_KEY`: Exact 32-byte hex/base64 org-context key
//! - `AH_SECURITY_SCHEMA`: Prepared platform security schema (default: `ah_security`)
//! - `ADMIN_API_BEARER_TOKENS`: Comma-separated admin bearer token(s)
//! - `PORTAL_API_SESSION_TOKENS`: Comma-separated `token=org_id` portal sessions
//! - `PORTAL_API_ACCEPT_API_KEYS`: Local compatibility mode only
//! - `BIND_ADDRESS`: Address to bind to (default: 127.0.0.1)
//! - `PORT`: Port to listen on (default: 3001)
//! - `RUST_LOG`: Log level (default: info)

use std::net::SocketAddr;
use std::sync::Arc;

use ah_admin_api::{
    AdminApiState, AdminAuthConfig, PORT_ANNOUNCEMENT_PREFIX, PortalAuthConfig,
    create_admin_router_with_auth, create_portal_router_with_auth,
};
use ah_local_db::{Database, PoolConfig, TenantTransactionContext};
use ah_platform_api::security::OrgContextSigner;
use async_trait::async_trait;
use base64::Engine as _;
use clap::Parser;
use tokio::net::TcpListener;
use tracing::info;

#[derive(Debug)]
struct PlatformTenantTransactionContext {
    signer: OrgContextSigner,
}

#[async_trait]
impl TenantTransactionContext for PlatformTenantTransactionContext {
    async fn establish(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        org_id: &str,
    ) -> Result<(), sqlx::Error> {
        ah_platform_api::security::set_org_context(tx, &self.signer, org_id).await
    }
}

fn decode_org_context_signer(raw: &str) -> anyhow::Result<OrgContextSigner> {
    let raw = raw.trim();
    let bytes = hex::decode(raw).or_else(|_| {
        base64::engine::general_purpose::STANDARD
            .decode(raw)
            .map_err(|_error| hex::FromHexError::InvalidStringLength)
    });
    let bytes = bytes.map_err(|_| {
        anyhow::anyhow!("AH_ORG_CONTEXT_HMAC_KEY must be exact 32-byte hex or base64")
    })?;
    OrgContextSigner::new(&bytes)
        .map_err(|error| anyhow::anyhow!("invalid AH_ORG_CONTEXT_HMAC_KEY: {error}"))
}

/// Agent Harbor Admin API Server
///
/// REST API for administering multi-tenant Agent Harbor deployments.
/// Provides endpoints for tenant management, quotas, API keys, usage stats,
/// and audit logs.
// Deliberately do not derive `Debug`: this structure owns the serving DSN,
// HMAC key, bearer tokens, and portal sessions.
#[derive(Parser)]
#[command(name = "ah-admin-api")]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Address to bind the server to
    #[arg(long, env = "BIND_ADDRESS", default_value = "127.0.0.1")]
    bind: String,

    /// Port to listen on (`0` binds an OS-assigned ephemeral port, which is
    /// then announced on stdout as `[ah-admin-api] Server listening on port N`)
    #[arg(long, short, env = "PORT", default_value = "3001")]
    port: u16,

    /// Database connection URL (PostgreSQL or SQLite)
    ///
    /// Examples:
    /// - PostgreSQL: postgresql://user:pass@localhost/agent_harbor
    /// - SQLite: sqlite:./admin.db
    #[arg(long, env = "AH_SERVING_DATABASE_URL")]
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

    /// Comma-separated `token=org_id` pairs accepted as tenant portal sessions
    ///
    /// These are deliberately separate from the admin bearer tokens: a portal
    /// credential must not authenticate against `/admin/*`, and vice versa.
    #[arg(long, env = "PORTAL_API_SESSION_TOKENS", value_delimiter = ',')]
    portal_session_tokens: Vec<String>,

    /// Accept tenant API keys (`ah_…`) as portal credentials
    #[arg(
        long,
        env = "PORTAL_API_ACCEPT_API_KEYS",
        num_args = 0..=1,
        default_value_t = false,
        default_missing_value = "true"
    )]
    portal_accept_api_keys: bool,

    /// HMAC key used by the platform SECURITY DEFINER org-context setter.
    #[arg(long, env = "AH_ORG_CONTEXT_HMAC_KEY")]
    org_context_hmac_key: Option<String>,

    /// Prepared platform security schema containing the org-context setter.
    #[arg(long, env = "AH_SECURITY_SCHEMA", default_value = "ah_security")]
    security_schema: String,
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
    let postgres =
        args.database_url.starts_with("postgres:") || args.database_url.starts_with("postgresql:");
    let state = if postgres {
        let signer = args.org_context_hmac_key.as_deref().ok_or_else(|| {
            anyhow::anyhow!("PostgreSQL admin serving requires AH_ORG_CONTEXT_HMAC_KEY")
        })?;
        let signer = decode_org_context_signer(signer)?
            .with_security_schema(&args.security_schema)
            .map_err(|error| anyhow::anyhow!("invalid AH_SECURITY_SCHEMA: {error}"))?;
        if args.portal_accept_api_keys {
            anyhow::bail!(
                "PORTAL_API_ACCEPT_API_KEYS is unavailable on the restricted request role; use authenticated portal sessions"
            );
        }
        let db = Database::connect_existing_postgres(&args.database_url, &pool_config)
            .await?
            .with_tenant_transaction_context(Arc::new(PlatformTenantTransactionContext { signer }));
        info!("Connected to prepared PostgreSQL catalog without running migrations");
        Arc::new(AdminApiState::for_database(db))
    } else {
        let db = Database::open(&args.database_url, &pool_config).await?;
        info!("Database connection established for explicit local compatibility mode");
        Arc::new(AdminApiState::new(db))
    };
    let auth_config = AdminAuthConfig::new(args.admin_bearer_tokens.clone())?;

    // Build the router
    let mut app = create_admin_router_with_auth(state.clone(), auth_config);

    // Mount the tenant portal only when portal credentials are configured.
    // Leaving it unmounted (rather than mounted-but-deny-all) means a
    // deployment that has not opted in does not expose the surface at all.
    if let Some(portal_auth) = portal_auth_config(&args)? {
        info!("Mounting tenant self-service portal at /portal");
        app = app.merge(create_portal_router_with_auth(state, portal_auth));
    }

    // Add health check endpoints at root level
    let app = app
        .route("/healthz", axum::routing::get(health_check))
        .route("/readyz", axum::routing::get(ready_check));

    // Start the server.
    //
    // `--port 0` is a supported input: the OS then picks a free ephemeral port,
    // which is how test harnesses avoid colliding with a server another
    // worktree already has on a fixed port. The *bound* address is read back
    // from the listener and announced on stdout so the spawning harness can
    // discover it (see `PORT_ANNOUNCEMENT_PREFIX`).
    let addr: SocketAddr = format!("{}:{}", args.bind, args.port).parse()?;
    let listener = TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;

    // Machine-parseable announcement on stdout, flushed immediately so a
    // harness reading the log does not wait on buffering.
    #[allow(clippy::disallowed_methods)]
    {
        use std::io::Write;
        println!("{}{}", PORT_ANNOUNCEMENT_PREFIX, bound.port());
        let _ = std::io::stdout().flush();
    }

    info!(
        address = %bound,
        swagger_ui = %format!("http://{}/admin/docs/swagger-ui", bound),
        "Server listening"
    );

    axum::serve(listener, app).await?;

    Ok(())
}

/// Build the portal auth config from CLI/environment configuration.
///
/// Returns `Ok(None)` when the operator has not opted into the portal at all.
/// A malformed `token=org_id` pair is a hard startup error rather than a
/// silently dropped credential: half-configured tenant auth is worse than none.
fn portal_auth_config(args: &Args) -> anyhow::Result<Option<PortalAuthConfig>> {
    let mut sessions = Vec::new();
    for entry in &args.portal_session_tokens {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        // Split at the last '=' so tokens containing '=' (base64 padding, for
        // instance) still parse.
        let (token, org_id) = entry.rsplit_once('=').ok_or_else(|| {
            anyhow::anyhow!("--portal-session-tokens entries must be `token=org_id`")
        })?;
        sessions.push((token.to_string(), org_id.to_string()));
    }

    if sessions.is_empty() && !args.portal_accept_api_keys {
        return Ok(None);
    }

    let config = PortalAuthConfig::new(sessions)?;
    Ok(Some(if args.portal_accept_api_keys {
        config.with_api_keys()
    } else {
        config
    }))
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
