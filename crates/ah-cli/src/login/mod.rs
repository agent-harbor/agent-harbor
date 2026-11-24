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

pub mod api_key;
pub mod bootstrap_token;
pub mod browser_flow;
pub mod device_flow;
pub mod enrollment;
pub mod hub_user_login;
pub mod pkce;
pub mod renewal;
pub mod session;
pub(crate) mod tls_pin;
pub mod user_login_cmd;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};

use ah_config_types::server::ServerAuthMode;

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
// Login-First-Onboarding M6: `ah login <SUBCOMMAND>` manages enrollments, and
// a plain `ah login [flags]` keeps signing in. A subcommand takes no sign-in or
// unattended flag (`enrollment::validate_subcommand`), so the two forms cannot
// be mixed by accident. That is checked after parsing rather than with clap's
// `args_conflicts_with_subcommands`, which would also refuse the location
// flags (`--state-dir`, `--control-socket`) before the subcommand.
pub struct LoginArgs {
    // Manage this machine's enrollments instead of signing in
    // (CLI/login.md § Unattended enrollment and enrollment management).
    #[command(subcommand)]
    pub command: Option<enrollment::LoginCommands>,

    // Where the enrollment registry and the enrollment-agent's control
    // socket live (the unattended form and the subcommands).
    #[command(flatten)]
    pub location: enrollment::EnrollmentLocationArgs,

    // The unattended form: enroll this host for the hub as an operator
    // enrollment, with no interactive sign-in.
    #[command(flatten)]
    pub operator: crate::enroll::OperatorEnrollmentArgs,

    /// Name of the operator enrollment the unattended form writes. Defaults
    /// to the hub's host, the name of the automatic enrollment signing in
    /// makes, so a bootstrap token for a hub this machine is signed in to
    /// promotes that enrollment.
    #[arg(long = "enrollment", value_name = "NAME")]
    pub enrollment: Option<String>,

    /// Mark the unattended form's enrollment as the default for local
    /// sessions.
    #[arg(long = "default")]
    pub default_enrollment: bool,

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

    /// Log in to an OSS single-user server by exchanging the API key in this
    /// file for a session (Self-Hosted-Fleet §3.1). Use with `--server <URL>`
    /// when no `[servers.<name>]` catalog entry exists yet; the CLI then offers
    /// to add one. Ignored when the resolved server already carries an API key.
    #[arg(long = "api-key-file", value_name = "PATH")]
    pub api_key_file: Option<PathBuf>,

    /// Emit machine-readable JSON instead of human text.
    #[arg(long = "json")]
    pub json: bool,
}

/// What a successful sign-in produced.
#[derive(Debug, Clone)]
pub struct SignInOutcome {
    pub session_path: std::path::PathBuf,
    /// True when an existing session's refresh token was exchanged rather than
    /// the human being sent through a fresh grant.
    pub refreshed: bool,
    /// The daemon's reconcile summary, when one was reachable.
    pub fleet_summary: Option<String>,
    /// Things worth telling the user that are not failures, such as a browser
    /// flow that did not complete and fell back to the device grant.
    pub notes: Vec<String>,
}

