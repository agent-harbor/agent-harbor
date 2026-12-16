// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet balance history (`specs/Fleet-Balance/Balance-Model.md`, Balance
//! history and its choices of 2026-12-11; milestone FBAL-M4), stored by
//! [`ah_local_db::FleetBalanceHistory`]: the samples the aggregator records
//! ([`record_snapshot`]), the waste events, the hourly maintenance
//! ([`maintain`]: hour events, rollups, retention) and the read the route
//! serves ([`read_history`]).
//!
//! **Samples.** One per pool per sample interval: a sample is not stored
//! while the pool's newest is younger than 95% of an interval
//! ([`store_due`]), the jitter rule of the `balance` events. A sample
//! carries the pool's supplies, state and waiting work, and the fleet's
//! running and ready work on the pool `any` only ([`sample_of`]).
//!
//! **Aggregation** ([`aggregate`]): each number is the mean of the known
//! values, `null` when none is known; `state` and `operator_verdict` are the
//! most frequent, ties to the latest. A step longer than the interval, and an
//! hourly rollup, aggregate this way; a shorter step serves the raw samples.
//!
//! **Hour events** ([`hour_events`]): `backlog_starved` and `operator_bound`
//! hold while the pool's reported state is exactly `backlog` or `operator`;
//! one event per pool and UTC hour (per presence for `operator_bound`), at
//! the hour's end, with `hours` = the samples in the state × the interval.
//!
//! **`quota_expired`.** At a window's reset, the session-hours of quota that
//! went unused, "measured from the last reading before the reset and not
//! projected". The windows that ended are found by the Loss-Metrics rollover
//! detector ([`ah_credentials::unspent_loss::detect_windows`]) over the
//! account limits store's history, and only those it judges a **loss** count
//! (more than 5% unspent, no limit recorded; `specs/Loss-Metrics.md`
//! LOSS-AREQ1). The hub has no account-health records, so the detector gets
//! no account-fault spans and no standing: a window that ends while the
//! account is suspended counts here, where the proxy's `ah_ull_*` metrics
//! call it unreachable (LOSS-INV5). `quota_expired` is therefore an upper
//! bound on the `ah_ull_*` loss, until FBAL-M4-FAULTS brings the proxy's
//! health episodes to the hub. The unspent share becomes session-hours over
//! the window's burn prior (`fleet-balance` `burn-prior.*`, [`BurnPriors`]),
//! the share of the window one session uses per hour. A window kind with no prior records
//! nothing: its size in session-hours is not known.
//!
//! The detector is a pure function of the history, so a scan may run as often
//! as wanted: each event is stored once, keyed by its account, window kind and
//! reset.

use ah_credentials::unspent_loss::{
    EndedWindow, FixedClock, LimitObservation, NoStandingSource, Outcome, WindowClass,
    WindowHistory, detect_windows,
};
use std::collections::BTreeMap;

use ah_local_db::{
    AccountLimitStore, BalanceRollupRow, BalanceSampleRow, Database, FleetBalanceHistory,
    HISTORY_READ_LIMIT, WasteRow, WindowKey,
};
use ah_rest_api_contract::fleet_balance::{
    BalanceState, FleetBalanceSnapshot, OperatorVerdict, PoolBalance,
};
use ah_rest_api_contract::fleet_balance_history::{
    FleetBalanceHistory as HistoryBody, HistoryQuery, HistorySample, MAX_HISTORY_STEPS,
    OperatorPresence, WasteEvent, WasteKind,
};
use chrono::{DateTime, Duration, DurationRound, SecondsFormat, Utc};

use super::signal2::BurnPriors;

/// The waste kind of quota that reset unused.
pub const QUOTA_EXPIRED: &str = "quota_expired";

/// How far back a scan reads each window's history: two weekly windows and
/// a day, so the last ended instance of the longest window kind the balance
/// reads is always whole.
const SCAN_SPAN_MS: i64 = 15 * 24 * 60 * 60 * 1000;

