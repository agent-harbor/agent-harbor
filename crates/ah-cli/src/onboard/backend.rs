// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLI's implementation of the shared onboarding backend (Fleet-Connect M5).
//!
//! [`ah_core::onboard::connection::OnboardingBackend`] defines what the TUI
//! wizard and, in M6, the REST surface need; `ah-core` cannot reach the
//! enrollment registry, the fleet reconciler or the per-user autostart engine,
//! so this is where those are wired in.
//!
//! Every answer here comes from the same code path the `ah server autostart` /
//! `ah server remote-tasks` commands use. The wizard and the commands must
//! agree about what "enabled" means, and the cheapest way to guarantee that is
//! to have one implementation rather than two that look alike.

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ah_core::onboard::BrowserMigrationResult;
use ah_core::onboard::connection::{
    EnrollmentState, EnrollmentSummary, OnboardingBackend, PlatformConnectionStatus, SignInPrompt,
    VaultSyncSummary,
};
use ah_core::onboard::detection::{onboard_agent_id, services_for_cookie_domains, software_for};
use ah_core::resident::{ModeStatus, ModeUnavailable, ResidentMode, ResidentModes};
use ah_credentials::{AgentSoftware, CredentialsConfig};
use ah_vault::Vault;
use ah_vault_sync_client::{SyncDirection, VaultSyncClient, VaultSyncTransport};
use anyhow::{Context, Result};

use crate::config::ConfigResult;
use crate::credentials::commands::{AgentKind, credentials_config_for};
use crate::credentials::sync::{apply_pulled_objects, sync_pass, with_entry_merger};
use crate::credentials::vault_bridge::{self, BridgeReport, SealAfterStore};
use crate::credentials::vault_unlock::{self, PromptPolicy};
use crate::daemon::modes::{ModeVerb, run_autostart, run_remote_tasks};
use crate::login::session::SessionStore;

/// The default platform this machine signs in to when nothing says otherwise.
const DEFAULT_SERVER: &str = "agent-harbor.com";

/// A configuration this backend either borrowed or loaded.
///
/// `Cow` would do, but it requires `Clone` and `ConfigResult` is deliberately
/// not clonable — two copies could disagree about what the machine is
/// configured to do.
enum ResolvedConfig<'a> {
    Borrowed(&'a ConfigResult),
    Owned(Box<ConfigResult>),
}

impl std::ops::Deref for ResolvedConfig<'_> {
    type Target = ConfigResult;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(config) => config,
            Self::Owned(config) => config,
        }
    }
}

/// How the backend gets at the merged configuration.
///
/// A one-shot command already holds one and lends it. A long-lived server
/// cannot: it outlives any particular load, and `ConfigResult` is not `Clone`,
/// so it re-reads instead. Re-reading is also the more correct answer there —
/// a server running for days should answer from the config as it is now, not
/// as it was at boot.
enum ConfigSource<'a> {
    Borrowed(&'a ConfigResult),
    Reload,
}

pub struct CliOnboardingBackend<'a> {
    config: ConfigSource<'a>,
    /// The outcome of the last vault pull after sign-in. The pull runs on a
    /// background task, so the status endpoint reads it from here.
    vault_sync: Arc<Mutex<Option<VaultSyncSummary>>>,
    /// Loopback base URL of the local REST server hosting this backend, when known.
    local_server_url: Option<String>,
}

impl<'a> CliOnboardingBackend<'a> {
    pub fn new(config: &'a ConfigResult) -> Self {
        Self {
            config: ConfigSource::Borrowed(config),
            vault_sync: Arc::default(),
            local_server_url: None,
        }
    }

    /// A backend that loads the configuration itself, for a caller that cannot
    /// lend one for the backend's whole lifetime.
    pub fn reloading() -> CliOnboardingBackend<'static> {
        CliOnboardingBackend {
            config: ConfigSource::Reload,
            vault_sync: Arc::default(),
            local_server_url: None,
        }
    }

    /// Like [`Self::reloading`], carrying the loopback URL of the local REST
    /// server so post-onboarding third-party session import registers sessions
    /// directly into the running workspace server.
    pub fn reloading_for_server(
        local_server_url: impl Into<String>,
    ) -> CliOnboardingBackend<'static> {
        CliOnboardingBackend {
            config: ConfigSource::Reload,
            vault_sync: Arc::default(),
            local_server_url: Some(local_server_url.into()),
        }
    }

    /// The configuration to answer from.
    ///
    /// A failed reload is reported rather than silently substituted with
    /// defaults: answering "no modes available" because the config could not
    /// be read would be indistinguishable from a machine that genuinely has
    /// none.
    fn config(&self) -> Result<ResolvedConfig<'_>> {
        match &self.config {
            ConfigSource::Borrowed(config) => Ok(ResolvedConfig::Borrowed(config)),
            ConfigSource::Reload => crate::config::load_config(None, None, None)
                .map(|config| ResolvedConfig::Owned(Box::new(config)))
                .context("load the configuration for the onboarding backend"),
        }
    }

    /// The server this machine signs in to: the configured one, else the default.
    fn resolved_server(&self, config: &ConfigResult) -> String {
        config
            .resolved_json
            .get("remote-server")
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(DEFAULT_SERVER)
            .to_owned()
    }

    /// The server this machine signs in to, from the configuration this
    /// backend reads, or the hosted platform when it cannot be read.
    pub fn platform_server(&self) -> String {
        self.config()
            .map(|config| self.resolved_server(&config))
            .unwrap_or_else(|_| DEFAULT_SERVER.to_owned())
    }

    /// The name this machine advertises, preferring what `ah login` recorded.
    fn device_name(&self) -> String {
        hostname_fallback()
    }
}