/// Sign in to `server`, persist the session, and let the daemon join the fleet.
///
/// This is `ah login`'s core with its stdout factored out. The onboarding
/// wizard drives the same function so the two cannot drift: a TUI that
/// reimplemented the token exchange would be a second opinion about refresh
/// semantics, about where the session file lives, and about whether signing in
/// is what makes a machine join the fleet.
///
/// `reporter` receives the device-grant prompt, so a caller that owns the
/// screen can render the verification URL and user code itself instead of
/// having them printed over its UI.
pub async fn sign_in<R: device_flow::DeviceFlowReporter>(
    server: &str,
    device_name: String,
    credentials_dir: &std::path::Path,
    use_browser: bool,
    reporter: &R,
) -> Result<SignInOutcome> {
    let mut notes = Vec::new();
    let session_path = SessionStore::path_in(credentials_dir);
    let store = SessionStore::load(&session_path)?;

    // Idempotent re-login: an existing session's refresh token is exchanged for
    // a fresh pair rather than re-prompting the human. Any refresh failure
    // (revoked or expired) falls back to a full grant.
    let now = chrono::Utc::now().timestamp();
    let (access_token, refresh_token, expires_at, refreshed) =
        match store.get(server).map(|e| e.refresh_token.clone()) {
            Some(existing_refresh) => match device_flow::refresh_tokens(server, &existing_refresh)
                .await
            {
                // The refresh endpoint returns no TTL; the prior expiry is not
                // carried forward, which simply disables the early-refresh skew.
                Ok(pair) => (pair.access_token, pair.refresh_token, None, true),
                Err(_) => {
                    let tokens = acquire_tokens(server, use_browser, reporter, &mut notes).await?;
                    let expires = tokens.expires_in.map(|ttl| now + ttl);
                    (tokens.access_token, tokens.refresh_token, expires, false)
                }
            },
            None => {
                let tokens = acquire_tokens(server, use_browser, reporter, &mut notes).await?;
                let expires = tokens.expires_in.map(|ttl| now + ttl);
                (tokens.access_token, tokens.refresh_token, expires, false)
            }
        };

    // Re-read under the store lock: the OAuth flow above can take minutes,
    // and other commands may have written the store meanwhile.
    SessionStore::update(&session_path, |store| {
        store.upsert(SessionEntry {
            server: server.to_owned(),
            access_token,
            refresh_token,
            access_token_expires_at: expires_at,
            device_name: Some(device_name),
            kind: Some(crate::login::session::SessionKind::Platform),
        })
    })?;

    // Fleet Connect M2: poke the per-user daemon so this machine joins the
    // fleet now rather than at the next daemon start. Signing in is precisely
    // the moment the user asked to be reachable. Best-effort by construction —
    // an unreachable fleet does not un-sign-in the user.
    let fleet_summary =
        crate::fleet::poke_daemon_reconcile_best_effort(crate::fleet::DaemonSpawn::IfAbsent).await;

    write_unlock_marker(credentials_dir)?;

    Ok(SignInOutcome {
        session_path,
        refreshed,
        fleet_summary,
        notes,
    })
}

/// Obtain a fresh token pair, preferring the local-browser PKCE flow and
/// falling back to the device grant on any failure, so a flaky browser or
/// loopback never blocks signing in.
async fn acquire_tokens<R: device_flow::DeviceFlowReporter>(
    server: &str,
    use_browser: bool,
    reporter: &R,
    notes: &mut Vec<String>,
) -> Result<device_flow::DeviceTokenResponse> {
    if use_browser {
        notes.push("Opening your browser to sign in...".to_owned());
        match browser_flow::run_browser_flow(server, &browser_flow::SystemBrowserOpener).await {
            Ok(tokens) => {
                return Ok(device_flow::DeviceTokenResponse {
                    access_token: tokens.access_token,
                    refresh_token: tokens.refresh_token,
                    token_type: tokens.token_type,
                    expires_in: tokens.expires_in,
                    user_id: None,
                    login_id: None,
                });
            }
            Err(err) => notes.push(format!(
                "Browser sign-in did not complete ({err}); falling back to device flow."
            )),
        }
    }
    device_flow::run_device_flow(server, Some(device_name_hint()), reporter, |d: Duration| {
        tokio::time::sleep(d)
    })
    .await
    .context("device authorization flow failed")
}

/// The device name sent with a device-grant request when the caller did not
/// pin one. Display metadata only; no fleet identity derives from it.
fn device_name_hint() -> String {
    ah_device_id::resolve_device_name(None)
}

impl LoginArgs {
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        // Login-First-Onboarding M6: the enrollment subcommands, and the
        // unattended form that writes an operator enrollment and signs nobody
        // in. Neither reaches the sign-in below.
        if let Some(command) = self.command.clone() {
            enrollment::validate_subcommand(&self)?;
            return enrollment::run_command(command, &self.location, self.json, config).await;
        }
        // One-Click-Cloud-Launchers: `--bootstrap-token bootstrap_v1_...` claims
        // a freshly booted hub for its owner. It shares the flag with the
        // unattended executor form below and is told apart by the token's
        // prefix, so it is decided first.
        if let Some(token) = bootstrap_token::select(&self)? {
            return self.run_hub_claim(&token, config).await;
        }
        if enrollment::is_unattended(&self) {
            return enrollment::run_unattended(&self, config).await;
        }