/// One `quota_expired` event before it is stored.
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaExpired {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The window kind (`rolling_5h`, `weekly`).
    pub window_kind: String,
    /// The reset the window announced, Unix ms.
    pub reset_at_ms: i64,
    /// When the window ended, Unix ms.
    pub ended_at_ms: i64,
    /// The unused quota, in session-hours.
    pub session_hours: f64,
}

impl QuotaExpired {
    /// The stored waste row.
    pub fn waste_row(&self) -> WasteRow {
        WasteRow {
            kind: QUOTA_EXPIRED.to_string(),
            dedupe_key: format!(
                "{}|{}|{}",
                self.account_id, self.window_kind, self.reset_at_ms
            ),
            at: stored_time_ms(self.ended_at_ms),
            subject: self.account_id.clone(),
            amount: self.session_hours,
            tag: None,
        }
    }
}

/// RFC 3339 UTC with microseconds, the history store's time spelling. A time
/// out of chrono's range is clamped to the epoch's start, which no window
/// reaches.
pub(crate) fn stored_time_ms(at_ms: i64) -> String {
    stored_time(DateTime::<Utc>::from_timestamp_millis(at_ms).unwrap_or_default())
}

/// RFC 3339 UTC with microseconds, the history store's time spelling.
pub(crate) fn stored_time(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// A stored time, read back.
fn read_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).ok().map(|at| at.with_timezone(&Utc))
}

/// The `quota_expired` events of `windows` (ended windows of one or more
/// accounts): the losses, each over its window kind's burn prior.
pub fn quota_expired_events(
    window_kind: &str,
    windows: &[EndedWindow],
    priors: &BurnPriors,
) -> Vec<QuotaExpired> {
    let Some(prior) = priors.of(window_kind).filter(|prior| prior.is_finite() && *prior > 0.0)
    else {
        return Vec::new();
    };
    windows
        .iter()
        .filter(|window| window.outcome == Outcome::Loss && !window.claimed)
        .filter_map(|window| {
            let unspent = window.unspent?;
            Some(QuotaExpired {
                account_id: format!("{}:{}", window.agent, window.account),
                window_kind: window_kind.to_string(),
                reset_at_ms: window.reset_at_ms,
                ended_at_ms: window.ended_at_ms,
                session_hours: unspent / prior,
            })
        })
        .collect()
}

/// Scans `org_id`'s account-wide limit windows that have a burn prior for
/// windows that ended by `now_ms`, and records their `quota_expired` events
/// once each. Returns how many it recorded now.
pub async fn record_quota_expired(
    db: &Database,
    org_id: &str,
    priors: &BurnPriors,
    now_ms: i64,
) -> anyhow::Result<usize> {
    let store = AccountLimitStore::new(db.pool());
    let latest = store.latest_windows(org_id, None).await?;
    let mut events = Vec::new();
    for row in latest.iter().filter(|row| {
        row.values.scope.is_empty() && priors.of(row.values.window_kind.as_str()).is_some()
    }) {
        let values = &row.values;
        let rows = store
            .history(
                org_id,
                WindowKey {
                    account_id: &values.account_id,
                    window_kind: values.window_kind,
                    scope: "",
                },
                Some(now_ms - SCAN_SPAN_MS),
                HISTORY_READ_LIMIT,
            )
            .await?;
        let (agent, account) = values
            .account_id
            .split_once(':')
            .unwrap_or((values.agent.as_str(), values.account_id.as_str()));
        let kind = values.window_kind.as_str();
        let mut history = WindowHistory::new(agent, account, WindowClass::of_kind(kind));
        for stored in rows.iter().filter(|stored| !stored.future_skew) {
            let reading = &stored.observation.values;
            history.readings.push(LimitObservation {
                at_ms: reading.observed_at_ms,
                used_ratio: reading.used_percent.map(|percent| percent / 100.0),
                reset_at_ms: reading.reset_at_ms,
                limited: reading.status.as_str() == "limited",
            });
        }
        let ended = detect_windows(&history, &NoStandingSource, &FixedClock::new(now_ms))?;
        events.extend(quota_expired_events(kind, &ended, priors));
    }
    let mut recorded = 0;
    let mut tx = db.begin_tenant_tx(org_id).await?;
    for event in &events {
        if FleetBalanceHistory::record_waste(tx.as_mut(), org_id, &event.waste_row()).await? {
            recorded += 1;
        }
    }
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    Ok(recorded)
}

