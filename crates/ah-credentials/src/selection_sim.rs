// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A minimal deterministic closed-loop simulator of account selection: the
//! subset of layer L-b of `specs/Account-Selection-Test-Strategy.md`
//! (`#sel-layers`) that milestone EWS6 needs to run experiment `X14`
//! (`specs/Credentials-Management.md` § Expiry-weighted ordering) and the
//! property runs of `SEL-P-S31` and `SEL-P-L22`. It is test support
//! (feature `test-support`), not product code, and it is not the planned
//! `selection-sim` crate: it has no oracle faults, no estimator, no planner
//! and no offline reference.
//!
//! # What it does
//!
//! A [`Trace`] is a fleet of accounts of one agent ([`SimAccount`]: weekly
//! resets, the share of the weekly and 5-hour windows one live session
//! spends per hour, presence, status, back-off, limit-book holds and tier)
//! and a workload of
//! sessions ([`SimSession`]: arrival and departure). [`simulate`] advances a
//! virtual clock in steps of [`Trace::step_seconds`]; nothing reads the
//! system clock. At every step, in this order:
//!
//! 1. weekly windows whose reset has come reset to 0 used (the reset times
//!    are the account's, recorded or generated), and 5-hour windows whose
//!    5 hours are over close;
//! 2. sessions whose departure has come end;
//! 3. the selector's view of each account's windows is refreshed
//!    ([`Telemetry`]);
//! 4. arriving sessions (first those that waited for admission and ask
//!    again) are bound, one at a time in session order, by
//!    [`place_admitted`]: the **real** selection library composed the way the
//!    proxy host composes steps 4 and 5 of
//!    `specs/Remote-LLM-Proxy-Account-Selection.md` § Which account a session
//!    gets (`crates/llm-api-proxy/src/remote/selection.rs`, `rank_candidates`).
//!    Without the admission stage ([`SimConfig::admission`] `None`) that is
//!    `select_assignments_with_tiers`, then `rank_load_fallback`, with the
//!    shipped hard exclusions and the cap of
//!    [`crate::PolicyWeights::max_concurrent_per_account`]; with it, it is
//!    `select_assignments_admitted` (the five-hour gate of `MAS-INV1` stage 2
//!    before the scores and the boost, the configured cap as the fail-safe,
//!    the shipped cap of 2 while an account's gate is unavailable), then
//!    `rank_load_fallback` over the accounts the gate did not deny, as
//!    `candidate_order_admitted` does, with the closed-state rows kept from
//!    one decision to the next;
//! 5. every live session on an account that is not at a limit spends its
//!    account's per-session share of the weekly window and, where the
//!    account has one, of the 5-hour window, which opens at the first spend
//!    after the previous one closed and closes 5 hours later (the Claude
//!    5-hour window); a window that reaches its limit holds the account
//!    (the proxy's limit book after a 429) until it resets, as does a hold
//!    of [`SimAccount::holds`] that the readings do not show;
//! 6. the sessions of an account that is held are re-bound by the runtime
//!    switch (alternates only: never the current account, never a held one)
//!    while an alternate exists; otherwise they stall and spend nothing. The
//!    sessions of an account that leaves the fleet are re-bound the same
//!    way, at the start of the step, and its open weekly window ends with
//!    what it spent;
//! 7. the measures sample the step.
//!
//! The selector sees only the [`crate::AccountCandidate`]s built from the
//! simulated state (the proxy host's limit book), never the trace itself. A
//! [`SimObserver`] sees every decision, which is how the property runs and
//! the site-parity check inspect it.
//!
//! # Inputs
//!
//! [`Trace::from_recording`] infers a trace from the recorded proxy series
//! ([`crate::replay::Recording`], milestone EWS2); its documentation states
//! every modelling assumption. [`generate_trace`] draws a synthetic trace
//! from a seed for the property runs: one seed, and one stream per random
//! process derived from `(seed, process name)` with [`SplitMix64`], so a
//! failing seed replays bit for bit.
//!
//! # Measures
//!
//! [`SimOutcome`] carries the counts of measures (a) to (d) of `MAS-AREQ7`
//! under [`MeasureDefinition`], and the window ends `FM-23` sums.
//! [`SimOutcome::weekly`] carries those of `MAS-AREQ9` (experiment `X15`)
//! for the accounts the weekly gate decides ([`WeeklyGateTally`]).
//!
//! # Accounts with no 5-hour limit
//!
//! A trace marks no account "verified": an account whose
//! [`SimAccount::five_hour`] is `None` simply has no `rolling_5h` row in the
//! selector's view, as an account the provider reports no 5-hour window for.
//! Its 5-hour limit state is the one the production derivation
//! (`ah_account_limits::five_hour_limit_state`) gives an account with no
//! marker and no 5-hour window: `unknown` (no evidence), which is
//! [`AccountLimits`]'s default. The library's `gating_window` then gates it
//! on its weekly window whenever it has a weekly reading (`MAS-INV31`: an
//! `unknown` account with no window of 24 hours or less), and the weekly
//! gate is unavailable (the shipped cap of 2) while that reading is older
//! than `telemetry-max-age` (`OD-41`). An account with a 5-hour model gets a
//! `rolling_5h` row at every view, so it is gated on it as before. Nothing in
//! the simulator chooses the window: the library derives it at every
//! decision.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use chrono::{DateTime, Utc};

use crate::account_limits::AccountLimits;
use crate::admission::{
    ADMISSION_RELATIVE_TOLERANCE, AdmissionConfig, GateStateRow, GatingWindow,
    WeeklyAdmissionConfig, default_forecast,
};
use crate::replay::{
    CompletedWindow, FIVE_HOUR_WINDOW, LimitReading, LoadBucket, Metric, RESET_TOLERANCE_SECONDS,
    Recording, WEEKLY_WINDOW,
};
use crate::rotation::RotationState;
use crate::selection::{
    AccountCandidate, LoadFallbackDecider, PolicyWeights, rank_load_fallback,
    select_assignments_admitted, select_assignments_with_tiers,
};
use crate::selection_admission::{AdmissionInputs, AdmissionWait, LaunchClass, SlotAdmission};
use crate::types::{Account, AccountStatus, AgentSoftware, RateLimitInfo};

/// The length of the weekly window, seconds.
pub const WEEK_SECONDS: f64 = 7.0 * 86_400.0;
/// The length of the Claude 5-hour window, seconds.
pub const FIVE_HOURS_SECONDS: f64 = 5.0 * 3_600.0;
const DAY: f64 = 86_400.0;

/// Why a trace cannot be built.
#[derive(Debug, thiserror::Error)]
pub enum SimError {
    #[error("the recording holds no sample")]
    EmptyRecording,
    #[error("the recording holds no account of the agent {0}")]
    NoAccounts(String),
}

// ============================================================================
// Randomness
// ============================================================================

