// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials refresh <codex-account>`: OAuth refresh for stored Codex accounts
//! (CXR M2, `specs/Codex-OAuth-Refresh.md`).
//!
//! The protocol and state machine live in `ah_credentials::codex_oauth` and
//! `ah_credentials::codex_refresh`. This module connects them to the two stores:
//!
//! - **Custody record in the vault.** Each record is a named service object in the
//!   fleet vault (`svc_<account>_codex-oauth`), so the vault's existing sync carries
//!   it to the high-mem store. Pending write-ahead records use a second object.
//! - **Registry copy.** After a rotation the registry's `auth.json` payload is
//!   rewritten, so the local copy never keeps a spent refresh token.
//!
//! It also owns the O2 policy: browser form automation is off for Codex unless
//! `credentials.codex.form-automation` is set, and [`guard_form_login`] enforces that
//! at every entry point that would type a credential.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout.

use std::path::Path;
use std::sync::{Arc, Mutex};

use ah_credentials::codex_account::{
    CodexAccountRecord, CodexRecordError, CodexRecordStore, RecordSlots, Slot,
};
use ah_credentials::codex_oauth::{
    TokenEndpoint, apply_to_auth_json, build_http_client, record_from_auth_json,
};
use ah_credentials::codex_refresh::{RefreshOutcome, RefreshPolicy, refresh_account};
use ah_credentials::codex_schedule::{CodexScheduler, TickEvent};
use ah_credentials::storage::{read_account_credentials, write_account_credentials};
use ah_credentials::{Account, AccountRegistry, AgentSoftware, CredentialsConfig};
use ah_vault::Vault;
use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde_json::json;
use tracing::warn;

/// Service name of the committed custody record in the vault.
pub const RECORD_SERVICE: &str = "codex-oauth";
/// Service name of the write-ahead pending record in the vault.
pub const PENDING_SERVICE: &str = "codex-oauth-pending";
/// Environment variable carrying the vault passphrase (after the flag).
const VAULT_PASSPHRASE_ENV: &str = "AH_VAULT_PASSPHRASE";

/// Refuses browser form-login automation for a Codex account unless the operator has
/// enabled it (`credentials.codex.form-automation`, default off; O2). Call before any
/// step that would type a username, password or 2FA code into a provider page.
pub fn guard_form_login(config: &CredentialsConfig, agent: AgentSoftware) -> Result<()> {
    if agent == AgentSoftware::Codex && !config.codex.form_automation {
        bail!(
            "browser form-login automation is disabled for Codex accounts \
             (credentials.codex.form-automation is off). Refresh with \
             `ah credentials refresh <account>`, which uses the OAuth grant."
        );
    }
    Ok(())
}

/// Whether the named registry account is a Codex account. An unknown name is `false`,
/// so the caller's existing not-found handling still runs.
pub async fn account_is_codex(config: &CredentialsConfig, identifier: &str) -> Result<bool> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    Ok(registry
        .find_account(identifier)
        .await
        .is_some_and(|a| a.agent == AgentSoftware::Codex))
}

/// Custody slots held in the fleet vault. The vault seals every object, so this
/// backend never handles plaintext at rest.
///
/// The record is sealed exactly like any other vault service credential. The
/// `SecretTier::TwoFactor` label applies to audit events only; it adds no storage
/// protection and the vault does not read it (`specs/Codex-OAuth-Refresh.md`, § Tier label).
pub struct VaultSlots {
    vault: Arc<Mutex<Vault>>,
}

impl VaultSlots {
    /// Opens and unlocks the vault in `credentials_dir`.
    pub fn unlock(credentials_dir: &Path, passphrase: &str) -> Result<Self> {
        let mut vault = Vault::open(credentials_dir.to_path_buf());
        if !vault.is_initialized() {
            bail!("no vault on this device (run `ah login` first)");
        }
        vault.unlock(passphrase).context("unlock the vault for Codex custody")?;
        Ok(Self {
            vault: Arc::new(Mutex::new(vault)),
        })
    }

    /// Wraps a vault the caller already unlocked (the daemon's sync pass). The vault is
    /// handed back by [`VaultSlots::into_vault`] once the store is dropped, so the same
    /// instance keeps its sync-state ledger.
    pub fn from_unlocked(vault: Vault) -> Self {
        Self {
            vault: Arc::new(Mutex::new(vault)),
        }
    }

    /// Shares the underlying vault. Used to recover it after the store is dropped.
    pub fn shared(&self) -> Arc<Mutex<Vault>> {
        Arc::clone(&self.vault)
    }

