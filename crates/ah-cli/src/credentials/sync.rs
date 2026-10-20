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
//!    plaintext), and runs the requested push/pull/status/dry-run pass;
//! 4. bridges the credential registry: a push first seals registry accounts
//!    that have no up-to-date object, and a pull writes the pulled accounts back
//!    into the registry (see [`crate::credentials::vault_bridge`]).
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

use crate::config::ConfigResult;
use crate::credentials::vault_bridge;
use crate::credentials::vault_unlock;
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
    /// Also seal rotating OAuth credentials that were never opted into sync.
    pub include_rotating: bool,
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

    let (server, transport) = sync_transport(args.server.as_deref(), config, &credentials_dir)?;
    let client = VaultSyncClient::new(transport);

    // --status: read-only report against the current local/remote versions.
    if args.status {
        let report = client.dry_run(&vault, SyncDirection::Both).await?;
        return print_report(&report, None, &server, args.json, "status");
    }

    // --dry-run: preview the actions in the requested direction.
    if args.dry_run {
        let report = client.dry_run(&vault, args.direction()).await?;
        return print_report(&report, None, &server, args.json, "dry-run");
    }

    // A real sync needs an unlocked vault on both sides of the registry bridge:
    // a push first reconciles the credential registry into the vault (sealing
    // anything minted/refreshed since the last seal — that needs the UMK), and a
    // pull decrypts/verifies installed objects and materializes them back into
    // the registry. A pull cannot proceed without plaintext; a push can still
    // upload already-sealed objects, so there an unavailable passphrase only
    // skips the reconcile (with a warning) instead of failing.
    let direction = args.direction();
    let pulls = matches!(direction, SyncDirection::Pull | SyncDirection::Both);
    let pushes = matches!(direction, SyncDirection::Push | SyncDirection::Both);
    // Either path may unlock through the enrolled OS keystore; then there is no
    // passphrase in hand, and registry entries encrypted at rest are skipped
    // with a warning by the bridge (as when no passphrase is available).
    let unlocked = if pulls {
        Some(
            vault_unlock::unlock_vault(&mut vault, args.passphrase.clone())
                .context("the vault must be unlocked to pull + verify objects")?,
        )
    } else {
        vault_unlock::try_unlock_vault(
            &mut vault,
            args.passphrase.clone(),
            vault_unlock::PromptPolicy::IfTerminal,
        )
        .context("unlock vault for sync")?
    };
    let passphrase = unlocked.as_ref().and_then(|how| how.passphrase().map(str::to_string));

    let mut bridge = vault_bridge::BridgeReport::default();
    // Managed browser profiles this push could not seal. They are reported with
    // the rest of the bridge report, and make the command fail once the objects
    // that could be sealed have been uploaded.
    let mut skipped_profiles: Vec<String> = Vec::new();
    if pushes {
        if vault.is_unlocked() {
            bridge = vault_bridge::reconcile_registry_into_vault(
                &mut vault,
                credentials_config,
                passphrase.as_deref(),
                args.include_rotating,
            )
            .await
            .context("seal registry credentials into the vault before pushing")?;
            let bp_report = agent_browser_profiles::resolve_base_dir()
                .map_err(|e| {
                    format!("browser profiles: cannot resolve the profiles directory: {e}")
                })
                .and_then(|profiles_dir| {
                    vault_bridge::reconcile_browser_profiles_into_vault(&mut vault, &profiles_dir)
                        .map_err(|e| format!("browser profiles: {e:#}"))
                });
            match bp_report {
                Ok(bp_report) => {
                    skipped_profiles.extend(bp_report.skipped.iter().cloned());
                    bridge.merge(bp_report);
                }
                Err(reason) => {
                    skipped_profiles.push(reason.clone());
                    bridge.skipped.push(reason);
                }
            }
        } else {
            bridge.warnings.push(
                "vault is locked, so credentials added or refreshed since they were last sealed \
                 were not sealed; pass --passphrase or set AH_VAULT_PASSPHRASE to include them"
                    .to_string(),
            );
        }
    }

    // What every personal agent-login object decrypted to before this pass —
    // lets materialization tell an untouched local entry from a locally changed
    // one. Taken after the reconcile, so the snapshot is the state being synced.
    let previous = if pulls && vault.is_unlocked() {
        vault_bridge::snapshot_registry_objects(&mut vault)?
    } else {
        Default::default()
    };

    let report = client.sync_once(&mut vault, direction).await?;

    if pulls && vault.is_unlocked() {
        let mut to_materialize = report.pulled.clone();
        // An unchanged browser-profile object is materialized again only when
        // its profile is missing on this device; an existing local profile may
        // hold newer cookies than the vault copy.
        if let Ok(profiles_dir) = agent_browser_profiles::resolve_base_dir() {
            for id in &report.unchanged {
                if vault_bridge::browser_profile_missing_locally(&mut vault, &profiles_dir, id) {
                    to_materialize.push(id.clone());
                }
            }
        }
        let materialized = vault_bridge::materialize_into_registry(
            &mut vault,
            credentials_config,
            &to_materialize,
            &previous,
            passphrase.as_deref(),
        )
        .await
        .context("materialize pulled credentials into the registry")?;
        bridge.materialized = materialized.materialized;
        bridge.kept_local = materialized.kept_local;
        bridge.skipped.extend(materialized.skipped);
        bridge.warnings.extend(materialized.warnings);
        bridge.unchanged.extend(materialized.unchanged);
    }
    vault.lock();

    print_report(&report, Some(&bridge), &server, args.json, "sync")?;
    ensure_no_skipped_profiles(&skipped_profiles)
}

