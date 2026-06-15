// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials sync [--push|--pull|--status|--dry-run]` (milestone M4).
//!
//! Wires the [`ah_vault_sync_client`] sync protocol client into the existing
//! `ah credentials` group. It:
//!
//! 1. resolves the platform server the same way `ah login` does;
//! 2. loads the bearer token `ah login` stored in the
//!    [`SessionStore`](crate::login::session::SessionStore) for that server;
//! 3. opens the local [`ah_vault::Vault`] (unlocking it when a pull/verify needs
//!    plaintext), and runs the requested push/pull/status/dry-run pass.
//!
//! The vault stays a pure blind-relay client: it only moves opaque ciphertext
//! and decrypts locally under the unlocked UMK, so the platform never sees
//! plaintext.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use ah_credentials::CredentialsConfig;
use ah_vault::Vault;
use ah_vault_sync_client::{SyncDirection, SyncReport, VaultSyncClient, VaultSyncTransport};
use anyhow::{Context, Result};
use serde_json::json;
use std::io::Write;

use crate::config::ConfigResult;
use crate::login::session::SessionStore;

/// Parsed `ah credentials sync` arguments.
#[derive(Debug, Clone)]
pub struct SyncArgs {
    /// Upload local objects only.
    pub push: bool,
    /// Download remote objects only.
    pub pull: bool,
    /// Report versions without changing anything.
    pub status: bool,
    /// Preview the actions without changing anything.
    pub dry_run: bool,
    /// Platform server override.
    pub server: Option<String>,
    /// Vault passphrase (for pull/verify).
    pub passphrase: Option<String>,
    /// Emit JSON.
    pub json: bool,
}

impl SyncArgs {
    /// Map the direction flags to a [`SyncDirection`] (default: both).
    fn direction(&self) -> SyncDirection {
        if self.push {
            SyncDirection::Push
        } else if self.pull {
            SyncDirection::Pull
        } else {
            SyncDirection::Both
        }
    }
}

/// Execute `ah credentials sync`.
pub async fn run_sync_command(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    args: SyncArgs,
) -> Result<()> {
    let credentials_dir = credentials_config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;

    // The vault must exist locally (i.e. the user has logged in / enrolled).
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        anyhow::bail!(
            "no vault on this device (run `ah login` first); credential sync requires an enrolled vault"
        );
    }

    // Resolve the platform server + the bearer token stored by `ah login`.
    let server = crate::login::resolve_server(args.server.as_deref(), config)?;
    let session_path = SessionStore::path_in(&credentials_dir);
    let store = SessionStore::load(&session_path)?;
    let entry = store.get(&server).ok_or_else(|| {
        anyhow::anyhow!("no platform session for {server}; run `ah login --server {server}` first")
    })?;

    let transport = VaultSyncTransport::from_url(&server, entry.access_token.clone())
        .with_context(|| format!("invalid platform server url: {server}"))?;
    let client = VaultSyncClient::new(transport);

    // --status: read-only report against the current local/remote versions.
    if args.status {
        let report = client.dry_run(&vault, SyncDirection::Both).await?;
        return print_report(&report, &server, args.json, "status");
    }

    // --dry-run: preview the actions in the requested direction.
    if args.dry_run {
        let report = client.dry_run(&vault, args.direction()).await?;
        return print_report(&report, &server, args.json, "dry-run");
    }

    // A real sync that pulls needs an unlocked vault so installed objects can be
    // decrypted/verified. Unlock opportunistically; a push-only pass over
    // already-sealed objects does not require plaintext, so unlock failures there
    // are non-fatal.
    let direction = args.direction();
    let needs_plaintext = matches!(direction, SyncDirection::Pull | SyncDirection::Both);
    if needs_plaintext || args.passphrase.is_some() {
        match resolve_vault_passphrase(args.passphrase.clone()) {
            Ok(pass) => {
                vault.unlock(&pass).context("unlock vault for sync")?;
            }
            Err(e) if needs_plaintext => {
                return Err(e).context("a passphrase is required to pull + verify objects");
            }
            Err(_) => {}
        }
    }

    let report = client.sync_once(&mut vault, direction).await?;
    print_report(&report, &server, args.json, "sync")
}

/// Resolve the vault passphrase: explicit flag → `AH_VAULT_PASSPHRASE` → prompt.
fn resolve_vault_passphrase(provided: Option<String>) -> Result<String> {
    if let Some(p) = provided {
        return Ok(p);
    }
    if let Ok(v) = std::env::var("AH_VAULT_PASSPHRASE") {
        if !v.is_empty() {
            return Ok(v);
        }
    }
    eprint!("Vault passphrase: ");
    std::io::stderr().flush()?;
    let mut buf = String::new();
    std::io::stdin().read_line(&mut buf)?;
    let pass = buf.trim_end_matches(['\n', '\r']).to_string();
    if pass.is_empty() {
        anyhow::bail!("no vault passphrase provided");
    }
    Ok(pass)
}

/// Print a [`SyncReport`] as human text or JSON.
fn print_report(report: &SyncReport, server: &str, json: bool, action: &str) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": action,
                "server": server,
                "pushed": report.pushed,
                "pulled": report.pulled,
                "conflicts": report.conflicts,
                "unchanged": report.unchanged,
            }))?
        );
    } else {
        println!("{action} against {server}:");
        println!(
            "  pushed: {}  pulled: {}  conflicts: {}  unchanged: {}",
            report.pushed.len(),
            report.pulled.len(),
            report.conflicts.len(),
            report.unchanged.len()
        );
        if !report.conflicts.is_empty() {
            println!(
                "  conflicts resolved (last-writer-wins): {}",
                report.conflicts.join(", ")
            );
        }
    }
    Ok(())
}