/// Raw samples are kept this long, then rolled up into hours.
pub const RAW_RETENTION: Duration = Duration::days(7);

/// `fleet.balance.retention`'s in-code default: rollups and waste are kept
/// this long.
pub const DEFAULT_RETENTION: Duration = Duration::days(400);

/// How often the aggregator runs [`maintain`] for an organization.
pub const MAINTENANCE_INTERVAL: Duration = Duration::hours(1);

/// How far back [`maintain`] looks for completed hours without their hour
/// events: two days, so a server down for a day still records them.
const HOUR_EVENT_LOOKBACK: Duration = Duration::hours(48);

/// The waste kind of hours the backlog bound.
pub const BACKLOG_STARVED: &str = "backlog_starved";

/// The waste kind of hours the operator bound.
pub const OPERATOR_BOUND: &str = "operator_bound";

/// The history sample of `pool` in `snapshot`.
pub fn sample_of(snapshot: &FleetBalanceSnapshot, pool: &PoolBalance) -> HistorySample {
    let waiting = &pool.waiting_on_operator;
    let any = pool.pool == ah_rest_api_contract::fleet_balance_history::DEFAULT_HISTORY_POOL;
    HistorySample {
        at: snapshot.at,
        compute: pool.compute,
        inference: pool.inference,
        backlog: pool.backlog,
        operator: pool.operator,
        operator_verdict: snapshot.operator.as_ref().map(|block| block.verdict),
        throughput: pool.throughput,
        state: pool.state,
        running: any.then(|| f64::from(snapshot.fleet.work.running)),
        ready: if any {
            snapshot.fleet.work.ready.map(f64::from)
        } else {
            None
        },
        waiting_on_operator: f64::from(
            waiting.specs + waiting.plans + waiting.initiatives + waiting.inbox + waiting.issues,
        ),
    }
}

/// Whether a sample taken at `at` is stored, given the pool's newest stored
/// sample: not while that one is younger than 95% of `interval`.
pub fn store_due(latest: Option<DateTime<Utc>>, at: DateTime<Utc>, interval: Duration) -> bool {
    let min_gap = interval - interval / 20;
    latest.is_none_or(|latest| at - latest >= min_gap)
}

/// The mean of the known values; `None` when none is known.
fn mean(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let (sum, count) = values
        .flatten()
        .fold((0.0, 0u32), |(sum, count), value| (sum + value, count + 1));
    (count > 0).then(|| sum / f64::from(count))
}

/// The most frequent of `values` (in time order), ties to the latest.
fn most_frequent<T: Copy + PartialEq>(values: impl Iterator<Item = T>) -> Option<T> {
    let mut counts: Vec<(T, usize, usize)> = Vec::new();
    for (position, value) in values.enumerate() {
        match counts.iter_mut().find(|(seen, _, _)| *seen == value) {
            Some(entry) => {
                entry.1 += 1;
                entry.2 = position;
            }
            None => counts.push((value, 1, position)),
        }
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(a.2.cmp(&b.2)))
        .map(|(value, _, _)| value)
}

