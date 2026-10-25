// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Storage of the account limits dashboard (`specs/Account-Limits-Dashboard.md`
//! § Data model; milestone AL1 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Backs the tables of migration `20261021000100_account_limits`:
//!
//! * `account_limit_windows`: the latest state of each usage-limit window,
//!   one row per `(org_id, account_id, window_kind, scope)`;
//! * `account_limit_observations`: the append-only history;
//! * `account_credential_facts`: credential expiry and health, latest per
//!   `(org_id, account_id, device_id)`;
//! * `account_limit_collector_state`: refresh-scheduler bookkeeping;
//! * `account_limit_sync_cursors` and `account_limit_sync_devices`:
//!   synchronization progress, written from milestone AL15 on (only the
//!   tables exist here).
//!
//! The model and the merge rule are `ah_account_limits`. The latest row of a
//! window is always exactly the values of the stored observation with the
//! greatest [`ah_account_limits::merge_key`]: an incoming observation whose
//! key is greater replaces the row whole, so the row never mixes the fields
//! of two observations, and the result does not depend on arrival order.
//! What is storage policy lives here:
//!
//! * **Deduplication** ([`AccountLimitStore::record_observation`]): an
//!   observation whose values equal the latest row's (the same
//!   `used_percent`, `used` and `status`, and `reset_at_ms` within
//!   [`DEDUP_RESET_TOLERANCE_MS`]) still takes the latest row when its key is
//!   greater, advancing its `observed_at_ms`, but it is appended to history
//!   only when the window's newest history row is at least
//!   [`HISTORY_DEDUP_PERIOD_MS`] older. Without this the proxy, which sees
//!   every response, would write one history row per LLM response.
//! * **Future rows** ([`ah_account_limits::is_future_skewed`]): an
//!   observation more than a minute in this database's future is kept in
//!   history with `future_skew = 1` and never becomes a latest row.
//! * **`local_seq`**: strictly increasing per observing device. A local
//!   observation is numbered in the transaction that stores it.
//! * **Idempotency**: `observation_id` is unique per organization, so a
//!   replayed observation is stored once.
//!
//! History is bounded only by deduplication until milestone AL18 adds
//! retention tiers; [`AccountLimitStore::history`] is a plain bounded read.
//!
//! Concurrency: each write is one transaction whose first statement is a
//! write on the window's (or the facts') row, so on SQLite it takes the
//! writer lock up front (State-Persistence.md, "A transaction that will
//! write must write first") and on PostgreSQL it locks the row when it
//! exists. Two first observations of one window, or two concurrent
//! numberings of one device's `local_seq`, collide on a unique key on
//! PostgreSQL; the losing transaction is rolled back and retried from the
//! start, up to [`WRITE_ATTEMPTS`] times.
//!
//! Times are Unix milliseconds, supplied by the caller.
//!
//! A store made with [`AccountLimitStore::for_database`] announces each
//! write that changed something to the database's change notification
//! (`crate::account_limit_changes`, milestone AL3), which the dashboard's
//! SSE stream subscribes to.

use ah_account_limits::{
    CollectorOutcome, CredentialFacts, CredentialKindFact, LimitProvider, LimitSource,
    ObservationId, RefreshUrgencyFact, ResetBasis, SignedInState, VerifyResultFact, WindowKind,
    WindowObservation, WindowStatus, WindowValues, facts_replace, is_future_skewed, replaces,
};
use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::{portable, portable_conn};

/// Two observations whose `reset_at_ms` differ by at most this much carry
/// the same reset time for deduplication (spec: "± 60 s").
pub const DEDUP_RESET_TOLERANCE_MS: i64 = 60_000;

/// A duplicate observation is still appended to history when the window's
/// newest history row is at least this much older than it (10 minutes).
pub const HISTORY_DEDUP_PERIOD_MS: i64 = 10 * 60_000;

/// The most rows one [`AccountLimitStore::history`] read returns.
pub const HISTORY_READ_LIMIT: i64 = 5_000;

/// How many times a write is attempted when it loses a unique-key race.
pub const WRITE_ATTEMPTS: usize = 5;

/// Identifies one window of one account (within an organization).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowKey<'a> {
    /// `<agent>:<name>`.
    pub account_id: &'a str,
    /// The window's period.
    pub window_kind: WindowKind,
    /// `""` for the account-wide window.
    pub scope: &'a str,
}

impl<'a> WindowKey<'a> {
    /// The window `values` belongs to.
    pub fn of(values: &'a WindowValues) -> Self {
        Self {
            account_id: &values.account_id,
            window_kind: values.window_kind,
            scope: &values.scope,
        }
    }
}

/// A latest-window row.
#[derive(Debug, Clone, PartialEq)]
pub struct LatestWindowRow {
    /// The values of the observation with the greatest merge key.
    pub values: WindowValues,
    /// When the row was last written.
    pub updated_at_ms: i64,
}

/// A stored history row.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitObservationRow {
    /// The observation.
    pub observation: WindowObservation,
    /// The observing device's sequence number.
    pub local_seq: i64,
    /// When this database stored it.
    pub received_at_ms: i64,
    /// Whether it lay more than a minute in this database's future when it
    /// was stored (it never became a latest row).
    pub future_skew: bool,
}

/// What [`AccountLimitStore::record_observation`] did to the latest row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatestChange {
    /// The window had no row; the observation became it.
    Inserted,
    /// The observation won the merge and replaced the row.
    Replaced,
    /// The observation won the merge and carried the row's values: in
    /// effect only the row's `observed_at_ms` (and provenance) advanced.
    Refreshed,
    /// The row won the merge and is unchanged.
    Kept,
    /// The observation lies in this database's future (`future_skew`) and is
    /// not a merge candidate; the row is unchanged.
    HeldBack,
}

/// The result of [`AccountLimitStore::record_observation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordOutcome {
    /// An observation with this id was already in history; nothing changed.
    AlreadyRecorded,
    /// The observation was processed.
    Recorded {
        /// What happened to the latest row.
        latest: LatestChange,
        /// The `local_seq` of the appended history row, or `None` when
        /// deduplication kept it out of history.
        appended_local_seq: Option<i64>,
    },
}

