// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The replay reader of recorded proxy series: the input of the expiry-weighted
//! selection backtest (milestone EWS2, experiment `X14` of
//! `specs/Credentials-Management.md` § Expiry-weighted ordering) and of the
//! replay layer of `specs/Account-Selection-Test-Strategy.md#sel-replay`.
//!
//! The remote LLM proxy exports, per account, gauges that Prometheus scrapes
//! (`crates/llm-api-proxy/src/remote/observability.rs`):
//!
//! | Metric (`ah_llm_proxy_account_…`) | Labels                          | Meaning                                                    |
//! | --------------------------------- | ------------------------------- | ---------------------------------------------------------- |
//! | `window_utilization_ratio`        | agent, account, window, scope   | used share of a limit window (1 = the limit)               |
//! | `window_reset_timestamp_seconds`  | agent, account, window, scope   | when that window resets, Unix seconds                      |
//! | `live_sessions`                   | agent (of the session), account | capture sessions bound to the account and live             |
//! | `limited`                         | agent, account                  | 1 while the proxy holds the account back after a limit     |
//! | `healthy`                         | agent, account                  | 1 while the account is healthy                             |
//! | `tokens_total`                    | agent, account, plan, direction | tokens served, by plan and kind (a counter, milestone M6c) |
//!
//! A [`Recording`] holds those series, keyed by every label value that tells
//! two series apart — `window` and `scope` included, so the 5-hour
//! (`rolling_5h`) and weekly (`weekly`) windows of one account never mix — and
//! turns them into what a replay feeds the simulator: limit readings
//! ([`LimitReading`], [`Recording::account_limits_at`]), live loads
//! ([`Recording::live_sessions_at`]) and the held-back flag
//! ([`Recording::limited_at`]), or all of them as one time-ordered stream
//! ([`Recording::events`]). [`Recording::windows`] cuts a window series into
//! its window instances (one per reset), and [`compute_baseline`] derives the
//! `MAS-AREQ7` baseline from them; the baseline test
//! (`tests/expiry_backtest_baseline.rs`) and the `ews_baseline` example use that
//! one computation.
//!
//! # Fixture format (`ah-ews-recorded-series`, version 1)
//!
//! JSON lines, optionally gzip-compressed (detected by the gzip magic bytes,
//! RFC 1952). The first line is the header:
//!
//! ```json
//! {"kind":"header","format":"ah-ews-recorded-series","version":1,"step_seconds":300,"start":…,"end":…}
//! ```
//!
//! `start` and `end` are the first and last sample time of the recording. Every
//! further line is one series:
//!
//! ```json
//! {"kind":"series","metric":"window_utilization_ratio","account":"acct-007","agent":"claude",
//!  "window":"weekly","scope":"","runs":[[1793609430,12,0.25],[1793613330,3,0.26]]}
//! ```
//!
//! `window` and `scope` are present for the two window metrics only, and
//! `direction` (`input`, `output`, `cache_read`, `cache_creation`) and `plan`
//! (the priced plan the account's tier maps to, or `unmapped`) for
//! `account_tokens_total` only, the counter the window meter's weight fit
//! reads (`crate::meter_fit`); a counter's runs hold its raw values. `plan` is
//! absent from a series a proxy exported before it had the label. Each run
//! `[first, count, value]` stands for `count` samples, `step_seconds` apart from
//! `first`, all equal to `value` (a run-length encoding of the Prometheus
//! `query_range` matrix at that step,
//! <https://prometheus.io/docs/prometheus/latest/querying/api/#range-queries>).
//! A step with no sample is a gap: Prometheus had no sample within its lookback
//! (the proxy host was down or asleep, or the gauge was not exported then).
//! The fixture is metadata only (`MAS-CON2`): account names are invented opaque
//! ids and no credential or content is in it. It is produced by
//! `scripts/ews-proxy-series-fixture.py`.
//!
//! This is a compact series form of the trace format of `#sel-replay`, whose
//! events are `reading` and `launch`/`end`: [`Recording::events`] expands it
//! into [`ReplayEvent`]s in time order.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::account_limits::AccountLimits;
use crate::types::RateLimitInfo;

/// The `format` value of the fixture header.
pub const FORMAT: &str = "ah-ews-recorded-series";
/// The fixture version this reader understands.
pub const FORMAT_VERSION: u32 = 1;

/// The environment variable that names the recorded fixture. When unset,
/// [`recorded_fixture_path`] returns [`DEFAULT_RECORDED_FIXTURE`] under this
/// crate's directory.
pub const RECORDED_FIXTURE_ENV: &str = "AH_EWS_RECORDED_FIXTURE";

/// Where the recorded fixture lives when [`RECORDED_FIXTURE_ENV`] is unset,
/// relative to the `ah-credentials` crate directory.
pub const DEFAULT_RECORDED_FIXTURE: &str =
    "tests/fixtures/ews/proxy-account-series-2026-11-02.jsonl.gz";

/// The `window` label of the account-wide weekly window.
pub const WEEKLY_WINDOW: &str = "weekly";
/// The `window` label of the account-wide rolling 5-hour window.
pub const FIVE_HOUR_WINDOW: &str = "rolling_5h";

/// Two reset times of one window series closer than this are the same window:
/// a provider may report the same reset a few seconds apart.
pub const RESET_TOLERANCE_SECONDS: f64 = crate::unspent_loss::RESET_TOLERANCE_MS as f64 / 1000.0;

const WEEK_SECONDS: u32 = 7 * 24 * 3600;
const FIVE_HOURS_SECONDS: u32 = 5 * 3600;

/// The path of the recorded fixture: the value of [`RECORDED_FIXTURE_ENV`]
/// when it is set and not empty, else [`DEFAULT_RECORDED_FIXTURE`] under this
/// crate's directory. This is the one place the backtests find the fixture.
pub fn recorded_fixture_path() -> PathBuf {
    match std::env::var_os(RECORDED_FIXTURE_ENV) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => Path::new(env!("CARGO_MANIFEST_DIR")).join(DEFAULT_RECORDED_FIXTURE),
    }
}

/// Why a recording cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    #[error("cannot read the recording {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("line {line}: {message}")]
    Format { line: usize, message: String },
    #[error(
        "conflicting samples of {key} at {at}: {first} and {second} (the same series and \
         timestamp carry two values)"
    )]
    Conflict {
        key: String,
        at: i64,
        first: f64,
        second: f64,
    },
    #[error("sample of {key} at {at} is not finite")]
    NotFinite { key: String, at: i64 },
    #[error("the recordings have different steps ({0} s and {1} s)")]
    StepMismatch(i64, i64),
}

/// The five recorded gauges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    /// `ah_llm_proxy_account_window_utilization_ratio`.
    WindowUtilizationRatio,
    /// `ah_llm_proxy_account_window_reset_timestamp_seconds`.
    WindowResetTimestampSeconds,
    /// `ah_llm_proxy_account_live_sessions`.
    LiveSessions,
    /// `ah_llm_proxy_account_limited`.
    Limited,
    /// `ah_llm_proxy_account_healthy`.
    Healthy,
    /// `ah_llm_proxy_account_tokens_total`, a counter with a `direction`.
    AccountTokensTotal,
}

impl Metric {
    /// Whether the metric is per limit window (carries `window` and `scope`).
    pub fn is_window_metric(self) -> bool {
        matches!(
            self,
            Self::WindowUtilizationRatio | Self::WindowResetTimestampSeconds
        )
    }

    /// Whether the metric carries a `direction` (a token kind).
    pub fn is_token_metric(self) -> bool {
        self == Self::AccountTokensTotal
    }
}