/// SplitMix64 (<https://prng.di.unimi.it/splitmix64.c>): a counter-based
/// generator, the seeding generator the test strategy names. One stream per
/// random process ([`SplitMix64::stream`]), so adding a process never
/// perturbs another stream. The strategy seeds ChaCha8 from it; this
/// simulator draws from SplitMix64 directly, which is enough for test
/// traces and needs no dependency.
#[derive(Debug, Clone)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// A generator seeded with `seed`.
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// The stream of the random process `process` of run `seed`: the seed
    /// mixed with the FNV-1a hash of the process name
    /// (<http://www.isthe.com/chongo/tech/comp/fnv/>).
    pub fn stream(seed: u64, process: &str) -> Self {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in process.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        let mut stream = Self::new(seed ^ hash);
        stream.next_u64();
        stream
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`, 53 bits.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `[low, high)`.
    pub fn uniform(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.next_f64()
    }

    /// True with probability `p`.
    pub fn chance(&mut self, p: f64) -> bool {
        self.next_f64() < p
    }

    /// Uniform in `0..n` (`0` when `n` is 0).
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next_u64() % n }
    }

    /// Exponentially distributed with mean `mean`.
    pub fn exponential(&mut self, mean: f64) -> f64 {
        -mean * (1.0 - self.next_f64()).ln()
    }

    /// Poisson distributed with mean `mean` (Knuth's method; small means).
    pub fn poisson(&mut self, mean: f64) -> u32 {
        let limit = (-mean).exp();
        let mut product = self.next_f64();
        let mut count = 0;
        while product > limit && count < 10_000 {
            product *= self.next_f64();
            count += 1;
        }
        count
    }
}

// ============================================================================
// Traces
// ============================================================================

/// The weekly window of a simulated account.
#[derive(Debug, Clone, PartialEq)]
pub struct WeeklyModel {
    /// Every weekly reset of the account, Unix seconds, ascending, covering
    /// the trace.
    pub resets: Vec<f64>,
    /// The used share when the account joins the trace.
    pub initial_used: f64,
    /// The share of the weekly window one live session spends per hour.
    pub burn_per_session_hour: f64,
    /// Whether the selector receives a weekly reading. `false` models an
    /// account that reports none (`MAS-INV4`): its window still binds it.
    pub reported: bool,
}

/// The 5-hour window of a simulated account. An account without one has no
/// 5-hour limit: none is invented (AL48-SEL) and the selector receives no
/// 5-hour reading.
#[derive(Debug, Clone, PartialEq)]
pub struct FiveHourModel {
    /// The share of the 5-hour window one live session spends per hour.
    pub burn_per_session_hour: f64,
    /// A window open when the account joins: `(used share, closes at)`.
    pub initial: Option<(f64, f64)>,
}

/// One account of a trace.
#[derive(Debug, Clone, PartialEq)]
pub struct SimAccount {
    pub name: String,
    /// The registry status; the proxy considers only `Active` accounts.
    pub status: AccountStatus,
    /// The preference tier (lower is preferred), as the proxy host derives
    /// it (policy tier, then its configured default account).
    pub tier: usize,
    /// The account is in the fleet from `present_from` to `present_until`
    /// (sample times, inclusive).
    pub present_from: i64,
    pub present_until: i64,
    pub weekly: Option<WeeklyModel>,
    pub five_hour: Option<FiveHourModel>,
    /// Intervals `[from, until)` in which the health probe backs the account
    /// off (`next_verify_after` is `until`): a hard exclusion of the scored
    /// selection.
    pub backoff: Vec<(i64, i64)>,
    /// Intervals `[from, until)` in which the proxy's limit book holds the
    /// account for a reason its weekly and 5-hour readings do not show (a
    /// 429 from another window, a credential fault): it is held, and its
    /// readings still show room.
    pub holds: Vec<(i64, i64)>,
}

impl SimAccount {
    /// Whether the weekly gate decides this account in a run with the
    /// admission stage: it has no 5-hour model (no `rolling_5h` row reaches
    /// the selector) and a reported weekly window (module documentation).
    pub fn weekly_gated(&self) -> bool {
        self.five_hour.is_none() && self.weekly.as_ref().is_some_and(|model| model.reported)
    }
}

/// One session of a trace.
#[derive(Debug, Clone, PartialEq)]
pub struct SimSession {
    pub id: u64,
    /// When it asks for an account, Unix seconds.
    pub arrival: i64,
    /// When it ends, Unix seconds (after `arrival`).
    pub departure: i64,
    /// A session already live when the trace starts, on this account (an
    /// index into [`Trace::accounts`]): bound without a decision.
    pub initial_account: Option<usize>,
}

/// A fleet and its workload.
#[derive(Debug, Clone, PartialEq)]
pub struct Trace {
    pub step_seconds: i64,
    /// The first and last step, Unix seconds.
    pub start: i64,
    pub end: i64,
    pub accounts: Vec<SimAccount>,
    /// Sessions in arrival order.
    pub sessions: Vec<SimSession>,
}

/// How [`Trace::from_recording`] reads a recording.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedTraceOptions {
    /// The account agent whose fleet is replayed: `claude`. The other agents'
    /// accounts are selected independently and have no usable weekly series
    /// in the recording (EWS2).
    pub agent: String,
    /// Two consecutive readings further apart than this many steps are not a
    /// spending interval (a gap in the recording).
    pub max_pair_gap_steps: i64,
    /// A burn rate is estimated only from at least this many session-hours;
    /// otherwise the fleet median is used.
    pub min_session_hours: f64,
}

impl Default for RecordedTraceOptions {
    fn default() -> Self {
        Self {
            agent: "claude".to_string(),
            max_pair_gap_steps: 3,
            min_session_hours: 1.0,
        }
    }
}

/// What [`Trace::from_recording`] inferred for one account.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedAccountFit {
    pub account: String,
    /// Weekly share per live session-hour, when estimable.
    pub weekly_rate: Option<f64>,
    /// The session-hours behind it, and the positive increments of the
    /// used share over them.
    pub weekly_session_hours: f64,
    pub weekly_increments: f64,
    /// 5-hour share per live session-hour; `None` means no 5-hour window is
    /// modelled.
    pub five_hour_rate: Option<f64>,
    pub five_hour_session_hours: f64,
}

/// A trace inferred from a recording, with what was inferred.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedTrace {
    pub trace: Trace,
    pub fits: Vec<RecordedAccountFit>,
    /// The weekly rate given to an account without an estimate.
    pub median_weekly_rate: f64,
    /// Sessions that arrive after the start (each is one binding).
    pub arrivals: usize,
    /// Sessions live at the start (bound as recorded, no decision).
    pub initial_sessions: usize,
}

/// One spending estimate: positive increments of the used share over the
/// live session-hours of the intervals they were measured on.
#[derive(Debug, Default, Clone, Copy)]
struct BurnEstimate {
    increments: f64,
    session_hours: f64,
}

impl BurnEstimate {
    fn rate(self, min_session_hours: f64) -> Option<f64> {
        (self.session_hours >= min_session_hours && self.increments > 0.0)
            .then(|| self.increments / self.session_hours)
    }
}

fn estimate_burn(
    readings: &[LimitReading],
    live: Option<&BTreeMap<i64, u32>>,
    limited: impl Fn(i64) -> bool,
    max_gap_seconds: i64,
) -> BurnEstimate {
    let current: Vec<(i64, f64, f64)> = readings
        .iter()
        .filter(|reading| reading.is_current())
        .filter_map(|reading| Some((reading.at, reading.utilization?, reading.reset_at?)))
        .collect();
    let mut estimate = BurnEstimate::default();
    for pair in current.windows(2) {
        let ((t0, u0, r0), (t1, u1, r1)) = (pair[0], pair[1]);
        // Not one spending interval: a gap, another window, or an account
        // held at a limit (its sessions stall and spend nothing).
        if t1 - t0 > max_gap_seconds || (r1 - r0).abs() > RESET_TOLERANCE_SECONDS || limited(t0) {
            continue;
        }
        estimate.increments += (u1 - u0).max(0.0);
        let sessions = live.and_then(|samples| samples.get(&t0)).copied().unwrap_or(0);
        estimate.session_hours += f64::from(sessions) * (t1 - t0) as f64 / 3600.0;
    }
    estimate
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    })
}

impl Trace {
    /// Infers a trace from a recording of the proxy's series.
    ///
    /// **Modelling assumptions** (each is a choice of this replay, stated so
    /// the backtest can be judged by it):
    ///
    /// * **Fleet.** The accounts of `options.agent` that have a `limited`,
    ///   `healthy` or window series. An account is in the fleet from its
    ///   first to its last sample of any series. All are `Active` and tier 0
    ///   (the fleet configures no default account, `MAS-AREQ7`). The
    ///   recording has no unhealthy sample, so no back-off is modelled.
    /// * **Weekly resets** are the recorded ones (the window instances of
    ///   [`Recording::windows`]), extended by whole weeks before and after.
    ///   The used share when the account joins is its first current weekly
    ///   reading; after that it is simulated. An account with no weekly
    ///   window instance has no weekly model.
    /// * **Spending.** Every live session of an account spends the same
    ///   share of its windows per hour: the account's recorded positive
    ///   increments of the used share, over the recorded live session-hours
    ///   of the same intervals (consecutive current readings at most
    ///   `max_pair_gap_steps` apart, of one window instance, not while the
    ///   account was held). All recorded spending is attributed to the
    ///   proxy's sessions, so spending outside the proxy is folded into the
    ///   rate. A session's rate depends on the account it is on (the plan's
    ///   size), not on the session. Below `min_session_hours` of evidence
    ///   the weekly rate is the fleet median.
    /// * **5-hour window.** An account whose `rolling_5h` series yields a
    ///   rate has a 5-hour window, opened by the first spend after the
    ///   previous one closed and closed 5 hours later; one open when the
    ///   account joins starts from that reading. An account with no rate
    ///   (no series, or never seen spending in it) has no 5-hour limit
    ///   modelled and the selector receives no 5-hour reading for it.
    /// * **Demand.** The recorded live-session gauge, summed over session
    ///   agents, is the workload: a rise of an account's count by `k` at a
    ///   sample is `k` arrivals, a fall by `k` ends its `k` oldest sessions
    ///   (first in, first out). A step with no sample of any series (the
    ///   proxy host was down) changes nothing. The sessions live at the
    ///   start stay on their recorded account. Arrival and departure times,
    ///   not accounts, carry over to the simulation: the simulated selection
    ///   binds every arrival again. The gauge counts a session as live
    ///   while it was used in the last 30 minutes, so these are the
    ///   sessions the selector counts as load.
    pub fn from_recording(
        recording: &Recording,
        options: &RecordedTraceOptions,
    ) -> Result<RecordedTrace, SimError> {
        let (start, end) = recording.time_range().ok_or(SimError::EmptyRecording)?;
        let step = recording.step_seconds();
        let agent = options.agent.as_str();

        let mut sampled: BTreeSet<i64> = BTreeSet::new();
        let mut presence: BTreeMap<String, (i64, i64)> = BTreeMap::new();
        let mut live: BTreeMap<String, BTreeMap<i64, u32>> = BTreeMap::new();
        let mut fleet: BTreeSet<String> = BTreeSet::new();
        for (key, samples) in recording.series() {
            let (Some(first), Some(last)) = (samples.keys().next(), samples.keys().next_back())
            else {
                continue;
            };
            sampled.extend(samples.keys().copied());
            let span = presence.entry(key.account.clone()).or_insert((*first, *last));
            span.0 = span.0.min(*first);
            span.1 = span.1.max(*last);
            match key.metric {
                Metric::LiveSessions => {
                    let counts = live.entry(key.account.clone()).or_default();
                    for (at, value) in samples {
                        *counts.entry(*at).or_insert(0) += value.max(0.0).round() as u32;
                    }
                }
                Metric::Limited
                | Metric::Healthy
                | Metric::WindowUtilizationRatio
                | Metric::WindowResetTimestampSeconds
                    if key.agent == agent =>
                {
                    fleet.insert(key.account.clone());
                }
                _ => {}
            }
        }
        if fleet.is_empty() {
            return Err(SimError::NoAccounts(options.agent.clone()));
        }

        let max_gap = options.max_pair_gap_steps.max(1) * step;
        let mut fits = Vec::new();
        let mut weekly_estimates = Vec::new();
        for account in &fleet {
            let limited = |at: i64| recording.limited_at(account, agent, at).unwrap_or(false);
            let weekly = estimate_burn(
                &recording.window_readings(account, agent, WEEKLY_WINDOW, ""),
                live.get(account),
                limited,
                max_gap,
            );
            let five_hour = estimate_burn(
                &recording.window_readings(account, agent, FIVE_HOUR_WINDOW, ""),
                live.get(account),
                limited,
                max_gap,
            );
            weekly_estimates.push(weekly);
            fits.push(RecordedAccountFit {
                account: account.clone(),
                weekly_rate: weekly.rate(options.min_session_hours),
                weekly_session_hours: weekly.session_hours,
                weekly_increments: weekly.increments,
                five_hour_rate: five_hour.rate(options.min_session_hours),
                five_hour_session_hours: five_hour.session_hours,
            });
        }
        let mut rates: Vec<f64> = fits.iter().filter_map(|fit| fit.weekly_rate).collect();
        let median_weekly_rate = median(&mut rates).unwrap_or(0.0);

        let mut accounts = Vec::new();
        for (account, fit) in fleet.iter().zip(&fits) {
            let (present_from, present_until) =
                presence.get(account).copied().unwrap_or((start, end));
            let instances = recording.windows(account, agent, WEEKLY_WINDOW, "");
            let weekly = instances.first().map(|first| {
                let mut resets: Vec<f64> = instances.iter().map(|w| w.reset_at).collect();
                let mut earlier = first.reset_at - WEEK_SECONDS;
                while earlier > start as f64 - WEEK_SECONDS {
                    resets.insert(0, earlier);
                    earlier -= WEEK_SECONDS;
                }
                let mut later = resets.last().copied().unwrap_or(first.reset_at) + WEEK_SECONDS;
                while later < end as f64 + 2.0 * WEEK_SECONDS {
                    resets.push(later);
                    later += WEEK_SECONDS;
                }
                let initial_used = recording
                    .window_readings(account, agent, WEEKLY_WINDOW, "")
                    .into_iter()
                    .filter(|reading| reading.is_current() && reading.at >= present_from)
                    .find_map(|reading| reading.utilization)
                    .unwrap_or(0.0);
                WeeklyModel {
                    resets,
                    initial_used: initial_used.clamp(0.0, 1.0),
                    burn_per_session_hour: fit.weekly_rate.unwrap_or(median_weekly_rate),
                    reported: true,
                }
            });
            let five_hour = fit.five_hour_rate.map(|rate| FiveHourModel {
                burn_per_session_hour: rate,
                initial: recording
                    .window_readings(account, agent, FIVE_HOUR_WINDOW, "")
                    .into_iter()
                    .find(|reading| {
                        reading.is_current()
                            && reading.utilization.is_some()
                            && reading.at >= present_from
                            && reading.at <= present_from + step
                    })
                    .and_then(|reading| {
                        Some((reading.utilization?.clamp(0.0, 1.0), reading.reset_at?))
                    }),
            });
            accounts.push(SimAccount {
                name: account.clone(),
                status: AccountStatus::Active,
                tier: 0,
                present_from,
                present_until,
                weekly,
                five_hour,
                backoff: Vec::new(),
                holds: Vec::new(),
            });
        }

        // Sessions: first in, first out per account.
        let mut sessions: Vec<SimSession> = Vec::new();
        let mut initial_sessions = 0;
        for (index, account) in fleet.iter().enumerate() {
            let counts = live.get(account);
            let mut queue: VecDeque<usize> = VecDeque::new();
            let mut previous: u32 = 0;
            for at in &sampled {
                let now = counts.and_then(|c| c.get(at)).copied().unwrap_or(0);
                if *at == start {
                    for _ in 0..now {
                        queue.push_back(sessions.len());
                        sessions.push(SimSession {
                            id: 0,
                            arrival: start,
                            departure: i64::MAX,
                            initial_account: Some(index),
                        });
                        initial_sessions += 1;
                    }
                } else if now > previous {
                    for _ in previous..now {
                        queue.push_back(sessions.len());
                        sessions.push(SimSession {
                            id: 0,
                            arrival: *at,
                            departure: i64::MAX,
                            initial_account: None,
                        });
                    }
                } else {
                    for _ in now..previous {
                        if let Some(ended) = queue.pop_front() {
                            sessions[ended].departure = *at;
                        }
                    }
                }
                previous = now;
            }
            for open in queue {
                sessions[open].departure = end + step;
            }
        }
        sessions.sort_by_key(|session| (session.arrival, session.initial_account.is_none()));
        for (id, session) in sessions.iter_mut().enumerate() {
            session.id = id as u64;
        }
        let arrivals = sessions.len() - initial_sessions;
        Ok(RecordedTrace {
            trace: Trace {
                step_seconds: step,
                start,
                end,
                accounts,
                sessions,
            },
            fits,
            median_weekly_rate,
            arrivals,
            initial_sessions,
        })
    }
}

/// The ranges [`generate_trace`] draws from.
#[derive(Debug, Clone, PartialEq)]
pub struct GeneratorConfig {
    pub min_accounts: usize,
    pub max_accounts: usize,
    /// Trace length, days.
    pub days: f64,
    pub step_seconds: i64,
    /// The fleet-wide arrival rate is drawn from `[1, max)` per hour.
    pub max_arrivals_per_hour: f64,
    /// The mean session length is drawn from `[0.3, max)` hours.
    pub max_mean_session_hours: f64,
    /// Probability that an account reports no weekly reading.
    pub p_unreported_weekly: f64,
    /// Probability that an account has no 5-hour limit.
    pub p_no_five_hour: f64,
    /// Probability that an account is not `Active`.
    pub p_inactive: f64,
    /// Probability that an account is backed off once.
    pub p_backoff: f64,
    /// Probability that the limit book holds an account once for a reason
    /// its readings do not show.
    pub p_hold: f64,
    /// Probability that an account joins after the start.
    pub p_late_join: f64,
    /// Tiers are drawn from `0..=max_tier`.
    pub max_tier: usize,
}

impl Default for GeneratorConfig {
    fn default() -> Self {
        Self {
            min_accounts: 3,
            max_accounts: 8,
            days: 3.0,
            step_seconds: 300,
            max_arrivals_per_hour: 8.0,
            max_mean_session_hours: 2.0,
            p_unreported_weekly: 0.15,
            p_no_five_hour: 0.2,
            p_inactive: 0.1,
            p_backoff: 0.15,
            p_hold: 0.2,
            p_late_join: 0.1,
            max_tier: 0,
        }
    }
}

/// A synthetic trace drawn from `seed`: accounts with weekly resets spread
/// over the week, used shares from fresh to spent (some below the 2% floor
/// of the overdue boost, some at the limit), accounts with no weekly
/// reading, without a 5-hour limit, not active, backed off for a while,
/// held by the limit book for a while for a reason their readings do not
/// show, or joining late, and Poisson arrivals with exponential session
/// lengths.
pub fn generate_trace(seed: u64, config: &GeneratorConfig) -> Trace {
    let mut fleet = SplitMix64::stream(seed, "fleet");
    let mut workload = SplitMix64::stream(seed, "sessions");
    let mut holds = SplitMix64::stream(seed, "holds");
    let step = config.step_seconds.max(1);
    let start: i64 = 1_800_000_000 - 1_800_000_000 % step;
    let end = start + ((config.days * DAY) as i64 / step) * step;
    let count = config.min_accounts
        + fleet.below((config.max_accounts.saturating_sub(config.min_accounts) + 1) as u64)
            as usize;
    let mut accounts = Vec::with_capacity(count);
    for index in 0..count {
        let first_reset = start as f64 + fleet.uniform(0.0, WEEK_SECONDS);
        let resets: Vec<f64> = (-1..4).map(|k| first_reset + f64::from(k) * WEEK_SECONDS).collect();
        let initial_used = if fleet.chance(0.15) {
            fleet.uniform(0.97, 1.0)
        } else {
            fleet.uniform(0.0, 0.95)
        };
        let weekly = WeeklyModel {
            resets,
            initial_used,
            burn_per_session_hour: fleet.uniform(0.002, 0.02),
            reported: !fleet.chance(config.p_unreported_weekly),
        };
        let five_hour = (!fleet.chance(config.p_no_five_hour)).then(|| FiveHourModel {
            burn_per_session_hour: fleet.uniform(0.02, 0.15),
            initial: fleet.chance(0.5).then(|| {
                (
                    fleet.uniform(0.0, 1.0),
                    start as f64 + fleet.uniform(600.0, FIVE_HOURS_SECONDS),
                )
            }),
        });
        let status = if fleet.chance(config.p_inactive) {
            if fleet.chance(0.5) {
                AccountStatus::Inactive
            } else {
                AccountStatus::Expired
            }
        } else {
            AccountStatus::Active
        };
        let backoff = if fleet.chance(config.p_backoff) {
            let from = start + (fleet.uniform(0.0, config.days * DAY) as i64 / step) * step;
            vec![(from, from + fleet.uniform(3600.0, 12.0 * 3600.0) as i64)]
        } else {
            Vec::new()
        };
        let present_from = if fleet.chance(config.p_late_join) {
            start + (fleet.uniform(0.0, config.days * DAY / 2.0) as i64 / step) * step
        } else {
            start
        };
        accounts.push(SimAccount {
            name: format!("acct-{:02}", index + 1),
            status,
            tier: fleet.below(config.max_tier as u64 + 1) as usize,
            present_from,
            present_until: end,
            weekly: Some(weekly),
            five_hour,
            backoff,
            holds: if holds.chance(config.p_hold) {
                let from = start + (holds.uniform(0.0, config.days * DAY) as i64 / step) * step;
                vec![(from, from + holds.uniform(1800.0, 6.0 * 3600.0) as i64)]
            } else {
                Vec::new()
            },
        });
    }
    // Names are not in reset order: shuffle them so the name and reset
    // tie-breaks disagree as often as they agree.
    for index in (1..accounts.len()).rev() {
        let other = fleet.below(index as u64 + 1) as usize;
        let (left, right) = (accounts[index].name.clone(), accounts[other].name.clone());
        accounts[index].name = right;
        accounts[other].name = left;
    }

    let arrivals_per_hour = workload.uniform(1.0, config.max_arrivals_per_hour.max(1.0));
    let mean_hours = workload.uniform(0.3, config.max_mean_session_hours.max(0.3));
    let mut sessions = Vec::new();
    let active_at_start: Vec<usize> = accounts
        .iter()
        .enumerate()
        .filter(|(_, a)| a.present_from == start && a.status == AccountStatus::Active)
        .map(|(i, _)| i)
        .collect();
    for _ in 0..workload.below(2 * count as u64) {
        if active_at_start.is_empty() {
            break;
        }
        let account = active_at_start[workload.below(active_at_start.len() as u64) as usize];
        let length = ((workload.exponential(mean_hours) * 3600.0) as i64 / step + 1) * step;
        sessions.push(SimSession {
            id: 0,
            arrival: start,
            departure: start + length,
            initial_account: Some(account),
        });
    }
    let mut at = start + step;
    while at <= end {
        for _ in 0..workload.poisson(arrivals_per_hour * step as f64 / 3600.0) {
            let length = ((workload.exponential(mean_hours) * 3600.0) as i64 / step + 1) * step;
            sessions.push(SimSession {
                id: 0,
                arrival: at,
                departure: at + length,
                initial_account: None,
            });
        }
        at += step;
    }
    for (id, session) in sessions.iter_mut().enumerate() {
        session.id = id as u64;
    }
    Trace {
        step_seconds: step,
        start,
        end,
        accounts,
        sessions,
    }
}

// ============================================================================
// Decisions
// ============================================================================

/// Why a decision is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionPurpose {
    /// A new session asks for an account (a binding).
    Arrival,
    /// The runtime switch of a session whose account is at a limit or left
    /// the fleet: alternates only.
    Rebind,
}

/// Everything one decision sees: the proxy host's inputs.
#[derive(Debug, Clone, Copy)]
pub struct DecisionView<'a> {
    pub now: DateTime<Utc>,
    pub purpose: DecisionPurpose,
    /// The accounts in the fleet now, in name order, each with the
    /// selector's view of its windows (`limits`; `limit_reached` set while
    /// it is held) and its live sessions.
    pub candidates: &'a [AccountCandidate],
    /// Index-aligned: the account is held at a limit (the limit book).
    pub limited: &'a [bool],
    /// Index-aligned preference tiers.
    pub tiers: &'a [usize],
    /// The session's current account, never returned (a rebind).
    pub exclude: Option<usize>,
    pub weights: &'a PolicyWeights,
    pub rotation: &'a RotationState,
    pub agent: &'a AgentSoftware,
    /// The five-hour admission stage (`MAS-INV1` stage 2), as the proxy host
    /// passes it to `candidate_order_admitted`: the opening's launch class,
    /// the closed-state rows it holds and the shipped cap of 2 while an
    /// account's gate is unavailable. `None` is the selection without the
    /// stage (the cap of [`PolicyWeights::max_concurrent_per_account`]).
    pub admission: Option<&'a AdmissionInputs>,
}

impl DecisionView<'_> {
    /// A runtime switch: no load fallback onto a held account.
    pub fn alternates_only(&self) -> bool {
        self.purpose == DecisionPurpose::Rebind
    }

    /// The indices the proxy considers: `Active`, not excluded.
    pub fn eligible(&self) -> Vec<usize> {
        (0..self.candidates.len())
            .filter(|i| self.candidates[*i].account.status == AccountStatus::Active)
            .filter(|i| Some(*i) != self.exclude)
            .collect()
    }

    /// The pool of the scored selection: eligible and not held, in
    /// candidate order.
    pub fn scored_pool(&self) -> Vec<usize> {
        self.eligible()
            .into_iter()
            .filter(|i| !self.limited.get(*i).copied().unwrap_or(false))
            .collect()
    }

    /// The candidates and tiers at `indices`, in that order.
    fn subset(&self, indices: &[usize]) -> (Vec<AccountCandidate>, Vec<usize>) {
        (
            indices.iter().map(|i| self.candidates[*i].clone()).collect(),
            indices.iter().map(|i| self.tiers.get(*i).copied().unwrap_or(0)).collect(),
        )
    }
}

/// Which stage bound the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementKind {
    /// Step 4: the scored selection (admitted by the gate, or under the cap
    /// while the gate is unavailable).
    Scored,
    /// The reasoned override of an opening that is never refused: step 4
    /// when the gate admitted no account (the denied account with the lowest
    /// load, `five_hour_override` or `weekly_override`), or step 5 when every
    /// account is at its concurrency bound (`cap_override`); the placement's
    /// admission outcome says which (`#mas-admission` § When no account
    /// passes).
    FiveHourOverride,
    /// Step 5: the load fallback, with the key that put the account first.
    LoadFallback(LoadFallbackDecider),
}

