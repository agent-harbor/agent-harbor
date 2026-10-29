// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What `ah credentials sync` does besides the vault when it runs on the
//! **custodian** (the store `serve-remote` serves): the record of the
//! unattended sync (`specs/Vault-Account-Registry.md` § The custodian syncs
//! unattended, decision Q75) and the limit view the proxy reads
//! (`specs/Vault-Account-Credentials-Operations.md` § Selection and limits
//! per account, decision Q86).
//!
//! - **The limit view.** The sync pulls the merged windows and the `load`
//!   reports of the accounts the store lists from the account-limits sync
//!   server (`credentials.account-limits.sync-server` of the user
//!   configuration, a `[servers.<name>]` catalog entry, whose credential is
//!   the store's own account-limits client key, AL16) and writes them into
//!   `account-limits-view.json` with the `written_at` of the pull. A store
//!   whose user configuration names no sync server writes no view, and the
//!   record says so (`no_sync_server`). The proxy reads the view at each
//!   selection and never opens the vault.
//! - **The record.** `custodian-sync.json` keeps when the sync last ran,
//!   when it last succeeded, how it unlocked the vault, and why the last run
//!   failed, so `ah servers proxy status` (through the proxy's registration)
//!   and `ah health` can say whether the unattended sync runs.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use ah_credentials::account_limits::view::{
    CUSTODIAN_SYNC_FORMAT, CustodianSyncRecord, LimitView, ViewLoad, ViewWindow,
    read_custodian_sync, write_custodian_sync, write_limit_view,
};
use ah_credentials::{AgentSoftware, CredentialsConfig};
use ah_rest_api_contract::{ACCOUNT_LIMITS_SYNC_WINDOWS_PATH, AccountLimitsSyncWindows};
use anyhow::{Context as _, Result};
use chrono::{DateTime, Utc};

use crate::config::ConfigResult;

/// The longest the pull of the merged windows may take.
const PULL_TIMEOUT: Duration = Duration::from_secs(30);

/// What the sync did with the limit view.
pub const LIMIT_VIEW_WRITTEN: &str = "written";

/// The user configuration names no account-limits sync server: no view.
pub const NO_SYNC_SERVER: &str = "no_sync_server";

/// Whether `config`'s store is the custodian (the store `serve-remote`
/// serves, `llm-proxy-store.json` naming this device).
pub fn is_custodian(config: &CredentialsConfig) -> bool {
    ah_credentials::proxy_store::is_proxy_store(config)
}

/// Pull the merged windows and load reports of the store's accounts from the
/// account-limits sync server and write the limit view. Returns
/// [`LIMIT_VIEW_WRITTEN`], or [`NO_SYNC_SERVER`] when none is configured. An
/// unreachable or refusing server is an error (the view keeps its last
/// `written_at`, so the proxy sees it age).
pub async fn write_view(cli: &ConfigResult, config: &CredentialsConfig) -> Result<&'static str> {
    let context = crate::server_access::ServerAccessContext::from_config_result(cli);
    let Some(server) =
        crate::daemon::account_limits_sync::configured_sync_server(&context.user_config_path)?
    else {
        return Ok(NO_SYNC_SERVER);
    };
    let access = crate::server_access::resolve_server_access(&server, &context)
        .with_context(|| format!("the account-limits sync server {server}"))?;
    let client = access
        .rest_client(ah_rest_client::AuthConfig::default())
        .with_context(|| format!("a client for the account-limits sync server {server}"))?;
    let path = format!("/api/v1{ACCOUNT_LIMITS_SYNC_WINDOWS_PATH}");
    let pulled: AccountLimitsSyncWindows = tokio::time::timeout(
        PULL_TIMEOUT,
        client.request_json_with_headers::<AccountLimitsSyncWindows, ()>(
            reqwest::Method::GET,
            &path,
            reqwest::header::HeaderMap::new(),
            None,
        ),
    )
    .await
    .map_err(|_| anyhow::anyhow!("the account-limits sync server {server} did not answer"))?
    // The client's error names the status and the server's problem details,
    // never the request's credential.
    .map_err(|error| anyhow::anyhow!("pull the merged limit windows from {server}: {error}"))?;
    let registry = ah_credentials::storage::load_registry(config)
        .await
        .context("load the credential registry")?;
    let names = AccountNames::of(&registry.accounts);
    let view = view_of(&pulled, &names, Utc::now());
    let dir = config.storage_dir().context("resolve the credentials directory")?;
    write_limit_view(&dir, &view).await.context("write the limit view")?;
    Ok(LIMIT_VIEW_WRITTEN)
}