/// The identity of one recorded series: the metric and every label value that
/// tells two series of it apart. `window` and `scope` are empty for the
/// metrics that are not per window.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SeriesKey {
    pub metric: Metric,
    pub account: String,
    /// The account's agent; for [`Metric::LiveSessions`] the agent of the
    /// sessions.
    pub agent: String,
    pub window: String,
    pub scope: String,
    /// The token kind of [`Metric::AccountTokensTotal`]; empty for the others.
    pub direction: String,
    /// The `plan` of [`Metric::AccountTokensTotal`]; empty for the others and
    /// for a series exported before the proxy had the label.
    pub plan: String,
}

impl SeriesKey {
    /// A key of a per-window metric.
    pub fn window(metric: Metric, account: &str, agent: &str, window: &str, scope: &str) -> Self {
        Self {
            metric,
            account: account.to_string(),
            agent: agent.to_string(),
            window: window.to_string(),
            scope: scope.to_string(),
            direction: String::new(),
            plan: String::new(),
        }
    }

    /// A key of [`Metric::AccountTokensTotal`] for one token kind, with no
    /// `plan` (a series exported before the proxy had the label).
    pub fn tokens(account: &str, agent: &str, direction: &str) -> Self {
        Self::tokens_on_plan(account, agent, "", direction)
    }

    /// A key of [`Metric::AccountTokensTotal`] for one plan and token kind.
    pub fn tokens_on_plan(account: &str, agent: &str, plan: &str, direction: &str) -> Self {
        Self {
            direction: direction.to_string(),
            plan: plan.to_string(),
            ..Self::account(Metric::AccountTokensTotal, account, agent)
        }
    }

    /// A key of a per-account metric.
    pub fn account(metric: Metric, account: &str, agent: &str) -> Self {
        Self::window(metric, account, agent, "", "")
    }
}

impl std::fmt::Display for SeriesKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?}{{account={},agent={},window={},scope={},direction={},plan={}}}",
            self.metric,
            self.account,
            self.agent,
            self.window,
            self.scope,
            self.direction,
            self.plan
        )
    }
}

/// One reading of a limit window at a sample time: the joined utilization and
/// reset samples of the window's two series.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitReading {
    /// Sample time, Unix seconds.
    pub at: i64,
    pub account: String,
    pub agent: String,
    pub window: String,
    pub scope: String,
    /// Used share (1 = the limit), when sampled at `at`.
    pub utilization: Option<f64>,
    /// When the window resets, Unix seconds, when sampled at `at`.
    pub reset_at: Option<f64>,
}

impl LimitReading {
    /// Whether the reading describes a window still open at its sample time:
    /// it has a reset time and the reset is after the sample. The proxy keeps
    /// exporting a window's last reset for a while after it passed (the
    /// end-of-window readings lag) and some providers report the sample time
    /// itself; such readings describe no open window.
    pub fn is_current(&self) -> bool {
        self.reset_at.is_some_and(|reset| reset > self.at as f64)
    }

    /// The reading as the selection policy's per-window value
    /// ([`RateLimitInfo`]): `usage_percent` is the utilization in percent,
    /// rounded and capped at 100, `reset_at` the reset, `observed_at` the
    /// sample time, and `window_seconds` the length of the `weekly` and
    /// `rolling_5h` windows.
    pub fn to_rate_limit_info(&self) -> RateLimitInfo {
        let to_time =
            |seconds: f64| DateTime::<Utc>::from_timestamp_millis((seconds * 1000.0) as i64);
        RateLimitInfo {
            usage_percent: self
                .utilization
                .map(|share| (share * 100.0).round().clamp(0.0, 100.0) as u8),
            reset_at: self.reset_at.and_then(to_time),
            observed_at: to_time(self.at as f64).unwrap_or_default(),
            window_seconds: match self.window.as_str() {
                WEEKLY_WINDOW => Some(WEEK_SECONDS),
                FIVE_HOUR_WINDOW => Some(FIVE_HOURS_SECONDS),
                _ => None,
            },
            ..RateLimitInfo::default()
        }
    }
}

/// One window instance of a window series: every current reading
/// ([`LimitReading::is_current`]) that reports the same reset, within
/// [`RESET_TOLERANCE_SECONDS`].
#[derive(Debug, Clone, PartialEq)]
pub struct WindowInstance {
    pub account: String,
    pub agent: String,
    pub window: String,
    pub scope: String,
    /// The reset, as the latest reading of the instance reports it.
    pub reset_at: f64,
    /// `(sample time, utilization)` of the readings that carry a utilization,
    /// in time order; every sample time is before `reset_at`.
    pub utilization: Vec<(i64, f64)>,
    /// The first and last sample time of any reading of the instance.
    pub first_seen: i64,
    pub last_seen: i64,
}

impl WindowInstance {
    /// The last utilization reported before the reset.
    pub fn end_utilization(&self) -> Option<f64> {
        self.utilization.last().map(|(_, share)| *share)
    }

    /// How long the instance was observed: last minus first sample time.
    pub fn observed_seconds(&self) -> i64 {
        self.last_seen - self.first_seen
    }
}

/// One element of the time-ordered stream a replay feeds the simulator.
#[derive(Debug, Clone, PartialEq)]
pub enum ReplayEvent {
    /// A limit reading of one window (the `reading` event of `#sel-replay`).
    Reading(LimitReading),
    /// Live sessions of one session agent bound to the account. A step
    /// without this event for an account means no live session.
    Load {
        at: i64,
        account: String,
        session_agent: String,
        live_sessions: u32,
    },
    /// Whether the proxy held the account back from selection.
    Limited {
        at: i64,
        account: String,
        agent: String,
        limited: bool,
    },
    /// Whether the account was healthy.
    Healthy {
        at: i64,
        account: String,
        agent: String,
        healthy: bool,
    },
}

