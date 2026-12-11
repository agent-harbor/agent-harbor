// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Declared (daemon-owned) enrollment: Self-Hosted-Fleet.md §3.2.1.
//!
//! A headless host has nobody to run `ah login`. Its configuration instead
//! declares the enrollment: a `[servers.<name>]` catalog entry with
//! `enroll = true`, `auth_mode = "api_key"` and an `api_key_file`. The per-user
//! daemon then keeps that host signed in and enrolled on its own:
//!
//! * when the session store holds no session for the entry's server, the daemon
//!   performs the same API-key exchange `ah login` performs
//!   ([`crate::login::api_key::exchange_and_store_session`]) and stores the
//!   session; the ordinary reconciliation pass then creates the `auto` row and
//!   self-enrolls (Executor-Enrollment.md §2.4.2);
//! * when a mint is about to happen (no usable SVID) and the stored access
//!   token is expired, or the last attempt failed, the daemon renews the
//!   session first, and exchanges the key again when the renewal is refused;
//! * otherwise nothing: a restart, or a pass that finds a usable SVID, makes no
//!   exchange and no mint.
//!
//! The key file is read on every attempt, so a rotated key is picked up; the key
//! itself never reaches a log line, an error message, the session store or the
//! enrollment registry.
//!
//! The declaration is honoured only by the daemon's own passes
//! ([`DeclaredEnrollments::with_exchange`]). A pass `ah logout` runs in-process
//! still counts a declared row as wanted (so it is not torn down), but never
//! exchanges a key: the daemon, poked right after, does that.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use tracing::{info, warn};

use crate::login::session::SessionStore;

/// The catalog key that opts an entry in (`[servers.<name>] enroll = true`).
pub const ENROLL_KEY: &str = "enroll";

/// One valid declaration: an enabled API-key catalog entry with `enroll = true`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredEnrollment {
    /// The `[servers.<name>]` name, for messages.
    pub catalog_name: String,
    /// The entry's `url`: the server the session is stored under and the
    /// enrollment name is derived from, exactly as `ah login --server <name>`.
    pub url: String,
    /// The entry's `api_key_file`, as written (`~` is expanded when read).
    pub api_key_file: PathBuf,
}

impl DeclaredEnrollment {
    /// Read the API key, trimmed. An unreadable or empty file is an error that
    /// names the file and never contains its contents.
    pub fn read_api_key(&self) -> Result<String, String> {
        read_api_key_file(&self.catalog_name, &self.api_key_file)
    }

    /// Size and modification time of the key file, so a rotated key can cut a
    /// retry wait short. `None` when the file cannot be inspected.
    pub fn key_stamp(&self) -> Option<(u64, SystemTime)> {
        let meta = std::fs::metadata(key_path(&self.api_key_file)).ok()?;
        Some((meta.len(), meta.modified().ok()?))
    }
}

/// Read the API key in `file` (a declaration's `api_key_file`), trimmed. An
/// unreadable or empty file is an error that names the server and the file
/// and never contains its contents. Shared by the declared enrollment and the
/// declared vault join (§3.2.2), so both read the key the same way.
pub(crate) fn read_api_key_file(catalog_name: &str, file: &Path) -> Result<String, String> {
    let path = key_path(file);
    let text = std::fs::read_to_string(&path).map_err(|err| {
        format!(
            "server '{catalog_name}': cannot read api_key_file '{}': {}",
            path.display(),
            err.kind()
        )
    })?;
    let key = text.trim();
    if key.is_empty() {
        return Err(format!(
            "server '{catalog_name}': api_key_file '{}' is empty",
            path.display()
        ));
    }
    Ok(key.to_string())
}

/// A key file with a leading `~/` expanded against `HOME`, as
/// `ServerEntry::resolve_api_key` expands it.
fn key_path(file: &Path) -> PathBuf {
    match file.strip_prefix("~") {
        Ok(rest) => match std::env::var_os("HOME").filter(|home| !home.is_empty()) {
            Some(home) => PathBuf::from(home).join(rest),
            None => file.to_path_buf(),
        },
        Err(_) => file.to_path_buf(),
    }
}

/// A catalog entry that sets `enroll` but cannot be honoured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclarationError {
    /// The `[servers.<name>]` name.
    pub catalog_name: String,
    /// The entry's `url`, when it has a usable one: the enrollment row the
    /// diagnostic is recorded on.
    pub url: Option<String>,
    /// What is wrong, naming keys and never values.
    pub message: String,
}

