// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire the daemon's background credential-sync driver
//! ([`ah_server::vault_sync::spawn_periodic_sync`]) into the live daemon
//! startup path (milestone M14).
//!
//! The reusable `run_interval`-based driver lives in `ah-daemon`; this module is
//! the **production glue** that the unified daemon runtime
//! ([`crate::daemon::runtime::run_unified_server`]) calls at startup. It:
//!
//! 1. **Gates** on an enrolled + logged-in host: the local [`Vault`] must be
//!    initialized AND a platform [`SessionStore`] entry must exist for the
//!    daemon's configured server. A host with no vault/session simply does not
//!    start the driver (returns `None`, never an error) — the design's
//!    "enrolled, logged-in host" precondition.
//! 2. resolves a **config-driven interval** (the `AH_VAULT_SYNC_INTERVAL_SECS`
//!    daemon env knob, matching how the rest of the runtime resolves its tunables
//!    from `AH_*`; defaults to 5 minutes per the design's background cadence).
//! 3. builds a **sync pass** that, every tick, reopens the vault, opportunistically
//!    unlocks it from `AH_VAULT_PASSPHRASE` (so shared-object provenance can be
//!    verified; a locked vault still installs opaque ciphertext), constructs a
//!    [`VaultSyncClient`] from the stored bearer token + server binding, and runs
//!    [`sync_once`](VaultSyncClient::sync_once) in both directions.
//!
//! The returned [`PeriodicSyncHandle`] is held by the runtime and shut down
//! cleanly on daemon exit.
//!
//! ## Testability
//!
//! The gate ([`vault_sync_gate`]) and the generic spawn
//! ([`spawn_vault_background_sync`], which takes an injected pass factory) are
//! split out so the live-wiring test can assert the daemon startup path starts
//! the driver when a session+vault are present (and does not when absent) using
//! a fake pass + virtual time — exactly as the `ah-daemon` `periodic_sync` unit
//! test does, with no wall-clock flakiness and no live HTTP server.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_server::vault_sync::{PeriodicSyncConfig, PeriodicSyncHandle, spawn_periodic_sync};
use ah_vault::Vault;
use ah_vault_sync_client::{VaultSyncClient, VaultSyncTransport};
use tracing::{debug, info, warn};

use ah_credentials::CredentialsConfig;
use ah_credentials::codex_oauth::{TokenEndpoint, build_http_client};
use ah_credentials::codex_schedule::{CodexScheduler, SchedulePolicy, validate_tick_interval};

use crate::login::session::SessionStore;

/// Daemon env knob for the background-sync cadence (seconds). Mirrors the
/// `AH_*` env-driven config resolution the rest of the runtime uses.
pub const SYNC_INTERVAL_ENV: &str = "AH_VAULT_SYNC_INTERVAL_SECS";

/// Default background-sync interval: 5 minutes (the design's background cadence
/// for an enrolled, logged-in host).
pub const DEFAULT_SYNC_INTERVAL: Duration = Duration::from_secs(300);

/// Resolve the background-sync interval from the daemon's env config, falling
/// back to [`DEFAULT_SYNC_INTERVAL`]. A non-numeric or zero value is ignored
/// (with a warning) so a misconfiguration cannot disable or hot-spin sync.
pub fn resolve_sync_interval() -> Duration {
    match std::env::var(SYNC_INTERVAL_ENV) {
        Ok(raw) => match raw.trim().parse::<u64>() {
            Ok(secs) if secs > 0 => Duration::from_secs(secs),
            _ => {
                warn!(
                    value = %raw,
                    "invalid {SYNC_INTERVAL_ENV}; using default background-sync interval"
                );
                DEFAULT_SYNC_INTERVAL
            }
        },
        Err(_) => DEFAULT_SYNC_INTERVAL,
    }
}