/// This machine's hostname, or a stable placeholder when the OS will not say.
///
/// Onboarding shows this to the user, so an empty string would be worse than a
/// generic one: "this computer" is at least true.
fn hostname_fallback() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| {
            std::process::Command::new("hostname")
                .reliable_output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "this computer".to_owned())
}

/// The account an access token was minted for, read from its own claims.
///
/// The token is already in hand and already trusted — it is what authenticates
/// this machine — so the claims are decoded without verification purely to put
/// a name on the success panel. A token we cannot parse yields `None` rather
/// than an error: onboarding must not fail because a display string is missing.
pub(crate) fn account_from_access_token(token: &str) -> Option<String> {
    use base64::Engine as _;

    let payload = token.split('.').nth(1)?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&decoded).ok()?;

    // Preference order: what a human recognises first.
    ["email", "preferred_username", "name", "sub"]
        .iter()
        .find_map(|key| claims.get(*key).and_then(|v| v.as_str()))
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
}

/// Pull this account's vault onto the machine right after sign-in.
///
/// The pass is `VaultSyncClient::sync_once(.., Pull)` followed by the same
/// application of pulled objects that `ah credentials sync --pull` runs:
/// agent credentials are written into the registry and managed browser profiles
/// into the profiles directory. Nothing here is fatal. An unreachable relay, a
/// locked vault or a vault awaiting approval from another device comes back in
/// `error`, and the caller's onboarding goes on to import locally.
///
/// The vault is unlocked without a prompt: this runs on a background task that
/// has no terminal, so only the OS keystore, a systemd credential, a passphrase
/// file or `AH_VAULT_PASSPHRASE` can unlock it.
pub async fn sync_account_vault_after_sign_in(
    credentials: &CredentialsConfig,
    server: &str,
    access_token: &str,
) -> VaultSyncSummary {
    match pull_account_vault(credentials, server, access_token).await {
        Ok(summary) => summary,
        Err(error) => VaultSyncSummary {
            synced: false,
            error: Some(format!("{error:#}")),
            ..VaultSyncSummary::default()
        },
    }
}

async fn pull_account_vault(
    credentials: &CredentialsConfig,
    server: &str,
    access_token: &str,
) -> Result<VaultSyncSummary> {
    let credentials_dir = credentials.storage_dir().context("resolve the credentials directory")?;
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        anyhow::bail!(
            "this machine has no vault yet, so there is nothing to pull (run `ah credentials init`)"
        );
    }
    let unlocked = vault_unlock::try_unlock_vault(&mut vault, None, PromptPolicy::Never)?
        .context("the vault is locked: set AH_VAULT_PASSPHRASE or enroll the OS keychain unlock")?;
    let passphrase = unlocked.passphrase().map(str::to_owned);

    let transport = VaultSyncTransport::from_url(server, access_token.to_owned())
        .with_context(|| format!("invalid platform server url: {server}"))?;
    let client = with_entry_merger(VaultSyncClient::new(transport), credentials);

    // What the registry held before the pull: lets materialization tell an
    // untouched local entry from one changed since the last sync.
    let previous = vault_bridge::snapshot_registry_objects(&mut vault)?;
    let report = match client.sync_once(&mut vault, SyncDirection::Pull).await {
        Ok(report) => report,
        Err(error) => {
            vault.lock();
            return Err(anyhow::Error::new(error).context("pull the vault"));
        }
    };
    let applied = apply_pulled_objects(
        &client,
        credentials,
        &mut vault,
        &report,
        &previous,
        passphrase.as_deref(),
    )
    .await;
    let summary = match applied {
        Ok(applied) => {
            // An unchanged browser profile missing on this machine is
            // materialized too, so it is named alongside the pulled objects.
            let candidates: Vec<String> =
                report.pulled.iter().chain(&report.unchanged).cloned().collect();
            let mut summary = summarize_pulled(&mut vault, &candidates, &applied.bridge);
            if let Some(failure) = applied.failure {
                summary.synced = false;
                summary.error = Some(format!("{failure:#}"));
            }
            summary
        }
        Err(error) => {
            vault.lock();
            return Err(error.context("materialize the pulled objects"));
        }
    };
    vault.lock();
    Ok(summary)
}

/// Name what a pull put on this machine: the agents and browser profiles whose
/// objects the bridge materialized, and the AI services their cookies cover.
///
/// A pulled object the bridge did not materialize (skipped, refused, or kept
/// local) is not reported as synced. Its reason goes to `error` instead.
fn summarize_pulled(
    vault: &mut Vault,
    pulled: &[String],
    bridge: &BridgeReport,
) -> VaultSyncSummary {
    let mut summary = VaultSyncSummary {
        synced: true,
        ..VaultSyncSummary::default()
    };
    for id in pulled {
        if let Ok(Some(payload)) = vault_bridge::open_payload(vault, id) {
            let label = vault_bridge::account_label(&payload.account.name, &payload.account.agent);
            if bridge.materialized.contains(&label) {
                if let Some(agent_id) = onboard_agent_id(payload.account.agent) {
                    push_unique(&mut summary.synced_agents, agent_id);
                }
            }
            continue;
        }
        if let Ok(Some(profile)) = vault_bridge::open_browser_profile_payload(vault, id) {
            let label = vault_bridge::browser_profile_label(&profile.profile_name);
            if bridge.materialized.contains(&label) {
                push_unique(&mut summary.synced_browser_profiles, &profile.profile_name);
                let domains: Vec<&str> =
                    profile.cookies.iter().map(|cookie| cookie.domain.as_str()).collect();
                for service in services_for_cookie_domains(domains.iter().copied()) {
                    push_unique(&mut summary.synced_services, service);
                }
            }
        }
    }
    if !bridge.skipped.is_empty() {
        summary.error = Some(bridge.skipped.join("; "));
    }
    summary
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|existing| existing == value) {
        list.push(value.to_owned());
    }
}