/// Every declaration of the merged configuration, valid or not.
///
/// Cheap to clone; clones share the exchange state.
#[derive(Clone, Default)]
pub struct DeclaredEnrollments {
    /// The valid declarations, in catalog-name order.
    pub entries: Vec<DeclaredEnrollment>,
    /// The entries that set `enroll` and cannot be honoured.
    pub errors: Vec<DeclarationError>,
    /// The `[servers.<name>] join_vault = true` declaration, if exactly one
    /// valid entry makes it (Self-Hosted-Fleet.md §3.2.2).
    pub vault_join: Option<super::vault_join::DeclaredVaultJoin>,
    /// The entries that declare a vault join and cannot be honoured.
    pub vault_join_errors: Vec<DeclarationError>,
    /// Present only in the per-user daemon: the authority to exchange keys
    /// and to join the vault.
    exchange: Option<Arc<ExchangeState>>,
}

impl std::fmt::Debug for DeclaredEnrollments {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeclaredEnrollments")
            .field("entries", &self.entries)
            .field("errors", &self.errors)
            .field("vault_join", &self.vault_join)
            .field("vault_join_errors", &self.vault_join_errors)
            .field("exchanges", &self.exchange.is_some())
            .finish()
    }
}

/// What the daemon remembers between passes.
struct ExchangeState {
    /// Where the session store lives.
    credentials_dir: PathBuf,
    /// Servers whose last attempt failed: the next pass that needs a token
    /// renews (or re-exchanges) even an unexpired one, because the failure may
    /// have been the server refusing it.
    failed: Mutex<BTreeSet<String>>,
    /// The declared vault join's schedule and pass lock (§3.2.2).
    vault_join: super::vault_join::Runner,
}

/// The layers a declaration is read from: the machine's, the account's managed
/// file, and the user's own. Never a repository's, a workspace's or the
/// environment's: a declaration names a key file and a server to send the key
/// to, and a cloned repository must not be able to choose either.
const HOST_SCOPES: [config_core::Scope; 3] = [
    config_core::Scope::System,
    config_core::Scope::Managed,
    config_core::Scope::User,
];

/// The `[servers]` table of the host layers ([`HOST_SCOPES`]) of `config`,
/// merged key by key in precedence order, as `{ "servers": { … } }`.
///
/// What a declaration is read from, and what `ah login` / `ah logout` resolve a
/// catalog name against beyond the user file, so a managed entry resolves
/// without a repository layer being able to redirect one.
pub fn host_servers_document(config: &crate::config::ConfigResult) -> serde_json::Value {
    let mut document = serde_json::json!({});
    for layer in config.effective.layers() {
        if !HOST_SCOPES.iter().any(|scope| scope.policy_tag() == layer.scope.tag) {
            continue;
        }
        if let Some(servers) = layer.document.get("servers") {
            config_core::merge::merge_two_json(
                &mut document,
                serde_json::json!({ "servers": servers.clone() }),
            );
        }
    }
    document
}

impl DeclaredEnrollments {
    /// The declarations of `config`'s host layers ([`host_servers_document`]).
    ///
    /// Under a test run a declaration of a server off this host is not an
    /// entry but an error ([`Self::refusing_servers_off_host_under_test`]).
    pub fn from_config(config: &crate::config::ConfigResult) -> Self {
        Self::from_resolved(&host_servers_document(config)).refusing_servers_off_host_under_test()
    }

    /// Under a test run, turn every declaration (and a vault join) of a server
    /// off this host into an error, so the daemon neither signs in to it nor
    /// joins its vault, and reports why (`super::test_isolation`). A no-op
    /// outside a test run.
    pub fn refusing_servers_off_host_under_test(mut self) -> Self {
        let mut kept = Vec::with_capacity(self.entries.len());
        for entry in std::mem::take(&mut self.entries) {
            match super::test_isolation::refusal_under_test(&entry.url) {
                Some(message) => {
                    tracing::warn!(
                        component = "ah-fleet-reconcile",
                        server = %entry.url,
                        "{message}"
                    );
                    self.errors.push(DeclarationError {
                        catalog_name: entry.catalog_name,
                        url: Some(entry.url),
                        message,
                    });
                }
                None => kept.push(entry),
            }
        }
        self.entries = kept;
        if let Some(join) = self.vault_join.take() {
            match super::test_isolation::refusal_under_test(&join.url) {
                Some(message) => {
                    tracing::warn!(component = "ah-fleet-reconcile", server = %join.url, "{message}");
                    self.vault_join_errors.push(DeclarationError {
                        catalog_name: join.catalog_name.clone(),
                        url: Some(join.url.clone()),
                        message,
                    });
                }
                None => self.vault_join = Some(join),
            }
        }
        self
    }

