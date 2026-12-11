// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI entry point for the hermetic mock credential-provider server.
//!
//! Binds `127.0.0.1:<port>` (0 = ephemeral) and serves the scriptable login
//! pages + token-mint + reset endpoints. Initial toggles come from flags; the
//! `/api/config` endpoint flips them at runtime. On startup it prints one line
//! `AH_CRED_TEST_SERVER_LISTENING <addr>` so a harness can capture the port.

// The listening-address line is a stdout contract the Playwright harness parses
// to discover the ephemeral port; printing it is intentional.
#![allow(clippy::disallowed_methods)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_logging::{CliLogLevel, CliLoggingArgs};
use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "ah-cred-test-server",
    about = "Hermetic mock credential-provider server (Credential-Automation M0)"
)]
struct Cli {
    /// Port to bind (0 picks an ephemeral port).
    #[arg(long, env = "AH_CRED_TEST_SERVER_PORT", default_value_t = 0)]
    port: u16,

    /// Bind address (defaults to loopback — the server is hermetic).
    #[arg(long, default_value = "127.0.0.1")]
    host: IpAddr,

    /// Start with minted tokens already expired.
    #[arg(long)]
    expired: bool,

    /// Start requiring a TOTP second factor on password login.
    #[arg(long)]
    require_2fa: bool,

    /// Start in rotating-token (drift) mode.
    #[arg(long)]
    drift: bool,

    /// Start in failure mode (login + mint fail).
    #[arg(long)]
    failure: bool,

    /// Start with usage exhausted (mint returns 429 until reset).
    #[arg(long)]
    usage_exhausted: bool,

    /// Start as an attestation-enforcing relying party (rejects registering a
    /// non-attested software passkey).
    #[arg(long)]
    attestation_required: bool,

    /// Print the registry's `secret_ref` names of one tier (`soft`, `hard` or
    /// `all`), one per line, and exit without serving. The cred-live workflow
    /// uses this so a Tier-2a job decrypts ONLY the soft references. Prints
    /// names only; never reads a secret.
    #[arg(long, value_name = "TIER", value_parser = ["soft", "hard", "all"])]
    print_secret_refs: Option<String>,

    /// With `--print-secret-refs soft`: include rotating soft lineages
    /// (`*-consumer-lineage`), the `push --include-rotating` opt-in.
    #[arg(long)]
    include_rotating: bool,

    /// `--log-level`, `--log-format`, `--log-dir` and `--log-file`.
    #[command(flatten)]
    logging: CliLoggingArgs,
}

/// The reference names `--print-secret-refs` prints, in registry order.
fn secret_refs_for(tier: &str, include_rotating: bool) -> Vec<String> {
    use ah_cred_test_server::registry::{SecretTier, TestAccountsRegistry};
    let registry = TestAccountsRegistry::embedded();
    match tier {
        "soft" => registry.eligible_soft_secret_refs(include_rotating),
        "hard" => registry.secret_refs_of(SecretTier::Hard),
        _ => registry.all_secret_refs(),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    // Through ah_logging, so that every record passes its credential-scrubbing
    // writer (specs/Logging-Guidelines.md § "Implementation Requirements"):
    // this server is sent credentials, and a rejected request's body is logged
    // (axum's `axum::rejection` TRACE event). Records go to stderr; stdout
    // keeps only its contract lines (the listening address and the
    // `--print-secret-refs` names).
    let _logging_guard = cli.logging.clone().init_with_default_level(
        "ah-cred-test-server",
        false,
        CliLogLevel::Info,
    )?;
    if let Some(tier) = cli.print_secret_refs.as_deref() {
        for name in secret_refs_for(tier, cli.include_rotating) {
            println!("{name}");
        }
        return Ok(());
    }
    let config = ServerConfig {
        expired: cli.expired,
        require_2fa: cli.require_2fa,
        drift: cli.drift,
        failure: cli.failure,
        usage_exhausted: cli.usage_exhausted,
        attestation_required: cli.attestation_required,
    };

    let addr = SocketAddr::new(cli.host, cli.port);
    // Default host if someone passes 0.0.0.0 by mistake — keep it loopback-safe.
    let addr = if addr.ip().is_unspecified() {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), cli.port)
    } else {
        addr
    };

    let state = AppState::new(config);
    let (local, handle) = serve(addr, state).await?;

    // The one-line contract the harness parses to discover the port.
    println!("AH_CRED_TEST_SERVER_LISTENING {local}");
    tracing::info!(%local, "ah-cred-test-server listening");

    handle.await?;
    Ok(())
}