/// The account a decision binds: an index into [`DecisionView::candidates`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub account: usize,
    pub kind: PlacementKind,
}

/// The whole answer of one decision ([`place_admitted`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AdmittedPlacement {
    /// The account bound; `None` when no account is eligible or the opening
    /// waits ([`Self::deferred`]).
    pub placement: Option<Placement>,
    /// How the scored binding passed stage 2 (`None` without the stage, and
    /// for a load-fallback binding, which is not gated: `MAS-INV5`).
    pub admission: Option<SlotAdmission>,
    /// The opening waits: nothing passed the gate and the launch class is
    /// not interactive (`409 remote_proxy_admission_deferred` at the proxy
    /// host, with `retry_after_ms`).
    pub deferred: Option<AdmissionWait>,
    /// The candidates (indices into [`DecisionView::candidates`]) the gate
    /// denied for this opening: never bound except by the override.
    pub denied: Vec<usize>,
    /// The window whose gate denied each of [`Self::denied`], index-aligned
    /// with it (the library's `denied_windows`).
    pub denied_windows: Vec<GatingWindow>,
    /// The closed-state rows the gate left, as the proxy host stores them in
    /// its limit book (`None`: open).
    pub gate_states: Vec<(String, Option<GateStateRow>)>,
}

/// The account the proxy host binds (the first of its candidate order with
/// no named account, affinity or hint). `None` when no account is eligible
/// or the opening waits. See [`place_admitted`].
pub fn place(view: &DecisionView<'_>) -> Option<Placement> {
    place_admitted(view).placement
}