impl ReplayEvent {
    /// The sample time of the event.
    pub fn at(&self) -> i64 {
        match self {
            Self::Reading(reading) => reading.at,
            Self::Load { at, .. } | Self::Limited { at, .. } | Self::Healthy { at, .. } => *at,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Line {
    Header {
        format: String,
        version: u32,
        step_seconds: i64,
    },
    Series {
        metric: Metric,
        account: String,
        agent: String,
        #[serde(default)]
        window: Option<String>,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        direction: Option<String>,
        #[serde(default)]
        plan: Option<String>,
        runs: Vec<(i64, u64, f64)>,
    },
}

/// Recorded series, by [`SeriesKey`] and sample time.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    step_seconds: i64,
    series: BTreeMap<SeriesKey, BTreeMap<i64, f64>>,
}

impl Recording {
    /// An empty recording sampled every `step_seconds`.
    pub fn new(step_seconds: i64) -> Self {
        Self {
            step_seconds,
            series: BTreeMap::new(),
        }
    }

    /// Reads a recording from a file in the fixture format (gzip or plain).
    pub fn open(path: &Path) -> Result<Self, ReplayError> {
        let file = std::fs::File::open(path).map_err(|source| ReplayError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_reader(file).map_err(|error| match error {
            ReplayError::Io { source, .. } => ReplayError::Io {
                path: path.to_path_buf(),
                source,
            },
            other => other,
        })
    }

    /// Reads a recording in the fixture format from `input`, gzip-compressed
    /// or not.
    pub fn from_reader(input: impl Read) -> Result<Self, ReplayError> {
        let io = |source| ReplayError::Io {
            path: PathBuf::new(),
            source,
        };
        let mut buffered = BufReader::new(input);
        let gzip = buffered.fill_buf().map_err(io)?.starts_with(&[0x1f, 0x8b]);
        if gzip {
            Self::from_lines(BufReader::new(flate2::read::GzDecoder::new(buffered)))
        } else {
            Self::from_lines(buffered)
        }
    }

    fn from_lines(input: impl BufRead) -> Result<Self, ReplayError> {
        let mut recording: Option<Self> = None;
        for (index, line) in input.lines().enumerate() {
            let number = index + 1;
            let line = line.map_err(|source| ReplayError::Io {
                path: PathBuf::new(),
                source,
            })?;
            if line.trim().is_empty() {
                continue;
            }
            let format_error = |message: String| ReplayError::Format {
                line: number,
                message,
            };
            let parsed: Line =
                serde_json::from_str(&line).map_err(|error| format_error(error.to_string()))?;
            match (parsed, recording.as_mut()) {
                (
                    Line::Header {
                        format,
                        version,
                        step_seconds,
                    },
                    None,
                ) => {
                    if format != FORMAT || version != FORMAT_VERSION {
                        return Err(format_error(format!(
                            "format {format} version {version}; this reader reads \
                             {FORMAT} version {FORMAT_VERSION}"
                        )));
                    }
                    if step_seconds <= 0 {
                        return Err(format_error(format!("step_seconds {step_seconds}")));
                    }
                    recording = Some(Self::new(step_seconds));
                }
                (Line::Header { .. }, Some(_)) => {
                    return Err(format_error("a second header".to_string()));
                }
                (Line::Series { .. }, None) => {
                    return Err(format_error("a series before the header".to_string()));
                }
                (
                    Line::Series {
                        metric,
                        account,
                        agent,
                        window,
                        scope,
                        direction,
                        plan,
                        runs,
                    },
                    Some(target),
                ) => {
                    if metric.is_window_metric() != window.is_some() {
                        return Err(format_error(format!(
                            "{metric:?} {} a window label",
                            if window.is_some() { "has" } else { "lacks" }
                        )));
                    }
                    if metric.is_token_metric() != direction.is_some() {
                        return Err(format_error(format!(
                            "{metric:?} {} a direction label",
                            if direction.is_some() { "has" } else { "lacks" }
                        )));
                    }
                    if !metric.is_token_metric() && plan.is_some() {
                        return Err(format_error(format!("{metric:?} has a plan label")));
                    }
                    let key = SeriesKey {
                        metric,
                        account,
                        agent,
                        window: window.unwrap_or_default(),
                        scope: scope.unwrap_or_default(),
                        direction: direction.unwrap_or_default(),
                        plan: plan.unwrap_or_default(),
                    };
                    let step = target.step_seconds;
                    for (first, count, value) in runs {
                        for offset in 0..count {
                            let at = i64::try_from(offset)
                                .ok()
                                .and_then(|offset| offset.checked_mul(step))
                                .and_then(|delta| first.checked_add(delta))
                                .ok_or_else(|| format_error("a run overflows".to_string()))?;
                            target.insert(key.clone(), at, value)?;
                        }
                    }
                }
            }
        }
        recording.ok_or(ReplayError::Format {
            line: 0,
            message: "no header".to_string(),
        })
    }

    /// Adds one sample. A sample already present with the same value is
    /// ignored (the de-duplication of overlapping exports); a different value
    /// for the same series and time is an error, as is a value that is not
    /// finite.
    pub fn insert(&mut self, key: SeriesKey, at: i64, value: f64) -> Result<(), ReplayError> {
        if !value.is_finite() {
            return Err(ReplayError::NotFinite {
                key: key.to_string(),
                at,
            });
        }
        if let Some(existing) = self.series.get(&key).and_then(|samples| samples.get(&at)) {
            if *existing != value {
                return Err(ReplayError::Conflict {
                    key: key.to_string(),
                    at,
                    first: *existing,
                    second: value,
                });
            }
            return Ok(());
        }
        self.series.entry(key).or_default().insert(at, value);
        Ok(())
    }

    /// Adds every sample of `other`: the union of two recordings of the same
    /// step, de-duplicated as [`Self::insert`] does.
    pub fn merge(&mut self, other: &Self) -> Result<(), ReplayError> {
        if other.step_seconds != self.step_seconds {
            return Err(ReplayError::StepMismatch(
                self.step_seconds,
                other.step_seconds,
            ));
        }
        for (key, samples) in &other.series {
            for (at, value) in samples {
                self.insert(key.clone(), *at, *value)?;
            }
        }
        Ok(())
    }

    /// The sampling step, seconds.
    pub fn step_seconds(&self) -> i64 {
        self.step_seconds
    }

    /// The first and last sample time of any series, or `None` when empty.
    pub fn time_range(&self) -> Option<(i64, i64)> {
        let first = self.series.values().filter_map(|s| s.keys().next()).min()?;
        let last = self.series.values().filter_map(|s| s.keys().next_back()).max()?;
        Some((*first, *last))
    }

    /// Every series and its samples, in key order.
    pub fn series(&self) -> impl Iterator<Item = (&SeriesKey, &BTreeMap<i64, f64>)> {
        self.series.iter()
    }

    /// The `account_tokens_total` series of `agent`'s `account`, by `plan`
    /// (`""` for a series without the label) and then by token kind in the
    /// order of `direction`s given; a kind with no series is `None`.
    pub fn token_series<'a>(
        &'a self,
        account: &str,
        agent: &str,
        directions: &[&str],
    ) -> BTreeMap<&'a str, Vec<Option<&'a BTreeMap<i64, f64>>>> {
        let mut by_plan: BTreeMap<&str, Vec<Option<&BTreeMap<i64, f64>>>> = BTreeMap::new();
        for (key, samples) in &self.series {
            if key.metric != Metric::AccountTokensTotal
                || key.account != account
                || key.agent != agent
            {
                continue;
            }
            let Some(at) = directions.iter().position(|direction| *direction == key.direction)
            else {
                continue;
            };
            by_plan.entry(key.plan.as_str()).or_insert_with(|| vec![None; directions.len()])[at] =
                Some(samples);
        }
        by_plan
    }

    /// The samples of one series, if recorded.
    pub fn samples(&self, key: &SeriesKey) -> Option<&BTreeMap<i64, f64>> {
        self.series.get(key)
    }

    /// The window series of one `(account, agent)`: every distinct
    /// `(window, scope)` pair either window metric carries.
    pub fn window_series_of(&self, account: &str, agent: &str) -> BTreeSet<(String, String)> {
        self.series
            .keys()
            .filter(|key| {
                key.metric.is_window_metric() && key.account == account && key.agent == agent
            })
            .map(|key| (key.window.clone(), key.scope.clone()))
            .collect()
    }

    /// Every `(account, agent)` that has a series of the `(window, scope)`
    /// window, in order.
    pub fn accounts_with_window(&self, window: &str, scope: &str) -> BTreeSet<(String, String)> {
        self.series
            .keys()
            .filter(|key| {
                key.metric.is_window_metric() && key.window == window && key.scope == scope
            })
            .map(|key| (key.account.clone(), key.agent.clone()))
            .collect()
    }

    /// The readings of one window series, one per sample time at which
    /// either its utilization or its reset was sampled, in time order.
    pub fn window_readings(
        &self,
        account: &str,
        agent: &str,
        window: &str,
        scope: &str,
    ) -> Vec<LimitReading> {
        let utilization = self.series.get(&SeriesKey::window(
            Metric::WindowUtilizationRatio,
            account,
            agent,
            window,
            scope,
        ));
        let reset = self.series.get(&SeriesKey::window(
            Metric::WindowResetTimestampSeconds,
            account,
            agent,
            window,
            scope,
        ));
        let times: BTreeSet<i64> = utilization
            .into_iter()
            .chain(reset)
            .flat_map(|samples| samples.keys().copied())
            .collect();
        times
            .into_iter()
            .map(|at| LimitReading {
                at,
                account: account.to_string(),
                agent: agent.to_string(),
                window: window.to_string(),
                scope: scope.to_string(),
                utilization: utilization.and_then(|s| s.get(&at)).copied(),
                reset_at: reset.and_then(|s| s.get(&at)).copied(),
            })
            .collect()
    }

    /// The window instances of one window series, ordered by reset. Only
    /// current readings ([`LimitReading::is_current`]) count: a reading
    /// joins the instance whose reset is within [`RESET_TOLERANCE_SECONDS`]
    /// of its own, else it starts one, so a gap in the samples never splits
    /// an instance and a reset reported again after another one rejoins it.
    pub fn windows(
        &self,
        account: &str,
        agent: &str,
        window: &str,
        scope: &str,
    ) -> Vec<WindowInstance> {
        let mut instances: Vec<WindowInstance> = Vec::new();
        for reading in self.window_readings(account, agent, window, scope) {
            if !reading.is_current() {
                continue;
            }
            let Some(reset) = reading.reset_at else {
                continue;
            };
            let found = instances
                .iter_mut()
                .find(|instance| (instance.reset_at - reset).abs() <= RESET_TOLERANCE_SECONDS);
            let instance = match found {
                Some(instance) => instance,
                None => {
                    instances.push(WindowInstance {
                        account: account.to_string(),
                        agent: agent.to_string(),
                        window: window.to_string(),
                        scope: scope.to_string(),
                        reset_at: reset,
                        utilization: Vec::new(),
                        first_seen: reading.at,
                        last_seen: reading.at,
                    });
                    instances.last_mut().expect("just pushed")
                }
            };
            // Readings come in time order, so this is the latest one.
            instance.reset_at = reset;
            instance.last_seen = reading.at;
            if let Some(share) = reading.utilization {
                instance.utilization.push((reading.at, share));
            }
        }
        instances.sort_by(|a, b| a.reset_at.total_cmp(&b.reset_at));
        instances
    }

    /// The limit history of one window series as the unspent-limits-loss
    /// detector reads it (`crate::unspent_loss`, milestone LSM2): the same
    /// readings [`Self::windows`] cuts into instances, with the `limited`
    /// gauge's held-back samples as the recorded limits. The recording
    /// carries no claim and no fault evidence, so it has none.
    pub fn loss_history(
        &self,
        account: &str,
        agent: &str,
        window: &str,
        scope: &str,
    ) -> crate::unspent_loss::WindowHistory {
        use crate::unspent_loss::{LimitObservation, WindowClass, WindowHistory};
        let mut history = WindowHistory::new(agent, account, WindowClass::of_kind(window));
        history.readings = self
            .window_readings(account, agent, window, scope)
            .into_iter()
            .map(|reading| LimitObservation {
                at_ms: reading.at * 1000,
                used_ratio: reading.utilization,
                reset_at_ms: reading.reset_at.map(|reset| (reset * 1000.0).round() as i64),
                limited: false,
            })
            .collect();
        history.limited_ms = self
            .series
            .get(&SeriesKey::account(Metric::Limited, account, agent))
            .into_iter()
            .flat_map(|samples| samples.iter())
            .filter(|(_, value)| **value >= 0.5)
            .map(|(at, _)| at * 1000)
            .collect();
        history
    }

    /// The live sessions bound to `account` at sample time `at`, summed over
    /// the session agents. The proxy exports the gauge only for accounts with
    /// a live binding (`live_bindings` in
    /// `crates/llm-api-proxy/src/remote/observability.rs`), so no sample is 0.
    pub fn live_sessions_at(&self, account: &str, at: i64) -> u32 {
        self.series
            .iter()
            .filter(|(key, _)| key.metric == Metric::LiveSessions && key.account == account)
            .filter_map(|(_, samples)| samples.get(&at))
            .map(|value| value.max(0.0).round() as u32)
            .sum()
    }

    /// Whether the proxy held `(account, agent)` back at sample time `at`, or
    /// `None` when not sampled then.
    pub fn limited_at(&self, account: &str, agent: &str, at: i64) -> Option<bool> {
        self.series
            .get(&SeriesKey::account(Metric::Limited, account, agent))
            .and_then(|samples| samples.get(&at))
            .map(|value| *value >= 0.5)
    }

    /// Whether `(account, agent)` was ever held back in `[from, until)`.
    pub fn limited_during(&self, account: &str, agent: &str, from: i64, until: i64) -> bool {
        self.series
            .get(&SeriesKey::account(Metric::Limited, account, agent))
            .is_some_and(|samples| samples.range(from..until).any(|(_, value)| *value >= 0.5))
    }

    /// The account-wide windows the selection policy reads, as sampled at
    /// `at`: the `weekly` and `rolling_5h` windows of scope `""` when that
    /// step carries a current reading of them. The held-limit fields and the
    /// 5-hour-limit state are left at their "no telemetry" defaults; the
    /// recording does not carry them.
    pub fn account_limits_at(&self, account: &str, agent: &str, at: i64) -> AccountLimits {
        let reading = |window: &str| {
            self.window_readings(account, agent, window, "")
                .into_iter()
                .find(|reading| reading.at == at && reading.is_current())
                .map(|reading| reading.to_rate_limit_info())
        };
        AccountLimits {
            weekly: reading(WEEKLY_WINDOW),
            rolling_5h: reading(FIVE_HOUR_WINDOW),
            ..AccountLimits::default()
        }
    }

    /// Every sample as a replay event, in time order (ties in series-key
    /// order, so the stream is deterministic).
    pub fn events(&self) -> Vec<ReplayEvent> {
        let mut events = Vec::new();
        let mut windows = BTreeSet::new();
        for (key, samples) in &self.series {
            match key.metric {
                Metric::WindowUtilizationRatio | Metric::WindowResetTimestampSeconds => {
                    windows.insert((
                        key.account.clone(),
                        key.agent.clone(),
                        key.window.clone(),
                        key.scope.clone(),
                    ));
                }
                Metric::LiveSessions => {
                    events.extend(samples.iter().map(|(at, value)| ReplayEvent::Load {
                        at: *at,
                        account: key.account.clone(),
                        session_agent: key.agent.clone(),
                        live_sessions: value.max(0.0).round() as u32,
                    }))
                }
                Metric::Limited => {
                    events.extend(samples.iter().map(|(at, value)| ReplayEvent::Limited {
                        at: *at,
                        account: key.account.clone(),
                        agent: key.agent.clone(),
                        limited: *value >= 0.5,
                    }))
                }
                // The token counters feed the meter-weight fit, not a replay.
                Metric::AccountTokensTotal => {}
                Metric::Healthy => {
                    events.extend(samples.iter().map(|(at, value)| ReplayEvent::Healthy {
                        at: *at,
                        account: key.account.clone(),
                        agent: key.agent.clone(),
                        healthy: *value >= 0.5,
                    }))
                }
            }
        }
        for (account, agent, window, scope) in windows {
            events.extend(
                self.window_readings(&account, &agent, &window, &scope)
                    .into_iter()
                    .map(ReplayEvent::Reading),
            );
        }
        // A stable sort keeps the key order among events of one time.
        events.sort_by_key(ReplayEvent::at);
        events
    }
}

/// The definitions of the `MAS-AREQ7` baseline
/// (`specs/Credentials-Management.md#mas-areq7`, _Baseline_), as parameters,
/// so the backtest reports the numbers under stated definitions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineDefinition {
    /// The window whose completed instances are counted and whose readings
    /// bucket the load: `weekly`.
    pub window: String,
    /// Its scope: `""`, the account-wide window (not `overage_included`).
    pub scope: String,
    /// The agents whose windows are counted; empty means every agent.
    pub window_agents: Vec<String>,
    /// The agent whose accounts the load measure reads: `claude`.
    pub load_agent: String,
    /// A window "ended at 100%" when its end utilization is at least this.
    pub full_utilization: f64,
    /// A completed window counts only when it was observed at least this
    /// long (last minus first reading). 0 counts every window whose reset
    /// passed inside the recording.
    pub min_observed_seconds: i64,
    /// The load measure reads accounts with utilization below this (under
    /// 50% of the weekly quota spent).
    pub load_max_utilization: f64,
    /// The "under one day to the reset" bucket: `[0, near)` seconds.
    pub near_reset_seconds: f64,
    /// The "four to seven days left" bucket: `[from, to]` seconds.
    pub far_from_seconds: f64,
    pub far_to_seconds: f64,
}

impl Default for BaselineDefinition {
    fn default() -> Self {
        const DAY: f64 = 86_400.0;
        Self {
            window: WEEKLY_WINDOW.to_string(),
            scope: String::new(),
            window_agents: Vec::new(),
            load_agent: "claude".to_string(),
            full_utilization: 1.0,
            min_observed_seconds: 0,
            load_max_utilization: 0.5,
            near_reset_seconds: DAY,
            far_from_seconds: 4.0 * DAY,
            far_to_seconds: 7.0 * DAY,
        }
    }
}

/// One completed window of the baseline, in the order of its reset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletedWindow {
    pub account: String,
    pub agent: String,
    pub reset_at: f64,
    pub observed_seconds: i64,
    pub end_utilization: f64,
    /// Whether the proxy held the account back at any sample from the
    /// window's first reading to its reset.
    pub limited: bool,
}

