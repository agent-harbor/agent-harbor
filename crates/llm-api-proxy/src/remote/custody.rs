// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the proxy reports about its credential store
//! (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the proxy host and
//! § Sync of held logins).
//!
//! - [`mark_store`]: at `serve-remote` start, the store the proxy serves is
//!   marked as a **proxy store** (`llm-proxy-store.json`, naming this host's
//!   vault device), so `ah credentials add` / `import` / `pull` on this host
//!   take rotating logins into custody there.
//! - [`CustodyTracker`]: the custody fields of the registration pushed to the
//!   Agent Harbor server: the vault device, the vault fingerprint and the
//!   held logins with the state of their refreshes. Names, device ids, a
//!   public-key fingerprint and states only; never a token or a token hash.

use std::collections::HashMap;
use std::sync::Mutex;

use ah_credentials::held::{
    NEEDS_LOGIN, REFRESH_UNAVAILABLE, REUSE_DETECTED, is_held_by, this_host_device_id,
};
use ah_credentials::{AccountStatus, CredentialsConfig};
use ah_rest_api_contract::{LlmProxyCustodianHealth, LlmProxyHeldAccount, LlmProxyHeldState};
use chrono::{DateTime, Utc};

/// The custody fields of a registration (`vault_device`,
/// `vault_fingerprint`, `held_accounts`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistrationCustody {
    /// The vault device id of the store this proxy serves.
    pub vault_device: Option<String>,
    /// The vault's identity-key fingerprint.
    pub vault_fingerprint: Option<String>,
    /// The rotating logins held here, sorted by agent and account.
    pub held_accounts: Vec<LlmProxyHeldAccount>,
    /// The health of the custodian's unattended sync and of the limit view
    /// (decisions Q75, Q86), from the store's files.
    pub custodian: Option<LlmProxyCustodianHealth>,
}

/// Mark the store `config` names as served by this proxy, when it belongs to
/// an enrolled vault device. Returns the device id it was marked for. A
/// failure is logged: the proxy still serves, but `ah credentials add` on
/// this host does not take custody until the marker exists.
pub async fn mark_store(config: &CredentialsConfig) -> Option<String> {
    let device = this_host_device_id(config)?;
    let dir = config.storage_dir().ok()?;
    match ah_credentials::proxy_store::mark(&dir, &device).await {
        Ok(_) => {
            tracing::info!(
                vault_device = %device,
                "marked the credential store as served by this remote LLM proxy"
            );
            Some(device)
        }
        Err(error) => {
            tracing::warn!(
                %error,
                "cannot mark the credential store as served by this proxy; rotating logins \
                 added on this host will not be taken into custody"
            );
            None
        }
    }
}

/// What the store `dir` says about the custodian's unattended sync and the
/// limit view at `now` (decisions Q75 and Q86): the files the sync leaves,
/// read and never written here.
pub fn custodian_health(dir: &std::path::Path, now: DateTime<Utc>) -> LlmProxyCustodianHealth {
    use ah_credentials::account_limits::view::LimitViewState;
    let health = ah_credentials::account_limits::view::custodian_health(dir, now);
    LlmProxyCustodianHealth {
        limit_view: match health.limit_view {
            LimitViewState::Fresh => "fresh",
            LimitViewState::Stale => "stale",
            LimitViewState::Missing => "missing",
        }
        .to_string(),
        limit_view_written_at: health.limit_view_written_at,
        limit_view_note: health.limit_view_note,
        custodian_sync: health.custodian_sync,
        custodian_sync_succeeded_at: health.custodian_sync_succeeded_at,
    }
}

/// The state a held login's holder record reports.
fn state_of(last_refresh_error: &str) -> LlmProxyHeldState {
    match last_refresh_error {
        "" => LlmProxyHeldState::Ok,
        NEEDS_LOGIN => LlmProxyHeldState::NeedsLogin,
        REUSE_DETECTED => LlmProxyHeldState::ReuseDetected,
        REFRESH_UNAVAILABLE => LlmProxyHeldState::RefreshUnavailable,
        // An unknown code is a failure this version does not name; it is not
        // a working login.
        _ => LlmProxyHeldState::NeedsLogin,
    }
}

/// Per `(agent, account)`: the state last observed and when it began.
type ObservedStates = HashMap<(String, String), (LlmProxyHeldState, DateTime<Utc>)>;

/// Computes [`RegistrationCustody`] from the registry, remembering when each
/// held login's state was first observed (`state_changed_at`), so a
/// recomputation with unchanged states yields an equal value and no re-push.
#[derive(Debug, Default)]
pub struct CustodyTracker {
    observed: Mutex<ObservedStates>,
}