/// The aggregate of `samples` (in time order) as one sample at `at`: each
/// number the mean of the known values, `state` and `operator_verdict` the
/// most frequent, ties to the latest. `None` for no samples.
pub fn aggregate(at: DateTime<Utc>, samples: &[HistorySample]) -> Option<HistorySample> {
    let state = most_frequent(samples.iter().map(|s| s.state))?;
    let known = |field: fn(&HistorySample) -> f64| mean(samples.iter().map(|s| Some(field(s))));
    Some(HistorySample {
        at,
        compute: known(|s| s.compute).unwrap_or(0.0),
        inference: known(|s| s.inference).unwrap_or(0.0),
        backlog: mean(samples.iter().map(|s| s.backlog)),
        operator: mean(samples.iter().map(|s| s.operator)),
        operator_verdict: most_frequent(samples.iter().filter_map(|s| s.operator_verdict)),
        throughput: known(|s| s.throughput).unwrap_or(0.0),
        state,
        running: mean(samples.iter().map(|s| s.running)),
        ready: mean(samples.iter().map(|s| s.ready)),
        waiting_on_operator: known(|s| s.waiting_on_operator).unwrap_or(0.0),
    })
}

/// The start of the step of length `step` that holds `at`, steps counted
/// from the Unix epoch (so a `1h` step starts on the UTC hour).
pub fn step_start(at: DateTime<Utc>, step: Duration) -> DateTime<Utc> {
    at.duration_trunc(step).unwrap_or(at)
}

/// `samples` (in time order) as one aggregate per step of length `step`.
pub fn into_steps(samples: &[HistorySample], step: Duration) -> Vec<HistorySample> {
    let mut steps: Vec<HistorySample> = Vec::new();
    let mut start = 0;
    while start < samples.len() {
        let bucket = step_start(samples[start].at, step);
        let end = samples[start..]
            .iter()
            .position(|s| step_start(s.at, step) != bucket)
            .map_or(samples.len(), |offset| start + offset);
        if let Some(aggregate) = aggregate(bucket, &samples[start..end]) {
            steps.push(aggregate);
        }
        start = end;
    }
    steps
}

/// The hour events of `pool` for the UTC hour starting at `hour`, from its
/// samples: `backlog_starved` while the state is exactly `backlog`,
/// `operator_bound` while it is exactly `operator` (one per presence), each
/// at the hour's end with `hours` = the samples × `interval`.
pub fn hour_events(
    pool: &str,
    hour: DateTime<Utc>,
    samples: &[HistorySample],
    interval: Duration,
) -> Vec<WasteRow> {
    let interval_hours = interval.num_milliseconds() as f64 / 3_600_000.0;
    let end = stored_time(hour + Duration::hours(1));
    let hour_key = stored_time(hour);
    let event = |kind: &str, count: usize, tag: Option<OperatorPresence>| WasteRow {
        kind: kind.to_string(),
        dedupe_key: match tag {
            Some(tag) => format!("{pool}|{hour_key}|{}", tag.as_str()),
            None => format!("{pool}|{hour_key}"),
        },
        at: end.clone(),
        subject: pool.to_string(),
        amount: count as f64 * interval_hours,
        tag: tag.map(|tag| tag.as_str().to_string()),
    };
    let mut events = Vec::new();
    let starved = samples.iter().filter(|s| s.state == BalanceState::Backlog).count();
    if starved > 0 {
        events.push(event(BACKLOG_STARVED, starved, None));
    }
    for presence in [OperatorPresence::Present, OperatorPresence::Away] {
        let bound = samples
            .iter()
            .filter(|s| s.state == BalanceState::Operator)
            .filter(|s| {
                let away = s.operator_verdict == Some(OperatorVerdict::Away);
                away == (presence == OperatorPresence::Away)
            })
            .count();
        if bound > 0 {
            events.push(event(OPERATOR_BOUND, bound, Some(presence)));
        }
    }
    events
}

/// Why the history could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    /// The request asks for more steps than one response holds.
    #[error("the range holds {0} steps; at most {MAX_HISTORY_STEPS} are served")]
    TooManySteps(i64),
    /// The database failed.
    #[error("balance history store: {0}")]
    Database(#[from] ah_local_db::Error),
    /// A stored sample does not read back.
    #[error("a stored balance sample does not read: {0}")]
    Corrupt(String),
}

