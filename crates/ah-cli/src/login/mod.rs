// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah login` — authenticate to the Agent Harbor platform (M2).
//!
//! Implements the CLI half of milestone M2 (the platform device-grant
//! endpoints are M2 Pass A). `ah login`:
//!
//! 1. Authenticates to the platform, obtaining a JWT access + refresh token
//!    pair. Two acquisition modes (design §"`ah login`"):
//!    - **Device flow (default)** — headless / SSH safe (RFC 8628). See
//!      [`device_flow`].
//!    - **`--browser`** — Authorization-Code + PKCE (RFC 7636) loopback
//!      (milestone M13). Opens the platform sign-in page, receives the
//!      authorization code on an ephemeral loopback listener, and exchanges it
//!      (with the PKCE verifier) for the token pair. See [`browser_flow`].
//!      Auto-selected when a browser + TTY are present; otherwise (or on any
//!      failure) the CLI falls back to the device flow.
//! 2. Persists the token pair via [`session::SessionStore`] (mode 0600), keyed
//!    by the resolved `--server`. Re-running refreshes in place (idempotent).
//! 3. With `--no-sync` (the only sync behaviour available in M2) stops after
//!    authentication; vault enrollment + sync land in M3/M4.
//!
//! Headless passphrase plumbing (`--passphrase-file`, `AH_VAULT_PASSPHRASE`) is
//! accepted and threaded through for the M3 vault unlock; M2 stores no secret
//! from it.

pub mod browser_flow;
pub mod device_flow;
pub mod pkce;
pub mod session;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};

use crate::config::ConfigResult;
use crate::login::session::{SessionEntry, SessionStore};

/// Vault unlock backend selection (design §"Decryption Configuration"). M2
/// parses and persists nothing crypto-related; the value is threaded to M3/M5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
#[value(rename_all = "kebab-case")]
pub enum UnlockMethod {
    /// Pick the strongest available backend (recommended).
    #[default]
    Auto,
    Password,
    OsKeychain,
    Tpm,
    Passkey,
}

#[derive(Debug, Clone, Args)]
pub struct LoginArgs {
    /// Platform server, as a NAME from config or a raw http(s) URL. Resolved
    /// through the standard remote-server precedence (flag → config →
    /// `AH_REMOTE_SERVER`/`AH_REST_BASE_URL`).
    #[arg(long = "server")]
    pub server: Option<String>,

    /// Human-readable name advertised to the platform for this device.
    /// Defaults to this host's hostname (Executor-Enrollment.md §2.4.3). It is
    /// display metadata only — the fleet identity is the derived `device_id`,
    /// never this label.
    #[arg(long = "device-name")]
    pub device_name: Option<String>,

    /// Vault unlock backend (threaded to M3/M5; no-op in M2).
    #[arg(long = "unlock", value_enum, default_value_t = UnlockMethod::Auto)]
    pub unlock: UnlockMethod,

    /// Authenticate only; do not enroll the device or sync the vault.
    #[arg(long = "no-sync")]
    pub no_sync: bool,

    /// Prefer the local-browser Authorization-Code + PKCE flow. Falls back to
    /// device flow when no browser/TTY is present or the platform endpoint is
    /// unavailable.
    #[arg(long = "browser")]
    pub browser: bool,

    /// Force the device-authorization grant even when a browser is available.
    #[arg(long = "device-code", conflicts_with = "browser")]
    pub device_code: bool,

    /// Read the vault passphrase from this file (headless; threaded to M3).
    #[arg(long = "passphrase-file")]
    pub passphrase_file: Option<PathBuf>,

    /// Emit machine-readable JSON instead of human text.
    #[arg(long = "json")]
    pub json: bool,
}

impl LoginArgs {
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        let server = resolve_server(self.server.as_deref(), config)?;
        let credentials_dir = credentials_dir(config)?;

        // Executor-Enrollment.md §2.4.3: the human-facing device name defaults
        // to the hostname. Resolve it once here so the value the platform is
        // told and the value persisted in `session.json` can never disagree.
        let device_name = self.resolved_device_name();

        // Headless passphrase plumbing: accept the value so M3 vault unlock can
        // consume it, but store nothing secret in M2.
        let _passphrase = read_passphrase_opt(self.passphrase_file.as_deref())?;

        // Mode selection (design §"`ah login`"): the local-browser
        // Authorization-Code + PKCE flow is used when a browser is usable AND
        // stdin is a TTY, and it is *auto-selected* in that case unless
        // `--device-code` pins the device grant. `--browser` makes the
        // preference explicit (and surfaces a notice if it can't be honoured).
        let stdin_tty = std::io::stdin().is_terminal();
        let browser_usable = pkce::browser_mode_usable(stdin_tty);
        let prefer_browser = !self.device_code && (self.browser || browser_usable);
        let use_browser = prefer_browser && browser_usable;
        if self.browser && !use_browser && !self.device_code && !self.json {
            print_line(
                "--browser requested but no usable browser/TTY detected; using device flow.",
            );
        }

