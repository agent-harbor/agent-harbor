// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account limits dashboard's read-only REST API
//! (`specs/Account-Limits-Dashboard.md` § REST API; milestone AL3 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! - `GET /api/v1/account-limits`: every account, with its windows,
//!   credential facts, collectors and availability.
//! - `GET /api/v1/account-limits/{account_id}`: one account.
//! - `GET /api/v1/account-limits/events`: SSE, a `snapshot` then
//!   `window_updated` and `credentials_updated` (and, AL11, `refresh_started`
//!   and `refresh_finished`; AL26, `refresh_recorded`; AL39, on a hub,
//!   `device_status_updated`), with a 15 s keep-alive.
//! - `POST /api/v1/account-limits/{account_id}/refresh` and
//!   `POST /api/v1/account-limits/refresh` (AL11): a manual refresh on the
//!   daemon's refresh scheduler (`crate::account_limits::manual`), `202
//!   {refresh_id}` or `409 {reason, until_ms}`.
//!
//! The routes are an SDS5 data endpoint of the `account-limits` source
//! (`crate::data_auth`): on a single-user daemon they accept the GUI token,
//! the WebUI cookie (`GET`), a validated REST credential, or a session token
//! granted `account-limits`, and never the tenant-zero fallback. Every query
//! is scoped to the caller's organization.
//!
//! **Accounts.** The accounts of the credential registry
//! ([`crate::config::ServerConfig::credential_registry`]; only their names
//! and agents are read, never a stored credential), with their stored
//! windows, credential facts and collector rows. A registry account with
//! nothing stored is listed with no windows, and with availability
//! `unknown`/`no_source`. Stored rows of an account that is not in the
//! registry (one removed from it) are not listed; a server that holds no
//! registry lists every account the store has rows for (`read_accounts_from`).
//! On a hub (milestone AL39), once any device pushed a roster, the union of
//! the devices' rosters is listed, with every device's pushed credential facts
//! and collector state, in-flight refreshes and refresh records.
//!
//! **Values as shown.** Freshness and availability are computed at the
//! response's `now_ms` with `ah_account_limits` (spec § Staleness and
//! presumed resets, § Availability), so the CLI, the WebUI and the Electron
//! app show the same thing. A `rolled_over` window is served as the surfaces
//! show it: `used_percent` the presumed 0, `status` `unknown`.
//!
//! **SSE.** The proxy writes observations into the daemon database from its
//! own process, so the stream subscribes with
//! [`ah_local_db::Database::watch_account_limit_changes`]: the in-process
//! broadcast for this process's writes, and a watcher of
//! `PRAGMA data_version` (or, on PostgreSQL, a digest of the tables' row versions,
//! their `xmin`s) for everyone else's. On each notification the
//! stream re-reads the organization's rows and sends an event for every
//! window and every account's credential facts that differ from what it
//! last sent (see `ah_local_db::account_limit_changes` for why it compares
//! rows rather than reading "rows updated since the last scan").
//!
//! **The hub view (milestone AL40).** Every list, one-account answer, history
//! answer and stream snapshot carries `view`. A device daemon (one given
//! [`crate::ServerConfig::account_limits_hub`]) answers its default
//! organization's four reads through its relay to the hub
//! ([`crate::account_limits::relay`]): the hub's view, or its own store marked
//! `local_fallback` when the hub cannot be read, `local` for `?view=local`,
//! and `local_only` without a hub; its stream is the relayed one, with its
//! own refresh (and `refresh_pushed`) and sync events merged in. A server
//! without a relay is the hub: it serves its own store, marked `hub`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ah_account_limits::{
    Availability, AvailabilityEntry, AvailabilityReason, AvailabilityState, ClaudePlanTier,
    CollectorOutcome, CredentialFacts, FiveHourEvidence, FiveHourLimit, FiveHourLimitState,
    FiveHourMarker, FiveHourReading, FiveHourSignal, Freshness, LimitProvider, PacingBasis,
    PacingWindow, SignedInState, WindowKind, WindowStatus, WindowValues, availability,
    availability_order, five_hour_limit_state, is_five_hour_limit_marker, limit_provider_for,
    peak_used_percent, signed_in_given_evidence, view_window,
};
use ah_account_limits_hub::{CopyScope, ReadMode, StreamFrame};
use ah_local_db::{
    AccountLimitChange, AccountLimitStore, CollectorStateRow, LatestWindowRow, TenantContext,
};
use ah_rest_api_contract::{
    ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT, ACCOUNT_LIMITS_DEVICE_STATUS_UPDATED_EVENT,
    ACCOUNT_LIMITS_REFRESH_FINISHED_EVENT, ACCOUNT_LIMITS_REFRESH_RECORDED_EVENT,
    ACCOUNT_LIMITS_REFRESH_STARTED_EVENT, ACCOUNT_LIMITS_SNAPSHOT_EVENT,
    ACCOUNT_LIMITS_SYNC_STATUS_EVENT, ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT, AccountAvailability,
    AccountCredentialFactor, AccountCredentialFacts, AccountCredentialSummary,
    AccountCredentialsUpdated, AccountLimitCollector, AccountLimitEta, AccountLimitEtas,
    AccountLimitRefusedRequest, AccountLimitWindow, AccountLimitWindowUpdated, AccountLimits,
    AccountLimitsList, AccountLimitsQuery, AccountLimitsSort, AccountLimitsView,
    AccountLimitsViewQuery, AccountPacing, AccountResetCredits, AccountRunway, AccountRunways,
};
use ah_rest_api_contract::{
    ACCOUNT_LIMITS_NO_SUCH_ACCOUNT, ACCOUNT_LIMITS_REFRESH_PUSHED_EVENT, ACCOUNT_LIMITS_VIEW_LOCAL,
};
use ah_rest_api_contract::{AccountFiveHourEvidence, AccountFiveHourLimit, AccountPlan};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    response::sse::{Event, KeepAlive, Sse},
};
use futures::{Stream, StreamExt as _};
use sqlx::AnyPool;
use tokio::sync::broadcast::{
    Receiver,
    error::{RecvError, TryRecvError},
};

use crate::account_limits::manual::{RefreshError, RefreshEvent};
use crate::{ServerResult, error::ServerError, state::AppState};

/// Interval of the SSE keep-alive comment (spec: "every 15 s, as in
/// `handlers/metrics.rs` `tokens_stream`").
pub const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// The stream of `GET /api/v1/account-limits/events`.
pub type AccountLimitsEventStream = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// Reading the rows
// ---------------------------------------------------------------------------

/// Everything stored about one account, before it is rendered.
#[derive(Debug, Clone, Default)]
pub(crate) struct AccountRows {
    agent: String,
    name: String,
    /// The provider the registry metadata implies, for an account no window
    /// names one for.
    registry_provider: Option<LimitProvider>,
    windows: Vec<LatestWindowRow>,
    /// Milestone AL48: the account's 5-hour-limit marker rows (one per
    /// signal), which are never served as windows.
    five_hour_markers: Vec<LatestWindowRow>,
    /// Milestone AL48: the account-wide `rolling_5h` row an absent 5-hour
    /// limit superseded ([`AccountRows::supersede_absent_five_hour`]): kept
    /// out of `windows`, so out of every served window, the availability,
    /// the pacing, the ETA and the orders.
    superseded_five_hour: Option<LatestWindowRow>,
    facts: Vec<CredentialFacts>,
    collectors: Vec<CollectorStateRow>,
    /// The observations of the last 30 minutes of the account-wide
    /// `rolling_5h` window, every device's, which the runway's burn rate
    /// reads (AL-AREQ13, [`ah_account_limits::runway`]). Empty for a reader
    /// that loads no history.
    rolling_5h_samples: Vec<ah_account_limits::BurnSample>,
    /// The same for the account-wide `weekly` window.
    weekly_samples: Vec<ah_account_limits::BurnSample>,
    /// The credentials minted in the account, from the registry's view of
    /// the vault (decision Q90).
    vault_credentials: Vec<ah_rest_api_contract::AccountVaultCredential>,
    /// When the registry account was created (Unix milliseconds; AL28, the
    /// dashboard's "account age" order); `None` for an account known only
    /// from stored rows. On a hub, the earliest any device's roster states
    /// (milestone AL39).
    created_at_ms: Option<i64>,
    /// This server's own device id, which its own collector rows are served
    /// with (milestone AL39); `None` when it has none.
    own_device_id: Option<String>,
    /// Milestone AL39: the collector rows other devices pushed to this hub,
    /// each with its device.
    device_collectors: Vec<AccountLimitCollector>,
    /// The in-flight refreshes other devices pushed and still restate, each
    /// with its device.
    device_refreshing: Vec<ah_rest_api_contract::AccountRefreshing>,
    /// The refresh records other devices pushed, each with its device.
    device_records: Vec<(
        ah_rest_api_contract::AccountLastRefresh,
        Option<ah_rest_api_contract::AccountLastRefresh>,
    )>,
    /// Milestone EWS10: the account's latest binding decision a remote proxy
    /// pushed to this hub (`account_limit_latest_bindings`), served as
    /// `latest_binding`; `None` for an account never bound through a proxy.
    latest_binding: Option<ah_rest_api_contract::AccountLatestBinding>,
}

/// `(agent, name)` of an `<agent>:<name>` id with no registry entry.
fn split_account_id(account_id: &str) -> (String, String) {
    match account_id.split_once(':') {
        Some((agent, name)) => (agent.to_string(), name.to_string()),
        None => (String::new(), account_id.to_string()),
    }
}

/// The registry's accounts as `(account_id, rows)` with nothing stored yet.
pub(crate) async fn registry_accounts(
    registry: Option<&ah_credentials::CredentialsConfig>,
) -> ServerResult<BTreeMap<String, AccountRows>> {
    let mut accounts = BTreeMap::new();
    let Some(config) = registry else {
        return Ok(accounts);
    };
    let registry = ah_credentials::storage::load_registry(config).await.map_err(|_| {
        // Never echo the error: a TOML diagnostic can quote a line of
        // `accounts.toml`, which can hold a secret.
        tracing::warn!("account limits: the credential registry could not be loaded");
        ServerError::ServiceUnavailable(
            "the credential account registry could not be loaded".to_string(),
        )
    })?;
    let this_device = ah_credentials::held::this_host_device_id(config);
    for account in &registry.accounts {
        accounts.insert(
            ah_account_limits::account_id(account.agent, &account.name),
            AccountRows {
                agent: account.agent.cli_arg().to_string(),
                name: account.name.clone(),
                registry_provider: Some(
                    match limit_provider_for(
                        account.agent,
                        ah_credentials::account_limits::registry_shape(account),
                    ) {
                        // An agent that fronts several providers (OpenCode,
                        // Goose) names none in its registry metadata, so a
                        // freshly sealed coding-plan key would read as "no
                        // limit source" until its first window. The stored
                        // payload knows from the moment it is sealed
                        // (`stored_limit_provider`, the collectors' own
                        // answer).
                        LimitProvider::Unknown => {
                            ah_credentials::account_limits::stored_limit_provider(config, account)
                                .await
                                .unwrap_or(LimitProvider::Unknown)
                        }
                        known => known,
                    },
                ),
                vault_credentials: vault_credentials_of(config, account, this_device.as_deref()),
                created_at_ms: Some(account.created.timestamp_millis()),
                ..AccountRows::default()
            },
        );
    }
    Ok(accounts)
}

/// The credentials of `account` as `ah credentials list --json` shows them
/// ([`ah_credentials::vault_account::credential_list_entries`]), in the
/// REST shape. Never a secret: the entries carry labels, kinds, device ids
/// and states only.
fn vault_credentials_of(
    config: &ah_credentials::CredentialsConfig,
    account: &ah_credentials::Account,
    this_device: Option<&str>,
) -> Vec<ah_rest_api_contract::AccountVaultCredential> {
    let legacy_key_present = ah_credentials::storage::credential_file_path(
        config,
        &account.name,
        &account.agent,
        account.encrypted,
    )
    .is_ok_and(|path| path.is_file());
    ah_credentials::vault_account::credential_list_entries(account, this_device, legacy_key_present)
        .into_iter()
        .filter_map(|entry| serde_json::from_value(serde_json::to_value(entry).ok()?).ok())
        .collect()
}

/// Every account of `org_id` read from the store, not the view: for the
/// change stream, which re-reads on each notice, another process's write
/// among them (its own read rate is its notices', not its readers' polls).
async fn read_accounts_from_store(
    state: &AppState,
    org_id: &str,
) -> ServerResult<BTreeMap<String, AccountRows>> {
    read_accounts_from(
        state.db.pool(),
        state.config.credential_registry.as_ref(),
        org_id,
        state.config.account_limits_device_id.as_deref(),
    )
    .await
}

/// Every account of `org_id` (see [`read_accounts_from`]), from the view
/// of the account limits, which keeps their stored part in memory (Hub
/// Hot-Path Performance R4, [`crate::account_limits::view`]): no statement
/// while nothing was written.
async fn read_accounts(
    state: &AppState,
    org_id: &str,
) -> ServerResult<BTreeMap<String, AccountRows>> {
    let view = crate::account_limits::view::AccountLimitsView::of(state);
    let stored = view.stored(state, org_id).await?;
    Ok(stored.at(state.config.account_limits_device_id.as_deref(), now_ms()))
}

/// Every account of `org_id`, with its stored rows, over any pool and
/// registry.
///
/// **Which accounts.** With a registry (the daemon, and the CLI's offline
/// reading of the daemon database), exactly the registry's accounts: the
/// dashboard shows the operator's current accounts. The rows of an account
/// removed from the registry stay in the store (history only down to the
/// retention tiers, AL18),
/// but are not listed; adding the account back shows them again
/// (`specs/Account-Limits-Dashboard.md` § REST API, "Which accounts are
/// listed"). Without a registry (a server that holds none), every account the
/// store has rows for.
///
/// **On a hub** (milestone AL39; spec § "Push: every collection point to the
/// hub", "Which accounts the hub lists"): once any device has pushed a
/// roster, the listed accounts are the union of the devices' latest rosters
/// (and this server's own registry, when it holds one: its own roster), with
/// `created_at_ms` the earliest any of them states. Every device's pushed
/// status adds its collector rows, in-flight refreshes and refresh records,
/// each with its device; this server's own collector rows carry
/// `own_device_id`.
async fn read_accounts_from(
    pool: &AnyPool,
    registry: Option<&ah_credentials::CredentialsConfig>,
    org_id: &str,
    own_device_id: Option<&str>,
) -> ServerResult<BTreeMap<String, AccountRows>> {
    let now = now_ms();
    let registered = registry_accounts(registry).await?;
    let stored =
        read_stored_accounts(pool, registered, registry.is_some(), org_id, now, None).await?;
    Ok(stored.at(own_device_id, now))
}

/// The stored part of an organization's accounts ([`read_accounts_from`]):
/// what its rows say, before the steps that depend on the clock
/// ([`StoredAccounts::at`]). Kept in memory by the view of the accounts
/// (Hub Hot-Path Performance R4, [`crate::account_limits::view`]), which
/// serves every read from it without a statement.
#[derive(Debug, Clone, Default)]
pub(crate) struct StoredAccounts {
    /// The accounts with their rows, without the devices' pushed statuses.
    accounts: BTreeMap<String, AccountRows>,
    /// Every device's pushed status (milestone AL39), each with its
    /// in-flight refreshes however old: [`Self::at`] leaves out those a
    /// device stopped restating.
    statuses: Vec<ah_local_db::DeviceStatusRow>,
    /// The bindings (milestone EWS10) of accounts the rows do not list,
    /// attached when a device's status lists them.
    unattached_bindings: Vec<(String, ah_rest_api_contract::AccountLatestBinding)>,
    /// Whether only listed accounts are served ([`account_entry`]).
    registry_only: bool,
}

impl StoredAccounts {
    /// `self` (the view installed now) with the burn samples of `full`, a
    /// reading of every account's history that a newer reading overtook,
    /// for each account whose runway windows are the same in both (its
    /// history was not written since `full` read it): production 0.6.18
    /// HF-al-view, a background rebuild that does not hold the view's lock.
    pub(crate) fn with_history_of(&self, full: &StoredAccounts) -> StoredAccounts {
        let mut merged = self.clone();
        for (account_id, rows) in &mut merged.accounts {
            let Some(earlier) = full.accounts.get(account_id) else {
                continue;
            };
            if same_runway_windows(&rows.windows, &earlier.windows) {
                rows.rolling_5h_samples = earlier.rolling_5h_samples.clone();
                rows.weekly_samples = earlier.weekly_samples.clone();
            }
        }
        merged
    }

    /// The accounts as a read at `now_ms` serves them: each device's status
    /// added (its in-flight refreshes only while it restates them,
    /// [`ah_local_db::REFRESHING_RESTATE_MS`]), the burn samples of the
    /// runway's lookback only, this server's device id, and the later
    /// evidence weighed.
    pub(crate) fn at(
        &self,
        own_device_id: Option<&str>,
        now_ms: i64,
    ) -> BTreeMap<String, AccountRows> {
        let mut accounts = self.accounts.clone();
        for status in &self.statuses {
            if now_ms.saturating_sub(status.received_at_ms) > ah_local_db::REFRESHING_RESTATE_MS {
                let mut status = status.clone();
                status.refreshing_json = "[]".to_string();
                add_device_status(&mut accounts, &status, self.registry_only);
            } else {
                add_device_status(&mut accounts, status, self.registry_only);
            }
        }
        for (account_id, binding) in &self.unattached_bindings {
            if let Some(entry) = accounts.get_mut(account_id) {
                entry.latest_binding = Some(binding.clone());
            }
        }
        let since = now_ms.saturating_sub(ah_account_limits::RUNWAY_LOOKBACK_MS);
        for rows in accounts.values_mut() {
            rows.rolling_5h_samples.retain(|sample| sample.at_ms >= since);
            rows.weekly_samples.retain(|sample| sample.at_ms >= since);
            rows.own_device_id = own_device_id.map(str::to_string);
            rows.weigh_later_evidence(now_ms);
            // After the evidence: a superseded 5-hour reading still showed the
            // provider accepted the credential.
            rows.supersede_absent_five_hour();
        }
        accounts
    }
}

