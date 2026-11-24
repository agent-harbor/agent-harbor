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

    /// Remove the operator enrollment NAME and wipe its identity, leaving
    /// every sign-in as it is (Login-First-Onboarding M6). Plain `ah logout`
    /// removes only the automatic enrollment of the hub it signs out of.
    #[arg(
        long = "enrollment",
        value_name = "NAME",
        conflicts_with_all = ["server", "forget_device", "wipe", "all"]
    )]
    pub enrollment: Option<String>,

    // Where the enrollment registry and the enrollment-agent's control
    // socket live, for `--enrollment`.
    #[command(flatten)]
    pub location: crate::login::enrollment::EnrollmentLocationArgs,
}

impl LogoutArgs {
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        if let Some(name) = self.enrollment.as_deref() {
            return remove_operator_enrollment(name, &self.location, self.json, config).await;
        }

        // Server resolution is best-effort for logout: a user may want to log
        // out even with no server configured, so a resolution failure only
        // matters for --all.
        let server = resolve_server(self.server.as_deref(), config).ok();
        let credentials_dir = credentials_dir(config)?;
        let session_path = SessionStore::path_in(&credentials_dir);

        let store = SessionStore::load(&session_path)?;

        // 1) Best-effort remote sign-out (--all).
        let mut remote_signed_out = false;
        if self.all {
            if let Some(server) = server.as_deref() {
                let token = store.get(server).map(|entry| entry.refresh_token.clone());
                remote_signed_out = best_effort_remote_signout(server, token.as_deref()).await;
            }
        }

        // 1b) Hub-User-Login.md HUL-AREQ4: a user login is revoked on the hub
        //     before it is deleted here, so the hub stops accepting it too. A
        //     hub that cannot be told does not keep the user logged in here.
        let mut user_login_revoked = None;
        if let Some(server) = server.as_deref() {
            match crate::login::hub_user_login::revoke_own_login(server, &credentials_dir).await {
                Ok(revoked) => user_login_revoked = revoked,
                Err(error) => {
                    user_login_revoked = Some(false);
                    if !self.json {
                        print_line(&format!(
                            "warning: the hub was not told to end this host's user login ({error:#}); \
                             it is deleted here, and `ah login sessions revoke` ends it on the hub"
                        ));
                    }
                }
            }
        }

        // 2) Revoke the local session token(s).
        //    Re-read under the store lock, so a renewal or login that wrote the
        //    store since it was loaded above is neither undone nor resurrected.
        let removed = SessionStore::update(&session_path, |store| match server.as_deref() {
            Some(server) => {
                let user_login = store.remove_user_login(server).is_some();
                store.remove(server).is_some() || user_login
            }
            // No specific server resolved: clear every stored session.
            None => {
                let was_empty = store.is_empty();
                *store = SessionStore::default();
                !was_empty
            }
        })?;

