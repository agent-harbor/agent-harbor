// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The balance aggregator: the task that samples the fleet and publishes the
//! snapshot each organization's `GET /api/v1/fleet/balance` and fleet event
//! stream serve (FBAL-M2, "Recomputed on a sample interval and on every
//! relevant change; the snapshot is cached").
//!
//! It samples every organization it knows of:
//!
//! - on start, and then every `fleet.balance.sample-interval` (the first
//!   interval starts after the start-up sample, so start-up samples once);
//! - when an organization is asked about for the first time (its first `GET`
//!   or stream), so a new caller waits one sample rather than one interval;
//! - after a relevant change, debounced by
//!   [`FleetBalanceSettings::change_debounce`], or until the next tick when
//!   that comes sooner (a change never defers an interval sample): the
//!   inbox's change signal (a
//!   session started or stopped waiting) and this process's account-limit
//!   writes (an observation batch, a sync, a refresh). The host and presence
//!   registries publish no change notice, so executors joining and leaving
//!   are seen on the next interval. Other processes' account-limit commits
//!   are seen on the next interval too: on SQLite their notice fires on
//!   every commit to the database (`account_limits::view`), and following it
//!   would sample at the debounce rate on a busy hub.
//!
//! The organizations: in a single-user deployment its one organization
//! ([`super::balance_org`]); in a multi-tenant one every organization asked
//! about and every organization with an executor in the presence or host
//! registry. An organization whose executors are known only to the durable
//! gateway leases is sampled once it is asked about. An organization that
//! has no executor in those registries, no open stream and no `GET` for
//! [`IDLE_INTERVALS`] sample intervals is dropped once it has been sampled
//! (or tried) since it was last asked about, so the set of sampled
//! organizations does not grow for the server's lifetime, and an organization
//! asked about during a slow sample still gets its first one; its next `GET`
//! or stream samples it again.
//!
//! A sample that panics (in a provider, the gathering or the model) is
//! caught per organization only where panics unwind: the dev and test
//! profiles. There it is logged at error level, that organization keeps its
//! previous snapshot and forgets its hysteresis, the others are still
//! sampled, and the next tick samples it again, instead of the task ending
//! and every `GET` serving its last snapshot (or `501`) for good. The release
//! profile is `panic = "abort"` (the workspace `Cargo.toml`,
//! `[profile.release]`), so in a shipped `ah` daemon or hub such a panic
//! aborts the whole process, as a panic in the account limits scheduler's
//! tick does (`crate::account_limits::scheduler`, which catches the same
//! way); the catch is no substitute for providers that report a missing
//! reading instead of panicking.
//!
//! One [`BalanceModel`] is kept per organization, because the state
//! hysteresis is per pool and pools are per organization.

use std::collections::{BTreeMap, BTreeSet};

use ah_fleet_balance::BalanceModel;
use chrono::Utc;
use futures::FutureExt as _;
use tokio::sync::broadcast::error::RecvError;

use super::{FleetBalanceSettings, FleetBalanceSource, balance_org, gather_inputs};
use crate::config::DeploymentMode;
use crate::state::AppState;

/// How many sample intervals an organization nobody reads, with no executor
/// and no open stream, is still sampled before it is dropped (module docs).
pub const IDLE_INTERVALS: u32 = 10;

/// Starts the aggregator of `state`'s computed balance source; `None` when
/// the server has no source, a scripted one, or a configuration the model
/// refuses (logged).
pub fn start_fleet_balance_aggregator(state: &AppState) -> Option<tokio::task::JoinHandle<()>> {
    let source = state.fleet_balance.clone()?;
    let settings = source.settings()?.clone();
    if let Err(error) = settings.config.validate() {
        tracing::error!(%error, "fleet balance: the configuration is refused; no balance is computed");
        return None;
    }
    let interval = match settings.config.sample_interval.to_std() {
        Ok(interval) if !interval.is_zero() => interval,
        _ => {
            tracing::error!(
                "fleet balance: the sample interval is not positive; no balance is computed"
            );
            return None;
        }
    };
    let state = state.clone();
    Some(tokio::spawn(async move {
        run(state, source, settings, interval).await;
    }))
}