    /// Parse the declarations out of a document's `servers` table. The
    /// production callers pass [`host_servers_document`]; tests pass a
    /// document of their own.
    pub fn from_resolved(resolved_json: &serde_json::Value) -> Self {
        let mut declared = Self::default();
        let Some(servers) = resolved_json.get("servers").and_then(serde_json::Value::as_object)
        else {
            return declared;
        };
        let servers: BTreeMap<&String, &serde_json::Value> = servers.iter().collect();
        for (name, value) in &servers {
            match parse_declaration(name, value) {
                Ok(Some(entry)) => declared.entries.push(entry),
                Ok(None) => {}
                Err(error) => declared.errors.push(error),
            }
        }
        let (vault_join, vault_join_errors) = super::vault_join::parse_declarations(&servers);
        declared.vault_join = vault_join;
        declared.vault_join_errors = vault_join_errors;
        declared
    }

    /// Give these declarations the authority to exchange keys: the per-user
    /// daemon's context only.
    pub fn with_exchange(mut self, credentials_dir: PathBuf) -> Self {
        self.exchange = Some(Arc::new(ExchangeState {
            credentials_dir,
            failed: Mutex::new(BTreeSet::new()),
            vault_join: super::vault_join::Runner::default(),
        }));
        self
    }

    /// Whether the configuration declares a vault join (valid or not).
    pub fn declares_vault_join(&self) -> bool {
        self.vault_join.is_some() || !self.vault_join_errors.is_empty()
    }

    /// Whether a scheduled pass of the declared vault join is due: never on a
    /// host that settled as a device, else every [`super::vault_join::PENDING_POLL`]
    /// while a request waits and on the failure backoff otherwise. Always
    /// false without the daemon's authority.
    pub fn vault_join_due(&self) -> bool {
        match &self.exchange {
            Some(state) if self.declares_vault_join() => {
                state.vault_join.due(&state.credentials_dir)
            }
            _ => false,
        }
    }

    /// Whether a declared vault join has not settled yet (no pass found this
    /// host a device of its vault): what holds the daemon up while it waits.
    pub fn vault_join_unsettled(&self) -> bool {
        match &self.exchange {
            Some(state) if self.vault_join.is_some() => state.vault_join.unsettled(),
            _ => false,
        }
    }

    /// Run one pass of the declared vault join with the passphrase of the
    /// daemon's environment (`AH_VAULT_PASSPHRASE_FILE`, §3.2.1 "Vault").
    /// See [`Self::run_vault_join_with`].
    pub async fn run_vault_join(&self, force: bool) -> super::vault_join::VaultJoinOutcome {
        self.run_vault_join_with(ah_vault::require_passphrase_from_environment(), force)
            .await
    }

    /// Run one pass of the declared vault join (Self-Hosted-Fleet.md §3.2.2)
    /// with `passphrase`, or the reason there is none. `force` runs it before
    /// its scheduled time (a daemon start, an `ah` poke); a host that settled
    /// as a device is never passed again while its vault files are
    /// unchanged. A no-op without the daemon's authority or a declaration.
    pub async fn run_vault_join_with(
        &self,
        passphrase: Result<String, String>,
        force: bool,
    ) -> super::vault_join::VaultJoinOutcome {
        let Some(state) = &self.exchange else {
            return super::vault_join::VaultJoinOutcome::NotDue;
        };
        if !self.declares_vault_join() {
            return super::vault_join::VaultJoinOutcome::NotDue;
        }
        Box::pin(state.vault_join.run(
            self.vault_join.as_ref(),
            &self.vault_join_errors,
            &state.credentials_dir,
            passphrase,
            force,
        ))
        .await
    }