        // 2b) Fleet Connect M2: tear down this server's automatic enrollment
        //     and wipe its identity material (Executor-Enrollment.md §2.4.4).
        //
        //     The registry half runs in-process, because it must happen whether
        //     or not a daemon is up: leaving a valid SVID on disk would let the
        //     next daemon start silently re-enroll a machine whose owner
        //     explicitly signed out. The daemon is then poked — but never
        //     spawned — so a running one drops the connection loop at once.
        //
        //     Operator rows are untouched here as everywhere else; an operator
        //     row on this host stays connected across a logout.
        let fleet = fleet_teardown(config, server.as_deref()).await;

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
                "user_login_revoked": user_login_revoked,
                "vault_present": vault_present,
                "vault_locked": locked,
                "remote_signed_out": remote_signed_out,
                "wiped": wiped,
                "forget_device_stub": self.forget_device,
                "fleet_enrollments_removed": fleet.removed,
                "declared_enrollments_kept": fleet.declared_kept,
            }))?;
        } else {
            print_line("Logged out: local session revoked.");
            if user_login_revoked == Some(true) {
                print_line("The hub ended this host's user login.");
            }
            for name in &fleet.removed {
                print_line(&format!(
                    "Removed this computer from the fleet of '{name}' and wiped its enrollment identity."
                ));
            }
            for url in &fleet.declared_kept {
                print_line(&declared_enrollment_note(url));
            }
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

/// What the fleet teardown half of `ah logout` did.
#[derive(Debug, Default)]
struct FleetTeardown {
    /// Names of the `auto` enrollments removed.
    removed: Vec<String>,
    /// Servers signed out of whose enrollment the configuration declares
    /// (Self-Hosted-Fleet.md §3.2.1): the declaration wins, so the daemon
    /// signs in again and the enrollment stays.
    declared_kept: Vec<String>,
}

/// What `ah logout` says about a declared enrollment, rather than letting the
/// daemon undo the logout silently (CLI/login.md § `ah logout`).
fn declared_enrollment_note(url: &str) -> String {
    format!(
        "Note: the configuration declares this computer's enrollment with {url} \
         (`enroll = true` in its [servers.<name>] entry). The declaration wins: this computer \
         stays enrolled, and the per-user daemon signs in again with the entry's API key at \
         its next pass. To sign out for good, remove `enroll = true` (or the entry) first."
    )
}

/// The declared servers among those `server` signed out of (every one, when no
/// server resolved and every session was cleared), from this process's
/// configuration and from what the daemon reported.
fn declared_among(declared: &[String], server: Option<&str>) -> Vec<String> {
    let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
    let mut kept: Vec<String> = declared
        .iter()
        .filter(|url| server.is_none_or(|server| same(url, server)))
        .cloned()
        .collect();
    kept.sort();
    kept.dedup_by(|a, b| same(a, b));
    kept
}

/// Remove this host's automatic enrollment for `server` (or for every signed-out
/// server, when none resolved) and poke a running daemon to drop the loop.
///
/// Never fails the logout. A user who asked to be signed out is signed out; a
/// fleet that could not be told is a diagnostic, not a veto.
async fn fleet_teardown(config: &ConfigResult, server: Option<&str>) -> FleetTeardown {
    let mut teardown = FleetTeardown::default();

    let ctx = match crate::fleet::FleetContext::for_host(config) {
        Ok(ctx) => ctx,
        Err(err) => {
            tracing::warn!(
                error = %format!("{err:#}"),
                "could not resolve the enrollment registry; this host's automatic enrollment was not torn down"
            );
            return teardown;
        }
    };

    // The session was already removed above, so a normal pass computes the
    // right desired set: this server's auto row is now an orphan and the pass
    // removes it and wipes its identity. Running the same code path the daemon
    // runs is what keeps `ah logout` and daemon start from disagreeing about
    // which rows should exist.
    match crate::fleet::reconcile_once(&ctx).await {
        Ok((summary, _registry)) => teardown.removed = summary.removed,
        Err(err) => {
            tracing::warn!(
                error = %format!("{err:#}"),
                "fleet reconciliation during logout failed; falling back to a direct removal"
            );
            // Fall back to the narrow removal when a full pass could not run,
            // so a broken session store cannot strand an enrollment.
            if let Some(server) = server {
                match crate::fleet::forget_auto_enrollment(&ctx, server) {
                    Ok(true) => {
                        if let Ok(name) = crate::enroll::derive_name_from_server(server) {
                            teardown.removed.push(name);
                        }
                    }
                    Ok(false) => {}
                    Err(err) => tracing::warn!(
                        error = %format!("{err:#}"),
                        "could not remove this host's automatic enrollment"
                    ),
                }
            }
        }
    }

    // The daemon's own pass is the one that signs a declared server in again;
    // its summary says which servers it treats as declared, which counts even
    // when this process's configuration does not carry the declaration (a
    // managed file named only in the daemon's environment).
    let daemon_summary =
        crate::fleet::poke_daemon_reconcile_best_effort(crate::fleet::DaemonSpawn::Never).await;
    let mut declared: Vec<String> =
        ctx.declared.entries.iter().map(|decl| decl.url.clone()).collect();
    if let Some(summary) = daemon_summary
        .as_deref()
        .and_then(|raw| serde_json::from_str::<crate::fleet::ReconcileSummary>(raw).ok())
    {
        declared.extend(summary.declared);
    }
    teardown.declared_kept = declared_among(&declared, server);
    teardown
}

/// Best-effort `POST /api/v1/auth/signout`. The platform does not implement
/// this endpoint yet (M2), so any error is swallowed and reported as
/// "not confirmed".
pub(crate) async fn best_effort_remote_signout(server: &str, refresh_token: Option<&str>) -> bool {
    let Ok(base) = url::Url::parse(server) else {
        return false;
    };
    let Ok(url) = base.join("/api/v1/auth/signout") else {
        return false;
    };
    let body = serde_json::json!({ "refreshToken": refresh_token });
    // Trusts the CA the server's catalog entry names (`ca_cert_file`).
    let Ok(client) = ah_rest_client::trust::client_builder(server).build() else {
        return false;
    };
    match client.post(url).json(&body).send().await {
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

/// `ah logout --enrollment <NAME>`: remove that operator enrollment and wipe
/// its identity (CLI/login.md § ah logout). No session is touched; an
/// automatic enrollment is refused, because signing out is what removes it.
async fn remove_operator_enrollment(
    name: &str,
    location: &crate::login::enrollment::EnrollmentLocationArgs,
    json: bool,
    config: &ConfigResult,
) -> Result<()> {
    let paths = location.resolve(config)?;
    crate::enroll::remove_enrollment(&paths, name).await?;
    if json {
        crate::rest_cli::print_json(&serde_json::json!({
            "status": "enrollment_removed",
            "enrollment": name,
            "identity_wiped": true,
        }))?;
    } else {
        print_line(&format!(
            "Removed the enrollment '{name}' and wiped its identity; signed-in sessions are unchanged."
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_among_matches_the_signed_out_server_or_every_one() {
        let declared = vec![
            "https://hub.example/".to_string(),
            "https://other.example".to_string(),
            "https://hub.example".to_string(),
        ];
        assert_eq!(
            declared_among(&declared, Some("https://hub.example")),
            vec!["https://hub.example".to_string()]
        );
        assert_eq!(declared_among(&declared, None).len(), 2);
        assert!(declared_among(&declared, Some("https://elsewhere.example")).is_empty());
    }

    #[test]
    fn the_note_says_the_declaration_wins_and_how_to_sign_out() {
        let note = declared_enrollment_note("https://hub.example");
        assert!(note.contains("The declaration wins"), "{note}");
        assert!(note.contains("enroll = true"), "{note}");
        assert!(note.contains("https://hub.example"), "{note}");
    }
}