/// The first account of the proxy host's candidate order with no named
/// account, affinity or hint, composed from the production library as
/// `rank_candidates` (`crates/llm-api-proxy/src/remote/selection.rs`)
/// composes steps 4 and 5 of `specs/Remote-LLM-Proxy-Account-Selection.md`
/// § Which account a session gets:
///
/// * without [`DecisionView::admission`]: the scored selection
///   (`select_assignments_with_tiers`) over the eligible accounts the limit
///   book does not hold, else the first of the load fallback
///   (`rank_load_fallback`) over every eligible account;
/// * with it (`candidate_order_admitted`): the scored selection is
///   `select_assignments_admitted` over the same pool, so the gate tests
///   every account before the scores and the boost rank it. Its answer is
///   final when it binds an account (admitted, under the cap while the gate
///   is unavailable, or overridden) or defers the opening; otherwise the load
///   fallback ranks every eligible account the gate did not deny
///   (`MAS-INV2`). A runtime switch fails open: it is offered the
///   interactive override whatever the opening's class (SEL-T-114).
///
/// In both, the load fallback of a runtime switch never takes a held
/// account. Nothing of the gate is computed here: every admission decision
/// is the library's.
pub fn place_admitted(view: &DecisionView<'_>) -> AdmittedPlacement {
    let pool = view.scored_pool();
    let (pool_candidates, pool_tiers) = view.subset(&pool);
    let position_of = |name: &str| {
        pool_candidates
            .iter()
            .position(|candidate| candidate.account.name == name)
            .map(|position| pool[position])
    };
    let mut out = AdmittedPlacement::default();
    match view.admission {
        None => {
            if let Some(first) = select_assignments_with_tiers(
                &pool_candidates,
                1,
                view.weights,
                view.rotation,
                view.agent,
                view.now,
                &pool_tiers,
            )
            .into_iter()
            .next()
            {
                out.placement = position_of(&first.account_name).map(|account| Placement {
                    account,
                    kind: PlacementKind::Scored,
                });
                return out;
            }
        }
        // The proxy runs no scored pass over an empty pool.
        Some(admission) if !pool.is_empty() => {
            let fail_open;
            let admission = if view.alternates_only() && !admission.launch_class.is_interactive() {
                fail_open = AdmissionInputs {
                    launch_class: LaunchClass::Interactive,
                    ..admission.clone()
                };
                &fail_open
            } else {
                admission
            };
            let selection = select_assignments_admitted(
                &pool_candidates,
                1,
                view.weights,
                view.rotation,
                view.agent,
                view.now,
                &pool_tiers,
                admission,
            );
            (out.denied, out.denied_windows) = selection
                .denied
                .iter()
                .zip(&selection.denied_windows)
                .filter_map(|((name, _), window)| Some((position_of(name)?, *window)))
                .unzip();
            out.gate_states = selection.gate_states;
            if selection.deferred.is_some() {
                out.deferred = selection.deferred;
                return out;
            }
            if let Some(first) = selection.assignments.first() {
                out.admission = selection.admissions.first().copied();
                let kind = match out.admission {
                    Some(SlotAdmission::Overridden { .. }) => PlacementKind::FiveHourOverride,
                    _ => PlacementKind::Scored,
                };
                out.placement =
                    position_of(&first.account_name).map(|account| Placement { account, kind });
                return out;
            }
        }
        Some(_) => {}
    }
    let eligible: Vec<usize> =
        view.eligible().into_iter().filter(|i| !out.denied.contains(i)).collect();
    // A new binding of step 5 is bound below its account's concurrency bound
    // only, as the proxy host's `rank_candidates` binds it (the fail-safe cap
    // holds at every binding path); a runtime switch moves a live session and
    // keeps the shipped fallback.
    let new_binding = view.admission.filter(|_| !view.alternates_only());
    let (eligible, at_bound): (Vec<usize>, Vec<usize>) =
        eligible.into_iter().partition(|i| match new_binding {
            Some(admission) => crate::selection::within_new_binding_bound(
                &view.candidates[*i],
                view.weights,
                admission,
                view.now,
            ),
            None => true,
        });
    // A held account is a last resort only while no account that is not held
    // is merely at its bound, as at the proxy host.
    let held = |i: &usize| view.limited.get(*i).copied().unwrap_or(false);
    let eligible: Vec<usize> = if new_binding.is_some() && at_bound.iter().any(|i| !held(i)) {
        eligible.into_iter().filter(|i| !held(i)).collect()
    } else {
        eligible
    };
    let (rest, rest_tiers) = view.subset(&eligible);
    let flags: Vec<bool> = eligible
        .iter()
        .map(|i| view.limited.get(*i).copied().unwrap_or(false))
        .collect();
    out.placement = rank_load_fallback(&rest, &flags, &rest_tiers, view.weights)
        .into_iter()
        .find(|(index, _)| !(view.alternates_only() && flags[*index]))
        .map(|(index, decider)| Placement {
            account: eligible[index],
            kind: PlacementKind::LoadFallback(decider),
        });
    if let Some(admission) = new_binding.filter(|_| out.placement.is_none()) {
        let (capped, capped_tiers) = view.subset(&at_bound);
        let capped_flags: Vec<bool> = at_bound
            .iter()
            .map(|i| view.limited.get(*i).copied().unwrap_or(false))
            .collect();
        match crate::selection::bound_exhausted_outcome(
            &capped,
            &capped_flags,
            &capped_tiers,
            view.weights,
            admission,
            view.now,
        ) {
            Some(crate::selection::BoundExhausted::Override { index, admission }) => {
                out.admission = Some(admission);
                out.placement = Some(Placement {
                    account: at_bound[index],
                    kind: PlacementKind::FiveHourOverride,
                });
            }
            Some(crate::selection::BoundExhausted::Wait(wait)) => out.deferred = Some(wait),
            None => {}
        }
    }
    out
}

/// Sees every decision of a run.
pub trait SimObserver {
    fn on_decision(&mut self, view: &DecisionView<'_>, placement: Option<&Placement>);
}

/// Observes nothing.
impl SimObserver for () {
    fn on_decision(&mut self, _view: &DecisionView<'_>, _placement: Option<&Placement>) {}
}

// ============================================================================
// Configuration and measures
// ============================================================================

/// How the selector's view follows the simulated windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Telemetry {
    /// The view is the simulated state at every step (the proxy reads the
    /// limit headers of every response).
    Fresh,
    /// The view of an account is refreshed only in a step after it served a
    /// session or when it reaches a limit; an idle account keeps its last
    /// reading, with its observation time, past its reset too (the lagging
    /// end-of-window readings of EWS2). This is the proxy host's cadence:
    /// readings arrive with served responses. The EWS2 recording shows it:
    /// of the 25,583 five-minute steps in which a Claude account's
    /// `rolling_5h` gauge had no live session at either end, the reading
    /// changed in 3, and in 16,403 its reset had already passed. So an
    /// account idle for longer than `telemetry-max-age` has a stale reading
    /// for the admission gate (`Unavailable`, the shipped cap) until it
    /// serves again.
    UntilUsed,
}

/// The definitions of the `MAS-AREQ7` measures as the simulator counts
/// them (`specs/Credentials-Management.md#mas-areq7`, _Measure_).
#[derive(Debug, Clone, PartialEq)]
pub struct MeasureDefinition {
    /// (a): a candidate counts when it holds at least this unspent weekly
    /// share (10%).
    pub min_unspent_share: f64,
    /// (a): a binding counts when the counted candidates' resets differ by
    /// at least this (6 hours).
    pub min_reset_gap_seconds: f64,
    /// Two resets this close are the same reset.
    pub same_reset_seconds: f64,
    /// (d): "under one day to its weekly reset".
    pub near_reset_seconds: f64,
    /// (d): "four to seven days left".
    pub far_from_seconds: f64,
    pub far_to_seconds: f64,
    /// (d): an account counts while its used share is below this: "unspent
    /// quota", at the 2% floor of the overdue boost.
    pub load_max_used: f64,
    /// The EWS2 baseline's load definition (Claude accounts under 50%
    /// spent), counted beside it for comparison.
    pub baseline_load_max_used: f64,
}

impl Default for MeasureDefinition {
    fn default() -> Self {
        Self {
            min_unspent_share: 0.10,
            min_reset_gap_seconds: 6.0 * 3600.0,
            same_reset_seconds: RESET_TOLERANCE_SECONDS,
            near_reset_seconds: DAY,
            far_from_seconds: 4.0 * DAY,
            far_to_seconds: 7.0 * DAY,
            load_max_used: 0.98,
            baseline_load_max_used: 0.5,
        }
    }
}

/// How a run is configured.
#[derive(Debug, Clone)]
pub struct SimConfig {
    /// The selection weights; [`PolicyWeights::max_concurrent_per_account`]
    /// is the configured `max-concurrent-per-account` (the cap without the
    /// admission stage, the fail-safe with it).
    pub weights: PolicyWeights,
    pub telemetry: Telemetry,
    pub measures: MeasureDefinition,
    /// The five-hour admission stage, with the launch class of every
    /// arrival; `None` runs the selection without it (the shipped cap).
    ///
    /// With the stage every decision passes the proxy host's inputs
    /// ([`AdmissionInputs::new`] of the class: the spec's margin, hysteresis
    /// band and `telemetry-max-age`, no calibrated capacity, so a
    /// percent-only window has `C-hat` = 100, the shipped cap of 2 while an
    /// account's gate is unavailable) plus the closed-state rows the run
    /// keeps from the previous decisions, as the proxy's limit book does. The
    /// clock is the simulated one. An arrival nothing admits is overridden
    /// when interactive; otherwise it waits `retry_after_ms` (rounded up to
    /// the next step) and asks again, until it binds or its departure comes
    /// (it is then abandoned, [`SimOutcome::abandoned`]).
    pub admission: Option<LaunchClass>,
    /// The weekly gate's settings (`#mas-weekly-admission`, `OD-37`) that
    /// every decision passes in [`AdmissionInputs::config`]; [`Default`] is
    /// the shipped constants (the reserve `R0` of
    /// [`crate::admission::DEFAULT_WEEKLY_RESERVE_FRACTION`] of the weekly
    /// capacity, its taper and floor, and the 2-hour default duration).
    /// Experiment `X15` varies [`WeeklyAdmissionConfig::reserve_fraction`];
    /// its fail-safe cap is [`PolicyWeights::max_concurrent_per_account`],
    /// the one configured cap of the agent (`OD-40`: an account with no
    /// 5-hour limit takes the same cap as every other). Read only with the
    /// admission stage on.
    pub weekly: WeeklyAdmissionConfig,
}

impl SimConfig {
    /// `weights` with fresh telemetry, the default measures and no admission
    /// stage.
    pub fn new(weights: PolicyWeights) -> Self {
        Self {
            weights,
            telemetry: Telemetry::Fresh,
            measures: MeasureDefinition::default(),
            admission: None,
            weekly: WeeklyAdmissionConfig::default(),
        }
    }

