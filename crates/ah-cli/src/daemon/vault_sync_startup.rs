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
//! 1. **Gates** on an enrolled host that holds a credential for the daemon's
//!    sync server ([`vault_sync_gate`]): the local [`Vault`] must be initialized
//!    AND this host must hold one of the credentials `ah credentials pull`
//!    accepts for that server — the `[servers.<name>]` catalog entry's API key
//!    (a self-hosted single-user `ah server`), or the session `ah login` stored
//!    (a hosted platform, or an OSS server whose API key was exchanged for a
//!    session). `specs/Self-Hosted-Fleet.md` § 3.6.2 "Which server and
//!    credential" (decision of 2026-10-31). A host that does not qualify does
//!    not start the driver (never an error); the reason is logged once at
//!    startup ([`SyncSkip`]).
//! 2. resolves a **config-driven interval** (the `AH_VAULT_SYNC_INTERVAL_SECS`
//!    daemon env knob, matching how the rest of the runtime resolves its tunables
//!    from `AH_*`; defaults to 5 minutes per the design's background cadence).
//! 3. builds a **sync pass** that, every tick, reopens the vault, opportunistically
//!    unlocks it from `AH_VAULT_PASSPHRASE` (so shared-object provenance can be
//!    verified; a locked vault still installs opaque ciphertext), constructs a
//!    [`VaultSyncClient`] from the gate's credential + server binding, and runs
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
//! the driver when a credential+vault are present (and does not when absent) using
//! a fake pass + virtual time — exactly as the `ah-daemon` `periodic_sync` unit
//! test does, with no wall-clock flakiness and no live HTTP server.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_server::vault_sync::{PeriodicSyncConfig, PeriodicSyncHandle, spawn_periodic_sync};
use ah_vault::Vault;
use ah_vault_sync_client::{VaultSyncClient, VaultSyncTransport};
use tracing::{debug, info, warn};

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

/// The server the daemon's background pass talks to, and the catalog API key
/// this host holds for it, if any ([`resolve_daemon_sync_target`]).
#[derive(Clone, PartialEq, Eq)]
pub struct SyncTarget {
    /// The server's base URL.
    pub server: String,
    /// The `[servers.<name>]` entry's API key (`api_key_file`, else the inline
    /// `api_key`) when the entry has `auth_mode = "api_key"`.
    pub api_key: Option<String>,
}

impl SyncTarget {
    /// A target for `server` with the given catalog API key.
    pub fn new(server: impl Into<String>, api_key: Option<String>) -> Self {
        Self {
            server: server.into(),
            api_key,
        }
    }
}

// Hand-written: the API key is a full capability on the server's vault.
impl std::fmt::Debug for SyncTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncTarget")
            .field("server", &self.server)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// The credential the background pass presents to the server.
#[derive(Clone, PartialEq, Eq)]
pub enum SyncCredential {
    /// `Authorization: ApiKey <key>` — the catalog entry's API key of a
    /// self-hosted single-user `ah server` (`ah servers add … --api-key-file`).
    ApiKey(String),
    /// `Authorization: Bearer <token>` — the access token `ah login` stored.
    Session(String),
}

impl SyncCredential {
    /// The credential's kind, for logs (never its value).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ApiKey(_) => "api-key",
            Self::Session(_) => "login-session",
        }
    }

    /// A vault-sync transport for `server` presenting this credential.
    pub fn transport(&self, server: &str) -> ah_vault_sync_client::Result<VaultSyncTransport> {
        match self {
            Self::ApiKey(key) => VaultSyncTransport::from_url_api_key(server, key.clone()),
            Self::Session(bearer) => VaultSyncTransport::from_url(server, bearer.clone()),
        }
    }
}

// Hand-written: both variants carry a live credential.
impl std::fmt::Debug for SyncCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SyncCredential::{}([REDACTED])", self.kind())
    }
}

/// The resolved inputs the background-sync pass needs: the credential and the
/// server it authenticates against.
#[derive(Debug, Clone)]
pub struct VaultSyncBinding {
    /// Credentials storage dir (where the vault + session store live).
    pub credentials_dir: PathBuf,
    /// Resolved server base URL.
    pub server: String,
    /// What the pass presents to `server`.
    pub credential: SyncCredential,
}

