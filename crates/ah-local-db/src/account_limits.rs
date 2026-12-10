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
//!   synchronization progress: the server's per-device ingest progress
//!   (AL15) and the device binding of a named client (AL16); a device's
//!   cursor per server (AL16).
//! * `account_limit_device_rosters` and `account_limit_device_status`
//!   (migration `20261031000100_account_limit_hub_view`, milestone AL39): on a
//!   hub, the latest roster and the latest collector state, in-flight
//!   refreshes and refresh records each device pushed
//!   ([`AccountLimitStore::record_batch_with`], [`AccountLimitStore::roster_union`],
//!   [`AccountLimitStore::device_statuses`]).
//! * `account_limit_latest_bindings` (migration
//!   `20261124000100_account_limit_latest_bindings`, milestone EWS10): on a
//!   hub, the latest binding decision per account that a remote proxy pushed
//!   in its batch's `bindings`, one row per account, the newest `at_ms`
//!   winning ([`AccountLimitStore::record_batch_with`],
//!   [`AccountLimitStore::upsert_latest_binding`],
//!   [`AccountLimitStore::latest_bindings`]).
//! * **Device-side skew** (milestone AL16): on a device that synchronizes,
//!   its own observations (`local_seq` `None`) are corrected by the skew its
//!   server last acknowledged before they are merged, and
//!   [`AccountLimitStore::apply_acknowledged_skew`] moves and re-merges them
//!   when an acknowledgement changes it, so the device compares times on the
//!   server's clock, as the server does.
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
//!   `used_percent`, `used` and `status`, the banked-reset count (AL27), and `reset_at_ms` within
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
    CollectorOutcome, CredentialFacts, CredentialKindFact, FiveHourLimit, FiveHourMarker,
    FiveHourReading, FiveHourSignal, LimitProvider, LimitSource, ObservationId, RefreshUrgencyFact,
    ResetBasis, SignedInState, VerifyResultFact, WindowKind, WindowObservation, WindowStatus,
    WindowValues, facts_replace, five_hour_limit_state, is_future_skewed, replaces,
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

/// What [`AccountLimitStore::bind_device_client`] found (milestone AL16).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceClientBinding {
    /// The device id is bound to this client: by this call, or before.
    Bound,
    /// The device id is bound to another client, named here; the batch must
    /// be refused.
    BoundElsewhere(String),
    /// The client has bound another device id, named here: a named key is
    /// one device's identity (migration 20261025000400, AL16 review). The
    /// batch must be refused, and nothing was bound.
    ClientBoundToAnotherDevice(String),
}

/// How long a hub serves a device's in-flight refreshes after the device last
/// stated them (milestone AL39: two minutes). A device restates its running
/// refreshes while they run, so one that went away leaves no refresh "in
/// flight" for ever.
pub const REFRESHING_RESTATE_MS: i64 = 2 * 60_000;

/// One registry account of a device's roster, as a hub stores it
/// (`account_limit_device_rosters`, milestone AL39): names and agents only.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct DeviceRosterAccount {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The agent's canonical spelling.
    pub agent: String,
    /// The registry name.
    pub name: String,
    /// When the device's registry added it (Unix milliseconds), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
}

/// One device's latest status on a hub (`account_limit_device_status`,
/// milestone AL39): its collector rows, in-flight refreshes and refresh
/// records, each a JSON list in the REST contract's shape, which this crate
/// stores without interpreting (beyond that each is a list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceStatusRow {
    /// The device (from its credential, never from a payload).
    pub device_id: String,
    /// The collector rows, a JSON list.
    pub collectors_json: String,
    /// The in-flight refreshes, a JSON list. As read back
    /// ([`AccountLimitStore::device_statuses`]), `[]` once the status is
    /// older than [`REFRESHING_RESTATE_MS`].
    pub refreshing_json: String,
    /// The refresh records, a JSON list.
    pub last_refresh_json: String,
    /// When this database stored the status.
    pub received_at_ms: i64,
}

/// An account's latest binding decision as a hub stores it
/// (`account_limit_latest_bindings`, milestone EWS10;
/// `specs/Account-Limits-Dashboard.md` § "Push: every collection point to the
/// hub", "Bindings (EWS10 …)"): the reason, whether the weekly reset ordering
/// decided it, and when, as the reporting proxy recorded them. One row per
/// account; no account name beyond the id, no history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestBindingRow {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The proxy's decision reason (`policy`, `load_fallback`, …), at most
    /// [`LATEST_BINDING_REASON_MAX_LEN`] bytes.
    pub reason: String,
    /// Whether the weekly reset ordering decided the binding (MAS-AREQ7).
    pub reset_ordering_decided: bool,
    /// When the proxy bound the session, on its clock (Unix milliseconds).
    /// The newest wins ([`AccountLimitStore::upsert_latest_binding`]).
    pub at_ms: i64,
    /// The reporting proxy (`proxy:<token id>`), from its credential.
    pub device_id: String,
    /// When this database stored the row. Ignored on a write: the write's
    /// `now_ms` is stored.
    pub received_at_ms: i64,
}

/// The longest `reason` [`LatestBindingRow`] stores (the column's CHECK).
/// Reasons come from a fixed vocabulary; a longer one is not a reason.
pub const LATEST_BINDING_REASON_MAX_LEN: usize = 64;

/// The optional members of an ingested batch (milestone AL39), stored with
/// its observations in one transaction by [`AccountLimitStore::record_batch_with`].
#[derive(Debug, Clone, Copy, Default)]
pub struct BatchMembers<'a> {
    /// Credential facts, each already attributed to the sending device.
    pub facts: &'a [CredentialFacts],
    /// The sending device's roster, replacing its previous one whole.
    pub roster: Option<&'a [DeviceRosterAccount]>,
    /// The sending device's status, replacing its previous one whole. Its
    /// `received_at_ms` is ignored: the batch's `now_ms` is stored.
    pub device_status: Option<&'a DeviceStatusRow>,
    /// A proxy's latest binding per account (milestone EWS10), each
    /// replacing the account's stored row only when its `at_ms` is newer
    /// ([`AccountLimitStore::upsert_latest_binding`]). Each row's
    /// `device_id` is stored as given; its `received_at_ms` is ignored.
    pub bindings: &'a [LatestBindingRow],
    /// The device the roster and status belong to.
    pub device_id: &'a str,
}

/// A stored roster's accounts.
fn roster_of(json: &str) -> Result<Vec<DeviceRosterAccount>> {
    serde_json::from_str(json)
        .map_err(|error| crate::Error::generic(format!("account limits roster row: {error}")))
}

/// Whether `text` is a JSON list, the one shape the status columns hold.
fn is_json_list(text: &str) -> bool {
    matches!(
        serde_json::from_str::<serde_json::Value>(text),
        Ok(serde_json::Value::Array(_))
    )
}

/// Write `binding` as its account's latest in `org_id` inside the caller's
/// transaction, unless the stored row's `at_ms` is equal or newer (see
/// [`AccountLimitStore::upsert_latest_binding`]). Returns whether the row
/// was inserted or replaced.
async fn upsert_latest_binding_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    binding: &LatestBindingRow,
    now_ms: i64,
) -> Result<bool> {
    if binding.reason.is_empty() || binding.reason.len() > LATEST_BINDING_REASON_MAX_LEN {
        return Err(crate::Error::generic(format!(
            "a binding reason must be 1 to {LATEST_BINDING_REASON_MAX_LEN} bytes"
        )));
    }
    let sql = portable_conn(
        conn,
        "INSERT INTO account_limit_latest_bindings \
           (org_id, account_id, reason, reset_ordering_decided, at_ms, device_id, \
            received_at_ms, updated_at_ms) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (org_id, account_id) DO UPDATE SET \
           reason = excluded.reason, \
           reset_ordering_decided = excluded.reset_ordering_decided, \
           at_ms = excluded.at_ms, \
           device_id = excluded.device_id, \
           received_at_ms = excluded.received_at_ms, \
           updated_at_ms = excluded.updated_at_ms \
         WHERE excluded.at_ms > account_limit_latest_bindings.at_ms",
    );
    let result = sqlx::query(&sql)
        .bind(org_id)
        .bind(binding.account_id.as_str())
        .bind(binding.reason.as_str())
        .bind(i64::from(binding.reset_ordering_decided))
        .bind(binding.at_ms)
        .bind(binding.device_id.as_str())
        .bind(now_ms)
        .bind(now_ms)
        .execute(&mut *conn)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// A device's synchronization progress against one server
/// (`account_limit_sync_cursors`, milestone AL16).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncCursorRow {
    /// The server: its `[servers.<name>]` catalog name.
    pub server_id: String,
    /// The highest `local_seq` of this device the server acknowledged.
    pub last_acked_local_seq: i64,
    /// The `changed_since` of the next pull (the server's clock), or `None`
    /// before the first pull.
    pub last_pulled_cursor: Option<String>,
    /// The clock skew of the server's last acknowledgement (server clock
    /// minus this device's, milliseconds).
    pub clock_skew_ms: i64,
    /// The last successful exchange with the server (this device's clock).
    pub last_contact_at_ms: Option<i64>,
}

/// A latest-window row as a server serves it to a pulling device (milestone
/// AL16): the row and the `local_seq` its observation has in this database's
/// history, which is the observing device's own number, or `None` when the
/// observation took the row without a history row (a duplicate that
/// refreshed it).
#[derive(Debug, Clone, PartialEq)]
pub struct PulledWindowRow {
    /// The latest row.
    pub row: LatestWindowRow,
    /// Its observation's `local_seq`, when it is in history.
    pub local_seq: Option<i64>,
}

