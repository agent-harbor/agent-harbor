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
//!   `window_updated` and `credentials_updated`, with a 15 s keep-alive.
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

use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::pin::Pin;
use std::time::Duration;

use ah_account_limits::{
    Availability, AvailabilityEntry, AvailabilityReason, AvailabilityState, CredentialFacts,
    Freshness, LimitProvider, SignedInState, WindowValues, availability, availability_order,
    limit_provider_for, peak_used_percent, view_window,
};
use ah_local_db::{
    AccountLimitChange, AccountLimitStore, CollectorStateRow, LatestWindowRow, TenantContext,
};
use ah_rest_api_contract::{
    ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT, ACCOUNT_LIMITS_SNAPSHOT_EVENT,
    ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT, AccountAvailability, AccountCredentialFactor,
    AccountCredentialFacts, AccountCredentialSummary, AccountCredentialsUpdated,
    AccountLimitCollector, AccountLimitWindow, AccountLimitWindowUpdated, AccountLimits,
    AccountLimitsList, AccountLimitsQuery, AccountLimitsSort,
};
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
#[derive(Debug, Default)]
struct AccountRows {
    agent: String,
    name: String,
    /// The provider the registry metadata implies, for an account no window
    /// names one for.
    registry_provider: Option<LimitProvider>,
    windows: Vec<LatestWindowRow>,
    facts: Vec<CredentialFacts>,
    collectors: Vec<CollectorStateRow>,
}

/// `(agent, name)` of an `<agent>:<name>` id with no registry entry.
fn split_account_id(account_id: &str) -> (String, String) {
    match account_id.split_once(':') {
        Some((agent, name)) => (agent.to_string(), name.to_string()),
        None => (String::new(), account_id.to_string()),
    }
}

/// The registry's accounts as `(account_id, rows)` with nothing stored yet.
async fn registry_accounts(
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
    for account in &registry.accounts {
        accounts.insert(
            ah_account_limits::account_id(account.agent, &account.name),
            AccountRows {
                agent: account.agent.cli_arg().to_string(),
                name: account.name.clone(),
                registry_provider: Some(limit_provider_for(
                    account.agent,
                    ah_credentials::account_limits::registry_shape(account),
                )),
                ..AccountRows::default()
            },
        );
    }
    Ok(accounts)
}

/// Every account of `org_id` (see [`read_accounts_from`]).
async fn read_accounts(
    state: &AppState,
    org_id: &str,
) -> ServerResult<BTreeMap<String, AccountRows>> {
    read_accounts_from(
        state.db.pool(),
        state.config.credential_registry.as_ref(),
        org_id,
    )
    .await
}