/// The platform session this machine holds, as `(server, access token)`.
///
/// The session for `preferred` when there is one, else the first one stored:
/// a user who signed in to a server other than the configured default (the
/// onboarding sign-in takes the server from the request) still has exactly
/// one session, and [`OnboardingBackend::detect_platform_connection`] reads
/// the account from it the same way.
fn platform_session(credentials_dir: &Path, preferred: &str) -> Option<(String, String)> {
    let store = SessionStore::load(&SessionStore::path_in(credentials_dir)).ok()?;
    let entry = store.get(preferred).or_else(|| store.entries().next())?;
    Some((entry.server.clone(), entry.access_token.clone()))
}

/// Seal the managed agent browser profile into this machine's vault.
///
/// `Ok(false)` when this machine has no vault: there is nothing to seal into,
/// and the cookies stay local exactly as before the vault existed. A vault
/// that exists but cannot be unlocked without a prompt is an error, so the
/// caller can say the cookies were not sealed.
///
/// A profile whose cookie database exists without `metadata.json` (cookie
/// migration writes the cookies first) is given the metadata every new
/// profile starts with, because a profile without it cannot be sealed.
pub(crate) fn seal_managed_browser_profile(credentials: &CredentialsConfig) -> Result<bool> {
    let credentials_dir = credentials.storage_dir().context("resolve the credentials directory")?;
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        return Ok(false);
    }
    let profile_name = agent_browser_profiles::resolve_profile_name(None)?;
    let profile_dir = agent_browser_profiles::resolve_profile_dir(None)?;
    if !profile_dir.join(agent_browser_profiles::METADATA_FILE_NAME).is_file() {
        crate::browser::write_new_profile_layout(&profile_name, &profile_dir)?;
    }
    vault_unlock::try_unlock_vault(&mut vault, None, PromptPolicy::Never)?
        .context("the vault is locked: set AH_VAULT_PASSPHRASE or enroll the OS keychain unlock")?;
    let sealed = vault_bridge::seal_browser_profile(&mut vault, &profile_dir)
        .context("seal the managed browser profile");
    vault.lock();
    sealed.map(|_| true)
}

/// Copy the AI service cookies of the browser profile at `source` into the
/// managed agent profile, then seal that profile into the vault.
///
/// Returns the migration result and whether the profile was sealed. Sealing
/// never fails the migration: the cookies are already copied, so a seal that
/// could not happen becomes a warning in the result, and the next
/// `ah credentials push` seals the profile. Nothing is sealed when the
/// migration wrote no cookie.
pub(crate) fn migrate_browser_cookies_and_seal(
    credentials: &CredentialsConfig,
    source: &Path,
) -> Result<(BrowserMigrationResult, bool)> {
    let mut result = ah_core::onboard::migrate_browser_cookies(source)?;
    if result.cookies_written == 0 {
        return Ok((result, false));
    }
    match seal_managed_browser_profile(credentials) {
        Ok(sealed) => Ok((result, sealed)),
        Err(error) => {
            result.warnings.push(format!(
                "the cookies were copied, but the managed profile was not sealed into the vault \
                 ({error:#}); `ah credentials push` seals it later"
            ));
            Ok((result, false))
        }
    }
}

/// Push what onboarding just sealed, when this machine is signed in.
///
/// A machine that is not signed in, has no vault, or cannot unlock it without
/// a prompt keeps the sealed objects for the next `ah credentials push`. The
/// upload is the push's own pass ([`sync_pass`]), so a single-holder login is
/// never uploaded from here either. A failed push is returned to the caller,
/// which logs it: the import or migration itself has already succeeded.
pub(crate) async fn push_sealed_changes(
    credentials: &CredentialsConfig,
    preferred_server: &str,
) -> Result<()> {
    let credentials_dir = credentials.storage_dir().context("resolve the credentials directory")?;
    let Some((server, token)) = platform_session(&credentials_dir, preferred_server) else {
        return Ok(());
    };
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        return Ok(());
    }
    if vault_unlock::try_unlock_vault(&mut vault, None, PromptPolicy::Never)?.is_none() {
        return Ok(());
    }
    let transport = VaultSyncTransport::from_url(&server, token)
        .with_context(|| format!("invalid platform server url: {server}"))?;
    let client = with_entry_merger(VaultSyncClient::new(transport), credentials);
    let result = sync_pass(
        &client,
        &mut vault,
        SyncDirection::Push,
        None,
        &std::collections::BTreeMap::new(),
    )
    .await;
    vault.lock();
    result.map(|_| ()).context("push the vault")
}

/// Translate the enrollment registry's rows into the onboarding summary.
///
/// Only `Auto` rows are considered: operator-installed enrollments are not this
/// machine's answer to "did onboarding connect me", and reporting them here
/// would tell a user who declined remote tasks that they had joined the fleet.
pub(crate) fn summarize_enrollments(
    entries: &[(String, String, Option<String>)],
    policy_denied_marker: &str,
) -> EnrollmentSummary {
    if entries.is_empty() {
        return EnrollmentSummary::none();
    }

    if let Some((_, _, error)) = entries
        .iter()
        .find(|(_, _, error)| error.as_deref().is_some_and(|e| e.contains(policy_denied_marker)))
    {
        return EnrollmentSummary::denied(error.clone().unwrap_or_default());
    }

    // `state` is the registry's own word for the row; map the ones that mean
    // "working" onto the live states and treat anything else as offline, with
    // the row's last error carried through so the panel can say why.
    let (state, error) = entries
        .iter()
        .map(|(_, state, error)| match state.as_str() {
            "connected" | "active" => (EnrollmentState::Connected, None),
            "connecting" | "pending" => (EnrollmentState::Connecting, None),
            other => (
                EnrollmentState::Offline,
                error.clone().or_else(|| Some(other.to_owned())),
            ),
        })
        // The best row wins: one healthy enrollment means the machine is in the
        // fleet even if a stale row alongside it is still erroring.
        .min_by_key(|(state, _)| match state {
            EnrollmentState::Connected => 0,
            EnrollmentState::Connecting => 1,
            _ => 2,
        })
        .unwrap_or((EnrollmentState::None, None));

    EnrollmentSummary {
        state,
        executor_id: None,
        fleet_size: None,
        error,
    }
}