    /// The admission gate's settings of every decision: the spec defaults
    /// with [`Self::weekly`].
    pub fn admission_config(&self) -> AdmissionConfig {
        AdmissionConfig {
            weekly: self.weekly,
            ..AdmissionConfig::default()
        }
    }
}

/// Measure (a): the bindings of new sessions where at least two admitted
/// candidates (eligible, not held, not backed off, with a current weekly
/// reading, and with the admission stage not denied by the gate for this
/// opening: `MAS-AREQ7`'s "admitted candidates", among which "admission
/// ... of `MAS-INV1`" passed) hold at least the minimum unspent share and
/// their resets differ by at least the minimum gap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OrderingTally {
    /// Bindings that count.
    pub counted: u64,
    /// Bound to the counted candidate with the earliest reset.
    pub earliest: u64,
    /// Bound to a counted candidate whose reset is less than the minimum gap
    /// after the earliest one (a looser reading, reported beside it).
    pub within_gap: u64,
    /// Not the earliest, and every earliest candidate was at the cap (with
    /// the admission stage: at its concurrency bound, the fail-safe or the
    /// shipped cap while its gate is unavailable).
    pub missed_at_cap: u64,
    /// Not the earliest for another reason (the other score terms or the
    /// load fallback's order).
    pub missed_other: u64,
}

impl OrderingTally {
    /// The share of counted bindings that went to the earliest reset.
    pub fn share(&self) -> Option<f64> {
        (self.counted > 0).then(|| self.earliest as f64 / self.counted as f64)
    }
}

/// Measure (c): the 5-hour windows that saw at least one binding, and those
/// of them in which the account reached its limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FiveHourTally {
    pub windows: u64,
    pub windows_with_binding: u64,
    pub limited_with_binding: u64,
    pub limited: u64,
    /// Of [`Self::limited_with_binding`], the windows with at least one
    /// `five_hour_override` binding (reported apart, `MAS-AREQ2`).
    pub limited_with_override: u64,
}

impl FiveHourTally {
    /// Windows with a binding that reached the limit, over windows with a
    /// binding (the `MAS-AREQ2` measure).
    pub fn limit_rate(&self) -> Option<f64> {
        (self.windows_with_binding > 0)
            .then(|| self.limited_with_binding as f64 / self.windows_with_binding as f64)
    }
}

/// A weekly window that reset during the run.
#[derive(Debug, Clone, PartialEq)]
pub struct EndedWindow {
    pub account: String,
    pub reset_at: f64,
    /// The used share just before the reset.
    pub end_used: f64,
}

/// What a run measured.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SimOutcome {
    pub arrivals: u64,
    /// Arrivals bound by the scored selection and by the load fallback.
    pub scored: u64,
    pub load_fallback: u64,
    /// Arrivals left unbound (no eligible account).
    pub unbound: u64,
    /// Arrivals bound by the `five_hour_override` (no account passed the
    /// gate; an interactive opening).
    pub overridden: u64,
    /// Scored arrivals the gate admitted, and those placed under the cap
    /// because the gate was unavailable on the account.
    pub admitted: u64,
    pub unavailable: u64,
    /// Openings that waited (each deferral of a non-interactive arrival), the
    /// arrivals that waited at least once, those whose departure came while
    /// they waited, and the seconds waited by the arrivals that were bound.
    pub deferrals: u64,
    pub waited: u64,
    pub abandoned: u64,
    pub waited_seconds: f64,
    /// Sessions moved by the runtime switch.
    pub rebinds: u64,
    /// Session-steps spent on a held account.
    pub stalled_session_steps: u64,
    pub weekly_limit_hits: u64,
    pub ordering: OrderingTally,
    /// Measure (a) with the candidates the gate denied counted as admitted (a
    /// denied earliest reset then is a miss); the same as [`Self::ordering`]
    /// without the admission stage. Reported beside it.
    pub ordering_counting_denied: OrderingTally,
    pub five_hour: FiveHourTally,
    pub ended_windows: Vec<EndedWindow>,
    /// (d) under [`MeasureDefinition::load_max_used`].
    pub near_reset_load: LoadBucket,
    pub far_from_reset_load: LoadBucket,
    /// (d) under [`MeasureDefinition::baseline_load_max_used`].
    pub near_reset_load_baseline: LoadBucket,
    pub far_from_reset_load_baseline: LoadBucket,
    /// Per account, in trace order.
    pub accounts: Vec<AccountTotals>,
    pub step_seconds: i64,
    /// The measures of `MAS-AREQ9` for the accounts with no 5-hour limit.
    pub weekly: WeeklyGateTally,
}

/// The measures of `MAS-AREQ9` (`specs/Credentials-Management.md#mas-areq9`,
/// _Measure_; experiment `X15`) over the **weekly-gated accounts** of a run:
/// the accounts of the trace with no 5-hour model and a reported weekly
/// window ([`SimAccount::weekly_gated`]), which the library gates on their
/// weekly window while their weekly reading is fresh (module documentation).
/// The decision counts are of new-session openings (arrivals) with the
/// admission stage on; a runtime switch is not counted.
///
/// The weekly rule is checked against an independent computation of it
/// ([`weekly_rule_headroom`], the arithmetic of § Weekly-window admission
/// from the candidate's reading, its live count and the rung-4 burn of the
/// estimator): measure (c) and the agreement counts below read that oracle,
/// never the library's own evaluation.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WeeklyGateTally {
    /// Weekly-gated accounts, and their presence in the fleet in
    /// account-weeks (the denominator of measure (a)).
    pub accounts: u64,
    pub account_weeks: f64,
    /// Arrival decisions whose scored pool had a weekly-gated candidate.
    pub decisions_with_candidate: u64,
    /// Candidate-decisions of such candidates with a fresh weekly reading
    /// whose reset has not passed (those the oracle decides).
    pub oracle_decided: u64,
    /// Arrivals the weekly gate admitted (`weekly_admitted`), the weekly
    /// gate's denials (one per denied account and decision), the decisions
    /// with at least one, arrivals bound under the shipped cap while the
    /// weekly gate was unavailable, and `weekly_override` bindings.
    pub admitted: u64,
    pub refusals: u64,
    pub refusal_decisions: u64,
    pub unavailable: u64,
    pub overridden: u64,
    /// Decisions at which the weekly gate denied every weekly-gated candidate
    /// the oracle decides (at least one), and of those, the ones where the
    /// oracle gives one of them headroom: measure (c), which must be 0.
    pub refuse_all: u64,
    pub refuse_all_with_headroom: u64,
    /// Disagreements with the oracle beyond rounding: a weekly denial of a
    /// candidate the rule admits, and a weekly admission the rule refuses.
    pub refusals_with_headroom: u64,
    pub admitted_without_headroom: u64,
    /// Bindings that break the stage's limits: on an account the gate denied
    /// at this decision other than by the reasoned override (`MAS-INV2`,
    /// `MUT-110`), and on a weekly-gated account at or above its bound (the
    /// configured cap while the gate decides, `min(cap, 2)` while it is
    /// unavailable: `MUT-111`).
    pub denied_bound_without_override: u64,
    pub bound_above_bound: u64,
    /// Measure (a): weekly limits reached by weekly-gated accounts, and the
    /// sessions live on the account when it reached it (interrupted).
    pub limit_hits: u64,
    pub interrupted: u64,
    /// Measure (b): arrivals bound to a weekly-gated account, and those of
    /// them still on it when its weekly limit was reached. A session still
    /// live when the trace ends counts as ended before the limit.
    pub bound_sessions: u64,
    pub bound_interrupted: u64,
}

impl WeeklyGateTally {
    /// Measure (a): interrupted sessions per account-week.
    pub fn interrupted_per_account_week(&self) -> Option<f64> {
        (self.account_weeks > 0.0).then(|| self.interrupted as f64 / self.account_weeks)
    }

    /// Measure (b): the share of the sessions bound to a weekly-gated
    /// account that ended before its weekly limit.
    pub fn completed_share(&self) -> Option<f64> {
        (self.bound_sessions > 0)
            .then(|| 1.0 - self.bound_interrupted as f64 / self.bound_sessions as f64)
    }
}

/// Whether the weekly rule of `#mas-weekly-admission` admits one more
/// session on `candidate` at `now`, computed independently of the library's
/// evaluation from the candidate's weekly reading (a percent-only row:
/// `C-hat_w` = 100), its live sessions and the rung-4 burn of the estimator
/// (`default_forecast` over the weekly window, `n_cap` the configured cap),
/// every session counting `b * min(d, T_r)` with `d` the default duration:
///
/// `C-hat_w * rf - R(T_r) >= (live + 1) * b * min(d, T_r)`, with
/// `R(T_r) = taper(T_r) * max(R0, live * b * floor)` (`OD-37`).
///
/// `None` when the rule does not decide: no weekly reading or reset, a
/// reading older than `telemetry-max-age` (the gate is unavailable), a reset
/// that has passed (the window reads as fresh, which this oracle does not
/// model), or a result within rounding of the boundary.
pub fn weekly_rule_headroom(
    candidate: &AccountCandidate,
    now: DateTime<Utc>,
    n_cap: u32,
    cfg: &AdmissionConfig,
) -> Option<bool> {
    if !(cfg.is_valid() && cfg.weekly.is_valid()) {
        return None;
    }
    let weekly = candidate.limits.weekly.as_ref()?;
    let used = f64::from(weekly.usage_percent?);
    let now_ms = now.timestamp_millis();
    let reset_ms = weekly.reset_at?.timestamp_millis();
    if now_ms - weekly.observed_at.timestamp_millis() > cfg.telemetry_max_age_ms
        || reset_ms <= now_ms
    {
        return None;
    }
    let capacity = 100.0;
    let length_ms = weekly
        .window_seconds
        .filter(|seconds| *seconds > 0)
        .map_or(7 * 86_400_000, |seconds| i64::from(seconds) * 1_000);
    let burn = default_forecast(capacity, length_ms, cfg.margin, n_cap)?.burn_p90;
    let hours = |ms: i64| ms as f64 / 3_600_000.0;
    let time_left_ms = reset_ms - now_ms;
    let w = &cfg.weekly;
    let counted = burn * hours(w.default_session_duration_ms.min(time_left_ms));
    let live = f64::from(candidate.concurrent_sessions);
    let projected = (live + 1.0) * counted;
    let taper = if time_left_ms >= w.taper_full_ms {
        1.0
    } else if time_left_ms <= w.taper_zero_ms {
        0.0
    } else {
        (time_left_ms - w.taper_zero_ms) as f64 / (w.taper_full_ms - w.taper_zero_ms) as f64
    };
    let reserve = if taper > 0.0 {
        taper * (w.reserve_fraction * capacity).max(live * burn * hours(w.live_burn_floor_ms))
    } else {
        0.0
    };
    let budget = capacity * (1.0 - used / 100.0) - reserve;
    if budget <= 0.0 {
        return Some(false);
    }
    // The library admits at `projected / budget <= 1 + 1e-9`; within a
    // millionth of the boundary the oracle abstains.
    let load = projected / budget;
    if (load - 1.0).abs() <= 1e-6_f64.max(ADMISSION_RELATIVE_TOLERANCE) {
        return None;
    }
    Some(load < 1.0)
}