/// [`StoredAccounts`] of `org_id` over `registered` (the registry's
/// accounts, [`registry_accounts`]; `has_registry` whether there is a
/// registry), read at `now_ms`.
///
/// `reuse` is an earlier reading with the accounts whose rows were written
/// since (`""` for a write to no one account): every other account's burn
/// samples, the history pages that make a reading cost the fleet's
/// observations, are taken from it instead of read again. An account's
/// observations are written with a change notice naming it, so samples it
/// has not had a notice for are those of the earlier reading
/// ([`StoredAccounts::at`] trims them to the lookback).
pub(crate) async fn read_stored_accounts(
    pool: &AnyPool,
    registered: BTreeMap<String, AccountRows>,
    has_registry: bool,
    org_id: &str,
    now_ms: i64,
    reuse: Option<(&StoredAccounts, &std::collections::HashSet<String>)>,
) -> ServerResult<StoredAccounts> {
    let mut accounts = registered;
    let store = AccountLimitStore::new(pool);
    let now = now_ms;
    let roster = store.roster_union(org_id).await?;
    let registry_only = has_registry || roster.is_some();
    for account in roster.unwrap_or_default() {
        let entry = accounts.entry(account.account_id.clone()).or_insert_with(|| AccountRows {
            agent: account.agent.clone(),
            name: account.name.clone(),
            ..AccountRows::default()
        });
        entry.created_at_ms = match (entry.created_at_ms, account.created_at_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
    let windows = store.latest_windows(org_id, None).await?;
    let facts = store.credential_facts(org_id, None).await?;
    let collectors = store.collector_states(org_id).await?;
    // Every status with its in-flight refreshes: [`StoredAccounts::at`]
    // leaves out those of a device that stopped restating them.
    let statuses = store.device_statuses(org_id, i64::MIN).await?;
    let bindings = store.latest_bindings(org_id, None).await?;

    for row in windows {
        // A `load` report (Q86 of `specs/Vault-Account-Credentials-Operations.md`)
        // carries live sessions, not a limit: no surface renders it.
        if ah_account_limits::is_load_window(row.values.window_kind, &row.values.scope) {
            continue;
        }
        let marker = is_five_hour_limit_marker(row.values.window_kind, &row.values.scope);
        if let Some(entry) = account_entry(&mut accounts, &row.values.account_id, registry_only) {
            // Milestone AL48: a 5-hour-limit marker is evidence, not a
            // window; no surface renders it.
            if marker {
                entry.five_hour_markers.push(row);
            } else {
                entry.windows.push(row);
            }
        }
    }
    for row in facts {
        if let Some(entry) = account_entry(&mut accounts, &row.account_id, registry_only) {
            entry.facts.push(row);
        }
    }
    for row in collectors {
        if let Some(entry) = account_entry(&mut accounts, &row.account_id, registry_only) {
            entry.collectors.push(row);
        }
    }
    // Milestone EWS10: a binding is attached to a listed account only; it
    // adds no account to the list (the proxy that bound a session reports
    // the account's windows too).
    // A binding of an account only a device's status adds waits for it
    // ([`StoredAccounts::at`]).
    let mut unattached_bindings = Vec::new();
    for row in bindings {
        let binding = ah_rest_api_contract::AccountLatestBinding {
            reason: row.reason,
            reset_ordering_decided: row.reset_ordering_decided,
            at_ms: row.at_ms,
        };
        match accounts.get_mut(&row.account_id) {
            Some(entry) => entry.latest_binding = Some(binding),
            None => unattached_bindings.push((row.account_id, binding)),
        }
    }
    // AL-AREQ13: the fleet's recent observations of the two windows the
    // runway reads, read once per account that reports the window.
    for (account_id, rows) in accounts.iter_mut() {
        let reports = |kind: WindowKind| {
            rows.windows
                .iter()
                .any(|row| row.values.window_kind == kind && row.values.scope.is_empty())
        };
        let (reports_5h, reports_week) =
            (reports(WindowKind::Rolling5h), reports(WindowKind::Weekly));
        // An account whose runway windows' latest rows changed since the
        // earlier reading is read again even without a notice naming it:
        // another connection's observation (production 0.6.18 HF-al-view,
        // the fingerprint probe leaves such a write to the next rebuild).
        let earlier = reuse.and_then(|(earlier, written)| {
            (!written.contains(account_id))
                .then(|| earlier.accounts.get(account_id))
                .flatten()
                .filter(|earlier| same_runway_windows(&rows.windows, &earlier.windows))
        });
        if let Some(earlier) = earlier {
            if reports_5h {
                rows.rolling_5h_samples = earlier.rolling_5h_samples.clone();
            }
            if reports_week {
                rows.weekly_samples = earlier.weekly_samples.clone();
            }
            continue;
        }
        if reports_5h {
            rows.rolling_5h_samples =
                burn_samples(&store, org_id, account_id, WindowKind::Rolling5h, now).await?;
        }
        if reports_week {
            rows.weekly_samples =
                burn_samples(&store, org_id, account_id, WindowKind::Weekly, now).await?;
        }
    }
    Ok(StoredAccounts {
        accounts,
        statuses,
        unattached_bindings,
        registry_only,
    })
}

/// Whether `a` and `b` hold the same latest rows of the two windows the
/// runway reads (the account-wide 5-hour and weekly windows): the same
/// observation, written at the same time.
fn same_runway_windows(a: &[LatestWindowRow], b: &[LatestWindowRow]) -> bool {
    let runway = |rows: &[LatestWindowRow]| {
        rows.iter()
            .filter(|row| {
                matches!(
                    row.values.window_kind,
                    WindowKind::Rolling5h | WindowKind::Weekly
                ) && row.values.scope.is_empty()
            })
            .map(|row| {
                (
                    row.values.window_kind.as_str(),
                    row.values.observation_id.to_string(),
                    row.updated_at_ms,
                )
            })
            .collect::<Vec<_>>()
    };
    runway(a) == runway(b)
}

/// The observations of the last [`ah_account_limits::RUNWAY_LOOKBACK_MS`] of
/// one account-wide window, from the merged history of every device
/// (`account_limit_observations`, AL-AREQ13), oldest first. An observation
/// that lay in this server's future when it was stored is left out, as it
/// never became a latest row either.
async fn burn_samples(
    store: &AccountLimitStore<'_>,
    org_id: &str,
    account_id: &str,
    kind: WindowKind,
    now_ms: i64,
) -> ServerResult<Vec<ah_account_limits::BurnSample>> {
    let key = ah_local_db::WindowKey {
        account_id,
        window_kind: kind,
        scope: "",
    };
    let since = now_ms.saturating_sub(ah_account_limits::RUNWAY_LOOKBACK_MS);
    // The newest rows of the range: a rate needs the recent end.
    let page = store.history_page(org_id, key, Some(since), None, BURN_SAMPLES_MAX).await?;
    Ok(page
        .rows
        .into_iter()
        .filter(|row| !row.future_skew)
        .filter_map(|row| {
            let values = row.observation.values;
            Some(ah_account_limits::BurnSample {
                at_ms: values.observed_at_ms,
                used_percent: values.used_percent?,
                reset_at_ms: values.reset_at_ms,
            })
        })
        .collect())
}

/// The most observations of one window the runway reads (the newest of the
/// lookback): 30 minutes of a fleet's observations is a few hundred at most.
const BURN_SAMPLES_MAX: i64 = 2_000;

/// Add one device's pushed status (milestone AL39) to the accounts it names,
/// each entry with the device's id. A list that does not decode (written by
/// a newer hub's schema, or damaged) is left out and logged, never served
/// half-read; the other lists of the device still are.
fn add_device_status(
    accounts: &mut BTreeMap<String, AccountRows>,
    status: &ah_local_db::DeviceStatusRow,
    registry_only: bool,
) {
    use ah_rest_api_contract::{
        AccountLimitsDeviceCollector, AccountLimitsDeviceRefreshRecord,
        AccountLimitsDeviceRefreshing,
    };
    fn decode<T: serde::de::DeserializeOwned>(json: &str, device_id: &str, what: &str) -> Vec<T> {
        serde_json::from_str(json).unwrap_or_else(|_| {
            tracing::warn!(
                device_id,
                what,
                "account limits: a stored device status does not decode"
            );
            Vec::new()
        })
    }
    let device = &status.device_id;
    for entry in
        decode::<AccountLimitsDeviceCollector>(&status.collectors_json, device, "collectors")
    {
        if let Some(rows) = account_entry(accounts, &entry.account_id, registry_only) {
            let mut collector = entry.collector;
            collector.device_id = Some(device.clone());
            rows.device_collectors.push(collector);
        }
    }
    for entry in
        decode::<AccountLimitsDeviceRefreshing>(&status.refreshing_json, device, "refreshing")
    {
        if let Some(rows) = account_entry(accounts, &entry.account_id, registry_only) {
            let mut refreshing = entry.refreshing;
            refreshing.device_id = Some(device.clone());
            rows.device_refreshing.push(refreshing);
        }
    }
    for entry in decode::<AccountLimitsDeviceRefreshRecord>(
        &status.last_refresh_json,
        device,
        "last_refresh",
    ) {
        if let Some(rows) = account_entry(accounts, &entry.account_id, registry_only) {
            let mut last = entry.last_refresh;
            last.device_id = Some(device.clone());
            let fallback = entry.last_fallback.map(|mut fallback| {
                fallback.device_id = Some(device.clone());
                fallback
            });
            rows.device_records.push((last, fallback));
        }
    }
}

impl AccountRows {
    /// Replace each device's stored `signed_in` with what the account's
    /// later provider evidence makes of it
    /// ([`ah_account_limits::signed_in_given_evidence`]; AL-INVALID-FIX): a
    /// turn the proxy relayed after an `invalid` verification or a refused
    /// collector shows the credential works. Applied once, here, so the
    /// list, the SSE events, the credential summary and the CLI's offline
    /// reading all serve the same state; the stored rows are not changed.
    fn weigh_later_evidence(&mut self, now_ms: i64) {
        // The latest attempt of a collector that was refused (AL10). It
        // stays the verdict's time until a collector succeeds or the
        // credential changes, which AL6's recomputation already applies.
        let collector_verdict_at_ms = self
            .collectors
            .iter()
            .filter(|row| {
                matches!(
                    row.last_outcome,
                    Some(CollectorOutcome::SignedOut | CollectorOutcome::Invalid)
                )
            })
            .filter_map(|row| row.last_attempt_at_ms)
            .max();
        let windows = self.window_values();
        for facts in &mut self.facts {
            facts.signed_in =
                signed_in_given_evidence(facts, collector_verdict_at_ms, &windows, now_ms);
        }
    }
}

/// The rows of `account_id`. An account with no registry entry is added when
/// `registry_only` is false, and is `None` (not listed) when it is true.
fn account_entry<'a>(
    accounts: &'a mut BTreeMap<String, AccountRows>,
    account_id: &str,
    registry_only: bool,
) -> Option<&'a mut AccountRows> {
    if registry_only {
        return accounts.get_mut(account_id);
    }
    Some(accounts.entry(account_id.to_string()).or_insert_with(|| {
        let (agent, name) = split_account_id(account_id);
        AccountRows {
            agent,
            name,
            ..AccountRows::default()
        }
    }))
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

impl AccountRows {
    fn window_values(&self) -> Vec<WindowValues> {
        self.windows.iter().map(|row| row.values.clone()).collect()
    }

    /// The scheduler's current interval for the account (spec § Staleness:
    /// `next_due_at_ms - last_attempt_at_ms`), the shortest among its
    /// collectors; `None` when no scheduler covers it.
    fn expected_interval_ms(&self) -> Option<i64> {
        self.collectors
            .iter()
            .filter_map(|row| row.next_due_at_ms?.checked_sub(row.last_attempt_at_ms?))
            .filter(|interval| *interval > 0)
            .min()
    }

    /// The newest facts of any device.
    fn newest_facts(&self) -> Option<&CredentialFacts> {
        self.facts.iter().max_by_key(|facts| facts.observed_at_ms)
    }

    fn signed_in(&self) -> SignedInState {
        self.newest_facts().map_or(SignedInState::Unknown, |facts| facts.signed_in)
    }

    fn plan_tier(&self) -> Option<String> {
        self.facts
            .iter()
            .filter(|facts| facts.plan_tier.is_some())
            .max_by_key(|facts| facts.observed_at_ms)
            .and_then(|facts| facts.plan_tier.clone())
    }

    /// The provider of the newest window, else the registry's, else
    /// whatever the agent implies.
    fn limit_provider(&self) -> LimitProvider {
        self.windows
            .iter()
            .max_by_key(|row| row.values.observed_at_ms)
            .map(|row| row.values.limit_provider)
            .or(self.registry_provider)
            .or_else(|| {
                self.agent
                    .parse::<ah_domain_types::AgentSoftware>()
                    .ok()
                    .map(|agent| limit_provider_for(agent, None))
            })
            .unwrap_or(LimitProvider::Unknown)
    }

    fn availability(&self, now_ms: i64) -> Availability {
        availability(
            &self.window_values(),
            self.signed_in(),
            now_ms,
            self.expected_interval_ms(),
        )
    }

    /// The account-wide `rolling_5h` row, served or superseded.
    fn five_hour_window(&self) -> Option<&LatestWindowRow> {
        let account_wide = |row: &&LatestWindowRow| {
            row.values.window_kind == WindowKind::Rolling5h && row.values.scope.is_empty()
        };
        self.windows.iter().find(account_wide).or(self.superseded_five_hour.as_ref())
    }

    /// The account's latest marker of `signal` and its row (milestone AL48).
    fn five_hour_marker(
        &self,
        signal: FiveHourSignal,
    ) -> Option<(&LatestWindowRow, FiveHourMarker)> {
        self.five_hour_markers
            .iter()
            .filter_map(|row| {
                let values = &row.values;
                let (of, marker) = FiveHourMarker::of_row(
                    values.window_kind,
                    &values.scope,
                    values.label.as_deref(),
                    values.observed_at_ms,
                )?;
                (of == signal).then_some((row, marker))
            })
            .max_by_key(|(_, marker)| marker.observed_at_ms)
    }

    /// The account's 5-hour limit (milestone AL48;
    /// `ah_account_limits::five_hour_limit_state` over its latest markers and
    /// its 5-hour window, served or superseded, with the window's source: a
    /// header reading cannot flip an absent verdict back unless it is
    /// limited).
    fn five_hour_limit(&self) -> FiveHourLimit {
        five_hour_limit_state(
            self.five_hour_marker(FiveHourSignal::UsageApi).map(|(_, marker)| marker),
            self.five_hour_marker(FiveHourSignal::UsagePage).map(|(_, marker)| marker),
            self.five_hour_window().map(|row| FiveHourReading::of_values(&row.values)),
        )
    }

    /// Milestone AL48: when the 5-hour limit is absent, move the superseded
    /// account-wide `rolling_5h` row out of `windows`, so that nothing served
    /// reads it. Idempotent: the state counts the superseded row too.
    fn supersede_absent_five_hour(&mut self) {
        if !self.five_hour_limit().is_absent() {
            return;
        }
        if let Some(index) = self.windows.iter().position(|row| {
            row.values.window_kind == WindowKind::Rolling5h && row.values.scope.is_empty()
        }) {
            self.superseded_five_hour = Some(self.windows.remove(index));
        }
    }

    /// The served 5-hour limit (milestone AL48), for an `anthropic` account;
    /// `None` for the other providers.
    fn five_hour_limit_view(&self) -> Option<AccountFiveHourLimit> {
        if self.limit_provider() != LimitProvider::Anthropic {
            return None;
        }
        let limit = self.five_hour_limit();
        let tier = ClaudePlanTier::of(self.plan_tier().as_deref());
        let evidence = match limit.decided_by {
            Some(FiveHourEvidence::Marker(signal)) => self
                .five_hour_marker(signal)
                .map(|(row, marker)| (signal.as_str(), marker.verdict.as_str(), row)),
            Some(FiveHourEvidence::Window) => {
                self.five_hour_window().map(|row| ("window", "present", row))
            }
            None => None,
        }
        .map(|(signal, verdict, row)| AccountFiveHourEvidence {
            signal: signal.to_string(),
            verdict: verdict.to_string(),
            source: row.values.source.as_str().to_string(),
            source_detail: row.values.source_detail.clone(),
            observed_at_ms: row.values.observed_at_ms,
            device_id: row.values.device_id.clone(),
        });
        Some(AccountFiveHourLimit {
            state: limit.state.as_str().to_string(),
            reason: limit.reason.map(|reason| reason.as_str().to_string()),
            verified: ah_account_limits::verified(limit.state, tier),
            evidence,
        })
    }

    /// The plan tier after the 2026-10-30 rename (milestone AL48), for an
    /// `anthropic` account; `None` for the other providers.
    fn plan_view(&self) -> Option<AccountPlan> {
        if self.limit_provider() != LimitProvider::Anthropic {
            return None;
        }
        let plan_tier = self.plan_tier();
        Some(AccountPlan {
            tier: ClaudePlanTier::of(plan_tier.as_deref()).as_str().to_string(),
            label: ClaudePlanTier::label(plan_tier.as_deref()),
            raw_tier: plan_tier,
        })
    }

    /// The newest time anything stored about the account was written.
    fn last_changed_ms(&self) -> Option<i64> {
        let windows = self
            .windows
            .iter()
            .chain(&self.five_hour_markers)
            .chain(&self.superseded_five_hour)
            .map(|row| row.updated_at_ms);
        let facts = self.facts.iter().map(|facts| facts.observed_at_ms);
        let collectors = self.collectors.iter().map(|row| row.updated_at_ms);
        windows.chain(facts).chain(collectors).max()
    }
}

fn availability_view(availability: &Availability) -> AccountAvailability {
    AccountAvailability {
        state: match availability.state {
            AvailabilityState::Now => "now",
            AvailabilityState::At => "at",
            AvailabilityState::Unknown => "unknown",
        }
        .to_string(),
        available_at_ms: availability.available_at_ms,
        reason: availability.reason.map(|reason| {
            match reason {
                AvailabilityReason::SignedOut => "signed_out",
                AvailabilityReason::Invalid => "invalid",
                AvailabilityReason::NoSource => "no_source",
                AvailabilityReason::LimitedResetUnknown => "limited_reset_unknown",
                AvailabilityReason::Stale => "stale",
            }
            .to_string()
        }),
        stale: availability.stale,
    }
}

fn freshness_name(freshness: Freshness) -> &'static str {
    match freshness {
        Freshness::Held => "held",
        Freshness::RolledOver => "rolled_over",
        Freshness::Fresh => "fresh",
        Freshness::Stale => "stale",
    }
}

fn window_view(
    values: &WindowValues,
    now_ms: i64,
    expected_interval_ms: Option<i64>,
) -> AccountLimitWindow {
    let view = view_window(values, now_ms, expected_interval_ms);
    AccountLimitWindow {
        window_kind: values.window_kind.as_str().to_string(),
        scope: values.scope.clone(),
        label: values.label.clone(),
        used_percent: view.used_percent,
        used: values.used,
        limit_value: values.limit_value,
        unit: values.unit.clone(),
        status: view.status.as_str().to_string(),
        reset_at_ms: values.reset_at_ms,
        window_seconds: values.window_seconds,
        observed_at_ms: values.observed_at_ms,
        freshness: freshness_name(view.freshness).to_string(),
        source: values.source.as_str().to_string(),
        source_detail: values.source_detail.clone(),
        device_id: values.device_id.clone(),
    }
}

fn facts_view(facts: &CredentialFacts) -> AccountCredentialFacts {
    AccountCredentialFacts {
        device_id: facts.device_id.clone(),
        signed_in: facts.signed_in.as_str().to_string(),
        credential_kind: facts.credential_kind.map(|kind| kind.as_str().to_string()),
        access_expires_at_ms: facts.access_expires_at_ms,
        refresh_expires_at_ms: facts.refresh_expires_at_ms,
        issued_token_expires_at_ms: facts.issued_token_expires_at_ms,
        session_expires_at_ms: facts.session_expires_at_ms,
        plan_tier: facts.plan_tier.clone(),
        last_verified_at_ms: facts.last_verified_at_ms,
        last_verify_result: facts.last_verify_result.map(|result| result.as_str().to_string()),
        refresh_urgency: facts.refresh_urgency.map(|urgency| urgency.as_str().to_string()),
        factors: facts
            .factors
            .iter()
            .map(|factor| AccountCredentialFactor {
                kind: factor.kind.clone(),
                label: factor.label.clone(),
                enrolled_at: factor.enrolled_at,
            })
            .collect(),
        observed_at_ms: facts.observed_at_ms,
        source: facts.source.as_str().to_string(),
    }
}

pub(crate) fn collector_view(row: &CollectorStateRow) -> AccountLimitCollector {
    AccountLimitCollector {
        collector: row.collector.clone(),
        last_outcome: row.last_outcome.map(|outcome| outcome.as_str().to_string()),
        last_success_at_ms: row.last_success_at_ms,
        next_due_at_ms: row.next_due_at_ms,
        backoff_until_ms: row.backoff_until_ms,
        refused_requests: row
            .refused_requests
            .iter()
            .map(|refused| AccountLimitRefusedRequest {
                host: refused.host.clone(),
                path: refused.path.clone(),
                count: refused.count,
            })
            .collect(),
        last_variant: row.last_variant.clone(),
        last_exercise_outcome: row
            .exercise
            .last_outcome
            .map(|outcome| outcome.as_str().to_string()),
        last_exercise_at_ms: row.exercise.last_at_ms,
        disagrees_with: row.exercise.disagrees_with().map(str::to_string),
        // The routes fill this server's own device (milestone AL39).
        device_id: None,
    }
}

/// The account's credential summary (AL4b), computed by the contract's one
/// rule over the facts as served, so the list, the event and every client
/// agree on it.
fn credential_summary(rows: &AccountRows) -> AccountCredentialSummary {
    let facts: Vec<AccountCredentialFacts> = rows.facts.iter().map(facts_view).collect();
    AccountCredentialSummary::of(&rows.agent, &facts)
}

/// The account's pacing (milestone AL28; spec § "Pacing and the
/// underutilization score"), by `ah_account_limits::pacing` over the windows
/// as served, so that it agrees with what a client computes from the same
/// list (the WebUI evaluates the same rule). The windows were rendered from
/// typed rows, so every kind and status parses; one that did not would be
/// left out rather than guessed.
/// The pacing rules' view of the windows as served (a window whose kind or
/// status this server cannot parse is left out).
fn pacing_inputs(windows: &[AccountLimitWindow]) -> Vec<PacingWindow<'_>> {
    windows
        .iter()
        .filter_map(|window| {
            Some(PacingWindow {
                kind: WindowKind::parse(&window.window_kind).ok()?,
                scope: &window.scope,
                used_percent: window.used_percent,
                status: WindowStatus::parse(&window.status).ok()?,
                reset_at_ms: window.reset_at_ms,
                window_seconds: window.window_seconds,
            })
        })
        .collect()
}

fn pacing_view(
    windows: &[AccountLimitWindow],
    now_ms: i64,
    five_hour_limit: FiveHourLimitState,
) -> AccountPacing {
    let read = ah_account_limits::pacing_with(&pacing_inputs(windows), now_ms, five_hour_limit);
    AccountPacing {
        state: read.state.as_str().to_string(),
        score: read.score,
        used_fraction: read.used_fraction,
        expected_fraction: read.expected_fraction,
        depleted_window: read.depleted_window.map(|kind| kind.as_str().to_string()),
        nearest_reset_at_ms: read.nearest_reset_at_ms,
        // Milestone AL48: said only when it is not the 5-hour window, so an
        // answer for every other account is unchanged.
        basis: (read.basis == PacingBasis::Weekly).then(|| read.basis.as_str().to_string()),
    }
}

/// The ETAs to the limits of the account-wide 5-hour and weekly windows
/// (milestone AL44), by the one rule over the windows as served.
fn limit_eta_view(
    windows: &[AccountLimitWindow],
    now_ms: i64,
    five_hour_limit: FiveHourLimitState,
) -> AccountLimitEtas {
    let read = ah_account_limits::limit_etas_with(&pacing_inputs(windows), now_ms, five_hour_limit);
    let view = |eta: ah_account_limits::LimitEta| AccountLimitEta {
        state: eta.state.as_str().to_string(),
        at_ms: eta.at_ms,
    };
    AccountLimitEtas {
        rolling_5h: read.rolling_5h.map(view),
        weekly: read.weekly.map(view),
    }
}

/// The runways of the account-wide 5-hour and weekly windows (AL-AREQ13):
/// the fleet's burn rate of the last 30 minutes ([`AccountRows`]'s samples)
/// over the windows as served, by the one rule of
/// [`ah_account_limits::runways_with`]. `None` for an account with neither
/// window.
fn runway_view(
    rows: &AccountRows,
    windows: &[AccountLimitWindow],
    now_ms: i64,
    five_hour_limit: FiveHourLimitState,
) -> Option<AccountRunways> {
    let read = ah_account_limits::runways_with(
        &pacing_inputs(windows),
        ah_account_limits::RunwaySamples {
            rolling_5h: &rows.rolling_5h_samples,
            weekly: &rows.weekly_samples,
        },
        now_ms,
        five_hour_limit,
    );
    if read.rolling_5h.is_none() && read.weekly.is_none() {
        return None;
    }
    let view = |runway: ah_account_limits::Runway| AccountRunway {
        state: runway.state.as_str().to_string(),
        at_ms: runway.at_ms,
        rate_pct_per_hour: runway.rate_pct_per_hour,
    };
    Some(AccountRunways {
        rolling_5h: read.rolling_5h.map(view),
        weekly: read.weekly.map(view),
        binding: read.binding.map(|kind| kind.as_str().to_string()),
    })
}

/// An account's plan read by the subscription model (AL31): the family of
/// its limit provider and its tier, known by name or kept verbatim. `None`
/// for a provider without a modelled subscription family.
fn subscription_view(
    limit_provider: &str,
    plan_tier: Option<&str>,
) -> Option<ah_rest_api_contract::AccountSubscriptionView> {
    let view = ah_subscriptions::account_plan::plan_view(limit_provider, plan_tier)?;
    Some(ah_rest_api_contract::AccountSubscriptionView {
        family: view.family_name().to_string(),
        tier: view.tier_name().map(str::to_string),
        raw_tier: plan_tier.map(str::trim).filter(|plan| !plan.is_empty()).map(str::to_string),
        // The surfaces one subscription entitles come from the Grok
        // subscriptions adapter (Subscription-Model SM2), not yet wired.
        surfaces: Vec::new(),
    })
}

fn account_view(account_id: &str, rows: &AccountRows, now_ms: i64) -> AccountLimits {
    let expected = rows.expected_interval_ms();
    let limit_provider = rows.limit_provider();
    let five_hour_state = rows.five_hour_limit().state;
    let windows: Vec<AccountLimitWindow> = rows
        .windows
        .iter()
        .map(|row| window_view(&row.values, now_ms, expected))
        .collect();
    AccountLimits {
        account_id: account_id.to_string(),
        agent: rows.agent.clone(),
        name: rows.name.clone(),
        limit_provider: limit_provider.as_str().to_string(),
        plan_tier: rows.plan_tier(),
        subscription: subscription_view(limit_provider.as_str(), rows.plan_tier().as_deref()),
        signed_in: rows.signed_in().as_str().to_string(),
        availability: availability_view(&rows.availability(now_ms)),
        // Milestone AL27: the banked resets, by the contract's one rule over
        // the windows as served.
        reset_credits: AccountResetCredits::of(limit_provider.as_str(), &windows),
        // Milestone AL28: the 5-hour underutilization score and its inputs, by
        // the one rule over the windows as served (AL48: on the weekly window
        // when the 5-hour limit is absent).
        pacing: Some(pacing_view(&windows, now_ms, five_hour_state)),
        // Milestone AL44: when the 5-hour and weekly windows run out at the
        // current burn rate, from the same inputs.
        limit_eta: Some(limit_eta_view(&windows, now_ms, five_hour_state)),
        // AL-AREQ13: the near-term figure the session viewer shows, from the
        // fleet's burn of the last 30 minutes.
        runway: runway_view(rows, &windows, now_ms, five_hour_state),
        // Milestone AL48: the 5-hour limit and the renamed plan tier.
        five_hour_limit: rows.five_hour_limit_view(),
        plan: rows.plan_view(),
        created_at_ms: rows.created_at_ms,
        windows,
        credentials: rows.facts.iter().map(facts_view).collect(),
        // This server's own rows with its device, then every device's pushed
        // rows with theirs (milestone AL39).
        collectors: rows
            .collectors
            .iter()
            .map(|row| AccountLimitCollector {
                device_id: rows.own_device_id.clone(),
                ..collector_view(row)
            })
            .chain(rows.device_collectors.iter().cloned())
            .collect(),
        no_limit_source: !limit_provider.has_limit_source(),
        credential_summary: Some(credential_summary(rows)),
        // The newest refresh and records other devices pushed (milestone
        // AL39); the routes add this daemon's own from its scheduler
        // (`mark_refreshing`), keeping the newer.
        refreshing: rows
            .device_refreshing
            .iter()
            .max_by_key(|refreshing| refreshing.started_at_ms)
            .cloned(),
        last_refresh: newest_record(&rows.device_records).map(|(last, _)| last.clone()),
        last_fallback: rows
            .device_records
            .iter()
            .filter_map(|(_, fallback)| fallback.as_ref())
            .max_by_key(|fallback| fallback.finished_at_ms)
            .cloned(),
        vault_credentials: rows.vault_credentials.clone(),
        // Milestone EWS10: the stored row a proxy pushed, left out of the
        // answer for an account with none.
        latest_binding: rows.latest_binding.clone(),
        // The routes set the one-account answer's view (milestone AL40).
        view: None,
    }
}