        let target =
            resolve_login_target(self.server.as_deref(), self.api_key_file.as_deref(), config)?;
        let server = target.url.clone();
        let credentials_dir = credentials_dir(config)?;

        // Executor-Enrollment.md §2.4.3: the human-facing device name defaults
        // to the hostname. Resolve it once here so the value the platform is
        // told and the value persisted in `session.json` can never disagree.
        let device_name = self.resolved_device_name();

        // Headless passphrase plumbing: accept the value so M3 vault unlock can
        // consume it, but store nothing secret in M2.
        let _passphrase = read_passphrase_opt(self.passphrase_file.as_deref())?;

        // Hub-User-Login.md HUL-AREQ3: an `auth_mode = "login"` entry logs
        // this host in as the user through the hub's device-authorization
        // grant, asked for with the entry's device key. `--device-code` asks
        // for the same login through an `api_key` entry, whose key is read
        // as the device key (HUL-AREQ5).
        if target.user_login_mode || (self.device_code && target.api_key.is_some()) {
            return self.run_user_login(&target, device_name, &credentials_dir).await;
        }

        // Self-Hosted-Fleet §3.1: an OSS single-user server authenticates with an
        // API key, not a browser/device OAuth flow. When the resolved server
        // carries one (from a catalog entry or `--api-key-file`), exchange it for
        // a session instead of running an OAuth grant. Since Hub-User-Login.md
        // that key is the host's device key: the session it gives enrolls the
        // host, and authorizes the hub's other calls only while the hub accepts
        // device credentials (HUL-AREQ5, warned about when the entry resolved).
        if let Some(api_key) = target.api_key.clone() {
            let outcome =
                api_key::sign_in_with_api_key(&server, &api_key, device_name, &credentials_dir)
                    .await?;
            let SignInOutcome {
                session_path,
                refreshed,
                fleet_summary,
                ..
            } = outcome;
            if self.json {
                crate::rest_cli::print_json(&serde_json::json!({
                    "status": "logged_in",
                    "server": server,
                    "auth": "api_key",
                    "refreshed": refreshed,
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
                    print_line(
                        "This computer is joining your fleet; run `ah login status` to check.",
                    );
                }
                // "Offer to add one" when logging in by URL with no catalog entry.
                if target.catalog_name.is_none() {
                    print_line(&format!(
                        "Tip: save this server with `ah servers add <name> {server} --api-key-file <PATH>`."
                    ));
                }
            }
            return Ok(());
        }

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

        // One implementation, shared with the onboarding wizard: see [`sign_in`].
        let reporter = device_flow::StdoutReporter { quiet: self.json };
        let outcome = sign_in(
            &server,
            device_name,
            &credentials_dir,
            use_browser,
            &reporter,
        )
        .await?;
        let SignInOutcome {
            session_path,
            refreshed,
            fleet_summary,
            notes,
        } = outcome;
        if !self.json {
            for note in &notes {
                print_line(note);
            }
        }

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
                print_line("This computer is joining your fleet; run `ah login status` to check.");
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

    /// `ah login --server <name>` against an OSS hub by user login
    /// ([`hub_user_login::sign_in`], HUL-AREQ3). Prints the user code and the
    /// verification address (never a token), waits for the approval, and
    /// reports who is logged in; a host already logged in is told so.
    async fn run_user_login(
        &self,
        target: &LoginTarget,
        device_name: String,
        credentials_dir: &std::path::Path,
    ) -> Result<()> {
        let hint = target.catalog_name.clone().unwrap_or_else(|| target.url.clone());
        let reporter = device_flow::StdoutReporter { quiet: self.json };
        let outcome =
            hub_user_login::sign_in(target, &hint, device_name, credentials_dir, &reporter).await?;
        if self.json {
            crate::rest_cli::print_json(&serde_json::json!({
                "status": if outcome.already_logged_in { "already_logged_in" } else { "logged_in" },
                "server": target.url,
                "server_name": target.catalog_name,
                "auth": "user_login",
                "user_id": outcome.user_id,
                "login_id": outcome.login_id,
                "session_path": outcome.session_path,
                "fleet": outcome
                    .fleet_summary
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok()),
            }))?;
            return Ok(());
        }
        let user = outcome.user_id.as_deref().unwrap_or("the hub's user");
        if outcome.already_logged_in {
            print_line(&format!(
                "Already logged in to {hint} as {user} (login {}); nothing to do.",
                outcome.login_id
            ));
        } else {
            print_line(&format!(
                "Logged in to {hint} as {user} (login {}).",
                outcome.login_id
            ));
            if outcome.fleet_summary.is_some() {
                print_line(
                    "The daemon now reaches the hub as you; run `ah servers status` to check.",
                );
            }
        }
        Ok(())
    }

    /// `ah login --server <url> --bootstrap-token bootstrap_v1_...`: redeem the
    /// hub's first-boot token, save the hub in the catalog, store the session
    /// and let the daemon self-enroll this workstation
    /// ([`bootstrap_token`]).
    async fn run_hub_claim(&self, token: &str, config: &ConfigResult) -> Result<()> {
        let target = bootstrap_token::resolve_target(self.server.as_deref())?;
        let credentials_dir = credentials_dir(config)?;
        let claimed = bootstrap_token::claim(
            target,
            token,
            self.resolved_device_name(),
            &credentials_dir,
            config,
        )
        .await?;
        let SignInOutcome {
            session_path,
            fleet_summary,
            ..
        } = claimed.outcome;
        if self.json {
            crate::rest_cli::print_json(&serde_json::json!({
                "status": "logged_in",
                "server": claimed.target.url,
                "server_name": claimed.target.name,
                "auth": "bootstrap_token",
                "api_key_file": claimed.key_file,
                "session_path": session_path,
                "fleet": fleet_summary
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok()),
            }))?;
        } else {
            print_line(&format!(
                "Claimed {} as its owner and saved it as server '{}'.",
                claimed.target.url, claimed.target.name
            ));
            print_line(&format!(
                "The owner API key is stored in {} (readable only by you).",
                claimed.key_file.display()
            ));
            if fleet_summary.is_some() {
                print_line("This computer is joining your fleet; run `ah login status` to check.");
            }
        }
        Ok(())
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

/// A resolved login destination: where to connect, and (for an OSS API-key
/// server) the key to exchange for a session.
#[derive(Clone)]
pub struct LoginTarget {
    /// Base URL to connect to.
    pub url: String,
    /// The OSS API key to exchange for a session, when the resolved server
    /// authenticates with one. `None` selects the OAuth/device login path.
    pub api_key: Option<String>,
    /// The `[servers.<name>]` catalog entry this resolved from, if any. `None`
    /// for a raw-URL login, which is when the CLI offers to save the server.
    pub catalog_name: Option<String>,
    /// The catalog entry's further addresses of the same server, in order
    /// (`fallback_urls`, Self-Hosted-Fleet.md §3.10); empty for a raw URL and
    /// a single-address entry. Validated against `url` when resolved.
    pub fallback_urls: Vec<String>,
    /// The catalog entry says `auth_mode = "login"` (`specs/Hub-User-Login.md`
    /// HUL-AREQ5): `ah login` runs the device-authorization grant, and the
    /// entry's key is a device key, never presented as an API key.
    pub user_login_mode: bool,
    /// The entry's device key file, for a login entry or an `api_key` entry
    /// (whose key file is read as its `device_key_file`). Read only when a
    /// device credential is needed (enrolment, starting a login).
    pub device_key_file: Option<PathBuf>,
}

// Hand-written so the API key can never reach a log line through `{:?}`.
impl std::fmt::Debug for LoginTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginTarget")
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("catalog_name", &self.catalog_name)
            .field("fallback_urls", &self.fallback_urls.len())
            .field("user_login_mode", &self.user_login_mode)
            .finish()
    }
}

