// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manual refresh of the account limits dashboard
//! (`specs/Account-Limits-Dashboard.md` § Refresh scheduler, "Manual
//! refresh", and § REST API; milestone AL11).
//!
//! [`ManualRefresh`] is what `POST /api/v1/account-limits/{account_id}/refresh`
//! and `POST /api/v1/account-limits/refresh` drive. It holds the daemon's
//! [`AccountLimitsScheduler`] once the daemon runtime has started it
//! ([`ManualRefresh::install`]): a manual refresh is the scheduler's own path
//! ([`AccountLimitsScheduler::prepare_refresh`], then
//! [`AccountLimitsScheduler::run_refresh`]), so it honours the same backoff,
//! signed-out stop and per-host cap, and it works whether or not
//! `refresh-enabled` is on.
//!
//! A server never runs the scheduler, so a server's [`ManualRefresh`] stays
//! empty and the routes answer `503`.
//!
//! **Asynchronous.** A POST decides synchronously whether the refresh can run
//! (no provider call is made to decide), answers `202 {refresh_id}` or `409
//! {reason, until_ms}`, and runs the calls on a background task. Each account
//! refreshed emits a `refresh_started` and a `refresh_finished` event
//! ([`RefreshEvent`]) on the account limits SSE stream; the windows it
//! records reach subscribers as `window_updated` events through the store's
//! own change feed. A POST for an account whose refresh is still running
//! answers that refresh's id instead of calling the provider again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use ah_rest_api_contract::{
    AccountLastRefresh, AccountLimitsRefreshAccepted, AccountLimitsRefreshFinished,
    AccountLimitsRefreshRecorded, AccountLimitsRefreshRefused, AccountLimitsRefreshRequest,
    AccountLimitsRefreshSkipped, AccountLimitsRefreshStarted, AccountRefreshAttempt,
    AccountRefreshing, refresh_trigger,
};
use tokio::sync::broadcast;

use super::scheduler::{
    AccountLimitsScheduler, LastRefresh, ManualRefreshOutcome, PreparedRefresh, RefreshActivity,
    RefreshRefusal, RefreshTrigger,
};

/// The `refresh_id` of an unattended refresh's events (milestone AL25): no
/// POST answered it, so a client that waits for its own ids ignores it.
fn unattended_refresh_id(activity_id: u64) -> String {
    format!("unattended-{activity_id}")
}

/// The capacity of the refresh-event channel. A subscriber that falls this
/// far behind misses events (it still sees the windows as `window_updated`).
const EVENT_CAPACITY: usize = 256;

use ah_rest_api_contract::refresh_reason::IN_PROGRESS;

/// One manual-refresh event for the SSE stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshEvent {
    /// `refresh_started`.
    Started(AccountLimitsRefreshStarted),
    /// `refresh_finished`.
    Finished(AccountLimitsRefreshFinished),
    /// `refresh_recorded` (milestone AL26): an account's refresh record
    /// changed.
    Recorded(AccountLimitsRefreshRecorded),
    /// `refresh_pushed` (milestone AL40): a manual refresh's rows reached the
    /// hub, or the push failed (`crate::account_limits::sync`'s refresh
    /// hand-over).
    Pushed(ah_rest_api_contract::AccountLimitsRefreshPushed),
}

/// Why a refresh POST started nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshError {
    /// This process runs no refresh scheduler (a server, or a daemon whose
    /// scheduler could not be set up): `503`.
    NoScheduler,
    /// The account is not in the registry: `404`.
    UnknownAccount,
    /// The account cannot be refreshed now: `409` with this body.
    Refused(AccountLimitsRefreshRefused),
    /// The accounts could not be listed: `503`.
    AccountsUnavailable,
}

#[derive(Default)]
struct Inner {
    scheduler: RwLock<Option<Arc<AccountLimitsScheduler>>>,
    /// `account_id` → the id of the refresh running for it and when its
    /// POST was accepted (Unix ms).
    in_flight: Mutex<HashMap<String, (String, i64)>>,
    events: Option<broadcast::Sender<RefreshEvent>>,
}

/// The daemon's manual refresh (module docs). Cloning shares it.
#[derive(Clone)]
pub struct ManualRefresh {
    inner: Arc<Inner>,
}

impl Default for ManualRefresh {
    fn default() -> Self {
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                events: Some(events),
                ..Inner::default()
            }),
        }
    }
}