/// Mark each listed account whose refresh is in flight (milestone AL25;
/// spec § "In-flight refreshes"), and give each its last refresh and last
/// fallback (milestone AL26). Only the default organization's accounts:
/// the scheduler refreshes the device's registry, which belongs to it.
fn mark_refreshing(state: &AppState, org_id: &str, accounts: &mut [AccountLimits]) {
    mark_refreshing_with(
        &state.config.account_limits_manual_refresh,
        state.config.account_limits_device_id.as_deref(),
        org_id,
        accounts,
    );
}

/// [`mark_refreshing`] over the daemon's refresh handle and device id (the
/// relay's local copy holds them without the server state, milestone AL40).
fn mark_refreshing_with(
    manual: &crate::account_limits::manual::ManualRefresh,
    own_device_id: Option<&str>,
    org_id: &str,
    accounts: &mut [AccountLimits],
) {
    if org_id != ah_local_db::DEFAULT_TENANT_ID {
        return;
    }
    let refreshing = manual.refreshing();
    // Milestone AL26: each account's last refresh and last fallback, kept by
    // the same scheduler.
    let records = manual.refresh_records();
    if refreshing.is_empty() && records.is_empty() {
        return;
    }
    // Milestone AL39: this daemon's own entries carry its device, and an
    // entry another device pushed (a hub that also refreshes) stays when it
    // is the newer one.
    let own = own_device_id.map(str::to_string);
    let mine = |mut refreshing: ah_rest_api_contract::AccountRefreshing| {
        refreshing.device_id = own.clone();
        refreshing
    };
    let mine_record = |mut record: ah_rest_api_contract::AccountLastRefresh| {
        record.device_id = own.clone();
        record
    };
    for account in accounts {
        if let Some(local) = refreshing.get(&account.account_id).cloned().map(mine) {
            if account
                .refreshing
                .as_ref()
                .is_none_or(|pushed| pushed.started_at_ms <= local.started_at_ms)
            {
                account.refreshing = Some(local);
            }
        }
        if let Some((last, fallback)) = records.get(&account.account_id).cloned() {
            let last = mine_record(last);
            if account
                .last_refresh
                .as_ref()
                .is_none_or(|pushed| pushed.finished_at_ms <= last.finished_at_ms)
            {
                account.last_refresh = Some(last);
            }
            if let Some(fallback) = fallback.map(mine_record) {
                if account
                    .last_fallback
                    .as_ref()
                    .is_none_or(|pushed| pushed.finished_at_ms <= fallback.finished_at_ms)
                {
                    account.last_fallback = Some(fallback);
                }
            }
        }
    }
}

/// The newest of `records` by when its last refresh finished.
fn newest_record(
    records: &[(
        ah_rest_api_contract::AccountLastRefresh,
        Option<ah_rest_api_contract::AccountLastRefresh>,
    )],
) -> Option<&(
    ah_rest_api_contract::AccountLastRefresh,
    Option<ah_rest_api_contract::AccountLastRefresh>,
)> {
    records.iter().max_by_key(|(last, _)| last.finished_at_ms)
}

/// Whether the account passes the query's `provider` and `agent` filters.
fn matches_filters(query: &AccountLimitsQuery, rows: &AccountRows) -> bool {
    query
        .provider
        .as_deref()
        .is_none_or(|provider| rows.limit_provider().as_str() == provider)
        && query.agent.as_deref().is_none_or(|agent| rows.agent == agent)
}

/// The list the query asks for, at `now_ms`.
pub(crate) fn list_view(
    accounts: &BTreeMap<String, AccountRows>,
    query: &AccountLimitsQuery,
    now_ms: i64,
) -> AccountLimitsList {
    let selected: Vec<(&String, &AccountRows)> = accounts
        .iter()
        .filter(|(_, rows)| matches_filters(query, rows))
        .filter(|(_, rows)| {
            query
                .changed_since
                .is_none_or(|since| rows.last_changed_ms().is_some_and(|changed| changed > since))
        })
        .collect();
    match query.sort.unwrap_or_default() {
        AccountLimitsSort::Availability => {
            let mut entries: Vec<(AvailabilityEntry, &AccountRows)> = selected
                .into_iter()
                .map(|(account_id, rows)| {
                    let entry = AvailabilityEntry {
                        account_id: account_id.clone(),
                        availability: rows.availability(now_ms),
                        peak_used_percent: peak_used_percent(
                            &rows.window_values(),
                            now_ms,
                            rows.expected_interval_ms(),
                        ),
                    };
                    (entry, rows)
                })
                .collect();
            entries.sort_by(|(a, _), (b, _)| availability_order(a, b));
            AccountLimitsList {
                now_ms,
                accounts: entries
                    .iter()
                    .map(|(entry, rows)| account_view(&entry.account_id, rows, now_ms))
                    .collect(),
                sync_status: None,
                view: None,
            }
        }
        AccountLimitsSort::Provider => {
            // By limit provider; within one, the depleted groups by their
            // reset, then the weekly remaining share (milestone AL45). The
            // order is the terminal surfaces' (`dense::sort_accounts`), over
            // the accounts as served at `now_ms`, so the list and every
            // client that re-sorts it agree.
            let mut accounts: Vec<AccountLimits> = selected
                .into_iter()
                .map(|(account_id, rows)| account_view(account_id, rows, now_ms))
                .collect();
            ah_account_limits_hub::dense::sort_accounts(
                &mut accounts,
                ah_account_limits_hub::dense::DenseOrder::Provider,
                now_ms,
            );
            AccountLimitsList {
                now_ms,
                accounts,
                sync_status: None,
                view: None,
            }
        }
    }
}

/// The list `GET /api/v1/account-limits` answers for `query` at `now_ms`,
/// read straight from `pool` and `registry` rather than through a server.
///
/// For `ah credentials status` when no daemon can be reached (milestone AL4):
/// it opens the daemon database read-only and must show what the daemon
/// would, so it renders through the same join, freshness and availability
/// rules. Like the route it reads only the registry's names, agents and
/// credential kinds, never a stored credential, and an unreadable registry is
/// an error with a fixed message.
pub async fn read_account_limits_list(
    pool: &AnyPool,
    registry: Option<&ah_credentials::CredentialsConfig>,
    org_id: &str,
    query: &AccountLimitsQuery,
    now_ms: i64,
) -> ServerResult<AccountLimitsList> {
    let accounts = read_accounts_from(pool, registry, org_id, None).await?;
    Ok(list_view(&accounts, query, now_ms))
}

/// Every listed account (the same accounts as `GET /api/v1/account-limits`)
/// as that route renders it at `now_ms`, by account id. For the summary the
/// credentials REST API attaches to each registry account (milestone AL7,
/// `crate::registry_credentials_provider`), so both surfaces agree.
pub(crate) async fn read_account_limits_by_id(
    pool: &AnyPool,
    registry: Option<&ah_credentials::CredentialsConfig>,
    org_id: &str,
    now_ms: i64,
) -> ServerResult<BTreeMap<String, AccountLimits>> {
    let accounts = read_accounts_from(pool, registry, org_id, None).await?;
    Ok(accounts
        .iter()
        .map(|(account_id, rows)| (account_id.clone(), account_view(account_id, rows, now_ms)))
        .collect())
}

// ---------------------------------------------------------------------------
// The relay's local copy (milestone AL40)
// ---------------------------------------------------------------------------

/// What the device daemon's local copy is read from
/// (`crate::account_limits::relay::DaemonLocalCopy`): the daemon database, its
/// registry, its device id and its refresh handle, without the server state.
pub(crate) struct LocalReadSources<'a> {
    pub(crate) pool: &'a AnyPool,
    pub(crate) registry: Option<&'a ah_credentials::CredentialsConfig>,
    pub(crate) device_id: Option<&'a str>,
    pub(crate) manual: &'a crate::account_limits::manual::ManualRefresh,
}

/// Keep only what `device_id` observed (`scope: own_device`; spec § "The
/// local fallback copy", "Its staleness bound"): its windows and credential
/// facts, and the collector rows of this database (which are its own); the
/// entries other devices pushed go. Without a device id nothing observed
/// can be shown as this device's.
fn keep_own_device(accounts: &mut BTreeMap<String, AccountRows>, device_id: Option<&str>) {
    for rows in accounts.values_mut() {
        rows.windows.retain(|row| Some(row.values.device_id.as_str()) == device_id);
        rows.facts.retain(|facts| Some(facts.device_id.as_str()) == device_id);
        if device_id.is_none() {
            rows.collectors.clear();
        }
        rows.device_collectors.clear();
        rows.device_refreshing.clear();
        rows.device_records.clear();
        // Milestone EWS10: a binding is a proxy's report, never this
        // device's observation.
        rows.latest_binding = None;
    }
}

/// The daemon's accounts as its local copy holds them, for `scope`.
async fn local_accounts(
    sources: &LocalReadSources<'_>,
    scope: CopyScope,
) -> ServerResult<BTreeMap<String, AccountRows>> {
    let mut accounts = read_accounts_from(
        sources.pool,
        sources.registry,
        ah_local_db::DEFAULT_TENANT_ID,
        sources.device_id,
    )
    .await?;
    if scope == CopyScope::OwnDevice {
        keep_own_device(&mut accounts, sources.device_id);
    }
    Ok(accounts)
}

/// The local copy's list, rendered as the daemon's own list route renders it
/// (without `sync_status`, which the route adds, and without `view`, which
/// the reader sets).
pub(crate) async fn local_list(
    sources: &LocalReadSources<'_>,
    query: &AccountLimitsQuery,
    scope: CopyScope,
) -> ServerResult<AccountLimitsList> {
    let accounts = local_accounts(sources, scope).await?;
    let mut list = list_view(&accounts, query, now_ms());
    mark_refreshing_with(
        sources.manual,
        sources.device_id,
        ah_local_db::DEFAULT_TENANT_ID,
        &mut list.accounts,
    );
    Ok(list)
}

/// The local copy's answer for one account.
pub(crate) async fn local_account(
    sources: &LocalReadSources<'_>,
    account_id: &str,
    scope: CopyScope,
) -> ServerResult<AccountLimits> {
    let accounts = local_accounts(sources, scope).await?;
    let rows = accounts
        .get(account_id)
        .ok_or_else(|| ServerError::NotFound(ACCOUNT_LIMITS_NO_SUCH_ACCOUNT.to_string()))?;
    let mut view = [account_view(account_id, rows, now_ms())];
    mark_refreshing_with(
        sources.manual,
        sources.device_id,
        ah_local_db::DEFAULT_TENANT_ID,
        &mut view,
    );
    let [view] = view;
    Ok(view)
}

/// The local copy's history of one window.
pub(crate) async fn local_history(
    sources: &LocalReadSources<'_>,
    account_id: &str,
    query: &ah_rest_api_contract::AccountLimitHistoryQuery,
    scope: CopyScope,
) -> ServerResult<ah_rest_api_contract::AccountLimitHistory> {
    let own_device = match scope {
        CopyScope::Fleet => None,
        CopyScope::OwnDevice => Some(sources.device_id.unwrap_or_default()),
    };
    read_history_of(
        sources.pool,
        sources.registry,
        ah_local_db::DEFAULT_TENANT_ID,
        account_id,
        query,
        now_ms(),
        own_device,
    )
    .await
}

/// How a read route answers on this server (milestone AL40): through the
/// device daemon's relay to its hub, or from this server's own store.
enum Answering {
    /// A device daemon: the relay, for the default organization.
    Relay(std::sync::Arc<crate::account_limits::relay::HubRelay>),
    /// A device daemon's other organizations: its own store, which no hub
    /// view covers (`local_only`).
    DaemonStore,
    /// A server that relays to no hub: it is the hub, its own store is the
    /// fleet view (`hub`).
    Hub,
}

fn answering(state: &AppState, org_id: &str) -> Answering {
    match &state.config.account_limits_hub {
        Some(setup) if org_id == ah_local_db::DEFAULT_TENANT_ID => {
            Answering::Relay(setup.relay(state))
        }
        Some(_) => Answering::DaemonStore,
        None => Answering::Hub,
    }
}

impl Answering {
    /// The view of an answer this server renders from its own store.
    fn own_store_view(&self, now_ms: i64) -> AccountLimitsView {
        match self {
            Answering::Hub => AccountLimitsView::hub(now_ms),
            _ => AccountLimitsView {
                origin: ah_rest_api_contract::view_origin::LOCAL_ONLY.to_string(),
                hub: None,
                as_of_ms: None,
                hub_unreachable_since_ms: None,
                reason: Some(ah_rest_api_contract::view_reason::NOT_CONFIGURED.to_string()),
                scope: None,
            },
        }
    }
}

/// `?view=`: `local` asks for the local copy; anything else is refused, its
/// spelling not echoed.
fn read_mode(query: &AccountLimitsViewQuery) -> ServerResult<ReadMode> {
    match query.view.as_deref() {
        None => Ok(ReadMode::Hub),
        Some(ACCOUNT_LIMITS_VIEW_LOCAL) => Ok(ReadMode::Local),
        Some(_) => Err(ServerError::BadRequest(format!(
            "view must be {ACCOUNT_LIMITS_VIEW_LOCAL}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/api/v1/account-limits",
    params(AccountLimitsQuery, AccountLimitsViewQuery),
    responses(
        (status = 200, description = "Every account's limits, windows, credential facts and availability, with `view` (AL40: on a device daemon with a hub, the hub's fleet view or the marked local copy); never a secret", body = AccountLimitsList),
        (status = 400, description = "`view` other than `local`"),
        (status = 401, description = "No data credential (`data-auth-required`)"),
        (status = 403, description = "A session token not granted `account-limits`"),
        (status = 503, description = "The credential registry could not be read, or neither the hub nor the local copy")
    ),
    tag = "account-limits"
)]
/// `GET /api/v1/account-limits`.
pub async fn list_account_limits(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<AccountLimitsQuery>,
    Query(view): Query<AccountLimitsViewQuery>,
) -> ServerResult<Json<AccountLimitsList>> {
    let mode = read_mode(&view)?;
    Ok(Json(read_limits_list(&state, &tenant, &query, mode).await?))
}

/// The list `GET /api/v1/account-limits` answers for `query`: on a device
/// daemon with a hub the hub's view (or its marked fallback), otherwise this
/// server's own store and registry. Shared with the account picker
/// (`handlers::account_picker`), whose items are this data, so both show the
/// same figures and the same freshness.
pub(crate) async fn read_limits_list(
    state: &AppState,
    tenant: &TenantContext,
    query: &AccountLimitsQuery,
    mode: ReadMode,
) -> ServerResult<AccountLimitsList> {
    let org_id = tenant.org_id().as_str();
    let answering = answering(state, org_id);
    if let Answering::Relay(relay) = &answering {
        let list = relay
            .reader()
            .list(query, mode)
            .await
            .map_err(crate::account_limits::relay::read_error)?
            // This device's own synchronization, whatever the origin.
            .map_value(|list| list.sync_status = sync_status_of(state, org_id));
        return Ok(list.into_inner());
    }
    // Rendered off the async workers, and shared by the reads of the same
    // query within one second of one view (production 0.6.18 HF-al-view).
    let now = now_ms();
    let mut list = crate::account_limits::view::AccountLimitsView::of(state)
        .rendered_list(
            state,
            org_id,
            query,
            state.config.account_limits_device_id.as_deref(),
            now,
        )
        .await?;
    mark_refreshing(state, org_id, &mut list.accounts);
    list.sync_status = sync_status_of(state, org_id);
    list.view = Some(answering.own_store_view(now));
    Ok(list)
}

/// Every account of `org_id` as `GET /api/v1/account-limits` serves it now,
/// in its default order: the inputs of the fleet balance's inference supply
/// (`crate::fleet_balance`), read through the same path as the route
/// (the hub's view on a relaying daemon, this server's store otherwise) so
/// the popup and the account dashboard show one set of numbers.
pub(crate) async fn served_accounts(
    state: &AppState,
    org_id: &str,
) -> ServerResult<Vec<AccountLimits>> {
    let tenant_id = ah_local_db::TenantId::new(org_id)
        .map_err(|error| ServerError::Internal(format!("organization id {org_id:?}: {error}")))?;
    let tenant = TenantContext::new(tenant_id);
    let list = read_limits_list(
        state,
        &tenant,
        &AccountLimitsQuery::default(),
        ReadMode::Hub,
    )
    .await?;
    Ok(list.accounts)
}

#[utoipa::path(
    get,
    path = "/api/v1/account-limits/{account_id}",
    params(
        ("account_id" = String, Path, description = "`<agent>:<name>`, percent-encoded (`claude%3Awork-a`)"),
        AccountLimitsViewQuery
    ),
    responses(
        (status = 200, description = "The account's limits, with `view` (AL40)", body = AccountLimits),
        (status = 400, description = "`view` other than `local`"),
        (status = 401, description = "No data credential (`data-auth-required`)"),
        (status = 403, description = "A session token not granted `account-limits`"),
        (status = 404, description = "Neither the registry nor the store knows the account (on a relaying daemon: the hub's answer, passed on)"),
        (status = 503, description = "Neither the hub nor the local copy can be read")
    ),
    tag = "account-limits"
)]
/// `GET /api/v1/account-limits/{account_id}`.
pub async fn get_account_limits(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(account_id): Path<String>,
    Query(view): Query<AccountLimitsViewQuery>,
) -> ServerResult<Json<AccountLimits>> {
    let mode = read_mode(&view)?;
    let answering = answering(&state, tenant.org_id().as_str());
    if let Answering::Relay(relay) = &answering {
        let account = relay
            .reader()
            .account(&account_id, mode)
            .await
            .map_err(crate::account_limits::relay::read_error)?;
        return Ok(Json(account.into_inner()));
    }
    let accounts = read_accounts(&state, tenant.org_id().as_str()).await?;
    let rows = accounts
        .get(&account_id)
        .ok_or_else(|| ServerError::NotFound(ACCOUNT_LIMITS_NO_SUCH_ACCOUNT.to_string()))?;
    let now = now_ms();
    let mut view = [account_view(&account_id, rows, now)];
    mark_refreshing(&state, tenant.org_id().as_str(), &mut view);
    let [mut view] = view;
    view.view = Some(answering.own_store_view(now));
    Ok(Json(view))
}

#[utoipa::path(
    get,
    path = "/api/v1/account-limits/events",
    params(AccountLimitsQuery, AccountLimitsViewQuery),
    responses(
        (status = 200, description = "SSE: `snapshot` (AccountLimitsList, with `view`), then `window_updated` (AccountLimitWindowUpdated), `credentials_updated` (AccountCredentialsUpdated), `refresh_started` (AccountLimitsRefreshStarted), `refresh_finished` (AccountLimitsRefreshFinished), `refresh_recorded` (AccountLimitsRefreshRecorded, AL26), on a hub `device_status_updated` (AccountLimitsDeviceStatusUpdated, AL39), and on a device daemon with a hub (AL40) `view` (AccountLimitsView, followed by a fresh `snapshot`) and `refresh_pushed` (AccountLimitsRefreshPushed); a keep-alive comment every 15 s", content_type = "text/event-stream"),
        (status = 400, description = "`view` other than `local`"),
        (status = 401, description = "No data credential (`data-auth-required`)"),
        (status = 403, description = "A session token not granted `account-limits`"),
        (status = 429, description = "A device daemon relaying its hub (AL40) keeps as many distinct streams open as it allows, and the query is another"),
        (status = 503, description = "Neither the hub nor the local copy can be read")
    ),
    tag = "account-limits"
)]
/// `GET /api/v1/account-limits/events`.
pub async fn account_limits_events(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<AccountLimitsQuery>,
    Query(view): Query<AccountLimitsViewQuery>,
) -> ServerResult<Sse<AccountLimitsEventStream>> {
    let mode = read_mode(&view)?;
    let org_id = tenant.org_id().as_str().to_string();
    let answering = answering(&state, &org_id);
    // Manual refreshes (AL11) run on this device's registry, which belongs to
    // the daemon's default organization only.
    let refresh_events = (org_id == ah_local_db::DEFAULT_TENANT_ID)
        .then(|| state.config.account_limits_manual_refresh.subscribe())
        .flatten();
    // Synchronization state changes (AL16), likewise the default
    // organization's.
    let sync_events = (org_id == ah_local_db::DEFAULT_TENANT_ID)
        .then(|| state.config.account_limits_sync.subscribe());
    // Milestone AL40: a device daemon with a hub relays the hub's stream (or
    // its marked fallback), with its own refresh and sync events merged in.
    let own_store_view = match &answering {
        Answering::Relay(relay) => {
            let local_view = match mode {
                ReadMode::Local => Some(relay.reader().local_copy_view(mode).await),
                ReadMode::Hub => match relay.reader().resolve().choice {
                    ah_account_limits_hub::HubChoice::NotConfigured => {
                        Some(relay.reader().local_copy_view(mode).await)
                    }
                    _ => None,
                },
            };
            match local_view {
                Some(view) => view,
                None => {
                    return relay_events(
                        state,
                        org_id,
                        relay.clone(),
                        query,
                        refresh_events,
                        sync_events,
                    )
                    .await;
                }
            }
        }
        own => own.own_store_view(now_ms()),
    };
    // Subscribe before the snapshot is read, so that a write committed while
    // it is read is announced afterwards rather than lost.
    let receiver = state.db.watch_account_limit_changes();
    // The snapshot is read fresh, as before: the credential registry (a file,
    // not the database) changes without a notice, so a read another stream
    // made earlier may predate it. The read is kept for the refreshes that
    // follow ([`SharedStoreReads::read_fresh`]).
    let wanted = state.db.account_limit_changes().generation();
    let shared = SharedStoreReads::of(&state.db).read_fresh(&state, &org_id).await?;
    let accounts: &BTreeMap<String, AccountRows> = &shared;
    let now = now_ms();
    let mut list = list_view(accounts, &query, now);
    mark_refreshing(&state, &org_id, &mut list.accounts);
    list.sync_status = sync_status_of(&state, &org_id);
    list.view = Some(own_store_view);
    let snapshot = Event::default()
        .event(ACCOUNT_LIMITS_SNAPSHOT_EVENT)
        .json_data(list)
        .map_err(|error| ServerError::Internal(format!("encode the snapshot: {error}")))?;
    let feed = Feed {
        state,
        org_id,
        // `changed_since` narrows the snapshot only.
        query: AccountLimitsQuery {
            changed_since: None,
            ..query
        },
        receiver,
        refresh_events,
        sync_events,
        sent: Sent::of(accounts),
        wanted,
        pending: VecDeque::new(),
    };
    let updates = futures::stream::unfold(feed, |mut feed| async move {
        let event = feed.next_event().await?;
        Some((Ok(event), feed))
    });
    let stream: AccountLimitsEventStream =
        Box::pin(futures::stream::once(async move { Ok(snapshot) }).chain(updates));
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE_INTERVAL).text("keep-alive")))
}

/// The relayed stream of a device daemon with a hub (milestone AL40): the
/// shared upstream's frames (the hub's events, or the marked fallback's
/// `view` and snapshots), each snapshot with this device's `sync_status`,
/// merged with this device's own refresh and sync events.
async fn relay_events(
    state: AppState,
    org_id: String,
    relay: std::sync::Arc<crate::account_limits::relay::HubRelay>,
    query: AccountLimitsQuery,
    refresh_events: Option<Receiver<RefreshEvent>>,
    sync_events: Option<Receiver<ah_rest_api_contract::AccountLimitsSyncStatus>>,
) -> ServerResult<Sse<AccountLimitsEventStream>> {
    let (shared, frames, snapshot) = relay.subscribe(&query).await?;
    let mut feed = RelayFeed {
        state,
        org_id,
        relay,
        query,
        _shared: shared,
        frames,
        refresh_events,
        sync_events,
        views: crate::account_limits::relay::SubscriberViews::default(),
        pending: VecDeque::new(),
    };
    feed.queue(StreamFrame::Snapshot(snapshot));
    let first = feed
        .pending
        .pop_front()
        .ok_or_else(|| ServerError::Internal("encode the snapshot".to_string()))?;
    let updates = futures::stream::unfold(feed, |mut feed| async move {
        let event = feed.next_event().await?;
        Some((Ok(event), feed))
    });
    let stream: AccountLimitsEventStream =
        Box::pin(futures::stream::once(async move { Ok(first) }).chain(updates));
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE_INTERVAL).text("keep-alive")))
}