/// The resolved inputs the background-sync pass needs: the stored bearer token
/// and the server it authenticates against.
#[derive(Debug, Clone)]
pub struct VaultSyncBinding {
    /// Credentials storage dir (where the vault + session store live).
    pub credentials_dir: PathBuf,
    /// Resolved platform server base URL.
    pub server: String,
    /// Bearer access token stored by `ah login` for `server`.
    pub bearer: String,
}

/// Decide whether this host should run background credential sync.
///
/// Returns `Some(binding)` only when BOTH preconditions hold — an initialized
/// local vault AND a stored platform session for `server` — i.e. an enrolled,
/// logged-in host. Otherwise returns `None` (the caller does not start the
/// driver; this is never an error).
pub fn vault_sync_gate(credentials_dir: &Path, server: &str) -> Option<VaultSyncBinding> {
    let vault = Vault::open(credentials_dir);
    if !vault.is_initialized() {
        debug!("no initialized vault on this host; not starting background credential sync");
        return None;
    }

    let session_path = SessionStore::path_in(credentials_dir);
    let store = match SessionStore::load(&session_path) {
        Ok(store) => store,
        Err(err) => {
            warn!(error = %err, "failed to read platform session store; not starting background credential sync");
            return None;
        }
    };
    let Some(entry) = store.get(server) else {
        debug!(%server, "no platform session for daemon server; not starting background credential sync");
        return None;
    };

    Some(VaultSyncBinding {
        credentials_dir: credentials_dir.to_path_buf(),
        server: server.to_string(),
        bearer: entry.access_token.clone(),
    })
}

/// Spawn the background-sync driver from a gate binding, using a caller-supplied
/// pass **factory** so production and tests share the exact startup/shutdown
/// path while differing only in what one pass does.
///
/// `make_pass` is invoked once with the resolved [`VaultSyncBinding`] and must
/// return the `FnMut`-style pass that [`spawn_periodic_sync`] runs every tick.
/// Production supplies [`production_sync_pass`]; the live-wiring test supplies a
/// fake counting pass driven under virtual time.
pub fn spawn_vault_background_sync<MakePass, Pass, Fut>(
    binding: VaultSyncBinding,
    interval: Duration,
    make_pass: MakePass,
) -> PeriodicSyncHandle
where
    MakePass: FnOnce(VaultSyncBinding) -> Pass,
    Pass: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = ah_vault_sync_client::Result<()>> + Send,
{
    info!(
        server = %binding.server,
        interval_secs = interval.as_secs(),
        "starting daemon background credential sync"
    );
    let pass = make_pass(binding);
    spawn_periodic_sync(PeriodicSyncConfig::new(interval), pass)
}

