// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dedicated binary that wires the REST server to the mock TaskManager backend

use ah_domain_types::LogLevel;
use ah_logging::{Level, LogFormat, init};
use ah_rest_server::{
    Server, ServerConfig,
    config::RateLimitConfig,
    mock_dependencies::{MockServerDependencies, ScenarioPlaybackOptions},
};
use ah_scenario_format::SymbolTable;
use clap::Parser;
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(author, version, about = "Agent Harbor REST server (mock backend)")]
struct Args {
    /// Bind address for the server, loopback only
    #[arg(short, long, default_value = "127.0.0.1:38180")]
    bind: SocketAddr,

    /// Enable CORS for development
    #[arg(long)]
    cors: bool,

    /// Enable serving WebUI static assets (from embedded assets or AH_WEBUI_DIR)
    #[arg(long)]
    webui: bool,

    /// Log level
    #[arg(short, long, default_value = "info")]
    log_level: LogLevel,

    /// Scenario files or directories to load (repeat for multiple). If omitted,
    /// the server will try to load ./tests/scenarios/webui when present.
    #[arg(long = "scenario", value_name = "PATH", action = clap::ArgAction::Append)]
    scenarios: Vec<PathBuf>,

    /// Playback speed multiplier (e.g. 0.2 for 5× faster, 2.0 for slower)
    #[arg(long = "scenario-speed", default_value_t = 1.0)]
    scenario_speed: f64,

    /// Seconds to keep connections open after a scenario timeline completes (helps tests capture trailing events)
    #[arg(long = "scenario-linger-secs")]
    scenario_linger_secs: Option<f64>,

    /// Symbols for scenario rule evaluation (KEY=VAL). Repeatable.
    #[arg(long = "scenario-define", value_name = "KEY=VAL", action = clap::ArgAction::Append)]
    scenario_defines: Vec<String>,

    /// Disable automatic scenario discovery from ./tests/scenarios/webui.
    ///
    /// Explicit --scenario arguments and AH_SCENARIO_DIR still take precedence.
    /// This is useful for callers that need the mock-control session store.
    #[arg(long)]
    no_default_scenarios: bool,

    /// Relay the account limits reads to the hub a JSON file names
    /// (`{"name", "url", "api_key", "hub_timeout_ms"}`), re-read on every
    /// read; no hub while the file does not exist (Account-Limits-Dashboard
    /// AL41, `mock_account_limits::file_hub_relay_setup`).
    #[arg(long, value_name = "PATH")]
    account_limits_hub_config: Option<PathBuf>,

    /// Require REST credentials: the named per-client API keys of a JSON file
    /// (`{"<name>": "<key>"}`), as a hub's catalog keys. A file, so no key is
    /// on the command line (AL41: a mock that stands in for the hub).
    #[arg(long, value_name = "PATH")]
    named_api_keys_file: Option<PathBuf>,
}

/// The named API keys of `path` (`--named-api-keys-file`).
fn named_api_keys(path: &std::path::Path) -> anyhow::Result<ah_rest_server::auth::NamedApiKeys> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| anyhow::anyhow!("read {}: {error}", path.display()))?;
    // The parser's error could quote a key: report the file only.
    let keys: std::collections::BTreeMap<String, String> = serde_json::from_str(&text)
        .map_err(|_| anyhow::anyhow!("{} is not a JSON object of names to keys", path.display()))?;
    ah_rest_server::auth::NamedApiKeys::new(keys)
        .map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))
}