/// How many history rows of one window [`AccountLimitStore::apply_acknowledged_skew`]
/// re-merges, newest first: the latest row is the newest reading in every
/// case but a delayed batch, and a window has one history row per changed
/// reading or per ten minutes.
pub const REMERGE_CANDIDATES: i64 = 500;

/// History retention (spec § `account_limit_observations`, "Retention";
/// milestone AL18): every row observed less than this long ago is kept.
pub const HISTORY_FULL_RETENTION_MS: i64 = 48 * 60 * 60_000;

/// History retention: from [`HISTORY_FULL_RETENTION_MS`] to this age, the
/// last row of each hour of a window is kept.
pub const HISTORY_HOURLY_RETENTION_MS: i64 = 30 * 24 * 60 * 60_000;

/// History retention: from [`HISTORY_HOURLY_RETENTION_MS`] to this age, the
/// last row of each day of a window is kept; nothing older is.
pub const HISTORY_DAILY_RETENTION_MS: i64 = 180 * 24 * 60 * 60_000;

/// The width of an hourly retention bucket (UTC hours since the epoch).
const HOUR_BUCKET_MS: i64 = 60 * 60_000;

/// The width of a daily retention bucket (UTC days since the epoch).
const DAY_BUCKET_MS: i64 = 24 * HOUR_BUCKET_MS;

/// Which of this device's own history rows [`AccountLimitStore::prune_history`]
/// must keep because no server has acknowledged them yet (milestone AL18:
/// pruning must never drop an observation the sync worker has still to
/// push).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnsyncedHold<'a> {
    /// This database's own device id: the rows the sync worker pushes are
    /// the history rows of this device.
    pub own_device_id: &'a str,
    /// The `sync-server` this device pushes to (its cursor's `server_id`),
    /// when one is configured. While that server has no
    /// `account_limit_sync_cursors` row (its first exchange has not
    /// succeeded), every own row is unacknowledged and held, whatever other
    /// cursors (an enrollment's gateway) say; once it has one, the rows after
    /// the lowest `last_acked_local_seq` of all the device's cursors are.
    pub sync_server_id: Option<&'a str>,
}

/// How many prunable rows [`AccountLimitStore::prune_history`] selects at a
/// time: the memory one selection holds is bounded, and a selection that
/// came back full is followed by another.
const PRUNE_SELECT_LIMIT: usize = 20_000;

/// How many rows one pruning `DELETE` removes: each is a short write
/// statement of its own, so the proxy's writers on a SQLite daemon database
/// wait for one chunk at most, not for the whole pass.
const PRUNE_DELETE_CHUNK: usize = 500;

/// What one [`AccountLimitStore::prune_history`] pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// History rows deleted.
    pub deleted: u64,
}

/// The newer end of a history page ([`AccountLimitStore::history_page`]):
/// the rows ordered before `(observed_at_ms, before_observation_id)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryUntil<'a> {
    /// Only rows observed at or before this time (Unix milliseconds).
    pub observed_at_ms: i64,
    /// Of the rows observed at `observed_at_ms`, only those whose
    /// `observation_id` sorts before this one; `None`, none of them.
    pub before_observation_id: Option<&'a str>,
}

/// One page of a window's history ([`AccountLimitStore::history_page`]).
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryPage {
    /// Oldest first.
    pub rows: Vec<LimitObservationRow>,
    /// Whether older rows in the range were left out by the limit.
    pub truncated: bool,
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

/// Binding of a nullable `DOUBLE PRECISION` column (`used_percent`, `used`,
/// `limit_value`) that gives PostgreSQL the same parameter type for a NULL
/// as for a number.
///
/// sqlx-core 0.8.0 (`src/any/arguments.rs`, `AnyArguments::convert_into`)
/// swaps the two float kinds of a NULL: an `Any` NULL of `f64` (`Double`) is
/// bound as `Option<f32>` (`float4`), one of `f32` (`Real`) as `Option<f64>`
/// (`float8`). PostgreSQL types a prepared statement's parameters from its
/// first bind, and sqlx caches the statement per connection by its SQL text
/// alone, so a NULL bound first typed the parameter `real` and every later
/// 8-byte `f64` sent to that statement on that connection was refused
/// (`22P03`; issue
/// `issues/2026-10-26-a-null-used-percent-before-a-number-is-refused-on-postgresql.org`).
/// A NULL is therefore bound as `None::<f32>`, which the swap turns into a
/// `float8` NULL, and a number as `f64`; SQLite stores a NULL either way.
/// `test_a_null_number_before_a_number_is_stored_on_both_backends` fails on
/// PostgreSQL if a sqlx upgrade un-swaps the kinds, and this becomes a plain
/// `bind(value)` then.
trait BindNumber {
    fn bind_number(self, value: Option<f64>) -> Self;
}

impl BindNumber for AnyQuery<'_> {
    fn bind_number(self, value: Option<f64>) -> Self {
        match value {
            Some(value) => self.bind(value),
            None => self.bind(None::<f32>),
        }
    }
}