/// What one account did in a run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccountTotals {
    pub name: String,
    /// Live session-hours bound to it, and those it served (not held).
    pub session_hours: f64,
    pub served_session_hours: f64,
    /// The weekly share it spent, summed over its windows.
    pub weekly_spent: f64,
    pub weekly_limits: u64,
    pub five_hour_limits: u64,
    /// New sessions bound to it.
    pub bindings: u64,
}

/// The unspent weekly share at the end of a set of completed windows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnspentAtReset {
    /// `sum(1 - end used)`, account-weeks.
    pub unspent: f64,
    /// Completed windows found among the run's ended windows.
    pub matched: usize,
    /// Completed windows the run did not end.
    pub missing: usize,
}

impl SimOutcome {
    /// Near-reset over far-from-reset sessions per account-hour (measure
    /// (d)).
    pub fn load_ratio(&self) -> Option<f64> {
        Some(
            self.near_reset_load.sessions_per_account_hour()?
                / self.far_from_reset_load.sessions_per_account_hour()?,
        )
    }

    /// [`Self::load_ratio`] under the baseline's load definition.
    pub fn load_ratio_baseline_definition(&self) -> Option<f64> {
        Some(
            self.near_reset_load_baseline.sessions_per_account_hour()?
                / self.far_from_reset_load_baseline.sessions_per_account_hour()?,
        )
    }

    /// The unspent share at the reset of each of `windows` (the completed
    /// windows of a baseline, by account and reset), as this run ended them
    /// (measure (b), `FM-23`).
    pub fn unspent_at_reset(&self, windows: &[CompletedWindow]) -> UnspentAtReset {
        let mut result = UnspentAtReset {
            unspent: 0.0,
            matched: 0,
            missing: 0,
        };
        for window in windows {
            match self.ended_windows.iter().find(|ended| {
                ended.account == window.account
                    && (ended.reset_at - window.reset_at).abs() <= RESET_TOLERANCE_SECONDS
            }) {
                Some(ended) => {
                    result.matched += 1;
                    result.unspent += (1.0 - ended.end_used).max(0.0);
                }
                None => result.missing += 1,
            }
        }
        result
    }
}

// ============================================================================
// The run
// ============================================================================

fn time(seconds: f64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp_millis((seconds * 1000.0).round() as i64).unwrap_or_default()
}

/// A used share as the percentage a provider reports: rounded down, so 100%
/// means the limit is reached.
fn percent(used: f64) -> u8 {
    (used * 100.0).floor().clamp(0.0, 100.0) as u8
}

#[derive(Debug, Clone)]
struct FiveHourWindow {
    used: f64,
    closes_at: f64,
    bindings: u64,
    overrides: u64,
    limited: bool,
}

#[derive(Debug, Clone, Default)]
struct AccountState {
    joined: bool,
    left: bool,
    weekly_used: f64,
    next_reset: usize,
    five: Option<FiveHourWindow>,
    pending_bindings: u64,
    pending_overrides: u64,
    sessions: BTreeSet<usize>,
    served_last_step: bool,
    seen_weekly: Option<RateLimitInfo>,
    seen_five: Option<RateLimitInfo>,
}

impl AccountState {
    fn weekly_reset(&self, model: &WeeklyModel) -> Option<f64> {
        model.resets.get(self.next_reset).copied()
    }

    /// Until when the account is held at a limit at `at`, Unix seconds: the
    /// latest of its weekly window at the limit, its 5-hour window at the
    /// limit and a hold its readings do not show.
    fn held_until(&self, account: &SimAccount, at: i64) -> Option<f64> {
        let five = self.five.as_ref().filter(|w| w.used >= 1.0).map(|w| w.closes_at);
        [self.held_beyond_five_hour(account, at), five]
            .into_iter()
            .flatten()
            .reduce(f64::max)
    }

    /// [`Self::held_until`] without the 5-hour window (what holds an account
    /// whose 5-hour limit is absent, `AccountLimits::limit_reached_beyond_five_hour`).
    fn held_beyond_five_hour(&self, account: &SimAccount, at: i64) -> Option<f64> {
        let weekly = account
            .weekly
            .as_ref()
            .filter(|_| self.weekly_used >= 1.0)
            .and_then(|model| self.weekly_reset(model));
        let other = account
            .holds
            .iter()
            .filter(|(from, until)| *from <= at && at < *until)
            .map(|(_, until)| *until as f64)
            .reduce(f64::max);
        [weekly, other].into_iter().flatten().reduce(f64::max)
    }

    fn weekly_reading(&self, account: &SimAccount, at: i64) -> Option<RateLimitInfo> {
        let model = account.weekly.as_ref()?;
        Some(RateLimitInfo {
            usage_percent: Some(percent(self.weekly_used)),
            reset_at: self.weekly_reset(model).map(time),
            window_seconds: Some(WEEK_SECONDS as u32),
            observed_at: time(at as f64),
            ..RateLimitInfo::default()
        })
    }

    fn five_hour_reading(&self, account: &SimAccount, at: i64) -> Option<RateLimitInfo> {
        account.five_hour.as_ref()?;
        Some(match &self.five {
            Some(window) => RateLimitInfo {
                usage_percent: Some(percent(window.used)),
                reset_at: Some(time(window.closes_at)),
                window_seconds: Some(FIVE_HOURS_SECONDS as u32),
                observed_at: time(at as f64),
                ..RateLimitInfo::default()
            },
            // No window open: nothing spent in the last five hours.
            None => RateLimitInfo {
                usage_percent: Some(0),
                window_seconds: Some(FIVE_HOURS_SECONDS as u32),
                observed_at: time(at as f64),
                ..RateLimitInfo::default()
            },
        })
    }

    fn refresh_view(&mut self, account: &SimAccount, at: i64) {
        self.seen_weekly = self.weekly_reading(account, at);
        self.seen_five = self.five_hour_reading(account, at);
    }
}

struct Run<'a> {
    trace: &'a Trace,
    config: &'a SimConfig,
    agent: AgentSoftware,
    rotation: RotationState,
    base: Vec<Account>,
    states: Vec<AccountState>,
    /// The account each session is bound to.
    bound: Vec<Option<usize>>,
    /// The closed-state rows of the admission gate by account name, as the
    /// proxy host's limit book keeps them between openings (absent: open).
    gate_states: HashMap<String, GateStateRow>,
    /// Arrivals that wait for admission: (when they ask again, session), in
    /// the order they first asked.
    waiting: Vec<(i64, usize)>,
    /// Every session that waited at least once.
    waited_sessions: BTreeSet<usize>,
    /// Index-aligned with the trace's accounts: [`SimAccount::weekly_gated`].
    weekly_gated: Vec<bool>,
    /// Index-aligned with the sessions: the weekly-gated account an arrival
    /// bound the session to, while it is still there (measure (b)).
    admitted_on: Vec<Option<usize>>,
    outcome: SimOutcome,
}

/// The fleet as the selector sees it at one instant.
struct Snapshot {
    accounts: Vec<usize>,
    candidates: Vec<AccountCandidate>,
    limited: Vec<bool>,
    tiers: Vec<usize>,
}

impl Snapshot {
    fn position(&self, account: usize) -> Option<usize> {
        self.accounts.iter().position(|a| *a == account)
    }
}