        let session_path = SessionStore::path_in(&credentials_dir);
        let mut store = SessionStore::load(&session_path)?;

        // Idempotent re-login (design §"`ah login` is idempotent: re-running on
        // an already-enrolled device refreshes the platform token"). If we
        // already hold a session for this server, exchange its refresh token for
        // a fresh pair instead of re-prompting the human through the full device
        // grant. On any refresh failure (revoked/expired refresh token) we fall
        // back to a fresh device-flow login.
        let now = chrono::Utc::now().timestamp();
        let (access_token, refresh_token, expires_at, refreshed) =
            match store.get(&server).map(|e| e.refresh_token.clone()) {
                Some(existing_refresh) => {
                    match device_flow::refresh_tokens(&server, &existing_refresh).await {
                        Ok(pair) => {
                            // The refresh endpoint does not return a TTL; carry
                            // the prior expiry forward only as a hint (None is
                            // acceptable and simply disables the early-refresh
                            // skew on the next run).
                            (pair.access_token, pair.refresh_token, None, true)
                        }
                        Err(_) => {
                            let tokens = self.acquire_tokens(&server, use_browser).await?;
                            (
                                tokens.access_token,
                                tokens.refresh_token,
                                tokens.expires_in.map(|ttl| now + ttl),
                                false,
                            )
                        }
                    }
                }
                None => {
                    let tokens = self.acquire_tokens(&server, use_browser).await?;
                    (
                        tokens.access_token,
                        tokens.refresh_token,
                        tokens.expires_in.map(|ttl| now + ttl),
                        false,
                    )
                }
            };

        // Persist (idempotent: replace any existing entry for this server).
        let entry = SessionEntry {
            server: server.clone(),
            access_token,
            refresh_token,
            access_token_expires_at: expires_at,
            device_name: Some(device_name),
        };
        store.upsert(entry);
        store.save(&session_path)?;

        // Fleet Connect M2 / Auto-Daemonization.md §_Automatic fleet
        // enrollment_ step 2: poke the per-user daemon so this machine joins
        // the fleet now rather than at the next daemon start, spawning one if
        // none is running — logging in is precisely the moment the user asked
        // to be reachable. Best-effort by construction: a fleet that cannot be
        // reached does not un-sign-in the user (§2.4.2).
        let fleet_summary =
            crate::fleet::poke_daemon_reconcile_best_effort(crate::fleet::DaemonSpawn::IfAbsent)
                .await;

        // Mark the vault (if one exists locally) as "unlocked since login" so
        // `ah logout` has an observable lock action to undo. M2 has no
        // persistent unlock-key keystore (that is M5); this marker is the
        // forward-compatible stand-in the design's lock step (drop the cached
        // unlock key "from any session keystore entry") will replace.
        write_unlock_marker(&credentials_dir)?;

        let synced = !self.no_sync;
        // M2 ships authentication only; enrollment + sync are M3/M4. Even
        // without --no-sync we cannot sync yet, so report honestly.
        if self.json {
            crate::rest_cli::print_json(&serde_json::json!({
                "status": "logged_in",
                "server": server,
                "refreshed": refreshed,
                "synced": false,
                "no_sync": self.no_sync,
                "session_path": session_path,
                "fleet": fleet_summary
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok()),
            }))?;
        } else {
            if refreshed {
                print_line(&format!("Refreshed existing session for {server}."));
            }
            print_line(&format!("Logged in to {server}."));
            if fleet_summary.is_some() {
                print_line("This computer is joining your fleet; run `ah enroll status` to check.");
            }
            if synced {
                print_line(
                    "Vault enrollment and credential sync are not available yet (M3/M4); \
                     authenticated session stored.",
                );
            }
        }
        Ok(())
    }

    /// Obtain a fresh token pair, choosing the local-browser PKCE flow when
    /// `use_browser` is set and falling back to the device flow on any failure
    /// (so a flaky browser/loopback never blocks login). The browser result is
    /// normalised into the same [`device_flow::DeviceTokenResponse`] carrier so
    /// callers handle one type.
    async fn acquire_tokens(
        &self,
        server: &str,
        use_browser: bool,
    ) -> Result<device_flow::DeviceTokenResponse> {
        if use_browser {
            if !self.json {
                print_line("Opening your browser to sign in...");
            }
            match browser_flow::run_browser_flow(server, &browser_flow::SystemBrowserOpener).await {
                Ok(tokens) => {
                    return Ok(device_flow::DeviceTokenResponse {
                        access_token: tokens.access_token,
                        refresh_token: tokens.refresh_token,
                        token_type: tokens.token_type,
                        expires_in: tokens.expires_in,
                    });
                }
                Err(err) => {
                    if !self.json {
                        print_line(&format!(
                            "Browser sign-in did not complete ({err}); falling back to device flow."
                        ));
                    }
                    // Fall through to the device grant below.
                }
            }
        }
        self.acquire_via_device_flow(server).await
    }

    /// Drive the RFC 8628 device-authorization grant to obtain a fresh token
    /// pair, honouring the verbosity (`--json`) by silencing the human prompt.
    async fn acquire_via_device_flow(
        &self,
        server: &str,
    ) -> Result<device_flow::DeviceTokenResponse> {
        let reporter = device_flow::StdoutReporter { quiet: self.json };
        device_flow::run_device_flow(
            server,
            Some(self.resolved_device_name()),
            &reporter,
            |d: Duration| tokio::time::sleep(d),
        )
        .await
        .context("device authorization flow failed")
    }

    /// The human-facing device name for this login: `--device-name` when
    /// given, this host's hostname otherwise (Executor-Enrollment.md §2.4.3).
    ///
    /// Display metadata only. Nothing derives a fleet identity from it — that
    /// is the [`ah_device_id`] crate's job.
    fn resolved_device_name(&self) -> String {
        ah_device_id::resolve_device_name(self.device_name.as_deref())
    }
}