/// Whether every address of `fallbacks` shares `url`'s scheme, port and path
/// (Self-Hosted-Fleet.md §3.10, "Validation at load"), the check
/// `ServerEntry::validate` makes and the catalog loader does not.
fn fallbacks_share_the_url_shape(url: &str, fallbacks: &[String]) -> bool {
    fn shape(address: &str) -> Option<(String, Option<u16>, String)> {
        let parsed = url::Url::parse(address.trim()).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return None;
        }
        Some((
            parsed.scheme().to_string(),
            parsed.port_or_known_default(),
            parsed.path().trim_end_matches('/').to_string(),
        ))
    }
    let Some(primary) = shape(url) else {
        return fallbacks.is_empty();
    };
    fallbacks.iter().all(|address| shape(address).as_ref() == Some(&primary))
}

/// Whether `value` is a raw `http(s)` URL rather than a catalog name.
fn is_http_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

/// Read an `--api-key-file` path into a trimmed key, or `None` when no path was
/// given. A given-but-unreadable or empty file is an error naming the file (the
/// key material never appears in the error).
fn read_api_key_file_opt(path: Option<&std::path::Path>) -> Result<Option<String>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("read --api-key-file {}", path.display()))?;
    let key = raw.trim();
    if key.is_empty() {
        bail!("--api-key-file {} is empty", path.display());
    }
    Ok(Some(key.to_string()))
}

