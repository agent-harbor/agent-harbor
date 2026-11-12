// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI commands for executor management.
//!
//! This module implements the `ah executor` subcommand group, providing commands
//! to provision and manage remote executor machines. The primary subcommand is
//! `ah executor provision`, which installs Agent Harbor on a remote machine via
//! SSH or WinRM and optionally enrolls it as an executor.
//!
//! ## Example usage
//!
//! ```sh
//! # Provision a Linux machine via SSH
//! ah executor provision --host user@192.168.1.100
//!
//! # Provision with a custom SSH port and identity file
//! ah executor provision --host user@server.example.com --port 2222 --identity-file ~/.ssh/id_ed25519
//!
//! # Provision a Windows machine via WinRM
//! ah executor provision --host admin@windows-host --winrm
//!
//! # Provision and set up ZFS snapshot support
//! ah executor provision --host user@host --setup-zfs
//!
//! # Provision and immediately enroll as an executor
//! ah executor provision --host user@host --enroll --access-point https://ap.example.com
//! ```

pub mod discovery;
pub mod mint_token;
pub mod provision;

use crate::agent;
use crate::enroll::{control_protocol, paths::EnrollmentPaths};
use ah_enroll_config::{
    EnrollmentEntry, EnrollmentRegistry, EnrollmentSource, EnrollmentState, IdentityProviderKind,
};
use clap::{Args, Subcommand};

/// Executor management commands.
///
/// Provides subcommands for provisioning remote machines with Agent Harbor
/// and enrolling them as executors in an access point cluster.
#[derive(Debug, Clone, Args)]
pub struct ExecutorArgs {
    #[command(subcommand)]
    pub command: ExecutorCommands,
}

/// Available executor subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum ExecutorCommands {
    /// List the executors this caller may discover, with their capabilities
    ///
    /// An empty fleet and a fleet you are not entitled to see are different
    /// answers with opposite remedies, and this command says which one it is.
    List(discovery::ExecutorListArgs),
    /// Show one executor's capabilities and whether you may use it
    Show(discovery::ExecutorShowArgs),
    /// Mint a single-use executor bootstrap token for a catalog server
    ///
    /// Wraps `POST /api/v1/executors/bootstrap-token` against a
    /// `[servers.<name>]` entry and prints the token + fleet URL to feed into
    /// `ah login --bootstrap-token --fleet-url` (Executor-Enrollment.md
    /// §2.3).
    #[command(name = "mint-token")]
    MintToken(mint_token::MintTokenArgs),
    /// Provision a remote machine with Agent Harbor
    Provision(provision::ProvisionArgs),
    /// Enroll this machine as an executor with an Agent Harbor server
    ///
    /// Establishes a persistent QUIC connection to the server and
    /// maintains it to receive and execute RPC commands.
    Enroll(Box<agent::enroll::EnrollArgs>),
}

impl ExecutorArgs {
    /// Dispatch to the appropriate executor subcommand.
    ///
    /// This is the production entry point called from `main.rs`.
    pub async fn run(self, config: &crate::config::ConfigResult, json: bool) -> anyhow::Result<()> {
        match self.command {
            ExecutorCommands::List(args) => args.run(&config.config, json).await,
            ExecutorCommands::Show(args) => args.run(&config.config, json).await,
            ExecutorCommands::MintToken(args) => args.run(config, json).await,
            ExecutorCommands::Provision(args) => args.run().await,
            ExecutorCommands::Enroll(args) => run_deprecated_enroll(*args).await,
        }
    }
}

/// Deprecated alias for the unattended `ah login --bootstrap-token-file`.
/// Prints a migration note to stderr and forwards the side-effect (write to enrollments.toml +
/// signal the daemon to reload). The original long-running QUIC client
/// behaviour from `ah agent enroll` is intentionally NOT triggered — M9
/// promotes that responsibility to `ah server enrollment-agent`.
async fn run_deprecated_enroll(args: agent::enroll::EnrollArgs) -> anyhow::Result<()> {
    // Deprecation warning to a human at the terminal; no structured
    // tracing subscriber is configured at this point in the CLI lifecycle.
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!(
            "warning: `ah executor enroll` is deprecated; use `ah login --server <URL> --bootstrap-token-file <PATH>` instead.\n\
             (forwarding equivalent install side effect)"
        );
    }

    // Derive name from --name or URL host (same logic as the unattended
    // `ah login`).
    let name = match args.name.as_deref() {
        Some(n) if !n.is_empty() => n.to_string(),
        _ => {
            let parsed = url::Url::parse(&args.remote_server).map_err(|e| {
                anyhow::anyhow!(
                    "--remote-server is not a valid URL: {} ({e})",
                    args.remote_server
                )
            })?;
            parsed
                .host_str()
                .ok_or_else(|| {
                    anyhow::anyhow!("--remote-server has no host: {}", args.remote_server)
                })?
                .to_string()
        }
    };

    let identity_provider = match args.identity {
        agent::enroll::IdentityProvider::Spiffe => IdentityProviderKind::Spiffe,
        agent::enroll::IdentityProvider::Files => IdentityProviderKind::Files,
        agent::enroll::IdentityProvider::Vault => IdentityProviderKind::Vault,
        agent::enroll::IdentityProvider::Exec => IdentityProviderKind::Exec,
    };

    // Write into the same registry the unattended `ah login` and the per-user
    // daemon's fleet reconciler resolve, including when an operator relocated
    // it with `[enrollment] state-dir`. Loading the merged configuration is
    // best-effort here: a deprecated alias must not start failing on a config
    // error it never read before.
    let resolved_json = match crate::config::load_config(None, None, None) {
        Ok(config) => config.resolved_json,
        Err(err) => {
            tracing::warn!(
                component = "ah-executor-enroll",
                error = %format!("{err:#}"),
                "could not load the merged configuration; using the default enrollment state dir"
            );
            serde_json::Value::Null
        }
    };
    let paths = EnrollmentPaths::resolve_for_host(&resolved_json, None, None)?;
    let mut registry = EnrollmentRegistry::load_or_default(&paths.registry_path())?;
    registry.upsert(EnrollmentEntry {
        name: name.clone(),
        remote_server: args.remote_server.clone(),
        fleet_url: None,
        identity_provider,
        identity_spiffe_socket: args.spiffe_socket.clone(),
        identity_cert: args.cert_file.clone(),
        identity_key: args.key_file.clone(),
        identity_vault_addr: args.vault_addr.clone(),
        identity_vault_mount: None,
        identity_vault_role: args.vault_pki_role.clone(),
        identity_vault_token: None,
        identity_exec_command: args.exec_command.clone(),
        bootstrap_source: None,
        state: EnrollmentState::Active,
        // Executor-Enrollment.md §2.4.4: `ah executor enroll` is an explicit
        // human act, so the row it writes is operator-owned and the daemon's
        // reconciliation must never touch it.
        source: EnrollmentSource::Operator,
        last_error: None,
        operations_config: None,
    });
    registry.save_atomic(&paths.registry_path())?;

    let _ = control_protocol::send_request(
        &paths.control_socket,
        &control_protocol::ControlRequest::Reload,
    )
    .await;

    Ok(())
}