/// Resolve the platform server using the same precedence the REST CLI helpers
/// use, so `ah login --server` behaves like every other REST-backed command.
pub fn resolve_server(flag: Option<&str>, config: &ConfigResult) -> Result<String> {
    let candidate = flag
        .map(ToString::to_string)
        .or_else(|| config.config.startup().remote_server.clone())
        .or_else(|| config.config.network().service_base_url.clone())
        .or_else(|| std::env::var("AH_REMOTE_SERVER").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("AH_REST_BASE_URL").ok().filter(|s| !s.is_empty()));

    let Some(server) = candidate else {
        bail!(
            "ah login requires a platform server: pass --server <URL>, set remote-server in config, \
             or export AH_REMOTE_SERVER / AH_REST_BASE_URL"
        );
    };

    if !(server.starts_with("http://") || server.starts_with("https://")) {
        bail!(
            "server names are not wired in this checkout; pass a raw http(s) URL instead of '{server}'"
        );
    }
    Ok(server)
}

/// The credentials storage directory (`{config-dir}/credentials`), matching
/// `ah-credentials`' resolution so login/logout, the vault, and the registry
/// all agree on one location.
pub fn credentials_dir(config: &ConfigResult) -> Result<PathBuf> {
    use ah_credentials::CredentialsConfig;
    let cfg = CredentialsConfig::from_resolved_config(
        &config.resolved_json,
        crate::config::base_config_dir(&config.paths),
    )
    .map_err(|e| anyhow::anyhow!("resolve credentials config: {e}"))?;
    cfg.storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))
}

/// Path of the "unlocked since login" marker inside the vault tree.
pub fn unlock_marker_path(credentials_dir: &std::path::Path) -> PathBuf {
    credentials_dir.join("vault").join("session-unlocked")
}

fn write_unlock_marker(credentials_dir: &std::path::Path) -> Result<()> {
    let vault_dir = credentials_dir.join("vault");
    // Only create the marker if a vault exists (umk.json present): with no
    // vault there is nothing to lock and we must not fabricate vault state.
    if !vault_dir.join("umk.json").is_file() {
        return Ok(());
    }
    let marker = unlock_marker_path(credentials_dir);
    std::fs::write(&marker, b"unlocked\n")
        .with_context(|| format!("write unlock marker {}", marker.display()))?;
    Ok(())
}

fn read_passphrase_opt(file: Option<&std::path::Path>) -> Result<Option<String>> {
    if let Some(path) = file {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("read --passphrase-file {}", path.display()))?;
        return Ok(Some(text.trim_end_matches(['\n', '\r']).to_string()));
    }
    if let Ok(value) = std::env::var("AH_VAULT_PASSPHRASE") {
        if !value.is_empty() {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn print_line(line: &str) {
    #[allow(clippy::disallowed_methods)]
    {
        println!("{line}");
    }
}

pub(crate) const REDACTED_RESPONSE_BODY: &str = "response body redacted";

pub(crate) fn oauth_error_summary(bytes: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.as_str())
                .and_then(safe_oauth_error_code)
                .map(|code| format!("oauth error {code}"))
        })
        .unwrap_or_else(|| REDACTED_RESPONSE_BODY.to_string())
}

pub(crate) fn safe_oauth_error_code(value: &str) -> Option<&str> {
    let valid = !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    valid.then_some(value)
}