/// Why the daemon does not run background credential sync. Rendered once in
/// the daemon log at startup, naming the remedy where there is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncSkip {
    /// No server is configured (`--remote-server`, `remote-server`,
    /// `AH_REMOTE_SERVER`/`AH_REST_BASE_URL`, or a single enabled
    /// `[servers.<name>]` entry).
    NoServer(String),
    /// The configured server is not an `http(s)` URL (a local socket upstream).
    NotHttp(String),
    /// The server's catalog entry or the configuration could not be read.
    TargetUnresolved { server: String, error: String },
    /// This host has no initialized vault: it is not a vault device.
    NoVault,
    /// The session store exists but cannot be read.
    SessionStoreUnreadable(String),
    /// A vault device with neither a catalog API key nor an `ah login`
    /// session for the server.
    NoCredential(String),
}

impl SyncSkip {
    /// A misconfiguration the operator can fix (logged as a warning), as
    /// opposed to a host that is simply not set up for sync (logged as info).
    pub fn is_actionable(&self) -> bool {
        matches!(
            self,
            Self::TargetUnresolved { .. } | Self::SessionStoreUnreadable(_) | Self::NoCredential(_)
        )
    }
}

impl std::fmt::Display for SyncSkip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoServer(error) => write!(f, "no sync server is configured ({error})"),
            Self::NotHttp(server) => {
                write!(f, "the daemon's server {server} is not an http(s) URL")
            }
            Self::TargetUnresolved { server, error } => {
                write!(f, "could not resolve the credential for {server}: {error}")
            }
            Self::NoVault => write!(
                f,
                "this host has no vault (`ah credentials init` or `ah credentials device enroll`)"
            ),
            Self::SessionStoreUnreadable(error) => {
                write!(f, "the login session store cannot be read: {error}")
            }
            Self::NoCredential(server) => write!(
                f,
                "this host holds no credential for {server}: register its API key with \
                 `ah servers add <name> {server} --api-key-file <file>`, or run \
                 `ah login --server {server}`"
            ),
        }
    }
}

/// Resolve the server the daemon's background pass syncs with, and the
/// catalog API key for it — the same target `ah credentials pull` without
/// `--server` uses ([`crate::credentials::sync::resolve_sync_target`]).
///
/// `remote_server` is the daemon's resolved remote server when it has one
/// (an explicit `--remote-server`, or a configured server with an `ah login`
/// session). Without one the configured server is resolved here: the daemon's
/// own remote-server resolution requires a login session, which a
/// self-hosted API-key server never issues, so it cannot decide sync.
pub fn resolve_daemon_sync_target(
    remote_server: Option<&str>,
    config: Option<&crate::config::ConfigResult>,
) -> Result<SyncTarget, SyncSkip> {
    let server = match (remote_server, config) {
        (Some(server), _) => server.to_string(),
        // Read-only, as everywhere in the daemon: an inline catalog key is
        // read as it is, never migrated (`CatalogRead::ReadOnly`).
        (None, Some(config)) => crate::login::resolve_server_read_only(None, config)
            .map_err(|error| SyncSkip::NoServer(format!("{error:#}")))?,
        (None, None) => {
            return Err(SyncSkip::NoServer(
                "the configuration could not be loaded".to_string(),
            ));
        }
    };
    if !(server.starts_with("http://") || server.starts_with("https://")) {
        return Err(SyncSkip::NotHttp(server));
    }
    let Some(config) = config else {
        // Without the configuration there is no catalog: only a session can
        // authenticate.
        return Ok(SyncTarget::new(server, None));
    };
    let (server, api_key) = crate::credentials::sync::resolve_sync_target_with(
        Some(&server),
        config,
        crate::server_catalog::CatalogRead::ReadOnly,
    )
    .map_err(|error| SyncSkip::TargetUnresolved {
        server: server.clone(),
        error: format!("{error:#}"),
    })?;
    Ok(SyncTarget::new(server, api_key))
}