impl Run<'_> {
    fn present(&self, account: usize, at: i64) -> bool {
        let a = &self.trace.accounts[account];
        a.present_from <= at && at <= a.present_until
    }

    fn snapshot(&self, at: i64) -> Snapshot {
        let mut snapshot = Snapshot {
            accounts: Vec::new(),
            candidates: Vec::new(),
            limited: Vec::new(),
            tiers: Vec::new(),
        };
        for (index, account) in self.trace.accounts.iter().enumerate() {
            if !self.present(index, at) {
                continue;
            }
            let state = &self.states[index];
            let held = state.held_until(account, at);
            let mut registry = self.base[index].clone();
            registry.telemetry.next_verify_after = account
                .backoff
                .iter()
                .find(|(from, until)| *from <= at && at < *until)
                .map(|(_, until)| time(*until as f64));
            let hold = held.map(|until| RateLimitInfo {
                usage_percent: Some(100),
                reset_at: Some(time(until)),
                observed_at: time(at as f64),
                ..RateLimitInfo::default()
            });
            let beyond_five_hour =
                state.held_beyond_five_hour(account, at).map(|until| RateLimitInfo {
                    usage_percent: Some(100),
                    reset_at: Some(time(until)),
                    observed_at: time(at as f64),
                    ..RateLimitInfo::default()
                });
            let weekly = state
                .seen_weekly
                .clone()
                .filter(|_| account.weekly.as_ref().is_some_and(|m| m.reported));
            // An account with no 5-hour model has no `rolling_5h` row and
            // keeps the default 5-hour state, `unknown` (module
            // documentation: what the production derivation gives it).
            snapshot.candidates.push(AccountCandidate {
                account: registry,
                limits: AccountLimits {
                    weekly,
                    rolling_5h: state.seen_five.clone(),
                    limit_reached: hold,
                    limit_reached_beyond_five_hour: beyond_five_hour,
                    ..AccountLimits::default()
                },
                concurrent_sessions: state.sessions.len() as u32,
                overdue_target_seconds: None,
            });
            snapshot.limited.push(held.is_some());
            snapshot.tiers.push(account.tier);
            snapshot.accounts.push(index);
        }
        snapshot
    }

    fn bind(&mut self, session: usize, account: usize, overridden: bool, snapshot: &mut Snapshot) {
        self.admitted_on[session] = None;
        if let Some(previous) = self.bound[session].replace(account) {
            self.states[previous].sessions.remove(&session);
            if let Some(position) = snapshot.position(previous) {
                let count = &mut snapshot.candidates[position].concurrent_sessions;
                *count = count.saturating_sub(1);
            }
        }
        let state = &mut self.states[account];
        state.sessions.insert(session);
        match state.five.as_mut() {
            Some(window) => {
                window.bindings += 1;
                window.overrides += u64::from(overridden);
            }
            None => {
                state.pending_bindings += 1;
                state.pending_overrides += u64::from(overridden);
            }
        }
        if let Some(position) = snapshot.position(account) {
            snapshot.candidates[position].concurrent_sessions += 1;
        }
    }

    fn decide(
        &mut self,
        at: i64,
        purpose: DecisionPurpose,
        exclude: Option<usize>,
        snapshot: &Snapshot,
        observer: &mut dyn SimObserver,
    ) -> AdmittedPlacement {
        // The proxy host's admission inputs: the opening's class and the
        // closed-state rows of its limit book.
        let admission = self.config.admission.map(|class| AdmissionInputs {
            gate_states: self.gate_states.clone(),
            config: self.config.admission_config(),
            ..AdmissionInputs::new(class)
        });
        let view = DecisionView {
            now: time(at as f64),
            purpose,
            candidates: &snapshot.candidates,
            limited: &snapshot.limited,
            tiers: &snapshot.tiers,
            exclude: exclude.and_then(|account| snapshot.position(account)),
            weights: &self.config.weights,
            rotation: &self.rotation,
            agent: &self.agent,
            admission: admission.as_ref(),
        };
        let decision = place_admitted(&view);
        observer.on_decision(&view, decision.placement.as_ref());
        // An opening that waits is not a binding; it is counted when it
        // binds.
        if purpose == DecisionPurpose::Arrival && decision.deferred.is_none() {
            let measures = &self.config.measures;
            tally_ordering(&view, &decision, true, measures, &mut self.outcome.ordering);
            tally_ordering(
                &view,
                &decision,
                false,
                measures,
                &mut self.outcome.ordering_counting_denied,
            );
        }
        for (name, row) in &decision.gate_states {
            match row {
                Some(row) => self.gate_states.insert(name.clone(), *row),
                None => self.gate_states.remove(name),
            };
        }
        decision
    }

    /// Re-binds the sessions of `accounts` (held, or gone from the fleet)
    /// while an alternate exists.
    fn rebind(&mut self, at: i64, accounts: &[usize], observer: &mut dyn SimObserver) {
        if accounts.is_empty() {
            return;
        }
        let mut snapshot = self.snapshot(at);
        for account in accounts {
            let sessions: Vec<usize> = self.states[*account].sessions.iter().copied().collect();
            for session in sessions {
                // Cheap check first: is there any alternate the switch may take?
                let alternate = snapshot.accounts.iter().enumerate().any(|(position, other)| {
                    other != account
                        && !snapshot.limited[position]
                        && snapshot.candidates[position].account.status == AccountStatus::Active
                });
                if !alternate {
                    break;
                }
                let Some(placement) = self
                    .decide(
                        at,
                        DecisionPurpose::Rebind,
                        Some(*account),
                        &snapshot,
                        observer,
                    )
                    .placement
                else {
                    break;
                };
                let target = snapshot.accounts[placement.account];
                let overridden = placement.kind == PlacementKind::FiveHourOverride;
                self.bind(session, target, overridden, &mut snapshot);
                self.outcome.rebinds += 1;
            }
        }
    }

    /// One opening of session `index` at `at`: bound, unbound, or waiting
    /// for admission until `retry_after_ms` has passed.
    fn arrive(
        &mut self,
        at: i64,
        index: usize,
        snapshot: &mut Snapshot,
        observer: &mut dyn SimObserver,
    ) {
        let decision = self.decide(at, DecisionPurpose::Arrival, None, snapshot, observer);
        self.tally_weekly(at, snapshot, &decision);
        if let Some(wait) = &decision.deferred {
            let step = self.trace.step_seconds.max(1);
            // The device asks again once `retry_after_ms` has passed: at the
            // first step at or after it.
            let wait_seconds = (wait.retry_after_ms.max(1) + 999) / 1000;
            let again = at + (wait_seconds + step - 1) / step * step;
            self.outcome.deferrals += 1;
            if self.waited_sessions.insert(index) {
                self.outcome.waited += 1;
            }
            self.waiting.push((again, index));
            return;
        }
        let Some(placement) = decision.placement else {
            self.outcome.unbound += 1;
            return;
        };
        match placement.kind {
            PlacementKind::Scored => self.outcome.scored += 1,
            PlacementKind::FiveHourOverride => self.outcome.overridden += 1,
            PlacementKind::LoadFallback(_) => self.outcome.load_fallback += 1,
        }
        match decision.admission {
            Some(SlotAdmission::Admitted { .. }) => self.outcome.admitted += 1,
            Some(SlotAdmission::Unavailable { .. }) => self.outcome.unavailable += 1,
            _ => {}
        }
        if self.waited_sessions.contains(&index) {
            self.outcome.waited_seconds += (at - self.trace.sessions[index].arrival) as f64;
        }
        let account = snapshot.accounts[placement.account];
        self.outcome.accounts[account].bindings += 1;
        let overridden = placement.kind == PlacementKind::FiveHourOverride;
        self.bind(index, account, overridden, snapshot);
        if self.weekly_gated[account] {
            self.outcome.weekly.bound_sessions += 1;
            self.admitted_on[index] = Some(account);
        }
    }

    /// Counts one arrival decision for [`WeeklyGateTally`], before its
    /// binding changes `snapshot`. Nothing here decides a binding.
    fn tally_weekly(&mut self, at: i64, snapshot: &Snapshot, decision: &AdmittedPlacement) {
        let Some(class) = self.config.admission else {
            return;
        };
        let now = time(at as f64);
        let cfg = self.config.admission_config();
        let weights = &self.config.weights;
        let n_cap = weights.max_concurrent_per_account;
        let tally = &mut self.outcome.weekly;
        // The scored pool of an arrival: active and not held.
        let pool: Vec<usize> = (0..snapshot.candidates.len())
            .filter(|i| snapshot.candidates[*i].account.status == AccountStatus::Active)
            .filter(|i| !snapshot.limited[*i])
            .filter(|i| self.weekly_gated[snapshot.accounts[*i]])
            .collect();
        if pool.is_empty() {
            return;
        }
        tally.decisions_with_candidate += 1;
        let weekly_denied = |i: usize| {
            decision
                .denied
                .iter()
                .zip(&decision.denied_windows)
                .any(|(denied, window)| *denied == i && *window == GatingWindow::Weekly)
        };
        let mut decided = 0;
        let mut denied = 0;
        let mut denied_with_headroom = 0;
        for i in &pool {
            let headroom = weekly_rule_headroom(&snapshot.candidates[*i], now, n_cap, &cfg);
            let refused = weekly_denied(*i);
            if headroom.is_some() {
                decided += 1;
                tally.oracle_decided += 1;
            }
            if refused {
                tally.refusals += 1;
                if headroom.is_some() {
                    denied += 1;
                }
                if headroom == Some(true) {
                    denied_with_headroom += 1;
                    tally.refusals_with_headroom += 1;
                }
            }
        }
        if pool.iter().any(|i| weekly_denied(*i)) {
            tally.refusal_decisions += 1;
        }
        if decided > 0 && denied == decided {
            tally.refuse_all += 1;
            if denied_with_headroom > 0 {
                tally.refuse_all_with_headroom += 1;
            }
        }
        let Some(placement) = decision.placement.as_ref() else {
            return;
        };
        if decision.denied.contains(&placement.account)
            && placement.kind != PlacementKind::FiveHourOverride
        {
            tally.denied_bound_without_override += 1;
        }
        if !self.weekly_gated[snapshot.accounts[placement.account]] {
            return;
        }
        let candidate = &snapshot.candidates[placement.account];
        let shipped = AdmissionInputs::new(class)
            .no_telemetry_cap
            .map_or(n_cap, |shipped| shipped.min(n_cap));
        match decision.admission {
            Some(SlotAdmission::Admitted {
                window: GatingWindow::Weekly,
                ..
            }) => {
                tally.admitted += 1;
                if weekly_rule_headroom(candidate, now, n_cap, &cfg) == Some(false) {
                    tally.admitted_without_headroom += 1;
                }
                if candidate.concurrent_sessions >= n_cap.max(shipped) {
                    tally.bound_above_bound += 1;
                }
            }
            Some(SlotAdmission::Unavailable {
                window: GatingWindow::Weekly,
                ..
            }) => {
                tally.unavailable += 1;
                if candidate.concurrent_sessions >= shipped {
                    tally.bound_above_bound += 1;
                }
            }
            Some(SlotAdmission::Overridden {
                window: GatingWindow::Weekly,
                ..
            }) => tally.overridden += 1,
            _ => {}
        }
    }

    fn step(
        &mut self,
        at: i64,
        observer: &mut dyn SimObserver,
        next_arrival: &mut usize,
        departures: &[usize],
        next_departure: &mut usize,
    ) {
        let trace = self.trace;
        let step = trace.step_seconds;
        // 1. Joins, weekly resets and 5-hour closes.
        let mut gone = Vec::new();
        for index in 0..trace.accounts.len() {
            let account = &trace.accounts[index];
            let present = self.present(index, at);
            let state = &mut self.states[index];
            if !present {
                if state.joined && !state.sessions.is_empty() {
                    gone.push(index);
                }
                // An account that leaves the fleet ends its open window with
                // what it spent: the last reading before the reset, as the
                // baseline reads a window whose account stopped reporting.
                if state.joined && !state.left {
                    state.left = true;
                    if let Some(reset) = account.weekly.as_ref().and_then(|m| state.weekly_reset(m))
                    {
                        self.outcome.ended_windows.push(EndedWindow {
                            account: account.name.clone(),
                            reset_at: reset,
                            end_used: state.weekly_used,
                        });
                    }
                }
                continue;
            }
            if !state.joined {
                state.joined = true;
                if let Some(model) = &account.weekly {
                    state.weekly_used = model.initial_used;
                    state.next_reset = model.resets.partition_point(|reset| *reset <= at as f64);
                }
                if let Some((used, closes_at)) =
                    account.five_hour.as_ref().and_then(|model| model.initial)
                {
                    if closes_at > at as f64 {
                        state.five = Some(FiveHourWindow {
                            used,
                            closes_at,
                            bindings: 0,
                            overrides: 0,
                            limited: used >= 1.0,
                        });
                    }
                }
                state.refresh_view(account, at);
            }
            if let Some(model) = &account.weekly {
                while let Some(reset) = state.weekly_reset(model).filter(|r| *r <= at as f64) {
                    self.outcome.ended_windows.push(EndedWindow {
                        account: account.name.clone(),
                        reset_at: reset,
                        end_used: state.weekly_used,
                    });
                    state.weekly_used = 0.0;
                    state.next_reset += 1;
                }
            }
            if state.five.as_ref().is_some_and(|w| w.closes_at <= at as f64) {
                let window = state.five.take().expect("checked");
                close_five_hour(&window, &mut self.outcome.five_hour);
            }
        }
        // 2. Departures.
        while *next_departure < departures.len()
            && trace.sessions[departures[*next_departure]].departure <= at
        {
            let session = departures[*next_departure];
            if let Some(account) = self.bound[session].take() {
                self.states[account].sessions.remove(&session);
            }
            *next_departure += 1;
        }
        // 3. The selector's view.
        for index in 0..trace.accounts.len() {
            if !self.present(index, at) {
                continue;
            }
            let account = &trace.accounts[index];
            let state = &mut self.states[index];
            if self.config.telemetry == Telemetry::Fresh || state.served_last_step {
                state.refresh_view(account, at);
            }
        }
        self.rebind(at, &gone, observer);
        // 4. Arrivals: first the openings that waited for admission and
        // ask again now, in the order they first asked, then the new ones.
        let mut snapshot = self.snapshot(at);
        let (retry, still_waiting): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.waiting).into_iter().partition(|(when, _)| *when <= at);
        self.waiting = still_waiting;
        for (_, index) in retry {
            if trace.sessions[index].departure <= at {
                self.outcome.abandoned += 1;
                continue;
            }
            self.arrive(at, index, &mut snapshot, observer);
        }
        while *next_arrival < trace.sessions.len() && trace.sessions[*next_arrival].arrival <= at {
            let index = *next_arrival;
            *next_arrival += 1;
            let session = &trace.sessions[index];
            if session.departure <= at {
                continue;
            }
            if let Some(account) = session.initial_account.filter(|a| self.present(*a, at)) {
                self.bind(index, account, false, &mut snapshot);
                continue;
            }
            self.outcome.arrivals += 1;
            self.arrive(at, index, &mut snapshot, observer);
        }
        // 5. Spending.
        let hours = step as f64 / 3600.0;
        for index in 0..trace.accounts.len() {
            let account = &trace.accounts[index];
            let present = self.present(index, at);
            let state = &mut self.states[index];
            let sessions = state.sessions.len() as f64;
            let held = state.held_until(account, at).is_some();
            state.served_last_step = false;
            if !present || sessions == 0.0 {
                state.pending_bindings = 0;
                state.pending_overrides = 0;
                continue;
            }
            self.outcome.accounts[index].session_hours += sessions * hours;
            if held {
                self.outcome.stalled_session_steps += state.sessions.len() as u64;
                state.pending_bindings = 0;
                state.pending_overrides = 0;
                continue;
            }
            state.served_last_step = true;
            let totals = &mut self.outcome.accounts[index];
            totals.served_session_hours += sessions * hours;
            if let Some(model) = &account.weekly {
                let before = state.weekly_used;
                state.weekly_used += sessions * model.burn_per_session_hour * hours;
                if state.weekly_used >= 1.0 {
                    state.weekly_used = 1.0;
                    self.outcome.weekly_limit_hits += 1;
                    totals.weekly_limits += 1;
                    if self.weekly_gated[index] {
                        // Measure (a): every session live on the account
                        // when its weekly limit is hit is interrupted.
                        let tally = &mut self.outcome.weekly;
                        tally.limit_hits += 1;
                        tally.interrupted += state.sessions.len() as u64;
                        for session in &state.sessions {
                            if self.admitted_on[*session] == Some(index) {
                                tally.bound_interrupted += 1;
                                self.admitted_on[*session] = None;
                            }
                        }
                    }
                }
                totals.weekly_spent += state.weekly_used - before;
            }
            if let Some(model) = &account.five_hour {
                let pending = std::mem::take(&mut state.pending_bindings);
                let pending_overrides = std::mem::take(&mut state.pending_overrides);
                let window = state.five.get_or_insert(FiveHourWindow {
                    used: 0.0,
                    closes_at: at as f64 + FIVE_HOURS_SECONDS,
                    bindings: pending,
                    overrides: pending_overrides,
                    limited: false,
                });
                window.used += sessions * model.burn_per_session_hour * hours;
                if window.used >= 1.0 && !window.limited {
                    totals.five_hour_limits += 1;
                }
                if window.used >= 1.0 {
                    window.used = 1.0;
                    window.limited = true;
                }
            }
            state.pending_bindings = 0;
            state.pending_overrides = 0;
            if state.held_until(account, at).is_some() {
                // The 429 carries the limit headers: the view is current.
                state.refresh_view(account, at);
            }
        }
        // 6. The runtime switch, for every held account with sessions (the
        // newly held, and the stalled whose sessions retry).
        let switching: Vec<usize> = (0..trace.accounts.len())
            .filter(|index| {
                self.present(*index, at)
                    && !self.states[*index].sessions.is_empty()
                    && self.states[*index].held_until(&trace.accounts[*index], at).is_some()
            })
            .collect();
        self.rebind(at, &switching, observer);
        // 7. Measure (d).
        let measures = &self.config.measures;
        for index in 0..trace.accounts.len() {
            if !self.present(index, at) {
                continue;
            }
            let account = &trace.accounts[index];
            let state = &self.states[index];
            let Some(reset) = account.weekly.as_ref().and_then(|m| state.weekly_reset(m)) else {
                continue;
            };
            let left = reset - at as f64;
            let sessions = state.sessions.len() as u64;
            let near = left < measures.near_reset_seconds;
            let far = (measures.far_from_seconds..=measures.far_to_seconds).contains(&left);
            for (limit, near_bucket, far_bucket) in [
                (
                    measures.load_max_used,
                    &mut self.outcome.near_reset_load,
                    &mut self.outcome.far_from_reset_load,
                ),
                (
                    measures.baseline_load_max_used,
                    &mut self.outcome.near_reset_load_baseline,
                    &mut self.outcome.far_from_reset_load_baseline,
                ),
            ] {
                if state.weekly_used >= limit {
                    continue;
                }
                let bucket = if near {
                    near_bucket
                } else if far {
                    far_bucket
                } else {
                    continue;
                };
                bucket.account_samples += 1;
                bucket.session_samples += sessions;
            }
        }
    }
}