/// The load of one days-to-reset bucket: live sessions summed over the
/// 5-minute samples of the accounts in the bucket, and the number of those
/// samples (each is 1/12 account-hour).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct LoadBucket {
    pub session_samples: u64,
    pub account_samples: u64,
}

impl LoadBucket {
    /// Average live sessions per account-hour: the mean of the gauge over the
    /// bucket's account samples, or `None` for an empty bucket.
    pub fn sessions_per_account_hour(&self) -> Option<f64> {
        (self.account_samples > 0)
            .then(|| self.session_samples as f64 / self.account_samples as f64)
    }

    /// The account-hours the bucket covers.
    pub fn account_hours(&self, step_seconds: i64) -> f64 {
        self.account_samples as f64 * step_seconds as f64 / 3600.0
    }
}

/// The `MAS-AREQ7` baseline numbers of a recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Baseline {
    pub definition: BaselineDefinition,
    /// The completed windows: every window instance whose reset passed at or
    /// before the recording's last sample, observed at least
    /// `min_observed_seconds`, with an end utilization.
    pub completed: Vec<CompletedWindow>,
    /// Ended at or above `full_utilization` and were held back.
    pub full_and_limited: usize,
    /// Ended at or above `full_utilization` and were never held back.
    pub full_never_limited: usize,
    /// Ended below `full_utilization` and were never held back.
    pub below_never_limited: usize,
    /// Ended below `full_utilization` and were held back.
    pub below_and_limited: usize,
    /// Lowest and highest end utilization of the windows that ended below
    /// `full_utilization`.
    pub below_end_utilization_range: Option<(f64, f64)>,
    /// `sum(1 - end utilization)` over the windows that ended below
    /// `full_utilization`: account-weeks of quota unspent.
    pub unspent_account_weeks: f64,
    /// Live load with under one day to the reset.
    pub near_reset_load: LoadBucket,
    /// Live load with four to seven days to the reset.
    pub far_from_reset_load: LoadBucket,
    pub step_seconds: i64,
}

