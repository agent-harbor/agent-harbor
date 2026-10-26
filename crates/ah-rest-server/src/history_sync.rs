// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's runner of the history adapters (Sensitive Data Sources SDS9;
//! `specs/Sensitive-Data-Sources.md` § "History adapters as implemented
//! (SDS9)").
//!
//! The adapters run here, in the daemon, outside every sandbox: the
//! configured accounts (`[history-accounts.<name>]`, defined only by layers
//! that may widen) are read with credentials resolved from the vault in this
//! process (the resolver the endpoint brokers use, `vault:<name>` service
//! credentials), and written into the history store a page at a time with
//! their sync cursors. A sync is started by a human through `POST
//! /api/v1/history/sync` (`ah history sync`); background scheduling is
//! SDS11's.
//!
//! One sync of an account runs at a time: a second request for an account
//! being synced is reported `busy` rather than run twice against the same
//! cursor.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use ah_config_types::data_sources::history_accounts::HistoryAccount;
use ah_history_adapters::{AdapterOptions, Secret, SyncReport, run_sync};
use ah_local_db::history::HistoryStore;

use crate::endpoint_brokers::SharedEndpointCredentials;

/// The runner (see the module documentation).
pub struct HistorySync {
    credentials: Option<SharedEndpointCredentials>,
    options: AdapterOptions,
    running: Arc<Mutex<BTreeSet<String>>>,
}

impl std::fmt::Debug for HistorySync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistorySync")
            .field("credentials", &self.credentials.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for HistorySync {
    /// No credential resolver (an account that needs one fails), production
    /// options.
    fn default() -> Self {
        Self::new(None, AdapterOptions::default())
    }
}

/// Removes an account from the running set when its sync ends.
struct Running {
    set: Arc<Mutex<BTreeSet<String>>>,
    name: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Ok(mut set) = self.set.lock() {
            set.remove(&self.name);
        }
    }
}

impl HistorySync {
    /// A runner resolving credentials with `credentials`.
    pub fn new(credentials: Option<SharedEndpointCredentials>, options: AdapterOptions) -> Self {
        Self {
            credentials,
            options,
            running: Arc::default(),
        }
    }

    fn claim(&self, name: &str) -> Option<Running> {
        let mut set = self.running.lock().ok()?;
        set.insert(name.to_string()).then(|| Running {
            set: Arc::clone(&self.running),
            name: name.to_string(),
        })
    }

    /// The vault secret an account's `credential` names, resolved off the
    /// async workers (the vault is files and the OS keystore).
    async fn credential(&self, account: &HistoryAccount) -> Result<Option<Secret>, String> {
        let Some(reference) = account.credential.clone() else {
            return Ok(None);
        };
        let Some(credentials) = self.credentials.clone() else {
            return Err(
                "this daemon has no credential vault to resolve the account's credential from"
                    .to_string(),
            );
        };
        let resolved = tokio::task::spawn_blocking(move || credentials.resolve(&reference))
            .await
            .map_err(|error| format!("the vault lookup did not finish: {error}"))??;
        let text = resolved
            .expose_str()
            .ok_or_else(|| "the vault credential is not text".to_string())?
            .to_string();
        Ok(Some(Secret::new(text)))
    }

    /// Sync each of `accounts` into `store`, one after the other.
    pub async fn sync(
        &self,
        store: &dyn HistoryStore,
        accounts: &[&HistoryAccount],
    ) -> Vec<SyncReport> {
        let mut reports = Vec::new();
        for account in accounts {
            let failed = |kind: &str, error: String| SyncReport {
                account: account.name.clone(),
                platform: account.platform.as_str().to_string(),
                source: account.source().to_string(),
                partition: None,
                status: "failed".to_string(),
                error_kind: Some(kind.to_string()),
                error: Some(error),
                written: 0,
                synced_conversations: 0,
                complete: false,
            };
            let Some(_running) = self.claim(&account.name) else {
                reports.push(failed(
                    "busy",
                    "a sync of this account is already running".to_string(),
                ));
                continue;
            };
            let credential = match self.credential(account).await {
                Ok(credential) => credential,
                Err(error) => {
                    reports.push(failed("credential", error));
                    continue;
                }
            };
            let report = run_sync(store, account, credential, &self.options).await;
            tracing::info!(
                target: "ah_audit",
                event = "history_sync",
                account = %report.account,
                platform = %report.platform,
                status = %report.status,
                error_kind = report.error_kind.as_deref().unwrap_or(""),
                written = report.written,
                "history adapter sync"
            );
            reports.push(report);
        }
        reports
    }
}