/// The server a login-family command targets, before any credential is read:
/// either a raw URL or a `[servers.<name>]` catalog entry.
enum ResolvedServer {
    Url(String),
    Catalog {
        name: String,
        entry: ah_config_types::server::ServerEntry,
    },
}

impl ResolvedServer {
    fn url(&self) -> &str {
        match self {
            Self::Url(url) => url,
            Self::Catalog { entry, .. } => &entry.url,
        }
    }
}

/// Resolve `--server` (or the configured / environment default) to a raw URL
/// or a catalog entry. A value that is not an `http(s)` URL is a catalog name,
/// whether it came from `--server` or from the configured `remote-server`; an
/// unknown name is an error that says how to register it.
fn resolve_server_entry(flag: Option<&str>, config: &ConfigResult) -> Result<ResolvedServer> {
    resolve_server_entry_with(
        flag,
        config,
        crate::server_catalog::CatalogRead::MigrateInlineKeys,
    )
}

/// [`resolve_server_entry`], reading the user's catalog as `read` says.
fn resolve_server_entry_with(
    flag: Option<&str>,
    config: &ConfigResult,
    read: crate::server_catalog::CatalogRead,
) -> Result<ResolvedServer> {
    let candidate = flag
        .map(ToString::to_string)
        .or_else(|| config.config.startup().remote_server.clone())
        .or_else(|| config.config.network().service_base_url.clone())
        .or_else(|| std::env::var("AH_REMOTE_SERVER").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("AH_REST_BASE_URL").ok().filter(|s| !s.is_empty()));
    let mut catalog = crate::server_catalog::load_user_catalog_with(&config.paths.user, read)
        .context("read the [servers] catalog")?;
    // Entries the other host layers carry — the managed file a deployment
    // tool writes for a headless host (Configuration.md §"The managed layer",
    // Self-Hosted-Fleet.md §3.2.1) — resolve too, merged with the user file's,
    // so `ah logout --server <name>` names the server the daemon enrolled with
    // rather than failing to resolve and clearing every session. Only the
    // system, managed and user layers: a repository layer must not be able to
    // point a name at another server.
    catalog.extend(host_catalog(config));
    resolve_server_entry_from(candidate, &catalog)
}

/// The `[servers.<name>]` catalog of the host layers
/// ([`crate::fleet::declared::host_servers_document`]), or an empty one when it
/// does not parse; the user file's catalog is then the answer, as before.
fn host_catalog(
    config: &ConfigResult,
) -> std::collections::BTreeMap<String, ah_config_types::server::ServerEntry> {
    let document = crate::fleet::declared::host_servers_document(config);
    if document.get("servers").is_none() {
        return Default::default();
    }
    match serde_json::from_value::<ah_config_types::server::ServersFile>(document) {
        Ok(file) => file.servers,
        Err(_) => {
            // No serde text: it can quote a value, and a value can be a key.
            tracing::warn!(
                "the merged [servers] catalog does not parse; resolving against the user file's"
            );
            Default::default()
        }
    }
}