impl Baseline {
    /// Near-reset over far-from-reset sessions per account-hour: measure (d)
    /// of `MAS-AREQ7` asks for at least 2.
    pub fn load_ratio(&self) -> Option<f64> {
        Some(
            self.near_reset_load.sessions_per_account_hour()?
                / self.far_from_reset_load.sessions_per_account_hour()?,
        )
    }
}

/// Computes the `MAS-AREQ7` baseline of `recording` under `definition`.
///
/// * A **completed window with a known end** is a window instance
///   ([`Recording::windows`]) of `definition.window`/`scope` whose reset is
///   at or before the last sample of the recording, so the recording saw it
///   end, and that was observed at least `min_observed_seconds`.
/// * Its **end utilization** is its last utilization reading before the
///   reset.
/// * It was **limited** when the `limited` gauge of its account was 1 at any
///   sample from its first reading to its reset.
/// * **Live sessions per account-hour**: at every sample time where a
///   `load_agent` account has a current reading of the window with
///   utilization below `load_max_utilization`, the account's live sessions
///   ([`Recording::live_sessions_at`], 0 without a sample) are added to the
///   bucket of its time to reset; the average is the mean over those account
///   samples, each one step (1/12 account-hour at 5 minutes) long.
pub fn compute_baseline(recording: &Recording, definition: &BaselineDefinition) -> Baseline {
    let last_sample = recording.time_range().map_or(i64::MIN, |(_, last)| last);
    let mut completed = Vec::new();
    let mut near = LoadBucket::default();
    let mut far = LoadBucket::default();
    for (account, agent) in recording.accounts_with_window(&definition.window, &definition.scope) {
        let counted =
            definition.window_agents.is_empty() || definition.window_agents.contains(&agent);
        if counted {
            for instance in
                recording.windows(&account, &agent, &definition.window, &definition.scope)
            {
                let Some(end_utilization) = instance.end_utilization() else {
                    continue;
                };
                if instance.reset_at > last_sample as f64
                    || instance.observed_seconds() < definition.min_observed_seconds
                {
                    continue;
                }
                completed.push(CompletedWindow {
                    limited: recording.limited_during(
                        &account,
                        &agent,
                        instance.first_seen,
                        instance.reset_at.ceil() as i64,
                    ),
                    account: account.clone(),
                    agent: agent.clone(),
                    reset_at: instance.reset_at,
                    observed_seconds: instance.observed_seconds(),
                    end_utilization,
                });
            }
        }
        if agent == definition.load_agent {
            for reading in
                recording.window_readings(&account, &agent, &definition.window, &definition.scope)
            {
                let (Some(share), Some(reset)) = (reading.utilization, reading.reset_at) else {
                    continue;
                };
                if !reading.is_current() || share >= definition.load_max_utilization {
                    continue;
                }
                let left = reset - reading.at as f64;
                let bucket = if left < definition.near_reset_seconds {
                    &mut near
                } else if (definition.far_from_seconds..=definition.far_to_seconds).contains(&left)
                {
                    &mut far
                } else {
                    continue;
                };
                bucket.account_samples += 1;
                bucket.session_samples +=
                    u64::from(recording.live_sessions_at(&account, reading.at));
            }
        }
    }
    completed.sort_by(|a, b| {
        a.reset_at
            .total_cmp(&b.reset_at)
            .then_with(|| a.account.cmp(&b.account))
            .then_with(|| a.agent.cmp(&b.agent))
    });
    let full = |window: &CompletedWindow| window.end_utilization >= definition.full_utilization;
    let count = |predicate: &dyn Fn(&CompletedWindow) -> bool| {
        completed.iter().filter(|w| predicate(w)).count()
    };
    let below: Vec<f64> =
        completed.iter().filter(|w| !full(w)).map(|w| w.end_utilization).collect();
    Baseline {
        full_and_limited: count(&|w| full(w) && w.limited),
        full_never_limited: count(&|w| full(w) && !w.limited),
        below_never_limited: count(&|w| !full(w) && !w.limited),
        below_and_limited: count(&|w| !full(w) && w.limited),
        below_end_utilization_range: below.iter().copied().fold(None, |range, share| {
            Some(range.map_or((share, share), |(low, high): (f64, f64)| {
                (low.min(share), high.max(share))
            }))
        }),
        unspent_account_weeks: below.iter().map(|share| (1.0 - share).max(0.0)).sum(),
        completed,
        near_reset_load: near,
        far_from_reset_load: far,
        step_seconds: recording.step_seconds(),
        definition: definition.clone(),
    }
}