/// What [`AccountLimitStore::record_import`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Window observations stored for the first time.
    pub windows_recorded: usize,
    /// Window observations already in history (a re-run).
    pub windows_already_recorded: usize,
    /// Credential-facts rows written.
    pub facts_written: usize,
    /// Credential-facts rows left as they were (an equal or newer row exists).
    pub facts_unchanged: usize,
}

/// Scheduler bookkeeping of one collector for one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectorStateRow {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The collector id (`anthropic.oauth_usage`, …).
    pub collector: String,
    /// When the collector is next due.
    pub next_due_at_ms: Option<i64>,
    /// The last attempt.
    pub last_attempt_at_ms: Option<i64>,
    /// The last success.
    pub last_success_at_ms: Option<i64>,
    /// Failures since the last success.
    pub consecutive_failures: i64,
    /// No attempt before this time.
    pub backoff_until_ms: Option<i64>,
    /// The last attempt's outcome.
    pub last_outcome: Option<CollectorOutcome>,
    /// A typed error code, never a provider response body.
    pub last_error_code: Option<String>,
    /// What the collector's last run had refused locally, by host and path
    /// template (the agent-screen collector's collection mode; milestone
    /// AL19). Empty for every other collector.
    pub refused_requests: Vec<ah_account_limits::RefusedRequest>,
    /// The id of the known variant the collector's last parsed answer
    /// matched, or `unknown` when none did (spec § Collector health,
    /// "Variant recognition", rule 6; milestone AL24). `None` until a run
    /// parsed an answer. A registry variant id, never text of an answer.
    pub last_variant: Option<String>,
    /// The fallback exercise's bookkeeping of this collector (milestone
    /// AL23): set only on a fallback that an exercise ran.
    pub exercise: CollectorExerciseState,
    /// When the row was last written.
    pub updated_at_ms: i64,
}

/// The fallback exercise's columns of a collector state row
/// (`specs/Account-Limits-Dashboard.md` § Collector health, "Fallback
/// exercise"; milestone AL23).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectorExerciseState {
    /// `agree` or `disagree`; `None` until an exercise of the collector read
    /// an answer.
    pub last_outcome: Option<ah_account_limits::exercise::ExerciseOutcome>,
    /// When the collector was last exercised, whatever the outcome.
    pub last_at_ms: Option<i64>,
    /// Consecutive disagreements; an agreement resets it.
    pub consecutive_disagreements: i64,
    /// The collector id whose reading the last exercise was compared with.
    pub last_primary: Option<String>,
}

impl CollectorExerciseState {
    /// The primary collector the dashboard names ("disagrees with
    /// <primary>") once the fallback disagreed
    /// [`ah_account_limits::exercise::DISAGREEMENTS_SHOWN`] times in a row.
    pub fn disagrees_with(&self) -> Option<&str> {
        (self.consecutive_disagreements >= ah_account_limits::exercise::DISAGREEMENTS_SHOWN)
            .then_some(self.last_primary.as_deref())
            .flatten()
    }
}

/// A device's ingest progress on this database (`account_limit_sync_devices`,
/// milestone AL15): written by the ingest route with each batch of the
/// device's observations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIngestProgress {
    /// The device (from its credential, never from a payload).
    pub device_id: String,
    /// The highest `local_seq` of the device's observations stored here.
    pub last_ingested_local_seq: i64,
    /// The smoothed clock skew of the device, this database's clock minus
    /// the device's, in milliseconds.
    pub clock_skew_ms: i64,
    /// The last batch's arrival.
    pub last_seen_at_ms: Option<i64>,
}

/// Store over the account limits tables.
pub struct AccountLimitStore<'a> {
    pool: &'a AnyPool,
    /// Where successful writes are announced, for a store over a
    /// [`crate::Database`] ([`AccountLimitStore::for_database`]).
    changes: Option<&'a crate::AccountLimitChanges>,
}

const VALUE_COLUMNS: &str = "account_id, agent, limit_provider, window_kind, scope, label, \
     used_percent, used, limit_value, unit, status, reset_at_ms, window_seconds, observed_at_ms, \
     source, source_detail, device_id, observation_id";

const FACTS_COLUMNS: &str = "account_id, device_id, signed_in, credential_kind, \
     access_expires_at_ms, refresh_expires_at_ms, issued_token_expires_at_ms, \
     session_expires_at_ms, plan_tier, last_verified_at_ms, last_verify_result, \
     refresh_urgency, factors_json, observed_at_ms, source, observation_id";

const COLLECTOR_COLUMNS: &str = "account_id, collector, next_due_at_ms, last_attempt_at_ms, \
     last_success_at_ms, consecutive_failures, backoff_until_ms, last_outcome, \
     last_error_code, updated_at_ms, refused_requests, last_variant, last_exercise_outcome, \
     last_exercise_at_ms, exercise_disagreements, last_exercise_primary";

/// Whether `variant` may be stored as `last_variant`: the breakage
/// registry's variant grammar `^[a-z][a-z0-9_]{0,23}$`, `unknown` included.
/// The column holds identifiers only, so nothing else is written.
fn storable_variant(variant: &str) -> bool {
    variant == ah_account_limits::variants::UNKNOWN_VARIANT
        || ah_account_limits::variants::is_variant_id(variant)
}

/// The largest `refused_requests` list stored: a run refusing more distinct
/// requests keeps the most frequent ones.
pub const MAX_REFUSED_REQUESTS: usize = 32;

/// `refused_requests` as stored: `NULL` for none, else a JSON array.
fn refused_requests_json(refused: &[ah_account_limits::RefusedRequest]) -> Result<Option<String>> {
    if refused.is_empty() {
        return Ok(None);
    }
    let mut refused = refused.to_vec();
    refused.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.cmp(b)));
    refused.truncate(MAX_REFUSED_REQUESTS);
    serde_json::to_string(&refused)
        .map(Some)
        .map_err(|error| crate::Error::generic(format!("account limits refused_requests: {error}")))
}

/// A stored `refused_requests` value.
fn refused_requests_of(stored: Option<String>) -> Result<Vec<ah_account_limits::RefusedRequest>> {
    match stored {
        None => Ok(Vec::new()),
        Some(text) => serde_json::from_str(&text).map_err(|error| {
            crate::Error::generic(format!("account limits refused_requests row: {error}"))
        }),
    }
}