    /// Keep the exchange state of `previous` (the backoff memory) while taking
    /// the declarations of a re-read configuration.
    pub fn refreshed_from(self, previous: &Self) -> Self {
        Self {
            exchange: previous.exchange.clone(),
            ..self
        }
    }

    /// Whether this context may exchange keys.
    pub fn exchanges(&self) -> bool {
        self.exchange.is_some()
    }

    /// Whether anything is declared at all (valid or not).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.errors.is_empty()
    }

    /// The declaration for `url`, ignoring a trailing slash.
    pub fn find(&self, url: &str) -> Option<&DeclaredEnrollment> {
        let wanted = url.trim_end_matches('/');
        self.entries.iter().find(|entry| entry.url.trim_end_matches('/') == wanted)
    }

    /// Make sure the session store holds a session `decl`'s enrollment can use.
    ///
    /// `needs_token` is whether this pass is about to mint (no usable SVID and
    /// no redeemable capability is staged). Without it, an existing session is
    /// left alone whatever its age: the enrollment runs on its SVID, and the
    /// whole point is to make no exchange and no mint on a restart.
    ///
    /// Returns `Ok(true)` when it exchanged the key for a new session. A no-op
    /// without exchange authority.
    pub async fn ensure_session(
        &self,
        decl: &DeclaredEnrollment,
        session_path: &Path,
        needs_token: bool,
    ) -> Result<bool, String> {
        let Some(state) = &self.exchange else {
            return Ok(false);
        };
        let result = state.ensure_session(decl, session_path, needs_token).await;
        let mut failed = state.failed.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match &result {
            Ok(_) => {
                failed.remove(&decl.url);
            }
            Err(_) => {
                failed.insert(decl.url.clone());
            }
        }
        result
    }

    /// Record that this pass failed for `url` after the session step (the mint
    /// was refused), so the next pass renews the token before minting again.
    pub fn note_failure(&self, url: &str) {
        if let Some(state) = &self.exchange {
            state
                .failed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(url.to_string());
        }
    }
}

impl ExchangeState {
    async fn ensure_session(
        &self,
        decl: &DeclaredEnrollment,
        session_path: &Path,
        needs_token: bool,
    ) -> Result<bool, String> {
        let store = SessionStore::load(session_path)
            .map_err(|err| format!("load the session store: {err:#}"))?;
        let Some(existing) = store.find_for_url(&decl.url).cloned() else {
            self.exchange(decl).await?;
            return Ok(true);
        };
        if !needs_token {
            return Ok(false);
        }
        let now = chrono::Utc::now().timestamp();
        let previously_failed = self
            .failed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&decl.url);
        if !existing.is_effectively_expired(now) && !previously_failed {
            return Ok(false);
        }
        let renewal = crate::login::renewal::StoredSessionRenewal::new(
            existing.server.clone(),
            self.credentials_dir.clone(),
            decl.catalog_name.clone(),
        );
        match renewal.renew_access_token(None).await {
            Ok(_) => Ok(false),
            Err(reason) => {
                info!(
                    component = "ah-fleet-declared",
                    server = %decl.url,
                    reason = %reason,
                    "the declared enrollment's session could not be renewed; exchanging its API key again"
                );
                self.exchange(decl).await?;
                Ok(true)
            }
        }
    }

    /// Read the key file and exchange it. The error names the server and the
    /// file, never the key.
    async fn exchange(&self, decl: &DeclaredEnrollment) -> Result<(), String> {
        let api_key = decl.read_api_key()?;
        let device_name = ah_device_id::resolve_device_name(None);
        let outcome = tokio::time::timeout(
            EXCHANGE_TIMEOUT,
            crate::login::api_key::exchange_and_store_session(
                &decl.url,
                &api_key,
                device_name,
                &self.credentials_dir,
            ),
        )
        .await;
        drop(api_key);
        match outcome {
            Ok(Ok(_)) => {
                info!(
                    component = "ah-fleet-declared",
                    server = %decl.url,
                    catalog_name = %decl.catalog_name,
                    "signed in with the declared API key"
                );
                Ok(())
            }
            Ok(Err(err)) => Err(format!(
                "server '{}': API-key sign-in failed: {err:#}",
                decl.catalog_name
            )),
            Err(_) => Err(format!(
                "server '{}': API-key sign-in timed out after {}s",
                decl.catalog_name,
                EXCHANGE_TIMEOUT.as_secs()
            )),
        }
    }
}