/// [`resolve_server_entry`] for an already-chosen candidate, against the
/// catalog in the user configuration at `user_config_path`.
fn resolve_server_entry_in(
    candidate: Option<String>,
    user_config_path: &std::path::Path,
    read: crate::server_catalog::CatalogRead,
) -> Result<ResolvedServer> {
    let catalog = crate::server_catalog::load_user_catalog_with(user_config_path, read)
        .context("read the [servers] catalog")?;
    resolve_server_entry_from(candidate, &catalog)
}

/// [`resolve_server_entry`] for an already-chosen candidate, against `catalog`.
fn resolve_server_entry_from(
    candidate: Option<String>,
    catalog: &std::collections::BTreeMap<String, ah_config_types::server::ServerEntry>,
) -> Result<ResolvedServer> {
    let Some(server) = candidate else {
        let mut enabled = catalog.iter().filter(|(_, entry)| entry.enabled);
        if let (Some((name, entry)), None) = (enabled.next(), enabled.next()) {
            return Ok(ResolvedServer::Catalog {
                name: name.clone(),
                entry: entry.clone(),
            });
        }
        bail!(
            "ah login requires a server: pass --server <NAME|URL>, set remote-server in config, \
             or export AH_REMOTE_SERVER / AH_REST_BASE_URL"
        );
    };
    if is_http_url(&server) {
        if let Some((name, entry)) = catalog
            .iter()
            .find(|(_, entry)| entry.url.trim_end_matches('/') == server.trim_end_matches('/'))
        {
            return Ok(ResolvedServer::Catalog {
                name: name.clone(),
                entry: entry.clone(),
            });
        }
        return Ok(ResolvedServer::Url(server));
    }

    match catalog.get(&server) {
        Some(entry) => Ok(ResolvedServer::Catalog {
            entry: entry.clone(),
            name: server,
        }),
        None => bail!(
            "server '{server}' is not configured: register it with `ah servers add {server} <URL>` \
             or pass a raw http(s) URL"
        ),
    }
}

/// Resolve the login destination, honouring `[servers.<name>]` catalog entries
/// (Self-Hosted-Fleet.md §3.1). `--server` may name a catalog entry or be a raw
/// `http(s)` URL. An `auth_mode = "api_key"` entry (`api_key_file`, preferred,
/// or an inline `api_key`) — or an explicit `--api-key-file`, which takes
/// precedence — selects the OSS API-key exchange instead of an OAuth grant.
///
/// This reads the catalog with the same `ServerEntry::resolve_api_key` the
/// credential-sync transport uses, so login and sync cannot disagree about what
/// a named server is.
pub fn resolve_login_target(
    flag: Option<&str>,
    api_key_file: Option<&std::path::Path>,
    config: &ConfigResult,
) -> Result<LoginTarget> {
    let override_key = read_api_key_file_opt(api_key_file)?;
    login_target_for(resolve_server_entry(flag, config)?, override_key)
}

/// Resolve `value` — a `[servers.<name>]` catalog name or a raw `http(s)` URL —
/// to the server it names and the API key its catalog entry carries, exactly
/// as `ah login --server <value>` does.
///
/// This is the resolver every REST-backed command shares
/// ([`crate::server_access`]): `agent start`, the `session` commands and
/// `attach` reach the same URL with the same catalog credentials `ah login`
/// would, because they ask the same function. `read` says whether an inline
/// key in the catalog is migrated first ([`crate::server_catalog::CatalogRead`];
/// the daemon passes `ReadOnly`).
pub fn resolve_named_server(
    value: &str,
    user_config_path: &std::path::Path,
    read: crate::server_catalog::CatalogRead,
) -> Result<LoginTarget> {
    login_target_for(
        resolve_server_entry_in(Some(value.to_string()), user_config_path, read)?,
        None,
    )
}

