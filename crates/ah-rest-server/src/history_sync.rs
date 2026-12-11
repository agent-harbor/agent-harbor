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
    /// With peers on the same database, the lease each account's sync holds
    /// ([`Self::with_replica_lease`]); `None` on a single node.
    lease: Option<SyncLease>,
}

/// One sync per account across the replicas of a hub (FHA-M8 G5,
/// FHA-AREQ8): a sync holds the account's `history-sync:<account>` lease in
/// `singleton_leases` for as long as it runs, renewed every `renew_every`. A
/// sync whose renewal fails has lost the account to a peer, and stops.
#[derive(Clone)]
pub struct SyncLease {
    pub leases: ah_local_db::SingletonLeaseStore,
    pub node_id: String,
    pub ttl_secs: i64,
    pub renew_every: std::time::Duration,
}

impl SyncLease {
    fn job(account: &str) -> String {
        format!("history-sync:{account}")
    }

    /// Run `sync` while holding `job` at `term`, renewing the lease; release
    /// it at the end. `Err` with the reason when the lease was lost, in which
    /// case `sync` was dropped where it stood.
    async fn hold<T>(
        &self,
        job: &str,
        term: ah_local_db::LeaseTerm,
        sync: impl std::future::Future<Output = T>,
    ) -> Result<T, String> {
        let renew = async {
            let mut tick = tokio::time::interval(self.renew_every);
            tick.tick().await;
            loop {
                tick.tick().await;
                match self.leases.renew(job, &self.node_id, term, self.ttl_secs).await {
                    Ok(true) => {}
                    Ok(false) => return "the account's sync lease passed to another replica",
                    Err(_) => return "the account's sync lease could not be renewed",
                }
            }
        };
        let outcome = tokio::select! {
            result = sync => Ok(result),
            lost = renew => Err(lost.to_string()),
        };
        if outcome.is_ok() {
            if let Err(error) = self.leases.release(job, &self.node_id, term).await {
                tracing::warn!(job, %error, "could not release the history sync lease");
            }
        }
        outcome
    }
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
            lease: None,
        }
    }

    /// Hold each account's sync under a database lease shared with the hub's
    /// other replicas ([`SyncLease`]); `None` leaves the in-process guard
    /// alone, as on a single node.
    pub fn with_replica_lease(mut self, lease: Option<SyncLease>) -> Self {
        self.lease = lease;
        self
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
            let report = match &self.lease {
                None => run_sync(store, account, credential, &self.options).await,
                Some(lease) => {
                    let job = SyncLease::job(&account.name);
                    let term = match lease.leases.claim(&job, &lease.node_id, lease.ttl_secs).await
                    {
                        Ok(Some(term)) => term,
                        Ok(None) => {
                            reports.push(failed(
                                "busy",
                                "a sync of this account is already running on another hub replica"
                                    .to_string(),
                            ));
                            continue;
                        }
                        Err(error) => {
                            reports.push(failed("lease", error.to_string()));
                            continue;
                        }
                    };
                    match lease
                        .hold(
                            &job,
                            term,
                            run_sync(store, account, credential, &self.options),
                        )
                        .await
                    {
                        Ok(report) => report,
                        Err(lost) => failed("lease", lost),
                    }
                }
            };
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

#[cfg(test)]
mod lease_tests {
    use super::*;

    async fn lease_on(db: &ah_local_db::Database, node: &str) -> SyncLease {
        SyncLease {
            leases: ah_local_db::SingletonLeaseStore::new(db.pool(), "d"),
            node_id: node.to_string(),
            ttl_secs: 30,
            renew_every: std::time::Duration::from_millis(50),
        }
    }

    /// FHA-M8 G5: one sync per account across a hub's replicas. While `a`
    /// holds an account's sync lease, `b` cannot claim it; a sync that
    /// finishes releases the lease for the next one; and a sync whose lease a
    /// peer takes over mid-run is stopped and reports the loss instead of
    /// writing on.
    ///
    /// Fails if a peer can claim a held account, if a finished sync keeps
    /// the lease, or if a sync that lost its lease runs to the end.
    #[tokio::test]
    async fn a_history_sync_holds_its_account_across_replicas() {
        let db = ah_local_db::Database::open_in_memory().await.expect("open database");
        let (a, b) = (lease_on(&db, "a").await, lease_on(&db, "b").await);
        let job = SyncLease::job("mail");

        let term = a.leases.claim(&job, "a", 30).await.unwrap().expect("a claims");
        assert_eq!(
            b.leases.claim(&job, "b", 30).await.unwrap(),
            None,
            "b is busy"
        );
        let finished = a.hold(&job, term, async { "synced" }).await;
        assert_eq!(finished.as_deref(), Ok("synced"));
        let b_term = b.leases.claim(&job, "b", 30).await.unwrap().expect("released for b");

        // `a` comes back with its old term while `b` holds the account: its
        // first renewal fails, and its sync is dropped before it finishes.
        let lost = a
            .hold(&job, term, async {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                "should not finish"
            })
            .await;
        assert!(lost.is_err(), "a sync that lost its lease stops: {lost:?}");
        assert!(
            b.leases.renew(&job, "b", b_term, 30).await.unwrap(),
            "b still holds the account"
        );
    }
}