/// Map a model parse error of a stored value to a store error.
fn stored<T>(result: std::result::Result<T, ah_account_limits::ModelError>) -> Result<T> {
    result.map_err(|error| crate::Error::generic(format!("account limits row: {error}")))
}

fn optional<T>(
    value: Option<String>,
    parse: impl Fn(&str) -> std::result::Result<T, ah_account_limits::ModelError>,
) -> Result<Option<T>> {
    value.as_deref().map(|text| stored(parse(text))).transpose()
}

fn window_values(row: &sqlx::any::AnyRow) -> Result<WindowValues> {
    Ok(WindowValues {
        account_id: row.try_get("account_id")?,
        agent: row.try_get("agent")?,
        limit_provider: stored(LimitProvider::parse(
            &row.try_get::<String, _>("limit_provider")?,
        ))?,
        window_kind: stored(WindowKind::parse(&row.try_get::<String, _>("window_kind")?))?,
        scope: row.try_get("scope")?,
        label: row.try_get("label")?,
        used_percent: row.try_get("used_percent")?,
        used: row.try_get("used")?,
        limit_value: row.try_get("limit_value")?,
        unit: row.try_get("unit")?,
        status: stored(WindowStatus::parse(&row.try_get::<String, _>("status")?))?,
        reset_at_ms: row.try_get("reset_at_ms")?,
        window_seconds: row.try_get("window_seconds")?,
        observed_at_ms: row.try_get("observed_at_ms")?,
        source: stored(LimitSource::parse(&row.try_get::<String, _>("source")?))?,
        source_detail: row.try_get("source_detail")?,
        device_id: row.try_get("device_id")?,
        observation_id: stored(ObservationId::parse(
            &row.try_get::<String, _>("observation_id")?,
        ))?,
    })
}

fn latest_row(row: &sqlx::any::AnyRow) -> Result<LatestWindowRow> {
    Ok(LatestWindowRow {
        values: window_values(row)?,
        updated_at_ms: row.try_get("updated_at_ms")?,
    })
}

fn observation_row(row: &sqlx::any::AnyRow) -> Result<LimitObservationRow> {
    Ok(LimitObservationRow {
        observation: WindowObservation {
            values: window_values(row)?,
            observed_at_raw_ms: row.try_get("observed_at_raw_ms")?,
            reset_basis: stored(ResetBasis::parse(&row.try_get::<String, _>("reset_basis")?))?,
        },
        local_seq: row.try_get("local_seq")?,
        received_at_ms: row.try_get("received_at_ms")?,
        future_skew: row.try_get::<i64, _>("future_skew")? != 0,
    })
}

fn facts_row(row: &sqlx::any::AnyRow) -> Result<CredentialFacts> {
    Ok(CredentialFacts {
        account_id: row.try_get("account_id")?,
        device_id: row.try_get("device_id")?,
        signed_in: stored(SignedInState::parse(
            &row.try_get::<String, _>("signed_in")?,
        ))?,
        credential_kind: optional(row.try_get("credential_kind")?, CredentialKindFact::parse)?,
        access_expires_at_ms: row.try_get("access_expires_at_ms")?,
        refresh_expires_at_ms: row.try_get("refresh_expires_at_ms")?,
        issued_token_expires_at_ms: row.try_get("issued_token_expires_at_ms")?,
        session_expires_at_ms: row.try_get("session_expires_at_ms")?,
        plan_tier: row.try_get("plan_tier")?,
        last_verified_at_ms: row.try_get("last_verified_at_ms")?,
        last_verify_result: optional(row.try_get("last_verify_result")?, VerifyResultFact::parse)?,
        refresh_urgency: optional(row.try_get("refresh_urgency")?, RefreshUrgencyFact::parse)?,
        factors: stored(CredentialFacts::parse_factors_json(
            &row.try_get::<String, _>("factors_json")?,
        ))?,
        observed_at_ms: row.try_get("observed_at_ms")?,
        source: stored(LimitSource::parse(&row.try_get::<String, _>("source")?))?,
        observation_id: stored(ObservationId::parse(
            &row.try_get::<String, _>("observation_id")?,
        ))?,
    })
}

fn collector_row(row: &sqlx::any::AnyRow) -> Result<CollectorStateRow> {
    Ok(CollectorStateRow {
        account_id: row.try_get("account_id")?,
        collector: row.try_get("collector")?,
        next_due_at_ms: row.try_get("next_due_at_ms")?,
        last_attempt_at_ms: row.try_get("last_attempt_at_ms")?,
        last_success_at_ms: row.try_get("last_success_at_ms")?,
        consecutive_failures: row.try_get("consecutive_failures")?,
        backoff_until_ms: row.try_get("backoff_until_ms")?,
        last_outcome: optional(row.try_get("last_outcome")?, CollectorOutcome::parse)?,
        last_error_code: row.try_get("last_error_code")?,
        updated_at_ms: row.try_get("updated_at_ms")?,
        refused_requests: refused_requests_of(row.try_get("refused_requests")?)?,
        last_variant: row.try_get("last_variant")?,
        exercise: CollectorExerciseState {
            last_outcome: optional(row.try_get("last_exercise_outcome")?, |text: &str| {
                ah_account_limits::exercise::ExerciseOutcome::parse(text).ok_or_else(|| {
                    ah_account_limits::ModelError::UnknownValue {
                        what: "last_exercise_outcome",
                        value: text.to_string(),
                    }
                })
            })?,
            last_at_ms: row.try_get("last_exercise_at_ms")?,
            consecutive_disagreements: row.try_get("exercise_disagreements")?,
            last_primary: row.try_get("last_exercise_primary")?,
        },
    })
}

type AnyQuery<'q> = sqlx::query::Query<'q, sqlx::Any, sqlx::any::AnyArguments<'q>>;

/// Bind the 18 [`VALUE_COLUMNS`] in order.
fn bind_values<'q>(query: AnyQuery<'q>, values: &'q WindowValues) -> AnyQuery<'q> {
    query
        .bind(values.account_id.as_str())
        .bind(values.agent.as_str())
        .bind(values.limit_provider.as_str())
        .bind(values.window_kind.as_str())
        .bind(values.scope.as_str())
        .bind(values.label.as_deref())
        .bind(values.used_percent)
        .bind(values.used)
        .bind(values.limit_value)
        .bind(values.unit.as_deref())
        .bind(values.status.as_str())
        .bind(values.reset_at_ms)
        .bind(values.window_seconds)
        .bind(values.observed_at_ms)
        .bind(values.source.as_str())
        .bind(values.source_detail.as_deref())
        .bind(values.device_id.as_str())
        .bind(values.observation_id.as_str())
}