/// Reports the device grant's prompt into a slot the caller reads.
///
/// The flow itself keeps running after the prompt is published — that is the
/// point: the HTTP call returns something to show the user while the grant is
/// still pending.
struct PromptSlot {
    prompt: std::sync::Arc<std::sync::Mutex<Option<SignInPrompt>>>,
}

impl crate::login::device_flow::DeviceFlowReporter for PromptSlot {
    fn prompt(&self, resp: &crate::login::device_flow::DeviceCodeResponse) {
        if let Ok(mut slot) = self.prompt.lock() {
            *slot = Some(SignInPrompt {
                verification_uri: Some(resp.verification_uri.clone()),
                verification_uri_complete: resp.verification_uri_complete.clone(),
                user_code: Some(resp.user_code.clone()),
            });
        }
    }
}

#[async_trait::async_trait]
impl OnboardingBackend for CliOnboardingBackend<'_> {
    async fn start_sign_in(&self, server: Option<&str>) -> Result<SignInPrompt> {
        let config = self.config()?;
        let server = server.map(str::to_owned).unwrap_or_else(|| self.resolved_server(&config));
        let credentials_dir = crate::login::credentials_dir(&config)
            .context("resolve the credentials directory for sign-in")?;

        let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let reporter = PromptSlot {
            prompt: std::sync::Arc::clone(&slot),
        };

        // The grant runs on its own task so this call can answer as soon as
        // there is a code to show. Signing in is one human walking to another
        // device; an HTTP request must not be held open for it.
        let flow_server = server.clone();
        let flow_slot = std::sync::Arc::clone(&slot);
        // A new sign-in reports its own pull, not an earlier attempt's.
        if let Ok(mut previous) = self.vault_sync.lock() {
            *previous = None;
        }
        let vault_slot = Arc::clone(&self.vault_sync);
        let credentials = credentials_config_for(&config)
            .context("resolve the credentials configuration for sign-in")?;
        tokio::spawn(async move {
            let device_name = ah_device_id::resolve_device_name(None);
            let reporter = PromptSlot { prompt: flow_slot };
            // The browser flow is not offered here: this backend answers a
            // REST call, and a PKCE redirect has no window to land in.
            if crate::login::sign_in(
                &flow_server,
                device_name,
                &credentials_dir,
                false,
                &reporter,
            )
            .await
            .is_err()
            {
                return;
            }
            // Signed in: pull the account's vault before the wizard asks about
            // credentials, so synced ones are skipped. The session was written
            // by `sign_in`, so its token is read back from the store.
            let summary = match platform_session(&credentials_dir, &flow_server) {
                Some((server, token)) => {
                    sync_account_vault_after_sign_in(&credentials, &server, &token).await
                }
                None => VaultSyncSummary {
                    error: Some("no platform session was stored after sign-in".to_owned()),
                    ..VaultSyncSummary::default()
                },
            };
            if let Ok(mut slot) = vault_slot.lock() {
                *slot = Some(summary);
            }
        });
        drop(reporter);

        // Wait only for the prompt, never for the approval.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if let Some(prompt) = slot.lock().ok().and_then(|slot| slot.clone()) {
                return Ok(prompt);
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        anyhow::bail!("the server did not issue a device code within 30s")
    }

    async fn detect_platform_connection(&self) -> Result<PlatformConnectionStatus> {
        let config = self.config()?;
        let server = self.resolved_server(&config);
        let device_name = self.device_name();

        let ctx = crate::daemon::modes::reconciliation_context(&config, false)
            .context("resolve this host's fleet inputs for the onboarding connection check")?;
        let signed_in = crate::daemon::modes::platform_session_exists(&ctx);
        if !signed_in {
            return Ok(PlatformConnectionStatus::signed_out(server, device_name));
        }

        let account = crate::login::session::SessionStore::load(&ctx.session_path)
            .ok()
            .and_then(|store| {
                store
                    .get(&server)
                    .or_else(|| store.entries().next())
                    .map(|entry| entry.access_token.clone())
            })
            .as_deref()
            .and_then(account_from_access_token);

        let registry =
            ah_enroll_config::EnrollmentRegistry::load_or_default(&ctx.paths.registry_path())
                .unwrap_or_default();
        let rows: Vec<(String, String, Option<String>)> = registry
            .enrollments
            .iter()
            .filter(|entry| entry.source == ah_enroll_config::EnrollmentSource::Auto)
            .map(|entry| {
                (
                    entry.name.clone(),
                    format!("{:?}", entry.state).to_lowercase(),
                    entry.last_error.clone(),
                )
            })
            .collect();

        let enrollment =
            summarize_enrollments(&rows, crate::server::enrollment_pool::POLICY_DENIED_MARKER);

        let vault_sync = self.vault_sync.lock().ok().and_then(|slot| slot.clone());

        Ok(PlatformConnectionStatus {
            signed_in,
            server,
            account,
            device_name,
            enrollment,
            vault_sync,
        })
    }

    async fn detect_modes(&self) -> Result<ResidentModes> {
        let config = self.config()?;
        let autostart = run_autostart(ModeVerb::Status, &config)
            .map(|report| report.mode_status)
            // A machine whose platform has no non-elevating mechanism is not a
            // failed probe; it is a mode that cannot be offered.
            .unwrap_or_else(|_| ModeStatus::unavailable(ModeUnavailable::UnsupportedPlatform));

        let accept_remote_tasks = run_remote_tasks(ModeVerb::Status, &config)
            .await
            .map(|report| report.mode_status)
            .unwrap_or_else(|_| ModeStatus::unavailable(ModeUnavailable::NotSignedIn));

        Ok(ResidentModes {
            autostart,
            accept_remote_tasks,
            // Not offered by onboarding, and not implemented as switches yet;
            // reported unavailable rather than silently enabled.
            quick_launch_shortcuts: ModeStatus::unavailable(ModeUnavailable::Unmanaged),
            always_on_voice: ModeStatus::unavailable(ModeUnavailable::Unmanaged),
        })
    }

    async fn set_mode(&self, mode: ResidentMode, enabled: bool) -> Result<ResidentModes> {
        let verb = if enabled {
            ModeVerb::Enable
        } else {
            ModeVerb::Disable
        };
        match mode {
            ResidentMode::Autostart => {
                let config = self.config()?;
                let report = run_autostart(verb, &config).context("apply the autostart mode")?;
                // A borrowed configuration was resolved before this write, so
                // a fresh `detect_modes` would read the setting as it was; the
                // mutation's own report is what the machine looks like now.
                let mut modes = self.detect_modes().await?;
                modes.set(ResidentMode::Autostart, report.mode_status);
                return Ok(modes);
            }
            ResidentMode::AcceptRemoteTasks => {
                let config = self.config()?;
                run_remote_tasks(verb, &config)
                    .await
                    .context("apply the accept-remote-tasks mode")?;
            }
            // Refused rather than ignored: silently accepting a mode this
            // build cannot switch would report success for nothing.
            other => anyhow::bail!("{} is not a switchable mode in this build", other.as_str()),
        }
        // Report what the machine actually looks like now, not what was asked
        // for: an `enable` that the platform refused must not read as enabled.
        self.detect_modes().await
    }

    async fn import_credentials(&self, agent: &str, account_name: &str) -> Result<()> {
        let config = self.config()?;
        let credentials = credentials_config_for(&config)?;
        import_agent_credential(
            &credentials,
            agent,
            account_name,
            &self.resolved_server(&config),
        )
        .await
    }

    async fn reauth_provider(
        &self,
        agent: &str,
        account_name: &str,
        browser_profile: &str,
        timeout_seconds: u64,
    ) -> Result<()> {
        let config = self.config()?;
        let credentials = credentials_config_for(&config)?;
        reauth_agent_provider(
            &credentials,
            agent,
            account_name,
            browser_profile,
            timeout_seconds,
            &self.resolved_server(&config),
        )
        .await
    }

    async fn migrate_browser_cookies(&self, source: &Path) -> Result<BrowserMigrationResult> {
        let config = self.config()?;
        let credentials = credentials_config_for(&config)?;
        // The cookies land in the managed profile, which is then sealed so the
        // user's other machines receive them.
        let (result, sealed) = migrate_browser_cookies_and_seal(&credentials, source)?;
        if sealed {
            self.push_after_seal(&config, &credentials).await;
        }
        Ok(result)
    }

    async fn import_third_party_sessions(
        &self,
        agents: &[String],
        local_server_url: Option<&str>,
    ) -> Result<ah_core::onboard::SessionImportTriggerSummary> {
        use clap::ValueEnum as _;

        if agents.is_empty() {
            return Ok(ah_core::onboard::SessionImportTriggerSummary::default());
        }

        let mut parsed_agents = Vec::with_capacity(agents.len());
        let mut normalized_ids = Vec::with_capacity(agents.len());
        for raw in agents {
            let agent = crate::session_file_cmd::SessionFileAgent::value_variants()
                .iter()
                .copied()
                .find(|candidate| candidate.as_str() == raw)
                .ok_or_else(|| {
                    anyhow::anyhow!("unsupported third-party session import agent '{raw}'")
                })?;
            parsed_agents.push(agent);
            normalized_ids.push(agent.as_str().to_string());
        }

        let target_url =
            self.local_server_url.clone().or_else(|| local_server_url.map(str::to_owned));

        let agents_for_task = parsed_agents.clone();
        let target_for_task = target_url.clone();
        let handle = tokio::spawn(async move {
            crate::session_import_upload::run_upload_for_onboarding(
                target_for_task.as_deref(),
                agents_for_task,
            )
            .await
        });

        // Wait briefly so typical/small machines finish synchronously before
        // onboarding hands off to the workspace view, while large machines with
        // hundreds of sessions continue seamlessly in the background without
        // timing out the completion request.
        const SYNC_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
        match tokio::time::timeout(SYNC_GRACE, handle).await {
            Ok(Ok(Ok(report))) => {
                use crate::session_import_upload::SessionAction;
                let count = |action| report.actions.get(&action).copied().unwrap_or_default();
                let imported = count(SessionAction::Created)
                    + count(SessionAction::Appended)
                    + count(SessionAction::Reimported)
                    + count(SessionAction::Resumed);
                let skipped = count(SessionAction::Unchanged) + count(SessionAction::Excluded);
                let failed = report.failed();
                Ok(ah_core::onboard::SessionImportTriggerSummary {
                    triggered: true,
                    in_progress: false,
                    imported,
                    skipped,
                    failed,
                    agents: normalized_ids,
                    error: None,
                })
            }
            Ok(Ok(Err(err))) => Ok(ah_core::onboard::SessionImportTriggerSummary {
                triggered: false,
                in_progress: false,
                imported: 0,
                skipped: 0,
                failed: 0,
                agents: normalized_ids,
                error: Some(format!("{err:#}")),
            }),
            Ok(Err(join_err)) => Ok(ah_core::onboard::SessionImportTriggerSummary {
                triggered: false,
                in_progress: false,
                imported: 0,
                skipped: 0,
                failed: 0,
                agents: normalized_ids,
                error: Some(format!("session import task failed: {join_err}")),
            }),
            Err(_elapsed) => Ok(ah_core::onboard::SessionImportTriggerSummary {
                triggered: true,
                in_progress: true,
                imported: 0,
                skipped: 0,
                failed: 0,
                agents: normalized_ids,
                error: None,
            }),
        }
    }
}

