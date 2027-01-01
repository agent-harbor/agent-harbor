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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Before any thread starts (`ah_rest_server::allocator`).
    ah_rest_server::allocator::bound_malloc_arenas();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();

    // Initialize logging
    let default_level: Level = args.log_level.into();
    init("ah-rest-server", default_level, LogFormat::Plaintext)?;

    tracing::info!("Starting Agent Harbor REST API server");

    // SDS3: this process will hold the history key, which must never share a
    // process with the parse of a foreign database (the SDS2 isolation
    // condition). Declare that first, so that without a helper every such
    // operation fails instead of running here, then install the helpers of
    // the `ah` binary beside this one (or `AH_BIN`), as the daemon does.
    ah_foreign_helper::require_isolation();
    match ah_core::agent_executor::ah_full_path() {
        Ok(ah) => {
            ah_foreign_helper::install_for_process(ah_foreign_helper::ForeignHelper::with_program(
                &ah,
            ));
            ah_agents::session_writer_helper::install_for_process(
                ah_agents::session_writer_helper::SessionWriterHelper::with_program(&ah),
            );
        }
        Err(error) => tracing::error!(
            error = %error,
            "could not locate the ah binary; operations on foreign databases (session \
             writers, cookie stores, Cursor's state, the semantic index) will fail"
        ),
    }

    // Create base server configuration from command-line arguments
    let mut config = ServerConfig {
        bind_addr: args.bind,
        database_path: args.database,
        enable_cors: args.cors,
        config_file: args.config.clone(),
        event_storage_policy: args.event_storage_policy,
        // The standalone server indexes recordings as they are uploaded
        // (Fleet-Session-Archive.md §4).
        index_recordings_on_upload: true,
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

    config = config
        .settle_deployment_mode()
        .map_err(|message| std::io::Error::new(std::io::ErrorKind::InvalidInput, message))?;

    // An empty value, or one of white space only, is no credential: anyone can
    // sign a token with such a JWT secret. The daemon reads both names the same
    // way (`nonempty_env`).
    let nonempty_secret = |name: &str| {
        ah_proc_contain::server_secrets::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    config = config.with_auth_env_fallbacks(
        nonempty_secret("AH_JWT_SECRET"),
        nonempty_secret("AH_API_KEY"),
    );

    // Inbound Email M2: adapter keys of the inbound message API arrive as
    // runtime secrets (the serving environment file), never in the TOML.
    config = config
        .with_inbound_email_process_env()
        .map_err(|message| std::io::Error::new(std::io::ErrorKind::InvalidInput, message))?;

    // Real-hosted platform-plane environment. Resolve the three serving-only DSNs
    // and reject every legacy migration/owner variable before `Server::new`
    // constructs dependencies (and therefore before any database connection).
    let real_hosted = config.platform.enabled
        && config.deployment_mode == ah_rest_server::DeploymentMode::MultiTenant
        && !config.platform.local_identity_fixtures_enabled;
    if real_hosted {
        let visible_forbidden = std::env::vars_os()
            .filter_map(|(name, _)| name.into_string().ok())
            .filter(|name| {
                ah_rest_server::config::is_forbidden_hosted_serving_database_environment_name(name)
            });
        let (serving_url, worker_url, maintenance_url) =
            ah_rest_server::config::resolve_real_hosted_database_urls(
                visible_forbidden,
                &config.database_path,
                config.platform.serving_database_url.is_some()
                    || config.platform.worker_database_url.is_some()
                    || config.platform.maintenance_database_url.is_some(),
                ah_proc_contain::server_secrets::var("AH_SERVING_DATABASE_URL").ok(),
                ah_proc_contain::server_secrets::var("AH_WORKER_DATABASE_URL").ok(),
                ah_proc_contain::server_secrets::var("AH_MAINTENANCE_DATABASE_URL").ok(),
            )
            .map_err(|message| std::io::Error::new(std::io::ErrorKind::InvalidInput, message))?;
        // The product state database must use the same restricted request
        // identity. This overwrites any non-secret backend placeholder from the
        // generated TOML and ensures `DefaultServerDependencies` cannot see an
        // owner URL.
        config.database_path = serving_url.clone();
        config.platform.serving_database_url = Some(serving_url);
        config.platform.worker_database_url = Some(worker_url);
        config.platform.maintenance_database_url = Some(maintenance_url);

        config.platform.org_context_signer =
            ah_proc_contain::server_secrets::var("AH_ORG_CONTEXT_HMAC_KEY")
                .ok()
                .filter(|value| !value.is_empty())
                .and_then(|raw| ah_rest_server::config::decode_org_context_signer(&raw));
    } else if let Some(url) = ah_proc_contain::server_secrets::var("AH_SERVING_DATABASE_URL")
        .ok()
        .filter(|s| !s.is_empty())
    {
        // Preserve the existing non-production/self-hosted configuration
        // compatibility outside the strict real-hosted branch.
        config.platform.serving_database_url = Some(url);
    }

    // The deployment-shared keys of Batch S2. Each is env-only (never read
    // from TOML) and exactly 32 bytes as hex or base64. A value that does not
    // decode leaves the key unset, so a real-hosted boot refuses with a
    // precise message rather than serving with a key of its own.
    if let Some(raw) =
        ah_proc_contain::server_secrets::var(ah_rest_server::sdk_auth::SDK_TOKEN_HMAC_KEY_ENV)
            .ok()
            .filter(|value| !value.is_empty())
    {
        config.platform.sdk_token_key = ah_rest_server::sdk_auth::SdkTokenKey::decode(&raw);
        if config.platform.sdk_token_key.is_none() {
            tracing::error!(
                "{} is set but does not decode to a 32-byte hex/base64 key; leaving it unset",
                ah_rest_server::sdk_auth::SDK_TOKEN_HMAC_KEY_ENV
            );
        }
    }
    if let Some(raw) =
        ah_proc_contain::server_secrets::var(ah_local_db::EXECUTOR_CREDENTIAL_KEY_ENV)
            .ok()
            .filter(|value| !value.is_empty())
    {
        config.platform.executor_credential_key = ah_local_db::ExecutorCredentialKey::decode(&raw);
        if config.platform.executor_credential_key.is_none() {
            tracing::error!(
                "{} is set but does not decode to a 32-byte hex/base64 key; leaving it unset",
                ah_local_db::EXECUTOR_CREDENTIAL_KEY_ENV
            );
        }
    }

    // The remaining environment feeds the enterprise-SSO KEK and the
    // M15-G1 front-door layer (canonical origin + marketing root). They are only
    // consulted on the real-hosted boot branch; env values OVERRIDE any TOML
    // values so an operator can inject secrets without a config file. The KEK is
    // env-only (never read from TOML) and decoded with the shared helper so the
    // server and the access-point accept byte-identical key encodings.
    if let Some(raw) = ah_proc_contain::server_secrets::var("SSO_SECRETS_KEK")
        .ok()
        .filter(|s| !s.is_empty())
    {
        match ah_rest_server::config::decode_sso_kek(&raw) {
            Some(bytes) => {
                let kek_id = ah_proc_contain::server_secrets::var("SSO_SECRETS_KEK_ID")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "sso-kek-env-v1".to_string());
                config.platform.sso_secrets_kek = Some((bytes, kek_id));
            }
            None => {
                // Leave the KEK unset so `validate_security_config` fails closed
                // with a precise message rather than silently serving without one.
                tracing::error!(
                    "SSO_SECRETS_KEK is set but does not decode to a 32-byte hex/base64 key; \
                     leaving the hosted SSO KEK unset (boot will fail closed)"
                );
            }
        }
    }
    if let Some(origin) = std::env::var("AH_CANONICAL_ORIGIN").ok().filter(|s| !s.is_empty()) {
        config.platform.canonical_origin = Some(origin);
    }
    if let Some(raw) = std::env::var("AH_FRONT_DOOR_ORIGIN_HOSTS")
        .ok()
        .filter(|value| !value.is_empty())
    {
        config.platform.front_door_origin_hosts =
            ah_rest_server::config::parse_front_door_origin_hosts(&raw);
    }
    if let Some(root) = std::env::var("AH_MARKETING_ROOT").ok().filter(|s| !s.is_empty()) {
        config.platform.marketing_root = Some(root);
    }
    // The executor-enrollment environment overrides live on the config type
    // so `ah server start` reads them identically.
    config.platform.apply_executor_env_overrides();
    // The call engine's settings (`[voice.call]`), the same way.
    config.voice_call.apply_env_overrides();

    // Without a credential the API is served on loopback only, by the rule the
    // daemon applies (`ah_rest_server::auth::bind_policy`). Checked after every
    // source of a credential is in: the `--config` file, then the environment.
    ah_rest_server::auth::bind_policy::refuse_unauthenticated_non_loopback(
        "REST server",
        config.bind_addr.ip(),
        ah_rest_server::auth::listener_auth::rest_requests_must_authenticate(&config),
        "set AH_API_KEY or AH_JWT_SECRET, or [auth.api_keys] in the --config file (none counts \
         with [platform] local_identity_fixtures_enabled), or bind REST to 127.0.0.1/::1",
    )
    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;

    tracing::info!(
        bind_addr = %config.bind_addr,
        deployment_mode = ?config.deployment_mode,
        acp_enabled = config.acp.enabled,
        sandbox_enabled = config.execution.sandbox_enabled,
        "Server configuration loaded"
    );

    // Create and start server
    let server = Server::new(config).await?;
    server.run().await?;

    Ok(())
}