/// Whether `incoming` carries the same values as `current` under the
/// deduplication rule: equal `used_percent`, `used` and `status`, and
/// `reset_at_ms` within [`DEDUP_RESET_TOLERANCE_MS`] (or both unknown).
pub fn same_window_values(current: &WindowValues, incoming: &WindowValues) -> bool {
    let resets_match = match (current.reset_at_ms, incoming.reset_at_ms) {
        (None, None) => true,
        (Some(a), Some(b)) => a.abs_diff(b) <= DEDUP_RESET_TOLERANCE_MS.unsigned_abs(),
        _ => false,
    };
    current.used_percent == incoming.used_percent
        && current.used == incoming.used
        && current.status == incoming.status
        && resets_match
}

/// Whether `error` is a unique-key violation, the signal of a lost race that
/// a retry resolves.
fn is_unique_violation(error: &crate::Error) -> bool {
    matches!(
        error,
        crate::Error::Database(sqlx::Error::Database(database)) if database.is_unique_violation()
    )
}

/// A lost race detected without a database error (an insert that its
/// `ON CONFLICT DO NOTHING` swallowed).
fn lost_race(what: &str) -> crate::Error {
    crate::Error::Conflict(format!("concurrent first write of {what}; retrying"))
}

fn is_retryable(error: &crate::Error) -> bool {
    is_unique_violation(error) || matches!(error, crate::Error::Conflict(_))
}