/// Bound on one exchange, for the same reason as the mint's: the pass runs on a
/// task the daemon's shutdown waits on.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(45);

/// Parse one catalog entry. `Ok(None)` when it does not opt in (no `enroll`,
/// `enroll = false`, or the entry is disabled).
fn parse_declaration(
    name: &str,
    value: &serde_json::Value,
) -> Result<Option<DeclaredEnrollment>, DeclarationError> {
    let url = value
        .get("url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
        .map(str::to_string);
    let fail = |message: String| DeclarationError {
        catalog_name: name.to_string(),
        url: url.clone(),
        message: format!("server '{name}': {message} (Self-Hosted-Fleet.md §3.2.1)"),
    };
    match value.get(ENROLL_KEY) {
        None | Some(serde_json::Value::Bool(false)) => return Ok(None),
        Some(serde_json::Value::Bool(true)) => {}
        Some(_) => return Err(fail("`enroll` must be a boolean".to_string())),
    }
    // Fixed text, never serde's: its messages quote the offending value, and
    // a catalog entry may hold an inline key.
    let entry: ServerEntry = serde_json::from_value(value.clone())
        .map_err(|_| fail("the catalog entry does not parse".to_string()))?;
    if !entry.enabled {
        return Ok(None);
    }
    if entry.auth_mode != ServerAuthMode::ApiKey {
        return Err(fail(
            "`enroll = true` requires `auth_mode = \"api_key\"`".to_string(),
        ));
    }
    if entry.api_key.is_some() {
        return Err(fail(
            "`enroll = true` does not accept an inline `api_key`; put the key in a file and \
             name it with `api_key_file`"
                .to_string(),
        ));
    }
    let Some(api_key_file) = entry.api_key_file.clone().filter(|p| !p.as_os_str().is_empty())
    else {
        return Err(fail("`enroll = true` requires `api_key_file`".to_string()));
    };
    entry.validate().map_err(fail)?;
    Ok(Some(DeclaredEnrollment {
        catalog_name: name.to_string(),
        url: entry.url.trim().to_string(),
        api_key_file,
    }))
}

/// How often the daemon's retry loop looks at the declared enrollments.
const RETRY_TICK: Duration = Duration::from_secs(15);
/// The first retry delay after a pass that left a declared enrollment unsettled.
const RETRY_BASE: Duration = Duration::from_secs(30);
/// The longest retry delay.
const RETRY_MAX: Duration = Duration::from_secs(30 * 60);

/// The next retry delay after one more unsettled pass.
pub(crate) fn next_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(RETRY_MAX)
}

/// The retry delay after a pass that left a declared enrollment unsettled.
///
/// A pass prompted by a changed key file starts the schedule over, as a daemon
/// start does: the next retry is [`RETRY_BASE`] away, whatever the delay had
/// grown to under the previous key. Any other pass doubles the delay.
pub(crate) fn backoff_after_unsettled_pass(current: Duration, key_rotated: bool) -> Duration {
    if key_rotated {
        RETRY_BASE
    } else {
        next_backoff(current)
    }
}

/// Whether some declared enrollment is not yet settled: it has no session, or
/// it has neither a usable SVID nor a redeemable capability. A settled one
/// needs no pass at all.
pub(crate) fn needs_attention(ctx: &super::FleetContext) -> bool {
    if !ctx.accept_remote_tasks || ctx.declared.entries.is_empty() {
        return false;
    }
    let store = SessionStore::load(&ctx.session_path).unwrap_or_default();
    let registry =
        ah_enroll_config::EnrollmentRegistry::load_or_default(&ctx.paths.registry_path())
            .unwrap_or_default();
    ctx.declared.entries.iter().any(|decl| {
        let Ok(name) = crate::enroll::derive_name_from_server(&decl.url) else {
            return false;
        };
        if registry.get(&name).is_some_and(|row| !row.is_daemon_owned()) {
            return false;
        }
        store.find_for_url(&decl.url).is_none() || super::needs_mint(&ctx.paths, &name)
    })
}