/// Every account of `org_id`, with its stored rows, over any pool and
/// registry.
///
/// **Which accounts.** With a registry (the daemon, and the CLI's offline
/// reading of the daemon database), exactly the registry's accounts: the
/// dashboard shows the operator's current accounts. The rows of an account
/// removed from the registry stay in the store, where nothing deletes them,
/// but are not listed; adding the account back shows them again
/// (`specs/Account-Limits-Dashboard.md` § REST API, "Which accounts are
/// listed"). Without a registry (a server that holds none), every account the
/// store has rows for.
async fn read_accounts_from(
    pool: &AnyPool,
    registry: Option<&ah_credentials::CredentialsConfig>,
    org_id: &str,
) -> ServerResult<BTreeMap<String, AccountRows>> {
    let mut accounts = registry_accounts(registry).await?;
    let registry_only = registry.is_some();
    let store = AccountLimitStore::new(pool);
    let windows = store.latest_windows(org_id, None).await?;
    let facts = store.credential_facts(org_id, None).await?;
    let collectors = store.collector_states(org_id).await?;

    for row in windows {
        if let Some(entry) = account_entry(&mut accounts, &row.values.account_id, registry_only) {
            entry.windows.push(row);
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
    Ok(accounts)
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

    /// The newest time anything stored about the account was written.
    fn last_changed_ms(&self) -> Option<i64> {
        let windows = self.windows.iter().map(|row| row.updated_at_ms);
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

fn collector_view(row: &CollectorStateRow) -> AccountLimitCollector {
    AccountLimitCollector {
        collector: row.collector.clone(),
        last_outcome: row.last_outcome.map(|outcome| outcome.as_str().to_string()),
        last_success_at_ms: row.last_success_at_ms,
        next_due_at_ms: row.next_due_at_ms,
        backoff_until_ms: row.backoff_until_ms,
    }
}

/// The account's credential summary (AL4b), computed by the contract's one
/// rule over the facts as served, so the list, the event and every client
/// agree on it.
fn credential_summary(rows: &AccountRows) -> AccountCredentialSummary {
    let facts: Vec<AccountCredentialFacts> = rows.facts.iter().map(facts_view).collect();
    AccountCredentialSummary::of(&rows.agent, &facts)
}

fn account_view(account_id: &str, rows: &AccountRows, now_ms: i64) -> AccountLimits {
    let expected = rows.expected_interval_ms();
    let limit_provider = rows.limit_provider();
    AccountLimits {
        account_id: account_id.to_string(),
        agent: rows.agent.clone(),
        name: rows.name.clone(),
        limit_provider: limit_provider.as_str().to_string(),
        plan_tier: rows.plan_tier(),
        signed_in: rows.signed_in().as_str().to_string(),
        availability: availability_view(&rows.availability(now_ms)),
        windows: rows
            .windows
            .iter()
            .map(|row| window_view(&row.values, now_ms, expected))
            .collect(),
        credentials: rows.facts.iter().map(facts_view).collect(),
        collectors: rows.collectors.iter().map(collector_view).collect(),
        no_limit_source: !limit_provider.has_limit_source(),
        credential_summary: Some(credential_summary(rows)),
    }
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
fn list_view(
    accounts: &BTreeMap<String, AccountRows>,
    query: &AccountLimitsQuery,
    now_ms: i64,
) -> AccountLimitsList {
    let mut selected: Vec<(&String, &AccountRows)> = accounts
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
            }
        }
        AccountLimitsSort::Provider => {
            selected.sort_by(|(a_id, a), (b_id, b)| {
                a.limit_provider()
                    .as_str()
                    .cmp(b.limit_provider().as_str())
                    .then_with(|| a_id.cmp(b_id))
            });
            AccountLimitsList {
                now_ms,
                accounts: selected
                    .into_iter()
                    .map(|(account_id, rows)| account_view(account_id, rows, now_ms))
                    .collect(),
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
    let accounts = read_accounts_from(pool, registry, org_id).await?;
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
    let accounts = read_accounts_from(pool, registry, org_id).await?;
    Ok(accounts
        .iter()
        .map(|(account_id, rows)| (account_id.clone(), account_view(account_id, rows, now_ms)))
        .collect())
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/api/v1/account-limits",
    params(AccountLimitsQuery),
    responses(
        (status = 200, description = "Every account's limits, windows, credential facts and availability; never a secret", body = AccountLimitsList),
        (status = 401, description = "No data credential (`data-auth-required`)"),
        (status = 403, description = "A session token not granted `account-limits`"),
        (status = 503, description = "The credential registry could not be read")
    ),
    tag = "account-limits"
)]
/// `GET /api/v1/account-limits`.
pub async fn list_account_limits(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<AccountLimitsQuery>,
) -> ServerResult<Json<AccountLimitsList>> {
    let accounts = read_accounts(&state, tenant.org_id().as_str()).await?;
    Ok(Json(list_view(&accounts, &query, now_ms())))
}

#[utoipa::path(
    get,
    path = "/api/v1/account-limits/{account_id}",
    params(("account_id" = String, Path, description = "`<agent>:<name>`, percent-encoded (`claude%3Awork-a`)")),
    responses(
        (status = 200, description = "The account's limits", body = AccountLimits),
        (status = 401, description = "No data credential (`data-auth-required`)"),
        (status = 403, description = "A session token not granted `account-limits`"),
        (status = 404, description = "Neither the registry nor the store knows the account")
    ),
    tag = "account-limits"
)]
/// `GET /api/v1/account-limits/{account_id}`.
pub async fn get_account_limits(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(account_id): Path<String>,
) -> ServerResult<Json<AccountLimits>> {
    let accounts = read_accounts(&state, tenant.org_id().as_str()).await?;
    let rows = accounts
        .get(&account_id)
        .ok_or_else(|| ServerError::NotFound("no such account".to_string()))?;
    Ok(Json(account_view(&account_id, rows, now_ms())))
}

#[utoipa::path(
    get,
    path = "/api/v1/account-limits/events",
    params(AccountLimitsQuery),
    responses(
        (status = 200, description = "SSE: `snapshot` (AccountLimitsList), then `window_updated` (AccountLimitWindowUpdated) and `credentials_updated` (AccountCredentialsUpdated); a keep-alive comment every 15 s", content_type = "text/event-stream"),
        (status = 401, description = "No data credential (`data-auth-required`)"),
        (status = 403, description = "A session token not granted `account-limits`")
    ),
    tag = "account-limits"
)]
/// `GET /api/v1/account-limits/events`.
pub async fn account_limits_events(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<AccountLimitsQuery>,
) -> ServerResult<Sse<AccountLimitsEventStream>> {
    let org_id = tenant.org_id().as_str().to_string();
    // Subscribe before the snapshot is read, so that a write committed while
    // it is read is announced afterwards rather than lost.
    let receiver = state.db.watch_account_limit_changes();
    let accounts = read_accounts(&state, &org_id).await?;
    let now = now_ms();
    let snapshot = Event::default()
        .event(ACCOUNT_LIMITS_SNAPSHOT_EVENT)
        .json_data(list_view(&accounts, &query, now))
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
        sent: Sent::of(&accounts),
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
    facts: BTreeMap<String, Vec<(String, String, i64)>>,
}