impl<'a> AccountLimitStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            changes: None,
        }
    }

    /// A store over `database` whose writes are announced to the subscribers
    /// of its change notification ([`crate::Database::watch_account_limit_changes`]),
    /// so that the dashboard's SSE stream shows them at once. Writes through
    /// [`AccountLimitStore::new`] or another process are seen too, by the
    /// watcher, within about a second.
    pub fn for_database(database: &'a crate::Database) -> Self {
        Self {
            pool: database.pool(),
            changes: Some(database.account_limit_changes()),
        }
    }

    fn announce(&self, org_id: &str, account_id: &str) {
        if let Some(changes) = self.changes {
            changes.notify(org_id, account_id);
        }
    }

    /// Record one window observation of `org_id`, received at `now_ms`.
    ///
    /// * An observation whose id is already in history changes nothing
    ///   ([`RecordOutcome::AlreadyRecorded`]).
    /// * An observation more than a minute in the future is appended to
    ///   history with `future_skew = 1` and leaves the latest row alone
    ///   ([`LatestChange::HeldBack`]).
    /// * Otherwise the latest row is inserted, replaced, refreshed or kept by
    ///   the merge key ([`LatestChange`]), and the observation is appended to
    ///   history unless deduplication keeps it out.
    ///
    /// `local_seq` is `None` for an observation of this device (the store
    /// numbers it, [`AccountLimitStore::next_local_seq`]) and `Some` for one
    /// another device numbered (server ingest, AL15).
    pub async fn record_observation(
        &self,
        org_id: &str,
        observation: &WindowObservation,
        local_seq: Option<i64>,
        now_ms: i64,
    ) -> Result<RecordOutcome> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self.record_observation_once(org_id, observation, local_seq, now_ms).await {
                Err(error) if attempt < WRITE_ATTEMPTS && is_retryable(&error) => {
                    tracing::debug!(attempt, %error, "account limit write lost a race; retrying");
                }
                Ok(outcome) => {
                    if outcome != RecordOutcome::AlreadyRecorded {
                        self.announce(org_id, &observation.values.account_id);
                    }
                    return Ok(outcome);
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn record_observation_once(
        &self,
        org_id: &str,
        observation: &WindowObservation,
        local_seq: Option<i64>,
        now_ms: i64,
    ) -> Result<RecordOutcome> {
        let mut tx = self.pool.begin().await?;
        let outcome =
            record_observation_on(tx.as_mut(), org_id, observation, local_seq, now_ms).await?;
        tx.commit().await?;
        Ok(outcome)
    }

    /// Record a batch of window observations of `org_id`, received at
    /// `now_ms`, in **one** transaction (milestone AL15: the ingest route
    /// acknowledges a batch only once all of it is committed). Each
    /// observation is recorded as [`AccountLimitStore::record_observation`]
    /// records it, `local_seq` included (`None` numbers it as this device's).
    ///
    /// `device` is the progress of the device whose batch this is
    /// (`account_limit_sync_devices`), written in the same transaction: its
    /// `last_ingested_local_seq` only grows, and its smoothed clock skew is
    /// replaced. `None` writes no progress (the daemon's own device, whose
    /// clock is this database's).
    ///
    /// The outcomes are in the order of `observations`. A transaction that
    /// loses a unique-key race is rolled back and retried whole, up to
    /// [`WRITE_ATTEMPTS`] times, so a batch is never half stored.
    pub async fn record_batch(
        &self,
        org_id: &str,
        observations: &[(WindowObservation, Option<i64>)],
        device: Option<&DeviceIngestProgress>,
        now_ms: i64,
    ) -> Result<Vec<RecordOutcome>> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self.record_batch_once(org_id, observations, device, now_ms).await {
                Err(error) if attempt < WRITE_ATTEMPTS && is_retryable(&error) => {
                    tracing::debug!(attempt, %error, "account limit batch lost a race; retrying");
                }
                Ok(outcomes) => {
                    for ((observation, _), outcome) in observations.iter().zip(&outcomes) {
                        if *outcome != RecordOutcome::AlreadyRecorded {
                            self.announce(org_id, &observation.values.account_id);
                        }
                    }
                    return Ok(outcomes);
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn record_batch_once(
        &self,
        org_id: &str,
        observations: &[(WindowObservation, Option<i64>)],
        device: Option<&DeviceIngestProgress>,
        now_ms: i64,
    ) -> Result<Vec<RecordOutcome>> {
        let mut tx = self.pool.begin().await?;
        if let Some(device) = device {
            // Write first (the SQLite writer lock), as every write here does.
            write_device_progress_on(tx.as_mut(), org_id, device, now_ms).await?;
        }
        let mut outcomes = Vec::with_capacity(observations.len());
        for (observation, local_seq) in observations {
            outcomes.push(
                record_observation_on(tx.as_mut(), org_id, observation, *local_seq, now_ms).await?,
            );
        }
        tx.commit().await?;
        Ok(outcomes)
    }

    /// The ingest progress of `device_id` in `org_id`
    /// (`account_limit_sync_devices`), or `None` before its first batch.
    pub async fn device_ingest_progress(
        &self,
        org_id: &str,
        device_id: &str,
    ) -> Result<Option<DeviceIngestProgress>> {
        let sql = portable(
            self.pool,
            "SELECT device_id, last_ingested_local_seq, clock_skew_ms, last_seen_at_ms \
             FROM account_limit_sync_devices WHERE org_id = ? AND device_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(org_id).bind(device_id).fetch_optional(self.pool).await?;
        row.map(|row| {
            Ok(DeviceIngestProgress {
                device_id: row.try_get("device_id")?,
                last_ingested_local_seq: row.try_get("last_ingested_local_seq")?,
                clock_skew_ms: row.try_get("clock_skew_ms")?,
                last_seen_at_ms: row.try_get("last_seen_at_ms")?,
            })
        })
        .transpose()
    }

    /// Record the output of a one-time import (the `accounts.toml` snapshot,
    /// spec § What happens to the `accounts.toml` snapshot): every window
    /// observation, then every facts row. An import whose observation ids are
    /// derived from their content records nothing on a re-run.
    pub async fn record_import(
        &self,
        org_id: &str,
        windows: &[WindowObservation],
        facts: &[CredentialFacts],
        now_ms: i64,
    ) -> Result<ImportReport> {
        let mut report = ImportReport::default();
        for observation in windows {
            match self.record_observation(org_id, observation, None, now_ms).await? {
                RecordOutcome::AlreadyRecorded => report.windows_already_recorded += 1,
                RecordOutcome::Recorded { .. } => report.windows_recorded += 1,
            }
        }
        for row in facts {
            if self.upsert_credential_facts(org_id, row, now_ms).await? {
                report.facts_written += 1;
            } else {
                report.facts_unchanged += 1;
            }
        }
        Ok(report)
    }

    /// The latest window rows of `org_id`, of one account or of all, ordered
    /// by account, window kind and scope.
    pub async fn latest_windows(
        &self,
        org_id: &str,
        account_id: Option<&str>,
    ) -> Result<Vec<LatestWindowRow>> {
        let mut sql = format!(
            "SELECT {VALUE_COLUMNS}, updated_at_ms FROM account_limit_windows WHERE org_id = ?"
        );
        if account_id.is_some() {
            sql.push_str(" AND account_id = ?");
        }
        sql.push_str(" ORDER BY account_id, window_kind, scope");
        let sql = portable(self.pool, &sql).await?;
        let mut query = sqlx::query(&sql).bind(org_id);
        if let Some(account_id) = account_id {
            query = query.bind(account_id);
        }
        let rows = query.fetch_all(self.pool).await?;
        rows.iter().map(latest_row).collect()
    }

    /// The history of one window of `org_id`, oldest first: rows observed at
    /// or after `since_ms` (all when `None`), at most `limit` rows (capped at
    /// [`HISTORY_READ_LIMIT`]). `future_skew` rows are included and flagged.
    pub async fn history(
        &self,
        org_id: &str,
        window: WindowKey<'_>,
        since_ms: Option<i64>,
        limit: i64,
    ) -> Result<Vec<LimitObservationRow>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {VALUE_COLUMNS}, observed_at_raw_ms, reset_basis, local_seq, \
                   received_at_ms, future_skew \
                 FROM account_limit_observations \
                 WHERE org_id = ? AND account_id = ? AND window_kind = ? AND scope = ? \
                   AND observed_at_ms >= ? \
                 ORDER BY observed_at_ms, observation_id \
                 LIMIT ?"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(window.account_id)
            .bind(window.window_kind.as_str())
            .bind(window.scope)
            .bind(since_ms.unwrap_or(i64::MIN))
            .bind(limit.clamp(0, HISTORY_READ_LIMIT))
            .fetch_all(self.pool)
            .await?;
        rows.iter().map(observation_row).collect()
    }

    /// The next `local_seq` of `device_id` in `org_id`: one above the highest
    /// stored, 1 for a device with no history.
    pub async fn next_local_seq(&self, org_id: &str, device_id: &str) -> Result<i64> {
        let mut connection = self.pool.acquire().await?;
        next_local_seq_on(&mut connection, org_id, device_id).await
    }

    /// Store `facts` as the latest facts of its account on its device, unless
    /// the stored facts win the merge (`ah_account_limits::facts_replace`).
    /// Returns whether `facts` was stored.
    pub async fn upsert_credential_facts(
        &self,
        org_id: &str,
        facts: &CredentialFacts,
        now_ms: i64,
    ) -> Result<bool> {
        self.merge_credential_facts(org_id, &facts.account_id, &facts.device_id, now_ms, |_| {
            Some(facts.clone())
        })
        .await
    }

    /// Store what `merge` makes of the stored facts of `account_id` on
    /// `device_id` (`None` when there are none), inside the transaction that
    /// holds that row locked. A writer that changes some facts and keeps the
    /// rest (the refresh scheduler recording a plan tier or a sign-in
    /// verdict) therefore cannot overwrite a concurrent writer's change of
    /// the others (AL6's recomputation) with a copy it read earlier
    /// (milestone AL12b review). `merge` answers `None` to write nothing, and
    /// runs again when the write is retried. What it answers must be facts of
    /// `account_id` on `device_id`; they are stored unless the stored facts
    /// win the merge (`ah_account_limits::facts_replace`). Returns whether
    /// they were stored.
    pub async fn merge_credential_facts<F>(
        &self,
        org_id: &str,
        account_id: &str,
        device_id: &str,
        now_ms: i64,
        mut merge: F,
    ) -> Result<bool>
    where
        F: FnMut(Option<&CredentialFacts>) -> Option<CredentialFacts> + Send,
    {
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self
                .merge_credential_facts_once(org_id, account_id, device_id, now_ms, &mut merge)
                .await
            {
                Err(error) if attempt < WRITE_ATTEMPTS && is_retryable(&error) => {
                    tracing::debug!(attempt, %error, "credential facts write lost a race; retrying");
                }
                Ok(stored) => {
                    if stored {
                        self.announce(org_id, account_id);
                    }
                    return Ok(stored);
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn merge_credential_facts_once<F>(
        &self,
        org_id: &str,
        account_id: &str,
        device_id: &str,
        now_ms: i64,
        merge: &mut F,
    ) -> Result<bool>
    where
        F: FnMut(Option<&CredentialFacts>) -> Option<CredentialFacts> + Send,
    {
        let mut tx = self.pool.begin().await?;
        let lock = portable_conn(
            tx.as_mut(),
            "UPDATE account_credential_facts SET updated_at_ms = updated_at_ms \
             WHERE org_id = ? AND account_id = ? AND device_id = ?",
        );
        sqlx::query(&lock)
            .bind(org_id)
            .bind(account_id)
            .bind(device_id)
            .execute(tx.as_mut())
            .await?;
        let current_sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {FACTS_COLUMNS} FROM account_credential_facts \
                 WHERE org_id = ? AND account_id = ? AND device_id = ?"
            ),
        );
        let current = sqlx::query(&current_sql)
            .bind(org_id)
            .bind(account_id)
            .bind(device_id)
            .fetch_optional(tx.as_mut())
            .await?
            .as_ref()
            .map(facts_row)
            .transpose()?;
        let Some(facts) = merge(current.as_ref()) else {
            tx.commit().await?;
            return Ok(false);
        };
        if facts.account_id != account_id || facts.device_id != device_id {
            return Err(crate::Error::Generic(
                "merged credential facts name another account or device".to_string(),
            ));
        }
        let facts = &facts;
        if let Some(current) = &current {
            if !facts_replace(current, facts) {
                tx.commit().await?;
                return Ok(false);
            }
        }
        // One statement for both cases: the row is locked (or absent, in
        // which case a concurrent first insert makes ours a no-op that is
        // retried as a lost race).
        let upsert = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO account_credential_facts (org_id, {FACTS_COLUMNS}, updated_at_ms) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, account_id, device_id) DO {}",
                if current.is_some() {
                    "UPDATE SET signed_in = excluded.signed_in, \
                       credential_kind = excluded.credential_kind, \
                       access_expires_at_ms = excluded.access_expires_at_ms, \
                       refresh_expires_at_ms = excluded.refresh_expires_at_ms, \
                       issued_token_expires_at_ms = excluded.issued_token_expires_at_ms, \
                       session_expires_at_ms = excluded.session_expires_at_ms, \
                       plan_tier = excluded.plan_tier, \
                       last_verified_at_ms = excluded.last_verified_at_ms, \
                       last_verify_result = excluded.last_verify_result, \
                       refresh_urgency = excluded.refresh_urgency, \
                       factors_json = excluded.factors_json, \
                       observed_at_ms = excluded.observed_at_ms, source = excluded.source, \
                       observation_id = excluded.observation_id, \
                       updated_at_ms = excluded.updated_at_ms"
                } else {
                    "NOTHING"
                }
            ),
        );
        let factors_json = facts.factors_json();
        let written = sqlx::query(&upsert)
            .bind(org_id)
            .bind(facts.account_id.as_str())
            .bind(facts.device_id.as_str())
            .bind(facts.signed_in.as_str())
            .bind(facts.credential_kind.map(|kind| kind.as_str()))
            .bind(facts.access_expires_at_ms)
            .bind(facts.refresh_expires_at_ms)
            .bind(facts.issued_token_expires_at_ms)
            .bind(facts.session_expires_at_ms)
            .bind(facts.plan_tier.as_deref())
            .bind(facts.last_verified_at_ms)
            .bind(facts.last_verify_result.map(|result| result.as_str()))
            .bind(facts.refresh_urgency.map(|urgency| urgency.as_str()))
            .bind(factors_json.as_str())
            .bind(facts.observed_at_ms)
            .bind(facts.source.as_str())
            .bind(facts.observation_id.as_str())
            .bind(now_ms)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if written != 1 {
            return Err(lost_race("credential facts"));
        }
        tx.commit().await?;
        Ok(true)
    }

    /// The credential facts of `org_id`, of one account or of all, ordered
    /// by account and device.
    pub async fn credential_facts(
        &self,
        org_id: &str,
        account_id: Option<&str>,
    ) -> Result<Vec<CredentialFacts>> {
        let mut sql =
            format!("SELECT {FACTS_COLUMNS} FROM account_credential_facts WHERE org_id = ?");
        if account_id.is_some() {
            sql.push_str(" AND account_id = ?");
        }
        sql.push_str(" ORDER BY account_id, device_id");
        let sql = portable(self.pool, &sql).await?;
        let mut query = sqlx::query(&sql).bind(org_id);
        if let Some(account_id) = account_id {
            query = query.bind(account_id);
        }
        let rows = query.fetch_all(self.pool).await?;
        rows.iter().map(facts_row).collect()
    }

    /// The bookkeeping of `collector` for `account_id`, if any.
    pub async fn collector_state(
        &self,
        org_id: &str,
        account_id: &str,
        collector: &str,
    ) -> Result<Option<CollectorStateRow>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {COLLECTOR_COLUMNS} FROM account_limit_collector_state \
                 WHERE org_id = ? AND account_id = ? AND collector = ?"
            ),
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(account_id)
            .bind(collector)
            .fetch_optional(self.pool)
            .await?;
        row.as_ref().map(collector_row).transpose()
    }

    /// Every collector bookkeeping row of `org_id`, soonest due first (rows
    /// with no due time last).
    pub async fn collector_states(&self, org_id: &str) -> Result<Vec<CollectorStateRow>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {COLLECTOR_COLUMNS} FROM account_limit_collector_state \
                 WHERE org_id = ? \
                 ORDER BY CASE WHEN next_due_at_ms IS NULL THEN 1 ELSE 0 END, next_due_at_ms, \
                   account_id, collector"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(self.pool).await?;
        rows.iter().map(collector_row).collect()
    }

    /// Store `state`, replacing the previous bookkeeping of its collector and
    /// account.
    pub async fn upsert_collector_state(
        &self,
        org_id: &str,
        state: &CollectorStateRow,
    ) -> Result<()> {
        let sql = portable(
            self.pool,
            &format!(
                "INSERT INTO account_limit_collector_state (org_id, {COLLECTOR_COLUMNS}) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, account_id, collector) DO UPDATE SET \
                   next_due_at_ms = excluded.next_due_at_ms, \
                   last_attempt_at_ms = excluded.last_attempt_at_ms, \
                   last_success_at_ms = excluded.last_success_at_ms, \
                   consecutive_failures = excluded.consecutive_failures, \
                   backoff_until_ms = excluded.backoff_until_ms, \
                   last_outcome = excluded.last_outcome, \
                   last_error_code = excluded.last_error_code, \
                   updated_at_ms = excluded.updated_at_ms, \
                   refused_requests = excluded.refused_requests, \
                   last_variant = excluded.last_variant, \
                   last_exercise_outcome = excluded.last_exercise_outcome, \
                   last_exercise_at_ms = excluded.last_exercise_at_ms, \
                   exercise_disagreements = excluded.exercise_disagreements, \
                   last_exercise_primary = excluded.last_exercise_primary"
            ),
        )
        .await?;
        let refused_requests = refused_requests_json(&state.refused_requests)?;
        if state.last_variant.as_deref().is_some_and(|variant| !storable_variant(variant)) {
            return Err(crate::Error::generic(
                "account limits last_variant is not a variant id".to_string(),
            ));
        }
        sqlx::query(&sql)
            .bind(org_id)
            .bind(state.account_id.as_str())
            .bind(state.collector.as_str())
            .bind(state.next_due_at_ms)
            .bind(state.last_attempt_at_ms)
            .bind(state.last_success_at_ms)
            .bind(state.consecutive_failures)
            .bind(state.backoff_until_ms)
            .bind(state.last_outcome.map(|outcome| outcome.as_str()))
            .bind(state.last_error_code.as_deref())
            .bind(state.updated_at_ms)
            .bind(refused_requests)
            .bind(state.last_variant.as_deref())
            .bind(state.exercise.last_outcome.map(|outcome| outcome.as_str()))
            .bind(state.exercise.last_at_ms)
            .bind(state.exercise.consecutive_disagreements)
            .bind(state.exercise.last_primary.as_deref())
            .execute(self.pool)
            .await?;
        self.announce(org_id, &state.account_id);
        Ok(())
    }
}

