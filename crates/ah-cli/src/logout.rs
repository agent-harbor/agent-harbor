// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah logout` — revoke the local platform session and lock the vault (M2).
//!
//! Default behaviour (design §"`ah logout`"): revoke the local platform session
//! token and **lock** the vault — drop the cached unlock key. Synced ciphertext
//! stays on disk for offline use but cannot be decrypted until the next unlock.
//!
//! Flag status in M2:
//! - `--all` — best-effort remote sign-out. The platform does not yet expose a
//!   sign-out endpoint, so this attempts `POST /api/v1/auth/signout` and treats
//!   any failure as non-fatal (documented deviation).
//! - `--forget-device` — **scaffolded**. Full de-enrollment (dropping the
//!   device's wrapped UMK + public keys on the platform) is M3; here it is a
//!   clearly-marked stub that does not contact the platform.
//! - `--wipe` — deletes the local synced-ciphertext directory
//!   (`credentials/vault/objects/`) for this user.
//! - `--json` — machine-readable output.

use std::path::Path;

use anyhow::{Context, Result};
use clap::Args;

use crate::config::ConfigResult;
use crate::login::session::SessionStore;
use crate::login::{credentials_dir, resolve_server, unlock_marker_path};

#[derive(Debug, Clone, Args)]
pub struct LogoutArgs {
    /// Platform server to log out of (NAME or http(s) URL). Defaults to the
    /// resolved remote-server, as with `ah login`.
    #[arg(long = "server")]
    pub server: Option<String>,

    /// De-enroll this machine from the vault (SCAFFOLDED — full wiring is M3).
    #[arg(long = "forget-device")]
    pub forget_device: bool,

    /// Also delete the local synced ciphertext for this user.
    #[arg(long = "wipe")]
    pub wipe: bool,

    /// Best-effort remote sign-out of all the user's sessions.
    #[arg(long = "all")]
    pub all: bool,

    /// Emit machine-readable JSON instead of human text.
    #[arg(long = "json")]
    pub json: bool,
}

impl LogoutArgs {
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        // Server resolution is best-effort for logout: a user may want to log
        // out even with no server configured, so a resolution failure only
        // matters for --all.
        let server = resolve_server(self.server.as_deref(), config).ok();
        let credentials_dir = credentials_dir(config)?;
        let session_path = SessionStore::path_in(&credentials_dir);

        let mut store = SessionStore::load(&session_path)?;

        // 1) Best-effort remote sign-out (--all).
        let mut remote_signed_out = false;
        if self.all {
            if let Some(server) = server.as_deref() {
                let token = store.get(server).map(|entry| entry.refresh_token.clone());
                remote_signed_out = best_effort_remote_signout(server, token.as_deref()).await;
            }
        }

        // 2) Revoke the local session token(s).
        let removed = match server.as_deref() {
            Some(server) => store.remove(server).is_some(),
            // No specific server resolved: clear every stored session.
            None => {
                let was_empty = store.is_empty();
                store = SessionStore::default();
                !was_empty
            }
        };
        store.save(&session_path)?;

        // 3) Lock the vault: drop the in-memory unlock key (a fresh process
        //    holds none) and remove the on-disk "unlocked since login" marker
        //    so the vault is observably locked. The synced ciphertext remains.
        let locked = lock_vault(&credentials_dir)?;
        let vault_present = locked;

        // 4) --wipe: delete the local synced ciphertext objects.
        let mut wiped = false;
        if self.wipe {
            wiped = wipe_synced_ciphertext(&credentials_dir)?;
        }

        // 5) --forget-device: scaffolded stub (M3).
        if self.forget_device && !self.json {
            print_line(
                "--forget-device: device de-enrollment is deferred to M3; \
                 the local session was revoked but the platform was not notified.",
            );
        }

        if self.json {
            crate::rest_cli::print_json(&serde_json::json!({
                "status": "logged_out",
                "server": server,
                "session_removed": removed,
                "vault_present": vault_present,
                "vault_locked": locked,
                "remote_signed_out": remote_signed_out,
                "wiped": wiped,
                "forget_device_stub": self.forget_device,
            }))?;
        } else {
            print_line("Logged out: local session revoked.");
            if vault_present {
                print_line("Vault locked (synced ciphertext kept on disk for offline use).");
            }
            if self.all {
                if remote_signed_out {
                    print_line("Remote sessions signed out.");
                } else {
                    print_line(
                        "--all: remote sign-out is best-effort and was not confirmed by the platform.",
                    );
                }
            }
            if wiped {
                print_line("Local synced ciphertext wiped.");
            }
        }
        Ok(())
    }
}

/// Best-effort `POST /api/v1/auth/signout`. The platform does not implement
/// this endpoint yet (M2), so any error is swallowed and reported as
/// "not confirmed".
async fn best_effort_remote_signout(server: &str, refresh_token: Option<&str>) -> bool {
    let Ok(base) = url::Url::parse(server) else {
        return false;
    };
    let Ok(url) = base.join("/api/v1/auth/signout") else {
        return false;
    };
    let body = serde_json::json!({ "refreshToken": refresh_token });
    match reqwest::Client::new().post(url).json(&body).send().await {
        Ok(resp) => resp.status().is_success(),
        Err(_) => false,
    }
}

/// Lock the vault: drop the in-memory unlock key and remove the "unlocked since
/// login" marker. Returns whether a vault was present to lock.
///
/// We construct the M1 [`ah_vault::Vault`] and call its [`lock`](ah_vault::Vault::lock)
/// — the canonical session-lock entry point — for forward compatibility, even
/// though a fresh CLI process holds no cached session (so the in-memory lock is
/// a no-op here). The persistent, observable signal is the on-disk marker that
/// M5's real session keystore will subsume.
fn lock_vault(credentials_dir: &Path) -> Result<bool> {
    let mut vault = ah_vault::Vault::open(credentials_dir.to_path_buf());
    let vault_present = vault.is_initialized();
    vault.lock();

    let marker = unlock_marker_path(credentials_dir);
    if marker.exists() {
        std::fs::remove_file(&marker)
            .with_context(|| format!("remove unlock marker {}", marker.display()))?;
    }
    Ok(vault_present)
}

/// Delete the synced sealed-object directory (`credentials/vault/objects/`).
fn wipe_synced_ciphertext(credentials_dir: &Path) -> Result<bool> {
    let objects = credentials_dir.join("vault").join("objects");
    if objects.is_dir() {
        std::fs::remove_dir_all(&objects)
            .with_context(|| format!("wipe synced ciphertext {}", objects.display()))?;
        return Ok(true);
    }
    Ok(false)
}

fn print_line(line: &str) {
    #[allow(clippy::disallowed_methods)]
    {
        println!("{line}");
    }
}