impl CliOnboardingBackend<'_> {
    /// Push what a seal just stored, when signed in. A failed push never fails
    /// the action that sealed: the objects stay in the vault for the next push.
    async fn push_after_seal(&self, config: &ConfigResult, credentials: &CredentialsConfig) {
        push_after_seal_to(credentials, &self.resolved_server(config)).await;
    }
}

/// [`push_sealed_changes`], logging rather than returning a failure: the
/// import, re-authentication or migration that sealed has already succeeded,
/// and the sealed objects stay in the vault for the next push.
async fn push_after_seal_to(credentials: &CredentialsConfig, preferred_server: &str) {
    if let Err(error) = push_sealed_changes(credentials, preferred_server).await {
        tracing::warn!(error = %format!("{error:#}"), "could not push the sealed change");
    }
}

/// Import an agent's local system credential as `account_name`, seal it into
/// the vault and push it when this machine is signed in.
///
/// The one implementation behind `POST /api/onboard/import-credentials` and
/// the TUI wizard's `i` action (User-Onboarding.md § Step 4), so the two
/// surfaces cannot disagree about what an onboarding import does.
pub(crate) async fn import_agent_credential(
    credentials: &CredentialsConfig,
    agent: &str,
    account_name: &str,
    preferred_server: &str,
) -> Result<()> {
    let kind = agent_kind_for_import(agent)?;
    // The import seals the credential into the vault itself.
    crate::credentials::commands::import_for_onboarding(credentials, kind, account_name)
        .await
        .with_context(|| format!("import the {agent} credential as '{account_name}'"))?;
    push_after_seal_to(credentials, preferred_server).await;
    Ok(())
}