// Unit tests of the reader on small invented recordings (no recorded data, no
// test doubles: the reader is a pure function of its input).
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const STEP: i64 = 300;
    const T0: i64 = 1_000_000_200;

    fn header() -> String {
        format!(
            r#"{{"kind":"header","format":"{FORMAT}","version":{FORMAT_VERSION},"step_seconds":{STEP},"start":0,"end":0}}"#
        )
    }

    fn series(
        metric: &str,
        account: &str,
        agent: &str,
        window: Option<(&str, &str)>,
        runs: &str,
    ) -> String {
        let window = window.map_or(String::new(), |(window, scope)| {
            format!(r#","window":"{window}","scope":"{scope}""#)
        });
        format!(
            r#"{{"kind":"series","metric":"{metric}","account":"{account}","agent":"{agent}"{window},"runs":{runs}}}"#
        )
    }

    fn parse(lines: &[String]) -> Result<Recording, ReplayError> {
        Recording::from_reader(lines.join("\n").as_bytes())
    }

    fn weekly(metric: &str, runs: &str) -> String {
        series(metric, "acct-a", "claude", Some((WEEKLY_WINDOW, "")), runs)
    }

    fn five_hour(metric: &str, runs: &str) -> String {
        series(
            metric,
            "acct-a",
            "claude",
            Some((FIVE_HOUR_WINDOW, "")),
            runs,
        )
    }

    #[test]
    fn runs_expand_to_samples_at_the_step() {
        let recording = parse(&[
            header(),
            weekly(
                "window_utilization_ratio",
                &format!("[[{T0},3,0.5],[{},1,0.75]]", T0 + 10 * STEP),
            ),
        ])
        .expect("parse");
        let key = SeriesKey::window(
            Metric::WindowUtilizationRatio,
            "acct-a",
            "claude",
            WEEKLY_WINDOW,
            "",
        );
        let samples: Vec<_> =
            recording.samples(&key).expect("series").iter().map(|(t, v)| (*t, *v)).collect();
        assert_eq!(
            samples,
            vec![
                (T0, 0.5),
                (T0 + STEP, 0.5),
                (T0 + 2 * STEP, 0.5),
                (T0 + 10 * STEP, 0.75)
            ]
        );
        assert_eq!(recording.time_range(), Some((T0, T0 + 10 * STEP)));
    }

    #[test]
    fn gzip_and_plain_input_read_the_same() {
        let lines = [
            header(),
            weekly("window_utilization_ratio", &format!("[[{T0},2,0.1]]")),
        ];
        let plain = parse(&lines).expect("plain");
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(lines.join("\n").as_bytes()).expect("compress");
        let gzip =
            Recording::from_reader(encoder.finish().expect("finish").as_slice()).expect("gzip");
        assert_eq!(plain, gzip);
    }

    #[test]
    fn the_window_label_keeps_five_hour_and_weekly_series_apart() {
        // The same account and agent carry a 5-hour and a weekly window at
        // the same sample times, with different values.
        let recording = parse(&[
            header(),
            five_hour("window_utilization_ratio", &format!("[[{T0},2,0.9]]")),
            five_hour(
                "window_reset_timestamp_seconds",
                &format!("[[{T0},2,{}]]", T0 + 3600),
            ),
            weekly("window_utilization_ratio", &format!("[[{T0},2,0.2]]")),
            weekly(
                "window_reset_timestamp_seconds",
                &format!("[[{T0},2,{}]]", T0 + 86_400),
            ),
        ])
        .expect("parse: the two windows do not conflict");
        let weekly = recording.windows("acct-a", "claude", WEEKLY_WINDOW, "");
        let short = recording.windows("acct-a", "claude", FIVE_HOUR_WINDOW, "");
        assert_eq!(weekly.len(), 1);
        assert_eq!(short.len(), 1);
        assert_eq!(weekly[0].reset_at, (T0 + 86_400) as f64);
        assert_eq!(weekly[0].end_utilization(), Some(0.2));
        assert_eq!(short[0].reset_at, (T0 + 3600) as f64);
        assert_eq!(short[0].end_utilization(), Some(0.9));
        let limits = recording.account_limits_at("acct-a", "claude", T0);
        assert_eq!(
            limits.weekly.as_ref().and_then(|w| w.usage_percent),
            Some(20)
        );
        assert_eq!(
            limits.weekly.as_ref().and_then(|w| w.window_seconds),
            Some(WEEK_SECONDS)
        );
        assert_eq!(
            limits.rolling_5h.as_ref().and_then(|w| w.usage_percent),
            Some(90)
        );
        assert_eq!(
            recording.window_series_of("acct-a", "claude"),
            BTreeSet::from([
                (FIVE_HOUR_WINDOW.to_string(), String::new()),
                (WEEKLY_WINDOW.to_string(), String::new())
            ])
        );
    }

    #[test]
    fn a_five_hour_sample_never_fills_a_gap_in_the_weekly_series() {
        // The weekly window is sampled at the first two steps only; the 5-hour
        // window at four. A reader that keyed the series without `window` and
        // let the weekly samples win where both exist would still fill the
        // weekly gap with the 5-hour samples: two more weekly readings, a
        // second weekly window (the 5-hour reset), and a weekly reading at a
        // step that has none. On the recorded fixture every 5-hour sample time
        // also carries a weekly sample, so only this test tells the two apart.
        let weekly_reset = T0 + 86_400;
        let five_hour_reset = T0 + 3600;
        let recording = parse(&[
            header(),
            weekly("window_utilization_ratio", &format!("[[{T0},2,0.3]]")),
            weekly(
                "window_reset_timestamp_seconds",
                &format!("[[{T0},2,{weekly_reset}]]"),
            ),
            five_hour("window_utilization_ratio", &format!("[[{T0},4,0.8]]")),
            five_hour(
                "window_reset_timestamp_seconds",
                &format!("[[{T0},4,{five_hour_reset}]]"),
            ),
        ])
        .expect("parse");
        let times: Vec<i64> = recording
            .window_readings("acct-a", "claude", WEEKLY_WINDOW, "")
            .iter()
            .map(|reading| reading.at)
            .collect();
        assert_eq!(times, vec![T0, T0 + STEP]);
        let weekly = recording.windows("acct-a", "claude", WEEKLY_WINDOW, "");
        assert_eq!(weekly.len(), 1, "{weekly:?}");
        assert_eq!(weekly[0].reset_at, weekly_reset as f64);
        assert_eq!(weekly[0].utilization, vec![(T0, 0.3), (T0 + STEP, 0.3)]);
        assert_eq!(weekly[0].last_seen, T0 + STEP);
        let limits = recording.account_limits_at("acct-a", "claude", T0 + 2 * STEP);
        assert_eq!(limits.weekly, None);
        assert_eq!(
            limits.rolling_5h.as_ref().and_then(|w| w.usage_percent),
            Some(80)
        );
    }

    #[test]
    fn the_scope_label_keeps_overage_apart_from_the_account_wide_window() {
        let recording = parse(&[
            header(),
            weekly("window_utilization_ratio", &format!("[[{T0},1,0.4]]")),
            series(
                "window_utilization_ratio",
                "acct-a",
                "claude",
                Some((WEEKLY_WINDOW, "overage_included")),
                &format!("[[{T0},1,0.0]]"),
            ),
        ])
        .expect("parse");
        assert_eq!(
            recording.accounts_with_window(WEEKLY_WINDOW, "").len(),
            1,
            "the account-wide weekly window"
        );
        let wide = recording.window_readings("acct-a", "claude", WEEKLY_WINDOW, "");
        assert_eq!(wide[0].utilization, Some(0.4));
    }

    #[test]
    fn a_reset_starts_a_new_window_and_stale_readings_are_dropped() {
        let reset_1 = T0 + 4 * STEP;
        let reset_2 = reset_1 + 7 * 86_400;
        let recording = parse(&[
            header(),
            // 0.5, 0.8, 1.0, 1.0 before the first reset; the fifth reading at
            // the reset still reports it (stale, the end-of-window lag); then
            // the next window, at 0.01.
            weekly(
                "window_utilization_ratio",
                &format!(
                    "[[{T0},1,0.5],[{},1,0.8],[{},2,1.0],[{reset_1},1,1.0],[{},2,0.01]]",
                    T0 + STEP,
                    T0 + 2 * STEP,
                    reset_1 + STEP
                ),
            ),
            weekly(
                "window_reset_timestamp_seconds",
                &format!("[[{T0},5,{reset_1}],[{},2,{reset_2}]]", reset_1 + STEP),
            ),
            series(
                "limited",
                "acct-a",
                "claude",
                None,
                &format!("[[{T0},3,0],[{},4,1]]", T0 + 3 * STEP),
            ),
        ])
        .expect("parse");
        let windows = recording.windows("acct-a", "claude", WEEKLY_WINDOW, "");
        assert_eq!(windows.len(), 2, "{windows:?}");
        assert_eq!(windows[0].reset_at, reset_1 as f64);
        assert_eq!(
            windows[0].utilization.len(),
            4,
            "the stale reading at the reset is dropped"
        );
        assert_eq!(windows[0].end_utilization(), Some(1.0));
        assert_eq!(
            (windows[0].first_seen, windows[0].last_seen),
            (T0, T0 + 3 * STEP)
        );
        assert_eq!(windows[1].reset_at, reset_2 as f64);
        assert_eq!(windows[1].end_utilization(), Some(0.01));
        assert!(recording.limited_during("acct-a", "claude", T0, reset_1));
        assert!(!recording.limited_during("acct-a", "claude", T0, T0 + 3 * STEP));
        assert_eq!(recording.limited_at("acct-a", "claude", T0), Some(false));
        assert_eq!(
            recording.limited_at("acct-a", "claude", T0 + 3 * STEP),
            Some(true)
        );
        assert_eq!(recording.limited_at("acct-a", "claude", T0 - STEP), None);
    }

    #[test]
    fn a_reading_whose_reset_is_not_after_its_sample_describes_no_window() {
        // A provider that reports the sample time as the reset (seen on Codex
        // weekly rows) yields no window instance.
        let recording = parse(&[
            header(),
            weekly("window_utilization_ratio", &format!("[[{T0},2,0]]")),
            weekly(
                "window_reset_timestamp_seconds",
                &format!("[[{T0},1,{}],[{},1,{}]]", T0 - 5, T0 + STEP, T0 + STEP),
            ),
        ])
        .expect("parse");
        assert!(recording.windows("acct-a", "claude", WEEKLY_WINDOW, "").is_empty());
    }

    #[test]
    fn a_gap_and_reset_jitter_do_not_split_a_window_and_a_flap_rejoins_it() {
        let reset = T0 + 86_400;
        let other = reset + 7 * 86_400;
        let recording = parse(&[
            header(),
            weekly(
                "window_utilization_ratio",
                &format!(
                    "[[{T0},2,0.2],[{},1,0.3],[{},1,0.4],[{},1,0.5]]",
                    T0 + 20 * STEP,
                    T0 + 21 * STEP,
                    T0 + 22 * STEP
                ),
            ),
            // Two readings, a 90-minute gap, a reading 40 s off, a flap to a
            // different reset, and the original reset again.
            weekly(
                "window_reset_timestamp_seconds",
                &format!(
                    "[[{T0},2,{reset}],[{},1,{}],[{},1,{other}],[{},1,{reset}]]",
                    T0 + 20 * STEP,
                    reset + 40,
                    T0 + 21 * STEP,
                    T0 + 22 * STEP
                ),
            ),
        ])
        .expect("parse");
        let windows = recording.windows("acct-a", "claude", WEEKLY_WINDOW, "");
        assert_eq!(windows.len(), 2, "{windows:?}");
        assert_eq!(
            windows[0].utilization,
            vec![
                (T0, 0.2),
                (T0 + STEP, 0.2),
                (T0 + 20 * STEP, 0.3),
                (T0 + 22 * STEP, 0.5)
            ]
        );
        assert_eq!(
            windows[0].reset_at, reset as f64,
            "the latest reading's reset"
        );
        assert_eq!(windows[1].utilization, vec![(T0 + 21 * STEP, 0.4)]);
    }

    #[test]
    fn overlapping_recordings_merge_and_conflicts_are_refused() {
        let first = parse(&[
            header(),
            weekly("window_utilization_ratio", &format!("[[{T0},3,0.5]]")),
        ])
        .expect("first");
        let second = parse(&[
            header(),
            weekly(
                "window_utilization_ratio",
                &format!("[[{},3,0.5]]", T0 + STEP),
            ),
        ])
        .expect("second");
        let mut merged = first.clone();
        merged.merge(&second).expect("the overlap carries equal values");
        let key = SeriesKey::window(
            Metric::WindowUtilizationRatio,
            "acct-a",
            "claude",
            WEEKLY_WINDOW,
            "",
        );
        assert_eq!(
            merged.samples(&key).expect("series").len(),
            4,
            "the union, de-duplicated"
        );

        let conflicting = parse(&[
            header(),
            weekly(
                "window_utilization_ratio",
                &format!("[[{},1,0.6]]", T0 + STEP),
            ),
        ])
        .expect("conflicting");
        let error = merged.merge(&conflicting).expect_err("a different value at the same time");
        assert!(
            matches!(error, ReplayError::Conflict { at, .. } if at == T0 + STEP),
            "{error}"
        );

        // Within one file, a run that repeats a sample with another value.
        let error = parse(&[
            header(),
            weekly(
                "window_utilization_ratio",
                &format!("[[{T0},2,0.5],[{},1,0.7]]", T0 + STEP),
            ),
        ])
        .expect_err("conflict inside one file");
        assert!(matches!(error, ReplayError::Conflict { .. }), "{error}");

        let other_step = Recording::new(60);
        assert!(matches!(
            merged.merge(&other_step),
            Err(ReplayError::StepMismatch(300, 60))
        ));
    }

    #[test]
    fn malformed_input_is_refused_with_its_line() {
        let cases: Vec<(Vec<String>, &str)> = vec![
            (vec![], "no header"),
            (
                vec![weekly("window_utilization_ratio", "[]")],
                "before the header",
            ),
            (vec![header(), header()], "second header"),
            (
                vec![header().replace(FORMAT, "other-format")],
                "this reader reads",
            ),
            (
                vec![header().replace("\"version\":1", "\"version\":2")],
                "version 2",
            ),
            (
                vec![header().replace("\"step_seconds\":300", "\"step_seconds\":0")],
                "step_seconds 0",
            ),
            (
                vec![
                    header(),
                    series("window_utilization_ratio", "acct-a", "claude", None, "[]"),
                ],
                "lacks a window",
            ),
            (
                vec![
                    header(),
                    series("limited", "acct-a", "claude", Some(("weekly", "")), "[]"),
                ],
                "has a window",
            ),
            (
                vec![
                    header(),
                    series("unknown_metric", "acct-a", "claude", None, "[]"),
                ],
                "unknown variant",
            ),
            (vec![header(), "not json".to_string()], "line 2"),
        ];
        for (lines, expected) in cases {
            let error = parse(&lines).expect_err(expected);
            assert!(
                error.to_string().contains(expected),
                "{expected:?} not in {error}"
            );
        }
        let mut recording = Recording::new(STEP);
        let key = SeriesKey::account(Metric::Limited, "acct-a", "claude");
        assert!(matches!(
            recording.insert(key, T0, f64::NAN),
            Err(ReplayError::NotFinite { .. })
        ));
    }

    #[test]
    fn live_sessions_sum_session_agents_and_a_missing_sample_is_zero() {
        let recording = parse(&[
            header(),
            series(
                "live_sessions",
                "acct-a",
                "claude",
                None,
                &format!("[[{T0},2,3]]"),
            ),
            series(
                "live_sessions",
                "acct-a",
                "codex",
                None,
                &format!("[[{T0},1,1]]"),
            ),
        ])
        .expect("parse");
        assert_eq!(recording.live_sessions_at("acct-a", T0), 4);
        assert_eq!(recording.live_sessions_at("acct-a", T0 + STEP), 3);
        assert_eq!(recording.live_sessions_at("acct-a", T0 + 2 * STEP), 0);
        assert_eq!(recording.live_sessions_at("acct-b", T0), 0);
    }

    #[test]
    fn events_come_in_time_order_with_every_series() {
        let recording = parse(&[
            header(),
            weekly(
                "window_utilization_ratio",
                &format!("[[{},1,0.5]]", T0 + STEP),
            ),
            weekly(
                "window_reset_timestamp_seconds",
                &format!("[[{},1,{}]]", T0 + STEP, T0 + 86_400),
            ),
            series(
                "live_sessions",
                "acct-a",
                "claude",
                None,
                &format!("[[{T0},1,2]]"),
            ),
            series(
                "limited",
                "acct-a",
                "claude",
                None,
                &format!("[[{},1,1]]", T0 + 2 * STEP),
            ),
            series(
                "healthy",
                "acct-a",
                "claude",
                None,
                &format!("[[{T0},1,1]]"),
            ),
        ])
        .expect("parse");
        let events = recording.events();
        assert_eq!(
            events.iter().map(ReplayEvent::at).collect::<Vec<_>>(),
            vec![T0, T0, T0 + STEP, T0 + 2 * STEP]
        );
        assert!(events.iter().any(|e| matches!(
            e,
            ReplayEvent::Load {
                live_sessions: 2,
                ..
            }
        )));
        assert!(events.iter().any(|e| matches!(e, ReplayEvent::Healthy { healthy: true, .. })));
        assert!(events.iter().any(|e| matches!(e, ReplayEvent::Limited { limited: true, .. })));
        let reading = events.iter().find_map(|e| match e {
            ReplayEvent::Reading(reading) => Some(reading),
            _ => None,
        });
        assert_eq!(
            reading.map(|r| (r.utilization, r.reset_at)),
            Some((Some(0.5), Some((T0 + 86_400) as f64)))
        );
    }

    #[test]
    fn the_baseline_counts_classify_and_bucket_by_its_definitions() {
        const DAY: i64 = 86_400;
        // acct-a: a window that ends at 1.0 and is limited, then an open one.
        // acct-b: a window that ends at 0.7, never limited.
        // acct-c: a window that resets after the recording ends (not completed).
        let a_reset = T0 + 2 * STEP;
        let b_reset = T0 + 3 * STEP;
        let lines = [
            header(),
            series(
                "window_utilization_ratio",
                "acct-a",
                "claude",
                Some(("weekly", "")),
                &format!("[[{T0},2,1.0],[{a_reset},2,0.1]]"),
            ),
            series(
                "window_reset_timestamp_seconds",
                "acct-a",
                "claude",
                Some(("weekly", "")),
                &format!(
                    "[[{T0},2,{a_reset}],[{a_reset},2,{}]]",
                    a_reset + 7 * DAY - STEP
                ),
            ),
            series(
                "limited",
                "acct-a",
                "claude",
                None,
                &format!("[[{T0},1,1]]"),
            ),
            series(
                "window_utilization_ratio",
                "acct-b",
                "claude",
                Some(("weekly", "")),
                &format!("[[{T0},3,0.7]]"),
            ),
            series(
                "window_reset_timestamp_seconds",
                "acct-b",
                "claude",
                Some(("weekly", "")),
                &format!("[[{T0},3,{b_reset}]]"),
            ),
            series(
                "limited",
                "acct-b",
                "claude",
                None,
                &format!("[[{T0},3,0]]"),
            ),
            series(
                "window_utilization_ratio",
                "acct-c",
                "claude",
                Some(("weekly", "")),
                &format!("[[{T0},1,0.6]]"),
            ),
            series(
                "window_reset_timestamp_seconds",
                "acct-c",
                "claude",
                Some(("weekly", "")),
                &format!("[[{T0},1,{}]]", T0 + 5 * DAY),
            ),
            // The 5-hour window must not add windows to the weekly count.
            series(
                "window_utilization_ratio",
                "acct-b",
                "claude",
                Some(("rolling_5h", "")),
                &format!("[[{T0},3,1.0]]"),
            ),
            series(
                "window_reset_timestamp_seconds",
                "acct-b",
                "claude",
                Some(("rolling_5h", "")),
                &format!("[[{T0},1,{}]]", T0 + STEP),
            ),
            series(
                "live_sessions",
                "acct-b",
                "claude",
                None,
                &format!("[[{T0},1,6],[{},1,2]]", T0 + STEP),
            ),
            series(
                "live_sessions",
                "acct-a",
                "claude",
                None,
                &format!("[[{a_reset},1,3]]"),
            ),
        ];
        let recording = parse(&lines).expect("parse");
        let baseline = compute_baseline(&recording, &BaselineDefinition::default());
        let completed: Vec<_> = baseline
            .completed
            .iter()
            .map(|w| (w.account.as_str(), w.end_utilization, w.limited))
            .collect();
        assert_eq!(
            completed,
            vec![("acct-a", 1.0, true), ("acct-b", 0.7, false)]
        );
        assert_eq!(baseline.full_and_limited, 1);
        assert_eq!(baseline.below_never_limited, 1);
        assert_eq!(baseline.full_never_limited + baseline.below_and_limited, 0);
        assert_eq!(baseline.below_end_utilization_range, Some((0.7, 0.7)));
        assert!((baseline.unspent_account_weeks - 0.3).abs() < 1e-12);
        // The load reads only readings under 50%: acct-b (0.7), acct-c (0.6)
        // and acct-a's first window (1.0) add none; acct-a's new window (0.1,
        // just under 7 days left) is in the far bucket with 3 and 0 sessions.
        assert_eq!(baseline.near_reset_load, LoadBucket::default());
        assert_eq!(
            baseline.far_from_reset_load,
            LoadBucket {
                session_samples: 3,
                account_samples: 2
            }
        );
        assert_eq!(
            baseline.far_from_reset_load.sessions_per_account_hour(),
            Some(1.5)
        );
        assert_eq!(baseline.load_ratio(), None);

        // A minimum observation time drops the windows seen for less.
        let long = compute_baseline(
            &recording,
            &BaselineDefinition {
                min_observed_seconds: 2 * STEP,
                ..BaselineDefinition::default()
            },
        );
        assert_eq!(long.completed.len(), 1);
        assert_eq!(long.completed[0].account, "acct-b");
    }

    #[test]
    fn the_fixture_path_defaults_under_the_crate() {
        // Only the default branch is checked: the environment is process-wide
        // and other tests may read it, so this test does not set it.
        if std::env::var_os(RECORDED_FIXTURE_ENV).is_none() {
            assert_eq!(
                recorded_fixture_path(),
                Path::new(env!("CARGO_MANIFEST_DIR")).join(DEFAULT_RECORDED_FIXTURE)
            );
        }
    }
}