/// Records `snapshot`'s samples of `org_id`, one per pool that is due
/// ([`store_due`]). Returns how many it stored.
pub async fn record_snapshot(
    db: &Database,
    org_id: &str,
    snapshot: &FleetBalanceSnapshot,
    interval: Duration,
) -> Result<usize, HistoryError> {
    let mut stored = 0;
    let mut tx = db.begin_tenant_tx(org_id).await?;
    for pool in &snapshot.pools {
        let latest = FleetBalanceHistory::latest_sample_at(tx.as_mut(), org_id, &pool.pool)
            .await?
            .as_deref()
            .and_then(read_time);
        if !store_due(latest, snapshot.at, interval) {
            continue;
        }
        let sample = sample_of(snapshot, pool);
        let document = serde_json::to_string(&sample)
            .map_err(|error| HistoryError::Corrupt(error.to_string()))?;
        let row = BalanceSampleRow {
            pool: pool.pool.clone(),
            at: stored_time(snapshot.at),
            document,
        };
        if FleetBalanceHistory::insert_sample(tx.as_mut(), org_id, &row).await? {
            stored += 1;
        }
    }
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    Ok(stored)
}

/// What one [`maintain`] pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaintenanceReport {
    /// `quota_expired` events recorded.
    pub quota_expired: usize,
    /// Hour events recorded.
    pub hour_events: usize,
    /// Hours rolled up.
    pub rolled_up_hours: usize,
    /// Raw samples removed after their rollup.
    pub removed_samples: u64,
    /// Rollups and waste events removed past the retention.
    pub pruned: u64,
}

fn parse_sample(document: &str) -> Result<HistorySample, HistoryError> {
    serde_json::from_str(document).map_err(|error| HistoryError::Corrupt(error.to_string()))
}

/// Samples keyed by pool and the start of their UTC hour, in key order, so
/// rollups are written pool by pool, hour by hour.
type SamplesByPoolHour = BTreeMap<(String, DateTime<Utc>), Vec<HistorySample>>;

/// Groups `rows` (by pool, then time) by pool and UTC hour.
fn by_pool_and_hour(rows: &[BalanceSampleRow]) -> Result<SamplesByPoolHour, HistoryError> {
    let mut groups = SamplesByPoolHour::new();
    for row in rows {
        let sample = parse_sample(&row.document)?;
        groups
            .entry((row.pool.clone(), step_start(sample.at, Duration::hours(1))))
            .or_default()
            .push(sample);
    }
    Ok(groups)
}

/// The hourly maintenance of `org_id`'s history at `now`: the
/// `quota_expired` events of the windows that ended ([`record_quota_expired`];
/// hourly, so an event appears within an hour of its reset), the hour events
/// of the completed hours of the last two days (recorded once each), the
/// rollup of the samples older than [`RAW_RETENTION`] into hours (then their
/// removal), and the removal of rollups and waste older than `retention`.
pub async fn maintain(
    db: &Database,
    org_id: &str,
    interval: Duration,
    now: DateTime<Utc>,
    retention: Duration,
    priors: &BurnPriors,
) -> Result<MaintenanceReport, HistoryError> {
    let mut report = MaintenanceReport {
        quota_expired: record_quota_expired(db, org_id, priors, now.timestamp_millis())
            .await
            .map_err(|error| HistoryError::Corrupt(format!("quota expiry scan: {error:#}")))?,
        ..MaintenanceReport::default()
    };
    let this_hour = step_start(now, Duration::hours(1));
    let mut tx = db.begin_tenant_tx(org_id).await?;

    let recent = FleetBalanceHistory::samples_of_all_pools(
        tx.as_mut(),
        org_id,
        &stored_time(this_hour - HOUR_EVENT_LOOKBACK),
        &stored_time(this_hour),
    )
    .await?;
    for ((pool, hour), samples) in by_pool_and_hour(&recent)? {
        for event in hour_events(&pool, hour, &samples, interval) {
            if FleetBalanceHistory::record_waste(tx.as_mut(), org_id, &event).await? {
                report.hour_events += 1;
            }
        }
    }

    let cutoff = step_start(now - RAW_RETENTION, Duration::hours(1));
    let old =
        FleetBalanceHistory::samples_of_all_pools(tx.as_mut(), org_id, "", &stored_time(cutoff))
            .await?;
    for ((pool, hour), samples) in by_pool_and_hour(&old)? {
        let Some(rollup) = aggregate(hour, &samples) else {
            continue;
        };
        let document = serde_json::to_string(&rollup)
            .map_err(|error| HistoryError::Corrupt(error.to_string()))?;
        FleetBalanceHistory::upsert_rollup(
            tx.as_mut(),
            org_id,
            &BalanceRollupRow {
                pool,
                hour: stored_time(hour),
                samples: i64::try_from(samples.len()).unwrap_or(i64::MAX),
                document,
            },
        )
        .await?;
        report.rolled_up_hours += 1;
    }
    report.removed_samples =
        FleetBalanceHistory::delete_samples_before(tx.as_mut(), org_id, &stored_time(cutoff))
            .await?;
    let (rollups, waste) =
        FleetBalanceHistory::prune_before(tx.as_mut(), org_id, &stored_time(now - retention))
            .await?;
    report.pruned = rollups + waste;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    Ok(report)
}