impl CustodyTracker {
    /// A tracker that has observed nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The custody fields for the store `config` names now. An unreadable
    /// registry reports no held logins (logged); the vault fields are still
    /// reported.
    pub async fn snapshot(&self, config: &CredentialsConfig) -> RegistrationCustody {
        let Some(device) = this_host_device_id(config) else {
            return RegistrationCustody::default();
        };
        let vault_fingerprint = ah_credentials::proxy_store::vault_fingerprint(config);
        let accounts = match ah_credentials::storage::load_registry(config).await {
            Ok(registry) => registry.accounts,
            Err(error) => {
                tracing::warn!(%error, "cannot read the registry to report held logins");
                Vec::new()
            }
        };
        let now = Utc::now();
        let mut observed = self.observed.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut held_accounts = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for account in &accounts {
            if account.status == AccountStatus::Retired || !is_held_by(account, Some(&device)) {
                continue;
            }
            // A login the store's view of the vault keeps this host from
            // serving (Q76) is not reported as held here.
            if super::injection::vault_view_refusal(account, Some(&device)).is_some() {
                continue;
            }
            let Some(holder) = &account.holder else {
                continue;
            };
            let key = (account.agent.cli_arg().to_string(), account.name.clone());
            let state = state_of(&holder.last_refresh_error);
            let changed_at = match observed.get(&key) {
                Some((previous, at)) if *previous == state => *at,
                Some(_) => now,
                // First observation: the last refresh (or custody) is the
                // best record of when the state began.
                None => holder.last_refresh.unwrap_or(holder.since),
            };
            observed.insert(key.clone(), (state, changed_at));
            seen.insert(key.clone());
            held_accounts.push(LlmProxyHeldAccount {
                agent: key.0,
                account: key.1,
                holder_device: holder.device.clone(),
                since: holder.since,
                state,
                state_changed_at: changed_at,
            });
        }
        observed.retain(|key, _| seen.contains(key));
        held_accounts.sort_by(|a, b| (&a.agent, &a.account).cmp(&(&b.agent, &b.account)));
        RegistrationCustody {
            vault_device: Some(device),
            vault_fingerprint,
            held_accounts,
            custodian: config.storage_dir().ok().map(|dir| custodian_health(&dir, now)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::{Account, AgentSoftware, HolderRecord};

    const DEVICE: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";

    async fn store(dir: &std::path::Path, accounts: Vec<Account>) -> CredentialsConfig {
        let config = CredentialsConfig {
            storage_path: Some(dir.to_path_buf()),
            ..Default::default()
        };
        std::fs::create_dir_all(dir.join("vault")).unwrap();
        std::fs::write(
            dir.join("vault/this-device.json"),
            serde_json::json!({ "version": 1, "id": DEVICE }).to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join("vault/umk.json"),
            serde_json::json!({ "ed25519_public": "11".repeat(32) }).to_string(),
        )
        .unwrap();
        let mut registry = ah_credentials::storage::load_registry(&config).await.unwrap();
        registry.accounts = accounts;
        ah_credentials::storage::save_registry(&config, &registry).await.unwrap();
        config
    }

    fn account(name: &str, holder: Option<&str>, status: AccountStatus) -> Account {
        let mut account = Account::new(name.to_string(), AgentSoftware::Codex);
        account.holder = holder.map(|device| HolderRecord::new(device, "ab"));
        account.status = status;
        account
    }

    #[tokio::test]
    async fn reports_only_logins_held_here_and_keeps_state_times_stable() {
        let dir = tempfile::tempdir().unwrap();
        let config = store(
            dir.path(),
            vec![
                account("held", Some(DEVICE), AccountStatus::Active),
                account("unheld", None, AccountStatus::Active),
                account("elsewhere", Some("ffee"), AccountStatus::Active),
                account("retired", Some(DEVICE), AccountStatus::Retired),
            ],
        )
        .await;
        let tracker = CustodyTracker::new();
        let first = tracker.snapshot(&config).await;
        assert_eq!(first.vault_device.as_deref(), Some(DEVICE));
        assert_eq!(first.vault_fingerprint.as_ref().map(String::len), Some(64));
        let names: Vec<_> = first.held_accounts.iter().map(|h| h.account.as_str()).collect();
        assert_eq!(names, ["held"]);
        assert_eq!(first.held_accounts[0].state, LlmProxyHeldState::Ok);
        assert_eq!(
            tracker.snapshot(&config).await,
            first,
            "no change, equal snapshot"
        );

        let mut registry = ah_credentials::storage::load_registry(&config).await.unwrap();
        let entry = registry.accounts.iter_mut().find(|a| a.name == "held").unwrap();
        entry.holder.as_mut().unwrap().last_refresh_error = REUSE_DETECTED.to_string();
        ah_credentials::storage::save_registry(&config, &registry).await.unwrap();
        let second = tracker.snapshot(&config).await;
        assert_eq!(
            second.held_accounts[0].state,
            LlmProxyHeldState::ReuseDetected
        );
        assert!(
            second.held_accounts[0].state_changed_at >= first.held_accounts[0].state_changed_at
        );
        assert_ne!(second, first);
    }

    #[tokio::test]
    async fn a_store_without_a_vault_device_reports_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let config = CredentialsConfig {
            storage_path: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        assert_eq!(
            CustodyTracker::new().snapshot(&config).await,
            RegistrationCustody::default()
        );
        assert_eq!(mark_store(&config).await, None);
        assert!(!dir.path().join(ah_credentials::proxy_store::PROXY_STORE_FILE).exists());
    }
}
