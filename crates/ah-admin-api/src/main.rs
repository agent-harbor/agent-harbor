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
//! export AH_MAINTENANCE_DATABASE_URL="postgresql://dedicated-jit-login:pass@localhost/agent_harbor"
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
//! - `AH_MAINTENANCE_DATABASE_URL`: Distinct non-owner maintenance/JIT URL used
//!   only when hosted portal API-key authentication is enabled
//! - `AH_ORG_CONTEXT_HMAC_KEY`: Exact 32-byte hex/base64 org-context key
//! - `AH_SECURITY_SCHEMA`: Prepared platform security schema (default: `ah_security`)
//! - `ADMIN_API_BEARER_TOKENS`: Comma-separated admin bearer token(s)
//! - `PORTAL_API_SESSION_TOKENS`: Comma-separated `token=org_id` portal sessions
//! - `PORTAL_API_ACCEPT_API_KEYS`: Enable API-key portal authentication
//! - `BIND_ADDRESS`: Address to bind to (default: 127.0.0.1)
//! - `PORT`: Port to listen on (default: 3001)
//! - `RUST_LOG`: Log level (default: info)

use std::net::SocketAddr;
use std::sync::Arc;

use ah_admin_api::{
    AdminApiState, AdminAuthConfig, HostedApiKeyCredentialResolver, PORT_ANNOUNCEMENT_PREFIX,
    PortalAuthConfig, create_admin_router_with_auth, create_portal_router_with_auth,
};
use ah_local_db::{Database, PoolConfig};
use ah_platform_api::schema::PgNames;
use ah_platform_api::security::OrgContextSigner;
use base64::Engine as _;
use clap::Parser;
use tokio::net::TcpListener;
use tracing::info;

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
// Deliberately do not derive `Debug`: this structure owns both database DSNs,
// the HMAC key, bearer tokens, and portal sessions.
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

    /// Dedicated non-owner maintenance/JIT PostgreSQL URL used only for the
    /// narrow hosted pre-org API-key SELECT.
    #[arg(long, env = "AH_MAINTENANCE_DATABASE_URL")]
    maintenance_database_url: Option<String>,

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

    // Validate every fallible non-database input before retaining either
    // restricted pool. Startup failures after this point explicitly close all
    // pools they own.
    let auth_config = AdminAuthConfig::new(args.admin_bearer_tokens.clone())?;
    let portal_auth = portal_auth_config(&args)?;
    let addr: SocketAddr = format!("{}:{}", args.bind, args.port).parse()?;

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

    info!(database_url = %redact_database_url(&args.database_url), "Connecting to database");
    let postgres =
        args.database_url.starts_with("postgres:") || args.database_url.starts_with("postgresql:");
    let state = if postgres {
        let mut names = PgNames::production();
        names.sec_schema = args.security_schema.clone();
        let signer = args.org_context_hmac_key.as_deref().ok_or_else(|| {
            anyhow::anyhow!("PostgreSQL admin serving requires AH_ORG_CONTEXT_HMAC_KEY")
        })?;
        let signer = decode_org_context_signer(signer)?
            .with_security_schema(&names.sec_schema)
            .map_err(|error| anyhow::anyhow!("invalid AH_SECURITY_SCHEMA: {error}"))?;
        let db = Database::connect_existing_postgres(&args.database_url, &pool_config).await?;
        info!("Connected to prepared PostgreSQL catalog without running migrations");
        let state = AdminApiState::for_database(db, signer, names.clone()).await?;
        let state = if args.portal_accept_api_keys {
            let Some(maintenance_url) = args.maintenance_database_url.as_deref() else {
                state.close().await;
                anyhow::bail!(
                    "hosted PORTAL_API_ACCEPT_API_KEYS requires AH_MAINTENANCE_DATABASE_URL"
                );
            };
            let resolver =
                match HostedApiKeyCredentialResolver::connect(maintenance_url, names.clone()).await
                {
                    Ok(resolver) => resolver,
                    Err(error) => {
                        state.close().await;
                        return Err(error.into());
                    }
                };
            state.with_api_key_credential_resolver(resolver, &names).await?
        } else {
            state
        };
        Arc::new(state)
    } else {
        let db = Database::open(&args.database_url, &pool_config).await?;
        info!("Database connection established for explicit local compatibility mode");
        Arc::new(AdminApiState::new(db)?)
    };
    // Build the router
    let mut app = create_admin_router_with_auth(state.clone(), auth_config);

    // Mount the tenant portal only when portal credentials are configured.
    // Leaving it unmounted (rather than mounted-but-deny-all) means a
    // deployment that has not opted in does not expose the surface at all.
    if let Some(portal_auth) = portal_auth {
        info!("Mounting tenant self-service portal at /portal");
        app = app.merge(create_portal_router_with_auth(state.clone(), portal_auth));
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
    let listener = match TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(error) => {
            state.close().await;
            return Err(error.into());
        }
    };
    let bound = match listener.local_addr() {
        Ok(bound) => bound,
        Err(error) => {
            state.close().await;
            return Err(error.into());
        }
    };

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

    let serve_result = axum::serve(listener, app).await;
    state.close().await;
    serve_result?;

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

/// Redact a database URL completely before it reaches a diagnostic surface.
///
/// Host, database, username, and query parameters can all reveal deployment
/// topology or credential metadata, so password-only masking is insufficient.
fn redact_database_url(_url: &str) -> &'static str {
    "[REDACTED]"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_url_redaction_hides_the_complete_dsn() {
        assert_eq!(
            redact_database_url("postgresql://user:secret@localhost/db?sslmode=require"),
            "[REDACTED]"
        );
        assert_eq!(
            redact_database_url("postgres://admin:p@ssw0rd@host:5432/mydb"),
            "[REDACTED]"
        );
        assert_eq!(redact_database_url("sqlite:./private.db"), "[REDACTED]");
    }

    #[test]
    fn hosted_maintenance_url_is_parsed_as_a_distinct_secret() {
        let args = Args::try_parse_from([
            "ah-admin-api",
            "--database-url",
            "postgresql://request:request-secret@database/agent_harbor",
            "--maintenance-database-url",
            "postgresql://maintenance:maintenance-secret@database/agent_harbor",
        ])
        .expect("parse disjoint hosted database URLs");
        assert_eq!(
            args.maintenance_database_url.as_deref(),
            Some("postgresql://maintenance:maintenance-secret@database/agent_harbor")
        );
        assert_ne!(
            args.maintenance_database_url.as_deref(),
            Some(args.database_url.as_str())
        );
        assert_eq!(
            redact_database_url(args.maintenance_database_url.as_deref().unwrap()),
            "[REDACTED]"
        );
    }
}