/// Record one window observation on `conn`, inside the caller's transaction
/// ([`AccountLimitStore::record_observation`] and
/// [`AccountLimitStore::record_batch`] own the transaction). Its first
/// statement is a write, so on SQLite the transaction takes the writer lock
/// before it reads anything.
async fn record_observation_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    observation: &WindowObservation,
    local_seq: Option<i64>,
    now_ms: i64,
) -> Result<RecordOutcome> {
    let values = &observation.values;
    let key = WindowKey::of(values);
    // Write first: take the SQLite writer lock (and the PostgreSQL row
    // lock, when the row exists) before reading anything.
    let lock = portable_conn(
        &mut *conn,
        "UPDATE account_limit_windows SET updated_at_ms = updated_at_ms \
         WHERE org_id = ? AND account_id = ? AND window_kind = ? AND scope = ?",
    );
    sqlx::query(&lock)
        .bind(org_id)
        .bind(key.account_id)
        .bind(key.window_kind.as_str())
        .bind(key.scope)
        .execute(&mut *conn)
        .await?;

    let seen = portable_conn(
        &mut *conn,
        "SELECT 1 AS seen FROM account_limit_observations \
         WHERE org_id = ? AND observation_id = ?",
    );
    if sqlx::query(&seen)
        .bind(org_id)
        .bind(values.observation_id.as_str())
        .fetch_optional(&mut *conn)
        .await?
        .is_some()
    {
        return Ok(RecordOutcome::AlreadyRecorded);
    }

    let future_skew = is_future_skewed(values.observed_at_ms, now_ms);

    let current_sql = portable_conn(
        &mut *conn,
        &format!(
            "SELECT {VALUE_COLUMNS}, updated_at_ms FROM account_limit_windows \
             WHERE org_id = ? AND account_id = ? AND window_kind = ? AND scope = ?"
        ),
    );
    let current = sqlx::query(&current_sql)
        .bind(org_id)
        .bind(key.account_id)
        .bind(key.window_kind.as_str())
        .bind(key.scope)
        .fetch_optional(&mut *conn)
        .await?
        .as_ref()
        .map(latest_row)
        .transpose()?;

    let duplicate = !future_skew
        && current
            .as_ref()
            .is_some_and(|current| same_window_values(&current.values, values));
    let append = if duplicate {
        let newest_sql = portable_conn(
            &mut *conn,
            "SELECT MAX(observed_at_ms) AS newest FROM account_limit_observations \
             WHERE org_id = ? AND account_id = ? AND window_kind = ? AND scope = ? \
               AND future_skew = 0",
        );
        let newest: Option<i64> = sqlx::query(&newest_sql)
            .bind(org_id)
            .bind(key.account_id)
            .bind(key.window_kind.as_str())
            .bind(key.scope)
            .fetch_one(&mut *conn)
            .await?
            .try_get("newest")?;
        newest.is_none_or(|newest| {
            values.observed_at_ms.saturating_sub(newest) >= HISTORY_DEDUP_PERIOD_MS
        })
    } else {
        true
    };

    let appended_local_seq = if append {
        let local_seq = match local_seq {
            Some(local_seq) => local_seq,
            None => next_local_seq_on(&mut *conn, org_id, &values.device_id).await?,
        };
        let insert = portable_conn(
            &mut *conn,
            &format!(
                "INSERT INTO account_limit_observations \
                   (org_id, {VALUE_COLUMNS}, observed_at_raw_ms, reset_basis, local_seq, \
                    received_at_ms, future_skew) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
                         ?, ?, ?, ?, ?)"
            ),
        );
        bind_values(sqlx::query(&insert).bind(org_id), values)
            .bind(observation.observed_at_raw_ms)
            .bind(observation.reset_basis.as_str())
            .bind(local_seq)
            .bind(now_ms)
            .bind(i64::from(future_skew))
            .execute(&mut *conn)
            .await?;
        Some(local_seq)
    } else {
        None
    };

    let latest = match &current {
        _ if future_skew => LatestChange::HeldBack,
        None => {
            let insert = portable_conn(
                &mut *conn,
                &format!(
                    "INSERT INTO account_limit_windows (org_id, {VALUE_COLUMNS}, \
                       updated_at_ms) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (org_id, account_id, window_kind, scope) DO NOTHING"
                ),
            );
            let inserted = bind_values(sqlx::query(&insert).bind(org_id), values)
                .bind(now_ms)
                .execute(&mut *conn)
                .await?
                .rows_affected();
            if inserted != 1 {
                return Err(lost_race("an account limit window"));
            }
            LatestChange::Inserted
        }
        Some(current) if replaces(&current.values, values) => {
            // The whole row becomes the incoming observation, so the row
            // is always exactly one observation's values.
            let replace = portable_conn(
                &mut *conn,
                "UPDATE account_limit_windows SET agent = ?, limit_provider = ?, \
                   label = ?, used_percent = ?, used = ?, limit_value = ?, unit = ?, \
                   status = ?, reset_at_ms = ?, window_seconds = ?, observed_at_ms = ?, \
                   source = ?, source_detail = ?, device_id = ?, observation_id = ?, \
                   updated_at_ms = ? \
                 WHERE org_id = ? AND account_id = ? AND window_kind = ? AND scope = ?",
            );
            sqlx::query(&replace)
                .bind(values.agent.as_str())
                .bind(values.limit_provider.as_str())
                .bind(values.label.as_deref())
                .bind(values.used_percent)
                .bind(values.used)
                .bind(values.limit_value)
                .bind(values.unit.as_deref())
                .bind(values.status.as_str())
                .bind(values.reset_at_ms)
                .bind(values.window_seconds)
                .bind(values.observed_at_ms)
                .bind(values.source.as_str())
                .bind(values.source_detail.as_deref())
                .bind(values.device_id.as_str())
                .bind(values.observation_id.as_str())
                .bind(now_ms)
                .bind(org_id)
                .bind(key.account_id)
                .bind(key.window_kind.as_str())
                .bind(key.scope)
                .execute(&mut *conn)
                .await?;
            if duplicate {
                LatestChange::Refreshed
            } else {
                LatestChange::Replaced
            }
        }
        Some(_) => LatestChange::Kept,
    };

    Ok(RecordOutcome::Recorded {
        latest,
        appended_local_seq,
    })
}