/// One subscriber of the relayed stream ([`relay_events`]).
struct RelayFeed {
    state: AppState,
    org_id: String,
    relay: std::sync::Arc<crate::account_limits::relay::HubRelay>,
    query: AccountLimitsQuery,
    /// Held so the shared upstream lives while this subscriber reads.
    _shared: std::sync::Arc<crate::account_limits::relay::SharedStream>,
    frames: Receiver<StreamFrame>,
    refresh_events: Option<Receiver<RefreshEvent>>,
    sync_events: Option<Receiver<ah_rest_api_contract::AccountLimitsSyncStatus>>,
    /// What this subscriber has been told of the view: the shared upstream's
    /// own `view` events follow the upstream's history, not this
    /// subscriber's, whose first snapshot came from a list read.
    views: crate::account_limits::relay::SubscriberViews,
    /// Events ready to send (a `view` and its `snapshot`).
    pending: VecDeque<Event>,
}

impl RelayFeed {
    /// The next event; `None` ends the stream (the upstream task ended).
    async fn next_event(&mut self) -> Option<Event> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Some(event);
            }
            tokio::select! {
                frame = self.frames.recv() => match frame {
                    Ok(frame) => self.queue(frame),
                    // A subscriber that fell behind is sent the whole view
                    // again instead of the frames it missed.
                    Err(RecvError::Lagged(_)) => {
                        if let Ok(snapshot) =
                            self.relay.reader().list(&self.query, ReadMode::Hub).await
                        {
                            self.queue(StreamFrame::Snapshot(snapshot));
                        }
                    }
                    Err(RecvError::Closed) => return None,
                },
                Some(event) = optional_recv(self.refresh_events.as_mut()) => match event {
                    Ok(event) => {
                        if let Some(event) = refresh_event(&event) {
                            return Some(event);
                        }
                    }
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => self.refresh_events = None,
                },
                Some(status) = optional_recv(self.sync_events.as_mut()) => match status {
                    Ok(status) => {
                        if let Ok(event) =
                            Event::default().event(ACCOUNT_LIMITS_SYNC_STATUS_EVENT).json_data(&status)
                        {
                            return Some(event);
                        }
                    }
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => self.sync_events = None,
                },
            }
        }
    }

    /// Queue `frame` for this subscriber, preceded by a `view` when it
    /// changes the view this subscriber was last told.
    fn queue(&mut self, frame: StreamFrame) {
        for frame in self.views.frames(frame) {
            if let Some(event) = self.encode(frame) {
                self.pending.push_back(event);
            }
        }
    }

    /// `frame` as an SSE event, re-encoded from its contract type; a
    /// snapshot carries this device's own `sync_status`.
    fn encode(&self, frame: StreamFrame) -> Option<Event> {
        let frame = match frame {
            StreamFrame::Snapshot(snapshot) => StreamFrame::Snapshot(
                snapshot
                    .map_value(|list| list.sync_status = sync_status_of(&self.state, &self.org_id)),
            ),
            frame => frame,
        };
        match frame.to_json() {
            Ok(data) => Some(Event::default().event(frame.event_name()).data(data)),
            Err(error) => {
                tracing::warn!(%error, event = frame.event_name(), "account limits SSE: encode failed");
                None
            }
        }
    }
}

/// A refresh event (AL11, AL26, AL40) as its SSE event.
fn refresh_event(event: &RefreshEvent) -> Option<Event> {
    let encoded = match event {
        RefreshEvent::Started(started) => {
            Event::default().event(ACCOUNT_LIMITS_REFRESH_STARTED_EVENT).json_data(started)
        }
        RefreshEvent::Finished(finished) => Event::default()
            .event(ACCOUNT_LIMITS_REFRESH_FINISHED_EVENT)
            .json_data(finished),
        RefreshEvent::Recorded(recorded) => Event::default()
            .event(ACCOUNT_LIMITS_REFRESH_RECORDED_EVENT)
            .json_data(recorded),
        RefreshEvent::Pushed(pushed) => {
            Event::default().event(ACCOUNT_LIMITS_REFRESH_PUSHED_EVENT).json_data(pushed)
        }
    };
    match encoded {
        Ok(event) => Some(event),
        Err(error) => {
            tracing::warn!(%error, "account limits SSE: encode failed");
            None
        }
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/account-limits/sync/windows",
    params(ah_rest_api_contract::AccountLimitsSyncWindowsQuery),
    responses(
        (status = 200, description = "The stored latest windows written after `changed_since`, for a synchronizing device; never a secret", body = ah_rest_api_contract::AccountLimitsSyncWindows),
        (status = 401, description = "No data credential (`data-auth-required`)"),
        (status = 403, description = "A session token not granted `account-limits`")
    ),
    tag = "account-limits"
)]
/// `GET /api/v1/account-limits/sync/windows` (milestone AL16): what a
/// workstation daemon pulls to merge the other devices' observations. The
/// stored values, not the rendered ones (`AccountLimitWindow` shows a
/// rolled-over window as 0 %), so the device merges what the server merged,
/// with each observation's `local_seq` in this server's history. Every
/// stored row is served, not only the registry's accounts: the pulling
/// device lists its own registry's.
pub async fn sync_account_limit_windows(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<ah_rest_api_contract::AccountLimitsSyncWindowsQuery>,
) -> ServerResult<Json<ah_rest_api_contract::AccountLimitsSyncWindows>> {
    // From the per-organization windows held in memory (production 0.6.18
    // HF3): `now` is the clock read before the held read, so a row written
    // after it is newer than the device's next cursor and served again.
    let (now, rows) = crate::account_limits::sync_windows::SyncWindows::of(&state)
        .pulled(&state, tenant.org_id().as_str(), query.changed_since)
        .await?;
    let windows = rows
        .into_iter()
        .map(|pulled| {
            let values = pulled.row.values;
            ah_rest_api_contract::AccountLimitSyncWindow {
                account_id: values.account_id,
                agent: values.agent,
                limit_provider: values.limit_provider.as_str().to_string(),
                window_kind: values.window_kind.as_str().to_string(),
                scope: values.scope,
                label: values.label,
                used_percent: values.used_percent,
                used: values.used,
                limit_value: values.limit_value,
                unit: values.unit,
                status: values.status.as_str().to_string(),
                reset_at_ms: values.reset_at_ms,
                window_seconds: values.window_seconds,
                observed_at_ms: values.observed_at_ms,
                source: values.source.as_str().to_string(),
                source_detail: values.source_detail,
                device_id: values.device_id,
                observation_id: values.observation_id.as_str().to_string(),
                local_seq: pulled.local_seq,
                updated_at_ms: pulled.row.updated_at_ms,
            }
        })
        .collect();
    Ok(Json(ah_rest_api_contract::AccountLimitsSyncWindows {
        now_ms: now,
        windows,
    }))
}

#[utoipa::path(
    get,
    path = "/api/v1/account-limits/{account_id}/history",
    params(
        ("account_id" = String, Path, description = "`<agent>:<name>`, percent-encoded (`claude%3Awork-a`)"),
        ah_rest_api_contract::AccountLimitHistoryQuery
    ),
    responses(
        (status = 200, description = "The window's stored history rows, oldest first; never a secret", body = ah_rest_api_contract::AccountLimitHistory),
        (status = 400, description = "No or an unknown `window_kind`, `limit` outside 1-5000, `until_ms` not after `since_ms`, or `before_observation_id` without `until_ms` or not an observation id"),
        (status = 401, description = "No data credential (`data-auth-required`)"),
        (status = 403, description = "A session token not granted `account-limits`"),
        (status = 404, description = "Neither the registry nor the store knows the account"),
        (status = 503, description = "The credential registry could not be read")
    ),
    tag = "account-limits"
)]
/// `GET /api/v1/account-limits/{account_id}/history` (milestone AL18): the
/// stored history of one window of one account. The same data endpoint as
/// the other reads (`crate::data_auth`, the `account-limits` source), scoped
/// to the caller's organization, and the same accounts as
/// `GET /api/v1/account-limits/{account_id}` (an account removed from the
/// registry answers `404`, though its rows are kept).
pub async fn account_limit_history(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(account_id): Path<String>,
    Query(query): Query<ah_rest_api_contract::AccountLimitHistoryQuery>,
    Query(view): Query<AccountLimitsViewQuery>,
) -> ServerResult<Json<ah_rest_api_contract::AccountLimitHistory>> {
    let mode = read_mode(&view)?;
    let answering = answering(&state, tenant.org_id().as_str());
    if let Answering::Relay(relay) = &answering {
        // Milestone AL40: validated here, then forwarded in its typed form.
        validated_history_query(&query)?;
        let history = relay
            .reader()
            .history(&account_id, &query, mode)
            .await
            .map_err(crate::account_limits::relay::read_error)?;
        return Ok(Json(history.into_inner()));
    }
    let now = now_ms();
    // Production 0.6.18 HF8: the accounts from the in-memory view (as the list
    // answers) and the page on the read pool. Read from the store, the
    // accounts took six main-pool connections one after another and the page
    // a seventh; behind a busy main pool they outlasted the client, which
    // gave up after 60 s, so the read never completed.
    let accounts = read_accounts(&state, tenant.org_id().as_str()).await?;
    let mut history = history_from(
        state.db.read_pool(),
        &accounts,
        tenant.org_id().as_str(),
        &account_id,
        &query,
        now,
        None,
    )
    .await?;
    history.view = Some(answering.own_store_view(now));
    Ok(Json(history))
}

/// The history route's answer over any pool and registry: the route's, and
/// `ah credentials status --history` reading the daemon database when no
/// daemon is running (milestone AL18), so both answer the same rows.
pub async fn read_account_limit_history(
    pool: &AnyPool,
    registry: Option<&ah_credentials::CredentialsConfig>,
    org_id: &str,
    account_id: &str,
    query: &ah_rest_api_contract::AccountLimitHistoryQuery,
    now_ms: i64,
) -> ServerResult<ah_rest_api_contract::AccountLimitHistory> {
    read_history_of(pool, registry, org_id, account_id, query, now_ms, None).await
}

/// A history query's checked values: the window kind, the limit and the
/// upper bound.
struct HistoryRequest<'a> {
    window_kind: ah_account_limits::WindowKind,
    limit: i64,
    until: Option<ah_local_db::HistoryUntil<'a>>,
}

/// Validate a history query (before the store is touched, or before a relay
/// forwards it, milestone AL40); the spelling of an unknown kind is not
/// echoed back.
fn validated_history_query(
    query: &ah_rest_api_contract::AccountLimitHistoryQuery,
) -> ServerResult<HistoryRequest<'_>> {
    use ah_rest_api_contract::{
        ACCOUNT_LIMIT_HISTORY_DEFAULT_LIMIT, ACCOUNT_LIMIT_HISTORY_MAX_LIMIT,
    };
    let window_kind = query
        .window_kind
        .as_deref()
        .ok_or_else(|| ServerError::BadRequest("window_kind is required".to_string()))?;
    let window_kind = ah_account_limits::WindowKind::parse(window_kind).map_err(|_| {
        ServerError::BadRequest(format!(
            "window_kind must be one of {}",
            ah_account_limits::WindowKind::ALL
                .iter()
                .map(|kind| kind.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })?;
    let limit = query.limit.unwrap_or(ACCOUNT_LIMIT_HISTORY_DEFAULT_LIMIT);
    if !(1..=ACCOUNT_LIMIT_HISTORY_MAX_LIMIT).contains(&limit) {
        return Err(ServerError::BadRequest(format!(
            "limit must be between 1 and {ACCOUNT_LIMIT_HISTORY_MAX_LIMIT}"
        )));
    }
    if matches!((query.since_ms, query.until_ms), (Some(since), Some(until)) if until <= since) {
        return Err(ServerError::BadRequest(
            "until_ms must be after since_ms".to_string(),
        ));
    }
    // The id refines `until_ms` (its millisecond's rows before it), so it
    // means nothing alone; it is a ULID, as every stored id is.
    let until = match (query.until_ms, query.before_observation_id.as_deref()) {
        (None, Some(_)) => {
            return Err(ServerError::BadRequest(
                "before_observation_id requires until_ms".to_string(),
            ));
        }
        (_, Some(id)) if ah_account_limits::ObservationId::parse(id).is_err() => {
            return Err(ServerError::BadRequest(
                "before_observation_id must be an observation id".to_string(),
            ));
        }
        (Some(observed_at_ms), before_observation_id) => Some(ah_local_db::HistoryUntil {
            observed_at_ms,
            before_observation_id,
        }),
        (None, None) => None,
    };
    Ok(HistoryRequest {
        window_kind,
        limit,
        until,
    })
}

/// [`read_account_limit_history`], with only `own_device`'s rows when it is
/// set (the relay's local copy with `scope: own_device`, milestone AL40).
async fn read_history_of(
    pool: &AnyPool,
    registry: Option<&ah_credentials::CredentialsConfig>,
    org_id: &str,
    account_id: &str,
    query: &ah_rest_api_contract::AccountLimitHistoryQuery,
    now_ms: i64,
    own_device: Option<&str>,
) -> ServerResult<ah_rest_api_contract::AccountLimitHistory> {
    // Validated before the store is read, as before.
    validated_history_query(query)?;
    let accounts = read_accounts_from(pool, registry, org_id, None).await?;
    history_from(
        pool, &accounts, org_id, account_id, query, now_ms, own_device,
    )
    .await
}

/// [`read_history_of`] once `accounts` (the caller's, from the store or the
/// in-memory view) are known: the page of `account_id`'s window, read on
/// `pool`.
async fn history_from(
    pool: &AnyPool,
    accounts: &BTreeMap<String, AccountRows>,
    org_id: &str,
    account_id: &str,
    query: &ah_rest_api_contract::AccountLimitHistoryQuery,
    now_ms: i64,
    own_device: Option<&str>,
) -> ServerResult<ah_rest_api_contract::AccountLimitHistory> {
    use ah_rest_api_contract::{AccountLimitHistory, AccountLimitHistoryRow};
    let HistoryRequest {
        window_kind,
        limit,
        until,
    } = validated_history_query(query)?;
    let scope = query.scope.clone().unwrap_or_default();
    if !accounts.contains_key(account_id) {
        return Err(ServerError::NotFound(
            ACCOUNT_LIMITS_NO_SUCH_ACCOUNT.to_string(),
        ));
    }
    let page = AccountLimitStore::new(pool)
        .history_page(
            org_id,
            ah_local_db::WindowKey {
                account_id,
                window_kind,
                scope: &scope,
            },
            query.since_ms,
            until,
            limit,
        )
        .await?;
    let rows = page
        .rows
        .into_iter()
        .filter(|row| own_device.is_none_or(|device| row.observation.values.device_id == device))
        .map(|row| {
            let values = row.observation.values;
            AccountLimitHistoryRow {
                observed_at_ms: values.observed_at_ms,
                label: values.label,
                used_percent: values.used_percent,
                used: values.used,
                limit_value: values.limit_value,
                unit: values.unit,
                status: values.status.as_str().to_string(),
                reset_at_ms: values.reset_at_ms,
                window_seconds: values.window_seconds,
                source: values.source.as_str().to_string(),
                source_detail: values.source_detail,
                device_id: values.device_id,
                observation_id: values.observation_id.as_str().to_string(),
                future_skew: row.future_skew,
            }
        })
        .collect();
    Ok(AccountLimitHistory {
        now_ms,
        account_id: account_id.to_string(),
        window_kind: window_kind.as_str().to_string(),
        scope,
        limit,
        truncated: page.truncated,
        rows,
        view: None,
    })
}

/// The daemon's synchronization state for `org_id`'s lists and streams: the
/// default organization's only, since the sync worker synchronizes the
/// device's own registry (milestone AL16).
fn sync_status_of(
    state: &AppState,
    org_id: &str,
) -> Option<ah_rest_api_contract::AccountLimitsSyncStatus> {
    (org_id == ah_local_db::DEFAULT_TENANT_ID)
        .then(|| state.config.account_limits_sync.status())
        .flatten()
}

// ---------------------------------------------------------------------------
// The SSE feed
// ---------------------------------------------------------------------------

/// What identifies a stored row's version: its observation and when it was
/// written. A row whose identity differs from the one last sent changed.
type WindowKey = (String, String, String);
type RowVersion = (String, i64, i64);

/// The row versions an SSE subscriber last sent.
#[derive(Debug, Default, PartialEq)]
struct Sent {
    windows: BTreeMap<WindowKey, RowVersion>,
    /// Milestone AL48: each account's served 5-hour limit, as JSON, so a
    /// change is sent with a `window_updated` of one of its windows.
    five_hour: BTreeMap<String, String>,
    facts: BTreeMap<String, Vec<FactsVersion>>,
    /// Milestone AL39: per `(device, account)`, the entries the device pushed
    /// for the account (its collector rows, in-flight refresh and refresh
    /// records), as JSON, so a change is sent as `device_status_updated`.
    device_status: BTreeMap<(String, String), String>,
}

impl Sent {
    fn of(accounts: &BTreeMap<String, AccountRows>) -> Self {
        let mut sent = Sent::default();
        for (account_id, rows) in accounts {
            for row in &rows.windows {
                sent.windows.insert(window_key(&row.values), row_version(row));
            }
            sent.facts.insert(account_id.clone(), facts_version(rows));
            if let Some(view) = rows.five_hour_limit_view() {
                sent.five_hour.insert(
                    account_id.clone(),
                    serde_json::to_string(&view).unwrap_or_default(),
                );
            }
            for (device_id, version) in device_status_versions(rows) {
                sent.device_status.insert((device_id, account_id.clone()), version);
            }
        }
        sent
    }
}

/// Each pushing device's entries of one account (milestone AL39), as JSON
/// by device: what changes when the device's status for the account does.
fn device_status_versions(rows: &AccountRows) -> BTreeMap<String, String> {
    type Entries<'a> = (
        Vec<&'a AccountLimitCollector>,
        Vec<&'a ah_rest_api_contract::AccountRefreshing>,
        Vec<&'a (
            ah_rest_api_contract::AccountLastRefresh,
            Option<ah_rest_api_contract::AccountLastRefresh>,
        )>,
    );
    let mut by_device: BTreeMap<String, Entries<'_>> = BTreeMap::new();
    for collector in &rows.device_collectors {
        if let Some(device) = &collector.device_id {
            by_device.entry(device.clone()).or_default().0.push(collector);
        }
    }
    for refreshing in &rows.device_refreshing {
        if let Some(device) = &refreshing.device_id {
            by_device.entry(device.clone()).or_default().1.push(refreshing);
        }
    }
    for record in &rows.device_records {
        if let Some(device) = &record.0.device_id {
            by_device.entry(device.clone()).or_default().2.push(record);
        }
    }
    by_device
        .into_iter()
        .map(|(device, entries)| {
            // These contract types always encode; an empty version would
            // only cost one extra event.
            (device, serde_json::to_string(&entries).unwrap_or_default())
        })
        .collect()
}

fn window_key(values: &WindowValues) -> WindowKey {
    (
        values.account_id.clone(),
        values.window_kind.as_str().to_string(),
        values.scope.clone(),
    )
}

fn row_version(row: &LatestWindowRow) -> RowVersion {
    (
        row.values.observation_id.as_str().to_string(),
        row.values.observed_at_ms,
        row.updated_at_ms,
    )
}