fn login_target_for(resolved: ResolvedServer, override_key: Option<String>) -> Result<LoginTarget> {
    match resolved {
        ResolvedServer::Url(url) => Ok(LoginTarget {
            url,
            api_key: override_key,
            catalog_name: None,
            fallback_urls: Vec::new(),
            user_login_mode: false,
            device_key_file: None,
        }),
        ResolvedServer::Catalog { name, entry } => {
            let user_login_mode = entry.auth_mode == ServerAuthMode::Login;
            if entry.auth_mode == ServerAuthMode::ApiKey {
                warn_api_key_entry_once(&name);
            }
            let api_key = match override_key {
                Some(key) => Some(key),
                None => entry
                    .resolve_api_key()
                    .map_err(|err| anyhow::anyhow!("server '{name}': {err}"))?,
            };
            if !fallbacks_share_the_url_shape(&entry.url, &entry.fallback_urls) {
                // The catalog loader does not validate an entry; an address
                // whose scheme, port or path differs would send the key over
                // another scheme or to another route. The message names no
                // address: it reaches logs.
                anyhow::bail!(
                    "server '{name}': every fallback_urls address must share the scheme, port \
                     and path of its url (Self-Hosted-Fleet.md §3.10)"
                );
            }
            let device_key_file = match entry.auth_mode {
                ServerAuthMode::ApiKey | ServerAuthMode::Login => entry.api_key_file.clone(),
                ServerAuthMode::Header | ServerAuthMode::Oauth2 => None,
            };
            Ok(LoginTarget {
                url: entry.url,
                api_key,
                catalog_name: Some(name),
                fallback_urls: entry.fallback_urls,
                user_login_mode,
                device_key_file,
            })
        }
    }
}

/// Tell the user, once per command and entry, that an `auth_mode =
/// "api_key"` entry is read as a login entry (`specs/Hub-User-Login.md`
/// HUL-AREQ5): its key is the host's device key, which enrolls the host; the
/// hub's other calls run as the user logged in with `ah login`. Names the
/// entry and the keys, never a value.
fn warn_api_key_entry_once(name: &str) {
    static WARNED: std::sync::OnceLock<std::sync::Mutex<std::collections::BTreeSet<String>>> =
        std::sync::OnceLock::new();
    let first = WARNED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(name.to_string());
    if !first {
        return;
    }
    let message = api_key_entry_warning(name);
    tracing::warn!(server = %name, "{message}");
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!("warning: {message}");
    }
}

/// The sentence of [`warn_api_key_entry_once`].
pub(crate) fn api_key_entry_warning(name: &str) -> String {
    format!(
        "server '{name}': auth_mode = \"api_key\" is deprecated and read as auth_mode = \"login\" \
         with its api_key_file as the device_key_file (Hub-User-Login.md HUL-AREQ5); the key \
         now only enrolls this host. Set auth_mode = \"login\" and device_key_file, and run \
         `ah login --server {name}` to log this host in as you"
    )
}

/// Resolve the platform server URL using the same precedence the REST CLI
/// helpers use, so `ah login --server` behaves like every other REST-backed
/// command. Accepts a raw `http(s)` URL or a `[servers.<name>]` catalog name;
/// unlike [`resolve_login_target`] it never reads an API key, so callers that
/// only need the URL (logout, credential sharing) do not depend on a key file.
pub fn resolve_server(flag: Option<&str>, config: &ConfigResult) -> Result<String> {
    Ok(resolve_server_entry(flag, config)?.url().to_string())
}

/// [`resolve_server`] for the daemon: it reads the user's catalog as it is and
/// never migrates an inline key ([`crate::server_catalog::CatalogRead::ReadOnly`]).
pub(crate) fn resolve_server_read_only(
    flag: Option<&str>,
    config: &ConfigResult,
) -> Result<String> {
    Ok(
        resolve_server_entry_with(flag, config, crate::server_catalog::CatalogRead::ReadOnly)?
            .url()
            .to_string(),
    )
}

/// The credentials storage directory (`{config-dir}/credentials`), matching
/// `ah-credentials`' resolution so login/logout, the vault, and the registry
/// all agree on one location.
pub fn credentials_dir(config: &ConfigResult) -> Result<PathBuf> {
    use ah_credentials::CredentialsConfig;
    let cfg = CredentialsConfig::from_resolved_config(
        &config.resolved_json,
        &config.provenance,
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

pub(crate) fn write_unlock_marker(credentials_dir: &std::path::Path) -> Result<()> {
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