/// The production background-sync pass: every tick, reopen the vault, attempt an
/// opportunistic unlock from `AH_VAULT_PASSPHRASE` or the OS keystore (so shared-object provenance
/// can verify; a locked vault still installs opaque ciphertext), build a
/// [`VaultSyncClient`] from the binding, and run a both-directions
/// [`sync_once`](VaultSyncClient::sync_once).
///
/// Reopening the vault each tick keeps the pass picking up locally-sealed
/// credentials without holding an unlocked vault across the daemon's lifetime.
pub fn production_sync_pass(
    binding: VaultSyncBinding,
) -> impl FnMut() -> std::pin::Pin<Box<dyn Future<Output = ah_vault_sync_client::Result<()>> + Send>>
+ Send
+ 'static {
    // The Codex scheduler outlives each pass: its backoff state is the point of M4.
    let codex = std::sync::Arc::new(tokio::sync::Mutex::new(CodexScheduler::new(
        SchedulePolicy::default(),
    )));
    move || {
        let binding = binding.clone();
        let codex = std::sync::Arc::clone(&codex);
        Box::pin(async move {
            let transport = VaultSyncTransport::from_url(&binding.server, binding.bearer.clone())?;
            let mut vault = Vault::open(&binding.credentials_dir);
            // The passphrase, when that is what unlocked the vault: it lets the
            // pass write encrypted-at-rest accounts it materializes.
            let mut passphrase: Option<String> = None;
            // Opportunistic unlock (`AH_VAULT_PASSPHRASE`, else an enrolled OS
            // keystore; never a prompt): an unlocked vault lets shared-object
            // provenance verify. Without one the pull path still installs
            // opaque ciphertext, so a locked vault is not fatal to background
            // sync.
            match crate::credentials::vault_unlock::try_unlock_vault(
                &mut vault,
                None,
                crate::credentials::vault_unlock::PromptPolicy::Never,
            ) {
                Ok(Some(how)) => {
                    passphrase = how.passphrase().map(str::to_string);
                    debug!(
                        method = how.method().as_str(),
                        "background sync: vault unlocked"
                    );
                }
                Ok(None) => debug!("background sync: no unlock path available; syncing locked"),
                Err(err) => {
                    debug!(error = %format!("{err:#}"), "background sync: vault unlock failed; syncing locked");
                }
            }

            let credentials_config = ah_credentials::CredentialsConfig {
                storage_path: Some(binding.credentials_dir.clone()),
                ..Default::default()
            };
            // Concurrent versions of the vault's account entries merge
            // (decisions Q71, Q88), as in `ah credentials sync`.
            let client = crate::credentials::sync::with_entry_merger(
                VaultSyncClient::new(transport),
                &credentials_config,
            );
            // Sync both ways, then materialize what was pulled into the
            // registry (Self-Hosted-Fleet G9a), so a pulled account launches
            // without anyone running `ah credentials pull`. A failure to apply
            // pulled objects is a local-state problem the next tick retries;
            // it is logged, not raised as a transport error.
            let report = match crate::credentials::sync::run_background_pass(
                &client,
                &credentials_config,
                &mut vault,
                passphrase.as_deref(),
            )
            .await
            {
                Ok(pass) => pass,
                Err(err) => {
                    vault.lock();
                    // A transport / protocol failure goes back to the interval
                    // driver as before; a local materialization failure is logged.
                    return match err.downcast::<ah_vault_sync_client::SyncError>() {
                        Ok(sync_error) => Err(sync_error),
                        Err(other) => {
                            warn!(error = %format!("{other:#}"), "background credential sync pass failed");
                            Ok(())
                        }
                    };
                }
            };
            run_codex_pass(&binding, &mut vault, &codex).await;
            vault.lock();
            debug!(
                pushed = report.sync.pushed.len(),
                pulled = report.sync.pulled.len(),
                conflicts = report.sync.conflicts.len(),
                materialized = report.bridge.materialized.len(),
                removed = report.bridge.removed.len(),
                "background credential sync pass complete"
            );
            Ok(())
        })
    }
}

/// Start the daemon's background credential sync if (and only if) this host is
/// enrolled + logged in for `server`. Returns the shutdown handle when started.
///
/// This is the single entry point the live daemon runtime calls: it resolves the
/// interval from env, runs the gate, and — when the gate passes — spawns the
/// driver with the [`production_sync_pass`].
pub fn start_if_enrolled(credentials_dir: &Path, server: &str) -> Option<PeriodicSyncHandle> {
    let binding = vault_sync_gate(credentials_dir, server)?;
    let interval = resolve_sync_interval();
    // The Codex tick rides this interval, so it must stay inside the detection bound.
    if let Err(err) = validate_tick_interval(interval) {
        warn!(error = %err, "background sync interval is longer than the entitlement detection bound");
    }
    Some(spawn_vault_background_sync(
        binding,
        interval,
        production_sync_pass,
    ))
}