/// Write a device's ingest progress on `conn` (inside the caller's
/// transaction): `last_ingested_local_seq` only grows; the clock skew and the
/// last contact are replaced.
async fn write_device_progress_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    device: &DeviceIngestProgress,
    now_ms: i64,
) -> Result<()> {
    let sql = portable_conn(
        conn,
        "INSERT INTO account_limit_sync_devices \
           (org_id, device_id, last_ingested_local_seq, clock_skew_ms, last_seen_at_ms, \
            updated_at_ms) \
         VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT (org_id, device_id) DO UPDATE SET \
           last_ingested_local_seq = CASE \
             WHEN excluded.last_ingested_local_seq > account_limit_sync_devices.last_ingested_local_seq \
             THEN excluded.last_ingested_local_seq \
             ELSE account_limit_sync_devices.last_ingested_local_seq END, \
           clock_skew_ms = excluded.clock_skew_ms, \
           last_seen_at_ms = excluded.last_seen_at_ms, \
           updated_at_ms = excluded.updated_at_ms",
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(device.device_id.as_str())
        .bind(device.last_ingested_local_seq.max(0))
        .bind(device.clock_skew_ms)
        .bind(device.last_seen_at_ms)
        .bind(now_ms)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// [`AccountLimitStore::next_local_seq`] on a borrowed connection, so the
/// recording transaction numbers and inserts atomically.
async fn next_local_seq_on(
    connection: &mut sqlx::AnyConnection,
    org_id: &str,
    device_id: &str,
) -> Result<i64> {
    let sql = portable_conn(
        connection,
        "SELECT MAX(local_seq) AS head FROM account_limit_observations \
         WHERE org_id = ? AND device_id = ?",
    );
    let head: Option<i64> = sqlx::query(&sql)
        .bind(org_id)
        .bind(device_id)
        .fetch_one(&mut *connection)
        .await?
        .try_get("head")?;
    head.unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| crate::Error::generic("account_limit_observations.local_seq overflowed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_account_limits::{LimitProvider, ObservationId};

    fn values(used_percent: Option<f64>, status: WindowStatus, reset: Option<i64>) -> WindowValues {
        WindowValues {
            account_id: "claude:work-a".into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: None,
            used_percent,
            used: None,
            limit_value: None,
            unit: None,
            status,
            reset_at_ms: reset,
            window_seconds: Some(18_000),
            observed_at_ms: 0,
            source: LimitSource::ProxyHeader,
            source_detail: None,
            device_id: "dev-a".into(),
            observation_id: ObservationId::derived(0, b"fixture"),
        }
    }

    #[test]
    fn duplicate_values_tolerate_a_minute_of_reset_drift_and_nothing_else() {
        let ok = WindowStatus::Ok;
        let base = values(Some(40.0), ok, Some(1_000_000));
        assert!(same_window_values(
            &base,
            &values(Some(40.0), ok, Some(1_060_000))
        ));
        assert!(same_window_values(
            &base,
            &values(Some(40.0), ok, Some(940_000))
        ));
        assert!(!same_window_values(
            &base,
            &values(Some(40.0), ok, Some(1_060_001))
        ));
        assert!(!same_window_values(
            &base,
            &values(Some(41.0), ok, Some(1_000_000))
        ));
        assert!(!same_window_values(
            &base,
            &values(Some(40.0), WindowStatus::Warning, Some(1_000_000))
        ));
        assert!(!same_window_values(&base, &values(Some(40.0), ok, None)));
        let unknown = WindowStatus::Unknown;
        assert!(same_window_values(
            &values(None, unknown, None),
            &values(None, unknown, None)
        ));
    }
}