/// The account ids (`<agent>:<name>`) the store lists, and for each the ids
/// that name the same account: its aliases, and the account it was merged
/// into or merged from (Q82 rule 5: the rows of an old name are read as the
/// target's, and the proxy serves a merged login under its old name).
#[derive(Debug, Default)]
pub struct AccountNames {
    /// Each id to its class (the canonical id).
    class_of: BTreeMap<String, String>,
    /// Each class to every id the store uses for it.
    members: BTreeMap<String, BTreeSet<String>>,
}

impl AccountNames {
    /// The names of `accounts`.
    pub fn of(accounts: &[ah_credentials::Account]) -> Self {
        let id = |agent: AgentSoftware, name: &str| ah_account_limits::account_id(agent, name);
        let mut names = Self::default();
        let mut join = |member: String, canonical: String, listed: bool| {
            let class = names.class_of.get(&canonical).cloned().unwrap_or(canonical);
            names.class_of.insert(member.clone(), class.clone());
            let members = names.members.entry(class).or_default();
            if listed {
                members.insert(member);
            }
        };
        for account in accounts {
            let canonical =
                account.vault.as_ref().and_then(|view| view.merged_into.as_deref()).map_or_else(
                    || id(account.agent, &account.name),
                    |target| id(account.agent, target),
                );
            join(canonical.clone(), canonical.clone(), false);
            join(id(account.agent, &account.name), canonical.clone(), true);
            for alias in &account.aliases {
                join(id(account.agent, alias), canonical.clone(), false);
            }
        }
        names
    }

    /// The ids of this store a row of `account_id` applies to.
    fn listed_ids(&self, account_id: &str) -> Vec<String> {
        self.class_of
            .get(account_id)
            .and_then(|class| self.members.get(class))
            .map(|members| members.iter().cloned().collect())
            .unwrap_or_default()
    }
}

/// The view of `pulled` for the accounts `names` lists, written at `now`.
pub fn view_of(
    pulled: &AccountLimitsSyncWindows,
    names: &AccountNames,
    now: DateTime<Utc>,
) -> LimitView {
    let mut view = LimitView::new(now);
    for row in &pulled.windows {
        let ids = names.listed_ids(&row.account_id);
        if ids.is_empty() {
            continue;
        }
        match ah_account_limits::LoadReport::of_row(
            &row.account_id,
            &row.window_kind,
            &row.scope,
            row.used,
            row.observed_at_ms,
            &row.device_id,
        ) {
            Some(report) => {
                for id in ids {
                    view.load.push(ViewLoad {
                        account_id: id,
                        ..ViewLoad::from(&report)
                    });
                }
            }
            None if ah_account_limits::is_load_window_str(&row.window_kind, &row.scope) => {}
            None => {
                for id in ids {
                    view.windows.push(ViewWindow {
                        account_id: id,
                        window_kind: row.window_kind.clone(),
                        scope: row.scope.clone(),
                        status: row.status.clone(),
                        used_percent: row.used_percent,
                        reset_at_ms: row.reset_at_ms,
                        observed_at_ms: row.observed_at_ms,
                        device_id: row.device_id.clone(),
                    });
                }
            }
        }
    }
    view
}