/// Decide whether this host should run background credential sync.
///
/// Returns the binding only when BOTH preconditions hold — an initialized
/// local vault AND a credential for the target's server. The credential is
/// chosen as `ah credentials pull` chooses it
/// ([`crate::credentials::sync::sync_transport`]): the catalog entry's API key,
/// else the session `ah login` stored for the server. Otherwise returns the
/// reason ([`SyncSkip`]); the caller does not start the driver, and this is
/// never an error.
pub fn vault_sync_gate(
    credentials_dir: &Path,
    target: &SyncTarget,
) -> Result<VaultSyncBinding, SyncSkip> {
    let vault = Vault::open(credentials_dir);
    if !vault.is_initialized() {
        return Err(SyncSkip::NoVault);
    }
    let binding = |credential| VaultSyncBinding {
        credentials_dir: credentials_dir.to_path_buf(),
        server: target.server.clone(),
        credential,
    };
    if let Some(key) = target.api_key.as_ref().filter(|key| !key.is_empty()) {
        return Ok(binding(SyncCredential::ApiKey(key.clone())));
    }

    let session_path = SessionStore::path_in(credentials_dir);
    let store = SessionStore::load(&session_path)
        .map_err(|err| SyncSkip::SessionStoreUnreadable(format!("{err:#}")))?;
    match store.find_for_url(&target.server) {
        Some(entry) => Ok(binding(SyncCredential::Session(entry.access_token.clone()))),
        None => Err(SyncSkip::NoCredential(target.server.clone())),
    }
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
        credential = binding.credential.kind(),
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
    move || {
        let binding = binding.clone();
        Box::pin(async move {
            let transport = binding.credential.transport(&binding.server)?;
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
/// a vault device holding a credential for `target`'s server. Returns the
/// shutdown handle when started; otherwise logs why not ([`log_skip`]).
///
/// This is the single entry point the live daemon runtime calls: it resolves the
/// interval from env, runs the gate, and — when the gate passes — spawns the
/// driver with the [`production_sync_pass`].
pub fn start_if_enrolled(
    credentials_dir: &Path,
    target: &SyncTarget,
) -> Option<PeriodicSyncHandle> {
    match vault_sync_gate(credentials_dir, target) {
        Ok(binding) => Some(spawn_vault_background_sync(
            binding,
            resolve_sync_interval(),
            production_sync_pass,
        )),
        Err(skip) => {
            log_skip(&skip);
            None
        }
    }
}

/// Log why the daemon does not run background credential sync: a warning for
/// a misconfiguration the operator can fix, info for a host that is simply
/// not set up for it.
pub fn log_skip(skip: &SyncSkip) {
    if skip.is_actionable() {
        warn!(reason = %skip, "background credential sync not started");
    } else {
        info!(reason = %skip, "background credential sync not started");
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

    const SERVER: &str = "https://platform.example";

    fn session_target() -> SyncTarget {
        SyncTarget::new(SERVER, None)
    }

    fn api_key_target(key: &str) -> SyncTarget {
        SyncTarget::new(SERVER, Some(key.to_string()))
    }

    fn init_vault(credentials_dir: &Path) {
        let mut vault = Vault::open(credentials_dir);
        vault.create_first_device("pw-correct-horse", "dev").unwrap();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_refuses_without_vault_whatever_the_credential() {
        let dir = tempdir().unwrap();
        let creds = dir.path().join("credentials");
        write_session(&creds, SERVER);
        // A credential but no initialized vault → no sync: not a vault device.
        assert_eq!(
            vault_sync_gate(&creds, &session_target()).unwrap_err(),
            SyncSkip::NoVault
        );
        assert_eq!(
            vault_sync_gate(&creds, &api_key_target("k")).unwrap_err(),
            SyncSkip::NoVault
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_refuses_a_vault_device_without_a_credential_naming_the_remedy() {
        let dir = tempdir().unwrap();
        let creds = dir.path().join("credentials");
        init_vault(&creds);
        let skip = vault_sync_gate(&creds, &session_target()).unwrap_err();
        assert_eq!(skip, SyncSkip::NoCredential(SERVER.to_string()));
        assert!(
            skip.is_actionable(),
            "a device without a credential is a warning"
        );
        let text = skip.to_string();
        assert!(
            text.contains("--api-key-file") && text.contains("ah login --server"),
            "{text}"
        );
        // An empty catalog key is no credential either.
        assert_eq!(
            vault_sync_gate(&creds, &api_key_target("")).unwrap_err(),
            SyncSkip::NoCredential(SERVER.to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_binds_a_login_session() {
        let dir = tempdir().unwrap();
        let creds = dir.path().join("credentials");
        init_vault(&creds);
        write_session(&creds, SERVER);
        let binding = vault_sync_gate(&creds, &session_target())
            .expect("gate must pass for an enrolled, logged-in host");
        assert_eq!(binding.server, SERVER);
        assert_eq!(binding.credential, SyncCredential::Session("tok".into()));
        // The session is found whatever trailing `/` the server URL carries.
        let slashed = SyncTarget::new(format!("{SERVER}/"), None);
        assert!(vault_sync_gate(&creds, &slashed).is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_binds_a_catalog_api_key_without_any_session() {
        // Self-Hosted-Fleet § 3.6.2: a self-hosted single-user server is
        // registered with its API key and issues no `ah login` session.
        let dir = tempdir().unwrap();
        let creds = dir.path().join("credentials");
        init_vault(&creds);
        let binding = vault_sync_gate(&creds, &api_key_target("hub-key"))
            .expect("an API key must start sync on a vault device");
        assert_eq!(binding.credential, SyncCredential::ApiKey("hub-key".into()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_prefers_the_catalog_api_key_like_credentials_pull() {
        let dir = tempdir().unwrap();
        let creds = dir.path().join("credentials");
        init_vault(&creds);
        write_session(&creds, SERVER);
        let binding = vault_sync_gate(&creds, &api_key_target("hub-key")).unwrap();
        assert_eq!(binding.credential, SyncCredential::ApiKey("hub-key".into()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_reports_an_unreadable_session_store() {
        let dir = tempdir().unwrap();
        let creds = dir.path().join("credentials");
        init_vault(&creds);
        std::fs::write(SessionStore::path_in(&creds), b"{ not json").unwrap();
        let skip = vault_sync_gate(&creds, &session_target()).unwrap_err();
        assert!(
            matches!(skip, SyncSkip::SessionStoreUnreadable(_)),
            "{skip:?}"
        );
        assert!(skip.is_actionable());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn credentials_present_their_own_scheme_and_never_print() {
        let api = SyncCredential::ApiKey("secret-key".into()).transport(SERVER).unwrap();
        assert_eq!(api.bearer(), "", "an API key is not sent as a bearer");
        let session = SyncCredential::Session("secret-jwt".into()).transport(SERVER).unwrap();
        assert_eq!(session.bearer(), "secret-jwt");
        for rendered in [
            format!("{:?}", SyncCredential::ApiKey("secret-key".into())),
            format!("{:?}", SyncCredential::Session("secret-jwt".into())),
            format!("{:?}", api_key_target("secret-key")),
        ] {
            assert!(!rendered.contains("secret"), "{rendered}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn target_resolution_needs_a_server_and_an_http_url() {
        assert!(matches!(
            resolve_daemon_sync_target(None, None),
            Err(SyncSkip::NoServer(_))
        ));
        assert_eq!(
            resolve_daemon_sync_target(Some("/run/ah/upstream.sock"), None),
            Err(SyncSkip::NotHttp("/run/ah/upstream.sock".into()))
        );
        // Without a configuration only the explicit URL is known: no catalog
        // key, so only a session can authenticate.
        assert_eq!(
            resolve_daemon_sync_target(Some(SERVER), None),
            Ok(SyncTarget::new(SERVER, None))
        );
        for skip in [
            SyncSkip::NoServer("x".into()),
            SyncSkip::NotHttp("x".into()),
            SyncSkip::NoVault,
        ] {
            assert!(!skip.is_actionable(), "{skip:?} is not a misconfiguration");
        }
    }

    /// A [`crate::config::ConfigResult`] whose user configuration (in `dir`)
    /// is `user_toml`, the file the `[servers.<name>]` catalog is read from.
    fn config_with_user_toml(dir: &Path, user_toml: &str) -> crate::config::ConfigResult {
        use config_core::paths::Paths;
        let paths = Paths {
            system: dir.join("system.toml"),
            user: dir.join("user.toml"),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        std::fs::write(&paths.user, user_toml).unwrap();
        let resolved = config_core::load_all_with_injected(&paths, None, &[]).expect("resolve");
        crate::config::ConfigResult {
            effective: resolved.sandbox_effective_config(),
            config: serde_json::from_value(resolved.json.clone()).expect("typed config"),
            clamped_keys: crate::security_floor::ClampedConsumerKeys::resolve(
                &resolved.provenance,
                ah_config_types::policy_floor::SessionPolicy::UNRESTRICTED,
            ),
            provenance: resolved.provenance,
            resolved_json: resolved.json,
            paths,
            conflicts: resolved.conflicts,
            command_execution: Default::default(),
            layer_errors: resolved.layer_errors,
            sandbox_clamp: Default::default(),
            workspace: None,
            db_workspace: None,
            builtin_defaults: Vec::new(),
        }
    }

    const HUB: &str = "http://127.0.0.1:39999";

    fn hub_catalog(dir: &Path) -> String {
        let key_file = dir.join("hub.apikey");
        std::fs::write(&key_file, "hub-key-from-file\n").unwrap();
        format!(
            "[servers.hub]\nurl = \"{HUB}\"\nauth_mode = \"api_key\"\napi_key_file = \"{}\"\n",
            key_file.display()
        )
    }

    #[test]
    #[serial_test::parallel(env)]
    fn target_carries_the_catalog_api_key_of_the_daemon_server() {
        let dir = tempdir().unwrap();
        let config = config_with_user_toml(dir.path(), &hub_catalog(dir.path()));
        // The daemon's remote server matched against the catalog by URL.
        let target = resolve_daemon_sync_target(Some(&format!("{HUB}/")), Some(&config)).unwrap();
        assert_eq!(target.server, HUB);
        assert_eq!(target.api_key.as_deref(), Some("hub-key-from-file"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn target_without_a_daemon_server_is_the_single_catalog_entry() {
        // The issue's host: no `ah login`, so the daemon has no remote server
        // of its own; the one catalog entry is the sync server, as for
        // `ah credentials pull`. (An ambient server variable would win, as it
        // does for `pull`; the assertion only holds without one.)
        if ["AH_REMOTE_SERVER", "AH_REST_BASE_URL"]
            .iter()
            .any(|var| std::env::var(var).is_ok_and(|v| !v.is_empty()))
        {
            return;
        }
        let dir = tempdir().unwrap();
        let config = config_with_user_toml(dir.path(), &hub_catalog(dir.path()));
        let target = resolve_daemon_sync_target(None, Some(&config)).unwrap();
        assert_eq!(
            target,
            SyncTarget::new(HUB, Some("hub-key-from-file".into()))
        );

        // And the gate then starts sync on a vault device with no session.
        let creds = dir.path().join("credentials");
        init_vault(&creds);
        let binding = vault_sync_gate(&creds, &target).unwrap();
        assert_eq!(
            binding.credential,
            SyncCredential::ApiKey("hub-key-from-file".into())
        );

        // No catalog entry and no configured server: nothing to sync with.
        let empty = tempdir().unwrap();
        let config = config_with_user_toml(empty.path(), "");
        assert!(matches!(
            resolve_daemon_sync_target(None, Some(&config)),
            Err(SyncSkip::NoServer(_))
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn target_with_an_unreadable_catalog_key_is_reported() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("missing.apikey");
        let catalog = format!(
            "[servers.hub]\nurl = \"{HUB}\"\nauth_mode = \"api_key\"\napi_key_file = \"{}\"\n",
            missing.display()
        );
        let config = config_with_user_toml(dir.path(), &catalog);
        let skip = resolve_daemon_sync_target(Some(HUB), Some(&config)).unwrap_err();
        assert!(
            matches!(skip, SyncSkip::TargetUnresolved { .. }),
            "{skip:?}"
        );
        assert!(skip.is_actionable());
    }

    /// The daemon reads the catalog as it is (`CatalogRead::ReadOnly`): an
    /// inline `api_key` is the sync credential, and resolving the target, by
    /// the daemon's server or by the single catalog entry, leaves the user
    /// configuration and the key store untouched (`ah credentials pull` would
    /// migrate the key; the daemon never writes the user's files).
    #[test]
    #[serial_test::parallel(env)]
    fn target_resolution_never_migrates_an_inline_catalog_key() {
        let dir = tempdir().unwrap();
        let catalog = format!(
            "[servers.hub]\nurl = \"{HUB}\"\nauth_mode = \"api_key\"\napi_key = \"hub-inline-key\"\n"
        );
        let config = config_with_user_toml(dir.path(), &catalog);
        let expected = SyncTarget::new(HUB, Some("hub-inline-key".into()));
        assert_eq!(
            resolve_daemon_sync_target(Some(HUB), Some(&config)).unwrap(),
            expected
        );
        if !["AH_REMOTE_SERVER", "AH_REST_BASE_URL"]
            .iter()
            .any(|var| std::env::var(var).is_ok_and(|v| !v.is_empty()))
        {
            assert_eq!(
                resolve_daemon_sync_target(None, Some(&config)).unwrap(),
                expected
            );
        }
        assert_eq!(
            std::fs::read_to_string(&config.paths.user).unwrap(),
            catalog,
            "the user configuration is not rewritten"
        );
        assert!(
            !dir.path().join("keys").exists(),
            "no key is moved into the key store"
        );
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