/// A device's facts as last sent: its device, observation, observation time
/// and served `signed_in`, which later evidence can change while the stored
/// row stays the same (AL-INVALID-FIX), so the change is sent as a
/// `credentials_updated` event.
type FactsVersion = (String, String, i64, &'static str);

fn facts_version(rows: &AccountRows) -> Vec<FactsVersion> {
    rows.facts
        .iter()
        .map(|facts| {
            (
                facts.device_id.clone(),
                facts.observation_id.as_str().to_string(),
                facts.observed_at_ms,
                facts.signed_in.as_str(),
            )
        })
        .collect()
}

/// The account-limits streams' reads of the store, shared: one read of an
/// organization's accounts per change, however many streams serve it.
///
/// Every `GET /api/v1/account-limits/events` stream used to re-read the
/// whole store ([`read_accounts_from_store`]: six statements and the
/// credential registry) on every change notice, inside its own poll, so one
/// write cost as many reads as there were open streams; a daemon serving its
/// wrappers' streams held a worker for 134 ms at the median per stream and
/// change (issue
/// `2026-12-03-daemon-cpu-the-queue-watch-scans-the-whole-queue-and-every-account-limits-stream-rereads-the-store`).
///
/// A read is tagged with the change generation taken just before it began
/// ([`ah_local_db::AccountLimitChanges::generation`]): it sees every write
/// whose notice is numbered at or below the tag, since a notice is sent after
/// its write commits. A stream that must have read up to notice `n` reuses
/// the organization's last read when its tag is `n` or more, and otherwise
/// reads again behind the organization's lock, so the streams woken by one
/// notice wait for the first one's read and share it. One read per
/// organization is kept; a stream holds its `Arc` while it diffs.
#[derive(Default)]
pub struct SharedStoreReads {
    orgs: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<SharedRead>>>>>,
    /// Reads of the store made, for the tests that count them.
    reads: std::sync::atomic::AtomicU64,
}

struct SharedRead {
    generation: u64,
    accounts: Arc<BTreeMap<String, AccountRows>>,
}

impl SharedStoreReads {
    /// The shared reads of `db`'s streams.
    pub fn of(db: &ah_local_db::Database) -> Arc<Self> {
        db.extension::<Self>()
    }

    /// How many reads of the store the streams made (tests: one per change).
    pub fn store_reads(&self) -> u64 {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// `org_id`'s accounts, from a read that begins now, kept as the
    /// organization's last read.
    async fn read_fresh(
        &self,
        state: &AppState,
        org_id: &str,
    ) -> ServerResult<Arc<BTreeMap<String, AccountRows>>> {
        self.read(state, org_id, u64::MAX).await
    }

    /// `org_id`'s accounts, from a read that began after notice `wanted`
    /// (`u64::MAX`: a read that begins now).
    async fn read(
        &self,
        state: &AppState,
        org_id: &str,
        wanted: u64,
    ) -> ServerResult<Arc<BTreeMap<String, AccountRows>>> {
        let slot = {
            let mut orgs = self.orgs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(orgs.entry(org_id.to_string()).or_default())
        };
        let mut last = slot.lock().await;
        if let Some(read) = last.as_ref().filter(|read| read.generation >= wanted) {
            return Ok(Arc::clone(&read.accounts));
        }
        let generation = state.db.account_limit_changes().generation();
        let accounts = Arc::new(read_accounts_from_store(state, org_id).await?);
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *last = Some(SharedRead {
            generation,
            accounts: Arc::clone(&accounts),
        });
        Ok(accounts)
    }
}

struct Feed {
    state: AppState,
    org_id: String,
    query: AccountLimitsQuery,
    receiver: Receiver<AccountLimitChange>,
    /// Manual-refresh events (AL11); `None` for another organization, or once
    /// the channel closed.
    refresh_events: Option<Receiver<RefreshEvent>>,
    /// Synchronization state changes (AL16); `None` for another organization,
    /// or once the channel closed.
    sync_events: Option<Receiver<ah_rest_api_contract::AccountLimitsSyncStatus>>,
    sent: Sent,
    /// The number of the newest change notice this stream must have read
    /// ([`ah_local_db::AccountLimitChange::seq`]): its next refresh reads, or
    /// reuses, a read that began after that notice.
    wanted: u64,
    pending: VecDeque<Event>,
}

/// The next message of an optional channel; never resolves without one, so a
/// `select!` waits on the others.
async fn optional_recv<T: Clone>(
    receiver: Option<&mut Receiver<T>>,
) -> Option<Result<T, RecvError>> {
    match receiver {
        Some(receiver) => Some(receiver.recv().await),
        None => std::future::pending().await,
    }
}

/// What a feed woke up for.
enum Wake {
    Change(Result<AccountLimitChange, RecvError>),
    // Boxed: a refresh record (AL26, AL39) makes the event large.
    Refresh(Result<Box<RefreshEvent>, RecvError>),
    Sync(Result<ah_rest_api_contract::AccountLimitsSyncStatus, RecvError>),
}

impl Feed {
    /// The next event to send, waiting for a change when none is pending.
    /// `None` ends the stream (the database's channel closed).
    async fn next_event(&mut self) -> Option<Event> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Some(event);
            }
            let wake = tokio::select! {
                change = self.receiver.recv() => Wake::Change(change),
                Some(event) = optional_recv(self.refresh_events.as_mut()) => Wake::Refresh(event.map(Box::new)),
                Some(status) = optional_recv(self.sync_events.as_mut()) => Wake::Sync(status),
            };
            let change = match wake {
                Wake::Sync(Ok(status)) => {
                    self.queue(ACCOUNT_LIMITS_SYNC_STATUS_EVENT, &status);
                    continue;
                }
                // A lagged subscriber reads the newest state with the list.
                Wake::Sync(Err(RecvError::Lagged(_))) => continue,
                Wake::Sync(Err(RecvError::Closed)) => {
                    self.sync_events = None;
                    continue;
                }
                Wake::Refresh(Ok(event)) => {
                    self.queue_refresh_event(&event);
                    continue;
                }
                // A lagged subscriber missed refresh events; their windows
                // still arrive as `window_updated`.
                Wake::Refresh(Err(RecvError::Lagged(_))) => continue,
                Wake::Refresh(Err(RecvError::Closed)) => {
                    self.refresh_events = None;
                    continue;
                }
                Wake::Change(change) => change,
            };
            match change {
                Ok(change) if !self.concerns_this_org(&change) => continue,
                Ok(change) => self.wanted = self.wanted.max(change.seq),
                // A lagged subscriber skipped notifications that all ask for
                // the same re-read; the newest one sent covers them.
                Err(RecvError::Lagged(_)) => self.wanted = self.newest_notice(),
                Err(RecvError::Closed) => return None,
            }
            // Coalesce whatever else is already queued into one re-read.
            loop {
                match self.receiver.try_recv() {
                    Ok(change) => {
                        if self.concerns_this_org(&change) {
                            self.wanted = self.wanted.max(change.seq);
                        }
                    }
                    Err(TryRecvError::Lagged(_)) => self.wanted = self.newest_notice(),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Closed) => return None,
                }
            }
            self.refresh().await;
        }
    }

    /// The number of the newest notice sent, for a stream that lost some.
    fn newest_notice(&self) -> u64 {
        self.wanted.max(self.state.db.account_limit_changes().generation())
    }

    fn concerns_this_org(&self, change: &AccountLimitChange) -> bool {
        change.org_id.as_deref().is_none_or(|org_id| org_id == self.org_id)
    }

    /// Re-read the organization's rows and queue an event for each window
    /// and each account's facts that differ from what was last sent.
    async fn refresh(&mut self) {
        // One read per change for every stream of the organization
        // ([`SharedStoreReads`]); each stream diffs it against what it sent.
        let shared = match SharedStoreReads::of(&self.state.db)
            .read(&self.state, &self.org_id, self.wanted)
            .await
        {
            Ok(shared) => shared,
            Err(error) => {
                // The next notification retries; what was sent stays the
                // baseline.
                tracing::warn!(%error, "account limits SSE: could not re-read the store");
                return;
            }
        };
        let accounts: &BTreeMap<String, AccountRows> = &shared;
        let now = now_ms();
        let current = Sent::of(accounts);
        for (account_id, rows) in accounts {
            if !matches_filters(&self.query, rows) {
                continue;
            }
            let expected = rows.expected_interval_ms();
            let account_availability = availability_view(&rows.availability(now));
            let five_hour_limit = rows.five_hour_limit_view();
            // Milestone AL48: a change of the 5-hour limit alone is carried by
            // an event for one of the account's windows (its weekly one when
            // it has it), unless a changed window carries it already.
            let mut five_hour_changed =
                self.sent.five_hour.get(account_id) != current.five_hour.get(account_id);
            let carrier = rows
                .windows
                .iter()
                .position(|row| {
                    row.values.window_kind == WindowKind::Weekly && row.values.scope.is_empty()
                })
                .or_else(|| (!rows.windows.is_empty()).then_some(0));
            for (index, row) in rows.windows.iter().enumerate() {
                let key = window_key(&row.values);
                let changed = self.sent.windows.get(&key) != current.windows.get(&key);
                let carries = five_hour_changed && carrier == Some(index);
                if !changed && !carries {
                    continue;
                }
                if changed {
                    five_hour_changed = false;
                }
                let update = AccountLimitWindowUpdated {
                    account_id: account_id.clone(),
                    availability: account_availability.clone(),
                    window: window_view(&row.values, now, expected),
                    five_hour_limit: five_hour_limit.clone(),
                    now_ms: now,
                };
                self.queue(ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT, &update);
            }
            if self.sent.facts.get(account_id) != current.facts.get(account_id)
                && !rows.facts.is_empty()
            {
                let update = AccountCredentialsUpdated {
                    account_id: account_id.clone(),
                    signed_in: rows.signed_in().as_str().to_string(),
                    plan_tier: rows.plan_tier(),
                    subscription: subscription_view(
                        rows.limit_provider().as_str(),
                        rows.plan_tier().as_deref(),
                    ),
                    availability: account_availability.clone(),
                    credential_summary: Some(credential_summary(rows)),
                    credentials: rows.facts.iter().map(facts_view).collect(),
                    plan: rows.plan_view(),
                    now_ms: now,
                };
                self.queue(ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT, &update);
            }
        }
        // Milestone AL39: a device's pushed status changed for some accounts
        // (entries added, changed, or gone).
        let mut changed: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let keys: std::collections::BTreeSet<&(String, String)> =
            self.sent.device_status.keys().chain(current.device_status.keys()).collect();
        for key in keys {
            let (device_id, account_id) = key;
            if self.sent.device_status.get(key) == current.device_status.get(key) {
                continue;
            }
            if accounts.get(account_id).is_some_and(|rows| !matches_filters(&self.query, rows)) {
                continue;
            }
            changed.entry(device_id.clone()).or_default().push(account_id.clone());
        }
        for (device_id, accounts) in changed {
            let update = ah_rest_api_contract::AccountLimitsDeviceStatusUpdated {
                device_id,
                accounts,
                now_ms: now,
            };
            self.queue(ACCOUNT_LIMITS_DEVICE_STATUS_UPDATED_EVENT, &update);
        }
        self.sent = current;
    }

    fn queue_refresh_event(&mut self, event: &RefreshEvent) {
        if let Some(event) = refresh_event(event) {
            self.pending.push_back(event);
        }
    }

    fn queue(&mut self, name: &str, payload: &impl serde::Serialize) {
        match Event::default().event(name).json_data(payload) {
            Ok(event) => self.pending.push_back(event),
            Err(error) => tracing::warn!(%error, event = name, "account limits SSE: encode failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AL31: the plan is read by the subscription model: a known tier by its
    /// canonical id, an unknown one kept verbatim, and no view for a
    /// provider without a modelled subscription family.
    #[test]
    #[serial_test::parallel(env)]
    fn the_subscription_view_names_known_tiers_and_keeps_unknown_ones() {
        let premium = subscription_view("xai", Some("X Premium+")).expect("grok");
        assert_eq!(premium.family, "grok");
        assert_eq!(
            premium.tier.as_deref(),
            Some("x.premium_plus"),
            "the model's canonical id, stable on the wire"
        );
        assert_eq!(premium.raw_tier.as_deref(), Some("X Premium+"));
        assert!(premium.surfaces.is_empty(), "surfaces wait for SM2");

        let plus = subscription_view("minimax", Some(" Plus ")).expect("minimax");
        assert_eq!(plus.family, "minimax");
        assert_eq!(plus.tier, None, "not a tier the model knows");
        assert_eq!(plus.raw_tier.as_deref(), Some("Plus"), "kept, trimmed");

        let no_plan = subscription_view("cursor", None).expect("cursor");
        assert_eq!((no_plan.tier, no_plan.raw_tier), (None, None));

        assert_eq!(subscription_view("anthropic", Some("max")), None);
    }

    /// AL-INVALID-FIX: the rows of a setup-token account whose verify
    /// recorded `invalid` an hour before a turn the proxy relayed three
    /// minutes ago (invented names). Reading them weighs the turn: the served
    /// facts, the account's `signed_in` and its availability say the
    /// credential works, the SSE change key moves with the served state, and
    /// a collector refused after the turn keeps the verdict.
    #[test]
    fn later_evidence_is_weighed_when_the_rows_are_read() {
        use ah_account_limits::{
            CredentialKindFact, LimitSource, ObservationId, VerifyResultFact, WindowKind,
            WindowStatus,
        };
        const MINUTE_MS: i64 = 60_000;
        let now = 1_800_000_000_000_i64;
        let account = "claude:invented-setup";
        let window = |kind, status, used_percent, reset_at_ms| LatestWindowRow {
            values: WindowValues {
                account_id: account.into(),
                agent: "claude".into(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: kind,
                scope: String::new(),
                label: None,
                used_percent,
                used: None,
                limit_value: None,
                unit: None,
                status,
                reset_at_ms,
                window_seconds: None,
                observed_at_ms: now - 3 * MINUTE_MS,
                source: LimitSource::ProxyHeader,
                source_detail: Some("anthropic-ratelimit-unified".into()),
                device_id: "dev-invented".into(),
                observation_id: ObservationId::derived(now, b"window"),
            },
            updated_at_ms: now - 3 * MINUTE_MS,
        };
        let verified_at = now - 60 * MINUTE_MS;
        let facts = CredentialFacts {
            account_id: account.into(),
            device_id: "dev-invented".into(),
            signed_in: SignedInState::Invalid,
            credential_kind: Some(CredentialKindFact::LongLivedIssuedToken),
            access_expires_at_ms: None,
            refresh_expires_at_ms: None,
            issued_token_expires_at_ms: Some(now + 352 * 24 * 60 * MINUTE_MS),
            session_expires_at_ms: None,
            plan_tier: None,
            last_verified_at_ms: Some(verified_at),
            last_verify_result: Some(VerifyResultFact::Invalid),
            refresh_urgency: None,
            factors: Vec::new(),
            observed_at_ms: verified_at,
            source: LimitSource::CredentialMetadata,
            observation_id: ObservationId::derived(verified_at, b"facts"),
        };
        let stored = AccountRows {
            agent: "claude".into(),
            name: "invented-setup".into(),
            registry_provider: Some(LimitProvider::Anthropic),
            windows: vec![
                window(
                    WindowKind::Rolling5h,
                    WindowStatus::Ok,
                    Some(13.0),
                    Some(now + 7_200_000),
                ),
                window(
                    WindowKind::Weekly,
                    WindowStatus::Ok,
                    Some(4.0),
                    Some(now + 259_200_000),
                ),
                window(WindowKind::Overage, WindowStatus::Limited, None, None),
            ],
            facts: vec![facts],
            collectors: Vec::new(),
            vault_credentials: Vec::new(),
            created_at_ms: None,
            ..AccountRows::default()
        };
        let before = facts_version(&stored);
        assert_eq!(stored.signed_in(), SignedInState::Invalid, "as stored");

        let mut rows = AccountRows {
            facts: stored.facts.clone(),
            windows: stored.windows.clone(),
            ..AccountRows::default()
        };
        rows.agent = stored.agent.clone();
        rows.name = stored.name.clone();
        rows.registry_provider = stored.registry_provider;
        rows.weigh_later_evidence(now);
        assert_eq!(rows.signed_in(), SignedInState::SignedIn);
        let view = account_view(account, &rows, now);
        assert_eq!(view.signed_in, "signed_in");
        assert_eq!(view.availability.state, "now");
        assert_eq!(view.credentials[0].signed_in, "signed_in");
        assert_ne!(
            facts_version(&rows),
            before,
            "the served state change is sent"
        );

        // A collector refused after the turn: the verdict stands.
        let mut refused = AccountRows {
            facts: stored.facts.clone(),
            windows: stored.windows.clone(),
            collectors: vec![CollectorStateRow {
                account_id: account.into(),
                collector: "anthropic.oauth_usage".into(),
                next_due_at_ms: None,
                last_attempt_at_ms: Some(now - MINUTE_MS),
                last_success_at_ms: None,
                consecutive_failures: 1,
                backoff_until_ms: None,
                last_outcome: Some(CollectorOutcome::Invalid),
                last_error_code: None,
                refused_requests: Vec::new(),
                last_variant: None,
                exercise: Default::default(),
                updated_at_ms: now - MINUTE_MS,
            }],
            ..AccountRows::default()
        };
        refused.weigh_later_evidence(now);
        assert_eq!(refused.signed_in(), SignedInState::Invalid);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_unregistered_account_id_splits_into_agent_and_name() {
        assert_eq!(
            split_account_id("claude:work-a"),
            ("claude".to_string(), "work-a".to_string())
        );
        assert_eq!(
            split_account_id("codex:a:b"),
            ("codex".to_string(), "a:b".to_string())
        );
        assert_eq!(
            split_account_id("orphan"),
            (String::new(), "orphan".to_string())
        );
    }

    /// A five-hour reading of `used_percent` for `claude:work-a`, written
    /// for `org_id` through `store`.
    async fn record_five_hour(store: &AccountLimitStore<'_>, org_id: &str, used_percent: f64) {
        let at = now_ms();
        let observation = ah_account_limits::WindowObservation {
            values: WindowValues {
                account_id: "claude:work-a".to_string(),
                agent: "claude".to_string(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                label: None,
                used_percent: Some(used_percent),
                used: None,
                limit_value: None,
                unit: None,
                status: WindowStatus::Ok,
                reset_at_ms: Some(at + 3_600_000),
                window_seconds: Some(18_000),
                observed_at_ms: at,
                source: ah_account_limits::LimitSource::ProxyHeader,
                source_detail: None,
                device_id: "dev-two-orgs".to_string(),
                observation_id: ah_account_limits::ObservationId::generate(at),
            },
            observed_at_raw_ms: at,
            reset_basis: ah_account_limits::ResetBasis::Absolute,
        };
        store
            .record_observation(org_id, &observation, None, at)
            .await
            .expect("record a reading");
    }

    /// Whether `accounts` holds a window reading `used_percent`.
    fn holds(accounts: &BTreeMap<String, AccountRows>, used_percent: f64) -> bool {
        accounts.values().any(|account| {
            account
                .windows
                .iter()
                .any(|window| window.values.used_percent == Some(used_percent))
        })
    }

    /// Production hotfix 191b9fa4d5's guarantee (4), kept against the R4
    /// view that replaced its read cache: two organizations never share an
    /// answer, and a write announced for one rebuilds only that one, the
    /// other is served from memory.
    ///
    /// Revert check: drop the organization from the view's key (one view for
    /// every org) and "ours" reads 90.0 or 95.0; rebuild every organization
    /// on a write and the targeted count moves on "ours".
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[serial_test::parallel(env)]
    async fn two_organizations_never_share_the_view() {
        const OTHER_ORG: &str = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
        let ours = ah_local_db::DEFAULT_TENANT_ID;
        let temp = tempfile::tempdir().expect("tempdir");
        let config = crate::ServerConfig {
            database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
            ..crate::ServerConfig::default()
        };
        let deps = Box::pin(crate::dependencies::DefaultServerDependencies::new_read_only(config))
            .await
            .expect("dependencies");
        let (state, _aborts) = deps.into_state_with_abort_handles();
        let store = AccountLimitStore::for_database(&state.db);
        record_five_hour(&store, ours, 20.0).await;
        record_five_hour(&store, OTHER_ORG, 90.0).await;

        let our_rows = read_accounts(&state, ours).await.expect("ours");
        let their_rows = read_accounts(&state, OTHER_ORG).await.expect("theirs");
        assert!(
            holds(&our_rows, 20.0) && !holds(&our_rows, 90.0),
            "ours: {our_rows:?}"
        );
        assert!(
            holds(&their_rows, 90.0) && !holds(&their_rows, 20.0),
            "theirs: {their_rows:?}"
        );

        let view = crate::account_limits::view::AccountLimitsView::of(&state);
        let (full, targeted) = (view.full_rebuilds(), view.targeted_rebuilds());
        record_five_hour(&store, OTHER_ORG, 95.0).await;
        let our_rows = read_accounts(&state, ours).await.expect("ours");
        assert!(
            holds(&our_rows, 20.0) && !holds(&our_rows, 95.0),
            "ours, from memory"
        );
        assert_eq!(
            (view.full_rebuilds(), view.targeted_rebuilds()),
            (full, targeted),
            "the other organization's write rebuilds nothing of ours"
        );
        let their_rows = read_accounts(&state, OTHER_ORG).await.expect("theirs");
        assert!(holds(&their_rows, 95.0), "theirs, rebuilt: {their_rows:?}");
        assert_eq!(view.full_rebuilds(), full, "no full rebuild for it");
        assert_eq!(
            view.targeted_rebuilds(),
            targeted + 1,
            "one targeted rebuild, theirs"
        );
    }

    /// Production 0.6.18 HF8: `GET /account-limits/{account}/history` takes no
    /// main-pool connection. Its account check reads the in-memory view and its
    /// page the read pool. Read from the store, the check took six main-pool
    /// connections and the page a seventh; behind a busy main pool, on
    /// production, the read outlasted its client's 60 s and never completed.
    ///
    /// With every main-pool connection held, a history read (limit 5000, as
    /// the proxy asks) answers within 2 s.
    ///
    /// Revert check: read the accounts from the store and the page on the main
    /// pool (as before), and the read waits for a connection past the bound.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn a_history_read_takes_no_main_pool_connection() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = crate::ServerConfig {
            database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
            ..crate::ServerConfig::default()
        };
        let deps = Box::pin(crate::dependencies::DefaultServerDependencies::new_read_only(config))
            .await
            .expect("dependencies");
        let (state, _aborts) = deps.into_state_with_abort_handles();
        let at = now_ms() - 60_000;
        let observation = ah_account_limits::WindowObservation {
            values: WindowValues {
                account_id: "claude:work-a".to_string(),
                agent: "claude".to_string(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                label: None,
                used_percent: Some(20.0),
                used: None,
                limit_value: None,
                unit: None,
                status: WindowStatus::Ok,
                reset_at_ms: Some(at + 3_600_000),
                window_seconds: Some(18_000),
                observed_at_ms: at,
                source: ah_account_limits::LimitSource::ProxyHeader,
                source_detail: None,
                device_id: "dev-hf8".to_string(),
                observation_id: ah_account_limits::ObservationId::generate(at),
            },
            observed_at_raw_ms: at,
            reset_basis: ah_account_limits::ResetBasis::Absolute,
        };
        AccountLimitStore::for_database(&state.db)
            .record_observation(ah_local_db::DEFAULT_TENANT_ID, &observation, None, at)
            .await
            .expect("record a reading");
        // The view warm, as on a running hub (its first build reads the store).
        read_accounts(&state, ah_local_db::DEFAULT_TENANT_ID).await.expect("the view");
        assert!(
            !std::ptr::eq(state.db.pool(), state.db.read_pool()),
            "a file database has a read pool of its own"
        );

        let pool = state.db.pool();
        let mut held = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            held.push(pool.acquire().await.expect("a main-pool connection"));
        }
        let query = ah_rest_api_contract::AccountLimitHistoryQuery {
            window_kind: Some("rolling_5h".to_string()),
            limit: Some(5000),
            ..Default::default()
        };
        let history = tokio::time::timeout(
            Duration::from_secs(2),
            account_limit_history(
                Extension(TenantContext::default()),
                State(state.clone()),
                Path("claude:work-a".to_string()),
                Query(query),
                Query(AccountLimitsViewQuery::default()),
            ),
        )
        .await
        .expect("the history answers with the main pool held")
        .expect("the history");
        drop(held);
        assert_eq!(history.0.rows.len(), 1, "the one reading");
        assert_eq!(history.0.rows[0].used_percent, Some(20.0));
    }

    /// One reading of `claude:work-a`'s 5 h window, observed at `at`, at
    /// `used_percent` (equal readings are deduplicated out of history).
    fn wal_reading(at: i64, used_percent: f64) -> ah_account_limits::WindowObservation {
        ah_account_limits::WindowObservation {
            values: WindowValues {
                account_id: "claude:work-a".to_string(),
                agent: "claude".to_string(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                label: None,
                used_percent: Some(used_percent),
                used: None,
                limit_value: None,
                unit: None,
                status: WindowStatus::Ok,
                reset_at_ms: Some(at + 3_600_000),
                window_seconds: Some(18_000),
                observed_at_ms: at,
                source: ah_account_limits::LimitSource::ProxyHeader,
                source_detail: None,
                device_id: "dev-wal".to_string(),
                observation_id: ah_account_limits::ObservationId::generate(at),
            },
            observed_at_raw_ms: at,
            reset_basis: ah_account_limits::ResetBasis::Absolute,
        }
    }

    /// `PRAGMA wal_checkpoint(PASSIVE)` on a main-pool connection: (busy,
    /// WAL frames, frames checkpointed).
    async fn passive_checkpoint(state: &AppState) -> (i64, i64, i64) {
        let row = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
            .fetch_one(state.db.pool())
            .await
            .expect("a checkpoint");
        use sqlx::Row as _;
        (row.get(0), row.get(1), row.get(2))
    }

    /// Production 0.6.18 (lane2's WAL lead: a WAL growing ~6 MB/min that
    /// checkpoints never reset, the mark of a read held open): history reads
    /// abandoned mid-flight, and the freshness probe's side connection
    /// (HF9), leave no reader on the WAL. After them and a write, a passive
    /// checkpoint on another connection checkpoints every frame (busy 0).
    ///
    /// The history page is a `fetch_all` on the read pool. Its rows outnumber
    /// the row channel (50), so an abandoned read stops with its statement
    /// mid-step; sqlx resets the statement when the worker's next send finds
    /// the reader gone (`ExecuteIter`'s drop), which ends the read.
    ///
    /// Control (the check can see a pinned WAL): a read stream held open after
    /// its first row, then a write: the checkpoint stops short of the log, and
    /// once the stream is dropped it checkpoints everything.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn abandoned_history_reads_leave_no_reader_on_the_wal() {
        use futures::StreamExt as _;
        let temp = tempfile::tempdir().expect("tempdir");
        let config = crate::ServerConfig {
            database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
            ..crate::ServerConfig::default()
        };
        let deps = Box::pin(crate::dependencies::DefaultServerDependencies::new_read_only(config))
            .await
            .expect("dependencies");
        let (state, _aborts) = deps.into_state_with_abort_handles();
        let store = AccountLimitStore::for_database(&state.db);
        let start = now_ms() - 3_600_000;
        for n in 0..600 {
            store
                .record_observation(
                    ah_local_db::DEFAULT_TENANT_ID,
                    &wal_reading(start + n, n as f64 / 10.0),
                    None,
                    start + n,
                )
                .await
                .expect("record a reading");
        }
        read_accounts(&state, ah_local_db::DEFAULT_TENANT_ID).await.expect("the view");
        let query = || ah_rest_api_contract::AccountLimitHistoryQuery {
            window_kind: Some("rolling_5h".to_string()),
            limit: Some(5000),
            ..Default::default()
        };
        let read = |state: AppState| {
            account_limit_history(
                Extension(TenantContext::default()),
                State(state),
                Path("claude:work-a".to_string()),
                Query(query()),
                Query(AccountLimitsViewQuery::default()),
            )
        };
        // The premise: a whole read returns every row.
        let whole = read(state.clone()).await.expect("the history");
        assert_eq!(whole.0.rows.len(), 600);

        // Abandoned at spread-out points: some before, some inside the page.
        let mut abandoned = 0;
        for step in 1..=40u64 {
            let cut = Duration::from_micros(step * 250);
            if tokio::time::timeout(cut, read(state.clone())).await.is_err() {
                abandoned += 1;
            }
        }
        assert!(
            abandoned >= 10,
            "the premise: reads were abandoned ({abandoned})"
        );
        // The probe's side connection, as its every tick reads.
        let view = crate::account_limits::view::AccountLimitsView::default();
        view.read_data_version(&state.db).await.expect("the probe reads");

        // A write after them: no reader may hold a snapshot from before it.
        let at = start + 10_000;
        store
            .record_observation(
                ah_local_db::DEFAULT_TENANT_ID,
                &wal_reading(at, 99.0),
                None,
                at,
            )
            .await
            .expect("a write");
        // An abandoned read ends at its worker's next send: within a moment.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let (busy, log, done) = loop {
            let (busy, log, done) = passive_checkpoint(&state).await;
            if (busy == 0 && log == done) || std::time::Instant::now() > deadline {
                break (busy, log, done);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(log > 0, "the database is in WAL mode ({log})");
        assert_eq!(
            (busy, done),
            (0, log),
            "every frame checkpointed: no reader pins the WAL"
        );

        // The control: a reader held open pins the frames written after it.
        let mut held = sqlx::query("SELECT observation_id FROM account_limit_observations")
            .fetch(state.db.read_pool());
        held.next().await.expect("a row").expect("the row");
        let at = start + 20_000;
        store
            .record_observation(
                ah_local_db::DEFAULT_TENANT_ID,
                &wal_reading(at, 98.0),
                None,
                at,
            )
            .await
            .expect("a write under the held reader");
        let (_, log, done) = passive_checkpoint(&state).await;
        assert!(
            done < log,
            "the control: a held reader stops the checkpoint ({done} of {log})"
        );
        drop(held);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let (busy, log, done) = passive_checkpoint(&state).await;
            if busy == 0 && log == done {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "released: {done} of {log}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A hub state on a file database with `accounts` accounts of `readings`
    /// readings each, its view built (HF-al-view2's gates).
    async fn seeded_view_state(
        temp: &std::path::Path,
        accounts: usize,
        readings: usize,
    ) -> (AppState, Vec<tokio::task::AbortHandle>) {
        let config = crate::ServerConfig {
            database_path: temp.join("daemon.sqlite").to_string_lossy().to_string(),
            ..crate::ServerConfig::default()
        };
        let deps = Box::pin(crate::dependencies::DefaultServerDependencies::new_read_only(config))
            .await
            .expect("dependencies");
        let (state, aborts) = deps.into_state_with_abort_handles();
        {
            let store = AccountLimitStore::for_database(&state.db);
            let start = now_ms() - 3_600_000;
            for account in 0..accounts {
                for n in 0..readings {
                    let at = start + i64::try_from(n * 1_000).expect("at");
                    let mut observation =
                        wal_reading(at, f64::from(u32::try_from(n % 90).expect("n")));
                    observation.values.account_id = format!("claude:al-view2-{account}");
                    store
                        .record_observation(ah_local_db::DEFAULT_TENANT_ID, &observation, None, at)
                        .await
                        .expect("record a reading");
                }
            }
        }
        let tenant = TenantContext::default();
        let first = read_limits_list(
            &state,
            &tenant,
            &AccountLimitsQuery::default(),
            ReadMode::Hub,
        )
        .await
        .expect("the first read");
        assert_eq!(first.accounts.len(), accounts);
        (state, aborts)
    }

    /// One list read, timed.
    async fn timed_list(state: &AppState) -> (Duration, AccountLimitsList) {
        let started = std::time::Instant::now();
        let list = read_limits_list(
            state,
            &TenantContext::default(),
            &AccountLimitsQuery::default(),
            ReadMode::Hub,
        )
        .await
        .expect("a read");
        (started.elapsed(), list)
    }

    /// Production 0.6.18 HF-al-view2: with the MAIN pool saturated (every
    /// connection held, as on production at 13:04), an in-process write's
    /// readers neither hang nor depend on MAIN. The view's rebuild runs
    /// detached from every read and reads through the read pool; a first
    /// reader dropped mid-wait (its client gone) stalls nobody. Every read
    /// completes within the bound
    /// ([`crate::account_limits::view::VIEW_WAIT_BOUND`] + 1 s), and, with MAIN
    /// still held, the view takes the write within [`TAKES_THE_WRITE_WITHIN`].
    ///
    /// Bounded staleness, not a 2 s window: a read may be served the previous
    /// view when the detached rebuild has not installed within the bound (on a
    /// loaded host it first opens the probe's and the read pool's keyed
    /// connections), so the write is asserted within a generous deadline of
    /// repeated reads rather than on the first ones (the HF-al-view2 merge-back's
    /// A/B: the fixed 2 s window failed 1 run in 10 at load ~40, with the fix in).
    ///
    /// Revert check (the reader-driven rebuild on the main pool): the rebuild
    /// waits on the held MAIN, so a read blocks past its bound and fails it
    /// ("the readers hang"); were the reads served stale instead, the view
    /// would never take the write and the deadline would fail it ("the view
    /// took the write while MAIN was saturated").
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[serial_test::parallel(env)]
    async fn a_saturated_main_pool_and_a_dropped_reader_stall_no_view_read() {
        /// How long the view may take to include the write while MAIN is held.
        const TAKES_THE_WRITE_WITHIN: Duration = Duration::from_secs(30);
        let temp = tempfile::tempdir().expect("tempdir");
        let (state, _aborts) = seeded_view_state(temp.path(), 10, 50).await;
        let bound = crate::account_limits::view::VIEW_WAIT_BOUND + Duration::from_secs(1);
        let has_write = |list: &AccountLimitsList| {
            list.accounts.iter().any(|account| account.account_id == "claude:al-view2-new")
        };
        let (outcome, took_the_write) = tokio::time::timeout(Duration::from_secs(45), async {
            // The write, before MAIN is taken (a write needs MAIN).
            let at = now_ms();
            let mut observation = wal_reading(at, 77.0);
            observation.values.account_id = "claude:al-view2-new".to_string();
            AccountLimitStore::for_database(&state.db)
                .record_observation(ah_local_db::DEFAULT_TENANT_ID, &observation, None, at)
                .await
                .expect("the write");
            let main = state.db.pool();
            let mut held = Vec::new();
            for _ in 0..main.options().get_max_connections() {
                held.push(main.acquire().await.expect("a main-pool connection"));
            }
            // The first reader, dropped mid-wait.
            let first = tokio::spawn({
                let state = state.clone();
                async move { timed_list(&state).await }
            });
            tokio::time::sleep(Duration::from_millis(20)).await;
            first.abort();
            let readers = (0..10)
                .map(|_| {
                    let state = state.clone();
                    tokio::spawn(async move { timed_list(&state).await })
                })
                .collect::<Vec<_>>();
            let mut outcomes = Vec::new();
            for reader in readers {
                outcomes.push(reader.await.expect("a reader"));
            }
            // MAIN still held: read again until the view has the write, or the
            // deadline passes.
            let deadline = std::time::Instant::now() + TAKES_THE_WRITE_WITHIN;
            let mut took_the_write = outcomes.iter().any(|(_, list)| has_write(list));
            while !took_the_write && std::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let again = tokio::time::timeout(bound, timed_list(&state))
                    .await
                    .expect("the readers hang (the reader-driven rebuild waits on MAIN)");
                took_the_write = has_write(&again.1);
                outcomes.push(again);
            }
            drop(held);
            (outcomes, took_the_write)
        })
        .await
        .expect("the readers hang (the reader-driven rebuild waits on MAIN)");
        for (took, _) in &outcome {
            assert!(*took <= bound, "a read took {took:?}");
        }
        assert!(
            took_the_write,
            "the view took the write while MAIN was saturated"
        );
    }

    /// Production 0.6.18 HF-al-view2: writes arriving faster than the view
    /// can be rebuilt (four writers committing back to back over a MAIN pool
    /// held down to one free connection, as production's was saturated, over
    /// a view of 30 accounts; the seeding is kept small so the test runs well
    /// inside nextest's limit on a loaded host) do not livelock the readers:
    /// each read waits for at most
    /// one rebuild that took the writes it saw, or the bound, and then
    /// answers. Every read completes within the bound, and the reads keep
    /// coming. Afterwards the view has every write.
    ///
    /// Revert check (a reader rebuilds on MAIN, then re-checks, while marks
    /// remain): its rebuild queues for MAIN's one free connection behind the
    /// writers, new marks arrive meanwhile, and the readers never answer within
    /// the bound (the test's own timeout, or the bound, fails it).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[serial_test::parallel(env)]
    async fn a_stream_of_writes_livelocks_no_view_read() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        let temp = tempfile::tempdir().expect("tempdir");
        let (state, _aborts) = seeded_view_state(temp.path(), 30, 20).await;
        let stop = Arc::new(AtomicBool::new(false));
        let written = Arc::new(AtomicU64::new(0));
        // MAIN held down to one free connection: the writers share it.
        let main = state.db.pool();
        let mut held = Vec::new();
        for _ in 1..main.options().get_max_connections() {
            held.push(main.acquire().await.expect("a main-pool connection"));
        }
        let outcome = tokio::time::timeout(Duration::from_secs(40), async {
            let writers = (0..4_u32)
                .map(|w| {
                    let (db, stop, written) = (
                        Arc::clone(&state.db),
                        Arc::clone(&stop),
                        Arc::clone(&written),
                    );
                    tokio::spawn(async move {
                        let mut n = 0_u32;
                        while !stop.load(Ordering::Relaxed) {
                            let at = now_ms();
                            let mut observation =
                                wal_reading(at, f64::from((n * 7 + w) % 90) + 0.25);
                            observation.values.account_id =
                                format!("claude:al-view2-{}", (n + w) % 30);
                            AccountLimitStore::for_database(&db)
                                .record_observation(
                                    ah_local_db::DEFAULT_TENANT_ID,
                                    &observation,
                                    None,
                                    at,
                                )
                                .await
                                .expect("a write");
                            written.fetch_add(1, Ordering::Relaxed);
                            n += 1;
                        }
                    })
                })
                .collect::<Vec<_>>();
            let readers = (0..10)
                .map(|_| {
                    let (state, stop) = (state.clone(), Arc::clone(&stop));
                    tokio::spawn(async move {
                        let mut took = Vec::new();
                        while !stop.load(Ordering::Relaxed) {
                            took.push(timed_list(&state).await.0);
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                        took
                    })
                })
                .collect::<Vec<_>>();
            tokio::time::sleep(Duration::from_secs(8)).await;
            stop.store(true, Ordering::Relaxed);
            for writer in writers {
                writer.await.expect("a writer");
            }
            let mut took = Vec::new();
            for reader in readers {
                took.extend(reader.await.expect("a reader"));
            }
            took
        })
        .await
        .expect("the readers livelock (each rebuilds again while writes keep coming)");
        drop(held);
        let bound = crate::account_limits::view::VIEW_WAIT_BOUND + Duration::from_secs(1);
        assert!(
            written.load(Ordering::Relaxed) >= 20,
            "the premise: {} writes",
            written.load(Ordering::Relaxed)
        );
        assert!(
            outcome.len() >= 50,
            "the premise: {} reads answered",
            outcome.len()
        );
        let slowest = outcome.iter().max().copied().unwrap_or_default();
        assert!(
            slowest <= bound,
            "the slowest read took {slowest:?} (bound {bound:?})"
        );
    }

    /// Production 0.6.18 HF-al-view: `GET /api/v1/account-limits` does not
    /// convoy behind the view's rebuilds. A hub that commits unrelated rows
    /// all the time (event appends), records a reading in-process every 2 s
    /// (the `POST /account-limits/{id}` rate, each with its change notice),
    /// and answers about 600 list reads a minute from 10 concurrent readers:
    ///
    /// - p99 of the reads is at most 250 ms;
    /// - while only this process writes, no rebuild reads every account's
    ///   history (the freshness probe reads the account-limit tables'
    ///   fingerprint, which the appends do not move, and this process's
    ///   writes are explained by their notices), and the readers that wait
    ///   for a write's targeted rebuild share it: at most one per write;
    /// - a reading recorded by another connection (another `Database` on the
    ///   file, whose notices this view never gets) shows within the probe's
    ///   bound (about twice [`crate::account_limits::view::SQLITE_FRESHNESS_INTERVAL`]).
    ///
    /// Revert check (both halves at once): the probe on `PRAGMA
    /// data_version` again, and the background rebuild under the build lock.
    /// Every probe then calls the appends another connection's, a full
    /// rebuild runs every interval, and the reads queue behind it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[serial_test::parallel(env)]
    async fn the_list_does_not_convoy_behind_the_views_rebuilds() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        const ACCOUNTS: usize = 10;
        const READINGS: usize = 150;
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("daemon.sqlite");
        let config = crate::ServerConfig {
            database_path: path.to_string_lossy().to_string(),
            ..crate::ServerConfig::default()
        };
        let deps = Box::pin(crate::dependencies::DefaultServerDependencies::new_read_only(config))
            .await
            .expect("dependencies");
        let (state, _aborts) = deps.into_state_with_abort_handles();
        let reading = |account: &str, at: i64, used: f64| {
            let mut reading = wal_reading(at, used);
            reading.values.account_id = account.to_string();
            reading
        };
        let start = now_ms() - 3_600_000;
        {
            let store = AccountLimitStore::for_database(&state.db);
            for account in 0..ACCOUNTS {
                for n in 0..READINGS {
                    let at = start + i64::try_from(n * 1_000).expect("at");
                    store
                        .record_observation(
                            ah_local_db::DEFAULT_TENANT_ID,
                            &reading(
                                &format!("claude:al-view-{account}"),
                                at,
                                f64::from(u32::try_from(n % 90).expect("n")),
                            ),
                            None,
                            at,
                        )
                        .await
                        .expect("record a reading");
                }
            }
        }
        sqlx::query("CREATE TABLE hf_al_view_noise (id INTEGER PRIMARY KEY, body TEXT)")
            .execute(state.db.pool())
            .await
            .expect("the noise table");
        let query = AccountLimitsQuery::default();
        // Agents' TenantContext::default() is not promoted to a static, so the closure borrows a local.
        let tenant = TenantContext::default();
        let list = || read_limits_list(&state, &tenant, &query, ReadMode::Hub);
        assert_eq!(
            list().await.expect("the first read").accounts.len(),
            ACCOUNTS
        );
        let view = crate::account_limits::view::AccountLimitsView::of(&state);
        let full_before = view.full_rebuilds();
        let targeted_before = view.targeted_rebuilds();
        let posts = Arc::new(AtomicU64::new(0));

        let stop = Arc::new(AtomicBool::new(false));
        // Unrelated commits all the time.
        let noise = tokio::spawn({
            let (db, stop) = (Arc::clone(&state.db), Arc::clone(&stop));
            async move {
                while !stop.load(Ordering::Relaxed) {
                    sqlx::query("INSERT INTO hf_al_view_noise (body) VALUES ('append')")
                        .execute(db.pool())
                        .await
                        .expect("an unrelated commit");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        });
        // This process's writes, each with its notice: every 2 s.
        let writes = tokio::spawn({
            let (db, stop, posts) = (Arc::clone(&state.db), Arc::clone(&stop), Arc::clone(&posts));
            async move {
                let mut n = 0_u32;
                while !stop.load(Ordering::Relaxed) {
                    let at = now_ms();
                    let mut observation = wal_reading(at, f64::from(n % 90) + 0.5);
                    observation.values.account_id = format!("claude:al-view-{}", n % 10);
                    AccountLimitStore::for_database(&db)
                        .record_observation(ah_local_db::DEFAULT_TENANT_ID, &observation, None, at)
                        .await
                        .expect("an in-process write");
                    posts.fetch_add(1, Ordering::SeqCst);
                    n += 1;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        });
        // 10 readers, one read a second each.
        let readers = (0..10)
            .map(|_| {
                let (state, stop) = (state.clone(), Arc::clone(&stop));
                tokio::spawn(async move {
                    let mut took = Vec::new();
                    while !stop.load(Ordering::Relaxed) {
                        let started = std::time::Instant::now();
                        read_limits_list(
                            &state,
                            &TenantContext::default(),
                            &AccountLimitsQuery::default(),
                            ReadMode::Hub,
                        )
                        .await
                        .expect("a read");
                        took.push(started.elapsed());
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    took
                })
            })
            .collect::<Vec<_>>();

        // Only this process writes: more than two probe intervals.
        tokio::time::sleep(Duration::from_secs(12)).await;
        let full_quiet = view.full_rebuilds() - full_before;
        let targeted_quiet = view.targeted_rebuilds() - targeted_before;
        let posts_quiet = posts.load(Ordering::SeqCst);

        // Another connection's write: a new account.
        let other =
            ah_local_db::Database::open(&format!("sqlite:{}", path.display()), &Default::default())
                .await
                .expect("another connection");
        let at = now_ms();
        AccountLimitStore::for_database(&other)
            .record_observation(
                ah_local_db::DEFAULT_TENANT_ID,
                &reading("claude:al-view-elsewhere", at, 42.0),
                None,
                at,
            )
            .await
            .expect("another connection's write");
        let written = std::time::Instant::now();
        let seen_within = loop {
            let accounts = list().await.expect("a read").accounts;
            if accounts.iter().any(|account| account.account_id == "claude:al-view-elsewhere") {
                break written.elapsed();
            }
            assert!(
                written.elapsed() < Duration::from_secs(15),
                "another connection's write is not seen"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };

        stop.store(true, Ordering::Relaxed);
        noise.await.expect("the noise");
        writes.await.expect("the writes");
        let mut took = Vec::new();
        for reader in readers {
            took.extend(reader.await.expect("a reader"));
        }
        took.sort();
        let p99 = took[(took.len() * 99).div_ceil(100) - 1];
        assert!(took.len() >= 100, "the premise: {} reads", took.len());
        assert_eq!(
            full_quiet, 0,
            "no full rebuild while only this process writes (the reads' p99 {p99:?})"
        );
        // At most one targeted rebuild per write, however many readers
        // waited for it (the one in flight when phase 1 ended may count
        // its rebuild after: hence the write it may be).
        assert!(
            targeted_quiet <= posts_quiet + 1,
            "{targeted_quiet} targeted rebuilds for {posts_quiet} writes and 10 readers: \
             the readers waiting on a write share its rebuild"
        );
        assert!(
            posts_quiet >= 5,
            "the premise: {posts_quiet} writes in phase 1"
        );
        assert!(
            p99 <= Duration::from_millis(250),
            "p99 of {} reads: {p99:?}",
            took.len()
        );
        assert!(
            seen_within
                <= 2 * crate::account_limits::view::SQLITE_FRESHNESS_INTERVAL
                    + Duration::from_secs(2),
            "another connection's write seen after {seen_within:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Manual refresh (milestone AL11)
// ---------------------------------------------------------------------------

/// The refresh request of a POST body: empty is `{}`.
fn refresh_request(body: &[u8]) -> ServerResult<ah_rest_api_contract::AccountLimitsRefreshRequest> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(Default::default());
    }
    serde_json::from_slice(body)
        .map_err(|error| ServerError::BadRequest(format!("malformed refresh request: {error}")))
}

/// The response to a refresh POST.
fn refresh_response(
    result: Result<ah_rest_api_contract::AccountLimitsRefreshAccepted, RefreshError>,
) -> ServerResult<axum::response::Response> {
    use axum::response::IntoResponse as _;
    match result {
        Ok(accepted) => Ok((axum::http::StatusCode::ACCEPTED, Json(accepted)).into_response()),
        Err(RefreshError::Refused(refused)) => {
            Ok((axum::http::StatusCode::CONFLICT, Json(refused)).into_response())
        }
        Err(RefreshError::UnknownAccount) => Err(ServerError::NotFound(
            ACCOUNT_LIMITS_NO_SUCH_ACCOUNT.to_string(),
        )),
        Err(RefreshError::NoScheduler) => Err(ServerError::ServiceUnavailable(
            "manual refresh runs in a device daemon's account limits scheduler, and this \
             server runs none"
                .to_string(),
        )),
        Err(RefreshError::AccountsUnavailable) => Err(ServerError::ServiceUnavailable(
            "the credential account registry could not be loaded".to_string(),
        )),
    }
}

#[utoipa::path(
    post,
    path = "/api/v1/account-limits/{account_id}/refresh",
    params(("account_id" = String, Path, description = "`<agent>:<name>`, percent-encoded (`claude%3Awork-a`)")),
    request_body(content = ah_rest_api_contract::AccountLimitsRefreshRequest, description = "Optional; an empty body is `{}`"),
    responses(
        (status = 202, description = "The refresh runs; `refresh_started` and `refresh_finished` follow on the event stream", body = ah_rest_api_contract::AccountLimitsRefreshAccepted),
        (status = 400, description = "A malformed body"),
        (status = 401, description = "No data credential (`data-auth-required`), or a WebUI cookie without `Sec-Fetch-Site: same-origin` and `X-AH-Requested-With: webui`"),
        (status = 403, description = "A session token not granted `account-limits`"),
        (status = 404, description = "The account is not in the registry"),
        (status = 409, description = "Nothing was called: the reason and, when known, when it ends", body = ah_rest_api_contract::AccountLimitsRefreshRefused),
        (status = 503, description = "This server runs no refresh scheduler")
    ),
    tag = "account-limits"
)]
/// `POST /api/v1/account-limits/{account_id}/refresh`: refresh one account
/// now, whether or not unattended refresh is enabled (spec § Refresh
/// scheduler, "Manual refresh").
pub async fn refresh_account_limits(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(account_id): Path<String>,
    body: axum::body::Bytes,
) -> ServerResult<axum::response::Response> {
    let request = refresh_request(&body)?;
    // The registry the scheduler refreshes is the daemon's default
    // organization's (spec § REST API, "Which accounts are listed").
    if tenant.org_id().as_str() != ah_local_db::DEFAULT_TENANT_ID {
        return Err(ServerError::NotFound(
            ACCOUNT_LIMITS_NO_SUCH_ACCOUNT.to_string(),
        ));
    }
    refresh_response(
        state
            .config
            .account_limits_manual_refresh
            .refresh_account(&account_id, request)
            .await,
    )
}

#[utoipa::path(
    post,
    path = "/api/v1/account-limits/refresh",
    request_body(content = ah_rest_api_contract::AccountLimitsRefreshRequest, description = "Optional; an empty body is `{}`"),
    responses(
        (status = 202, description = "The refresh of every account that can be refreshed now runs; the others are listed in `skipped` with their reason", body = ah_rest_api_contract::AccountLimitsRefreshAccepted),
        (status = 400, description = "A malformed body"),
        (status = 401, description = "No data credential (`data-auth-required`), or a WebUI cookie without `Sec-Fetch-Site: same-origin` and `X-AH-Requested-With: webui`"),
        (status = 403, description = "A session token not granted `account-limits`"),
        (status = 503, description = "This server runs no refresh scheduler")
    ),
    tag = "account-limits"
)]
/// `POST /api/v1/account-limits/refresh`: refresh every account, under the
/// same pacing.
pub async fn refresh_all_account_limits(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> ServerResult<axum::response::Response> {
    let request = refresh_request(&body)?;
    if tenant.org_id().as_str() != ah_local_db::DEFAULT_TENANT_ID {
        return refresh_response(Ok(ah_rest_api_contract::AccountLimitsRefreshAccepted {
            refresh_id: uuid::Uuid::new_v4().to_string(),
            accounts: Vec::new(),
            skipped: Vec::new(),
        }));
    }
    refresh_response(state.config.account_limits_manual_refresh.refresh_all(request).await)
}

// ---------------------------------------------------------------------------
// Ingest (milestone AL15)
// ---------------------------------------------------------------------------

/// The path segment of the ingest route under `/api/v1/account-limits/`.
/// The route shares its path pattern with `GET /account-limits/{account_id}`
/// (an account id always holds `:`, so `observations:batch` can name no
/// account), which keeps the router free of a second parameter-like segment.
const OBSERVATIONS_BATCH_SEGMENT: &str = "observations:batch";

/// The weight of a new skew sample in the exponentially smoothed value
/// (1/4): a single delayed batch moves the estimate by a quarter of its
/// delay, and a real clock step is tracked within a few batches.
const SKEW_SMOOTHING_DIVISOR: i64 = 4;

/// The longest scope, label or source detail accepted from a sender.
const MAX_INGEST_TEXT_LEN: usize = 128;

/// The longest unit accepted from a sender.
const MAX_INGEST_UNIT_LEN: usize = 32;

/// The largest `used_percent` accepted (a limit can be exceeded, but not by
/// orders of magnitude; the proxy's own parser refuses above 150 %).
const MAX_INGEST_USED_PERCENT: f64 = 10_000.0;

#[utoipa::path(
    post,
    path = "/api/v1/account-limits/observations:batch",
    request_body = ah_rest_api_contract::AccountLimitObservationsBatch,
    responses(
        (status = 200, description = "The whole batch is committed (or was already): `acked_through_seq` is its last `local_seq`; `accepted` names the optional members stored (AL39)", body = ah_rest_api_contract::AccountLimitObservationsAck),
        (status = 400, description = "More than 500 observations or facts rows, more than 2000 roster accounts, `local_seq` not increasing, a malformed observation or member, or an executor's report carrying a roster or a device status"),
        (status = 401, description = "No session, proxy or device credential"),
        (status = 403, description = "A UI credential; a service token without `account-limits:write`; a credential that names no device; a session token writing an account its session has not served; or a proxy's batch carrying credential facts, a roster or a device status (AL39)"),
        (status = 409, description = "Another observation of this device is stored under one of the batch's `local_seq` numbers (the device lost or restored its database); nothing is stored, and the device renumbers above `resume_after_seq`", body = ah_rest_api_contract::AccountLimitObservationsConflict),
        (status = 503, description = "This daemon has no device id")
    ),
    tag = "account-limits"
)]
/// `POST /api/v1/account-limits/{account_id}`: only
/// `POST /api/v1/account-limits/observations:batch` exists; any other
/// segment is `404`.
pub async fn post_account_limits_item(
    caller: Option<Extension<crate::data_auth::IngestCaller>>,
    tenant: Option<Extension<TenantContext>>,
    State(state): State<AppState>,
    Path(segment): Path<String>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> ServerResult<axum::response::Response> {
    use axum::response::IntoResponse as _;
    if segment != OBSERVATIONS_BATCH_SEGMENT {
        return Err(ServerError::NotFound(
            "no such account limits route".to_string(),
        ));
    }
    // A request that reached this handler under another spelling of the path
    // (a percent-encoded `:`) never passed the ingest authorization.
    let Some(Extension(caller)) = caller else {
        return Err(ServerError::DataAuthRequired(
            "post limit observations to /api/v1/account-limits/observations:batch".to_string(),
        ));
    };
    let batch: ah_rest_api_contract::AccountLimitObservationsBatch = serde_json::from_slice(&body)
        .map_err(|error| {
            ServerError::BadRequest(format!("malformed observations batch: {error}"))
        })?;
    let tenant = tenant.map(|Extension(tenant)| tenant);
    Ok(
        match ingest_observations(&state, caller, tenant.as_ref(), &headers, batch).await? {
            Ok(ack) => Json(ack).into_response(),
            // Milestone AL16 review: the device renumbers above the server's
            // sequence and posts again (see `AccountLimitObservationsConflict`).
            Err(conflict) => (axum::http::StatusCode::CONFLICT, Json(conflict)).into_response(),
        },
    )
}

/// Where an admitted batch goes: the organization, the observing device,
/// which accounts it may write, and whether its clock is this database's.
pub(crate) struct IngestTarget {
    org_id: String,
    device_id: String,
    /// `None` writes any account (a proxy service token: the remote proxy
    /// serves every device's accounts of its organization).
    allowed_accounts: Option<Vec<String>>,
    /// The batch comes from this database's own device (a session's proxy
    /// on the daemon's host): its clock is this database's, so no skew is
    /// estimated, no device progress is written, and the store numbers the
    /// observations in this device's own `local_seq` sequence.
    own_device: bool,
    /// Which of the batch's optional members (milestone AL39) the sender
    /// may push.
    members: MemberPolicy,
}

/// Which optional batch members (`facts`, `roster`, `device_status`,
/// milestone AL39; `bindings`, milestone EWS10) a sender may push
/// (`specs/Account-Limits-Dashboard.md` § "Authorization and scope", "Who may
/// push what", and § "Push: every collection point to the hub", "Bindings
/// (EWS10 …)").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemberPolicy {
    /// A credential bound to a device (a named key with its
    /// `X-AH-Device-Id`): `facts`, `roster` and `device_status`, never
    /// `bindings` (a device binds no session through a remote proxy).
    Device,
    /// An enrolled executor's SVID identity: `facts` only. It holds no
    /// registry and shows no dashboard, so a `roster` or `device_status` is
    /// a malformed report (`bad_request`); `bindings` are a proxy's only
    /// (`403`).
    Executor,
    /// A remote proxy's service token with `account-limits:write`: windows
    /// and `bindings` (milestone EWS10), the only sender that may push
    /// bindings. It holds no registry, so a batch carrying `facts`, a
    /// `roster` or a `device_status` is refused `403` and stores nothing.
    ProxyService,
    /// A session's token on the daemon (the session's own proxy): windows
    /// only, so a batch carrying any member, `bindings` included, is refused
    /// `403` and stores nothing.
    WindowsOnly,
}

/// Store one admitted batch and acknowledge it.
async fn ingest_observations(
    state: &AppState,
    caller: crate::data_auth::IngestCaller,
    tenant: Option<&TenantContext>,
    headers: &axum::http::HeaderMap,
    batch: ah_rest_api_contract::AccountLimitObservationsBatch,
) -> ServerResult<
    Result<
        ah_rest_api_contract::AccountLimitObservationsAck,
        ah_rest_api_contract::AccountLimitObservationsConflict,
    >,
> {
    check_batch_size(&batch)?;
    let target = ingest_target(state, caller, tenant, headers).await?;
    store_ingest_batch(&state.db, &target, batch).await
}

impl IngestTarget {
    /// An enrolled executor (milestone AL17): the observations of the
    /// executor whose SVID authenticated the QUIC connection, stored under its
    /// device [`crate::enrollment::account_limits::executor_device_id`] in its
    /// organization. Like the remote proxy it may write any account of the
    /// organization: the sessions placed on it use the organization's
    /// accounts.
    pub(crate) fn executor(org_id: &str, executor_id: &str) -> Self {
        Self {
            org_id: org_id.to_string(),
            device_id: crate::enrollment::account_limits::executor_device_id(executor_id),
            allowed_accounts: None,
            own_device: false,
            members: MemberPolicy::Executor,
        }
    }
}

/// Refuse a batch of more than 500 observations, refreshed rows, credential
/// facts rows or bindings, or a member list longer than its bound.
fn check_batch_size(
    batch: &ah_rest_api_contract::AccountLimitObservationsBatch,
) -> ServerResult<()> {
    use ah_rest_api_contract::{
        ACCOUNT_LIMIT_BINDINGS_MAX_BATCH, ACCOUNT_LIMIT_FACTS_MAX_BATCH,
        ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH, ACCOUNT_LIMITS_DEVICE_STATUS_MAX_ENTRIES,
        ACCOUNT_LIMITS_ROSTER_MAX_ACCOUNTS,
    };
    let status = batch.device_status.as_ref();
    for (what, len, max) in [
        (
            "observations",
            batch.observations.len(),
            ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH,
        ),
        (
            "refreshed rows",
            batch.refreshed.len(),
            ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH,
        ),
        // Milestone AL39.
        (
            "credential facts rows",
            batch.facts.len(),
            ACCOUNT_LIMIT_FACTS_MAX_BATCH,
        ),
        (
            "roster accounts",
            batch.roster.as_ref().map_or(0, |roster| roster.accounts.len()),
            ACCOUNT_LIMITS_ROSTER_MAX_ACCOUNTS,
        ),
        (
            "collector rows",
            status.map_or(0, |status| status.collectors.len()),
            ACCOUNT_LIMITS_DEVICE_STATUS_MAX_ENTRIES,
        ),
        (
            "in-flight refreshes",
            status.map_or(0, |status| status.refreshing.len()),
            ACCOUNT_LIMITS_DEVICE_STATUS_MAX_ENTRIES,
        ),
        (
            "refresh records",
            status.map_or(0, |status| status.last_refresh.len()),
            ACCOUNT_LIMITS_DEVICE_STATUS_MAX_ENTRIES,
        ),
        // Milestone EWS10.
        (
            "bindings",
            batch.bindings.len(),
            ACCOUNT_LIMIT_BINDINGS_MAX_BATCH,
        ),
    ] {
        if len > max {
            return Err(ServerError::BadRequest(format!(
                "a batch holds at most {max} {what}, not {len}"
            )));
        }
    }
    Ok(())
}

/// Refuse the batch's optional members (milestones AL39 and EWS10) that
/// `target` may not push (`specs/Account-Limits-Dashboard.md` §
/// "Authorization and scope" and § "Push: every collection point to the
/// hub", "Bindings (EWS10 …)"): a proxy's batch carrying facts, a roster or a
/// device status is `403`; a batch carrying bindings from any sender but a
/// proxy service token is `403`; an executor's carrying a roster or a device
/// status is malformed. Checked before anything is stored, so a refused
/// batch stores nothing, its windows neither. A batch naming one account
/// twice in its bindings is malformed (`400`) and refused whole.
fn check_members_allowed(
    target: &IngestTarget,
    batch: &ah_rest_api_contract::AccountLimitObservationsBatch,
) -> ServerResult<()> {
    let carried = batch.carried_members();
    if carried.is_empty() {
        return Ok(());
    }
    // Milestone EWS10: bindings are the mirror image of facts, accepted from
    // a proxy service token only.
    if !batch.bindings.is_empty() && target.members != MemberPolicy::ProxyService {
        tracing::warn!(
            target: "ah_audit",
            event = "account_limits_ingest_members_refused",
            device_id = %target.device_id,
            members = ?carried,
            "refused a batch carrying bindings from a sender that is not a proxy service token"
        );
        return Err(ServerError::Forbidden(
            "only a remote proxy's service token pushes bindings".to_string(),
        ));
    }
    if let Some(account_id) = batch.repeated_binding_account() {
        return Err(ServerError::BadRequest(format!(
            "bindings: {account_id} appears more than once; a batch carries at most one binding \
             per account"
        )));
    }
    match target.members {
        MemberPolicy::Device => Ok(()),
        MemberPolicy::Executor => {
            if batch.roster.is_some() || batch.device_status.is_some() {
                return Err(ServerError::BadRequest(
                    "an executor's report carries credential facts and windows only, never a \
                     roster or a device status"
                        .to_string(),
                ));
            }
            Ok(())
        }
        MemberPolicy::ProxyService
            if batch.facts.is_empty()
                && batch.roster.is_none()
                && batch.device_status.is_none() =>
        {
            Ok(())
        }
        MemberPolicy::ProxyService | MemberPolicy::WindowsOnly => {
            tracing::warn!(
                target: "ah_audit",
                event = "account_limits_ingest_members_refused",
                device_id = %target.device_id,
                members = ?carried,
                "refused a proxy's batch carrying credential facts, a roster or a device status"
            );
            Err(ServerError::Forbidden(
                "only a device's credential pushes credential facts, a roster or a device status; \
                 a proxy reports windows and its bindings only"
                    .to_string(),
            ))
        }
    }
}

/// The longest text value of a pushed device status (a collector name, an
/// outcome, a code, a host or path template). Status values come from fixed
/// vocabularies; a long one is not a status.
const MAX_STATUS_TEXT_LEN: usize = MAX_INGEST_TEXT_LEN;

/// Whether every string in `value` is at most [`MAX_STATUS_TEXT_LEN`] long.
fn status_text_is_short(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(text) => text.len() <= MAX_STATUS_TEXT_LEN,
        serde_json::Value::Array(items) => items.iter().all(status_text_is_short),
        serde_json::Value::Object(fields) => fields.values().all(status_text_is_short),
        _ => true,
    }
}

/// Check an `<agent>:<name>` account id of a pushed member.
fn member_account_id(what: &str, account_id: &str) -> ServerResult<()> {
    let well_formed = account_id.len() <= MAX_INGEST_TEXT_LEN
        && account_id
            .split_once(':')
            .is_some_and(|(agent, name)| !agent.is_empty() && !name.is_empty());
    if well_formed {
        Ok(())
    } else {
        Err(ServerError::BadRequest(format!(
            "{what}: account_id must be <agent>:<name>"
        )))
    }
}

/// A pushed credential-facts row as stored: validated and attributed to
/// `device_id` (milestone AL39).
fn facts_from_upload(
    upload: &ah_rest_api_contract::AccountCredentialFactsUpload,
    device_id: &str,
) -> ServerResult<CredentialFacts> {
    use ah_account_limits::{
        CredentialKindFact, FactorFact, LimitSource, ObservationId, RefreshUrgencyFact,
        VerifyResultFact,
    };
    let invalid = |what: &str| ServerError::BadRequest(format!("credential facts: {what}"));
    member_account_id("credential facts", &upload.account_id)?;
    let short = |text: &Option<String>| text.as_ref().is_none_or(|text| text.len() <= 64);
    if !short(&upload.plan_tier) {
        return Err(invalid("plan_tier is too long"));
    }
    let factors = upload
        .factors
        .iter()
        .map(|factor| {
            if factor.kind.len() > 32 || factor.label.len() > MAX_INGEST_TEXT_LEN {
                return Err(invalid("a factor's kind or label is too long"));
            }
            Ok(FactorFact {
                kind: factor.kind.clone(),
                label: factor.label.clone(),
                enrolled_at: factor.enrolled_at,
            })
        })
        .collect::<ServerResult<Vec<_>>>()?;
    Ok(CredentialFacts {
        account_id: upload.account_id.clone(),
        device_id: device_id.to_string(),
        signed_in: SignedInState::parse(&upload.signed_in)
            .map_err(|_| invalid("unknown signed_in"))?,
        credential_kind: upload
            .credential_kind
            .as_deref()
            .map(CredentialKindFact::parse)
            .transpose()
            .map_err(|_| invalid("unknown credential_kind"))?,
        access_expires_at_ms: upload.access_expires_at_ms,
        refresh_expires_at_ms: upload.refresh_expires_at_ms,
        issued_token_expires_at_ms: upload.issued_token_expires_at_ms,
        session_expires_at_ms: upload.session_expires_at_ms,
        plan_tier: upload.plan_tier.clone(),
        last_verified_at_ms: upload.last_verified_at_ms,
        last_verify_result: upload
            .last_verify_result
            .as_deref()
            .map(VerifyResultFact::parse)
            .transpose()
            .map_err(|_| invalid("unknown last_verify_result"))?,
        refresh_urgency: upload
            .refresh_urgency
            .as_deref()
            .map(RefreshUrgencyFact::parse)
            .transpose()
            .map_err(|_| invalid("unknown refresh_urgency"))?,
        factors,
        observed_at_ms: upload.observed_at_ms,
        source: LimitSource::parse(&upload.source).map_err(|_| invalid("unknown source"))?,
        observation_id: ObservationId::parse(&upload.observation_id)
            .map_err(|_| invalid("observation_id is not a ULID"))?,
    })
}

/// A pushed roster as stored: validated (milestone AL39).
fn roster_from_upload(
    roster: &ah_rest_api_contract::AccountLimitsRoster,
) -> ServerResult<Vec<ah_local_db::DeviceRosterAccount>> {
    roster
        .accounts
        .iter()
        .map(|account| {
            member_account_id("roster", &account.account_id)?;
            if account.agent.len() > MAX_INGEST_TEXT_LEN || account.name.len() > MAX_INGEST_TEXT_LEN
            {
                return Err(ServerError::BadRequest(
                    "roster: an agent or name is too long".to_string(),
                ));
            }
            Ok(ah_local_db::DeviceRosterAccount {
                account_id: account.account_id.clone(),
                agent: account.agent.clone(),
                name: account.name.clone(),
                created_at_ms: account.created_at_ms,
            })
        })
        .collect()
}

/// A pushed device status as stored: validated, each entry's `device_id`
/// cleared (the hub fills the sender's, from its credential, when it serves
/// the entry), each list as JSON (milestone AL39).
fn device_status_from_upload(
    status: &ah_rest_api_contract::AccountLimitsDeviceStatus,
    device_id: &str,
) -> ServerResult<ah_local_db::DeviceStatusRow> {
    let mut status = status.clone();
    for entry in &mut status.collectors {
        member_account_id("device status", &entry.account_id)?;
        entry.collector.device_id = None;
    }
    for entry in &mut status.refreshing {
        member_account_id("device status", &entry.account_id)?;
        entry.refreshing.device_id = None;
    }
    for entry in &mut status.last_refresh {
        member_account_id("device status", &entry.account_id)?;
        entry.last_refresh.device_id = None;
        if let Some(fallback) = &mut entry.last_fallback {
            fallback.device_id = None;
        }
    }
    let encode = |value: serde_json::Value| -> ServerResult<String> {
        if !status_text_is_short(&value) {
            return Err(ServerError::BadRequest(
                "device status: a value is too long for a status".to_string(),
            ));
        }
        Ok(value.to_string())
    };
    Ok(ah_local_db::DeviceStatusRow {
        device_id: device_id.to_string(),
        collectors_json: encode(serde_json::json!(status.collectors))?,
        refreshing_json: encode(serde_json::json!(status.refreshing))?,
        last_refresh_json: encode(serde_json::json!(status.last_refresh))?,
        received_at_ms: 0,
    })
}

/// A pushed binding as stored (milestone EWS10): validated and attributed to
/// the reporting proxy `device_id`. Its `at_ms` is the proxy's clock, as the
/// spec states it, and is not corrected by the clock skew: the newest-wins
/// rule compares a proxy's own records.
fn binding_from_upload(
    upload: &ah_rest_api_contract::AccountBindingUpload,
    device_id: &str,
) -> ServerResult<ah_local_db::LatestBindingRow> {
    member_account_id("bindings", &upload.account_id)?;
    if upload.reason.is_empty() || upload.reason.len() > ah_local_db::LATEST_BINDING_REASON_MAX_LEN
    {
        return Err(ServerError::BadRequest(format!(
            "bindings: a reason is 1 to {} bytes",
            ah_local_db::LATEST_BINDING_REASON_MAX_LEN
        )));
    }
    if upload.at_ms <= 0 {
        return Err(ServerError::BadRequest(
            "bindings: at_ms must be a positive Unix millisecond time".to_string(),
        ));
    }
    Ok(ah_local_db::LatestBindingRow {
        account_id: upload.account_id.clone(),
        reason: upload.reason.clone(),
        reset_ordering_decided: upload.reset_ordering_decided,
        at_ms: upload.at_ms,
        device_id: device_id.to_string(),
        received_at_ms: 0,
    })
}

/// Validate, correct and store a batch for an admitted `target`, then
/// acknowledge it (`specs/Account-Limits-Dashboard.md` § Multi-device
/// synchronization, "Batch payload" and "Clock skew"). The REST route and an
/// executor's QUIC report (milestone AL17, [`crate::enrollment::account_limits`])
/// share it, so both store a batch in one transaction, acknowledge it only
/// after the commit, estimate the sender's clock skew the same way and answer
/// a device that restarted its numbering with the same conflict.
pub(crate) async fn store_ingest_batch(
    db: &ah_local_db::Database,
    target: &IngestTarget,
    mut batch: ah_rest_api_contract::AccountLimitObservationsBatch,
) -> ServerResult<
    Result<
        ah_rest_api_contract::AccountLimitObservationsAck,
        ah_rest_api_contract::AccountLimitObservationsConflict,
    >,
> {
    // A `test-support` hub emulating one older than AL39 (milestone AL39,
    // `e2e_al39_an_older_hub_is_told_apart`): such a hub does not know the
    // members, so it stores the windows and names no member as accepted.
    if ah_account_limits::sync_test_support::hub_ignores_batch_members() {
        batch.facts.clear();
        batch.roster = None;
        batch.device_status = None;
        batch.bindings.clear();
    }
    check_batch_size(&batch)?;
    check_members_allowed(target, &batch)?;
    let count = batch.observations.len();
    let store = AccountLimitStore::for_database(db);
    let received_at = now_ms();

    // Milestone AL39: the optional members, validated before anything is
    // stored and stored under the credential's device in the batch's
    // transaction.
    let facts = batch
        .facts
        .iter()
        .map(|upload| {
            let facts = facts_from_upload(upload, &target.device_id)?;
            writable(target, &facts.account_id)?;
            Ok(facts)
        })
        .collect::<ServerResult<Vec<_>>>()?;
    let roster = batch.roster.as_ref().map(roster_from_upload).transpose()?;
    let device_status = batch
        .device_status
        .as_ref()
        .map(|status| device_status_from_upload(status, &target.device_id))
        .transpose()?;
    // Milestone EWS10: the proxy's bindings, likewise.
    let bindings = batch
        .bindings
        .iter()
        .map(|upload| {
            let binding = binding_from_upload(upload, &target.device_id)?;
            writable(target, &binding.account_id)?;
            Ok(binding)
        })
        .collect::<ServerResult<Vec<_>>>()?;
    let accepted: Vec<String> = batch.carried_members().into_iter().map(str::to_string).collect();

    // The device's clock skew: none for this device; otherwise the smoothed
    // estimate including this batch's sample.
    let previous = if target.own_device {
        None
    } else {
        // A row the device binding wrote before the first batch (AL16) has
        // no estimate yet.
        store
            .device_ingest_progress(&target.org_id, &target.device_id)
            .await?
            .filter(|progress| progress.last_seen_at_ms.is_some())
    };
    let clock_skew_ms = if target.own_device {
        0
    } else {
        smoothed_skew(
            previous.as_ref().map(|progress| progress.clock_skew_ms),
            received_at.saturating_sub(batch.sent_at_ms),
        )
    };

    let mut observations = Vec::with_capacity(count);
    let mut last_seq: Option<i64> = None;
    for upload in &batch.observations {
        if last_seq.is_some_and(|last| upload.local_seq <= last) {
            return Err(ServerError::BadRequest(
                "observations must be in strictly increasing local_seq order".to_string(),
            ));
        }
        last_seq = Some(upload.local_seq);
        let observation = observation_from_upload(upload, &target.device_id, clock_skew_ms)?;
        writable(target, &observation.values.account_id)?;
        let local_seq = (!target.own_device).then_some(upload.local_seq);
        observations.push((observation, local_seq));
    }
    // Milestone AL16 review: the sender's own latest rows that a repeated
    // reading refreshed without a history row. Their times are on this
    // server's clock already (the sender applied the skew this server
    // acknowledged), so they are not corrected again; they take the latest
    // row by the merge key and add no history row.
    let mut refreshed = Vec::with_capacity(batch.refreshed.len());
    for upload in &batch.refreshed {
        let observation = observation_from_upload(upload, &target.device_id, 0)?;
        writable(target, &observation.values.account_id)?;
        refreshed.push(observation.values);
    }
    // Milestone AL16 review: a different observation of this device already
    // stored under one of the batch's numbers means the device numbers from
    // where an older copy of its database stopped (a lost or restored
    // database). Storing would hit the unique `(org_id, device_id,
    // local_seq)` on every attempt and the device would never get past this
    // batch; it is told where to resume instead. Only a remote device numbers
    // its own observations.
    if !target.own_device && !batch.observations.is_empty() {
        let uploads: Vec<(i64, &str)> = batch
            .observations
            .iter()
            .map(|upload| (upload.local_seq, upload.observation_id.as_str()))
            .collect();
        if let Some(resume_after_seq) =
            store.local_seq_conflict(&target.org_id, &target.device_id, &uploads).await?
        {
            tracing::warn!(
                target: "ah_audit",
                event = "account_limits_ingest_local_seq_conflict",
                device_id = %target.device_id,
                resume_after_seq,
                "refused limit observations numbered like stored ones of the same device; \
                 the device renumbers above the server's sequence"
            );
            return Ok(Err(
                ah_rest_api_contract::AccountLimitObservationsConflict {
                    reason: ah_rest_api_contract::ACCOUNT_LIMIT_LOCAL_SEQ_CONFLICT.to_string(),
                    resume_after_seq,
                },
            ));
        }
    }
    let acked_through_seq = last_seq.unwrap_or(0);
    let progress =
        (!target.own_device && last_seq.is_some()).then(|| ah_local_db::DeviceIngestProgress {
            device_id: target.device_id.clone(),
            last_ingested_local_seq: acked_through_seq,
            clock_skew_ms,
            last_seen_at_ms: Some(received_at),
        });
    let members = ah_local_db::BatchMembers {
        facts: &facts,
        roster: roster.as_deref(),
        device_status: device_status.as_ref(),
        bindings: &bindings,
        device_id: &target.device_id,
    };
    if !observations.is_empty() || !accepted.is_empty() {
        store
            .record_batch_with(
                &target.org_id,
                &observations,
                progress.as_ref(),
                members,
                received_at,
            )
            .await?;
    }
    // After the batch's history rows, which a refreshed row repeats.
    for values in &refreshed {
        store.record_pulled_window(&target.org_id, values, None, received_at).await?;
    }
    tracing::debug!(
        org_id = %target.org_id,
        device_id = %target.device_id,
        observations = count,
        acked_through_seq,
        clock_skew_ms,
        accepted = ?accepted,
        "account limits: ingested a batch"
    );
    Ok(Ok(ah_rest_api_contract::AccountLimitObservationsAck {
        acked_through_seq,
        clock_skew_ms,
        accepted,
    }))
}

/// Refuse a write for an account `target` may not write (a session token's
/// ledger, spec § REST API, "Access control").
fn writable(target: &IngestTarget, account_id: &str) -> ServerResult<()> {
    match &target.allowed_accounts {
        Some(allowed) if !account_allowed(allowed, account_id) => {
            tracing::warn!(
                target: "ah_audit",
                event = "account_limits_ingest_account_refused",
                account_id = %account_id,
                "refused limit observations for an account the session has not served"
            );
            Err(ServerError::Forbidden(format!(
                "the session has not served {account_id}; its observations are refused"
            )))
        }
        _ => Ok(()),
    }
}

/// Resolve the caller's organization, device and writable accounts
/// (`specs/Account-Limits-Dashboard.md` § REST API, "Access control"). The
/// device always comes from the credential, never from the payload.
async fn ingest_target(
    state: &AppState,
    caller: crate::data_auth::IngestCaller,
    tenant: Option<&TenantContext>,
    headers: &axum::http::HeaderMap,
) -> ServerResult<IngestTarget> {
    use crate::data_auth::IngestCaller;
    match caller {
        IngestCaller::Session(claims) => {
            // A session token is a daemon credential: the session's proxy runs
            // on this host, so its observations are this device's.
            let device_id = state.config.account_limits_device_id.clone().ok_or_else(|| {
                ServerError::ServiceUnavailable(
                    "this daemon has no device id, so it cannot store limit observations"
                        .to_string(),
                )
            })?;
            let allowed_accounts = session_ledger_accounts(state, &claims).await?;
            Ok(IngestTarget {
                org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                device_id,
                allowed_accounts: Some(allowed_accounts),
                own_device: true,
                members: MemberPolicy::WindowsOnly,
            })
        }
        IngestCaller::ProxyService => {
            let service = crate::handlers::llm_proxy::authenticate_service(state, headers).await?;
            if !service
                .scopes
                .iter()
                .any(|scope| scope == ah_local_db::ACCOUNT_LIMITS_WRITE_SCOPE)
            {
                return Err(ServerError::Forbidden(format!(
                    "the proxy service token lacks the {} scope",
                    ah_local_db::ACCOUNT_LIMITS_WRITE_SCOPE
                )));
            }
            Ok(IngestTarget {
                org_id: service.org_id,
                // Spec § Multi-device synchronization: the remote proxy's
                // observations carry `proxy:<id>`.
                device_id: format!("proxy:{}", service.token_id),
                allowed_accounts: None,
                own_device: false,
                // Milestone EWS10: windows and the proxy's bindings.
                members: MemberPolicy::ProxyService,
            })
        }
        // Milestone AL16 (spec § REST API, "Access control"; § Multi-device
        // synchronization, "Device identity of a REST credential"): a REST
        // credential identifies a device when it is a named per-client API
        // key, or a session exchanged for one (Self-Hosted-Fleet.md §3.3).
        // The device names its id in the `X-AH-Device-Id` header; the first
        // batch binds that id to the client, and no other client may post
        // under it afterwards. A credential that names no client (the shared
        // key, a per-user key, a hosted session) identifies no device, and
        // an enrolled executor's identity is its SVID on the QUIC connection.
        // The device is never taken from the payload.
        IngestCaller::RestCredential => {
            let refused =
                |why: &str| ServerError::Forbidden(format!("device_identity_required: {why}"));
            let authorization = headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| refused("no REST credential"))?;
            let client = crate::auth::AuthConfig::from_server_config(&state.config)
                // The tenant middleware validated the credential; one this
                // check cannot read as a named key (a hosted session) names
                // no client, and is refused, never admitted.
                .client_name_of(authorization)
                .ok()
                .flatten()
                .ok_or_else(|| {
                    refused(
                        "this credential names no client device; give the device its own \
                         named API key (AH_API_KEYS_DIR)",
                    )
                })?;
            let device_id = headers
                .get(ah_rest_api_contract::ACCOUNT_LIMITS_DEVICE_ID_HEADER)
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|value| ah_account_limits::sync_test_support::is_device_id(value))
                .ok_or_else(|| {
                    refused("the X-AH-Device-Id header must name the device (lowercase hex)")
                })?
                .to_string();
            // AL16 review: this server's own device id is never a client's.
            // Its own proxies' observations and its registry's credential
            // facts are stored under it, with numbers this server gives.
            if state.config.account_limits_device_id.as_deref() == Some(device_id.as_str()) {
                tracing::warn!(
                    target: "ah_audit",
                    event = "account_limits_ingest_device_refused",
                    device_id = %device_id,
                    client = %client,
                    "refused limit observations naming this server's own device"
                );
                return Err(refused(
                    "the X-AH-Device-Id header names this server's own device",
                ));
            }
            let org_id = tenant
                .map(|tenant| tenant.org_id().as_str().to_string())
                .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
            let binding = AccountLimitStore::new(state.db.pool())
                .bind_device_client(&org_id, &device_id, &client, now_ms())
                .await?;
            match binding {
                ah_local_db::DeviceClientBinding::Bound => {}
                ah_local_db::DeviceClientBinding::BoundElsewhere(_) => {
                    tracing::warn!(
                        target: "ah_audit",
                        event = "account_limits_ingest_device_refused",
                        device_id = %device_id,
                        client = %client,
                        "refused limit observations naming a device bound to another client"
                    );
                    return Err(ServerError::Forbidden(
                        "device_bound_elsewhere: this device id belongs to another client"
                            .to_string(),
                    ));
                }
                // AL16 review: a named key is one device's identity, so its
                // holder can neither post as many devices nor take the ids of
                // devices that have not posted yet.
                ah_local_db::DeviceClientBinding::ClientBoundToAnotherDevice(bound) => {
                    tracing::warn!(
                        target: "ah_audit",
                        event = "account_limits_ingest_device_refused",
                        device_id = %device_id,
                        bound_device_id = %bound,
                        client = %client,
                        "refused limit observations of a client bound to another device"
                    );
                    return Err(ServerError::Forbidden(
                        "client_bound_to_another_device: this client's key is bound to another \
                         device id; give each device its own named API key (AH_API_KEYS_DIR)"
                            .to_string(),
                    ));
                }
            }
            Ok(IngestTarget {
                org_id,
                device_id,
                allowed_accounts: None,
                own_device: false,
                members: MemberPolicy::Device,
            })
        }
    }
}

/// The accounts a session token may write (`specs/Account-Limits-Dashboard.md`
/// § REST API, "Access control"): when the daemon holds the session's row,
/// the session ledger — the row's current `associated_account`, every
/// account of its lineage, and every `from_account`/`to_account` of its
/// `SessionAccountSwitched` events — so an account the proxy failed over to
/// is accepted, and an observation buffered before a switch is too; and the
/// token's own `limit_accounts`, which the daemon signed for the attested
/// launcher of a session it holds no row for (a direct `ah <agent>` launch,
/// milestone AL2c). A session that has ended writes nothing.
async fn session_ledger_accounts(
    state: &AppState,
    claims: &crate::sdk_auth::SessionCapabilityClaims,
) -> ServerResult<Vec<String>> {
    let mut accounts: Vec<String> = claims.limit_accounts.clone();
    let session = state.session_store.get_session(&claims.sid).await.map_err(|error| {
        ServerError::Internal(format!("look up the token's session: {error:#}"))
    })?;
    if let Some(session) = session {
        if session.session.status.is_terminal() {
            return Err(ServerError::DataAuthRequired(
                "the session capability token's session has ended".to_string(),
            ));
        }
        let tenant = TenantContext::default();
        let affinity = ah_local_db::SessionStore::for_database(&state.db, &tenant)
            .account_affinity(&claims.sid)
            .await
            .map_err(|error| ServerError::Internal(format!("read the session ledger: {error}")))?
            .unwrap_or_default();
        accounts.extend(affinity.associated_account.clone());
        accounts.extend(affinity.account_lineage.iter().map(|entry| entry.account.clone()));
        let events =
            ah_local_db::SessionEventStore::for_database(&state.db, tenant.org_id().as_str());
        for (from, to) in switched_accounts(&events, &claims.sid).await? {
            accounts.extend(from);
            accounts.push(to);
        }
    }
    accounts.retain(|account| !account.trim().is_empty());
    accounts.sort();
    accounts.dedup();
    Ok(accounts)
}

/// `(from_account, to_account)` of every `SessionAccountSwitched` event in
/// the session's durable log.
async fn switched_accounts(
    events: &ah_local_db::SessionEventStore<'_>,
    session_id: &str,
) -> ServerResult<Vec<(Option<String>, String)>> {
    let rows = events
        .read_after(session_id, 0)
        .await
        .map_err(|error| ServerError::Internal(format!("read the session's events: {error}")))?;
    let mut switches = Vec::new();
    for row in rows {
        if !ah_local_db::ACCOUNT_EVENT_KINDS.contains(&row.kind.as_str()) {
            continue;
        }
        let Some(payload) = row.payload.as_deref() else {
            continue;
        };
        let decoded = (ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC.decode)(payload);
        if let Ok(Some((
            ah_domain_types::SessionAccountEvent::SessionAccountSwitched {
                from_account,
                to_account,
                ..
            },
            _,
        ))) = decoded
        {
            switches.push((from_account, to_account));
        }
    }
    Ok(switches)
}

/// Whether `account_id` (`<agent>:<name>`) is one of `allowed`, which names
/// accounts as the session ledger does: qualified (`claude:work-a`), or by
/// the bare registry name (`work-a`), which then matches that name under the
/// observation's own agent.
fn account_allowed(allowed: &[String], account_id: &str) -> bool {
    let name = account_id.split_once(':').map(|(_, name)| name);
    allowed
        .iter()
        .any(|entry| entry == account_id || (!entry.contains(':') && Some(entry.as_str()) == name))
}

/// The new smoothed skew from the previous estimate and this batch's sample
/// (`received_at - sent_at_ms`).
fn smoothed_skew(previous: Option<i64>, sample: i64) -> i64 {
    match previous {
        None => sample,
        Some(previous) => {
            previous.saturating_add(sample.saturating_sub(previous) / SKEW_SMOOTHING_DIVISOR)
        }
    }
}

/// A sender's observation as stored: validated, attributed to `device_id`,
/// and with `observed_at` (and a relative reset) corrected by
/// `clock_skew_ms` when the skew exceeds the threshold.
fn observation_from_upload(
    upload: &ah_rest_api_contract::AccountLimitObservationUpload,
    device_id: &str,
    clock_skew_ms: i64,
) -> ServerResult<ah_account_limits::WindowObservation> {
    use ah_account_limits::{
        LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation, WindowStatus,
    };
    let invalid =
        |what: &str| ServerError::BadRequest(format!("observation {}: {what}", upload.local_seq));
    if upload.local_seq < 1 {
        return Err(invalid("local_seq must be at least 1"));
    }
    let observation_id = ObservationId::parse(&upload.observation_id)
        .map_err(|_| invalid("observation_id is not a ULID"))?;
    let (agent, name) = upload
        .account_id
        .split_once(':')
        .ok_or_else(|| invalid("account_id is not <agent>:<name>"))?;
    if agent != upload.agent || name.trim().is_empty() || name.len() > MAX_INGEST_TEXT_LEN {
        return Err(invalid("account_id does not name an account of its agent"));
    }
    let bounded = |value: &Option<String>, max: usize, what: &str| -> ServerResult<()> {
        match value {
            Some(text)
                if text.len() > max || text.chars().any(|ch| ch.is_control() || ch == '?') =>
            {
                Err(invalid(what))
            }
            _ => Ok(()),
        }
    };
    bounded(
        &Some(upload.scope.clone()),
        MAX_INGEST_TEXT_LEN,
        "scope is too long",
    )?;
    bounded(&upload.label, MAX_INGEST_TEXT_LEN, "label is too long")?;
    bounded(&upload.unit, MAX_INGEST_UNIT_LEN, "unit is too long")?;
    // `source_detail` is a header family or an endpoint path, never a query
    // string or an identifier (spec § Secrets).
    bounded(
        &upload.source_detail,
        MAX_INGEST_TEXT_LEN,
        "source_detail is not a family or path",
    )?;
    for (value, what) in [(upload.used, "used"), (upload.limit_value, "limit_value")] {
        if value.is_some_and(|value| !value.is_finite()) {
            return Err(invalid(&format!("{what} is not a number")));
        }
    }
    if upload.used_percent.is_some_and(|value| {
        !value.is_finite() || !(0.0..=MAX_INGEST_USED_PERCENT).contains(&value)
    }) {
        return Err(invalid("used_percent is out of range"));
    }
    if upload.window_seconds.is_some_and(|seconds| seconds <= 0) {
        return Err(invalid("window_seconds must be positive"));
    }
    let reset_basis =
        ResetBasis::parse(&upload.reset_basis).map_err(|_| invalid("unknown reset_basis"))?;
    // The same correction a device applies to its own rows (milestone AL16).
    let correction = ah_account_limits::skew_correction(clock_skew_ms);
    let reset_at_ms = match reset_basis {
        // A reset the sender converted from "in N seconds" is on its clock.
        ResetBasis::Relative => upload.reset_at_ms.map(|reset| reset.saturating_add(correction)),
        // An absolute provider timestamp is on the provider's clock.
        ResetBasis::Absolute => upload.reset_at_ms,
    };
    Ok(WindowObservation {
        values: ah_account_limits::WindowValues {
            account_id: upload.account_id.clone(),
            agent: upload.agent.clone(),
            limit_provider: LimitProvider::parse(&upload.limit_provider)
                .map_err(|_| invalid("unknown limit_provider"))?,
            window_kind: WindowKind::parse(&upload.window_kind)
                .map_err(|_| invalid("unknown window_kind"))?,
            scope: upload.scope.clone(),
            label: upload.label.clone(),
            used_percent: upload.used_percent,
            used: upload.used,
            limit_value: upload.limit_value,
            unit: upload.unit.clone(),
            status: WindowStatus::parse(&upload.status).map_err(|_| invalid("unknown status"))?,
            reset_at_ms,
            window_seconds: upload.window_seconds,
            observed_at_ms: upload.observed_at_raw_ms.saturating_add(correction),
            source: LimitSource::parse(&upload.source).map_err(|_| invalid("unknown source"))?,
            source_detail: upload.source_detail.clone(),
            device_id: device_id.to_string(),
            observation_id,
        },
        observed_at_raw_ms: upload.observed_at_raw_ms,
        reset_basis,
    })
}

#[cfg(test)]
mod ingest_tests {
    use super::*;

    fn target(members: MemberPolicy) -> IngestTarget {
        IngestTarget {
            org_id: "org-ews10".to_string(),
            device_id: "dev-ews10".to_string(),
            allowed_accounts: None,
            own_device: false,
            members,
        }
    }

    fn bindings_batch(accounts: &[&str]) -> ah_rest_api_contract::AccountLimitObservationsBatch {
        ah_rest_api_contract::AccountLimitObservationsBatch {
            sent_at_ms: 1,
            observations: Vec::new(),
            refreshed: Vec::new(),
            facts: Vec::new(),
            roster: None,
            device_status: None,
            bindings: accounts
                .iter()
                .map(|account_id| ah_rest_api_contract::AccountBindingUpload {
                    account_id: account_id.to_string(),
                    reason: "policy".to_string(),
                    reset_ordering_decided: true,
                    at_ms: 1,
                })
                .collect(),
        }
    }

    /// Milestone EWS10: only a proxy service token may push bindings; every
    /// other sender, an enrolled executor included (whose QUIC report the
    /// REST tests do not reach), is refused `403`. A repeated account is a
    /// malformed batch (`400`), and the cap is enforced like the facts cap.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_proxy_service_token_pushes_bindings() {
        let one = bindings_batch(&["claude:account-A"]);
        assert!(check_members_allowed(&target(MemberPolicy::ProxyService), &one).is_ok());
        for policy in [
            MemberPolicy::Device,
            MemberPolicy::Executor,
            MemberPolicy::WindowsOnly,
        ] {
            assert!(
                matches!(
                    check_members_allowed(&target(policy), &one),
                    Err(ServerError::Forbidden(_))
                ),
                "{policy:?}"
            );
        }
        let repeated = bindings_batch(&["claude:account-A", "claude:account-A"]);
        assert!(matches!(
            check_members_allowed(&target(MemberPolicy::ProxyService), &repeated),
            Err(ServerError::BadRequest(_))
        ));
        let names: Vec<String> = (0..=ah_rest_api_contract::ACCOUNT_LIMIT_BINDINGS_MAX_BATCH)
            .map(|n| format!("claude:account-{n}"))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        assert!(matches!(
            check_batch_size(&bindings_batch(&names)),
            Err(ServerError::BadRequest(_))
        ));
        assert!(check_batch_size(&bindings_batch(&names[1..])).is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_bare_ledger_name_matches_only_under_the_observations_agent() {
        let allowed = vec!["work-a".to_string(), "codex:work-b".to_string()];
        assert!(account_allowed(&allowed, "claude:work-a"));
        assert!(account_allowed(&allowed, "codex:work-a"));
        assert!(account_allowed(&allowed, "codex:work-b"));
        assert!(!account_allowed(&allowed, "claude:work-b"));
        assert!(!account_allowed(&allowed, "claude:work-c"));
        assert!(!account_allowed(&[], "claude:work-a"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_skew_estimate_starts_at_the_first_sample_and_moves_a_quarter_per_batch() {
        assert_eq!(smoothed_skew(None, 8_000), 8_000);
        assert_eq!(smoothed_skew(Some(8_000), 0), 6_000);
        assert_eq!(smoothed_skew(Some(0), -4_000), -1_000);
        // Extreme clocks saturate rather than overflow.
        assert_eq!(
            smoothed_skew(Some(i64::MAX), i64::MIN),
            i64::MAX - (1i64 << 61)
        );
    }
}

/// `GET /api/v1/account-limits/plan-worth` (AL-AREQ12): what each priced plan
/// of this server's accounts is worth a month in API-equivalent dollars, per
/// model class and speed mode, with the estimate's basis and interval. The
/// listing computed in the last [`plan_worth::PLAN_WORTH_TTL`] is served as it
/// is; an older one is computed again first ([`plan_worth_list`]).
pub async fn get_plan_worth(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
) -> ServerResult<Json<crate::account_limits::plan_worth::PlanWorthList>> {
    let list = plan_worth_list(&state, &tenant).await?;
    Ok(Json(list.as_ref().clone()))
}

/// The organization's plan-worth listing: the kept one when it is fresh,
/// else computed now and kept ([`compute_plan_worth`]).
pub(crate) async fn plan_worth_list(
    state: &AppState,
    tenant: &TenantContext,
) -> ServerResult<std::sync::Arc<crate::account_limits::plan_worth::PlanWorthList>> {
    use crate::account_limits::plan_worth::PLAN_WORTH_TTL;
    let org_id = tenant.org_id().as_str();
    if let Some(list) = state.plan_worth.fresh(org_id, PLAN_WORTH_TTL) {
        return Ok(list);
    }
    let list = compute_plan_worth(state, tenant).await?;
    Ok(state.plan_worth.store(org_id, list))
}

/// The plan-cost estimates a usage summary prices the organization's
/// subscription requests with (`specs/Credentials-Management.md` § Plan cost,
/// `specs/LLM-Request-Capture.md` LRC-AREQ2). It never waits: it takes the
/// kept listing, however old (none: no estimates, so a subscription request
/// keeps its `~`), and when that is missing or stale starts one computation
/// on a task, so a later summary has it.
pub(crate) fn plan_estimates_now(
    state: &AppState,
    tenant: &TenantContext,
) -> ah_llm_cost::session_cost::PlanEstimates {
    use crate::account_limits::plan_worth::PLAN_WORTH_TTL;
    let org_id = tenant.org_id().as_str().to_string();
    let cache = &state.plan_worth;
    let runtime = tokio::runtime::Handle::try_current().ok();
    let claim = runtime
        .filter(|_| cache.fresh(&org_id, PLAN_WORTH_TTL).is_none())
        .and_then(|runtime| Some((runtime, cache.begin_refresh(&org_id)?)));
    if let Some((runtime, claim)) = claim {
        let (state, tenant) = (state.clone(), tenant.clone());
        runtime.spawn(async move {
            // Held for the task's life: released however it ends.
            let _claim = claim;
            match compute_plan_worth(&state, &tenant).await {
                Ok(list) => {
                    state.plan_worth.store(&org_id, list);
                }
                Err(error) => tracing::warn!(
                    org_id = %org_id,
                    error = %error,
                    "the plan-worth listing for the usage summary could not be computed"
                ),
            }
        });
    }
    cache
        .latest(tenant.org_id().as_str())
        .map(|list| ah_llm_usage::plan_estimates(&list))
        .unwrap_or_default()
}

/// Compute the plan-worth listing from this server's own store
/// (`ReadMode::Local`), so the accounts, the readings and the served usage
/// come from one place: every account with a priced plan tier, each series
/// the oracle prices (`plan_worth::plan_worth_rows`). An account whose tier
/// is unpriced has no row.
pub(crate) async fn compute_plan_worth(
    state: &AppState,
    tenant: &TenantContext,
) -> ServerResult<crate::account_limits::plan_worth::PlanWorthList> {
    use crate::account_limits::plan_worth;
    let org_id = tenant.org_id().as_str();
    let list = read_limits_list(
        state,
        tenant,
        &AccountLimitsQuery::default(),
        ReadMode::Local,
    )
    .await?;
    let priors = ah_llm_cost::plan_priors::PlanPriors::builtin().map_err(anyhow::Error::from)?;
    let table = ah_llm_cost::PriceTable::builtin_shared()
        .ok_or_else(|| anyhow::anyhow!("the built-in price table does not load"))?;
    let served = plan_worth::served_requests(&state.db, org_id).await?;
    let today = chrono::Utc::now().date_naive();
    let mut rows = Vec::new();
    for account in &list.accounts {
        let Some(tier) = account.plan_tier.as_deref() else {
            continue;
        };
        if ah_llm_cost::plan_priors::plan_for(&account.limit_provider, tier).is_none() {
            continue;
        }
        let readings = plan_worth::window_readings(
            &state.db,
            org_id,
            &account.account_id,
            ah_account_limits::model::WindowKind::Weekly,
            "",
            5_000,
        )
        .await?;
        let usage = plan_worth::engine_usage(&served, &account.account_id);
        rows.extend(plan_worth::plan_worth_rows(
            &priors,
            table,
            &account.account_id,
            &account.name,
            &account.limit_provider,
            tier,
            &usage,
            &served,
            &readings,
            today,
        ));
    }
    Ok(plan_worth::PlanWorthList {
        now_ms: now_ms(),
        rows,
    })
}