/// Re-authenticate `account_name` of `agent` through the provider's web
/// login, seal the new credential and push it when this machine is signed in.
///
/// The one implementation behind `POST /api/onboard/reauth-provider` and the
/// TUI wizard's `a` action (User-Onboarding.md § Step 4).
pub(crate) async fn reauth_agent_provider(
    credentials: &CredentialsConfig,
    agent: &str,
    account_name: &str,
    browser_profile: &str,
    timeout_seconds: u64,
    preferred_server: &str,
) -> Result<()> {
    let software = software_for_onboarding(agent)?;
    // Select the account by agent as well as name, so the login that is
    // re-authenticated is the one sealed below even when two agents have an
    // account of the same name.
    let selector = format!("{}:{account_name}", software.cli_arg());
    crate::credentials::commands::reauth_for_onboarding(
        credentials,
        &selector,
        browser_profile,
        timeout_seconds,
    )
    .await
    .with_context(|| format!("re-authenticate '{account_name}' through the provider"))?;
    // The web login writes the registry entry but not the vault object.
    match vault_bridge::seal_after_store(credentials, account_name, &software, None, None).await {
        SealAfterStore::Sealed(_) | SealAfterStore::KeptLocal => {}
        other => tracing::warn!(
            account = account_name,
            "re-authenticated credential was not sealed: {}",
            vault_bridge::seal_after_store_note(&other)
        ),
    }
    push_after_seal_to(credentials, preferred_server).await;
    Ok(())
}

/// How long `ah onboard` waits for the vault pull it runs before the wizard
/// opens on a machine that is already signed in. The pull is best-effort: a
/// relay that does not answer must not keep the wizard from opening.
const STORED_SESSION_PULL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Pull the account's vault with the platform session this machine already
/// holds, as `ah onboard` does before the wizard opens on a signed-in machine
/// (User-Onboarding.md § Re-Running Behavior).
///
/// `None` when there is no stored session to pull with. Every failure,
/// including a pull that takes longer than [`STORED_SESSION_PULL_TIMEOUT`],
/// is reported in the summary's `error` rather than returned: the wizard
/// opens either way and falls back to local detection.
pub(crate) async fn sync_account_vault_with_stored_session(
    credentials: &CredentialsConfig,
    preferred_server: &str,
) -> Option<VaultSyncSummary> {
    let credentials_dir = match credentials.storage_dir() {
        Ok(dir) => dir,
        Err(error) => {
            return Some(VaultSyncSummary {
                error: Some(format!("resolve the credentials directory: {error:#}")),
                ..VaultSyncSummary::default()
            });
        }
    };
    let (server, token) = platform_session(&credentials_dir, preferred_server)?;
    let pull = sync_account_vault_after_sign_in(credentials, &server, &token);
    Some(
        tokio::time::timeout(STORED_SESSION_PULL_TIMEOUT, pull)
            .await
            .unwrap_or_else(|_| VaultSyncSummary {
                error: Some(format!(
                    "the vault pull did not finish within {}s; `ah credentials pull` retries it",
                    STORED_SESSION_PULL_TIMEOUT.as_secs()
                )),
                ..VaultSyncSummary::default()
            }),
    )
}

/// The software kind an onboarding agent id names.
fn software_for_onboarding(agent: &str) -> Result<AgentSoftware> {
    software_for(agent).with_context(|| format!("unknown agent '{agent}'"))
}