/// Bind the 18 [`VALUE_COLUMNS`] in order.
fn bind_values<'q>(query: AnyQuery<'q>, values: &'q WindowValues) -> AnyQuery<'q> {
    query
        .bind(values.account_id.as_str())
        .bind(values.agent.as_str())
        .bind(values.limit_provider.as_str())
        .bind(values.window_kind.as_str())
        .bind(values.scope.as_str())
        .bind(values.label.as_deref())
        .bind_number(values.used_percent)
        .bind_number(values.used)
        .bind_number(values.limit_value)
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
/// `reset_at_ms` within [`DEDUP_RESET_TOLERANCE_MS`] (or both unknown); and,
/// for the banked-reset row only, an equal `limit_value` (milestone AL27);
/// and, for a 5-hour-limit marker row only, an equal `label`, its verdict
/// (milestone AL48), so that a flip reaches the history and the other
/// devices at once; and a reading whose probe-ness differs (the setup-token
/// probe's `source_detail` tag against the proxy's) is never a duplicate, so
/// that every probe call reaches history, where the operator counts them
/// (`specs/Account-Limits-Dashboard.md` § "Counting probe calls"). Two probes
/// of equal values less than [`HISTORY_DEDUP_PERIOD_MS`] apart (a
/// `min-interval` under ten minutes, or two devices probing one account) are
/// still one history row, which that section says undercounts. The rule
/// appends at most one row per window per probe call and one per flip back to
/// the proxy.
///
/// The banked-reset count changes only in `limit_value`, and rarely (a reset
/// earned or spent), so a changed count is a new value: it reaches the
/// history, and the sync worker pushes it to other devices, at once. Every
/// other `limit_value` is left out on purpose. A credits balance can change
/// with every response (Codex's `x-codex-credits-balance` header rides each
/// one, and a pay-as-you-go balance falls with each call), so comparing it
/// would append one history row per LLM response, which is what this rule
/// exists to prevent. Such a balance still updates the latest row at once and
/// reaches history at the ten-minute period.
pub fn same_window_values(current: &WindowValues, incoming: &WindowValues) -> bool {
    let resets_match = match (current.reset_at_ms, incoming.reset_at_ms) {
        (None, None) => true,
        (Some(a), Some(b)) => a.abs_diff(b) <= DEDUP_RESET_TOLERANCE_MS.unsigned_abs(),
        _ => false,
    };
    current.used_percent == incoming.used_percent
        && current.used == incoming.used
        && (!ah_account_limits::is_reset_credits_window(current.window_kind, &current.scope)
            || current.limit_value == incoming.limit_value)
        && (!ah_account_limits::is_five_hour_limit_marker(current.window_kind, &current.scope)
            || current.label == incoming.label)
        && current.status == incoming.status
        && resets_match
        && ah_account_limits::is_probe_source_detail(current.source_detail.as_deref())
            == ah_account_limits::is_probe_source_detail(incoming.source_detail.as_deref())
}

/// The 5-hour limit of one account from its latest rows `windows` (milestone
/// AL48): [`five_hour_limit_state`] over its latest `api` and `page` markers
/// and its account-wide `rolling_5h` row, with that row's source (a header
/// reading cannot flip an `absent` verdict back unless it is limited). The
/// same derivation the REST server's account view (`ah-rest-server`
/// `handlers/account_limits.rs`, `five_hour_limit`) and account selection
/// (`ah-credentials` `account_limits/snapshot.rs`) apply, so the spend
/// breaker reads the 5-hour row exactly when every surface serves it.
fn five_hour_limit_of(windows: &[WindowValues]) -> FiveHourLimit {
    let marker = |signal: FiveHourSignal| {
        windows
            .iter()
            .filter_map(|window| {
                FiveHourMarker::of_row(
                    window.window_kind,
                    &window.scope,
                    window.label.as_deref(),
                    window.observed_at_ms,
                )
            })
            .filter(|(of, _)| *of == signal)
            .map(|(_, marker)| marker)
            .max_by_key(|marker| marker.observed_at_ms)
    };
    let five_hour_window = windows
        .iter()
        .find(|window| window.window_kind == WindowKind::Rolling5h && window.scope.is_empty())
        .map(FiveHourReading::of_values);
    five_hour_limit_state(
        marker(FiveHourSignal::UsageApi),
        marker(FiveHourSignal::UsagePage),
        five_hour_window,
    )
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

/// Whether `error` says a table does not exist (SQLite's "no such table",
/// PostgreSQL's `undefined_table`, SQLSTATE 42P01). The hub-view tables of
/// milestone AL39 are read by readers that never migrate (the CLI's offline
/// reading of a daemon database an older daemon last opened); such a
/// database has no roster and no device status.
fn is_missing_table(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Database(database) => {
            database.code().as_deref() == Some("42P01")
                || database.message().contains("no such table")
        }
        _ => false,
    }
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
    /// [`AccountLimitStore::new`] or another process are seen only on
    /// PostgreSQL, by the watcher, within about a second; on SQLite the
    /// daemon is the only writer and writes through this constructor.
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
        self.record_batch_with(
            org_id,
            observations,
            device,
            BatchMembers::default(),
            now_ms,
        )
        .await
    }

    /// [`AccountLimitStore::record_batch`], storing the batch's optional
    /// members (milestone AL39) in the same transaction: each credential
    /// facts row as its device's latest unless the stored facts win the
    /// facts' merge key (a replay is a no-op), the device's roster and its
    /// status, each replacing the device's previous one whole, and each
    /// binding (milestone EWS10) by the newest-`at_ms` rule of
    /// [`AccountLimitStore::upsert_latest_binding`]. Nothing of the batch is
    /// stored unless all of it is.
    pub async fn record_batch_with(
        &self,
        org_id: &str,
        observations: &[(WindowObservation, Option<i64>)],
        device: Option<&DeviceIngestProgress>,
        members: BatchMembers<'_>,
        now_ms: i64,
    ) -> Result<Vec<RecordOutcome>> {
        if let Some(status) = members.device_status {
            for list in [
                &status.collectors_json,
                &status.refreshing_json,
                &status.last_refresh_json,
            ] {
                if !is_json_list(list) {
                    return Err(crate::Error::generic(
                        "a device status column must be a JSON list".to_string(),
                    ));
                }
            }
        }
        let roster_json = members
            .roster
            .map(|roster| {
                serde_json::to_string(roster).map_err(|error| {
                    crate::Error::generic(format!("account limits roster: {error}"))
                })
            })
            .transpose()?;
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self
                .record_batch_once(
                    org_id,
                    observations,
                    device,
                    &members,
                    roster_json.as_deref(),
                    now_ms,
                )
                .await
            {
                Err(error) if attempt < WRITE_ATTEMPTS && is_retryable(&error) => {
                    tracing::debug!(attempt, %error, "account limit batch lost a race; retrying");
                }
                Ok((outcomes, facts_stored, bindings_stored)) => {
                    for ((observation, _), outcome) in observations.iter().zip(&outcomes) {
                        if *outcome != RecordOutcome::AlreadyRecorded {
                            self.announce(org_id, &observation.values.account_id);
                        }
                    }
                    for (facts, stored) in members.facts.iter().zip(&facts_stored) {
                        if *stored {
                            self.announce(org_id, &facts.account_id);
                        }
                    }
                    for (binding, stored) in members.bindings.iter().zip(&bindings_stored) {
                        if *stored {
                            self.announce(org_id, &binding.account_id);
                        }
                    }
                    // A roster or a status may change what is listed for any
                    // of its accounts.
                    let mut touched: std::collections::BTreeSet<&str> =
                        std::collections::BTreeSet::new();
                    for account in members.roster.unwrap_or_default() {
                        touched.insert(&account.account_id);
                    }
                    for account in &touched {
                        self.announce(org_id, account);
                    }
                    if members.device_status.is_some() {
                        // The status names its accounts only in its JSON;
                        // one notification asks every subscriber to re-read.
                        self.announce(org_id, "");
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
        members: &BatchMembers<'_>,
        roster_json: Option<&str>,
        now_ms: i64,
    ) -> Result<(Vec<RecordOutcome>, Vec<bool>, Vec<bool>)> {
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
        let mut facts_stored = Vec::with_capacity(members.facts.len());
        for facts in members.facts {
            let stored = merge_credential_facts_on(
                tx.as_mut(),
                org_id,
                &facts.account_id,
                &facts.device_id,
                now_ms,
                &mut |_| Some(facts.clone()),
            )
            .await?;
            facts_stored.push(stored);
        }
        let mut bindings_stored = Vec::with_capacity(members.bindings.len());
        for binding in members.bindings {
            bindings_stored
                .push(upsert_latest_binding_on(tx.as_mut(), org_id, binding, now_ms).await?);
        }
        if let Some(accounts_json) = roster_json {
            let sql = portable_conn(
                tx.as_mut(),
                "INSERT INTO account_limit_device_rosters \
                   (org_id, device_id, accounts_json, received_at_ms, updated_at_ms) \
                 VALUES (?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, device_id) DO UPDATE SET \
                   accounts_json = excluded.accounts_json, \
                   received_at_ms = excluded.received_at_ms, \
                   updated_at_ms = excluded.updated_at_ms",
            );
            sqlx::query(&sql)
                .bind(org_id)
                .bind(members.device_id)
                .bind(accounts_json)
                .bind(now_ms)
                .bind(now_ms)
                .execute(tx.as_mut())
                .await?;
        }
        if let Some(status) = members.device_status {
            let sql = portable_conn(
                tx.as_mut(),
                "INSERT INTO account_limit_device_status \
                   (org_id, device_id, collectors_json, refreshing_json, last_refresh_json, \
                    received_at_ms, updated_at_ms) \
                 VALUES (?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, device_id) DO UPDATE SET \
                   collectors_json = excluded.collectors_json, \
                   refreshing_json = excluded.refreshing_json, \
                   last_refresh_json = excluded.last_refresh_json, \
                   received_at_ms = excluded.received_at_ms, \
                   updated_at_ms = excluded.updated_at_ms",
            );
            sqlx::query(&sql)
                .bind(org_id)
                .bind(members.device_id)
                .bind(status.collectors_json.as_str())
                .bind(status.refreshing_json.as_str())
                .bind(status.last_refresh_json.as_str())
                .bind(now_ms)
                .bind(now_ms)
                .execute(tx.as_mut())
                .await?;
        }
        tx.commit().await?;
        Ok((outcomes, facts_stored, bindings_stored))
    }

    /// Store `binding` as the latest binding of its account in `org_id`
    /// (`account_limit_latest_bindings`, milestone EWS10), received at
    /// `now_ms`, in its own transaction. Returns whether the row changed.
    ///
    /// **The newest `at_ms` wins.** The row is inserted when the account has
    /// none, and replaced whole only when `binding.at_ms` is strictly greater
    /// than the stored `at_ms`. A record with an older or **equal** `at_ms`
    /// changes nothing: a replay of the stored record (the proxy resends what
    /// the hub did not acknowledge) is a no-op, and of two different records
    /// carrying one `at_ms` the first stored stays, so a retried batch never
    /// flips the row back and forth. The comparison is in the statement's
    /// `ON CONFLICT … DO UPDATE … WHERE`, so it is atomic against a
    /// concurrent write on both backends.
    pub async fn upsert_latest_binding(
        &self,
        org_id: &str,
        binding: &LatestBindingRow,
        now_ms: i64,
    ) -> Result<bool> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let result = async {
                let mut tx = self.pool.begin().await?;
                let changed =
                    upsert_latest_binding_on(tx.as_mut(), org_id, binding, now_ms).await?;
                tx.commit().await?;
                Ok::<_, crate::Error>(changed)
            }
            .await;
            match result {
                Err(error) if attempt < WRITE_ATTEMPTS && is_retryable(&error) => {
                    tracing::debug!(attempt, %error, "account binding write lost a race; retrying");
                }
                Ok(changed) => {
                    if changed {
                        self.announce(org_id, &binding.account_id);
                    }
                    return Ok(changed);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// The latest binding rows of `org_id` (milestone EWS10), of one account
    /// or of all, ordered by account. A database migrated before EWS10 has no
    /// binding table, and so no rows (a reader that never migrates, such as
    /// the CLI's offline reading, may open one).
    pub async fn latest_bindings(
        &self,
        org_id: &str,
        account_id: Option<&str>,
    ) -> Result<Vec<LatestBindingRow>> {
        let mut sql = "SELECT account_id, reason, reset_ordering_decided, at_ms, device_id, \
                       received_at_ms \
                       FROM account_limit_latest_bindings WHERE org_id = ?"
            .to_string();
        if account_id.is_some() {
            sql.push_str(" AND account_id = ?");
        }
        sql.push_str(" ORDER BY account_id");
        let sql = portable(self.pool, &sql).await?;
        let mut query = sqlx::query(&sql).bind(org_id);
        if let Some(account_id) = account_id {
            query = query.bind(account_id);
        }
        let rows = match query.fetch_all(self.pool).await {
            Ok(rows) => rows,
            Err(error) if is_missing_table(&error) => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        rows.iter()
            .map(|row| {
                Ok(LatestBindingRow {
                    account_id: row.try_get("account_id")?,
                    reason: row.try_get("reason")?,
                    reset_ordering_decided: row.try_get::<i64, _>("reset_ordering_decided")? != 0,
                    at_ms: row.try_get("at_ms")?,
                    device_id: row.try_get("device_id")?,
                    received_at_ms: row.try_get("received_at_ms")?,
                })
            })
            .collect()
    }

    /// The latest roster of `device_id` in `org_id`
    /// (`account_limit_device_rosters`, milestone AL39), or `None` when the
    /// device never sent one.
    pub async fn device_roster(
        &self,
        org_id: &str,
        device_id: &str,
    ) -> Result<Option<Vec<DeviceRosterAccount>>> {
        let sql = portable(
            self.pool,
            "SELECT accounts_json FROM account_limit_device_rosters \
             WHERE org_id = ? AND device_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(org_id).bind(device_id).fetch_optional(self.pool).await?;
        row.map(|row| roster_of(&row.try_get::<String, _>("accounts_json")?))
            .transpose()
    }

    /// The accounts a hub lists for `org_id` (milestone AL39; spec § "Which
    /// accounts the hub lists"): the union of every device's latest roster,
    /// ordered by account id, each with the earliest `created_at_ms` any
    /// roster states and the agent and name of the first roster that names
    /// it. `None` when no device has sent a roster (every device predates
    /// AL39): the hub then lists every account it holds rows for.
    /// A database migrated before AL39 has no roster table, and so no roster:
    /// `None` (a reader that never migrates, such as the CLI's offline reading,
    /// may open one).
    pub async fn roster_union(&self, org_id: &str) -> Result<Option<Vec<DeviceRosterAccount>>> {
        let sql = portable(
            self.pool,
            "SELECT accounts_json FROM account_limit_device_rosters \
             WHERE org_id = ? ORDER BY device_id",
        )
        .await?;
        let rows = match sqlx::query(&sql).bind(org_id).fetch_all(self.pool).await {
            Ok(rows) => rows,
            Err(error) if is_missing_table(&error) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if rows.is_empty() {
            return Ok(None);
        }
        let mut union: std::collections::BTreeMap<String, DeviceRosterAccount> =
            std::collections::BTreeMap::new();
        for row in &rows {
            for account in roster_of(&row.try_get::<String, _>("accounts_json")?)? {
                match union.get_mut(&account.account_id) {
                    Some(listed) => {
                        listed.created_at_ms = match (listed.created_at_ms, account.created_at_ms) {
                            (Some(a), Some(b)) => Some(a.min(b)),
                            (a, b) => a.or(b),
                        };
                    }
                    None => {
                        union.insert(account.account_id.clone(), account);
                    }
                }
            }
        }
        Ok(Some(union.into_values().collect()))
    }

    /// Every device's latest status in `org_id` (`account_limit_device_status`,
    /// milestone AL39), ordered by device, as served at `now_ms`: a status
    /// stored more than [`REFRESHING_RESTATE_MS`] before `now_ms` has its
    /// in-flight refreshes left out (`[]`), since the device stopped
    /// restating them; its collector rows and refresh records stay.
    /// A database migrated before AL39 has no status table: none.
    pub async fn device_statuses(&self, org_id: &str, now_ms: i64) -> Result<Vec<DeviceStatusRow>> {
        let sql = portable(
            self.pool,
            "SELECT device_id, collectors_json, refreshing_json, last_refresh_json, \
               received_at_ms \
             FROM account_limit_device_status WHERE org_id = ? ORDER BY device_id",
        )
        .await?;
        let rows = match sqlx::query(&sql).bind(org_id).fetch_all(self.pool).await {
            Ok(rows) => rows,
            Err(error) if is_missing_table(&error) => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        rows.iter()
            .map(|row| {
                let received_at_ms: i64 = row.try_get("received_at_ms")?;
                let refreshing_json: String =
                    if now_ms.saturating_sub(received_at_ms) > REFRESHING_RESTATE_MS {
                        "[]".to_string()
                    } else {
                        row.try_get("refreshing_json")?
                    };
                Ok(DeviceStatusRow {
                    device_id: row.try_get("device_id")?,
                    collectors_json: row.try_get("collectors_json")?,
                    refreshing_json,
                    last_refresh_json: row.try_get("last_refresh_json")?,
                    received_at_ms,
                })
            })
            .collect()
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

    /// Whether this database already holds a *different* observation of
    /// `device_id` under one of the `local_seq` numbers of `uploads` (each a
    /// `(local_seq, observation_id)` of an incoming batch), and if so the
    /// highest `local_seq` of the device it holds or has acknowledged
    /// (milestone AL16 review). A device that lost its database, or restored
    /// an older copy, numbers its observations from where that copy stopped,
    /// and its numbers collide with the ones this server already stores; the
    /// unique `(org_id, device_id, local_seq)` would refuse such a batch on
    /// every attempt. A replay (the same observation under the same number)
    /// is not a conflict.
    pub async fn local_seq_conflict(
        &self,
        org_id: &str,
        device_id: &str,
        uploads: &[(i64, &str)],
    ) -> Result<Option<i64>> {
        let (Some(low), Some(high)) = (
            uploads.iter().map(|(seq, _)| *seq).min(),
            uploads.iter().map(|(seq, _)| *seq).max(),
        ) else {
            return Ok(None);
        };
        let sql = portable(
            self.pool,
            "SELECT local_seq, observation_id FROM account_limit_observations \
             WHERE org_id = ? AND device_id = ? AND local_seq >= ? AND local_seq <= ?",
        )
        .await?;
        let stored: std::collections::HashMap<i64, String> = sqlx::query(&sql)
            .bind(org_id)
            .bind(device_id)
            .bind(low)
            .bind(high)
            .fetch_all(self.pool)
            .await?
            .iter()
            .map(|row| Ok((row.try_get("local_seq")?, row.try_get("observation_id")?)))
            .collect::<Result<_>>()?;
        let collides = uploads.iter().any(|(seq, observation_id)| {
            stored.get(seq).is_some_and(|stored| stored != observation_id)
        });
        if !collides {
            return Ok(None);
        }
        let head_sql = portable(
            self.pool,
            "SELECT MAX(local_seq) AS head FROM account_limit_observations \
             WHERE org_id = ? AND device_id = ?",
        )
        .await?;
        let head: Option<i64> = sqlx::query(&head_sql)
            .bind(org_id)
            .bind(device_id)
            .fetch_one(self.pool)
            .await?
            .try_get("head")?;
        let acknowledged = self
            .device_ingest_progress(org_id, device_id)
            .await?
            .map_or(0, |progress| progress.last_ingested_local_seq);
        Ok(Some(head.unwrap_or(0).max(acknowledged)))
    }

    /// Renumber this device's unacknowledged observations: move every history
    /// row of `device_id` numbered after `after_local_seq` (the server's last
    /// acknowledgement) above `resume_after_seq`, keeping their order
    /// (milestone AL16 review, a device's answer to a `local_seq_conflict`).
    /// Each row moves by the same offset, at least the device's own highest
    /// number, so every new number is above every number the device holds
    /// and no two rows ever share one, whatever order the database updates
    /// them in. The device's later observations are numbered after them.
    /// Returns the rows moved.
    pub async fn renumber_own_observations(
        &self,
        org_id: &str,
        device_id: &str,
        after_local_seq: i64,
        resume_after_seq: i64,
    ) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        let head_sql = portable_conn(
            tx.as_mut(),
            "SELECT MAX(local_seq) AS head FROM account_limit_observations \
             WHERE org_id = ? AND device_id = ?",
        );
        let head: Option<i64> = sqlx::query(&head_sql)
            .bind(org_id)
            .bind(device_id)
            .fetch_one(tx.as_mut())
            .await?
            .try_get("head")?;
        let offset = head.unwrap_or(0).max(resume_after_seq).max(0);
        let shift = portable_conn(
            tx.as_mut(),
            "UPDATE account_limit_observations SET local_seq = local_seq + ? \
             WHERE org_id = ? AND device_id = ? AND local_seq > ?",
        );
        let moved = sqlx::query(&shift)
            .bind(offset)
            .bind(org_id)
            .bind(device_id)
            .bind(after_local_seq.max(0))
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(moved)
    }

    /// Bind `device_id` of `org_id` to the client `client_name` (a named
    /// per-client API key) on the device's first batch, or check the binding
    /// a previous batch made (milestone AL16: the device identity of a REST
    /// credential). A device id is bound to one client for good, and a client
    /// to one device id (the AL16 review); a batch of another client naming
    /// the device, or of the client naming another device, is refused by the
    /// caller.
    pub async fn bind_device_client(
        &self,
        org_id: &str,
        device_id: &str,
        client_name: &str,
        now_ms: i64,
    ) -> Result<DeviceClientBinding> {
        let mut tx = self.pool.begin().await?;
        // Write first. A row written without a client (none exists for a
        // device id today, which only this route writes) takes the client.
        let bind = portable_conn(
            tx.as_mut(),
            "INSERT INTO account_limit_sync_devices \
               (org_id, device_id, last_ingested_local_seq, clock_skew_ms, last_seen_at_ms, \
                updated_at_ms, client_name) \
             VALUES (?, ?, 0, 0, NULL, ?, ?) \
             ON CONFLICT (org_id, device_id) DO UPDATE SET client_name = excluded.client_name \
             WHERE account_limit_sync_devices.client_name IS NULL",
        );
        let inserted = sqlx::query(&bind)
            .bind(org_id)
            .bind(device_id)
            .bind(now_ms)
            .bind(client_name)
            .execute(tx.as_mut())
            .await
            .map_err(crate::Error::from);
        match inserted {
            Ok(_) => {}
            // `account_limit_sync_devices_one_per_client` (migration
            // 20261025000400): the client has bound another device id. The
            // failed statement leaves nothing; the transaction is rolled back
            // and the client's device read outside it.
            Err(error) if is_unique_violation(&error) => {
                drop(tx);
                let other = portable(
                    self.pool,
                    "SELECT device_id FROM account_limit_sync_devices \
                     WHERE org_id = ? AND client_name = ?",
                )
                .await?;
                let bound: Option<String> = sqlx::query(&other)
                    .bind(org_id)
                    .bind(client_name)
                    .fetch_optional(self.pool)
                    .await?
                    .map(|row| row.try_get("device_id"))
                    .transpose()?;
                return Ok(DeviceClientBinding::ClientBoundToAnotherDevice(
                    bound.unwrap_or_default(),
                ));
            }
            Err(error) => return Err(error),
        }
        let read = portable_conn(
            tx.as_mut(),
            "SELECT client_name FROM account_limit_sync_devices \
             WHERE org_id = ? AND device_id = ?",
        );
        let bound: Option<String> = sqlx::query(&read)
            .bind(org_id)
            .bind(device_id)
            .fetch_one(tx.as_mut())
            .await?
            .try_get("client_name")?;
        tx.commit().await?;
        Ok(match bound {
            Some(bound) if bound != client_name => DeviceClientBinding::BoundElsewhere(bound),
            _ => DeviceClientBinding::Bound,
        })
    }

    /// This device's progress against `server_id` in `org_id`
    /// (`account_limit_sync_cursors`), or `None` before its first exchange.
    pub async fn sync_cursor(
        &self,
        org_id: &str,
        server_id: &str,
    ) -> Result<Option<SyncCursorRow>> {
        let sql = portable(
            self.pool,
            "SELECT server_id, last_acked_local_seq, last_pulled_cursor, clock_skew_ms, \
               last_contact_at_ms \
             FROM account_limit_sync_cursors WHERE org_id = ? AND server_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(org_id).bind(server_id).fetch_optional(self.pool).await?;
        row.map(|row| {
            Ok(SyncCursorRow {
                server_id: row.try_get("server_id")?,
                last_acked_local_seq: row.try_get("last_acked_local_seq")?,
                last_pulled_cursor: row.try_get("last_pulled_cursor")?,
                clock_skew_ms: row.try_get("clock_skew_ms")?,
                last_contact_at_ms: row.try_get("last_contact_at_ms")?,
            })
        })
        .transpose()
    }

    /// Write this device's progress against a server. `last_acked_local_seq`
    /// only grows, so a stale writer never makes the device push again what
    /// the server already holds twice over.
    pub async fn write_sync_cursor(
        &self,
        org_id: &str,
        cursor: &SyncCursorRow,
        now_ms: i64,
    ) -> Result<()> {
        let sql = portable(
            self.pool,
            "INSERT INTO account_limit_sync_cursors \
               (org_id, server_id, last_acked_local_seq, last_pulled_cursor, clock_skew_ms, \
                last_contact_at_ms, updated_at_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, server_id) DO UPDATE SET \
               last_acked_local_seq = CASE \
                 WHEN excluded.last_acked_local_seq > account_limit_sync_cursors.last_acked_local_seq \
                 THEN excluded.last_acked_local_seq \
                 ELSE account_limit_sync_cursors.last_acked_local_seq END, \
               last_pulled_cursor = excluded.last_pulled_cursor, \
               clock_skew_ms = excluded.clock_skew_ms, \
               last_contact_at_ms = excluded.last_contact_at_ms, \
               updated_at_ms = excluded.updated_at_ms",
        )
        .await?;
        sqlx::query(&sql)
            .bind(org_id)
            .bind(cursor.server_id.as_str())
            .bind(cursor.last_acked_local_seq.max(0))
            .bind(cursor.last_pulled_cursor.as_deref())
            .bind(cursor.clock_skew_ms)
            .bind(cursor.last_contact_at_ms)
            .bind(now_ms)
            .execute(self.pool)
            .await?;
        // RA-M1b S4b: the daemon is the only writer of these tables, so every write it
        // makes is announced, not discovered by a watcher. The sync worker wakes on its
        // own cursor write (and finds nothing to send); one notification asks every
        // subscriber to re-read, as for the rosters' and statuses' writes.
        self.announce(org_id, "");
        Ok(())
    }

    /// The history rows of `device_id` in `org_id` numbered after
    /// `after_local_seq`, in `local_seq` order, at most `limit`: what a
    /// device pushes next (milestone AL16). `future_skew` rows are included:
    /// the server decides on its own clock.
    pub async fn pending_uploads(
        &self,
        org_id: &str,
        device_id: &str,
        after_local_seq: i64,
        limit: i64,
    ) -> Result<Vec<LimitObservationRow>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {VALUE_COLUMNS}, observed_at_raw_ms, reset_basis, local_seq, \
                   received_at_ms, future_skew \
                 FROM account_limit_observations \
                 WHERE org_id = ? AND device_id = ? AND local_seq > ? \
                 ORDER BY local_seq \
                 LIMIT ?"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(device_id)
            .bind(after_local_seq)
            .bind(limit.clamp(0, HISTORY_READ_LIMIT))
            .fetch_all(self.pool)
            .await?;
        rows.iter().map(observation_row).collect()
    }

    /// Apply the clock skew a server acknowledged to this device's own
    /// observations numbered from `from_local_seq` on, and re-merge the
    /// windows they belong to (spec § Clock skew; milestone AL16), in one
    /// transaction.
    ///
    /// The server corrected the acknowledged batch with exactly this skew, so
    /// the device's rows of that batch take the times the server stored. Rows
    /// numbered after the batch, not yet pushed, take it as the best estimate
    /// until their own acknowledgement. Each row's correction is
    /// `observed_at_ms - observed_at_raw_ms`, so a relative reset moves by the
    /// change of correction and an absolute one stays (the provider's clock).
    /// A row is flagged `future_skew` against `now_ms` (this device's clock)
    /// corrected by the same skew.
    ///
    /// Each window is then re-merged from its history (the newest
    /// [`REMERGE_CANDIDATES`] rows that are not `future_skew`) and its latest
    /// row: another device's that has no history row, and this device's own
    /// refreshed reading (a duplicate that only refreshed the latest row,
    /// which the sync worker pushes as `refreshed`, AL16 review) unless it
    /// lies in the future of the corrected clock.
    pub async fn apply_acknowledged_skew(
        &self,
        org_id: &str,
        device_id: &str,
        from_local_seq: i64,
        clock_skew_ms: i64,
        now_ms: i64,
    ) -> Result<usize> {
        let correction = ah_account_limits::skew_correction(clock_skew_ms);
        let corrected_now = now_ms.saturating_add(correction);
        let mut tx = self.pool.begin().await?;
        // Write first (the SQLite writer lock).
        let shift = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE account_limit_observations SET \
                   reset_at_ms = CASE WHEN reset_basis = 'relative' AND reset_at_ms IS NOT NULL \
                     THEN reset_at_ms - (observed_at_ms - observed_at_raw_ms) + ? \
                     ELSE reset_at_ms END, \
                   observed_at_ms = observed_at_raw_ms + ?, \
                   future_skew = CASE WHEN observed_at_raw_ms + ? - ? > {tolerance} \
                     THEN 1 ELSE 0 END \
                 WHERE org_id = ? AND device_id = ? AND local_seq >= ?",
                tolerance = ah_account_limits::FUTURE_SKEW_TOLERANCE_MS,
            ),
        );
        let shifted = sqlx::query(&shift)
            .bind(correction)
            .bind(correction)
            .bind(correction)
            .bind(corrected_now)
            .bind(org_id)
            .bind(device_id)
            .bind(from_local_seq)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        let windows_sql = portable_conn(
            tx.as_mut(),
            "SELECT DISTINCT account_id, window_kind, scope FROM account_limit_observations \
             WHERE org_id = ? AND device_id = ? AND local_seq >= ?",
        );
        let windows: Vec<(String, String, String)> = sqlx::query(&windows_sql)
            .bind(org_id)
            .bind(device_id)
            .bind(from_local_seq)
            .fetch_all(tx.as_mut())
            .await?
            .iter()
            .map(|row| {
                Ok((
                    row.try_get("account_id")?,
                    row.try_get("window_kind")?,
                    row.try_get("scope")?,
                ))
            })
            .collect::<Result<_>>()?;
        let mut accounts = Vec::new();
        for (account_id, window_kind, scope) in &windows {
            let kind = stored(WindowKind::parse(window_kind))?;
            let key = WindowKey {
                account_id,
                window_kind: kind,
                scope,
            };
            if remerge_window_on(tx.as_mut(), org_id, key, device_id, now_ms, corrected_now).await?
            {
                accounts.push(account_id.clone());
            }
        }
        tx.commit().await?;
        accounts.dedup();
        for account_id in &accounts {
            self.announce(org_id, account_id);
        }
        Ok(usize::try_from(shifted).unwrap_or(usize::MAX))
    }

    /// The latest rows of `org_id` written after `changed_since_ms` (all when
    /// `None`), each with its observation's `local_seq` in this database's
    /// history: what a pulling device merges (milestone AL16).
    pub async fn pulled_windows(
        &self,
        org_id: &str,
        changed_since_ms: Option<i64>,
    ) -> Result<Vec<PulledWindowRow>> {
        let columns: Vec<String> =
            VALUE_COLUMNS.split(", ").map(|column| format!("w.{column}")).collect();
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {}, w.updated_at_ms, o.local_seq \
                 FROM account_limit_windows w \
                 LEFT JOIN account_limit_observations o \
                   ON o.org_id = w.org_id AND o.observation_id = w.observation_id \
                 WHERE w.org_id = ? AND w.updated_at_ms > ? \
                 ORDER BY w.account_id, w.window_kind, w.scope",
                columns.join(", ")
            ),
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(changed_since_ms.unwrap_or(i64::MIN))
            .fetch_all(self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                Ok(PulledWindowRow {
                    row: latest_row(row)?,
                    local_seq: row.try_get("local_seq")?,
                })
            })
            .collect()
    }

    /// This device's latest rows of `org_id` that no history row holds: a
    /// repeated reading of `device_id` refreshed them (deduplication keeps an
    /// unchanged reading out of history for ten minutes), so they have no
    /// `local_seq` and [`Self::pending_uploads`] never returns them. Each
    /// comes with the `local_seq` of the device's newest history row of its
    /// window (the reading it repeats), or `1` when it repeats another
    /// device's. What a synchronizing device sends as a batch's `refreshed`
    /// (milestone AL16 review), so the server's row is as new as the
    /// device's.
    pub async fn own_refreshed_windows(
        &self,
        org_id: &str,
        device_id: &str,
    ) -> Result<Vec<PulledWindowRow>> {
        let columns: Vec<String> =
            VALUE_COLUMNS.split(", ").map(|column| format!("w.{column}")).collect();
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {}, w.updated_at_ms, \
                   (SELECT MAX(h.local_seq) FROM account_limit_observations h \
                     WHERE h.org_id = w.org_id AND h.device_id = w.device_id \
                       AND h.account_id = w.account_id AND h.window_kind = w.window_kind \
                       AND h.scope = w.scope) AS local_seq \
                 FROM account_limit_windows w \
                 LEFT JOIN account_limit_observations o \
                   ON o.org_id = w.org_id AND o.observation_id = w.observation_id \
                 WHERE w.org_id = ? AND w.device_id = ? AND o.observation_id IS NULL \
                 ORDER BY w.account_id, w.window_kind, w.scope",
                columns.join(", ")
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).bind(device_id).fetch_all(self.pool).await?;
        rows.iter()
            .map(|row| {
                Ok(PulledWindowRow {
                    row: latest_row(row)?,
                    local_seq: Some(row.try_get::<Option<i64>, _>("local_seq")?.unwrap_or(1)),
                })
            })
            .collect()
    }

    /// Merge a latest row pulled from the server into this database (milestone
    /// AL16). Its times are on the server's clock already. With the
    /// `local_seq` the server's history holds, it is recorded as the
    /// observing device's observation (into history, deduplicated, and into
    /// the latest row by the merge key); without one it takes the latest row
    /// only, by the merge key, and adds no history row.
    pub async fn record_pulled_window(
        &self,
        org_id: &str,
        values: &WindowValues,
        local_seq: Option<i64>,
        now_ms: i64,
    ) -> Result<RecordOutcome> {
        let observation = WindowObservation {
            values: values.clone(),
            observed_at_raw_ms: values.observed_at_ms,
            reset_basis: ResetBasis::Absolute,
        };
        if let Some(local_seq) = local_seq {
            return self.record_observation(org_id, &observation, Some(local_seq), now_ms).await;
        }
        let mut attempt = 0;
        loop {
            attempt += 1;
            let result = async {
                let mut tx = self.pool.begin().await?;
                let outcome = merge_latest_only_on(tx.as_mut(), org_id, values, now_ms).await?;
                tx.commit().await?;
                Ok::<_, crate::Error>(outcome)
            }
            .await;
            match result {
                Err(error) if attempt < WRITE_ATTEMPTS && is_retryable(&error) => {}
                Ok(outcome) => {
                    if outcome != RecordOutcome::AlreadyRecorded {
                        self.announce(org_id, &values.account_id);
                    }
                    return Ok(outcome);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// The clock skew this database's own observations are corrected by: the
    /// skew of the server this device last exchanged with
    /// (`account_limit_sync_cursors`), `0` for a database with no cursor (a
    /// server, or a device with no `sync-server`). Milestone AL16.
    pub async fn own_clock_skew_ms(&self, org_id: &str) -> Result<i64> {
        let mut connection = self.pool.acquire().await?;
        own_clock_skew_on(&mut connection, org_id).await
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

    /// The primary window utilization of subscription account `account_id`
    /// of `org_id` at `now_ms`, which the spend circuit-breaker holds against
    /// `subscription_window_max_percent`
    /// (`specs/Spend-Circuit-Breakers.md` §"Precision and Accounting Rules",
    /// item 3).
    ///
    /// The primary window is the account's most used account-wide plan
    /// window: of its latest rows with scope `''` and a period kind
    /// (`rolling_5h`, `daily`, `weekly`, `monthly`), the highest
    /// `used_percent` as shown at `now_ms`
    /// ([`ah_account_limits::peak_used_percent`]: a rolled-over window reads
    /// 0). Per-model and per-feature windows, per-minute API windows,
    /// balances, overage and the proxy's load reports are not plan windows of
    /// the account and are left out. So is the `rolling_5h` row of an account
    /// whose 5-hour limit is `absent` ([`five_hour_limit_of`]): that row is
    /// superseded, kept in the store but read by nothing
    /// (`specs/Account-Limits-Dashboard.md` § "Accounts with no 5-hour limit",
    /// AL48), and the weekly window binds alone. `None` when no such window
    /// reports a percentage; the caller must not estimate one.
    pub async fn subscription_window_used_percent(
        &self,
        org_id: &str,
        account_id: &str,
        now_ms: i64,
    ) -> Result<Option<f64>> {
        let latest: Vec<WindowValues> = self
            .latest_windows(org_id, Some(account_id))
            .await?
            .into_iter()
            .map(|row| row.values)
            .collect();
        // The marker rows and the 5-hour row are among the account's latest
        // rows, so the state is derived from the same read.
        let five_hour_superseded = five_hour_limit_of(&latest).is_absent();
        let windows: Vec<WindowValues> = latest
            .into_iter()
            .filter(|window| {
                window.scope.is_empty()
                    && match window.window_kind {
                        WindowKind::Rolling5h => !five_hour_superseded,
                        WindowKind::Daily | WindowKind::Weekly | WindowKind::Monthly => true,
                        _ => false,
                    }
            })
            .collect();
        Ok(ah_account_limits::peak_used_percent(&windows, now_ms, None))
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

    /// One page of the history of one window of `org_id` (the history route,
    /// milestone AL18): the **newest** `limit` rows observed in
    /// `[since_ms, until_ms)` (unbounded where `None`), returned oldest
    /// first, and whether older rows of the range were left out. `limit` is
    /// clamped to `1..=`[`HISTORY_READ_LIMIT`]; the route refuses a larger
    /// one before it gets here. The newest rows, because a reader of a
    /// bounded history wants the recent end. An older page is read with
    /// `until` set to the first row's `(observed_at_ms, observation_id)`:
    /// the rows ordered before it, so a row that shares the first row's
    /// millisecond is neither skipped nor served twice. A bound without an
    /// id ([`HistoryUntil::before_observation_id`] `None`) excludes its whole
    /// millisecond. `future_skew` rows are included and flagged.
    pub async fn history_page(
        &self,
        org_id: &str,
        window: WindowKey<'_>,
        since_ms: Option<i64>,
        until: Option<HistoryUntil<'_>>,
        limit: i64,
    ) -> Result<HistoryPage> {
        let limit = limit.clamp(1, HISTORY_READ_LIMIT);
        let until_ms = until.map_or(i64::MAX, |until| until.observed_at_ms);
        // Every ULID sorts after "", so without an id no row of the bound's
        // own millisecond is included.
        let before_id = until.and_then(|until| until.before_observation_id).unwrap_or("");
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {VALUE_COLUMNS}, observed_at_raw_ms, reset_basis, local_seq, \
                   received_at_ms, future_skew \
                 FROM account_limit_observations \
                 WHERE org_id = ? AND account_id = ? AND window_kind = ? AND scope = ? \
                   AND observed_at_ms >= ? \
                   AND (observed_at_ms < ? OR (observed_at_ms = ? AND observation_id < ?)) \
                 ORDER BY observed_at_ms DESC, observation_id DESC \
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
            .bind(until_ms)
            .bind(until_ms)
            .bind(before_id)
            // One more than asked for tells whether the page is truncated.
            .bind(limit + 1)
            .fetch_all(self.pool)
            .await?;
        let mut rows: Vec<LimitObservationRow> =
            rows.iter().map(observation_row).collect::<Result<_>>()?;
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let truncated = rows.len() > limit;
        rows.truncate(limit);
        rows.reverse();
        Ok(HistoryPage { rows, truncated })
    }

    /// Prune the history of every organization in this database to the
    /// retention tiers (spec § `account_limit_observations`, "Retention";
    /// milestone AL18), at `now_ms`. Per window (`org_id`, `account_id`,
    /// `window_kind`, `scope`) it keeps:
    ///
    /// * every row observed less than [`HISTORY_FULL_RETENTION_MS`] (48 h)
    ///   ago, and every row in the future (a `future_skew` row);
    /// * up to [`HISTORY_HOURLY_RETENTION_MS`] (30 d), the last row of each
    ///   UTC hour;
    /// * up to [`HISTORY_DAILY_RETENTION_MS`] (180 d), the last row of each
    ///   UTC day;
    ///
    /// and nothing older. "Last" is by `observed_at_ms`, then
    /// `observation_id`, so the choice does not depend on arrival order.
    /// Whatever its age, a row is never pruned when the synchronization or
    /// merge rules still need it:
    ///
    /// * the row a window's latest row was set from (its `observation_id`):
    ///   a re-merge after a skew change (`apply_acknowledged_skew`) and the
    ///   pull (`pulled_windows`, which serves its `local_seq`) read it;
    /// * each device's highest `local_seq`: the next number of a device is
    ///   one above it ([`AccountLimitStore::next_local_seq`]), and the
    ///   server's `local_seq_conflict` answer names it, so pruning it would
    ///   hand out a number again;
    /// * with `hold`, this device's rows no server has acknowledged yet
    ///   (after the lowest `last_acked_local_seq` of its sync cursors, or
    ///   all of them while the configured [`UnsyncedHold::sync_server_id`]
    ///   has no cursor), while younger than [`HISTORY_DAILY_RETENTION_MS`]:
    ///   the sync worker pushes exactly those
    ///   ([`AccountLimitStore::pending_uploads`]), and a server prunes an
    ///   older row on arrival, so a cursor that never advances again (a
    ///   removed enrollment or `sync-server`) holds 180 days of rows at most.
    ///
    /// The prunable rows are selected by a read (under SQLite's WAL it blocks
    /// no writer), then deleted in chunks of [`PRUNE_DELETE_CHUNK`], each a
    /// short statement of its own that re-checks the latest-row protection.
    /// Returns how many rows were deleted.
    pub async fn prune_history(
        &self,
        now_ms: i64,
        hold: Option<UnsyncedHold<'_>>,
    ) -> Result<PruneReport> {
        let orgs: Vec<String> =
            sqlx::query("SELECT DISTINCT org_id FROM account_limit_observations")
                .fetch_all(self.pool)
                .await?
                .iter()
                .map(|row| row.try_get::<String, _>("org_id"))
                .collect::<std::result::Result<_, _>>()?;
        let mut report = PruneReport::default();
        for org_id in &orgs {
            report.deleted += self.prune_history_of(org_id, now_ms, hold).await?.deleted;
        }
        Ok(report)
    }

    /// [`AccountLimitStore::prune_history`] for one organization only.
    pub async fn prune_history_of(
        &self,
        org_id: &str,
        now_ms: i64,
        hold: Option<UnsyncedHold<'_>>,
    ) -> Result<PruneReport> {
        let held = match hold {
            Some(hold) => self
                .unacknowledged_floor(org_id, hold)
                .await?
                .map(|floor| (hold.own_device_id, floor)),
            None => None,
        };
        // Nothing is announced: no latest row changes, and the dashboard's
        // stream serves latest rows only.
        let mut report = PruneReport::default();
        loop {
            let doomed = self.prunable_rows(org_id, now_ms, held).await?;
            let mut deleted = 0;
            for chunk in doomed.chunks(PRUNE_DELETE_CHUNK) {
                deleted += self.delete_history_rows(org_id, chunk).await?;
                // Between two short write transactions, so a proxy writer
                // waiting on SQLite's lock goes first.
                tokio::task::yield_now().await;
            }
            report.deleted += deleted;
            // A full selection may have left more behind; one that deleted
            // nothing (every row was re-protected meanwhile) would only
            // select the same rows again.
            if doomed.len() < PRUNE_SELECT_LIMIT || deleted == 0 {
                return Ok(report);
            }
        }
    }

    /// The `local_seq` after which `hold`'s own rows of `org_id` are
    /// unacknowledged: `0` (every row) while the configured `sync-server`
    /// ([`UnsyncedHold::sync_server_id`]) has no cursor yet, else the lowest
    /// `last_acked_local_seq` of the device's sync cursors (each server it
    /// pushes to, an enrollment's gateway included), or `None` when nothing
    /// is pending.
    async fn unacknowledged_floor(
        &self,
        org_id: &str,
        hold: UnsyncedHold<'_>,
    ) -> Result<Option<i64>> {
        if let Some(server_id) = hold.sync_server_id {
            if self.sync_cursor(org_id, server_id).await?.is_none() {
                return Ok(Some(0));
            }
        }
        let sql = portable(
            self.pool,
            "SELECT MIN(last_acked_local_seq) AS floor FROM account_limit_sync_cursors \
             WHERE org_id = ?",
        )
        .await?;
        Ok(sqlx::query(&sql).bind(org_id).fetch_one(self.pool).await?.try_get("floor")?)
    }

    /// At most [`PRUNE_SELECT_LIMIT`] ids of `org_id`'s history rows the
    /// tiers and the protections of [`AccountLimitStore::prune_history`] let
    /// go at `now_ms`; `held` is `(own device, floor)` of the unacknowledged
    /// rows. A read: under SQLite's WAL it blocks no writer.
    async fn prunable_rows(
        &self,
        org_id: &str,
        now_ms: i64,
        held: Option<(&str, i64)>,
    ) -> Result<Vec<String>> {
        let full_cutoff = now_ms.saturating_sub(HISTORY_FULL_RETENTION_MS);
        let hourly_cutoff = now_ms.saturating_sub(HISTORY_HOURLY_RETENTION_MS);
        let daily_cutoff = now_ms.saturating_sub(HISTORY_DAILY_RETENTION_MS);
        // Only rows before the end of the UTC hour that holds the full
        // tier's cutoff are ranked: no younger row is ever pruned, and each
        // hour or day a pruned row's rank is taken in is then complete (an
        // hour up to that end is; a day that is not ends in that hour, and
        // its last ranked row is the last of that hour, kept anyway while it
        // is younger than 30 d). The full tier, most of a busy table, is
        // never sorted.
        let ranked_before = full_cutoff
            .div_euclid(HOUR_BUCKET_MS)
            .saturating_add(1)
            .saturating_mul(HOUR_BUCKET_MS);
        // The window functions rank each row within its window's hour and
        // day (integer division of a non-negative BIGINT is the floor on
        // both backends). The boundaries are strict ages: a row exactly
        // 48 h old is past the full tier. A device's highest number is read
        // from the `(org_id, device_id, local_seq)` unique index. Unacknowledged
        // own rows are held while younger than the daily tier's end: a
        // server that receives an older row prunes it on arrival, so a
        // cursor that never advances (a removed enrollment, a server that
        // went away) holds 180 days of rows, not all of them forever.
        let hold_clause = if held.is_some() {
            " AND NOT (device_id = ? AND local_seq > ? AND observed_at_ms > ?)"
        } else {
            ""
        };
        let sql = portable(
            self.pool,
            &format!(
                "SELECT observation_id FROM ( \
                   SELECT observation_id, observed_at_ms, device_id, local_seq, \
                     ROW_NUMBER() OVER ( \
                       PARTITION BY account_id, window_kind, scope, \
                         observed_at_ms / {HOUR_BUCKET_MS} \
                       ORDER BY observed_at_ms DESC, observation_id DESC) AS hour_rank, \
                     ROW_NUMBER() OVER ( \
                       PARTITION BY account_id, window_kind, scope, \
                         observed_at_ms / {DAY_BUCKET_MS} \
                       ORDER BY observed_at_ms DESC, observation_id DESC) AS day_rank \
                   FROM account_limit_observations \
                   WHERE org_id = ? AND observed_at_ms < ? \
                 ) ranked \
                 WHERE observed_at_ms <= ? \
                   AND NOT (observed_at_ms > ? AND hour_rank = 1) \
                   AND NOT (observed_at_ms > ? AND day_rank = 1) \
                   AND local_seq < ( \
                     SELECT MAX(same_device.local_seq) FROM account_limit_observations same_device \
                     WHERE same_device.org_id = ? AND same_device.device_id = ranked.device_id) \
                   AND observation_id NOT IN ( \
                     SELECT observation_id FROM account_limit_windows WHERE org_id = ?)\
                   {hold_clause} \
                 LIMIT {PRUNE_SELECT_LIMIT}"
            ),
        )
        .await?;
        let mut query = sqlx::query(&sql)
            .bind(org_id)
            .bind(ranked_before)
            .bind(full_cutoff)
            .bind(hourly_cutoff)
            .bind(daily_cutoff)
            .bind(org_id)
            .bind(org_id);
        if let Some((own_device_id, floor)) = held {
            query = query.bind(own_device_id).bind(floor).bind(daily_cutoff);
        }
        query
            .fetch_all(self.pool)
            .await?
            .iter()
            .map(|row| Ok(row.try_get::<String, _>("observation_id")?))
            .collect()
    }

    /// Delete the history rows `ids` of `org_id` in one short statement,
    /// except one a window's latest row was set from since they were
    /// selected (a re-merge after a skew change may move a latest row onto
    /// an older row). The other protections cannot change meanwhile: an
    /// acknowledgement only grows, and a new row only adds a higher number.
    async fn delete_history_rows(&self, org_id: &str, ids: &[String]) -> Result<u64> {
        let placeholders = vec!["?"; ids.len()].join(", ");
        let sql = portable(
            self.pool,
            &format!(
                "DELETE FROM account_limit_observations \
                 WHERE org_id = ? AND observation_id IN ({placeholders}) \
                   AND observation_id NOT IN ( \
                     SELECT observation_id FROM account_limit_windows WHERE org_id = ?)"
            ),
        )
        .await?;
        let mut query = sqlx::query(&sql).bind(org_id);
        for id in ids {
            query = query.bind(id.as_str());
        }
        Ok(query.bind(org_id).execute(self.pool).await?.rows_affected())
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
        let stored =
            merge_credential_facts_on(tx.as_mut(), org_id, account_id, device_id, now_ms, merge)
                .await?;
        tx.commit().await?;
        Ok(stored)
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

/// Store what `merge` makes of the stored facts of `account_id` on
/// `device_id`, inside the caller's transaction on `conn`
/// ([`AccountLimitStore::merge_credential_facts`], and the facts of an
/// ingested batch, milestone AL39). Its first statement is a write on the
/// facts' row, so on SQLite the transaction holds the writer lock before it
/// reads, and on PostgreSQL the row is locked when it exists. Returns whether
/// facts were stored; a lost first-insert race is an error the caller
/// retries.
async fn merge_credential_facts_on<F>(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    account_id: &str,
    device_id: &str,
    now_ms: i64,
    merge: &mut F,
) -> Result<bool>
where
    F: FnMut(Option<&CredentialFacts>) -> Option<CredentialFacts> + Send,
{
    let lock = portable_conn(
        &mut *conn,
        "UPDATE account_credential_facts SET updated_at_ms = updated_at_ms \
         WHERE org_id = ? AND account_id = ? AND device_id = ?",
    );
    sqlx::query(&lock)
        .bind(org_id)
        .bind(account_id)
        .bind(device_id)
        .execute(&mut *conn)
        .await?;
    let current_sql = portable_conn(
        &mut *conn,
        &format!(
            "SELECT {FACTS_COLUMNS} FROM account_credential_facts \
             WHERE org_id = ? AND account_id = ? AND device_id = ?"
        ),
    );
    let current = sqlx::query(&current_sql)
        .bind(org_id)
        .bind(account_id)
        .bind(device_id)
        .fetch_optional(&mut *conn)
        .await?
        .as_ref()
        .map(facts_row)
        .transpose()?;
    let Some(facts) = merge(current.as_ref()) else {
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
            return Ok(false);
        }
    }
    // One statement for both cases: the row is locked (or absent, in
    // which case a concurrent first insert makes ours a no-op that is
    // retried as a lost race).
    let upsert = portable_conn(
        &mut *conn,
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
        .execute(&mut *conn)
        .await?
        .rows_affected();
    if written != 1 {
        return Err(lost_race("credential facts"));
    }
    Ok(true)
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
    let key = WindowKey::of(&observation.values);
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

    // Milestone AL16 (spec § Clock skew): on a device that synchronizes, its
    // own observations are corrected by the skew its server last
    // acknowledged before they are merged with rows pulled from the server,
    // whose times are on the server's clock; and "the future" of this
    // database is its clock corrected the same way. A database with no sync
    // cursor (a server, a device with no `sync-server`) corrects by 0.
    let cursor_skew = own_cursor_skew_on(&mut *conn, org_id).await?;
    let correction = cursor_skew.map(ah_account_limits::skew_correction).unwrap_or(0);
    let now_on_server_clock = now_ms.saturating_add(correction);
    let corrected;
    let values = if local_seq.is_none() && cursor_skew.is_some() {
        corrected = with_correction(observation, correction);
        &corrected.values
    } else {
        &observation.values
    };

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

    let future_skew = is_future_skewed(values.observed_at_ms, now_on_server_clock);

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
                .bind_number(values.used_percent)
                .bind_number(values.used)
                .bind_number(values.limit_value)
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

/// `observation` with its correction (`observed_at_ms -
/// observed_at_raw_ms`) changed to `correction`: the observation time and a
/// relative reset move by the difference; an absolute reset is the
/// provider's clock and stays.
fn with_correction(observation: &WindowObservation, correction: i64) -> WindowObservation {
    let mut corrected = observation.clone();
    let delta = correction.saturating_sub(
        observation.values.observed_at_ms.saturating_sub(observation.observed_at_raw_ms),
    );
    corrected.values.observed_at_ms = observation.observed_at_raw_ms.saturating_add(correction);
    if observation.reset_basis == ResetBasis::Relative {
        corrected.values.reset_at_ms =
            observation.values.reset_at_ms.map(|reset| reset.saturating_add(delta));
    }
    corrected
}

/// [`AccountLimitStore::own_clock_skew_ms`] on a borrowed connection.
async fn own_clock_skew_on(conn: &mut sqlx::AnyConnection, org_id: &str) -> Result<i64> {
    Ok(own_cursor_skew_on(conn, org_id).await?.unwrap_or(0))
}

/// The skew of the most recent sync cursor, `None` for a database with no
/// cursor: there, an own observation's times are left as recorded.
async fn own_cursor_skew_on(conn: &mut sqlx::AnyConnection, org_id: &str) -> Result<Option<i64>> {
    let sql = portable_conn(
        &mut *conn,
        "SELECT clock_skew_ms FROM account_limit_sync_cursors WHERE org_id = ? \
         ORDER BY COALESCE(last_contact_at_ms, 0) DESC, updated_at_ms DESC, server_id \
         LIMIT 1",
    );
    let skew: Option<i64> = sqlx::query(&sql)
        .bind(org_id)
        .fetch_optional(&mut *conn)
        .await?
        .map(|row| row.try_get("clock_skew_ms"))
        .transpose()?;
    Ok(skew)
}

/// Replace the latest row of `values`' window with `values` whole, on
/// `conn` (the row exists).
async fn replace_latest_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    values: &WindowValues,
    now_ms: i64,
) -> Result<()> {
    let key = WindowKey::of(values);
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
        .bind_number(values.used_percent)
        .bind_number(values.used)
        .bind_number(values.limit_value)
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
    Ok(())
}

/// The current latest row of `key`, on `conn`.
async fn current_latest_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    key: WindowKey<'_>,
) -> Result<Option<LatestWindowRow>> {
    let sql = portable_conn(
        &mut *conn,
        &format!(
            "SELECT {VALUE_COLUMNS}, updated_at_ms FROM account_limit_windows \
             WHERE org_id = ? AND account_id = ? AND window_kind = ? AND scope = ?"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(key.account_id)
        .bind(key.window_kind.as_str())
        .bind(key.scope)
        .fetch_optional(&mut *conn)
        .await?
        .as_ref()
        .map(latest_row)
        .transpose()
}

/// Whether `observation_id` is in `org_id`'s history, on `conn`.
async fn in_history_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    observation_id: &str,
) -> Result<bool> {
    let seen = portable_conn(
        &mut *conn,
        "SELECT 1 AS seen FROM account_limit_observations \
         WHERE org_id = ? AND observation_id = ?",
    );
    Ok(sqlx::query(&seen)
        .bind(org_id)
        .bind(observation_id)
        .fetch_optional(&mut *conn)
        .await?
        .is_some())
}

/// Re-merge one window from its history after this device's rows moved
/// ([`AccountLimitStore::apply_acknowledged_skew`]). Returns whether the
/// latest row changed. `corrected_now_ms` is this device's clock corrected
/// by the acknowledged skew.
async fn remerge_window_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    key: WindowKey<'_>,
    own_device_id: &str,
    now_ms: i64,
    corrected_now_ms: i64,
) -> Result<bool> {
    let Some(current) = current_latest_on(&mut *conn, org_id, key).await? else {
        // Every window with a non-future history row has a latest row; one
        // whose rows are all in the future has none, and still has none.
        return Ok(false);
    };
    let sql = portable_conn(
        &mut *conn,
        &format!(
            "SELECT {VALUE_COLUMNS} FROM account_limit_observations \
             WHERE org_id = ? AND account_id = ? AND window_kind = ? AND scope = ? \
               AND future_skew = 0 \
             ORDER BY observed_at_ms DESC, observation_id \
             LIMIT {REMERGE_CANDIDATES}"
        ),
    );
    let mut candidates: Vec<WindowValues> = sqlx::query(&sql)
        .bind(org_id)
        .bind(key.account_id)
        .bind(key.window_kind.as_str())
        .bind(key.scope)
        .fetch_all(&mut *conn)
        .await?
        .iter()
        .map(window_values)
        .collect::<Result<_>>()?;
    // A row that took the latest row without a history row is still a
    // candidate: another device's (pulled, or a duplicate), and this
    // device's own refreshed reading, which the sync worker sends as a
    // batch's `refreshed` (AL16 review). This device's own such row is left
    // out only when it lies in the future of the corrected clock: one
    // recorded before the first acknowledgement on a fast clock, which the
    // server would hold back.
    let own_in_the_future = current.values.device_id == own_device_id
        && is_future_skewed(current.values.observed_at_ms, corrected_now_ms);
    if !own_in_the_future
        && !candidates
            .iter()
            .any(|candidate| candidate.observation_id == current.values.observation_id)
    {
        candidates.push(current.values.clone());
    }
    let Some(best) = ah_account_limits::latest(candidates.iter()) else {
        return Ok(false);
    };
    if *best == current.values {
        return Ok(false);
    }
    let best = best.clone();
    replace_latest_on(&mut *conn, org_id, &best, now_ms).await?;
    Ok(true)
}

/// Merge `values` into its window's latest row by the merge key, adding no
/// history row ([`AccountLimitStore::record_pulled_window`] without a
/// `local_seq`).
async fn merge_latest_only_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    values: &WindowValues,
    now_ms: i64,
) -> Result<RecordOutcome> {
    let key = WindowKey::of(values);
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
    let current = current_latest_on(&mut *conn, org_id, key).await?;
    if current
        .as_ref()
        .is_some_and(|current| current.values.observation_id == values.observation_id)
        || in_history_on(&mut *conn, org_id, values.observation_id.as_str()).await?
    {
        return Ok(RecordOutcome::AlreadyRecorded);
    }
    let corrected_now = now_ms.saturating_add(ah_account_limits::skew_correction(
        own_clock_skew_on(&mut *conn, org_id).await?,
    ));
    let latest = match &current {
        _ if is_future_skewed(values.observed_at_ms, corrected_now) => LatestChange::HeldBack,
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
            replace_latest_on(&mut *conn, org_id, values, now_ms).await?;
            LatestChange::Replaced
        }
        Some(_) => LatestChange::Kept,
    };
    Ok(RecordOutcome::Recorded {
        latest,
        appended_local_seq: None,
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
        // A changed banked-reset count is a new value (AL27): it lives in
        // `limit_value` alone.
        let banked = |count: Option<f64>| WindowValues {
            window_kind: WindowKind::Credits,
            scope: "reset_credits".into(),
            limit_value: count,
            unit: Some("resets".into()),
            ..values(None, ok, None)
        };
        assert!(same_window_values(&banked(Some(3.0)), &banked(Some(3.0))));
        assert!(!same_window_values(&banked(Some(3.0)), &banked(Some(2.0))));
        assert!(!same_window_values(&banked(Some(0.0)), &banked(None)));
        // A credits balance that moves is not (AL27 review): it may change
        // with every response, and history keeps it at the period.
        let balance = |amount: f64| WindowValues {
            window_kind: WindowKind::Credits,
            scope: String::new(),
            limit_value: Some(amount),
            unit: Some("credits".into()),
            ..values(None, ok, None)
        };
        assert!(same_window_values(&balance(12.5), &balance(12.25)));
        // Nor is a limit's own size.
        let sized = |limit: f64| WindowValues {
            limit_value: Some(limit),
            ..base.clone()
        };
        assert!(same_window_values(&sized(100.0), &sized(200.0)));
        // A 5-hour-limit marker whose verdict flips is a new value (AL48): it
        // lives in `label` alone. Another window's label is not compared.
        let marker = |verdict: &str| WindowValues {
            window_kind: WindowKind::Other,
            scope: ah_account_limits::FIVE_HOUR_LIMIT_API_SCOPE.into(),
            label: Some(verdict.into()),
            window_seconds: None,
            ..values(None, ok, None)
        };
        assert!(same_window_values(&marker("absent"), &marker("absent")));
        assert!(!same_window_values(&marker("present"), &marker("absent")));
        let labelled = |label: &str| WindowValues {
            label: Some(label.into()),
            ..base.clone()
        };
        assert!(same_window_values(
            &labelled("five_hour"),
            &labelled("session")
        ));
    }
}