/// The history `query` asks of `org_id`, for samples taken every
/// `interval`: the raw samples (and older hours' rollups) when the step is
/// not longer than the interval, else one aggregate per step; and the waste
/// of the range, `quota_expired` of every account and the hour kinds of the
/// pool.
pub async fn read_history(
    db: &Database,
    org_id: &str,
    query: &HistoryQuery,
    interval: Duration,
) -> Result<HistoryBody, HistoryError> {
    let raw = query.step.is_none_or(|step| step <= interval);
    let step = if raw {
        interval
    } else {
        query.step.unwrap_or(interval)
    };
    let step_ms = step.num_milliseconds().max(1);
    // `from` is before `to` (the query refuses otherwise), so the span is
    // positive and this is the ceiling of span / step.
    let span_ms = (query.to - query.from).num_milliseconds().max(0);
    let steps = (span_ms + step_ms - 1) / step_ms;
    if steps > MAX_HISTORY_STEPS {
        return Err(HistoryError::TooManySteps(steps));
    }
    let (from, to) = (stored_time(query.from), stored_time(query.to));
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let mut samples = Vec::new();
    for rollup in FleetBalanceHistory::rollups(tx.as_mut(), org_id, &query.pool, &from, &to).await?
    {
        samples.push(parse_sample(&rollup.document)?);
    }
    for row in FleetBalanceHistory::samples(tx.as_mut(), org_id, &query.pool, &from, &to).await? {
        samples.push(parse_sample(&row.document)?);
    }
    let waste_rows = FleetBalanceHistory::waste(tx.as_mut(), org_id, &from, &to).await?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    samples.sort_by_key(|sample| sample.at);
    let samples = if raw {
        samples
    } else {
        into_steps(&samples, step)
    };
    let waste = waste_rows
        .into_iter()
        .filter_map(|row| {
            let kind = WasteKind::parse(&row.kind)?;
            if kind != WasteKind::QuotaExpired && row.subject != query.pool {
                return None;
            }
            let at = read_time(&row.at)?;
            let tag = match row.tag.as_deref() {
                Some("present") => Some(OperatorPresence::Present),
                Some("away") => Some(OperatorPresence::Away),
                _ => None,
            };
            let quota = kind == WasteKind::QuotaExpired;
            Some(WasteEvent {
                kind,
                at,
                session_hours: quota.then_some(row.amount),
                hours: (!quota).then_some(row.amount),
                subject: row.subject,
                tag,
            })
        })
        .collect();
    Ok(HistoryBody {
        from: query.from,
        to: query.to,
        step_seconds: u64::try_from(step.num_seconds()).unwrap_or(1).max(1),
        pool: query.pool.clone(),
        samples,
        waste,
    })
}