    /// Recovers the vault from a shared handle, once no store still holds a clone.
    pub fn into_vault(shared: Arc<Mutex<Vault>>) -> Result<Vault> {
        Arc::try_unwrap(shared)
            .map_err(|_| anyhow!("the vault is still in use by the Codex custody store"))?
            .into_inner()
            .map_err(|_| anyhow!("the vault lock is poisoned"))
    }

    fn with<T>(
        &self,
        f: impl FnOnce(&mut Vault) -> Result<T, CodexRecordError>,
    ) -> Result<T, CodexRecordError> {
        let mut guard = self
            .vault
            .lock()
            .map_err(|_| CodexRecordError::Seal("vault lock poisoned".to_string()))?;
        f(&mut guard)
    }
}

fn service_for(slot: Slot) -> &'static str {
    match slot {
        Slot::Record => RECORD_SERVICE,
        Slot::Pending => PENDING_SERVICE,
    }
}

impl RecordSlots for VaultSlots {
    fn read(&self, account: &str, slot: Slot) -> Result<Option<Vec<u8>>, CodexRecordError> {
        let service = service_for(slot);
        self.with(|vault| {
            let id = ah_vault::svc_object_id(account, service);
            let exists = vault
                .read_sealed_object(&id)
                .map_err(|e| CodexRecordError::Seal(e.to_string()))?
                .is_some();
            if !exists {
                return Ok(None);
            }
            vault
                .open_service_credential(account, service)
                .map(Some)
                .map_err(|_| CodexRecordError::Unseal(account.to_string()))
        })
    }

    fn write(&self, account: &str, slot: Slot, plaintext: &[u8]) -> Result<(), CodexRecordError> {
        let service = service_for(slot);
        self.with(|vault| {
            vault
                .seal_service_credential(account, service, plaintext)
                .map(|_| ())
                .map_err(|e| CodexRecordError::Seal(e.to_string()))
        })
    }

    fn remove(&self, account: &str, slot: Slot) -> Result<(), CodexRecordError> {
        let service = service_for(slot);
        self.with(|vault| {
            vault
                .remove_service_credential(account, service)
                .map(|_| ())
                .map_err(|e| CodexRecordError::Seal(e.to_string()))
        })
    }
}

/// `ah credentials refresh <account>` for a Codex account.
///
/// Adopts the registry login into custody on first use, refreshes if due (or
/// `force`), and mirrors any rotation back into the registry copy. Returns an error
/// for `NeedsReauth` and `Suspect`, so scripts see a non-zero exit.
pub async fn run_codex_refresh(
    config: &CredentialsConfig,
    identifier: &str,
    passphrase: Option<&str>,
    vault_passphrase: Option<&str>,
    force: bool,
    json: bool,
) -> Result<()> {
    let endpoint = TokenEndpoint::from_env()?;
    let http = build_http_client()?;
    run_codex_refresh_with(
        config,
        identifier,
        passphrase,
        vault_passphrase,
        force,
        json,
        &endpoint,
        &http,
    )
    .await
}

/// [`run_codex_refresh`] against an explicit token endpoint and HTTP client. The
/// CLI path reads both from the environment; tests pass a loopback endpoint.
#[allow(clippy::too_many_arguments)]
pub async fn run_codex_refresh_with(
    config: &CredentialsConfig,
    identifier: &str,
    passphrase: Option<&str>,
    vault_passphrase: Option<&str>,
    force: bool,
    json: bool,
    endpoint: &TokenEndpoint,
    http: &reqwest::Client,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    let account = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow!("Account '{identifier}' not found"))?;
    if account.agent != AgentSoftware::Codex {
        bail!("account '{identifier}' is not a Codex account");
    }

    let store = open_custody(config, vault_passphrase)?;
    let now = Utc::now();
    if store.load(&account.name)?.is_none() {
        // First use: this host adopts the login already in the registry.
        let auth = read_account_credentials(config, &account, passphrase)
            .await
            .context("read the registry login to adopt it into custody")?;
        let family = uuid::Uuid::new_v4().to_string();
        let record = record_from_auth_json(&account.name, &auth, store.host(), &family, now)?;
        store.create(record)?;
    }

    let outcome = refresh_account(
        &store,
        http,
        endpoint,
        &account.name,
        now,
        RefreshPolicy::default(),
        force,
    )
    .await
    .map_err(|e| anyhow!("{e}"))?;

    if matches!(
        outcome,
        RefreshOutcome::Refreshed { .. } | RefreshOutcome::RecoveredPending { .. }
    ) {
        let record = store
            .load(&account.name)?
            .ok_or_else(|| anyhow!("custody record vanished after refresh"))?;
        mirror_rotation(config, &registry, &account, passphrase, &record).await?;
    }

    report(&account.name, &outcome, json)?;
    match outcome {
        RefreshOutcome::NeedsReauth { .. } => bail!(
            "the refresh token was rejected; operator re-login is required (device-code fallback lands in CXR M5)"
        ),
        RefreshOutcome::Suspect { .. } => bail!(
            "the token family is in doubt; do not reuse it. Verify the account at OpenAI and re-login"
        ),
        _ => Ok(()),
    }
}