/// Drive the server future from a thread whose stack we size ourselves.
///
/// `#[tokio::main]` expands to `block_on` on the MAIN thread, so the whole
/// server future's state machine lives on the main thread's stack. Windows
/// gives that thread 1 MiB (the PE header default), against 8 MiB on a typical
/// Linux, and the composed `MockServerDependencies` -> `Server::with_state` ->
/// `run` future exceeds it: the binary died with
///
///     thread 'main' (55232) has overflowed its stack
///
/// before it could announce its port, which failed every WebUI Playwright E2E
/// run with "mock server did not announce its port" -- a message that points at
/// the harness rather than at the crash.
///
/// The production `ah` binary hit the same wall from the other direction (an
/// 8 MiB main thread on macOS, not 1 MiB on Windows), so the thread and its
/// size now come from one place: `ah_core::async_entrypoint`, which also
/// carries the measurement the size is derived from.
fn main() -> anyhow::Result<()> {
    ah_core::async_entrypoint::run_on_entrypoint_stack("mock-server-main", run_server)
        .map_err(|error| anyhow::anyhow!("spawn mock server thread: {error}"))?
}

fn run_server() -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| anyhow::anyhow!("build tokio runtime: {error}"))?
        .block_on(serve())
}

async fn serve() -> anyhow::Result<()> {
    let args = Args::parse();

    // Initialize logging
    let default_level: Level = args.log_level.into();
    init("ah-rest-server-mock", default_level, LogFormat::Plaintext)?;

    tracing::info!("Starting Agent Harbor REST API mock server");

    // A credential registry of its own, empty until a spec seeds accounts
    // through `/__mock__/account-limits` (Account-Limits-Dashboard AL7): the
    // Credentials page and the dashboard then list the seeded accounts, as a
    // daemon lists its registry's. It lives as long as the server, and is
    // removed when the server returns.
    let registry_dir = tempfile::Builder::new()
        .prefix("ah-mock-credentials-")
        .tempdir()
        .map_err(|error| anyhow::anyhow!("create the mock credential registry: {error}"))?;
    let credential_registry = ah_credentials::CredentialsConfig {
        storage_path: Some(registry_dir.path().join("credentials")),
        ..ah_credentials::CredentialsConfig::default()
    };

    let config = ServerConfig {
        credential_registry: Some(credential_registry),
        bind_addr: args.bind,
        enable_cors: args.cors,
        enable_webui: args.webui,
        // Disable rate limiting for the mock server - tests run many parallel requests
        rate_limit: RateLimitConfig {
            requests_per_minute: 100_000,
            burst_size: 10_000,
            ..RateLimitConfig::default()
        },
        account_limits_hub: args
            .account_limits_hub_config
            .clone()
            .map(ah_rest_server::mock_account_limits::file_hub_relay_setup),
        named_api_keys: args.named_api_keys_file.as_deref().map(named_api_keys).transpose()?,
        ..Default::default()
    };

    // The mock server is served on loopback only, by the rule every listener
    // applies (`ah_rest_server::auth::bind_policy`). `--named-api-keys-file` is
    // no credential to it: the `/__mock__/*` test controls ask for none.
    // Checked before anything listens.
    ah_rest_server::auth::bind_policy::refuse_unauthenticated_non_loopback(
        "mock server",
        config.bind_addr.ip(),
        false,
        "bind it to 127.0.0.1/::1",
    )?;

    let mut playback = ScenarioPlaybackOptions {
        speed_multiplier: args.scenario_speed.max(0.01),
        ..Default::default()
    };
    playback.linger_after_timeline_secs = args.scenario_linger_secs;
    if !args.scenario_defines.is_empty() {
        playback.symbols = Some(SymbolTable::from_kv_pairs(&args.scenario_defines));
    }
    if !args.scenarios.is_empty() {
        playback.scenario_files = args.scenarios.clone();
    } else if let Ok(env_path) = std::env::var("AH_SCENARIO_DIR") {
        playback.scenario_files.push(PathBuf::from(env_path));
    } else if !args.no_default_scenarios {
        if let Ok(cwd) = std::env::current_dir() {
            let default_dir = cwd.join("tests/scenarios/webui");
            if default_dir.exists() {
                playback.scenario_files.push(default_dir);
            }
        }
    }

    let deps = MockServerDependencies::with_options(config.clone(), playback).await?;
    let server = Server::with_state(config, deps.into_state()).await?;
    server.run().await?;

    Ok(())
}