/// Record a run of the custodian's sync that started at `started_at`:
/// `outcome` is how it unlocked the vault and what it did with the limit
/// view, or why it failed. A record that cannot be written is logged; it
/// never fails the sync.
pub async fn record_run(
    config: &CredentialsConfig,
    started_at: DateTime<Utc>,
    outcome: &Result<SyncRunOutcome>,
) {
    let Ok(dir) = config.storage_dir() else {
        return;
    };
    let previous = read_custodian_sync(&dir);
    let record = match outcome {
        Ok(run) => CustodianSyncRecord {
            format: CUSTODIAN_SYNC_FORMAT.to_string(),
            last_attempt_at: started_at,
            last_success_at: Some(Utc::now()),
            unlocked_with: run.unlocked_with.map(str::to_string),
            last_error: None,
            limit_view: run.limit_view.clone(),
        },
        Err(error) => CustodianSyncRecord {
            format: CUSTODIAN_SYNC_FORMAT.to_string(),
            last_attempt_at: started_at,
            last_success_at: previous.as_ref().and_then(|record| record.last_success_at),
            unlocked_with: previous.as_ref().and_then(|record| record.unlocked_with.clone()),
            // The first line only: the chain can be long, and no part of it
            // carries a secret (errors name files, codes and statuses).
            last_error: Some(
                format!("{error:#}")
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(300)
                    .collect(),
            ),
            limit_view: previous.and_then(|record| record.limit_view),
        },
    };
    if let Err(error) = write_custodian_sync(&dir, &record).await {
        tracing::warn!(%error, "cannot record the custodian's sync");
    }
}

/// What a successful custodian sync reports into its record.
#[derive(Debug, Clone, Default)]
pub struct SyncRunOutcome {
    /// How the vault was unlocked (`UnlockedHow::source`).
    pub unlocked_with: Option<&'static str>,
    /// What happened to the limit view.
    pub limit_view: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::test_utils::TestLog;
    use ah_rest_api_contract::AccountLimitSyncWindow;

    fn row(
        account: &str,
        kind: &str,
        scope: &str,
        used: Option<f64>,
        status: &str,
    ) -> AccountLimitSyncWindow {
        AccountLimitSyncWindow {
            account_id: account.into(),
            agent: "codex".into(),
            limit_provider: "openai-chatgpt".into(),
            window_kind: kind.into(),
            scope: scope.into(),
            label: None,
            used_percent: Some(100.0),
            used,
            limit_value: None,
            unit: None,
            status: status.into(),
            reset_at_ms: Some(2_000_000_000_000),
            window_seconds: None,
            observed_at_ms: 1_800_000_000_000,
            source: "proxy_header".into(),
            source_detail: None,
            device_id: "device-a".into(),
            observation_id: "01JTESTOBSERVATION0000000000".into(),
            local_seq: Some(1),
            updated_at_ms: 1_800_000_000_000,
        }
    }

    /// The view keeps the store's accounts only, splits load reports from
    /// windows, and gives a merged account's rows to every name the store
    /// serves it under.
    #[test]
    #[serial_test::parallel(env)]
    fn the_view_holds_the_stores_accounts_by_every_name_they_are_served_under() {
        let _log = TestLog::new("custodian_sync_view_of");
        let mut merged = ah_credentials::Account::new("work-b".into(), AgentSoftware::Codex);
        merged.vault = Some(ah_credentials::vault_account::AccountVaultView {
            state: ah_credentials::vault_account::EntryState::Removed,
            retired_at: None,
            identity: None,
            revision: 2,
            in_vault: true,
            metadata_only: false,
            unclaimed: false,
            identity_shared_with: Vec::new(),
            merged_into: Some("work-a".into()),
        });
        let accounts = vec![
            ah_credentials::Account::new("work-a".into(), AgentSoftware::Codex),
            merged,
            ah_credentials::Account::new("work-c".into(), AgentSoftware::Codex),
        ];
        let names = AccountNames::of(&accounts);
        let pulled = AccountLimitsSyncWindows {
            now_ms: 1_800_000_000_000,
            windows: vec![
                row("codex:work-a", "rolling_5h", "", None, "limited"),
                row("codex:work-c", "other", "load/device-a", Some(2.0), "ok"),
                row("codex:elsewhere", "rolling_5h", "", None, "limited"),
            ],
        };
        let view = view_of(&pulled, &names, Utc::now());
        let limited: BTreeSet<&str> =
            view.windows.iter().map(|window| window.account_id.as_str()).collect();
        assert_eq!(limited, BTreeSet::from(["codex:work-a", "codex:work-b"]));
        assert_eq!(view.load.len(), 1);
        assert_eq!(view.load[0].account_id, "codex:work-c");
        assert_eq!(view.load[0].sessions, 2);
        assert_eq!(view.load[0].reporter, "device-a");
    }
}