impl std::fmt::Debug for ManualRefresh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManualRefresh")
            .field("installed", &self.scheduler().is_some())
            .finish_non_exhaustive()
    }
}

/// The `409` body of `refusal`.
pub fn refused_body(refusal: &RefreshRefusal) -> AccountLimitsRefreshRefused {
    AccountLimitsRefreshRefused {
        reason: refusal.code().to_string(),
        until_ms: refusal.until_ms(),
        detail: refusal.detail().map(str::to_string),
    }
}

impl ManualRefresh {
    /// Make `scheduler` the one manual refreshes run on (the daemon runtime,
    /// once it has started the scheduler).
    pub fn install(&self, scheduler: Arc<AccountLimitsScheduler>) {
        self.forward_activity(&scheduler);
        *self.inner.scheduler.write().unwrap_or_else(|poison| poison.into_inner()) =
            Some(scheduler);
    }

    /// Forget the scheduler (the daemon runtime, when it stops it).
    pub fn uninstall(&self) {
        *self.inner.scheduler.write().unwrap_or_else(|poison| poison.into_inner()) = None;
    }

    fn scheduler(&self) -> Option<Arc<AccountLimitsScheduler>> {
        self.inner.scheduler.read().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    /// Subscribe to the refresh events (the SSE stream subscribes before it
    /// reads its snapshot, so an event is never lost between the two).
    pub fn subscribe(&self) -> Option<broadcast::Receiver<RefreshEvent>> {
        self.inner.events.as_ref().map(broadcast::Sender::subscribe)
    }

    pub(crate) fn emit(&self, event: RefreshEvent) {
        if let Some(events) = &self.inner.events {
            // No subscriber is not an error: the refresh still happened.
            let _ = events.send(event);
        }
    }

    /// Send `refresh_pushed` on the stream (milestone AL40; the sync worker's
    /// refresh hand-over, which knows when the hub acknowledged the push).
    pub fn emit_pushed(&self, pushed: ah_rest_api_contract::AccountLimitsRefreshPushed) {
        self.emit(RefreshEvent::Pushed(pushed));
    }

    fn running(&self, account_id: &str) -> Option<String> {
        self.inner
            .in_flight
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(account_id)
            .map(|(refresh_id, _)| refresh_id.clone())
    }

    /// Every account with a refresh in flight now (milestone AL25; spec
    /// § "In-flight refreshes"), what REST serves as its `refreshing`: the
    /// scheduler's runs (the earliest per account), and the manual refreshes
    /// accepted but still waiting for their turn. Empty without a scheduler.
    pub fn refreshing(&self) -> HashMap<String, AccountRefreshing> {
        let mut refreshing: HashMap<String, AccountRefreshing> = HashMap::new();
        if let Some(scheduler) = self.scheduler() {
            // Oldest first, so the first run of an account is kept.
            for run in scheduler.in_flight() {
                refreshing.entry(run.account_id.clone()).or_insert_with(|| AccountRefreshing {
                    started_at_ms: run.started_at_ms,
                    collector: Some(run.collector.to_string()),
                    trigger: run.trigger.as_str().to_string(),
                    device_id: None,
                });
            }
        }
        let manual = self.inner.in_flight.lock().unwrap_or_else(|poison| poison.into_inner());
        for (account_id, (_, accepted_at_ms)) in manual.iter() {
            let entry = refreshing.entry(account_id.clone()).or_insert_with(|| AccountRefreshing {
                started_at_ms: *accepted_at_ms,
                collector: None,
                trigger: refresh_trigger::MANUAL.to_string(),
                device_id: None,
            });
            // The operator's refresh started when its POST was accepted.
            if *accepted_at_ms < entry.started_at_ms {
                entry.started_at_ms = *accepted_at_ms;
                entry.trigger = refresh_trigger::MANUAL.to_string();
            }
        }
        refreshing
    }

    /// Every account's last refresh and last fallback (milestone AL26; spec
    /// § "The fallback chain of an active refresh"), what REST serves as its
    /// `last_refresh` and `last_fallback`. Empty without a scheduler.
    pub fn refresh_records(
        &self,
    ) -> HashMap<String, (AccountLastRefresh, Option<AccountLastRefresh>)> {
        let Some(scheduler) = self.scheduler() else {
            return HashMap::new();
        };
        scheduler
            .refresh_records()
            .into_iter()
            .map(|(account_id, (last, fallback))| {
                (
                    account_id,
                    (
                        last_refresh_view(&last),
                        fallback.as_ref().map(last_refresh_view),
                    ),
                )
            })
            .collect()
    }

    /// Forward the scheduler's unattended runs (a stale reading's, a due
    /// collection's) to the SSE stream as `refresh_started` and
    /// `refresh_finished` with `trigger` set (milestone AL25). A manual run
    /// is skipped: its POST's own events announce it.
    fn forward_activity(&self, scheduler: &AccountLimitsScheduler) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut activity = scheduler.subscribe_activity();
        let weak = Arc::downgrade(&self.inner);
        runtime.spawn(async move {
            loop {
                let event = match activity.recv().await {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                // The refresh is gone with the daemon's server.
                let Some(inner) = weak.upgrade() else { return };
                let refresh = ManualRefresh { inner };
                let event = match event {
                    RefreshActivity::Started {
                        activity_id,
                        refresh: run,
                    } if run.trigger != RefreshTrigger::Manual => {
                        RefreshEvent::Started(AccountLimitsRefreshStarted {
                            refresh_id: unattended_refresh_id(activity_id),
                            account_id: run.account_id,
                            now_ms: run.started_at_ms,
                            trigger: Some(run.trigger.as_str().to_string()),
                            collector: Some(run.collector.to_string()),
                        })
                    }
                    // A manual turn's record follows its POST's own
                    // `refresh_finished` (`spawn_run`), so that the two
                    // events of one refresh keep their order.
                    RefreshActivity::Recorded {
                        last_refresh,
                        last_fallback,
                    } if last_refresh.trigger != RefreshTrigger::Manual => {
                        RefreshEvent::Recorded(recorded_event(
                            &last_refresh,
                            last_fallback.as_ref(),
                            last_refresh.finished_at_ms,
                        ))
                    }
                    RefreshActivity::Finished {
                        activity_id,
                        refresh: run,
                        outcome,
                        windows,
                        now_ms,
                        ..
                    } if run.trigger != RefreshTrigger::Manual => {
                        RefreshEvent::Finished(AccountLimitsRefreshFinished {
                            refresh_id: unattended_refresh_id(activity_id),
                            account_id: run.account_id,
                            outcome: outcome.to_string(),
                            collector: Some(run.collector.to_string()),
                            windows: u32::try_from(windows).unwrap_or(u32::MAX),
                            until_ms: None,
                            detail: None,
                            now_ms,
                            trigger: Some(run.trigger.as_str().to_string()),
                        })
                    }
                    _ => continue,
                };
                refresh.emit(event);
            }
        });
    }

    /// Mark `account_id` as refreshed by `refresh_id`, in one step under the
    /// lock; when another refresh already runs for it, leave the mark alone
    /// and return that refresh's id.
    fn claim(&self, account_id: &str, refresh_id: &str, now_ms: i64) -> Option<String> {
        let mut in_flight =
            self.inner.in_flight.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(holder) = in_flight.get(account_id) {
            return Some(holder.0.clone());
        }
        in_flight.insert(account_id.to_string(), (refresh_id.to_string(), now_ms));
        None
    }

    /// Clear `account_id`'s in-flight mark if `refresh_id` holds it (a newer
    /// refresh's mark is left alone).
    fn release(&self, account_id: &str, refresh_id: &str) {
        let mut in_flight =
            self.inner.in_flight.lock().unwrap_or_else(|poison| poison.into_inner());
        if in_flight.get(account_id).is_some_and(|(holder, _)| holder == refresh_id) {
            in_flight.remove(account_id);
        }
    }

    /// `POST /account-limits/{account_id}/refresh`.
    pub async fn refresh_account(
        &self,
        account_id: &str,
        request: AccountLimitsRefreshRequest,
    ) -> Result<AccountLimitsRefreshAccepted, RefreshError> {
        let scheduler = self.scheduler().ok_or(RefreshError::NoScheduler)?;
        if let Some(refresh_id) = self.running(account_id) {
            return Ok(AccountLimitsRefreshAccepted {
                refresh_id,
                accounts: vec![account_id.to_string()],
                skipped: Vec::new(),
            });
        }
        let prepared = match scheduler.prepare_refresh(account_id, request.collectors).await {
            Ok(prepared) => prepared,
            Err(RefreshRefusal::UnknownAccount) => return Err(RefreshError::UnknownAccount),
            Err(refusal) => return Err(RefreshError::Refused(refused_body(&refusal))),
        };
        let refresh_id = uuid::Uuid::new_v4().to_string();
        if let Some(refresh_id) = self.claim(account_id, &refresh_id, scheduler.now_ms()) {
            // Another POST won the race since the check above: answer its
            // refresh rather than start a second call.
            return Ok(AccountLimitsRefreshAccepted {
                refresh_id,
                accounts: vec![account_id.to_string()],
                skipped: Vec::new(),
            });
        }
        self.spawn_run(scheduler, refresh_id.clone(), vec![prepared]);
        Ok(AccountLimitsRefreshAccepted {
            refresh_id,
            accounts: vec![account_id.to_string()],
            skipped: Vec::new(),
        })
    }

    /// `POST /account-limits/refresh`: every account of the registry, under
    /// the same pacing. Always `202`; the accounts that cannot be refreshed
    /// now are listed in `skipped` with their reason.
    pub async fn refresh_all(
        &self,
        request: AccountLimitsRefreshRequest,
    ) -> Result<AccountLimitsRefreshAccepted, RefreshError> {
        let scheduler = self.scheduler().ok_or(RefreshError::NoScheduler)?;
        let account_ids =
            scheduler.account_ids().await.map_err(|_| RefreshError::AccountsUnavailable)?;
        let refresh_id = uuid::Uuid::new_v4().to_string();
        let mut prepared_accounts = Vec::new();
        let mut accounts = Vec::new();
        let mut skipped = Vec::new();
        for account_id in account_ids {
            if self.running(&account_id).is_some() {
                skipped.push(AccountLimitsRefreshSkipped {
                    account_id,
                    reason: IN_PROGRESS.to_string(),
                    until_ms: None,
                    detail: None,
                });
                continue;
            }
            match scheduler.prepare_refresh(&account_id, request.collectors.clone()).await {
                Ok(prepared)
                    if self.claim(&account_id, &refresh_id, scheduler.now_ms()).is_none() =>
                {
                    accounts.push(account_id);
                    prepared_accounts.push(prepared);
                }
                Ok(_) => skipped.push(AccountLimitsRefreshSkipped {
                    account_id,
                    reason: IN_PROGRESS.to_string(),
                    until_ms: None,
                    detail: None,
                }),
                Err(refusal) => skipped.push(AccountLimitsRefreshSkipped {
                    account_id,
                    reason: refusal.code().to_string(),
                    until_ms: refusal.until_ms(),
                    detail: refusal.detail().map(str::to_string),
                }),
            }
        }
        if !prepared_accounts.is_empty() {
            self.spawn_run(scheduler, refresh_id.clone(), prepared_accounts);
        }
        Ok(AccountLimitsRefreshAccepted {
            refresh_id,
            accounts,
            skipped,
        })
    }

    /// Run `prepared` one account after another on a background task (the
    /// per-host cap serializes calls to one host anyway), emitting each
    /// account's `refresh_started` and `refresh_finished`.
    fn spawn_run(
        &self,
        scheduler: Arc<AccountLimitsScheduler>,
        refresh_id: String,
        prepared: Vec<PreparedRefresh>,
    ) {
        let this = self.clone();
        tokio::spawn(async move {
            // Every account still marked is released however the task ends
            // (a panic included), so a failed refresh never blocks the next.
            let _release = ReleaseOnDrop {
                refresh: this.clone(),
                refresh_id: refresh_id.clone(),
                account_ids: prepared
                    .iter()
                    .map(|prepared| prepared.account_id().to_string())
                    .collect(),
            };
            for prepared in prepared {
                let account_id = prepared.account_id().to_string();
                let started_ms = scheduler.now_ms();
                this.emit(RefreshEvent::Started(AccountLimitsRefreshStarted {
                    refresh_id: refresh_id.clone(),
                    account_id: account_id.clone(),
                    now_ms: started_ms,
                    trigger: None,
                    collector: None,
                }));
                let outcome = run_within_host_cap(&scheduler, prepared).await;
                // Released before the event, so a client that POSTs again on
                // `refresh_finished` starts a new refresh.
                this.release(&account_id, &refresh_id);
                this.emit(RefreshEvent::Finished(finished(
                    &refresh_id,
                    &account_id,
                    &outcome,
                    scheduler.now_ms(),
                )));
                // Then the record this refresh wrote, when it called a path
                // (milestone AL26; the forwarder skips manual records).
                if let Some((last, fallback)) = scheduler.refresh_records().remove(&account_id) {
                    if last.trigger == RefreshTrigger::Manual && last.finished_at_ms >= started_ms {
                        this.emit(RefreshEvent::Recorded(recorded_event(
                            &last,
                            fallback.as_ref(),
                            scheduler.now_ms(),
                        )));
                    }
                }
            }
        });
    }
}

/// How many times one accepted account's refresh waits for a slot of the
/// per-host cap before it ends `host_cap` (milestone AL44). Each wait lasts
/// until the minute's oldest call leaves it, at most a minute.
const HOST_CAP_WAITS: usize = 2;

/// Run an accepted refresh, waiting for the per-host cap rather than
/// dropping the account (milestone AL44; spec § Refresh scheduler, "Manual
/// refresh"). The POST checked that a slot was free, but each account was
/// checked alone: a refresh of all accounts accepts every account of a host
/// while one slot is free, and the unattended turns take slots meanwhile. So
/// a run the cap defers waits until a slot frees up (the cap still holds)
/// and runs again, up to [`HOST_CAP_WAITS`] times; then it ends `host_cap`,
/// as before, with the time a slot frees up.
async fn run_within_host_cap(
    scheduler: &AccountLimitsScheduler,
    prepared: PreparedRefresh,
) -> ManualRefreshOutcome {
    let mut waits = 0;
    loop {
        match scheduler.run_refresh(prepared.clone()).await {
            ManualRefreshOutcome::Refused(RefreshRefusal::HostCap { retry_at_ms })
                if waits < HOST_CAP_WAITS =>
            {
                waits += 1;
                scheduler.wait_until(retry_at_ms).await;
            }
            outcome => return outcome,
        }
    }
}

/// Releases the in-flight marks of a refresh's accounts when dropped.
struct ReleaseOnDrop {
    refresh: ManualRefresh,
    refresh_id: String,
    account_ids: Vec<String>,
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        for account_id in &self.account_ids {
            self.refresh.release(account_id, &self.refresh_id);
        }
    }
}