impl Sent {
    fn of(accounts: &BTreeMap<String, AccountRows>) -> Self {
        let mut sent = Sent::default();
        for (account_id, rows) in accounts {
            for row in &rows.windows {
                sent.windows.insert(window_key(&row.values), row_version(row));
            }
            sent.facts.insert(account_id.clone(), facts_version(rows));
        }
        sent
    }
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

fn facts_version(rows: &AccountRows) -> Vec<(String, String, i64)> {
    rows.facts
        .iter()
        .map(|facts| {
            (
                facts.device_id.clone(),
                facts.observation_id.as_str().to_string(),
                facts.observed_at_ms,
            )
        })
        .collect()
}

struct Feed {
    state: AppState,
    org_id: String,
    query: AccountLimitsQuery,
    receiver: Receiver<AccountLimitChange>,
    sent: Sent,
    pending: VecDeque<Event>,
}

impl Feed {
    /// The next event to send, waiting for a change when none is pending.
    /// `None` ends the stream (the database's channel closed).
    async fn next_event(&mut self) -> Option<Event> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Some(event);
            }
            match self.receiver.recv().await {
                Ok(change) if !self.concerns_this_org(&change) => continue,
                // A lagged subscriber skipped notifications that all ask for
                // the same re-read.
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
            // Coalesce whatever else is already queued into one re-read.
            loop {
                match self.receiver.try_recv() {
                    Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Closed) => return None,
                }
            }
            self.refresh().await;
        }
    }

    fn concerns_this_org(&self, change: &AccountLimitChange) -> bool {
        change.org_id.as_deref().is_none_or(|org_id| org_id == self.org_id)
    }

    /// Re-read the organization's rows and queue an event for each window
    /// and each account's facts that differ from what was last sent.
    async fn refresh(&mut self) {
        let accounts = match read_accounts(&self.state, &self.org_id).await {
            Ok(accounts) => accounts,
            Err(error) => {
                // The next notification retries; what was sent stays the
                // baseline.
                tracing::warn!(%error, "account limits SSE: could not re-read the store");
                return;
            }
        };
        let now = now_ms();
        let current = Sent::of(&accounts);
        for (account_id, rows) in &accounts {
            if !matches_filters(&self.query, rows) {
                continue;
            }
            let expected = rows.expected_interval_ms();
            let account_availability = availability_view(&rows.availability(now));
            for row in &rows.windows {
                let key = window_key(&row.values);
                if self.sent.windows.get(&key) == current.windows.get(&key) {
                    continue;
                }
                let update = AccountLimitWindowUpdated {
                    account_id: account_id.clone(),
                    availability: account_availability.clone(),
                    window: window_view(&row.values, now, expected),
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
                    availability: account_availability.clone(),
                    credential_summary: Some(credential_summary(rows)),
                    credentials: rows.facts.iter().map(facts_view).collect(),
                    now_ms: now,
                };
                self.queue(ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT, &update);
            }
        }
        self.sent = current;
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

    #[test]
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
}