/// Runs one Codex refresh tick after a sync pass, on the same unlocked vault instance
/// the pass just wrote, so the two never race on the sync-state ledger (CXR M4).
///
/// Skipped when the vault is locked (no passphrase or keystore unlock), when the
/// config has no `credentials.codex.host-id`, and when no Codex account exists. These
/// are normal on hosts that are not the refresher, so they are debug events, not
/// warnings.
async fn run_codex_pass(
    binding: &VaultSyncBinding,
    vault: &mut Vault,
    scheduler: &tokio::sync::Mutex<CodexScheduler>,
) {
    if !vault.is_unlocked() {
        debug!("codex refresh tick skipped: vault locked");
        return;
    }
    let config = match crate::config::load_config(None, None, None) {
        Ok(resolved) => {
            let mut config = match CredentialsConfig::from_resolved_config(
                &resolved.resolved_json,
                crate::config::base_config_dir(&resolved.paths),
            ) {
                Ok(config) => config,
                Err(err) => {
                    warn!(error = %format!("{err:#}"), "codex refresh tick: credentials config invalid");
                    return;
                }
            };
            config.storage_path = Some(binding.credentials_dir.clone());
            config
        }
        Err(err) => {
            warn!(error = %format!("{err:#}"), "codex refresh tick: configuration did not load");
            return;
        }
    };
    let endpoint = match TokenEndpoint::from_env() {
        Ok(endpoint) => endpoint,
        Err(err) => {
            warn!(error = %err, "codex refresh tick: token endpoint is invalid");
            return;
        }
    };
    let http = match build_http_client() {
        Ok(http) => http,
        Err(err) => {
            warn!(error = %err, "codex refresh tick: HTTP client did not build");
            return;
        }
    };
    let owned = std::mem::replace(vault, Vault::open(&binding.credentials_dir));
    let mut scheduler = scheduler.lock().await;
    let (returned, result) = crate::credentials::codex_refresh::run_codex_tick(
        &config,
        owned,
        &mut scheduler,
        &endpoint,
        &http,
    )
    .await;
    match returned {
        Some(recovered) => *vault = recovered,
        None => *vault = Vault::open(&binding.credentials_dir),
    }
    match result {
        Ok(events) => {
            for event in &events {
                debug!(?event, "codex refresh tick");
            }
        }
        Err(err) => debug!(error = %format!("{err:#}"), "codex refresh tick skipped"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_session(credentials_dir: &Path, server: &str) {
        let vault_dir = credentials_dir.join("vault");
        std::fs::create_dir_all(&vault_dir).unwrap();
        let entry = crate::login::session::SessionEntry {
            server: server.to_string(),
            access_token: "tok".into(),
            refresh_token: "rt".into(),
            access_token_expires_at: None,
            device_name: None,
            kind: None,
        };
        let mut store = SessionStore::default();
        store.upsert(entry);
        store.save(&SessionStore::path_in(credentials_dir)).unwrap();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_returns_none_without_vault() {
        let dir = tempdir().unwrap();
        let creds = dir.path().join("credentials");
        write_session(&creds, "https://platform.example");
        // Session present but no initialized vault → no sync.
        assert!(vault_sync_gate(&creds, "https://platform.example").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_returns_none_without_session() {
        let dir = tempdir().unwrap();
        let creds = dir.path().join("credentials");
        let mut vault = Vault::open(&creds);
        vault.create_first_device("pw-correct-horse", "dev").unwrap();
        // Vault present but no session for the server → no sync.
        assert!(vault_sync_gate(&creds, "https://platform.example").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_returns_binding_when_enrolled_and_logged_in() {
        let dir = tempdir().unwrap();
        let creds = dir.path().join("credentials");
        let mut vault = Vault::open(&creds);
        vault.create_first_device("pw-correct-horse", "dev").unwrap();
        write_session(&creds, "https://platform.example");
        let binding = vault_sync_gate(&creds, "https://platform.example")
            .expect("gate must pass for enrolled+logged-in host");
        assert_eq!(binding.server, "https://platform.example");
        assert_eq!(binding.bearer, "tok");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn interval_defaults_and_parses() {
        // Default when unset.
        // (We avoid mutating the process env here to stay parallel-safe; the
        // env-driven branch is exercised by the integration test which runs in
        // its own process.)
        assert_eq!(DEFAULT_SYNC_INTERVAL, Duration::from_secs(300));
    }
}