/// The daemon's retry loop for declared enrollments.
///
/// Passes run on daemon start and whenever `ah` pokes the daemon; this loop
/// adds the retries a headless host needs when the first attempt fails (the hub
/// was down, the key was wrong). It runs a pass only while a declared
/// enrollment is unsettled ([`needs_attention`]), waits longer after every pass
/// that leaves one unsettled (from [`RETRY_BASE`] doubling to [`RETRY_MAX`]),
/// and starts over at once when a key file changes, so a rotated key is tried
/// without waiting out the backoff. Each pass re-reads the host configuration
/// for `daemon.accept-remote-tasks` and the declarations.
///
/// The same loop runs the declared vault join's passes (Self-Hosted-Fleet.md
/// §3.2.2) on that join's own schedule.
pub async fn maintain(
    mut ctx: super::FleetContext,
    pool: Arc<crate::server::enrollment_pool::EnrollmentPool>,
) {
    let mut backoff = RETRY_BASE;
    let mut next_pass = tokio::time::Instant::now() + RETRY_BASE;
    let mut stamps = key_stamps(&ctx);
    loop {
        tokio::time::sleep(RETRY_TICK).await;
        // The declared vault join (§3.2.2) keeps a schedule of its own: every
        // 30 s while a request waits for its approval, the failure backoff
        // otherwise, and nothing once this host is a device of its vault. Its
        // pass never waits for the approval (it asks the relay once) and is
        // bounded by its own timeout, so it delays the enrollment's retry
        // below by at most that much.
        if ctx.declared.vault_join_due() {
            ctx.refresh_from_host_config();
            ctx.declared.run_vault_join(false).await;
        }
        let now = tokio::time::Instant::now();
        let current = key_stamps(&ctx);
        let rotated = current != stamps;
        stamps = current;
        if !needs_attention(&ctx) {
            backoff = RETRY_BASE;
            next_pass = now + RETRY_BASE;
            continue;
        }
        if now < next_pass && !rotated {
            continue;
        }
        if rotated {
            info!(
                component = "ah-fleet-declared",
                "a declared API key file changed; retrying the declared enrollment now"
            );
        }
        ctx.refresh_from_host_config();
        super::reconcile_never_failing(&ctx, Some(&pool)).await;
        if needs_attention(&ctx) {
            backoff = backoff_after_unsettled_pass(backoff, rotated);
            warn!(
                component = "ah-fleet-declared",
                retry_in_secs = backoff.as_secs(),
                "a declared fleet enrollment is not established yet; see `ah login status`"
            );
        } else {
            backoff = RETRY_BASE;
        }
        next_pass = tokio::time::Instant::now() + backoff;
    }
}