/// The aggregator's loop (module docs).
async fn run(
    state: AppState,
    source: FleetBalanceSource,
    settings: FleetBalanceSettings,
    interval: std::time::Duration,
) {
    let mut models: BTreeMap<String, BalanceModel> = BTreeMap::new();
    // When each organization's history was last maintained.
    let mut maintained: BTreeMap<String, chrono::DateTime<Utc>> = BTreeMap::new();
    // The loop samples before its first wait, so the first tick is an
    // interval away (`interval`'s own first tick is immediate, which would
    // sample twice at start-up).
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    let idle = interval.saturating_mul(IDLE_INTERVALS);
    // After a long sample, the next one follows an interval later, not in a
    // burst of missed ticks.
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut limit_changes = Some(state.db.watch_account_limit_changes());
    let inbox_changes = state.inbox.change_signal();
    loop {
        // Subscribe to the inbox before sampling, so a change during the
        // sample wakes the next wait.
        let inbox_changed = inbox_changes.notified();
        tokio::pin!(inbox_changed);
        inbox_changed.as_mut().enable();

        sample_all(
            &state,
            &source,
            &settings,
            idle,
            &mut models,
            &mut maintained,
        )
        .await;

        let changed = tokio::select! {
            _ = ticker.tick() => false,
            () = source.asked() => false,
            () = &mut inbox_changed => true,
            change = next_limit_change(&mut limit_changes) => change,
        };
        if changed {
            // Coalesce a burst: wait, then drop the notices that arrived
            // meanwhile, which this sample covers. The wait never outlasts
            // the next tick: a change may bring a sample forward, never put
            // the interval's off (a debounce longer than the interval would
            // otherwise skip interval samples after every change).
            tokio::select! {
                () = tokio::time::sleep(settings.change_debounce) => {}
                _ = ticker.tick() => {}
            }
            if let Some(changes) = limit_changes.as_mut() {
                while changes.try_recv().is_ok() {}
            }
        }
    }
}

/// Resolves at the next in-process account-limit write (`true`); never while
/// the notice channel is closed. A lagged channel means writes were missed,
/// which is a change too.
async fn next_limit_change(
    changes: &mut Option<tokio::sync::broadcast::Receiver<ah_local_db::AccountLimitChange>>,
) -> bool {
    loop {
        let Some(receiver) = changes.as_mut() else {
            return std::future::pending().await;
        };
        match receiver.recv().await {
            Ok(change) if change.origin == ah_local_db::ChangeOrigin::InProcess => return true,
            // Another process's commit: the interval covers it (module docs).
            Ok(_) => continue,
            Err(RecvError::Lagged(_)) => return true,
            Err(RecvError::Closed) => *changes = None,
        }
    }
}

/// The organizations to sample now (module docs): the ones that are always
/// sampled, and the ones read within `idle`, after dropping the others.
async fn organizations(
    state: &AppState,
    source: &FleetBalanceSource,
    idle: std::time::Duration,
) -> BTreeSet<String> {
    let mode = state.config.deployment_mode;
    let mut always = BTreeSet::new();
    match mode {
        DeploymentMode::SingleUser => {
            always.insert(balance_org(mode, ah_local_db::DEFAULT_TENANT_ID));
        }
        DeploymentMode::MultiTenant => {
            always.extend(state.host_registry.get_all_hosts().into_iter().filter_map(|h| h.org_id));
            always.extend(
                state.executor_presence.records().await.into_iter().filter_map(|r| r.org_id),
            );
        }
    }
    source.forget_idle(&always, idle);
    let mut orgs = always;
    orgs.extend(source.known_orgs());
    orgs
}