fn close_five_hour(window: &FiveHourWindow, tally: &mut FiveHourTally) {
    tally.windows += 1;
    if window.limited {
        tally.limited += 1;
    }
    if window.bindings > 0 {
        tally.windows_with_binding += 1;
        if window.limited {
            tally.limited_with_binding += 1;
            if window.overrides > 0 {
                tally.limited_with_override += 1;
            }
        }
    }
}

/// Counts one arrival for measure (a). With `exclude_denied` a candidate
/// the gate denied for this opening is not an admitted candidate.
fn tally_ordering(
    view: &DecisionView<'_>,
    decision: &AdmittedPlacement,
    exclude_denied: bool,
    measures: &MeasureDefinition,
    tally: &mut OrderingTally,
) {
    let placement = decision.placement.as_ref();
    let now_ms = view.now.timestamp_millis();
    let counted: Vec<(usize, f64)> = view
        .scored_pool()
        .into_iter()
        .filter(|i| !(exclude_denied && decision.denied.contains(i)))
        .filter(|i| {
            let telemetry = &view.candidates[*i].account.telemetry;
            telemetry.next_verify_after.is_none_or(|after| view.now >= after)
                && telemetry.expires_at.is_none_or(|expires| view.now < expires)
        })
        .filter_map(|i| {
            let weekly = view.candidates[i].limits.weekly.as_ref()?;
            let reset = weekly.reset_at.filter(|reset| reset.timestamp_millis() > now_ms)?;
            let unspent = 1.0 - f64::from(weekly.usage_percent?) / 100.0;
            (unspent >= measures.min_unspent_share)
                .then(|| (i, reset.timestamp_millis() as f64 / 1000.0))
        })
        .collect();
    if counted.len() < 2 {
        return;
    }
    let earliest = counted.iter().map(|(_, r)| *r).fold(f64::INFINITY, f64::min);
    let latest = counted.iter().map(|(_, r)| *r).fold(f64::NEG_INFINITY, f64::max);
    if latest - earliest < measures.min_reset_gap_seconds {
        return;
    }
    tally.counted += 1;
    let bound_reset = placement
        .and_then(|p| counted.iter().find(|(i, _)| *i == p.account))
        .map(|(_, reset)| *reset);
    if bound_reset.is_some_and(|reset| reset - earliest <= measures.same_reset_seconds) {
        tally.earliest += 1;
        tally.within_gap += 1;
        return;
    }
    if bound_reset.is_some_and(|reset| reset - earliest < measures.min_reset_gap_seconds) {
        tally.within_gap += 1;
    }
    let all_earliest_at_cap = counted
        .iter()
        .filter(|(_, reset)| reset - earliest <= measures.same_reset_seconds)
        .all(|(i, _)| !decision.denied.contains(i) && at_concurrency_bound(view, *i));
    if all_earliest_at_cap {
        tally.missed_at_cap += 1;
    } else {
        tally.missed_other += 1;
    }
}

/// Whether candidate `index` of `view` is at its concurrency bound: without
/// the admission stage the cap; with it the bound the library applies under
/// the account's gate outcome (the fail-safe, or the shipped cap while the
/// gate is unavailable). With the stage it asks the library itself, offering
/// the account alone one interactive slot: a candidate below its bound is
/// bound (admitted, unavailable under the cap, or overridden), one at it is
/// not. A diagnostic of measure (a) only; it decides no binding.
fn at_concurrency_bound(view: &DecisionView<'_>, index: usize) -> bool {
    let candidate = &view.candidates[index];
    let Some(admission) = view.admission else {
        return candidate.concurrent_sessions >= view.weights.max_concurrent_per_account;
    };
    select_assignments_admitted(
        std::slice::from_ref(candidate),
        1,
        view.weights,
        view.rotation,
        view.agent,
        view.now,
        &[view.tiers.get(index).copied().unwrap_or(0)],
        &AdmissionInputs {
            launch_class: LaunchClass::Interactive,
            ..admission.clone()
        },
    )
    .assignments
    .is_empty()
}

/// Runs `trace` under `config`, showing every decision to `observer`.
pub fn simulate(trace: &Trace, config: &SimConfig, observer: &mut dyn SimObserver) -> SimOutcome {
    let agent = AgentSoftware::Claude;
    let epoch = time(trace.start as f64);
    let base = trace
        .accounts
        .iter()
        .map(|account| {
            let mut registry = Account::new(account.name.clone(), agent);
            registry.status = account.status.clone();
            registry.created = epoch;
            registry.last_used = epoch;
            registry
        })
        .collect();
    let mut run = Run {
        trace,
        config,
        agent,
        rotation: RotationState::default(),
        base,
        states: vec![AccountState::default(); trace.accounts.len()],
        bound: vec![None; trace.sessions.len()],
        gate_states: HashMap::new(),
        waiting: Vec::new(),
        waited_sessions: BTreeSet::new(),
        weekly_gated: trace.accounts.iter().map(SimAccount::weekly_gated).collect(),
        admitted_on: vec![None; trace.sessions.len()],
        outcome: SimOutcome {
            weekly: WeeklyGateTally {
                accounts: trace.accounts.iter().filter(|a| a.weekly_gated()).count() as u64,
                account_weeks: trace
                    .accounts
                    .iter()
                    .filter(|a| a.weekly_gated())
                    .map(|a| {
                        let from = a.present_from.max(trace.start);
                        let until = a.present_until.min(trace.end);
                        (until - from).max(0) as f64 / WEEK_SECONDS
                    })
                    .sum(),
                ..WeeklyGateTally::default()
            },
            step_seconds: trace.step_seconds,
            accounts: trace
                .accounts
                .iter()
                .map(|account| AccountTotals {
                    name: account.name.clone(),
                    ..AccountTotals::default()
                })
                .collect(),
            ..SimOutcome::default()
        },
    };
    let mut departures: Vec<usize> = (0..trace.sessions.len()).collect();
    departures.sort_by_key(|i| (trace.sessions[*i].departure, *i));
    let (mut next_arrival, mut next_departure) = (0, 0);
    let mut at = trace.start;
    while at <= trace.end {
        run.step(
            at,
            observer,
            &mut next_arrival,
            &departures,
            &mut next_departure,
        );
        at += trace.step_seconds.max(1);
    }
    for state in &run.states {
        if let Some(window) = &state.five {
            close_five_hour(window, &mut run.outcome.five_hour);
        }
    }
    run.outcome
}