/// The `refresh_finished` event of `outcome`.
fn finished(
    refresh_id: &str,
    account_id: &str,
    outcome: &ManualRefreshOutcome,
    now_ms: i64,
) -> AccountLimitsRefreshFinished {
    let (outcome, collector, windows, until_ms, detail) = match outcome {
        ManualRefreshOutcome::Called {
            collector,
            outcome,
            windows,
        } => (
            outcome.as_str().to_string(),
            Some((*collector).to_string()),
            u32::try_from(*windows).unwrap_or(u32::MAX),
            None,
            None,
        ),
        ManualRefreshOutcome::Refused(refusal) => (
            refusal.code().to_string(),
            None,
            0,
            refusal.until_ms(),
            refusal.detail().map(str::to_string),
        ),
    };
    AccountLimitsRefreshFinished {
        refresh_id: refresh_id.to_string(),
        account_id: account_id.to_string(),
        outcome,
        collector,
        windows,
        until_ms,
        detail,
        now_ms,
        trigger: None,
    }
}

/// The wire form of a refresh record (milestone AL26): identifiers,
/// outcomes and counts only.
pub fn last_refresh_view(record: &LastRefresh) -> AccountLastRefresh {
    AccountLastRefresh {
        finished_at_ms: record.finished_at_ms,
        trigger: record.trigger.as_str().to_string(),
        served_by: record.served_by.map(str::to_string),
        source: record.served().map(|attempt| attempt.source.as_str().to_string()),
        outcome: record.outcome().to_string(),
        windows: u32::try_from(record.windows).unwrap_or(u32::MAX),
        fell_back: record.fell_back(),
        attempts: record
            .attempts
            .iter()
            .map(|attempt| AccountRefreshAttempt {
                collector: attempt.collector.to_string(),
                source: attempt.source.as_str().to_string(),
                outcome: attempt.outcome.to_string(),
                error_code: attempt.error_code.clone(),
                called: attempt.called,
            })
            .collect(),
        // The routes fill the daemon's own device (milestone AL39).
        device_id: None,
    }
}

/// The `refresh_recorded` event of `last` (and the account's last fallback).
fn recorded_event(
    last: &LastRefresh,
    last_fallback: Option<&LastRefresh>,
    now_ms: i64,
) -> AccountLimitsRefreshRecorded {
    AccountLimitsRefreshRecorded {
        account_id: last.account_id.clone(),
        last_refresh: last_refresh_view(last),
        last_fallback: last_fallback.map(last_refresh_view),
        now_ms,
    }
}