/// Fail a push that left managed browser profiles behind, naming each one and
/// its reason. The report has already been printed, and the profiles that could
/// be sealed were uploaded; the non-zero exit tells scripts that the vault does
/// not hold every profile on this device.
fn ensure_no_skipped_profiles(skipped_profiles: &[String]) -> Result<()> {
    if skipped_profiles.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "{} browser profile(s) were not pushed:\n  {}",
        skipped_profiles.len(),
        skipped_profiles.join("\n  ")
    )
}

/// Resolve the vault relay to talk to and authenticate a transport for it,
/// returning `(base_url, transport)`.
///
/// A `[servers.<name>]` catalog entry wins: an OSS `api_key` entry
/// authenticates with `Authorization: ApiKey <key>` (no `ah login` session
/// needed); otherwise fall back to the platform JWT that `ah login` stored in
/// the SessionStore under `credentials_dir`. Shared by `ah credentials sync`
/// and the backfill's stale-session check
/// ([`crate::chat_history_staleness`]).
pub(crate) fn sync_transport(
    server_arg: Option<&str>,
    config: &ConfigResult,
    credentials_dir: &std::path::Path,
) -> Result<(String, VaultSyncTransport)> {
    let (server, api_key) = resolve_sync_target(server_arg, config)?;
    let transport = match &api_key {
        Some(key) => VaultSyncTransport::from_url_api_key(&server, key.clone())
            .with_context(|| format!("invalid server url: {server}"))?,
        None => {
            let session_path = SessionStore::path_in(credentials_dir);
            let store = SessionStore::load(&session_path)?;
            let entry = store.get(&server).ok_or_else(|| {
                anyhow::anyhow!(
                    "no session for {server}; run `ah login --server {server}` first, or \
                     register an OSS server with `ah servers add <name> <url> --api-key <key>`"
                )
            })?;
            VaultSyncTransport::from_url(&server, entry.access_token.clone())
                .with_context(|| format!("invalid platform server url: {server}"))?
        }
    };
    Ok((server, transport))
}

/// Resolve the sync target to `(base_url, api_key)`.
///
/// A `[servers.<name>]` catalog entry (written by `ah servers add`) takes
/// precedence: an `api_key` entry returns its key (from `api_key_file` when set,
/// else the inline `api_key`) so the transport uses the OSS
/// `Authorization: ApiKey <key>` scheme; an `oauth2`/`header` entry returns its
/// URL with no key (the SessionStore JWT path). A raw URL or an unknown name
/// falls through to [`crate::login::resolve_server`].
pub(crate) fn resolve_sync_target(
    server_arg: Option<&str>,
    config: &ConfigResult,
) -> Result<(String, Option<String>)> {
    let catalog = crate::server_catalog::load_user_catalog(&config.paths.user).unwrap_or_default();
    if let Some(name) = server_arg {
        if let Some(entry) = catalog.get(name) {
            // `api_key_file` (preferred) then inline `api_key`; other modes
            // resolve to no key without touching any file.
            let api_key = entry
                .resolve_api_key()
                .map_err(|err| anyhow::anyhow!("server '{name}': {err}"))?;
            return Ok((entry.url.clone(), api_key));
        }
        if let Some((catalog_name, entry)) = catalog
            .iter()
            .find(|(_, entry)| entry.url.trim_end_matches('/') == name.trim_end_matches('/'))
        {
            let api_key = entry
                .resolve_api_key()
                .map_err(|err| anyhow::anyhow!("server '{catalog_name}': {err}"))?;
            return Ok((entry.url.clone(), api_key));
        }
    }
    let url = crate::login::resolve_server(server_arg, config)?;
    if let Some((catalog_name, entry)) = catalog
        .iter()
        .find(|(_, entry)| entry.url.trim_end_matches('/') == url.trim_end_matches('/'))
    {
        let api_key = entry
            .resolve_api_key()
            .map_err(|err| anyhow::anyhow!("server '{catalog_name}': {err}"))?;
        return Ok((entry.url.clone(), api_key));
    }
    Ok((url, None))
}

/// Print a [`SyncReport`] (plus the registry-bridge summary, when a real sync
/// ran) as human text or JSON.
fn print_report(
    report: &SyncReport,
    bridge: Option<&vault_bridge::BridgeReport>,
    server: &str,
    json: bool,
    action: &str,
) -> Result<()> {
    if json {
        let mut value = json!({
            "action": action,
            "server": server,
            "pushed": report.pushed,
            "pulled": report.pulled,
            "conflicts": report.conflicts,
            "unchanged": report.unchanged,
        });
        if let Some(bridge) = bridge {
            value["registry"] = serde_json::to_value(bridge)?;
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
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
        if let Some(bridge) = bridge {
            for (label, items) in [
                ("sealed from registry", &bridge.sealed),
                ("added to registry", &bridge.materialized),
                ("kept newer local entry", &bridge.kept_local),
            ] {
                if !items.is_empty() {
                    println!("  {label}: {}", items.join(", "));
                }
            }
            for skipped in &bridge.skipped {
                eprintln!("  skipped {skipped}");
            }
            for warning in &bridge.warnings {
                eprintln!("  warning: {warning}");
            }
        }
    }
    Ok(())
}