fn report(account: &str, outcome: &RefreshOutcome, json: bool) -> Result<()> {
    let (label, generation) = match outcome {
        RefreshOutcome::Fresh { generation } => ("fresh", *generation),
        RefreshOutcome::Refreshed { generation } => ("refreshed", *generation),
        RefreshOutcome::NeedsReauth { generation } => ("needs-reauth", *generation),
        RefreshOutcome::Suspect { generation } => ("suspect", *generation),
        RefreshOutcome::RecoveredPending { generation } => ("recovered-pending", *generation),
    };
    if json {
        println!(
            "{}",
            json!({ "account": account, "outcome": label, "generation": generation })
        );
    } else {
        println!("{account}: {label} (custody generation {generation})");
    }
    Ok(())
}

/// Mirrors a committed rotation into the registry: the `auth.json` copy takes the new
/// tokens, and the plan from the fresh id token is recorded in the account telemetry so
/// the entitlement gate sees it on the next launch (MAS-AREQ6). Shared by the manual
/// refresh and the daemon tick.
pub async fn mirror_rotation(
    config: &CredentialsConfig,
    registry: &AccountRegistry,
    account: &Account,
    passphrase: Option<&str>,
    record: &CodexAccountRecord,
) -> Result<()> {
    let mut auth = read_account_credentials(config, account, passphrase)
        .await
        .context("read the registry login to mirror the rotated tokens")?;
    apply_to_auth_json(&mut auth, record);
    write_account_credentials(config, account, &auth, passphrase, None)
        .await
        .context("write the rotated tokens to the registry copy")?;
    if let (Some(plan), Some(as_of)) = (record.plan.clone(), record.entitlement_checked_at) {
        registry
            .update_telemetry(&account.name, |t| t.observe_plan_tier(&plan, as_of))
            .await
            .context("record the plan in the account telemetry")?;
        registry.save().await.context("save the account telemetry")?;
    }
    Ok(())
}

/// One daemon tick over this host's Codex accounts (CXR M4).
///
/// Takes an unlocked vault and returns it whatever the outcome, so the caller keeps
/// the one instance whose sync-state ledger the sync pass just wrote. Only the
/// authorised refresher acts on an account; other accounts are skipped by the
/// scheduler. A failed registry mirror for one account is logged and does not stop the
/// others: the custody record is already committed, and the next tick mirrors again.
pub async fn run_codex_tick(
    config: &CredentialsConfig,
    vault: Vault,
    scheduler: &mut CodexScheduler,
    endpoint: &TokenEndpoint,
    http: &reqwest::Client,
) -> (Option<Vault>, Result<Vec<TickEvent>>) {
    let host_id = match config.codex.host_id.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
        Some(id) => id.to_string(),
        None => {
            return (
                Some(vault),
                Err(anyhow!("credentials.codex.host-id is not set")),
            );
        }
    };
    let registry = AccountRegistry::new(config.clone());
    if let Err(e) = registry.load().await {
        return (Some(vault), Err(e.into()));
    }
    let accounts: Vec<Account> = registry
        .all_accounts()
        .await
        .into_iter()
        .filter(|a| a.agent == AgentSoftware::Codex)
        .collect();
    if accounts.is_empty() {
        return (Some(vault), Ok(Vec::new()));
    }
    let names: Vec<String> = accounts.iter().map(|a| a.name.clone()).collect();

    let slots = VaultSlots::from_unlocked(vault);
    let shared = slots.shared();
    let result: Result<Vec<TickEvent>> = async {
        let credentials_dir = config
            .storage_dir()
            .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
        let store = CodexRecordStore::new(
            Box::new(slots),
            credentials_dir.join("codex-custody-locks"),
            host_id,
        )?;
        let events = scheduler
            .tick(&store, http, endpoint, &names, Utc::now())
            .await;
        for event in &events {
            if let TickEvent::Refreshed { account, .. } = event {
                let Some(record) = store.load(account)? else {
                    continue;
                };
                let Some(acct) = accounts.iter().find(|a| &a.name == account) else {
                    continue;
                };
                if let Err(e) = mirror_rotation(config, &registry, acct, None, &record).await {
                    warn!(account = %account, error = %format!("{e:#}"), "codex tick: registry mirror failed");
                }
            }
        }
        Ok(events)
    }
    .await;

    match VaultSlots::into_vault(shared) {
        Ok(vault) => (Some(vault), result),
        // Unreachable while the store is dropped above. If it ever happens the vault is
        // lost, and the caller must reopen it rather than reuse a stale handle.
        Err(e) => (
            None,
            Err(e.context("recover the vault after the Codex tick")),
        ),
    }
}