fn key_stamps(ctx: &super::FleetContext) -> Vec<Option<(u64, SystemTime)>> {
    ctx.declared.entries.iter().map(DeclaredEnrollment::key_stamp).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(servers: serde_json::Value) -> DeclaredEnrollments {
        DeclaredEnrollments::from_resolved(&json!({ "servers": servers }))
    }

    fn only_error(declared: &DeclaredEnrollments) -> &DeclarationError {
        assert!(declared.entries.is_empty(), "{declared:?}");
        assert_eq!(declared.errors.len(), 1, "{declared:?}");
        &declared.errors[0]
    }

    #[test]
    fn a_complete_declaration_parses() {
        let declared = parse(json!({
            "hub": {
                "url": "https://hub.example:39030",
                "auth_mode": "api_key",
                "api_key_file": "/run/keys/hub",
                "enroll": true,
            },
            "other": { "url": "https://other.example", "auth_mode": "api_key", "api_key_file": "/k" },
        }));
        assert!(declared.errors.is_empty(), "{declared:?}");
        assert_eq!(
            declared.entries,
            vec![DeclaredEnrollment {
                catalog_name: "hub".to_string(),
                url: "https://hub.example:39030".to_string(),
                api_key_file: PathBuf::from("/run/keys/hub"),
            }]
        );
        assert!(declared.find("https://hub.example:39030/").is_some());
        assert!(!declared.exchanges(), "only the daemon may exchange");
    }

    #[test]
    fn the_kebab_case_spellings_are_accepted() {
        let declared = parse(json!({
            "hub": { "url": "https://hub.example", "auth-mode": "api_key",
                     "api-key-file": "~/hub.key", "enroll": true },
        }));
        assert_eq!(declared.entries.len(), 1, "{declared:?}");
    }

    #[test]
    fn enroll_false_absent_or_disabled_is_not_a_declaration() {
        for entry in [
            json!({ "url": "https://h.example", "auth_mode": "api_key", "api_key_file": "/k", "enroll": false }),
            json!({ "url": "https://h.example", "auth_mode": "api_key", "api_key_file": "/k" }),
            json!({ "url": "https://h.example", "auth_mode": "api_key", "api_key_file": "/k",
                    "enroll": true, "enabled": false }),
        ] {
            let declared = parse(json!({ "hub": entry }));
            assert!(declared.is_empty(), "{declared:?}");
        }
    }

    #[test]
    fn enroll_without_an_api_key_file_is_refused() {
        let declared = parse(json!({
            "hub": { "url": "https://hub.example", "auth_mode": "api_key", "enroll": true },
        }));
        let error = only_error(&declared);
        assert!(
            error.message.contains("requires `api_key_file`"),
            "{error:?}"
        );
        assert_eq!(error.url.as_deref(), Some("https://hub.example"));
    }

    #[test]
    fn enroll_with_an_inline_key_is_refused_without_quoting_it() {
        let declared = parse(json!({
            "hub": { "url": "https://hub.example", "auth_mode": "api_key",
                     "api_key": "inline-secret-value", "api_key_file": "/k", "enroll": true },
        }));
        let error = only_error(&declared);
        assert!(error.message.contains("inline `api_key`"), "{error:?}");
        assert!(!format!("{error:?}").contains("inline-secret-value"));
    }

    #[test]
    fn enroll_with_another_auth_mode_is_refused() {
        let declared = parse(json!({
            "hub": { "url": "https://hub.example", "auth_mode": "header", "enroll": true },
        }));
        assert!(only_error(&declared).message.contains("auth_mode = \"api_key\""));
    }

    #[test]
    fn a_non_boolean_enroll_or_an_unparseable_entry_is_refused_without_quoting_values() {
        let declared = parse(json!({
            "hub": { "url": "https://hub.example", "auth_mode": "api_key",
                     "api_key_file": "/k", "enroll": "yes" },
        }));
        assert!(only_error(&declared).message.contains("must be a boolean"));

        let declared = parse(json!({
            "hub": { "url": "https://hub.example", "auth_mode": "secret-mode-value",
                     "enroll": true },
        }));
        let error = only_error(&declared);
        assert!(error.message.contains("does not parse"), "{error:?}");
        assert!(!error.message.contains("secret-mode-value"), "{error:?}");
    }

    #[test]
    fn a_bad_url_is_refused() {
        let declared = parse(json!({
            "hub": { "url": "hub.example", "auth_mode": "api_key", "api_key_file": "/k",
                     "enroll": true },
        }));
        let error = only_error(&declared);
        assert!(error.url.is_none());
        assert!(error.message.contains("http://"), "{error:?}");
    }

    #[test]
    fn the_key_file_is_trimmed_and_an_empty_one_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hub.key");
        let decl = DeclaredEnrollment {
            catalog_name: "hub".to_string(),
            url: "https://hub.example".to_string(),
            api_key_file: path.clone(),
        };
        let missing = decl.read_api_key().expect_err("a missing file is an error");
        assert!(missing.contains("cannot read api_key_file"), "{missing}");

        std::fs::write(&path, "  key-material-value\n").expect("write key");
        assert_eq!(decl.read_api_key().as_deref(), Ok("key-material-value"));

        std::fs::write(&path, " \n\t\n").expect("write key");
        let empty = decl.read_api_key().expect_err("an empty file is an error");
        assert!(empty.contains("is empty"), "{empty}");
        assert!(!empty.contains("key-material-value"));
    }

    #[test]
    fn the_retry_delay_doubles_and_is_capped() {
        assert_eq!(next_backoff(RETRY_BASE), Duration::from_secs(60));
        let mut delay = RETRY_BASE;
        for _ in 0..20 {
            delay = next_backoff(delay);
        }
        assert_eq!(delay, RETRY_MAX);
    }

    #[test]
    fn a_changed_key_file_restarts_the_retry_schedule() {
        assert_eq!(backoff_after_unsettled_pass(RETRY_MAX, true), RETRY_BASE);
        assert_eq!(backoff_after_unsettled_pass(RETRY_MAX, false), RETRY_MAX);
        assert_eq!(
            backoff_after_unsettled_pass(RETRY_BASE, false),
            Duration::from_secs(60)
        );
    }
}