/// The import command an onboarding agent id can be imported with. Agents
/// without a local import path refuse here rather than reporting an import.
fn agent_kind_for_import(agent: &str) -> Result<AgentKind> {
    match software_for_onboarding(agent)? {
        AgentSoftware::Codex => Ok(AgentKind::Codex),
        AgentSoftware::Claude => Ok(AgentKind::Claude),
        AgentSoftware::Gemini => Ok(AgentKind::Gemini),
        AgentSoftware::Opencode => Ok(AgentKind::Opencode),
        AgentSoftware::Copilot => Ok(AgentKind::Copilot),
        AgentSoftware::Amp => Ok(AgentKind::Amp),
        AgentSoftware::Muse => Ok(AgentKind::Muse),
        _ => anyhow::bail!("{agent} has no local credential import"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_with_claims(claims: serde_json::Value) -> String {
        use base64::Engine as _;
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        format!("header.{payload}.signature")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_account_comes_off_the_token_we_already_hold() {
        let token = token_with_claims(serde_json::json!({"email": "user@example.com"}));
        assert_eq!(
            account_from_access_token(&token).as_deref(),
            Some("user@example.com")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_token_without_a_recognisable_claim_yields_no_account_rather_than_an_error() {
        // Onboarding must not fail because a display string is missing.
        let token = token_with_claims(serde_json::json!({"scope": "executor.self_enroll"}));
        assert_eq!(account_from_access_token(&token), None);
        assert_eq!(account_from_access_token("not-a-jwt"), None);
        assert_eq!(account_from_access_token(""), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn email_wins_over_the_opaque_subject() {
        let token =
            token_with_claims(serde_json::json!({"sub": "uuid-1234", "email": "user@example.com"}));
        assert_eq!(
            account_from_access_token(&token).as_deref(),
            Some("user@example.com")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_auto_rows_means_no_enrollment_not_an_offline_one() {
        let summary = summarize_enrollments(&[], "POLICY_DENIED");
        assert_eq!(summary.state, EnrollmentState::None);
        assert!(summary.error.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_policy_denial_outranks_every_other_row() {
        let rows = vec![
            ("a".into(), "connected".into(), None),
            (
                "b".into(),
                "failed".into(),
                Some("POLICY_DENIED: withheld".into()),
            ),
        ];
        let summary = summarize_enrollments(&rows, "POLICY_DENIED");
        assert_eq!(
            summary.state,
            EnrollmentState::Denied,
            "a refusal is the answer even when a stale healthy row sits beside it"
        );
        assert!(summary.error.unwrap().contains("withheld"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn one_healthy_row_beats_a_stale_erroring_one() {
        let rows = vec![
            (
                "stale".into(),
                "failed".into(),
                Some("connection refused".into()),
            ),
            ("live".into(), "connected".into(), None),
        ];
        assert_eq!(
            summarize_enrollments(&rows, "POLICY_DENIED").state,
            EnrollmentState::Connected
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_row_state_reads_as_offline_and_keeps_its_reason() {
        let rows = vec![("x".into(), "wedged".into(), Some("boom".into()))];
        let summary = summarize_enrollments(&rows, "POLICY_DENIED");
        assert_eq!(summary.state, EnrollmentState::Offline);
        assert_eq!(summary.error.as_deref(), Some("boom"));
    }
}

/// The in-process vault relay the `ah credentials` end-to-end suites use. The
/// real relay lives in the commercial platform workspace, so the sync client
/// talks HTTP to this stand-in instead.
#[cfg(test)]
#[path = "../../tests/common/mock_vault_relay.rs"]
mod mock_vault_relay;

#[cfg(test)]
mod vault_sync_tests {
    //! Fakes in this module, and why each is acceptable:
    //!
    //! - [`MockVaultRelay`] stands in for the platform's zero-knowledge vault
    //!   relay. The real relay is not in this workspace, and the object
    //!   endpoints the sync client speaks are the same ones it serves.
    //! - The device grant is not driven. The test calls
    //!   [`sync_account_vault_after_sign_in`], the exact function the sign-in
    //!   task calls once `login::sign_in` has stored the session.
    //! - Device A is a second device built from the same library calls the
    //!   `ah credentials` commands make, not a second `ah` process: sealing and
    //!   pushing are what the other device's pull must find on the relay.
    //!
    //! Everything on device B (the registry, the ledger, the profile directory,
    //! the cookie database) is real files in a temporary directory.

    use super::mock_vault_relay::MockVaultRelay;
    use super::*;
    use ah_credentials::storage::{
        load_registry, read_account_credentials, save_registry, write_account_credentials,
    };
    use ah_credentials::{Account, CredentialKind};
    use browser_credentials_migration::{
        Cookie, CookieExpiry, CookieValue, CookieWriter as _, SameSite,
        chromium::ChromiumCookieStore,
    };
    use chrono::Utc;
    use serde_json::{Value, json};

    const PASS: &str = "backend-sync-test-passphrase";
    const TOKEN: &str = "backend-sync-test-token";

    /// Store one personal agent login in `config`'s registry, unencrypted.
    async fn store_account(config: &CredentialsConfig, account: &Account, credential: &Value) {
        write_account_credentials(config, account, credential, None, None)
            .await
            .expect("write credential");
        let mut registry = load_registry(config).await.expect("load registry");
        registry
            .accounts
            .retain(|a| !(a.name == account.name && a.agent == account.agent));
        registry.accounts.push(account.clone());
        save_registry(config, &registry).await.expect("save registry");
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_sign_in_during_onboarding_pulls_and_materializes_vault_objects() {
        let root = tempfile::tempdir().expect("tempdir");
        let config_a = CredentialsConfig {
            storage_path: Some(root.path().join("a/credentials")),
            ..CredentialsConfig::default()
        };
        let config_b = CredentialsConfig {
            storage_path: Some(root.path().join("b/credentials")),
            ..CredentialsConfig::default()
        };
        let profiles_a = root.path().join("a/profiles");
        let profiles_b = root.path().join("b/profiles");

        // Device A: one Claude login and one managed browser profile holding a
        // Claude session cookie, sealed into its vault and pushed to the relay.
        let relay = MockVaultRelay::start().await;
        let dir_a = config_a.storage_dir().expect("storage dir");
        Vault::open(&dir_a).create(PASS).expect("create vault on device A");
        let mut vault_a = Vault::open(&dir_a);
        vault_a.unlock(PASS).expect("unlock device A");

        let mut account = Account::new("work".to_string(), AgentSoftware::Claude);
        account.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
        let credential = json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-backend-sync-test",
            "token_kind": "setup-token",
            "expires_at": "2027-10-12T00:00:00Z",
        });
        store_account(&config_a, &account, &credential).await;
        let sealed_account = vault_bridge::seal_account(&mut vault_a, &config_a, &account, None)
            .await
            .expect("seal the login on device A");
        assert!(matches!(
            sealed_account,
            vault_bridge::SealOutcome::Sealed(_)
        ));

        let profile_dir_a = profiles_a.join("work-web");
        std::fs::create_dir_all(&profile_dir_a).expect("profile dir");
        agent_browser_profiles::ProfileMetadata {
            schema_version: 2,
            profile_name: "work-web".to_string(),
            description: Some("Synced browser profile".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            created_by: vec!["test".to_string()],
            login_expectations: vec![agent_browser_profiles::LoginExpectation {
                origins: vec!["https://claude.ai".to_string()],
                username: None,
            }],
            ..Default::default()
        }
        .write_to(profile_dir_a.join("metadata.json"))
        .expect("write metadata");
        let chromium_a = profile_dir_a.join("browsers").join("chromium").join("Default");
        std::fs::create_dir_all(&chromium_a).expect("chromium dir");
        ChromiumCookieStore::new(&chromium_a)
            .write_cookies(&[Cookie {
                domain: ".claude.ai".to_string(),
                name: "sessionKey".to_string(),
                path: "/".to_string(),
                value: CookieValue::Plaintext("sk-ant-sid01-backend-sync-test".to_string()),
                expires: CookieExpiry::AtUnixSeconds(Utc::now().timestamp() + 86400),
                secure: true,
                http_only: true,
                same_site: SameSite::Lax,
                created: Utc::now().timestamp(),
                last_accessed: Utc::now().timestamp(),
            }])
            .expect("write cookies");
        vault_bridge::seal_browser_profile(&mut vault_a, &profile_dir_a)
            .expect("seal the browser profile on device A");

        let pushed = VaultSyncClient::new(
            VaultSyncTransport::from_url(&relay.base_url, TOKEN.to_string()).expect("transport"),
        )
        .sync_once(&mut vault_a, SyncDirection::Push)
        .await
        .expect("push device A");
        vault_a.lock();
        assert_eq!(
            pushed.pushed.len(),
            2,
            "both objects reach the relay: {pushed:?}"
        );

        // Device B: the same account, a fresh machine with no registry entry and
        // no profile. It shares device A's wrapped UMK, as a second device does.
        let vault_b_dir = config_b.storage_dir().expect("storage dir B").join("vault");
        std::fs::create_dir_all(&vault_b_dir).expect("vault dir B");
        std::fs::copy(dir_a.join("vault/umk.json"), vault_b_dir.join("umk.json"))
            .expect("share the wrapped UMK");

        // The passphrase reaches the unlock through the environment, the only
        // source a background sign-in task has. The test is serial(env), so no
        // other test reads these variables meanwhile.
        std::env::set_var("AH_VAULT_PASSPHRASE", PASS);
        std::env::set_var("AGENT_BROWSER_PROFILES_DIR", &profiles_b);

        let summary = sync_account_vault_after_sign_in(&config_b, &relay.base_url, TOKEN).await;

        std::env::remove_var("AH_VAULT_PASSPHRASE");
        std::env::remove_var("AGENT_BROWSER_PROFILES_DIR");

        assert!(summary.synced, "the pull must succeed: {summary:?}");
        assert_eq!(summary.error, None, "no object may be skipped: {summary:?}");
        assert_eq!(summary.synced_agents, vec!["claude-code".to_string()]);
        assert_eq!(
            summary.synced_browser_profiles,
            vec!["work-web".to_string()]
        );
        assert_eq!(summary.synced_services, vec!["Claude".to_string()]);

        // The login landed in device B's registry with the same credential.
        let registry_b = load_registry(&config_b).await.expect("load registry B");
        let materialized = registry_b
            .find_account_by_name_and_agent("work", &AgentSoftware::Claude)
            .expect("the pulled login is in accounts.toml on device B");
        let restored = read_account_credentials(&config_b, materialized, None)
            .await
            .expect("read the materialized credential");
        assert_eq!(restored, credential);

        // The browser profile was written into the profiles directory, and its
        // session verifies as authenticated for Claude.
        let profile_dir_b = profiles_b.join("work-web");
        assert!(profile_dir_b.join("metadata.json").is_file());
        let check = agent_browser_profiles_utils::cookie_check::verify_profile_cookies(
            &profile_dir_b,
            &["Claude"],
        );
        assert!(
            check.iter().any(|(svc, status)| svc == "Claude" && status.is_authenticated()),
            "materialized profile must verify as authenticated for Claude: {check:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn onboarding_session_import_catalog_matches_session_file_agents() {
        use clap::ValueEnum as _;
        use std::collections::BTreeSet;

        let cli_ids: BTreeSet<&str> = crate::session_file_cmd::SessionFileAgent::value_variants()
            .iter()
            .map(|agent| agent.as_str())
            .collect();
        let catalog_ids: BTreeSet<&str> = ah_core::onboard::THIRD_PARTY_SESSION_IMPORT_AGENTS
            .iter()
            .map(|agent| agent.id)
            .collect();
        assert_eq!(
            catalog_ids, cli_ids,
            "THIRD_PARTY_SESSION_IMPORT_AGENTS in ah-core must match SessionFileAgent variants 1-to-1"
        );
    }
}