/// Samples and publishes every organization. One organization's failure,
/// or panic, is logged and leaves its previous snapshot in place; the others
/// are still sampled.
async fn sample_all(
    state: &AppState,
    source: &FleetBalanceSource,
    settings: &FleetBalanceSettings,
    idle: std::time::Duration,
    models: &mut BTreeMap<String, BalanceModel>,
    maintained: &mut BTreeMap<String, chrono::DateTime<Utc>>,
) {
    let orgs = organizations(state, source, idle).await;
    // An organization no longer sampled forgets its hysteresis.
    models.retain(|org, _| orgs.contains(org));
    for org in orgs {
        let model = match models.entry(org.clone()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                match BalanceModel::new(settings.config.clone()) {
                    Ok(model) => entry.insert(model),
                    Err(error) => {
                        // Validated at start; unreachable unless the
                        // validation and the constructor diverge.
                        tracing::error!(%error, "fleet balance: the configuration is refused");
                        return;
                    }
                }
            }
        };
        // The only state the sample mutates is the organization's model,
        // which is dropped after a panic, so observing it no further makes
        // `AssertUnwindSafe` sound.
        let sampled = std::panic::AssertUnwindSafe(sample_one(
            state, source, settings, &org, model, maintained,
        ))
        .catch_unwind()
        .await;
        // Sampled (or tried) since it was last asked about: from now on it
        // may be dropped as idle (`FleetBalanceSource::forget_idle`).
        source.mark_sampled(&org);
        if let Err(panic) = sampled {
            let message = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a panic with no message".to_string());
            tracing::error!(
                org_id = %org,
                panic = %message,
                "fleet balance: the sample panicked; the previous snapshot stays and the next \
                 tick samples again"
            );
            // The panic may have left the hysteresis half-updated.
            models.remove(&org);
        }
    }
}

/// Gathers, computes and publishes one organization's snapshot; a failure is
/// logged and publishes nothing.
async fn sample_one(
    state: &AppState,
    source: &FleetBalanceSource,
    settings: &FleetBalanceSettings,
    org: &str,
    model: &mut BalanceModel,
    maintained: &mut BTreeMap<String, chrono::DateTime<Utc>>,
) {
    let now = Utc::now();
    let inputs = match Box::pin(gather_inputs(state, settings, org, now)).await {
        Ok(inputs) => inputs,
        Err(error) => {
            tracing::warn!(org_id = %org, %error, "fleet balance: sample skipped");
            return;
        }
    };
    match model.snapshot(&inputs, now) {
        Ok(snapshot) => {
            source.publish(org, snapshot.clone());
            record_history(state, settings, org, &snapshot, maintained).await;
        }
        Err(error) => {
            tracing::warn!(org_id = %org, %error, "fleet balance: the model refused the sample");
        }
    }
}

/// The balance gauges and history of one published snapshot (Balance-Model.md,
/// Interfaces, Metrics; Balance history): the gauges, its samples, and once an
/// hour the maintenance and the quota-expiry counter
/// ([`super::history::maintain`]: `quota_expired`, hour events, rollups,
/// retention).
/// A failure is logged: the history never stops the balance.
async fn record_history(
    state: &AppState,
    settings: &FleetBalanceSettings,
    org: &str,
    snapshot: &ah_rest_api_contract::fleet_balance::FleetBalanceSnapshot,
    maintained: &mut BTreeMap<String, chrono::DateTime<Utc>>,
) {
    use super::{history, metrics};
    let mode = state.config.deployment_mode;
    // The balance gauges (Balance-Model.md, Interfaces, Metrics), on a
    // single-user server only.
    metrics::export_snapshot(mode, snapshot);
    let interval = settings.config.sample_interval;
    if let Err(error) = history::record_snapshot(&state.db, org, snapshot, interval).await {
        tracing::warn!(org_id = %org, %error, "fleet balance history: the sample was not stored");
    }
    let due = maintained
        .get(org)
        .is_none_or(|last| snapshot.at - *last >= history::MAINTENANCE_INTERVAL);
    if due {
        match history::maintain(
            &state.db,
            org,
            interval,
            snapshot.at,
            history::DEFAULT_RETENTION,
            &settings.burn_priors,
        )
        .await
        {
            Ok(_) => {
                maintained.insert(org.to_string(), snapshot.at);
                if let Err(error) = metrics::export_quota_expired(mode, &state.db, org).await {
                    tracing::warn!(org_id = %org, %error, "fleet balance metrics: quota expiry not exported");
                }
            }
            Err(error) => {
                tracing::warn!(org_id = %org, %error, "fleet balance history: maintenance failed");
            }
        }
    }
}