/// Opens the custody store on this host: the vault in the credentials directory, unlocked
/// with `--vault-passphrase` or `AH_VAULT_PASSPHRASE`, keyed by `credentials.codex.host-id`.
pub fn open_custody(
    config: &CredentialsConfig,
    vault_passphrase: Option<&str>,
) -> Result<CodexRecordStore> {
    let host_id = config
        .codex
        .host_id
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "set credentials.codex.host-id to this executor's identity before using a Codex account"
            )
        })?
        .to_string();
    let vault_pass = vault_passphrase
        .map(str::to_string)
        .or_else(|| std::env::var(VAULT_PASSPHRASE_ENV).ok().filter(|v| !v.is_empty()))
        .ok_or_else(|| {
            anyhow!("vault passphrase required (--vault-passphrase or {VAULT_PASSPHRASE_ENV})")
        })?;
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let slots = VaultSlots::unlock(&credentials_dir, &vault_pass)?;
    Ok(CodexRecordStore::new(
        Box::new(slots),
        credentials_dir.join("codex-custody-locks"),
        host_id,
    )?)
}

/// `ah credentials reauth <codex-account> --method codex-device` (CXR M5).
///
/// The operator approves a code in a browser. This function shows the code and waits;
/// it types nothing into any page. The rotated login is mirrored into the registry copy
/// like any other rotation.
pub async fn run_codex_device_reauth(
    config: &CredentialsConfig,
    identifier: &str,
    passphrase: Option<&str>,
    vault_passphrase: Option<&str>,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    let account = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow!("Account '{identifier}' not found"))?;
    if account.agent != AgentSoftware::Codex {
        bail!("account '{identifier}' is not a Codex account");
    }
    let store = open_custody(config, vault_passphrase)?;
    let endpoint = TokenEndpoint::from_env()?;
    let http = build_http_client()?;

    let outcome = ah_credentials::codex_device::relogin_with_device_code(
        &store,
        &http,
        &endpoint,
        &account.name,
        Utc::now(),
        ah_credentials::codex_device::DEVICE_LOGIN_MAX_WAIT,
        |code| {
            // Printed to stderr so a JSON stdout stays parseable. This is the only place
            // the operator learns what to enter, and the only human step in the flow.
            eprintln!(
                "Open {} in a browser and enter the code: {}",
                code.verification_url, code.user_code
            );
            eprintln!("Waiting up to 15 minutes for approval...");
        },
    )
    .await
    .map_err(|e| anyhow!("device-code re-login: {e}"))?;

    mirror_rotation(config, &registry, &account, passphrase, &outcome.record).await?;
    if json {
        println!(
            "{}",
            json!({
                "account": account.name,
                "outcome": "relogged",
                "generation": outcome.generation,
                "plan": outcome.plan,
            })
        );
    } else {
        println!(
            "{}: re-login approved (custody generation {}, plan {})",
            account.name,
            outcome.generation,
            outcome.plan.as_deref().unwrap_or("unknown")
        );
    }
    Ok(())
}

/// Whether this host's vault holds the custody record for `account`.
///
/// Reads only the sealed object's presence, so it needs no passphrase and works on a
/// replica that has synced the record. A vault that does not exist holds nothing.
pub fn in_custody_on_this_host(config: &CredentialsConfig, account: &str) -> Result<bool> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let vault = Vault::open(credentials_dir);
    if !vault.is_initialized() {
        return Ok(false);
    }
    let present = vault
        .read_sealed_object(&ah_vault::svc_object_id(account, RECORD_SERVICE))
        .context("check the custody record")?
        .is_some();
    Ok(present)
}

/// Refuses the native `codex login` re-login for a Codex account when the configured
/// `credentials.codex.reauth-policy` forbids it (default: an account in custody on this host).
pub fn guard_native_relogin(config: &CredentialsConfig, account: &str) -> Result<()> {
    use ah_credentials::codex_policy::{
        CodexReauthPolicy, NativeReloginDecision, native_relogin_decision,
    };
    let policy = CodexReauthPolicy::parse(config.codex.reauth_policy.as_deref())
        .map_err(|e| anyhow!("{e}"))?;
    let in_custody = in_custody_on_this_host(config, account)?;
    match native_relogin_decision(policy, account, in_custody) {
        NativeReloginDecision::Allow => Ok(()),
        NativeReloginDecision::Refuse { reason } => bail!("{reason}"),
    }
}
