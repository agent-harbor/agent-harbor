// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Five-hour (binding-window) admission: stage 2 of `MAS-INV1`.
//!
//! This module is the pure admission gate of
//! `specs/Credentials-Management.md` § Five-hour admission (`#mas-admission`),
//! which serves `MAS-AREQ2` (launching sessions does not make an account hit
//! its 5-hour limit). It answers one yes/no question per candidate and
//! account: does the candidate session fit the account's remaining capacity
//! in the window that binds it, given the live sessions' burn?
//!
//! Every function here is a pure function of explicit inputs and an injected
//! clock (`now_ms`, Unix milliseconds): no I/O, no global state, no
//! randomness, so the local launcher and the proxy host get the same decision
//! from the same inputs (`MAS-INV7`). The selection library calls [`admit`]
//! for every candidate that survived the hard exclusions (stage 1) and before
//! the scores and the overdue boost (stages 3 and 4), which only rank what it
//! admits (`MAS-INV1`, `MAS-INV2`, `MAS-INV28`). That wiring, the behaviour
//! when no account passes, and the proxy's `409` answer are not in this
//! module.
//!
//! # The gate in brief
//!
//! For each window of the account that is 24 hours long or shorter
//! (`OD-5`; [`admission_windows`] drops the superseded 5-hour row of an
//! account with no 5-hour limit, rule `AL48-SEL`):
//!
//! - the readings of the window are reduced to one used share by the reading
//!   hygiene of the spec and `OD-11` ([`effective_reading`]);
//! - the window state (open, closed, none open, rolling) gives the time left
//!   `T` and the effective remainder `R_eff`, with the staleness correction
//!   ([`window_budget`]);
//! - each live session projects `E_i = min(b_i T, max(0, S_i - s_i))` and the
//!   candidate `E_c` likewise ([`projected_spend`]);
//! - the gate load is `L = (sum E_i + E_c + delta T) / ((1 - mu) R_eff)` and the
//!   candidate passes the window iff `R_eff > 0` and `L <= theta`, with a
//!   relative tolerance of `1e-9` in favour of admission; `theta` is 1, or
//!   `1 - h` while the account is closed (the hysteresis of `OD-10`).
//!
//! The candidate is admitted iff it passes every gated window; the window with
//! the largest load is the binding one. When the gate has no information
//! (no capacity, a stale or unusable reading, no estimate, no window to test)
//! it is [`AdmissionOutcome::Unavailable`] and a per-account cap applies
//! (`MAS-INV4`, [`concurrency_bound`]): the configured one when the account
//! has no window of 24 hours or less, the shipped one otherwise.
//!
//! # The weekly gate
//!
//! An account whose 5-hour limit is `absent` (and that reports no other
//! window of 24 hours or less) is gated on its weekly window instead
//! (`MAS-AREQ9`, `#mas-weekly-admission`; [`gating_window`] derives the
//! choice from the readings at every decision, `MAS-INV31`): admit iff
//! `C-hat_w rf - R(T_r) >= sum_live b_i min(d_i, T_r) + b_c min(d_c, T_r)`,
//! with the tapering reserve of `OD-37` ([`WeeklyAdmissionConfig::reserve`])
//! and the expected durations of `OD-39` ([`LiveSession::remaining_ms`],
//! [`SessionForecast::duration_ms`], [`DEFAULT_SESSION_DURATION_MS`]). It
//! returns the same [`AdmissionOutcome`]s, so a weekly refusal is a stage-2
//! denial like a 5-hour one (`MAS-INV32`); [`AdmissionDecision::window`] says
//! which gate decided and [`AdmissionDecision::headroom`] what it used.
//!
//! Burns, totals, capacities and the background drain share the account's
//! capacity unit (`#mas-forecast` § Capacity units); burns and drains are in
//! units per hour.

use ah_account_limits::{FiveHourLimitState, WindowKind};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;

/// `mu`, the safety margin of the gate: the share of the remaining capacity
/// it keeps unspent (default 0.15, `#mas-admission` § The test).
pub const DEFAULT_ADMISSION_MARGIN: f64 = 0.15;
/// `h`, the hysteresis band: a closed account admits only at a load of at most
/// `1 - h` (default 0.05, `#mas-admission` § The test, `OD-10`).
pub const DEFAULT_HYSTERESIS_BAND: f64 = 0.05;
/// `telemetry-max-age`: a reading older than this makes the gate unavailable
/// (default 15 minutes, `#mas-admission` § Availability and the concurrency
/// cap). The rule is "no older than", so a reading exactly this old is usable.
pub const DEFAULT_TELEMETRY_MAX_AGE_MS: i64 = 15 * MINUTE_MS;
/// A closed account opens again after this long without a denial
/// (`#mas-admission` § The test).
pub const CLOSED_RELEASE_AFTER_MS: i64 = 10 * MINUTE_MS;
/// The relative tolerance every admission comparison carries in favour of
/// admission, so an exact fit is not lost to rounding (`#mas-admission`
/// § Reading hygiene; with the rung-4 default two sessions fit a fresh
/// window exactly, `SEL-T-121`).
pub const ADMISSION_RELATIVE_TOLERANCE: f64 = 1e-9;
/// The longest window the 5-hour gate tests: the binding window of 24 hours
/// or less (`OD-5`). A longer window (the weekly one) is not part of that
/// gate (`SC-WM-09`); the weekly gate tests it for an `absent` account.
pub const MAX_BINDING_WINDOW_MS: i64 = 24 * HOUR_MS;
/// `W_5`, the length of the 5-hour window.
pub const FIVE_HOUR_WINDOW_MS: i64 = 5 * HOUR_MS;
/// The eta is checked by re-evaluating the gate at this step
/// (`#mas-admission` § When no account passes: "minute by minute").
pub const ETA_STEP_MS: i64 = MINUTE_MS;

// Weekly-window admission (`#mas-weekly-admission`, `MAS-AREQ9`).
/// `R0` as a share of the weekly capacity `C-hat_w`: the weekly reserve far
/// from the reset is 10 % of the capacity (`OD-37`, decided by the operator
/// on 2026-11-17). Replaceable: experiment `X15` tunes it.
pub const DEFAULT_WEEKLY_RESERVE_FRACTION: f64 = 0.10;
/// The reserve's taper is 1 at and above this time to the weekly reset
/// (48 hours, `OD-37`; a proposal `X15` tunes).
pub const DEFAULT_WEEKLY_TAPER_FULL_MS: i64 = 48 * HOUR_MS;
/// ... falls linearly to 0 at this time to the reset, and is 0 below it
/// (6 hours, `OD-37`; a proposal `X15` tunes).
pub const DEFAULT_WEEKLY_TAPER_ZERO_MS: i64 = 6 * HOUR_MS;
/// The reserve's floor is this much of the account's live burn (one hour,
/// `OD-37`); it tapers with the reserve.
pub const DEFAULT_WEEKLY_LIVE_BURN_FLOOR_MS: i64 = HOUR_MS;
/// `d`, a session's expected duration when the caller has no estimate of it
/// (`OD-39`; the estimator from recorded durations is not wired yet): 2 hours.
///
/// Why 2 hours: no per-session durations are recorded in the repository's
/// fixtures. The EWS2 export of the proxy's series
/// (`tests/fixtures/ews/proxy-account-series-2026-11-02.jsonl.gz`) has the
/// live-session count of every account at 5-minute steps: 25 700
/// session-hours against 16 622 net session starts, so by Little's law the
/// mean session lasts at most 1.55 hours (net starts undercount starts, so
/// this is an upper bound on the mean). 2 hours sits above that bound and at
/// the top of the simulator's range of mean session lengths (0.3 to 2 hours,
/// `selection_sim::GeneratorConfig::max_mean_session_hours`). A longer
/// duration counts more consumption, so erring long errs strict. It stands in
/// for the `p80` of `OD-39` until the estimator supplies one, and `X15`
/// replaces it.
pub const DEFAULT_SESSION_DURATION_MS: i64 = 2 * HOUR_MS;

// Reading hygiene (`#mas-admission` § Reading hygiene, `OD-11`).
/// An `observed_at` more than this after now is clamped to now.
const FUTURE_CLAMP_AFTER_MS: i64 = 2 * MINUTE_MS;
/// An `observed_at` more than this after now is dropped.
const FUTURE_DROP_AFTER_MS: i64 = HOUR_MS;
/// Two readings whose reset instants are within this of each other read the
/// same window.
const SAME_WINDOW_RESET_MS: i64 = MINUTE_MS;
/// A lower reading may replace the largest one only once the largest is older
/// than this.
const CREDIT_MAX_AGE_MS: i64 = 30 * MINUTE_MS;
/// ... and only when a second lower reading at least this much later confirms
/// it.
const CREDIT_CONFIRM_GAP_MS: i64 = 5 * MINUTE_MS;
/// Two readings within this of each other ...
const CONTRADICTION_GAP_MS: i64 = 2 * MINUTE_MS;
/// ... that differ by more than this many percentage points contradict each
/// other.
const CONTRADICTION_POINTS: f64 = 20.0;

// Live-session refinement (`#mas-burn` § Progress).
/// The prediction's weight in a live session's burn decays to 0 over this age.
const REFINE_RAMP_MS: i64 = 30 * MINUTE_MS;
/// A session that outlives its median total is assumed to spend at least this
/// multiple of what it has spent.
const OUTLIVED_MEDIAN_FACTOR: f64 = 1.5;

/// The tunable settings of the gate. [`Default`] gives the spec defaults.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdmissionConfig {
    /// `mu`, in `[0, 1)`.
    pub margin: f64,
    /// `h`, in `[0, 1)`.
    pub hysteresis_band: f64,
    /// `telemetry-max-age` in milliseconds, at least 0. It is also the
    /// staleness of the weekly reading for the weekly gate (`OD-41`, the
    /// recommended default pending the operator).
    pub telemetry_max_age_ms: i64,
    /// The settings of the weekly gate (`#mas-weekly-admission`).
    pub weekly: WeeklyAdmissionConfig,
}

impl Default for AdmissionConfig {
    fn default() -> Self {
        Self {
            margin: DEFAULT_ADMISSION_MARGIN,
            hysteresis_band: DEFAULT_HYSTERESIS_BAND,
            telemetry_max_age_ms: DEFAULT_TELEMETRY_MAX_AGE_MS,
            weekly: WeeklyAdmissionConfig::default(),
        }
    }
}

/// The tunable settings of the weekly gate (`#mas-weekly-admission`). Every
/// number is replaceable; experiment `X15` tunes them. [`Default`] gives the
/// spec's: the tapering reserve of `OD-37` (decided by the operator on
/// 2026-11-17) and the default duration of [`DEFAULT_SESSION_DURATION_MS`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeeklyAdmissionConfig {
    /// `R0 / C-hat_w`, in `[0, 1)`.
    pub reserve_fraction: f64,
    /// The time to the reset at and above which the taper is 1.
    pub taper_full_ms: i64,
    /// The time to the reset at and below which the taper is 0; below
    /// [`Self::taper_full_ms`] and at least 0.
    pub taper_zero_ms: i64,
    /// The reserve's floor is this much of the live burn, at least 0.
    pub live_burn_floor_ms: i64,
    /// A session's expected duration when no estimate is given, above 0.
    pub default_session_duration_ms: i64,
}

impl Default for WeeklyAdmissionConfig {
    fn default() -> Self {
        Self {
            reserve_fraction: DEFAULT_WEEKLY_RESERVE_FRACTION,
            taper_full_ms: DEFAULT_WEEKLY_TAPER_FULL_MS,
            taper_zero_ms: DEFAULT_WEEKLY_TAPER_ZERO_MS,
            live_burn_floor_ms: DEFAULT_WEEKLY_LIVE_BURN_FLOOR_MS,
            default_session_duration_ms: DEFAULT_SESSION_DURATION_MS,
        }
    }
}

impl WeeklyAdmissionConfig {
    /// Whether every setting is in its range. An invalid weekly setting makes
    /// the weekly gate [`UnavailableReason::InvalidConfig`] (the shipped cap
    /// applies, `MAS-INV4`); it does not touch the 5-hour gate.
    pub fn is_valid(&self) -> bool {
        self.reserve_fraction.is_finite()
            && (0.0..1.0).contains(&self.reserve_fraction)
            && self.taper_zero_ms >= 0
            && self.taper_full_ms > self.taper_zero_ms
            && self.live_burn_floor_ms >= 0
            && self.default_session_duration_ms > 0
    }

    /// `taper(T_r)` of `OD-37`: 1 at and above [`Self::taper_full_ms`] to the
    /// reset, 0 at and below [`Self::taper_zero_ms`], linear between.
    pub fn taper(&self, time_left_ms: i64) -> f64 {
        if time_left_ms >= self.taper_full_ms {
            1.0
        } else if time_left_ms <= self.taper_zero_ms {
            0.0
        } else {
            (time_left_ms - self.taper_zero_ms) as f64
                / (self.taper_full_ms - self.taper_zero_ms) as f64
        }
    }

    /// The weekly reserve `R(T_r) = taper(T_r) * max(R0, F)` of `OD-37`, with
    /// `R0 = reserve_fraction * C-hat_w` and `F` the floor, one hour of the
    /// live sessions' burn (`live_burn_per_hour`). The floor counts only
    /// while the taper is above 0 and tapers with it, so the reserve is 0
    /// within [`Self::taper_zero_ms`] of the reset whatever the live burn,
    /// and is `R0` far from the reset while the live burn is below `R0` per
    /// hour. Continuous in `T_r` and never increasing as the reset nears.
    pub fn reserve(&self, capacity: f64, live_burn_per_hour: f64, time_left_ms: i64) -> f64 {
        let taper = self.taper(time_left_ms);
        if taper <= 0.0 {
            return 0.0;
        }
        let r0 = nonnegative_product(self.reserve_fraction, capacity);
        let floor = nonnegative_product(live_burn_per_hour, ms_to_hours(self.live_burn_floor_ms));
        taper * r0.max(floor)
    }
}

impl AdmissionConfig {
    /// Whether every setting is in its range. An invalid configuration makes
    /// the gate [`UnavailableReason::InvalidConfig`]: it falls back to the cap
    /// rather than deciding on a margin it cannot trust (`MAS-INV4`).
    pub fn is_valid(&self) -> bool {
        let fraction = |x: f64| x.is_finite() && (0.0..1.0).contains(&x);
        fraction(self.margin) && fraction(self.hysteresis_band) && self.telemetry_max_age_ms >= 0
    }
}

/// One reading of one window, from any oracle (limit headers, the usage-body
/// collector, the session history). The caller has already dropped readings
/// of accounts outside the organization's registry (`#mas-admission`
/// § Reading hygiene) and converted counts to a used share.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowReading {
    /// When the reading was taken, Unix milliseconds (skew-corrected).
    pub observed_at_ms: i64,
    /// The used share of the window, 0 to 100. A value above 100 is read as
    /// 100; a negative or non-finite value makes the gate unavailable.
    pub used_percent: f64,
    /// The provider reported the window at its limit.
    pub limited: bool,
    /// The window's reset instant, Unix milliseconds, when the reading gave
    /// one.
    pub reset_at_ms: Option<i64>,
}

/// How a window returns its capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetRule {
    /// The window resets at an instant: open until its reset, then a new
    /// window opens with the next request.
    Fixed,
    /// The window rolls continuously with no reset instant: the gate uses
    /// `T = W` and ignores any return of capacity, which is conservative.
    Rolling,
}

/// One window of an account, as the gate reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct GateWindow {
    /// The window's kind, for the decision reason.
    pub kind: WindowKind,
    /// `W`, the window's length in milliseconds. Only windows of 24 hours or
    /// less are gated (`OD-5`).
    pub length_ms: i64,
    /// How the window returns capacity.
    pub reset_rule: ResetRule,
    /// `C-hat`, the window's capacity in the account's units: `limit_value`
    /// when the provider reports counts, else the calibrated capacity of
    /// `#mas-forecast`. `None` when uncalibrated: the gate is unavailable.
    pub capacity: Option<f64>,
    /// The window's readings, in any order and with duplicates.
    pub readings: Vec<WindowReading>,
    /// `t_first`, the first request Agent Harbor served after the last reset,
    /// when known; it dates the window a closed one gives way to.
    pub first_request_after_reset_ms: Option<i64>,
    /// The units Agent Harbor served since the last reset instant (0 when
    /// none or unknown): what a new window has already spent.
    pub served_since_reset: f64,
}

/// One live session on the account: its burn `b_i`, spent `s_i` and total
/// `S_i`, refined by its own history ([`refine_live_session`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveSession {
    /// `b_i`, units per hour.
    pub burn_per_hour: f64,
    /// `s_i`, units spent so far.
    pub spent: f64,
    /// `S_i`, its total in units; `None` is unbounded (the rung-4 default).
    pub total: Option<f64>,
    /// `d_i`, its expected remaining duration in milliseconds, which the
    /// weekly gate counts its burn over (`OD-39`); `None` is
    /// [`WeeklyAdmissionConfig::default_session_duration_ms`]. The 5-hour
    /// gate does not read it.
    pub remaining_ms: Option<i64>,
}

/// Which rung of the estimator ladder of `#mas-burn` produced a forecast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimatorLevel {
    /// Rung 1: the hashed linear quantile model.
    Model,
    /// Rung 2: the empirical quantiles of the agent x project class x origin
    /// stratum.
    Stratum,
    /// Rung 3: the agent pool's per-session quantiles.
    AgentPool,
    /// Rung 4: the catalog default ([`default_forecast`]).
    CatalogDefault,
}

/// A session's demand forecast (`#mas-burn` § Interface). The gate reads the
/// upper quantiles (0.9 by default) of the candidate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionForecast {
    /// Median burn, units per hour.
    pub burn_p50: f64,
    /// Upper-quantile burn, units per hour.
    pub burn_p90: f64,
    /// Median total in units; `None` is unbounded.
    pub total_p50: Option<f64>,
    /// Upper-quantile total in units; `None` is unbounded.
    pub total_p90: Option<f64>,
    /// The rung that answered; `None` is rung 5, "no estimate", and makes the
    /// gate unavailable.
    pub level: Option<EstimatorLevel>,
    /// `d_c`, the session's expected duration in milliseconds (`OD-39`: the
    /// estimator's `p80` for the agent and project, or the campaign slot
    /// length), which the weekly gate counts its burn over; `None` is
    /// [`WeeklyAdmissionConfig::default_session_duration_ms`]. The 5-hour
    /// gate does not read it.
    pub duration_ms: Option<i64>,
}

/// A live session's own history, which refines its launch-time forecast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionProgress {
    /// The session's age in milliseconds.
    pub age_ms: i64,
    /// Units it has spent.
    pub spent: f64,
    /// `b_obs`, the larger of its 10-minute and 30-minute rates (units per
    /// hour), when the session history has them.
    pub observed_burn_per_hour: Option<f64>,
}

/// Everything the gate reads about one account.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountGateInput {
    /// The account's windows. [`admission_windows`] prepares them by the
    /// account's 5-hour state. The 5-hour gate tests only those of 24 hours or
    /// less; the weekly gate tests the weekly one ([`gating_window`]).
    pub windows: Vec<GateWindow>,
    /// The live sessions on the account, including bindings made without
    /// admission (named, affinity, restored, load fallback), which still count
    /// as load (`MAS-INV5`).
    pub live: Vec<LiveSession>,
    /// `delta`, the recent quantile of the drain that did not pass through
    /// Agent Harbor, units per hour; `None` when unknown (read as 0). The
    /// weekly gate does not read it (its rule has no drain term).
    pub background_drain_per_hour: Option<f64>,
    /// The account's 5-hour limit state (`AL48-SEL`), as derived from its
    /// readings at this decision: with [`Self::windows`] it decides which
    /// window gates the candidate ([`gating_window`], `MAS-INV31`). Nothing
    /// else is stored to mark an account.
    pub five_hour_limit: FiveHourLimitState,
}

/// Which window gates a candidate (`MAS-INV31`; the `window` label of the
/// `MAS-AREQ9` observation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GatingWindow {
    /// The 5-hour gate of `#mas-admission`, over every window of 24 hours or
    /// less.
    FiveHour,
    /// The weekly gate of `#mas-weekly-admission`.
    Weekly,
}

impl GatingWindow {
    /// The label spelling (`five_hour`, `weekly`).
    pub fn as_str(self) -> &'static str {
        match self {
            GatingWindow::FiveHour => "five_hour",
            GatingWindow::Weekly => "weekly",
        }
    }
}

/// The window that gates `input` at this decision (`MAS-INV31`,
/// `#mas-weekly-admission` § Which window gates, derived), from the
/// account's 5-hour state and the readings the decision has:
///
/// - `present`: the 5-hour gate, exactly as before (a `present` account with
///   no `rolling_5h` row is never handed to the weekly gate: its binding
///   window exists and is unread, `MUT-118`);
/// - `absent` or `unknown` that reports a window of 24 hours or less (for
///   `absent`, one other than the superseded `rolling_5h` row; the telemetry
///   carries no other today): the 5-hour gate on that window, as before AL48
///   for `unknown`. A reported window counts whether or not it is read: one
///   that exists and is unread is a binding window the shipped cap protects
///   (`NoReading`, `NoCapacity`), exactly as the interim rule held it, and is
///   never handed to the weekly gate (as `MUT-118` for `present`);
/// - `absent` with no such window, and `unknown` with no such window but a
///   weekly reading: the weekly gate. An `unknown` account in this case is
///   one whose 5-hour window is unreported (no marker and no `rolling_5h`
///   row), in practice a verified account seen only through response
///   headers. These are exactly the accounts the interim rule (`OD-40`) gave
///   the configured cap untested when their weekly reading was fresh, and
///   the shipped cap otherwise; the weekly gate decides the same accounts
///   with the test `MAS-AREQ9` asks for and keeps the shipped cap whenever it
///   is unavailable, so it is never looser. With a stale weekly reading (or,
///   for `absent`, none) the weekly gate is unavailable and the shipped cap
///   applies (`MUT-116`);
/// - `unknown` with no reading of any window: the 5-hour gate, which is
///   unavailable (`NoReading`) and applies the shipped cap.
///
/// A pure function of the readings, re-derived on every call, so an account
/// whose 5-hour row reappears is gated on it from the next decision; nothing
/// is stored to mark an account.
pub fn gating_window(input: &AccountGateInput) -> GatingWindow {
    // Whether the account reports a window of 24 hours or less, read or not
    // (an `absent` account's superseded `rolling_5h` row aside).
    let reports_binding_window = |skip_five_hour: bool| {
        input.windows.iter().any(|w| {
            w.length_ms <= MAX_BINDING_WINDOW_MS
                && !(skip_five_hour && w.kind == WindowKind::Rolling5h)
        })
    };
    let read_weekly_window = || {
        input
            .windows
            .iter()
            .any(|w| w.length_ms > MAX_BINDING_WINDOW_MS && !w.readings.is_empty())
    };
    match input.five_hour_limit {
        FiveHourLimitState::Present => GatingWindow::FiveHour,
        FiveHourLimitState::Absent if !reports_binding_window(true) => GatingWindow::Weekly,
        FiveHourLimitState::Unknown if !reports_binding_window(false) && read_weekly_window() => {
            GatingWindow::Weekly
        }
        FiveHourLimitState::Absent | FiveHourLimitState::Unknown => GatingWindow::FiveHour,
    }
}

/// The headroom a gate decision used (`MAS-AREQ9` Observation): the budget
/// the projected consumption was tested against. The load is
/// `projected / budget`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GateHeadroom {
    /// The budget: `(1 - mu) R_eff` of the binding window for the 5-hour
    /// gate, `C-hat_w * rf - R(T_r)` for the weekly gate.
    pub budget: f64,
    /// The projected consumption of the live sessions and the candidate
    /// (plus the drain, for the 5-hour gate).
    pub projected: f64,
}

/// The terms of one weekly-gate decision (`#mas-weekly-admission` § The
/// rule), for the decision reason and the status surfaces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeeklyBudget {
    /// `C-hat_w`, in the weekly row's units (100 for a percent-only row).
    pub capacity: f64,
    /// `C-hat_w * rf`, the remaining weekly quota.
    pub remaining: f64,
    /// `T_r`, the time to the weekly reset in milliseconds.
    pub time_left_ms: i64,
    /// `R(T_r)`, the tapered reserve (`OD-37`).
    pub reserve: f64,
    /// `sum_live b_i min(d_i, T_r) + b_c min(d_c, T_r)`.
    pub projected: f64,
}

/// The account's closed state (`account_gate_state`, in memory at the proxy).
/// No row means open, so the gate works statelessly and the row only damps
/// flapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateStateRow {
    /// `closed_since`: the denial that closed the account.
    pub closed_since_ms: i64,
    /// The latest denial; ten minutes without one opens the account.
    pub last_denial_ms: i64,
    /// The binding window's reset instant when it closed; the account opens
    /// at that instant. `None` for a rolling window.
    pub window_reset_at_ms: Option<i64>,
}

/// The state of a window at `now` (`#mas-admission` § Window state).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowState {
    /// `t_r > now`: `T = t_r - now`, `R_eff` from the reading.
    Open,
    /// `t_r <= now`: a new window opens with the next request.
    Closed,
    /// A fixed window whose reading gives no reset instant: none is open.
    NoneOpen,
    /// A continuously rolling window: `T = W`.
    Rolling,
}

/// The time left and the effective remainder of one window at `now`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowBudget {
    /// The window's kind.
    pub kind: WindowKind,
    /// Its state.
    pub state: WindowState,
    /// `T` in milliseconds, at least 1.
    pub time_left_ms: i64,
    /// `R_eff` in units, at least 0.
    pub r_eff: f64,
}

/// Why the gate cannot decide; the shipped per-account cap applies, the
/// smaller of the configured cap and 2 (`MAS-INV4`, [`concurrency_bound`]).
/// No reason widens it: an account with no window of 24 hours or less that
/// is read now is decided by the weekly gate ([`gating_window`],
/// `MAS-AREQ9`), not left to the configured cap untested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableReason {
    /// A setting of [`AdmissionConfig`] is out of range.
    InvalidConfig,
    /// A gated window has no calibrated capacity.
    NoCapacity,
    /// A gated window has no reading.
    NoReading,
    /// A gated window's newest reading is older than `telemetry-max-age`.
    StaleReading {
        /// The reading's age in milliseconds.
        age_ms: i64,
    },
    /// A quantity is not finite or is negative, or a window has no length.
    UnusableInput,
    /// The candidate has no estimator level.
    NoEstimate,
}

impl UnavailableReason {
    /// A stable identifier for logs and decision reasons.
    pub fn as_str(self) -> &'static str {
        match self {
            UnavailableReason::InvalidConfig => "invalid_config",
            UnavailableReason::NoCapacity => "no_capacity",
            UnavailableReason::NoReading => "no_reading",
            UnavailableReason::StaleReading { .. } => "stale_reading",
            UnavailableReason::UnusableInput => "unusable_input",
            UnavailableReason::NoEstimate => "no_estimate",
        }
    }
}

/// The gate's answer for one candidate on one account (`#mas-admission`
/// § Observability). `Overridden` belongs to the caller's no-pass rule, not
/// to the gate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AdmissionOutcome {
    /// The candidate fits; `load` is the binding window's gate load.
    Admitted {
        /// The binding gate load `L_a`.
        load: f64,
    },
    /// The candidate does not fit.
    Denied {
        /// The binding gate load `L_a` (`+inf` when `R_eff` is 0).
        load: f64,
    },
    /// The gate cannot decide; the per-account cap applies.
    Unavailable {
        /// Why.
        why: UnavailableReason,
    },
}

impl AdmissionOutcome {
    /// Whether the candidate was admitted.
    pub fn is_admitted(&self) -> bool {
        matches!(self, AdmissionOutcome::Admitted { .. })
    }

    /// The binding gate load, when the gate decided.
    pub fn load(&self) -> Option<f64> {
        match self {
            AdmissionOutcome::Admitted { load } | AdmissionOutcome::Denied { load } => Some(*load),
            AdmissionOutcome::Unavailable { .. } => None,
        }
    }
}

/// What the reading hygiene did, for the audit trail (`#mas-admission`
/// § Reading hygiene). None of these carry content, only numbers and times.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HygieneNote {
    /// A reading dated more than 2 minutes after now was clamped to now.
    FutureClamped {
        /// The reading's original `observed_at`.
        observed_at_ms: i64,
    },
    /// A reading dated more than 1 hour after now was dropped.
    FutureDropped {
        /// The reading's original `observed_at`.
        observed_at_ms: i64,
    },
    /// `window_credit`: a confirmed lower reading replaced an old maximum.
    WindowCredit {
        /// The used share that was replaced.
        replaced_percent: f64,
        /// The lower used share that replaced it.
        by_percent: f64,
    },
    /// `telemetry_contradiction`: two readings within 2 minutes differ by more
    /// than 20 points; admission used the larger.
    TelemetryContradiction {
        /// The larger used share.
        larger_percent: f64,
        /// The smaller used share.
        smaller_percent: f64,
    },
}

/// The one used share the gate reads for a window ([`effective_reading`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectiveReading {
    /// The used share admission uses, 0 to 100.
    pub used_percent: f64,
    /// A `limited` reading holds the window at 100 %.
    pub limited: bool,
    /// The current window's reset instant (from its newest reading).
    pub reset_at_ms: Option<i64>,
    /// The newest reading of the current window: it decides availability.
    pub newest_observed_at_ms: i64,
    /// The reading the used share came from: the staleness correction counts
    /// the live burn since then.
    pub source_observed_at_ms: i64,
}

/// The full answer of [`admit`].
#[derive(Debug, Clone, PartialEq)]
pub struct AdmissionDecision {
    /// The outcome.
    pub outcome: AdmissionOutcome,
    /// `theta_a` the candidate was tested against: 1, or `1 - h` while closed.
    pub threshold: f64,
    /// The binding window (the largest load), when the gate decided.
    pub binding: Option<WindowBudget>,
    /// The closed-state row to store after this decision (`None`: open).
    pub next_state: Option<GateStateRow>,
    /// What the reading hygiene did.
    pub notes: Vec<HygieneNote>,
    /// The window that gated the candidate ([`gating_window`]).
    pub window: GatingWindow,
    /// The account's 5-hour state as derived for this decision, recorded
    /// beside the window so a reader can tell an `absent` account from an
    /// `unknown` one the weekly gate decided.
    pub five_hour_limit: FiveHourLimitState,
    /// The headroom the gate used, when it decided.
    pub headroom: Option<GateHeadroom>,
    /// The weekly gate's terms, when it decided.
    pub weekly: Option<WeeklyBudget>,
}

/// Why the gate refused a candidate (`MAS-AREQ9` Observation: "for a
/// refusal, the reason"), read from the terms of the refusal itself
/// ([`AdmissionDecision::refusal_reason`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalReason {
    /// The budget is not positive: for the weekly gate the remaining weekly
    /// quota does not exceed the reserve, for the 5-hour gate the binding
    /// window has nothing left (`R_eff` = 0).
    NoBudget,
    /// The projected consumption exceeds the budget.
    OverBudget,
    /// The 5-hour gate only: the projected consumption fits the budget but
    /// not the lowered threshold `1 - h` of an account the gate closed
    /// (`#mas-admission` § Hysteresis).
    Closed,
}

impl RefusalReason {
    /// A stable identifier for the status surfaces.
    pub fn as_str(self) -> &'static str {
        match self {
            RefusalReason::NoBudget => "no_budget",
            RefusalReason::OverBudget => "over_budget",
            RefusalReason::Closed => "closed",
        }
    }
}

impl AdmissionDecision {
    /// Why the gate refused the candidate, `None` unless it did. Read from
    /// the decision's own terms ([`Self::headroom`], [`Self::threshold`]),
    /// with the gate's tolerance ([`ADMISSION_RELATIVE_TOLERANCE`]), so the
    /// status surfaces name the reason of the refusal the gate made and never
    /// a re-evaluation of the rule.
    pub fn refusal_reason(&self) -> Option<RefusalReason> {
        if !matches!(self.outcome, AdmissionOutcome::Denied { .. }) {
            return None;
        }
        let Some(headroom) = self.headroom else {
            // A denial always carries its headroom; a decision without one
            // has no budget to fit in.
            return Some(RefusalReason::NoBudget);
        };
        // A budget that is not a positive number (NaN included) has no room.
        if headroom.budget.is_nan() || headroom.budget <= 0.0 {
            return Some(RefusalReason::NoBudget);
        }
        let fits_budget =
            headroom.projected <= headroom.budget * (1.0 + ADMISSION_RELATIVE_TOLERANCE);
        if self.threshold < 1.0 && fits_budget {
            Some(RefusalReason::Closed)
        } else {
            Some(RefusalReason::OverBudget)
        }
    }
}

/// The earliest instant a denied candidate would pass (`#mas-admission`
/// § When no account passes), if the live sessions kept their burn and
/// nothing else were admitted: an upper bound on the wait.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdmissionEta {
    /// The eta in milliseconds after now: the closed form when the
    /// minute-by-minute re-evaluation agrees with it, else the re-evaluation.
    pub eta_ms: i64,
    /// `Delta*` of the closed form in hours, clamped to `[0, T]`.
    pub closed_form_hours: f64,
    /// The first minute (as milliseconds after now) at which the
    /// re-evaluation admits, when one does within the search horizon.
    pub first_admitting_minute_ms: Option<i64>,
}

/// The two concurrency bounds the gate's availability chooses between
/// (`#mas-admission` § Availability and the concurrency cap, `OD-10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConcurrencyBounds {
    /// The shipped cap, `min(max-concurrent-per-account, 2)` at both sites:
    /// the admission rule when the gate is unavailable (`MAS-INV4`).
    pub no_telemetry_cap: u32,
    /// The configured `max-concurrent-per-account`: the very conservative
    /// fail-safe hard cap that bounds the gate's dynamic cap when it is
    /// available (`OD-10`: no fixed ceiling, any hard cap only a fail-safe;
    /// `OD-40`: the same for an account the weekly gate decides).
    pub fail_safe_cap: u32,
}

/// The most live sessions an account may hold for `outcome`'s gate state: the
/// fail-safe (the configured cap) when the gate decided, the 5-hour or the
/// weekly one, and the shipped cap when it is unavailable for any reason
/// (`MUT-111`, `MUT-116`). The
/// fail-safe is never below the shipped cap, because a bound that is tighter
/// with information than without it is not a fail-safe (`E20`: a ceiling is
/// lowered "down to the cap", not below).
pub fn concurrency_bound(outcome: &AdmissionOutcome, bounds: &ConcurrencyBounds) -> u32 {
    let configured = bounds.fail_safe_cap.max(bounds.no_telemetry_cap);
    match outcome {
        AdmissionOutcome::Unavailable { .. } => bounds.no_telemetry_cap,
        AdmissionOutcome::Admitted { .. } | AdmissionOutcome::Denied { .. } => configured,
    }
}

/// Whether an account with `live_sessions` may take one more session under
/// [`concurrency_bound`]. An unavailable gate never denies by itself: it
/// applies a cap, as the shipped policy does (`MAS-INV4`).
pub fn within_concurrency_bound(
    outcome: &AdmissionOutcome,
    live_sessions: u32,
    bounds: &ConcurrencyBounds,
) -> bool {
    live_sessions < concurrency_bound(outcome, bounds)
}

/// The windows the gate tests for an account in 5-hour state `five_hour`
/// (`AL48-SEL`, `OD-5`). An account with no 5-hour limit (`Absent`) has its
/// superseded `rolling_5h` row dropped, so it is tested on the window of 24
/// hours or less that binds it and never on an invented 5-hour one; with no
/// such window the weekly gate decides it ([`gating_window`], `MAS-AREQ9`).
/// `Present` and `Unknown` read every window, as before AL48 (row 1 of the
/// AL48-SEL decisions).
pub fn admission_windows(
    five_hour: FiveHourLimitState,
    windows: Vec<GateWindow>,
) -> Vec<GateWindow> {
    match five_hour {
        FiveHourLimitState::Absent => {
            windows.into_iter().filter(|w| w.kind != WindowKind::Rolling5h).collect()
        }
        FiveHourLimitState::Present | FiveHourLimitState::Unknown => windows,
    }
}

/// The rung-4 catalog default of `#mas-burn`: burn
/// `b_def = (1 - mu) C-hat / (W n_cap)` and an unbounded total, so that on a
/// fresh window the gate admits exactly the `n_cap` sessions the concurrency
/// cap allows (`SEL-T-121`): an absent estimator reproduces the shipped
/// behaviour. `None` when the capacity, the window or the cap cannot give a
/// finite positive burn.
pub fn default_forecast(
    capacity: f64,
    window_length_ms: i64,
    margin: f64,
    n_cap: u32,
) -> Option<SessionForecast> {
    if !(capacity.is_finite() && capacity > 0.0)
        || window_length_ms <= 0
        || n_cap == 0
        || !(margin.is_finite() && (0.0..1.0).contains(&margin))
    {
        return None;
    }
    let burn = (1.0 - margin) * capacity / (ms_to_hours(window_length_ms) * f64::from(n_cap));
    if !burn.is_finite() {
        return None;
    }
    Some(SessionForecast {
        burn_p50: burn,
        burn_p90: burn,
        total_p50: None,
        total_p90: None,
        level: Some(EstimatorLevel::CatalogDefault),
        duration_ms: None,
    })
}

/// A live session's burn, spent and total from its launch-time `forecast` and
/// its own history (`#mas-burn` § Progress):
/// `b = max(b_obs, (1 - w) b_0.9)` with `w = min(1, age / 30 min)`, and
/// `S = max(S_0.9, 1.5 s if s > S_0.5)`. With no observed rate the session
/// keeps the launch-time upper quantile for its whole life (the fallback of
/// register entry `E8`), because a ramp toward a rate that was never measured
/// would read an unmeasured session as idle.
pub fn refine_live_session(forecast: &SessionForecast, progress: &SessionProgress) -> LiveSession {
    let burn_per_hour = match progress.observed_burn_per_hour {
        Some(observed) => {
            let w = (ms_to_hours(progress.age_ms.max(0)) / ms_to_hours(REFINE_RAMP_MS)).min(1.0);
            observed.max((1.0 - w) * forecast.burn_p90)
        }
        None => forecast.burn_p90,
    };
    let total = forecast.total_p90.map(|upper| match forecast.total_p50 {
        Some(median) if progress.spent > median => {
            upper.max(OUTLIVED_MEDIAN_FACTOR * progress.spent)
        }
        _ => upper,
    });
    LiveSession {
        burn_per_hour,
        spent: progress.spent,
        total,
        // The launch-time expected duration, not reduced by the session's
        // age: a session that has outlived its estimate is not assumed to
        // be about to end, which errs strict. The estimator of recorded
        // durations refines this (`OD-39`).
        remaining_ms: forecast.duration_ms,
    }
}

/// Add an admitted candidate to the live set at its predicted burn, so the
/// next slot of the same launch is tested against it (`#mas-admission`
/// § Several slots: a burst cannot all pass on the same snapshot).
pub fn join_live_set(input: &mut AccountGateInput, candidate: &SessionForecast) {
    input.live.push(LiveSession {
        burn_per_hour: candidate.burn_p90,
        spent: 0.0,
        total: candidate.total_p90,
        remaining_ms: candidate.duration_ms,
    });
}

/// `E = min(b T, remaining)`: the projected spend over the `time_left_ms` of a
/// session burning `burn_per_hour` with `remaining` of its total left (`None`:
/// unbounded). The first term assumes the session runs to the reset, the
/// second caps it by its total.
pub fn projected_spend(burn_per_hour: f64, remaining: Option<f64>, time_left_ms: i64) -> f64 {
    let by_rate = nonnegative_product(burn_per_hour, ms_to_hours(time_left_ms));
    match remaining {
        Some(left) => by_rate.min(left.max(0.0)),
        None => by_rate,
    }
}

/// The closed state as it stands at `now`, after the release rules of
/// `#mas-admission` § The test: the account is open again (no row) when its
/// last live session has ended, after 10 minutes without a denial, or once
/// the window it closed in has reset. The fourth release, a candidate's load
/// at most `1 - h`, is the admission itself ([`admit`]).
pub fn effective_gate_state(
    row: Option<&GateStateRow>,
    live_sessions: usize,
    now_ms: i64,
) -> Option<GateStateRow> {
    let row = row?;
    if live_sessions == 0 {
        return None;
    }
    if now_ms.saturating_sub(row.last_denial_ms) >= CLOSED_RELEASE_AFTER_MS {
        return None;
    }
    if let Some(reset_at) = row.window_reset_at_ms {
        if now_ms >= reset_at {
            return None;
        }
    }
    Some(*row)
}

/// `theta_a`: 1 while open, `1 - h` while closed.
pub fn admission_threshold(effective_state: Option<&GateStateRow>, cfg: &AdmissionConfig) -> f64 {
    match effective_state {
        // An invalid band makes the gate unavailable before any test, so the
        // threshold reported with that outcome is the open one.
        Some(_) if cfg.is_valid() => 1.0 - cfg.hysteresis_band,
        _ => 1.0,
    }
}

/// The used share the gate reads for one window, by the reading hygiene of
/// `#mas-admission` § Reading hygiene and `OD-11`:
///
/// - an `observed_at` more than 2 minutes after now is clamped to now, and more
///   than 1 hour after is dropped, each with a note;
/// - a non-finite or negative used share makes the gate unavailable (it is not
///   clamped); a share above 100 is read as 100;
/// - readings are ordered by `observed_at` and a duplicate changes nothing;
/// - the current window is that of the newest reading (reset instants within
///   60 s of each other are one window);
/// - within the window the used share does not decrease: a later lower
///   reading is lag, and the largest stands, except that a maximum older than
///   30 minutes is replaced by a lower reading that a second lower reading at
///   least 5 minutes later confirms (`window_credit`);
/// - two readings within 2 minutes that differ by more than 20 points make
///   admission use the larger (`telemetry_contradiction`);
/// - a `limited` reading holds the window at 100 % until its reset instant.
///
/// The result does not depend on the order of `readings`.
pub fn effective_reading(
    readings: &[WindowReading],
    now_ms: i64,
    notes: &mut Vec<HygieneNote>,
) -> Result<EffectiveReading, UnavailableReason> {
    let mut kept: Vec<WindowReading> = Vec::with_capacity(readings.len());
    for reading in readings {
        let ahead = reading.observed_at_ms.saturating_sub(now_ms);
        if ahead > FUTURE_DROP_AFTER_MS {
            notes.push(HygieneNote::FutureDropped {
                observed_at_ms: reading.observed_at_ms,
            });
            continue;
        }
        let observed_at_ms = if ahead > FUTURE_CLAMP_AFTER_MS {
            notes.push(HygieneNote::FutureClamped {
                observed_at_ms: reading.observed_at_ms,
            });
            now_ms
        } else {
            reading.observed_at_ms
        };
        if !is_quantity(reading.used_percent) {
            return Err(UnavailableReason::UnusableInput);
        }
        kept.push(WindowReading {
            observed_at_ms,
            used_percent: reading.used_percent.min(100.0),
            ..*reading
        });
    }
    // A total order on readings, so the result is independent of the input
    // order (`MR-7`); exact duplicates are then adjacent and collapse.
    kept.sort_by(|a, b| {
        a.observed_at_ms
            .cmp(&b.observed_at_ms)
            .then(a.used_percent.total_cmp(&b.used_percent))
            .then(a.limited.cmp(&b.limited))
            .then(a.reset_at_ms.cmp(&b.reset_at_ms))
    });
    kept.dedup();
    let Some(newest) = kept.last().copied() else {
        return Err(UnavailableReason::NoReading);
    };
    let window: Vec<WindowReading> = kept
        .into_iter()
        .filter(|r| same_window(r.reset_at_ms, newest.reset_at_ms))
        .collect();

    // The monotone maximum, restarted after each confirmed credit.
    let mut start = 0;
    let mut max_index = latest_maximum(&window, start);
    while now_ms.saturating_sub(window[max_index].observed_at_ms) > CREDIT_MAX_AGE_MS {
        let max_used = window[max_index].used_percent;
        let credit = (max_index + 1..window.len()).find(|&j| {
            window[j].used_percent < max_used
                && window[j + 1..].iter().any(|later| {
                    later.used_percent < max_used
                        && later.observed_at_ms.saturating_sub(window[j].observed_at_ms)
                            >= CREDIT_CONFIRM_GAP_MS
                })
        });
        let Some(j) = credit else {
            break;
        };
        notes.push(HygieneNote::WindowCredit {
            replaced_percent: max_used,
            by_percent: window[j].used_percent,
        });
        // Every reading from `j` on is below the old maximum, and `j` is after
        // it, so `start` strictly grows and the loop ends.
        start = j;
        max_index = latest_maximum(&window, start);
    }
    let mut used_percent = window[max_index].used_percent;
    let mut source_observed_at_ms = window[max_index].observed_at_ms;

    // A contradiction that touches the readings in use: the larger share wins.
    for i in 0..window.len() {
        for j in i + 1..window.len() {
            if window[j].observed_at_ms.saturating_sub(window[i].observed_at_ms)
                > CONTRADICTION_GAP_MS
            {
                break;
            }
            let (a, b) = (window[i], window[j]);
            if (a.used_percent - b.used_percent).abs() <= CONTRADICTION_POINTS
                || (i < start && j < start)
            {
                continue;
            }
            let (larger, smaller) = if a.used_percent >= b.used_percent {
                (a, b)
            } else {
                (b, a)
            };
            notes.push(HygieneNote::TelemetryContradiction {
                larger_percent: larger.used_percent,
                smaller_percent: smaller.used_percent,
            });
            if larger.used_percent > used_percent {
                used_percent = larger.used_percent;
                source_observed_at_ms = larger.observed_at_ms;
            }
        }
    }

    let limited = window.iter().any(|r| {
        r.limited
            && match r.reset_at_ms {
                Some(reset_at) => reset_at > now_ms,
                None => true,
            }
    });
    if limited {
        used_percent = 100.0;
    }
    Ok(EffectiveReading {
        used_percent,
        limited,
        reset_at_ms: newest.reset_at_ms,
        newest_observed_at_ms: newest.observed_at_ms,
        source_observed_at_ms,
    })
}

/// The state of a window whose effective reset instant is `reset_at_ms`
/// (`#mas-admission` § Window state). `reset_at <= now` is closed, so at the
/// reset instant itself the new-window branch applies (`SC-WM-01`).
pub fn window_state(rule: ResetRule, reset_at_ms: Option<i64>, now_ms: i64) -> WindowState {
    match (rule, reset_at_ms) {
        (ResetRule::Rolling, _) => WindowState::Rolling,
        (ResetRule::Fixed, None) => WindowState::NoneOpen,
        (ResetRule::Fixed, Some(reset_at)) if reset_at > now_ms => WindowState::Open,
        (ResetRule::Fixed, Some(_)) => WindowState::Closed,
    }
}

/// `T` and `R_eff` of one window at `now` (`#mas-admission` § Window state),
/// for a window of `capacity` whose readings reduce to `reading`, with
/// `live_burn_per_hour` the live burn plus the background drain
/// (`sum b_i + delta`):
///
/// - open: `T = t_r - now` and
///   `R_eff = max(0, r C-hat - (sum b_i + delta) min(alpha, alpha_max))`, the
///   observed remainder less what the live sessions are assumed to have spent
///   since the reading;
/// - rolling: `T = W` and the same `R_eff`, ignoring any return of capacity;
/// - closed: `T = W - (now - t_first)` once a request opened the new window
///   (else `W`), and `R_eff = C-hat` less the units served since `t_r`; the old
///   reading's share is not read;
/// - none open (a fixed window whose reading has no reset instant): `T` as
///   for closed, and `R_eff` the smaller of the new-window remainder and the
///   observed one, which for the idle reading the case describes is the
///   former.
///
/// `alpha` is measured from the reading the used share came from, never
/// negative, and capped at `telemetry-max-age`.
pub fn window_budget(
    window: &GateWindow,
    capacity: f64,
    reading: &EffectiveReading,
    live_burn_per_hour: f64,
    now_ms: i64,
    cfg: &AdmissionConfig,
) -> WindowBudget {
    let state = window_state(window.reset_rule, reading.reset_at_ms, now_ms);
    let observed = || {
        let unused = 1.0 - reading.used_percent / 100.0;
        let age_ms = now_ms
            .saturating_sub(reading.source_observed_at_ms)
            .clamp(0, cfg.telemetry_max_age_ms.max(0));
        let since_reading = nonnegative_product(live_burn_per_hour, ms_to_hours(age_ms));
        clamp_nonnegative(unused * capacity - since_reading)
    };
    let fresh = || clamp_nonnegative(capacity - window.served_since_reset);
    let (time_left_ms, r_eff) = match state {
        WindowState::Open => {
            let reset_at = reading.reset_at_ms.unwrap_or(now_ms);
            (reset_at.saturating_sub(now_ms), observed())
        }
        WindowState::Rolling => (window.length_ms, observed()),
        WindowState::Closed => (
            new_window_time_left(window, reading.reset_at_ms, now_ms),
            fresh(),
        ),
        WindowState::NoneOpen => (
            new_window_time_left(window, None, now_ms),
            fresh().min(observed()),
        ),
    };
    WindowBudget {
        kind: window.kind,
        state,
        time_left_ms: time_left_ms.max(1),
        r_eff,
    }
}

/// The admission gate for one candidate on one account (`MAS-INV1` stage
/// 2): the five-hour (binding-window) gate, or the weekly gate when
/// [`gating_window`] says the weekly window gates the account. `state` is the account's closed-state row as
/// stored; the returned [`AdmissionDecision::next_state`] replaces it.
///
/// A denial on an account with at least one live session closes it; a denial
/// on an idle account never does, so a request nothing could admit cannot
/// lock itself out. An admission opens the account. An unavailable gate
/// leaves the row as the release rules leave it.
pub fn admit(
    input: &AccountGateInput,
    candidate: &SessionForecast,
    state: Option<&GateStateRow>,
    now_ms: i64,
    cfg: &AdmissionConfig,
) -> AdmissionDecision {
    let effective = effective_gate_state(state, input.live.len(), now_ms);
    if gating_window(input) == GatingWindow::Weekly {
        return admit_weekly(input, candidate, effective, now_ms, cfg);
    }
    let threshold = admission_threshold(effective.as_ref(), cfg);
    let mut notes = Vec::new();
    let prepared = match prepare(input, candidate, now_ms, cfg, &mut notes) {
        Ok(prepared) => prepared,
        Err(why) => {
            return AdmissionDecision {
                outcome: AdmissionOutcome::Unavailable { why },
                threshold,
                binding: None,
                next_state: effective,
                notes,
                window: GatingWindow::FiveHour,
                five_hour_limit: input.five_hour_limit,
                headroom: None,
                weekly: None,
            };
        }
    };
    let evaluation = prepared.evaluate(0, threshold, cfg.margin);
    let binding = prepared.windows.get(evaluation.binding).map(|w| w.budget);
    let headroom = Some(GateHeadroom {
        budget: evaluation.budget,
        projected: evaluation.demand,
    });
    let (outcome, next_state) = if evaluation.admitted {
        (
            AdmissionOutcome::Admitted {
                load: evaluation.load,
            },
            None,
        )
    } else {
        let closed = (!input.live.is_empty()).then(|| GateStateRow {
            closed_since_ms: effective.map_or(now_ms, |row| row.closed_since_ms),
            last_denial_ms: now_ms,
            window_reset_at_ms: binding.and_then(|b| match b.state {
                WindowState::Rolling => None,
                _ => Some(now_ms.saturating_add(b.time_left_ms)),
            }),
        });
        (
            AdmissionOutcome::Denied {
                load: evaluation.load,
            },
            closed,
        )
    };
    AdmissionDecision {
        outcome,
        threshold,
        binding,
        next_state,
        notes,
        window: GatingWindow::FiveHour,
        five_hour_limit: input.five_hour_limit,
        headroom,
        weekly: None,
    }
}

/// The weekly gate (`#mas-weekly-admission` § The rule, `MAS-AREQ9`): admit
/// iff `C-hat_w * rf - R(T_r) >= sum_live b_i min(d_i, T_r) + b_c min(d_c,
/// T_r)`, with the relative tolerance of [`ADMISSION_RELATIVE_TOLERANCE`] in
/// favour of admission and a budget that must be positive. The weekly gate
/// has no hysteresis: it neither reads nor writes the closed-state row,
/// which belongs to the 5-hour gate and is passed through as the release
/// rules leave it.
fn admit_weekly(
    input: &AccountGateInput,
    candidate: &SessionForecast,
    effective: Option<GateStateRow>,
    now_ms: i64,
    cfg: &AdmissionConfig,
) -> AdmissionDecision {
    let mut notes = Vec::new();
    let unavailable = |why, notes| AdmissionDecision {
        outcome: AdmissionOutcome::Unavailable { why },
        threshold: 1.0,
        binding: None,
        next_state: effective,
        notes,
        window: GatingWindow::Weekly,
        five_hour_limit: input.five_hour_limit,
        headroom: None,
        weekly: None,
    };
    let prepared = match prepare_weekly(input, candidate, now_ms, cfg, &mut notes) {
        Ok(prepared) => prepared,
        Err(why) => return unavailable(why, notes),
    };
    let evaluation = prepared.evaluate(0, &cfg.weekly);
    let outcome = if evaluation.admitted {
        AdmissionOutcome::Admitted {
            load: evaluation.load,
        }
    } else {
        AdmissionOutcome::Denied {
            load: evaluation.load,
        }
    };
    AdmissionDecision {
        outcome,
        threshold: 1.0,
        binding: Some(prepared.budget),
        next_state: effective,
        notes,
        window: GatingWindow::Weekly,
        five_hour_limit: input.five_hour_limit,
        headroom: Some(GateHeadroom {
            budget: evaluation.terms.remaining - evaluation.terms.reserve,
            projected: evaluation.terms.projected,
        }),
        weekly: Some(evaluation.terms),
    }
}

/// `Delta*` of `#mas-admission` § When no account passes, in hours: with
/// `B = sum b_i + delta`, the load falls to `theta` after
/// `((B + b_c) T - theta (1 - mu) R_eff) / (b_c + (1 - theta (1 - mu)) B)`,
/// clamped to `[0, T]` (the window's reset is the upper bound). `theta = 1`
/// gives the denominator `b_c + mu B`.
pub fn closed_form_eta_hours(
    live_burn_per_hour: f64,
    candidate_burn_per_hour: f64,
    time_left_hours: f64,
    r_eff: f64,
    threshold: f64,
    margin: f64,
) -> f64 {
    let kept = threshold * (1.0 - margin);
    let numerator = (live_burn_per_hour + candidate_burn_per_hour) * time_left_hours - kept * r_eff;
    let denominator = candidate_burn_per_hour + (1.0 - kept) * live_burn_per_hour;
    let raw = if numerator <= 0.0 {
        0.0
    } else if denominator > 0.0 {
        numerator / denominator
    } else {
        time_left_hours
    };
    if raw.is_nan() {
        time_left_hours
    } else {
        raw.clamp(0.0, time_left_hours.max(0.0))
    }
}

/// The eta of a candidate [`admit`] denies (`None` when it is admitted or the
/// gate is unavailable). The closed form ignores the totals that cap a
/// session's projection, so it is checked by re-evaluating the gate minute by
/// minute, the live sessions keeping their burn until their totals and
/// nothing else admitted, at the account's current threshold; the
/// re-evaluation wins when the two differ by more than the step
/// (`SEL-T-109`). With no admitting minute in the search horizon (the longest
/// time left of a gated window, at most 24 hours) the eta is that horizon.
pub fn admission_eta(
    input: &AccountGateInput,
    candidate: &SessionForecast,
    state: Option<&GateStateRow>,
    now_ms: i64,
    cfg: &AdmissionConfig,
) -> Option<AdmissionEta> {
    if gating_window(input) == GatingWindow::Weekly {
        return weekly_admission_eta(input, candidate, now_ms, cfg);
    }
    let effective = effective_gate_state(state, input.live.len(), now_ms);
    let threshold = admission_threshold(effective.as_ref(), cfg);
    let mut notes = Vec::new();
    let prepared = prepare(input, candidate, now_ms, cfg, &mut notes).ok()?;
    let now_evaluation = prepared.evaluate(0, threshold, cfg.margin);
    if now_evaluation.admitted {
        return None;
    }
    let binding = prepared.windows.get(now_evaluation.binding)?.budget;
    let live_burn = prepared.live_burn_with_drain();
    let closed_form_hours = closed_form_eta_hours(
        live_burn,
        prepared.candidate.burn,
        ms_to_hours(binding.time_left_ms),
        binding.r_eff,
        threshold,
        cfg.margin,
    );
    let closed_form_ms = hours_to_ms_ceil(closed_form_hours).min(binding.time_left_ms);

    let horizon_ms = prepared
        .windows
        .iter()
        .map(|w| w.budget.time_left_ms)
        .max()
        .unwrap_or(0)
        .clamp(0, MAX_BINDING_WINDOW_MS);
    let steps = horizon_ms.saturating_add(ETA_STEP_MS - 1) / ETA_STEP_MS;
    let first_admitting_minute_ms = (1..=steps)
        .map(|k| k.saturating_mul(ETA_STEP_MS))
        .find(|&offset| prepared.evaluate(offset, threshold, cfg.margin).admitted);

    let eta_ms = match first_admitting_minute_ms {
        Some(minute) if closed_form_ms > minute - ETA_STEP_MS && closed_form_ms <= minute => {
            closed_form_ms
        }
        Some(minute) => minute,
        None => horizon_ms,
    };
    Some(AdmissionEta {
        eta_ms,
        closed_form_hours,
        first_admitting_minute_ms,
    })
}

// ---------------------------------------------------------------------------
// Internals
// ---------------------------------------------------------------------------

/// A session's projection inputs: its burn and what is left of its total.
#[derive(Debug, Clone, Copy)]
struct SpendTerm {
    burn: f64,
    remaining: Option<f64>,
}

impl SpendTerm {
    /// What the session spends over the next `offset_ms`, if it keeps its
    /// burn until its total.
    fn spent_over(&self, offset_ms: i64) -> f64 {
        projected_spend(self.burn, self.remaining, offset_ms)
    }

    /// Its projection over `time_left_ms` once it has spent `spent` more.
    fn projected_after(&self, spent: f64, time_left_ms: i64) -> f64 {
        projected_spend(self.burn, self.remaining.map(|r| r - spent), time_left_ms)
    }
}

/// One gated window, its budget at `now` and the candidate clamp.
#[derive(Debug, Clone, Copy)]
struct PreparedWindow {
    budget: WindowBudget,
    /// `(1 - mu) C-hat`: a candidate larger than an idle window could admit
    /// is tested at this size, so it waits for an idle account instead of
    /// blocking the queue (`#mas-admission`, `SEL-T-122`).
    candidate_clamp: f64,
}

/// The validated inputs of one gate evaluation.
#[derive(Debug, Clone)]
struct PreparedGate {
    windows: Vec<PreparedWindow>,
    live: Vec<SpendTerm>,
    drain: f64,
    candidate: SpendTerm,
}

/// The gate's verdict at one instant.
#[derive(Debug, Clone, Copy)]
struct Evaluation {
    admitted: bool,
    load: f64,
    binding: usize,
    /// The binding window's demand and budget `(1 - mu) R_eff`.
    demand: f64,
    budget: f64,
}

impl PreparedGate {
    fn live_burn_with_drain(&self) -> f64 {
        self.live.iter().map(|s| s.burn).sum::<f64>() + self.drain
    }

    /// The gate `offset_ms` after now, the live sessions having kept their
    /// burn until their totals and nothing else admitted. At offset 0 this is
    /// the gate itself. A window whose reset falls inside the offset passes:
    /// the reset is the upper bound of every wait.
    fn evaluate(&self, offset_ms: i64, threshold: f64, margin: f64) -> Evaluation {
        let bound = threshold * (1.0 + ADMISSION_RELATIVE_TOLERANCE);
        let mut verdict = Evaluation {
            admitted: true,
            load: f64::NEG_INFINITY,
            binding: 0,
            demand: 0.0,
            budget: 0.0,
        };
        for (index, window) in self.windows.iter().enumerate() {
            let budget = window.budget;
            let time_left_ms = match budget.state {
                WindowState::Rolling => budget.time_left_ms,
                _ => budget.time_left_ms.saturating_sub(offset_ms),
            };
            let (load, demand, allowed) = if time_left_ms <= 0 {
                (0.0, 0.0, 0.0)
            } else {
                let mut spent_since = self.drain_over(offset_ms);
                let mut demand = nonnegative_product(self.drain, ms_to_hours(time_left_ms));
                for session in &self.live {
                    let spent = session.spent_over(offset_ms);
                    spent_since += spent;
                    demand += session.projected_after(spent, time_left_ms);
                }
                demand +=
                    self.candidate.projected_after(0.0, time_left_ms).min(window.candidate_clamp);
                let r_eff = clamp_nonnegative(budget.r_eff - spent_since);
                (
                    gate_load(demand, r_eff, margin),
                    demand,
                    (1.0 - margin) * r_eff,
                )
            };
            if load > verdict.load {
                verdict.load = load;
                verdict.binding = index;
                verdict.demand = demand;
                verdict.budget = allowed;
            }
            // `load` is never NaN, so a failed comparison is a real excess.
            if load > bound {
                verdict.admitted = false;
            }
        }
        verdict
    }

    fn drain_over(&self, offset_ms: i64) -> f64 {
        nonnegative_product(self.drain, ms_to_hours(offset_ms))
    }
}

/// `L = demand / ((1 - mu) R_eff)`; `+inf` when `R_eff` is 0 (a division by
/// a zero capacity denies), and never NaN.
fn gate_load(demand: f64, r_eff: f64, margin: f64) -> f64 {
    if r_eff <= 0.0 {
        return f64::INFINITY;
    }
    let load = demand / ((1.0 - margin) * r_eff);
    if load.is_nan() { f64::INFINITY } else { load }
}

/// One session's term in the weekly rule: its burn `b` and its expected
/// remaining duration `d`.
#[derive(Debug, Clone, Copy)]
struct WeeklyTerm {
    burn: f64,
    duration_ms: i64,
}

impl WeeklyTerm {
    /// `b min(d, T_r)`: the consumption counted up to the earlier of the
    /// session's end and the reset; after the reset the session sees a fresh
    /// window, so nothing past it is counted.
    fn counted(&self, time_left_ms: i64) -> f64 {
        nonnegative_product(
            self.burn,
            ms_to_hours(self.duration_ms.min(time_left_ms).max(0)),
        )
    }
}

/// The validated inputs of one weekly-gate evaluation.
#[derive(Debug, Clone)]
struct PreparedWeekly {
    /// `T_r` and `C-hat_w * rf` of the weekly window at `now`.
    budget: WindowBudget,
    capacity: f64,
    live: Vec<WeeklyTerm>,
    candidate: WeeklyTerm,
}

/// The weekly gate's verdict at one instant.
#[derive(Debug, Clone, Copy)]
struct WeeklyEvaluation {
    admitted: bool,
    load: f64,
    terms: WeeklyBudget,
}

impl PreparedWeekly {
    /// The weekly rule `offset_ms` after now, the live sessions having kept
    /// their burn until their expected end and nothing else admitted. At
    /// offset 0 this is the gate itself. Once the reset falls inside the
    /// offset the candidate passes: the reset bounds every wait.
    fn evaluate(&self, offset_ms: i64, cfg: &WeeklyAdmissionConfig) -> WeeklyEvaluation {
        let time_left_ms = match self.budget.state {
            WindowState::Rolling => self.budget.time_left_ms,
            _ => self.budget.time_left_ms.saturating_sub(offset_ms),
        };
        // The live sessions after `offset_ms`: what they spent meanwhile, and
        // what is left of each one's expected duration.
        let mut spent = 0.0;
        let mut live_burn = 0.0;
        let mut projected = 0.0;
        for session in &self.live {
            let ran_ms = session.duration_ms.min(offset_ms).max(0);
            spent += nonnegative_product(session.burn, ms_to_hours(ran_ms));
            let left = WeeklyTerm {
                duration_ms: session.duration_ms - ran_ms,
                ..*session
            };
            if left.duration_ms > 0 {
                live_burn += left.burn;
            }
            projected += left.counted(time_left_ms);
        }
        projected += self.candidate.counted(time_left_ms);
        let remaining = clamp_nonnegative(self.budget.r_eff - spent);
        let reserve = cfg.reserve(self.capacity, live_burn, time_left_ms);
        let terms = WeeklyBudget {
            capacity: self.capacity,
            remaining,
            time_left_ms: time_left_ms.max(0),
            reserve,
            projected,
        };
        if time_left_ms <= 0 {
            return WeeklyEvaluation {
                admitted: true,
                load: 0.0,
                terms,
            };
        }
        let budget = remaining - reserve;
        let load = if budget > 0.0 {
            let load = projected / budget;
            if load.is_nan() { f64::INFINITY } else { load }
        } else {
            f64::INFINITY
        };
        WeeklyEvaluation {
            // `load` is never NaN, so a failed comparison is a real excess.
            admitted: load <= 1.0 + ADMISSION_RELATIVE_TOLERANCE,
            load,
            terms,
        }
    }
}

/// Validate the weekly gate's inputs and read the weekly window at `now`
/// (`#mas-weekly-admission`). The gate is unavailable, and the shipped cap
/// applies (`MAS-INV4`, `OD-40`, `MUT-111`), when a setting is out of range,
/// a quantity is unusable, the account has no weekly window or no reading of
/// it, the window has no capacity, its newest reading is older than
/// `telemetry-max-age` (`OD-41`), or the candidate has no estimator level.
fn prepare_weekly(
    input: &AccountGateInput,
    candidate: &SessionForecast,
    now_ms: i64,
    cfg: &AdmissionConfig,
    notes: &mut Vec<HygieneNote>,
) -> Result<PreparedWeekly, UnavailableReason> {
    if !cfg.is_valid() || !cfg.weekly.is_valid() {
        return Err(UnavailableReason::InvalidConfig);
    }
    let default_ms = cfg.weekly.default_session_duration_ms;
    let duration = |d: Option<i64>| match d {
        None => Ok(default_ms),
        Some(ms) if ms >= 0 => Ok(ms),
        Some(_) => Err(UnavailableReason::UnusableInput),
    };
    let mut live = Vec::with_capacity(input.live.len());
    for session in &input.live {
        if !is_quantity(session.burn_per_hour) {
            return Err(UnavailableReason::UnusableInput);
        }
        live.push(WeeklyTerm {
            burn: session.burn_per_hour,
            duration_ms: duration(session.remaining_ms)?,
        });
    }
    if !is_quantity(candidate.burn_p90) {
        return Err(UnavailableReason::UnusableInput);
    }
    let candidate_term = WeeklyTerm {
        burn: candidate.burn_p90,
        duration_ms: duration(candidate.duration_ms)?,
    };
    let window = input
        .windows
        .iter()
        .find(|w| w.kind == WindowKind::Weekly)
        .or_else(|| input.windows.iter().find(|w| w.length_ms > MAX_BINDING_WINDOW_MS))
        .ok_or(UnavailableReason::NoReading)?;
    if window.length_ms <= 0 || !is_quantity(window.served_since_reset) {
        return Err(UnavailableReason::UnusableInput);
    }
    let capacity = match window.capacity {
        None => return Err(UnavailableReason::NoCapacity),
        Some(c) if is_quantity(c) => c,
        Some(_) => return Err(UnavailableReason::UnusableInput),
    };
    let reading = effective_reading(&window.readings, now_ms, notes)?;
    let age_ms = now_ms.saturating_sub(reading.newest_observed_at_ms).max(0);
    if age_ms > cfg.telemetry_max_age_ms {
        return Err(UnavailableReason::StaleReading { age_ms });
    }
    if candidate.level.is_none() {
        return Err(UnavailableReason::NoEstimate);
    }
    // The rule reads the observed remainder `C-hat_w * rf` itself: no live
    // burn is subtracted for the reading's age, which `telemetry-max-age`
    // bounds and which is small against a weekly window.
    let budget = window_budget(window, capacity, &reading, 0.0, now_ms, cfg);
    Ok(PreparedWeekly {
        budget,
        capacity,
        live,
        candidate: candidate_term,
    })
}

/// The eta of a candidate the weekly gate denies (`None` when it admits or
/// is unavailable): the first minute at which the weekly rule admits if the
/// live sessions keep their burn until their expected end and nothing else
/// is admitted, the reset being the upper bound. The rule has no closed form
/// once sessions end at different times, so `closed_form_hours` reports the
/// same re-evaluated eta in hours.
fn weekly_admission_eta(
    input: &AccountGateInput,
    candidate: &SessionForecast,
    now_ms: i64,
    cfg: &AdmissionConfig,
) -> Option<AdmissionEta> {
    let mut notes = Vec::new();
    let prepared = prepare_weekly(input, candidate, now_ms, cfg, &mut notes).ok()?;
    if prepared.evaluate(0, &cfg.weekly).admitted {
        return None;
    }
    let horizon_ms = prepared.budget.time_left_ms.max(ETA_STEP_MS);
    let steps = horizon_ms.saturating_add(ETA_STEP_MS - 1) / ETA_STEP_MS;
    let first_admitting_minute_ms = (1..=steps)
        .map(|k| k.saturating_mul(ETA_STEP_MS))
        .find(|&offset| prepared.evaluate(offset, &cfg.weekly).admitted);
    let eta_ms = first_admitting_minute_ms.unwrap_or(horizon_ms);
    Some(AdmissionEta {
        eta_ms,
        closed_form_hours: ms_to_hours(eta_ms),
        first_admitting_minute_ms,
    })
}

/// Validate the inputs and compute every gated window's budget at `now`.
fn prepare(
    input: &AccountGateInput,
    candidate: &SessionForecast,
    now_ms: i64,
    cfg: &AdmissionConfig,
    notes: &mut Vec<HygieneNote>,
) -> Result<PreparedGate, UnavailableReason> {
    if !cfg.is_valid() {
        return Err(UnavailableReason::InvalidConfig);
    }
    let drain = match input.background_drain_per_hour {
        None => 0.0,
        Some(d) if is_quantity(d) => d,
        Some(_) => return Err(UnavailableReason::UnusableInput),
    };
    let mut live = Vec::with_capacity(input.live.len());
    for session in &input.live {
        if !is_quantity(session.burn_per_hour)
            || !is_quantity(session.spent)
            || !is_optional_quantity(session.total)
        {
            return Err(UnavailableReason::UnusableInput);
        }
        live.push(SpendTerm {
            burn: session.burn_per_hour,
            remaining: session.total.map(|t| clamp_nonnegative(t - session.spent)),
        });
    }
    if !is_quantity(candidate.burn_p90) || !is_optional_quantity(candidate.total_p90) {
        return Err(UnavailableReason::UnusableInput);
    }
    let candidate_term = SpendTerm {
        burn: candidate.burn_p90,
        remaining: candidate.total_p90,
    };
    let live_burn = live.iter().map(|s| s.burn).sum::<f64>() + drain;

    let mut windows = Vec::new();
    for window in input.windows.iter().filter(|w| w.length_ms <= MAX_BINDING_WINDOW_MS) {
        if window.length_ms <= 0 || !is_quantity(window.served_since_reset) {
            return Err(UnavailableReason::UnusableInput);
        }
        let capacity = match window.capacity {
            None => return Err(UnavailableReason::NoCapacity),
            Some(c) if is_quantity(c) => c,
            Some(_) => return Err(UnavailableReason::UnusableInput),
        };
        let reading = effective_reading(&window.readings, now_ms, notes)?;
        let age_ms = now_ms.saturating_sub(reading.newest_observed_at_ms).max(0);
        if age_ms > cfg.telemetry_max_age_ms {
            return Err(UnavailableReason::StaleReading { age_ms });
        }
        windows.push(PreparedWindow {
            budget: window_budget(window, capacity, &reading, live_burn, now_ms, cfg),
            candidate_clamp: (1.0 - cfg.margin) * capacity,
        });
    }
    if windows.is_empty() {
        // An account reaches the 5-hour gate with no window of 24 hours or
        // less only when its 5-hour limit is `present` (its binding window
        // exists and is unread, `MUT-118`) or it is `unknown` with no reading
        // of any window ([`gating_window`]): the shipped cap.
        return Err(UnavailableReason::NoReading);
    }
    if candidate.level.is_none() {
        return Err(UnavailableReason::NoEstimate);
    }
    Ok(PreparedGate {
        windows,
        live,
        drain,
        candidate: candidate_term,
    })
}

/// `T` of the new window a closed (or not yet opened) one gives way to: it
/// opened at `t_first` when a request was served after the reset, else it
/// opens with the next request and `T = W`. A `t_first` a whole window ago
/// means that window has closed too, so the next one is again `W`.
fn new_window_time_left(window: &GateWindow, reset_at_ms: Option<i64>, now_ms: i64) -> i64 {
    let opened = window.first_request_after_reset_ms.filter(|&first| {
        first <= now_ms
            && match reset_at_ms {
                Some(reset_at) => first >= reset_at,
                None => true,
            }
    });
    match opened {
        Some(first) => {
            let elapsed = now_ms.saturating_sub(first);
            if elapsed < window.length_ms {
                window.length_ms - elapsed
            } else {
                window.length_ms
            }
        }
        None => window.length_ms,
    }
}

/// The index of the largest used share in `window[start..]`, the latest one
/// among equals. `window` is non-empty and `start` is in range.
fn latest_maximum(window: &[WindowReading], start: usize) -> usize {
    let mut best = start;
    for (offset, reading) in window.iter().enumerate().skip(start) {
        if reading.used_percent >= window[best].used_percent {
            best = offset;
        }
    }
    best
}

fn same_window(a: Option<i64>, b: Option<i64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.abs_diff(b) <= SAME_WINDOW_RESET_MS.unsigned_abs(),
        _ => false,
    }
}

/// A usable quantity: finite and not negative (`-0.0` is 0).
fn is_quantity(x: f64) -> bool {
    x.is_finite() && x >= 0.0
}

/// [`is_quantity`] for an optional total (`None`: unbounded, usable).
fn is_optional_quantity(x: Option<f64>) -> bool {
    match x {
        Some(x) => is_quantity(x),
        None => true,
    }
}

/// `a * b` for non-negative factors, 0 when either is 0 (so `inf * 0` is not
/// NaN); an overflow saturates to `+inf`, which denies.
fn nonnegative_product(a: f64, b: f64) -> f64 {
    if a == 0.0 || b == 0.0 { 0.0 } else { a * b }
}

/// `max(0, x)`, with NaN read as 0 (no capacity), which denies.
fn clamp_nonnegative(x: f64) -> f64 {
    if x > 0.0 { x } else { 0.0 }
}

fn ms_to_hours(ms: i64) -> f64 {
    ms as f64 / HOUR_MS as f64
}

fn hours_to_ms_ceil(hours: f64) -> i64 {
    let ms = (hours * HOUR_MS as f64).ceil();
    if ms.is_nan() {
        0
    } else {
        // `as` saturates a float outside the range of i64.
        ms as i64
    }
}

#[cfg(test)]
mod tests {
    //! Tests of the admission gate: the `SEL-T-101`..`SEL-T-109` and
    //! `SEL-T-120`..`SEL-T-123` items of `specs/Account-Selection-Test-Strategy.md`
    //! that cover the gate as a library, over the worked scenarios W1..W5, W9,
    //! W16, W17 and W20 of that document and the worked examples of
    //! `specs/Credentials-Management.md` § Five-hour admission.
    //!
    //! No test double is used: every test calls the real pure functions with
    //! explicit inputs and an explicit clock. The W16 burst loop picks the
    //! admitted account with the lowest load as the stand-in for the stage-4
    //! ranking that the selection library supplies; it is the test's driver,
    //! not a replacement for any code under test. The property tests draw
    //! their states from a seeded SplitMix64 generator (the seed is the
    //! proptest input, so a failure prints it and replays it), and the
    //! soundness oracle recomputes the spec's formulas independently of the
    //! implementation.

    use super::*;
    use proptest::prelude::*;

    const C5: f64 = 100_000.0;
    const NOW: i64 = 1_800_000_000_000;
    const MIN: i64 = MINUTE_MS;
    const HOUR: i64 = HOUR_MS;

    fn cfg() -> AdmissionConfig {
        AdmissionConfig::default()
    }

    fn reading(used_percent: f64, observed_at_ms: i64, reset_at_ms: Option<i64>) -> WindowReading {
        WindowReading {
            observed_at_ms,
            used_percent,
            limited: false,
            reset_at_ms,
        }
    }

    fn five_hour(readings: Vec<WindowReading>) -> GateWindow {
        GateWindow {
            kind: WindowKind::Rolling5h,
            length_ms: FIVE_HOUR_WINDOW_MS,
            reset_rule: ResetRule::Fixed,
            capacity: Some(C5),
            readings,
            first_request_after_reset_ms: None,
            served_since_reset: 0.0,
        }
    }

    /// An open 5-hour window, `used` % used, resetting `left_ms` from now,
    /// read `age_ms` ago.
    fn open_window(used: f64, left_ms: i64, age_ms: i64) -> GateWindow {
        five_hour(vec![reading(used, NOW - age_ms, Some(NOW + left_ms))])
    }

    /// A fresh window: an idle reading taken now, nothing used, none open.
    fn fresh_window() -> GateWindow {
        five_hour(vec![reading(0.0, NOW, None)])
    }

    fn live(burn: f64) -> LiveSession {
        LiveSession {
            burn_per_hour: burn,
            spent: 0.0,
            total: None,
            remaining_ms: None,
        }
    }

    fn live_with_left(burn: f64, left: f64) -> LiveSession {
        LiveSession {
            burn_per_hour: burn,
            spent: 0.0,
            total: Some(left),
            remaining_ms: None,
        }
    }

    fn forecast(burn: f64, total: Option<f64>) -> SessionForecast {
        SessionForecast {
            burn_p50: burn,
            burn_p90: burn,
            total_p50: total,
            total_p90: total,
            level: Some(EstimatorLevel::Model),
            duration_ms: None,
        }
    }

    fn account(window: GateWindow, live: Vec<LiveSession>) -> AccountGateInput {
        AccountGateInput {
            windows: vec![window],
            live,
            background_drain_per_hour: None,
            five_hour_limit: FiveHourLimitState::Unknown,
        }
    }

    fn decide(input: &AccountGateInput, candidate: &SessionForecast) -> AdmissionDecision {
        admit(input, candidate, None, NOW, &cfg())
    }

    fn assert_close(actual: f64, expected: f64, what: &str) {
        let scale = expected.abs().max(1.0);
        assert!(
            (actual - expected).abs() <= 1e-9 * scale,
            "{what}: {actual} != {expected}"
        );
    }

    /// The value rounded to `digits` decimals, for "to the digit" checks of
    /// the worked scenarios.
    fn rounded(x: f64, digits: i32) -> f64 {
        let k = 10f64.powi(digits);
        (x * k).round() / k
    }

    fn admitted_load(decision: &AdmissionDecision, what: &str) -> f64 {
        match decision.outcome {
            AdmissionOutcome::Admitted { load } => load,
            other => panic!("{what}: expected Admitted, got {other:?}"),
        }
    }

    fn denied_load(decision: &AdmissionDecision, what: &str) -> f64 {
        match decision.outcome {
            AdmissionOutcome::Denied { load } => load,
            other => panic!("{what}: expected Denied, got {other:?}"),
        }
    }

    fn unavailable(decision: &AdmissionDecision) -> Option<UnavailableReason> {
        match decision.outcome {
            AdmissionOutcome::Unavailable { why } => Some(why),
            _ => None,
        }
    }

    // ----- Worked scenarios -----------------------------------------------

    /// W1 (worked example 1): room for more, then a denial with its eta, then
    /// the same capacity with 3 h left.
    fn check_w1() {
        let mut input = account(
            open_window(40.0, HOUR, 0),
            vec![live(12_000.0), live(9_000.0)],
        );
        let first = forecast(20_000.0, None);
        let decision = decide(&input, &first);
        let load = admitted_load(&decision, "W1 first candidate");
        assert_close(load, 41_000.0 / 51_000.0, "W1 first load");
        assert_eq!(rounded(load, 4), 0.8039);
        let binding = decision.binding.expect("W1 binding window");
        assert_eq!(binding.state, WindowState::Open);
        assert_eq!(binding.time_left_ms, HOUR);
        assert_close(binding.r_eff, 60_000.0, "W1 R_eff");
        assert_eq!(decision.next_state, None);

        join_live_set(&mut input, &first);
        let second = forecast(12_000.0, None);
        let decision = decide(&input, &second);
        let load = denied_load(&decision, "W1 second candidate");
        assert_close(load, 53_000.0 / 51_000.0, "W1 second load");
        assert_eq!(rounded(load, 4), 1.0392);
        let eta = admission_eta(&input, &second, None, NOW, &cfg()).expect("W1 eta");
        assert_close(eta.closed_form_hours, 2_000.0 / 18_150.0, "W1 Delta*");
        assert_eq!(rounded(eta.closed_form_hours, 4), 0.1102);
        assert_eq!(rounded(eta.eta_ms as f64 / MIN as f64, 1), 6.6);
        assert_eq!(eta.first_admitting_minute_ms, Some(7 * MIN));
        assert_eq!(eta.eta_ms, hours_to_ms_ceil(2_000.0 / 18_150.0));

        // Same capacity with 3 h left: budget 51 000 over 3 h is 17 000 u/h,
        // below the live 21 000: every candidate is denied.
        let slow = account(
            open_window(40.0, 3 * HOUR, 0),
            vec![live(12_000.0), live(9_000.0)],
        );
        for burn in [0.0, 1.0, 12_000.0, 20_000.0] {
            denied_load(&decide(&slow, &forecast(burn, None)), "W1 with 3 h left");
        }
    }

    /// W2 (worked example 3): the total caps the projection.
    fn check_w2() {
        let input = account(
            open_window(10.0, 4 * HOUR, 0),
            vec![live_with_left(10_000.0, 25_000.0)],
        );
        let load = admitted_load(
            &decide(&input, &forecast(20_000.0, Some(30_000.0))),
            "W2 with totals",
        );
        assert_close(load, 55_000.0 / 76_500.0, "W2 load");
        assert_eq!(rounded(load, 4), 0.7190);
        let uncapped = account(open_window(10.0, 4 * HOUR, 0), vec![live(10_000.0)]);
        let load = denied_load(
            &decide(&uncapped, &forecast(20_000.0, None)),
            "W2 without totals",
        );
        assert_close(load, 120_000.0 / 76_500.0, "W2 uncapped load");
        assert_eq!(rounded(load, 4), 1.5686);
    }

    /// W3 (worked example 4): the staleness correction flips the decision.
    fn check_w3() {
        let stale = account(open_window(50.0, 2 * HOUR, 10 * MIN), vec![live(18_000.0)]);
        let decision = decide(&stale, &forecast(3_000.0, None));
        let load = denied_load(&decision, "W3 corrected");
        assert_close(
            decision.binding.expect("W3 binding").r_eff,
            47_000.0,
            "W3 R_eff",
        );
        assert_close(load, 42_000.0 / 39_950.0, "W3 load");
        assert_eq!(rounded(load, 4), 1.0513);
        let fresh = account(open_window(50.0, 2 * HOUR, 0), vec![live(18_000.0)]);
        let load = admitted_load(&decide(&fresh, &forecast(3_000.0, None)), "W3 uncorrected");
        assert_eq!(rounded(load, 4), 0.9882);
    }

    /// W4 (worked example 5): a reading older than 15 min makes the gate
    /// unavailable and the cap applies; the boundary is "no older than".
    fn check_w4() {
        let bounds = ConcurrencyBounds {
            no_telemetry_cap: 2,
            fail_safe_cap: 25,
        };
        let candidate = forecast(1_000.0, None);
        for (age, live_count, expect_available) in [
            (20 * MIN, 2, false),
            (20 * MIN, 1, false),
            (15 * MIN - 1_000, 2, true),
            (15 * MIN, 2, true),
            (15 * MIN + 1, 2, false),
        ] {
            let input = account(
                open_window(10.0, HOUR, age),
                vec![live(1_000.0); live_count],
            );
            let decision = decide(&input, &candidate);
            if expect_available {
                assert!(
                    unavailable(&decision).is_none(),
                    "W4: a reading {age} ms old is usable: {:?}",
                    decision.outcome
                );
            } else {
                assert_eq!(
                    unavailable(&decision),
                    Some(UnavailableReason::StaleReading { age_ms: age })
                );
                // The cap applies exactly as today: 2 live sessions exclude
                // the account, 1 leaves it a candidate.
                assert_eq!(
                    within_concurrency_bound(&decision.outcome, live_count as u32, &bounds),
                    live_count < 2
                );
            }
        }
    }

    /// W5: the rung-4 default burn admits exactly the cap on a fresh window.
    fn check_w5(n_cap: u32) {
        let default = default_forecast(C5, FIVE_HOUR_WINDOW_MS, DEFAULT_ADMISSION_MARGIN, n_cap)
            .expect("W5 default forecast");
        assert_eq!(default.level, Some(EstimatorLevel::CatalogDefault));
        assert_eq!(default.total_p90, None);
        assert_close(
            default.burn_p90,
            0.85 * C5 / (5.0 * f64::from(n_cap)),
            "W5 b_def",
        );
        let mut input = account(fresh_window(), Vec::new());
        for k in 1..=n_cap {
            let load = admitted_load(&decide(&input, &default), "W5 within the cap");
            assert_close(load, f64::from(k) / f64::from(n_cap), "W5 load");
            join_live_set(&mut input, &default);
        }
        let load = denied_load(&decide(&input, &default), "W5 beyond the cap");
        assert_close(
            load,
            f64::from(n_cap + 1) / f64::from(n_cap),
            "W5 excess load",
        );
    }

    /// W9: the closed state damps flapping (2 flips instead of 4).
    fn check_w9() {
        let loads = [0.97, 1.02, 0.98, 1.01, 0.99, 0.94];
        let run = |stateful: bool| -> Vec<bool> {
            let input = account(open_window(0.0, HOUR, 0), vec![live(10_000.0)]);
            let mut row: Option<GateStateRow> = None;
            loads
                .iter()
                .map(|load| {
                    let candidate = forecast(load * 85_000.0 - 10_000.0, None);
                    let state = if stateful { row } else { None };
                    let decision = admit(&input, &candidate, state.as_ref(), NOW, &cfg());
                    row = decision.next_state;
                    decision.outcome.is_admitted()
                })
                .collect()
        };
        let flips = |seq: &[bool]| seq.windows(2).filter(|w| w[0] != w[1]).count();
        let with_state = run(true);
        assert_eq!(with_state, [true, false, false, false, false, true]);
        assert_eq!(flips(&with_state), 2);
        let without = run(false);
        assert_eq!(without, [true, false, true, false, true, true]);
        assert_eq!(flips(&without), 4);
    }

    /// Place `slots` candidates of `burn` one at a time on three fresh
    /// accounts (W16); returns the per-account counts and the waiting count.
    fn place_burst(burn: f64, slots: usize) -> ([u32; 3], usize) {
        let mut accounts = vec![account(fresh_window(), Vec::new()); 3];
        let mut rows: [Option<GateStateRow>; 3] = [None; 3];
        let candidate = forecast(burn, None);
        let mut counts = [0u32; 3];
        let mut waiting = 0;
        for _ in 0..slots {
            let mut best: Option<(usize, f64)> = None;
            for (i, input) in accounts.iter().enumerate() {
                let decision = admit(input, &candidate, rows[i].as_ref(), NOW, &cfg());
                rows[i] = decision.next_state;
                if let AdmissionOutcome::Admitted { load } = decision.outcome {
                    if best.is_none_or(|(_, l)| load < l) {
                        best = Some((i, load));
                    }
                }
            }
            match best {
                Some((i, _)) => {
                    join_live_set(&mut accounts[i], &candidate);
                    counts[i] += 1;
                }
                None => waiting += 1,
            }
        }
        (counts, waiting)
    }

    /// W16: a burst of 50 on three fresh accounts.
    fn check_w16() {
        assert_eq!(place_burst(3_000.0, 50), ([5, 5, 5], 35));
        assert_eq!(place_burst(10_000.0, 50), ([1, 1, 1], 47));
        // Cap-only (the gate unavailable, cap 2) admits 6.
        let bounds = ConcurrencyBounds {
            no_telemetry_cap: 2,
            fail_safe_cap: 25,
        };
        let unavailable = AdmissionOutcome::Unavailable {
            why: UnavailableReason::NoCapacity,
        };
        let cap_only: u32 = (0..3)
            .map(|_| {
                (0..50u32)
                    .take_while(|&live| within_concurrency_bound(&unavailable, live, &bounds))
                    .count() as u32
            })
            .sum();
        assert_eq!(cap_only, 6);
    }

    /// W20: the eta of a closed account uses theta = 0.95.
    fn check_w20() {
        let input = account(
            open_window(40.0, HOUR, 0),
            vec![live(12_000.0), live(9_000.0), live(20_000.0)],
        );
        let row = GateStateRow {
            closed_since_ms: NOW - MIN,
            last_denial_ms: NOW - MIN,
            window_reset_at_ms: Some(NOW + HOUR),
        };
        let candidate = forecast(12_000.0, None);
        let decision = admit(&input, &candidate, Some(&row), NOW, &cfg());
        assert_close(decision.threshold, 0.95, "W20 theta");
        denied_load(&decision, "W20");
        let eta = admission_eta(&input, &candidate, Some(&row), NOW, &cfg()).expect("W20 eta");
        assert_close(eta.closed_form_hours, 4_550.0 / 19_892.5, "W20 Delta*");
        assert_eq!(rounded(eta.closed_form_hours, 4), 0.2287);
        assert_eq!(rounded(eta.eta_ms as f64 / MIN as f64, 1), 13.7);
        assert_eq!(eta.first_admitting_minute_ms, Some(14 * MIN));
        // Check of the worked scenario: at Delta*, R' = 50 622 and the load
        // is exactly theta.
        let delta = eta.closed_form_hours;
        let r_after = 60_000.0 - 41_000.0 * delta;
        assert_eq!(r_after.round(), 50_622.0);
        assert_close(
            53_000.0 * (1.0 - delta),
            0.95 * 0.85 * r_after,
            "W20 load at Delta*",
        );
    }

    /// The umbrella test the EWS8 plan names: the worked examples to the
    /// digit, every table test of the gate (hysteresis, unavailability and
    /// the cap, the numeric edge set and the tolerance edge, the binding
    /// window and the absent 5-hour limit, stale and contradictory readings,
    /// window states, etas) and the soundness sweep over seeded states,
    /// hostile numerics included. The table tests are also run on their own
    /// under their `SEL-T` names.
    #[test]
    fn test_admission_gate_worked_examples_and_soundness() {
        sel_t_101_gate_table_w1_to_w5();
        sel_t_103_gate_numeric_edge_set();
        sel_t_105_gate_staleness_correction();
        sel_t_106_gate_availability_and_cap();
        sel_t_107_gate_hysteresis_state();
        sel_t_108_gate_sequential_slots();
        sel_t_109_gate_eta_closed_form();
        sel_t_120_window_state_mapping();
        sel_t_121_default_burn_equals_cap();
        sel_t_122_gate_closed_idle_account();
        sel_t_123_eta_with_threshold();
        admission_binding_window_od5_al48_sel();
        admission_reading_hygiene_od11();
        admission_live_session_refinement_w17();
        // The sweep must exercise every outcome, or the oracle is vacuous.
        let (mut admitted, mut denied, mut unavailable) = (0, 0, 0);
        for seed in 0..4_096 {
            match check_soundness(seed) {
                Ok(AdmissionOutcome::Admitted { .. }) => admitted += 1,
                Ok(AdmissionOutcome::Denied { .. }) => denied += 1,
                Ok(AdmissionOutcome::Unavailable { .. }) => unavailable += 1,
                Err(message) => panic!("soundness sweep, seed {seed}: {message}"),
            }
        }
        for (what, count) in [
            ("admitted", admitted),
            ("denied", denied),
            ("unavailable", unavailable),
        ] {
            assert!(count >= 200, "only {count} of 4096 seeds {what}");
        }
    }

    /// SEL-T-101: worked scenarios W1 to W5 to the digit; equality admits.
    #[test]
    fn sel_t_101_gate_table_w1_to_w5() {
        check_w1();
        check_w2();
        check_w3();
        check_w4();
        check_w5(2);
    }

    /// SEL-T-121: with no estimator the rung-4 default admits exactly the
    /// cap on a fresh window, for the shipped cap of 2 and the fleet's 25.
    #[test]
    fn sel_t_121_default_burn_equals_cap() {
        check_w5(2);
        check_w5(25);
        assert_eq!(default_forecast(0.0, FIVE_HOUR_WINDOW_MS, 0.15, 2), None);
        assert_eq!(
            default_forecast(f64::NAN, FIVE_HOUR_WINDOW_MS, 0.15, 2),
            None
        );
        assert_eq!(default_forecast(C5, 0, 0.15, 2), None);
        assert_eq!(default_forecast(C5, FIVE_HOUR_WINDOW_MS, 0.15, 0), None);
        assert_eq!(default_forecast(C5, FIVE_HOUR_WINDOW_MS, 1.0, 2), None);
    }

    /// SEL-T-107: the W9 sequence, an absent row is open, and the release
    /// rules (10 minutes without a denial, the last session's end, the
    /// window's reset).
    #[test]
    fn sel_t_107_gate_hysteresis_state() {
        check_w9();
        let row = GateStateRow {
            closed_since_ms: NOW,
            last_denial_ms: NOW,
            window_reset_at_ms: Some(NOW + HOUR),
        };
        assert_eq!(admission_threshold(None, &cfg()), 1.0);
        assert_close(
            admission_threshold(Some(&row), &cfg()),
            0.95,
            "closed theta",
        );
        assert_eq!(effective_gate_state(None, 3, NOW), None);
        assert_eq!(
            effective_gate_state(Some(&row), 1, NOW + 10 * MIN - 1),
            Some(row)
        );
        assert_eq!(effective_gate_state(Some(&row), 1, NOW + 10 * MIN), None);
        assert_eq!(effective_gate_state(Some(&row), 0, NOW), None);
        let early = GateStateRow {
            window_reset_at_ms: Some(NOW + MIN),
            ..row
        };
        assert_eq!(
            effective_gate_state(Some(&early), 1, NOW + MIN - 1),
            Some(early)
        );
        assert_eq!(effective_gate_state(Some(&early), 1, NOW + MIN), None);

        // A denial while closed keeps `closed_since` and moves the last
        // denial; an admission at most 1 - h opens the account.
        let input = account(open_window(0.0, HOUR, 0), vec![live(10_000.0)]);
        let earlier = GateStateRow {
            closed_since_ms: NOW - 5 * MIN,
            last_denial_ms: NOW - 2 * MIN,
            window_reset_at_ms: Some(NOW + HOUR),
        };
        let denied = admit(
            &input,
            &forecast(0.98 * 85_000.0 - 10_000.0, None),
            Some(&earlier),
            NOW,
            &cfg(),
        );
        assert_eq!(
            denied.next_state,
            Some(GateStateRow {
                closed_since_ms: NOW - 5 * MIN,
                last_denial_ms: NOW,
                window_reset_at_ms: Some(NOW + HOUR),
            })
        );
        let admitted = admit(
            &input,
            &forecast(0.94 * 85_000.0 - 10_000.0, None),
            Some(&earlier),
            NOW,
            &cfg(),
        );
        assert!(admitted.outcome.is_admitted());
        assert_eq!(admitted.next_state, None);
        // A closed row on an account whose window reset is tested at theta = 1
        // (SC-SP-10).
        let reset_row = GateStateRow {
            window_reset_at_ms: Some(NOW),
            ..earlier
        };
        let after_reset = admit(
            &input,
            &forecast(0.98 * 85_000.0 - 10_000.0, None),
            Some(&reset_row),
            NOW,
            &cfg(),
        );
        assert_eq!(after_reset.threshold, 1.0);
        assert!(after_reset.outcome.is_admitted());
    }

    /// SEL-T-122: a denial on an idle account never closes it; a request
    /// larger than any budget is tested with `E_c` clamped and admitted on an
    /// idle account whose stale closed row an earlier denial left
    /// (SC-SP-09).
    #[test]
    fn sel_t_122_gate_closed_idle_account() {
        let busy_idle = account(open_window(95.0, HOUR, 0), Vec::new());
        let decision = decide(&busy_idle, &forecast(20_000.0, None));
        denied_load(&decision, "idle account, too little left");
        assert_eq!(decision.next_state, None, "an idle denial never closes");
        let stale_row = GateStateRow {
            closed_since_ms: NOW - 2 * MIN,
            last_denial_ms: NOW - MIN,
            window_reset_at_ms: Some(NOW + HOUR),
        };
        let decision = admit(
            &busy_idle,
            &forecast(20_000.0, None),
            Some(&stale_row),
            NOW,
            &cfg(),
        );
        assert_eq!(decision.threshold, 1.0);
        assert_eq!(decision.next_state, None);

        let idle = account(fresh_window(), Vec::new());
        let huge = forecast(1e12, None);
        let decision = admit(&idle, &huge, Some(&stale_row), NOW, &cfg());
        let load = admitted_load(&decision, "oversized request on an idle account");
        assert_close(load, 1.0, "clamped load");
        // The same request on a busy account is not admitted.
        let busy = account(fresh_window(), vec![live(1.0)]);
        denied_load(&decide(&busy, &huge), "oversized request on a busy account");
    }

    /// SEL-T-108 (W16): each admitted slot joins the live set before the
    /// next is tested.
    #[test]
    fn sel_t_108_gate_sequential_slots() {
        check_w16();
        let mut input = account(fresh_window(), Vec::new());
        let candidate = forecast(3_000.0, Some(4_000.0));
        join_live_set(&mut input, &candidate);
        assert_eq!(
            input.live,
            vec![LiveSession {
                burn_per_hour: 3_000.0,
                spent: 0.0,
                total: Some(4_000.0),
                remaining_ms: None,
            }]
        );
    }

    /// SEL-T-123: W20 to the digit; theta = 1 reduces to `b_c + mu B`.
    #[test]
    fn sel_t_123_eta_with_threshold() {
        check_w20();
        let (b, bc, t, r, mu) = (41_000.0, 12_000.0, 1.0, 60_000.0, 0.15);
        assert_close(
            closed_form_eta_hours(b, bc, t, r, 1.0, mu),
            ((b + bc) * t - (1.0 - mu) * r) / (bc + mu * b),
            "theta = 1",
        );
    }

    /// SEL-T-109: the closed form equals the first admitting minute within
    /// one minute, open (W1) and closed (W20); it is clamped to `[0, T]`;
    /// the re-evaluation wins when totals cap a session.
    #[test]
    fn sel_t_109_gate_eta_closed_form() {
        check_w1();
        check_w20();
        // Clamp: with 3 h left the load reaches 1 only after the reset, so
        // the eta is the reset.
        let slow = account(
            open_window(40.0, 3 * HOUR, 0),
            vec![live(12_000.0), live(9_000.0)],
        );
        let eta = admission_eta(&slow, &forecast(12_000.0, None), None, NOW, &cfg())
            .expect("eta after the reset");
        assert_eq!(eta.closed_form_hours, 3.0);
        assert_eq!(eta.eta_ms, 3 * HOUR);
        // Totals: a live session that ends within minutes makes the gate
        // admit long before the closed form (clamped to 1 h) says.
        let ending = account(
            open_window(40.0, HOUR, 0),
            vec![live_with_left(40_000.0, 2_000.0), live(30_000.0)],
        );
        let candidate = forecast(20_000.0, None);
        denied_load(&decide(&ending, &candidate), "the totals case");
        let eta = admission_eta(&ending, &candidate, None, NOW, &cfg()).expect("totals eta");
        assert_eq!(eta.closed_form_hours, 1.0);
        assert_eq!(eta.first_admitting_minute_ms, Some(2 * MIN));
        assert_eq!(eta.eta_ms, 2 * MIN);
        // No eta for an admitted candidate or an unavailable gate.
        assert_eq!(
            admission_eta(
                &account(fresh_window(), Vec::new()),
                &forecast(1.0, None),
                None,
                NOW,
                &cfg()
            ),
            None
        );
        assert_eq!(
            admission_eta(&slow, &forecast(0.0, None), None, NOW + 3 * HOUR, &cfg()),
            None
        );
        // Degenerate closed forms stay in [0, T].
        assert_eq!(closed_form_eta_hours(0.0, 0.0, 2.0, 0.0, 1.0, 0.15), 0.0);
        assert_eq!(closed_form_eta_hours(0.0, 0.0, 2.0, -1.0, 1.0, 0.15), 2.0);
        assert_eq!(
            closed_form_eta_hours(f64::NAN, 1.0, 2.0, 1.0, 1.0, 0.15),
            2.0
        );
        // The property's generator reaches denials with an eta often enough.
        let mut checked = 0;
        for seed in 0..1_024 {
            match check_eta_closed_form(seed) {
                Ok(true) => checked += 1,
                Ok(false) => {}
                Err(message) => panic!("eta sweep, seed {seed}: {message}"),
            }
        }
        assert!(checked >= 100, "only {checked} of 1024 seeds had an eta");
    }

    /// SEL-T-106: every `Unavailable` reason, the max-age boundary, and the
    /// cap against the fail-safe.
    #[test]
    fn sel_t_106_gate_availability_and_cap() {
        check_w4();
        let candidate = forecast(1_000.0, None);
        let base = account(open_window(10.0, HOUR, 0), vec![live(1_000.0)]);
        let reason =
            |input: &AccountGateInput, candidate: &SessionForecast, cfg: AdmissionConfig| {
                unavailable(&admit(input, candidate, None, NOW, &cfg))
            };
        assert_eq!(reason(&base, &candidate, cfg()), None);
        for bad in [
            AdmissionConfig {
                margin: 1.0,
                ..cfg()
            },
            AdmissionConfig {
                margin: f64::NAN,
                ..cfg()
            },
            AdmissionConfig {
                hysteresis_band: -0.1,
                ..cfg()
            },
            AdmissionConfig {
                telemetry_max_age_ms: -1,
                ..cfg()
            },
        ] {
            assert_eq!(
                reason(&base, &candidate, bad),
                Some(UnavailableReason::InvalidConfig)
            );
        }
        let mut uncalibrated = base.clone();
        uncalibrated.windows[0].capacity = None;
        assert_eq!(
            reason(&uncalibrated, &candidate, cfg()),
            Some(UnavailableReason::NoCapacity)
        );
        let mut unread = base.clone();
        unread.windows[0].readings.clear();
        assert_eq!(
            reason(&unread, &candidate, cfg()),
            Some(UnavailableReason::NoReading)
        );
        let no_level = SessionForecast {
            level: None,
            ..candidate
        };
        assert_eq!(
            reason(&base, &no_level, cfg()),
            Some(UnavailableReason::NoEstimate)
        );
        let mut weekly_only = base.clone();
        weekly_only.windows[0].kind = WindowKind::Weekly;
        weekly_only.windows[0].length_ms = 7 * 24 * HOUR;
        // Weekly only, 5-hour state unknown: the weekly gate decides it.
        assert_eq!(reason(&weekly_only, &candidate, cfg()), None);
        assert_eq!(gating_window(&weekly_only), GatingWindow::Weekly);
        let mut nan_burn = base.clone();
        nan_burn.live[0].burn_per_hour = f64::NAN;
        assert_eq!(
            reason(&nan_burn, &candidate, cfg()),
            Some(UnavailableReason::UnusableInput)
        );
        let mut negative_drain = base.clone();
        negative_drain.background_drain_per_hour = Some(-1.0);
        assert_eq!(
            reason(&negative_drain, &candidate, cfg()),
            Some(UnavailableReason::UnusableInput)
        );
        assert_eq!(
            UnavailableReason::StaleReading { age_ms: 1 }.as_str(),
            "stale_reading"
        );

        // The cap applies when unavailable, the fail-safe when the gate
        // decided; an unavailable gate never denies by itself.
        let bounds = ConcurrencyBounds {
            no_telemetry_cap: 2,
            fail_safe_cap: 25,
        };
        let unavailable_outcome = AdmissionOutcome::Unavailable {
            why: UnavailableReason::NoCapacity,
        };
        let admitted = AdmissionOutcome::Admitted { load: 0.5 };
        let denied = AdmissionOutcome::Denied { load: 1.5 };
        assert_eq!(concurrency_bound(&unavailable_outcome, &bounds), 2);
        assert!(within_concurrency_bound(&unavailable_outcome, 1, &bounds));
        assert!(!within_concurrency_bound(&unavailable_outcome, 2, &bounds));
        assert_eq!(concurrency_bound(&admitted, &bounds), 25);
        assert_eq!(concurrency_bound(&denied, &bounds), 25);
        assert!(within_concurrency_bound(&admitted, 24, &bounds));
        assert!(!within_concurrency_bound(&admitted, 25, &bounds));
        let inverted = ConcurrencyBounds {
            no_telemetry_cap: 4,
            fail_safe_cap: 3,
        };
        assert_eq!(concurrency_bound(&admitted, &inverted), 4);
    }

    /// SEL-T-135 (`OD-40`, decided 2026-11-17; `#mas-admission`
    /// § Availability and the concurrency cap; MUT-115, MUT-116, MUT-117): an
    /// account with no window of 24 hours or less and a fresh weekly reading,
    /// whether its 5-hour state is `unknown` or `absent`, is decided by the
    /// weekly gate (`MAS-AREQ9`) under the configured cap; every
    /// `Unavailable` reason keeps the shipped one. The outcomes come from
    /// [`admit`] itself: no 5-hour window is invented (`AL48-SEL`); the same
    /// account with a 5-hour reading 16 minutes old, or with only a weekly
    /// reading 16 minutes old, is `StaleReading`; and an account with no
    /// reading of any window (no window, or a weekly window with no reading)
    /// is `NoReading` (MUT-117).
    #[test]
    fn sel_t_135_no_binding_window_takes_the_configured_cap() {
        let bounds = ConcurrencyBounds {
            no_telemetry_cap: 2,
            fail_safe_cap: 25,
        };
        let candidate = forecast(1_000.0, None);
        let weekly = GateWindow {
            kind: WindowKind::Weekly,
            length_ms: 7 * 24 * HOUR,
            ..open_window(40.0, 3 * 24 * HOUR, 0)
        };
        let gate = |five_hour: FiveHourLimitState, windows: Vec<GateWindow>| {
            let input = AccountGateInput {
                windows: admission_windows(five_hour, windows),
                live: vec![live(1_000.0)],
                background_drain_per_hour: None,
                five_hour_limit: five_hour,
            };
            decide(&input, &candidate).outcome
        };

        // Weekly only, the 5-hour state unknown or absent (absent with or
        // without the superseded 5-hour row, which `admission_windows`
        // drops): the weekly gate decides, and admits on a 40 %-used week
        // (`MAS-AREQ9`). Each takes the configured cap.
        let absent = [
            gate(FiveHourLimitState::Unknown, vec![weekly.clone()]),
            gate(FiveHourLimitState::Absent, vec![weekly.clone()]),
            gate(
                FiveHourLimitState::Absent,
                vec![open_window(95.0, HOUR, 0), weekly.clone()],
            ),
        ];
        assert!(
            absent.iter().all(AdmissionOutcome::is_admitted),
            "{absent:?}"
        );
        for outcome in absent {
            assert_eq!(concurrency_bound(&outcome, &bounds), 25);
            assert!(within_concurrency_bound(&outcome, 24, &bounds));
            assert!(!within_concurrency_bound(&outcome, 25, &bounds));
        }

        // A 5-hour reading past `telemetry-max-age`: still the shipped cap.
        let stale = gate(
            FiveHourLimitState::Unknown,
            vec![open_window(10.0, HOUR, 16 * MIN), weekly.clone()],
        );
        assert!(
            matches!(
                stale,
                AdmissionOutcome::Unavailable {
                    why: UnavailableReason::StaleReading { age_ms }
                } if age_ms == 16 * MIN
            ),
            "{stale:?}"
        );
        assert_eq!(concurrency_bound(&stale, &bounds), 2);
        assert!(!within_concurrency_bound(&stale, 2, &bounds));

        // Only a stale weekly reading: not known to be read now, 2.
        let stale_weekly = gate(
            FiveHourLimitState::Absent,
            vec![GateWindow {
                kind: WindowKind::Weekly,
                length_ms: 7 * 24 * HOUR,
                ..open_window(40.0, 3 * 24 * HOUR, 16 * MIN)
            }],
        );
        assert_eq!(
            stale_weekly,
            AdmissionOutcome::Unavailable {
                why: UnavailableReason::StaleReading { age_ms: 16 * MIN }
            }
        );
        assert_eq!(concurrency_bound(&stale_weekly, &bounds), 2);

        // No reading of any window: an account the gate knows nothing about
        // is not one with no 5-hour limit, and keeps 2.
        let mut unread_weekly = weekly.clone();
        unread_weekly.readings.clear();
        for unread in [
            gate(FiveHourLimitState::Unknown, vec![]),
            gate(FiveHourLimitState::Unknown, vec![unread_weekly]),
        ] {
            assert_eq!(
                unread,
                AdmissionOutcome::Unavailable {
                    why: UnavailableReason::NoReading
                }
            );
            assert_eq!(concurrency_bound(&unread, &bounds), 2);
        }

        // A window of 24 hours or less that is reported but unread, beside a
        // fresh weekly reading, is a binding window the shipped cap protects,
        // as the interim rule held it: it is never handed to the weekly gate,
        // which would otherwise give the account the configured cap
        // (`#mas-weekly-admission` § Which window gates, derived: never
        // looser than the interim rule). `unknown` with an unread 5-hour row;
        // `absent` with an unread daily window.
        let mut unread_five_hour = open_window(10.0, HOUR, 0);
        unread_five_hour.readings.clear();
        let mut unread_daily = GateWindow {
            kind: WindowKind::Daily,
            length_ms: 24 * HOUR,
            ..open_window(10.0, 10 * HOUR, 0)
        };
        unread_daily.readings.clear();
        for (state, unread) in [
            (FiveHourLimitState::Unknown, unread_five_hour),
            (FiveHourLimitState::Absent, unread_daily),
        ] {
            let input = AccountGateInput {
                windows: admission_windows(state, vec![unread, weekly.clone()]),
                live: vec![live(1_000.0)],
                background_drain_per_hour: None,
                five_hour_limit: state,
            };
            assert_eq!(gating_window(&input), GatingWindow::FiveHour, "{state:?}");
            let outcome = decide(&input, &candidate).outcome;
            assert_eq!(
                outcome,
                AdmissionOutcome::Unavailable {
                    why: UnavailableReason::NoReading
                },
                "{state:?}"
            );
            assert_eq!(concurrency_bound(&outcome, &bounds), 2, "{state:?}");
        }

        // Every reason, named: none widens.
        for why in [
            UnavailableReason::InvalidConfig,
            UnavailableReason::NoCapacity,
            UnavailableReason::NoReading,
            UnavailableReason::StaleReading { age_ms: 1 },
            UnavailableReason::UnusableInput,
            UnavailableReason::NoEstimate,
        ] {
            let outcome = AdmissionOutcome::Unavailable { why };
            assert_eq!(concurrency_bound(&outcome, &bounds), 2, "{why:?}");
        }

        // The configured cap never falls below the shipped one, and a
        // configured cap below 2 bounds both (`min(configured, 2)`).
        let low = ConcurrencyBounds {
            no_telemetry_cap: 1,
            fail_safe_cap: 1,
        };
        let admitted = AdmissionOutcome::Admitted { load: 0.5 };
        assert_eq!(concurrency_bound(&admitted, &low), 1);
    }

    /// OD-5 and AL48-SEL: the gate tests the binding window of 24 hours or
    /// less; an account with no 5-hour limit never gets an invented one, and
    /// with no other such window the cap applies.
    #[test]
    fn admission_binding_window_od5_al48_sel() {
        let five = open_window(10.0, HOUR, 0);
        let weekly = GateWindow {
            kind: WindowKind::Weekly,
            length_ms: 7 * 24 * HOUR,
            ..open_window(95.0, 24 * HOUR, 0)
        };
        let daily = GateWindow {
            kind: WindowKind::Daily,
            length_ms: 24 * HOUR,
            ..open_window(50.0, 10 * HOUR, 0)
        };
        let candidate = forecast(10_000.0, None);
        let gate = |state: FiveHourLimitState, windows: Vec<GateWindow>| {
            let input = AccountGateInput {
                windows: admission_windows(state, windows),
                live: vec![live(1_000.0)],
                background_drain_per_hour: None,
                five_hour_limit: state,
            };
            decide(&input, &candidate)
        };
        // Absent with only the weekly window: no window of 24 hours or less,
        // so the weekly gate decides on the weekly window (`MAS-AREQ9`), never
        // on the 5-hour row; 95 % of the week used leaves no room.
        let decision = gate(
            FiveHourLimitState::Absent,
            vec![five.clone(), weekly.clone()],
        );
        assert_eq!(decision.window, GatingWindow::Weekly, "{decision:?}");
        assert_eq!(decision.binding.map(|b| b.kind), Some(WindowKind::Weekly));
        assert!(
            matches!(decision.outcome, AdmissionOutcome::Denied { .. }),
            "{decision:?}"
        );
        // Absent with a daily window: tested on it by the 5-hour gate, never
        // on the 5-hour row.
        let decision = gate(
            FiveHourLimitState::Absent,
            vec![five.clone(), weekly.clone(), daily.clone()],
        );
        assert_eq!(
            decision.binding.map(|b| b.kind),
            Some(WindowKind::Daily),
            "{decision:?}"
        );
        // Present and unknown read every gated window; the larger load binds.
        for state in [FiveHourLimitState::Present, FiveHourLimitState::Unknown] {
            let decision = gate(state, vec![five.clone(), weekly.clone(), daily.clone()]);
            assert_eq!(decision.binding.map(|b| b.kind), Some(WindowKind::Daily));
            let decision = gate(state, vec![five.clone(), weekly.clone()]);
            assert_eq!(
                decision.binding.map(|b| b.kind),
                Some(WindowKind::Rolling5h)
            );
        }
        // A candidate that fits the 5-hour window but not the daily one is
        // denied: every gated window must admit it.
        let tight_daily = GateWindow {
            kind: WindowKind::Daily,
            length_ms: 24 * HOUR,
            ..open_window(99.0, 10 * HOUR, 0)
        };
        let decision = gate(FiveHourLimitState::Present, vec![five, tight_daily]);
        denied_load(&decision, "the daily window binds");
        assert_eq!(decision.binding.map(|b| b.kind), Some(WindowKind::Daily));
    }

    /// The reading hygiene of `#mas-admission` and OD-11.
    #[test]
    fn admission_reading_hygiene_od11() {
        let reset = Some(NOW + 2 * HOUR);
        let effective = |readings: &[WindowReading]| {
            let mut notes = Vec::new();
            let result = effective_reading(readings, NOW, &mut notes);
            (result, notes)
        };
        // Ordering and duplicates.
        let ordered = [
            reading(30.0, NOW - 10 * MIN, reset),
            reading(45.0, NOW - 5 * MIN, reset),
        ];
        let reversed = [ordered[1], ordered[0]];
        assert_eq!(effective(&ordered).0, effective(&reversed).0);
        let once = effective(&ordered[1..]).0;
        assert_eq!(effective(&[ordered[1]; 5]).0, once);
        // The used share does not decrease within a window: a later lower
        // reading is lag.
        let lag = [
            reading(60.0, NOW - 10 * MIN, reset),
            reading(40.0, NOW - 5 * MIN, reset),
        ];
        let (result, notes) = effective(&lag);
        let lag_reading = result.expect("lagging readings");
        assert_eq!(lag_reading.used_percent, 60.0);
        assert_eq!(lag_reading.source_observed_at_ms, NOW - 10 * MIN);
        assert_eq!(lag_reading.newest_observed_at_ms, NOW - 5 * MIN);
        assert!(notes.is_empty());
        // Reset instants within 60 s are one window; a reading of another
        // window does not count.
        let close_resets = [
            reading(70.0, NOW - 10 * MIN, Some(NOW + 2 * HOUR - 50_000)),
            reading(20.0, NOW - MIN, reset),
        ];
        assert_eq!(effective(&close_resets).0.map(|r| r.used_percent), Ok(70.0));
        let other_window = [
            reading(90.0, NOW - 3 * HOUR, Some(NOW - HOUR)),
            reading(10.0, NOW - MIN, Some(NOW + 4 * HOUR)),
        ];
        assert_eq!(effective(&other_window).0.map(|r| r.used_percent), Ok(10.0));
        // The credit exception: a maximum older than 30 min, a lower reading,
        // and a second lower one at least 5 min later.
        let credit = [
            reading(60.0, NOW - 40 * MIN, reset),
            reading(30.0, NOW - 20 * MIN, reset),
            reading(31.0, NOW - 15 * MIN, reset),
        ];
        let (result, notes) = effective(&credit);
        assert_eq!(result.map(|r| r.used_percent), Ok(31.0));
        assert_eq!(
            notes,
            vec![HygieneNote::WindowCredit {
                replaced_percent: 60.0,
                by_percent: 30.0,
            }]
        );
        let unconfirmed = [credit[0], credit[1], reading(29.0, NOW - 16 * MIN, reset)];
        assert_eq!(effective(&unconfirmed).0.map(|r| r.used_percent), Ok(60.0));
        let recent_max = [
            reading(60.0, NOW - 29 * MIN, reset),
            reading(30.0, NOW - 20 * MIN, reset),
            reading(31.0, NOW - 10 * MIN, reset),
        ];
        assert_eq!(effective(&recent_max).0.map(|r| r.used_percent), Ok(60.0));
        // A contradiction: the larger share, with a note.
        let contradiction = [
            reading(40.0, NOW - MIN, reset),
            reading(90.0, NOW - 2 * MIN, reset),
        ];
        let (result, notes) = effective(&contradiction);
        assert_eq!(result.map(|r| r.used_percent), Ok(90.0));
        assert_eq!(
            notes,
            vec![HygieneNote::TelemetryContradiction {
                larger_percent: 90.0,
                smaller_percent: 40.0,
            }]
        );
        // A contradiction blocks a credit that rests on a reading within
        // 2 minutes of a much larger one: the larger share is used.
        let blocked = [
            reading(85.0, NOW - 40 * MIN, reset),
            reading(30.0, NOW - 39 * MIN, reset),
            reading(31.0, NOW - 30 * MIN, reset),
        ];
        let (result, notes) = effective(&blocked);
        assert_eq!(result.map(|r| r.used_percent), Ok(85.0));
        assert_eq!(
            notes,
            vec![
                HygieneNote::WindowCredit {
                    replaced_percent: 85.0,
                    by_percent: 30.0,
                },
                HygieneNote::TelemetryContradiction {
                    larger_percent: 85.0,
                    smaller_percent: 30.0,
                },
            ]
        );
        // `limited` outranks any lower share until its reset instant.
        let limited = [WindowReading {
            limited: true,
            ..reading(50.0, NOW - MIN, reset)
        }];
        let held = effective(&limited).0.expect("limited reading");
        assert_eq!((held.used_percent, held.limited), (100.0, true));
        let input = account(five_hour(limited.to_vec()), Vec::new());
        assert_eq!(
            denied_load(&decide(&input, &forecast(1.0, None)), "limited"),
            f64::INFINITY
        );
        // Future readings: within 2 min kept, beyond clamped, beyond 1 h
        // dropped.
        let near = effective(&[reading(10.0, NOW + 2 * MIN, reset)]).0;
        assert_eq!(near.map(|r| r.newest_observed_at_ms), Ok(NOW + 2 * MIN));
        let (result, notes) = effective(&[reading(10.0, NOW + 30 * MIN, reset)]);
        assert_eq!(result.map(|r| r.newest_observed_at_ms), Ok(NOW));
        assert_eq!(
            notes,
            vec![HygieneNote::FutureClamped {
                observed_at_ms: NOW + 30 * MIN
            }]
        );
        let (result, notes) = effective(&[reading(10.0, NOW + HOUR + 1, reset)]);
        assert_eq!(result, Err(UnavailableReason::NoReading));
        assert_eq!(
            notes,
            vec![HygieneNote::FutureDropped {
                observed_at_ms: NOW + HOUR + 1
            }]
        );
        // Unusable and saturated shares.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
            assert_eq!(
                effective(&[reading(bad, NOW, reset)]).0,
                Err(UnavailableReason::UnusableInput)
            );
        }
        assert_eq!(
            effective(&[reading(150.0, NOW, reset)]).0.map(|r| r.used_percent),
            Ok(100.0)
        );
        assert_eq!(effective(&[]).0, Err(UnavailableReason::NoReading));
    }

    /// SEL-T-120: window-state mapping at the millisecond edges, the closed
    /// branch's new window, the rolling window and the none-open state.
    #[test]
    fn sel_t_120_window_state_mapping() {
        let budget_at = |window: GateWindow| {
            let decision = decide(&account(window, Vec::new()), &forecast(0.0, None));
            decision.binding.expect("a decided gate has a binding window")
        };
        let at_reset =
            |offset: i64, used: f64| five_hour(vec![reading(used, NOW - MIN, Some(NOW + offset))]);
        let before = budget_at(at_reset(1, 90.0));
        assert_eq!((before.state, before.time_left_ms), (WindowState::Open, 1));
        assert_close(before.r_eff, 10_000.0, "open R_eff");
        for offset in [0, -1] {
            let mut window = at_reset(offset, 90.0);
            window.served_since_reset = 10_000.0;
            let closed = budget_at(window);
            assert_eq!(closed.state, WindowState::Closed);
            assert_eq!(closed.time_left_ms, FIVE_HOUR_WINDOW_MS);
            // The new window: C-hat less what was served, not the old share.
            assert_close(closed.r_eff, 90_000.0, "closed R_eff");
        }
        let mut opened = at_reset(-2 * HOUR, 90.0);
        opened.first_request_after_reset_ms = Some(NOW - HOUR);
        assert_eq!(budget_at(opened.clone()).time_left_ms, 4 * HOUR);
        opened.first_request_after_reset_ms = Some(NOW - 3 * HOUR);
        assert_eq!(budget_at(opened.clone()).time_left_ms, FIVE_HOUR_WINDOW_MS);
        let mut lapsed = at_reset(-7 * HOUR, 90.0);
        lapsed.first_request_after_reset_ms = Some(NOW - 6 * HOUR);
        assert_eq!(budget_at(lapsed).time_left_ms, FIVE_HOUR_WINDOW_MS);
        let rolling = GateWindow {
            reset_rule: ResetRule::Rolling,
            ..at_reset(HOUR, 30.0)
        };
        let budget = budget_at(rolling);
        assert_eq!(
            (budget.state, budget.time_left_ms),
            (WindowState::Rolling, FIVE_HOUR_WINDOW_MS)
        );
        assert_close(budget.r_eff, 70_000.0, "rolling R_eff");
        let none_open = budget_at(fresh_window());
        assert_eq!(
            (none_open.state, none_open.time_left_ms),
            (WindowState::NoneOpen, FIVE_HOUR_WINDOW_MS)
        );
        assert_close(none_open.r_eff, C5, "none-open R_eff");
    }

    /// SEL-T-103: the numeric edge set gives the design's outcome
    /// (unusable, deny or saturate), never a panic.
    #[test]
    fn sel_t_103_gate_numeric_edge_set() {
        let candidate = forecast(1_000.0, None);
        let with_used = |used: f64| account(open_window(used, HOUR, 0), Vec::new());
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
            assert_eq!(
                unavailable(&decide(&with_used(bad), &candidate)),
                Some(UnavailableReason::UnusableInput),
                "used {bad}"
            );
        }
        admitted_load(&decide(&with_used(-0.0), &candidate), "used -0.0");
        for full in [100.0, 100.000_000_1, 1e9] {
            assert_eq!(
                denied_load(&decide(&with_used(full), &candidate), "full window"),
                f64::INFINITY
            );
        }
        let with_capacity = |capacity: f64| {
            let mut window = open_window(0.0, HOUR, 0);
            window.capacity = Some(capacity);
            account(window, Vec::new())
        };
        assert_eq!(
            denied_load(&decide(&with_capacity(0.0), &candidate), "zero capacity"),
            f64::INFINITY
        );
        for bad in [-1.0, f64::NAN, f64::INFINITY, -0.000_1] {
            assert_eq!(
                unavailable(&decide(&with_capacity(bad), &candidate)),
                Some(UnavailableReason::UnusableInput)
            );
        }
        admitted_load(
            &decide(&with_capacity(f64::MAX), &candidate),
            "f64::MAX capacity",
        );
        // An idle tiny window admits the candidate clamped to its budget
        // (SEL-T-122); one live session makes it deny.
        assert_close(
            admitted_load(
                &decide(&with_capacity(f64::EPSILON), &candidate),
                "EPSILON idle",
            ),
            1.0,
            "EPSILON idle load",
        );
        let mut tiny = with_capacity(f64::EPSILON);
        tiny.live = vec![live(1.0)];
        denied_load(&decide(&tiny, &candidate), "EPSILON capacity");
        // Nothing spends on a subnormal capacity, so nothing exceeds it.
        admitted_load(
            &decide(&with_capacity(5e-324), &forecast(0.0, None)),
            "subnormal capacity",
        );
        for bad in [f64::NAN, f64::INFINITY, -1.0] {
            let mut input = with_used(0.0);
            input.live = vec![live(bad)];
            assert_eq!(
                unavailable(&decide(&input, &candidate)),
                Some(UnavailableReason::UnusableInput)
            );
            assert_eq!(
                unavailable(&decide(&with_used(0.0), &forecast(bad, None))),
                Some(UnavailableReason::UnusableInput)
            );
            assert_eq!(
                unavailable(&decide(&with_used(0.0), &forecast(1.0, Some(bad)))),
                Some(UnavailableReason::UnusableInput)
            );
            let mut input = with_used(0.0);
            input.live = vec![LiveSession {
                spent: bad,
                ..live(1.0)
            }];
            assert_eq!(
                unavailable(&decide(&input, &candidate)),
                Some(UnavailableReason::UnusableInput)
            );
        }
        // Overflowing sums saturate and deny.
        let mut input = with_used(0.0);
        input.live = vec![live(9.3e18), live(9.3e18)];
        denied_load(&decide(&input, &candidate), "burns near 2^63");
        let mut input = with_used(0.0);
        input.live = vec![live(f64::MAX), live(f64::MAX)];
        assert_eq!(
            denied_load(&decide(&input, &candidate), "burns at f64::MAX"),
            f64::INFINITY
        );
        // A burn of 0 and a total below its spent project nothing.
        let mut input = with_used(0.0);
        input.live = vec![
            live(0.0),
            LiveSession {
                burn_per_hour: 50_000.0,
                spent: 10.0,
                total: Some(5.0),
                remaining_ms: None,
            },
        ];
        assert_close(
            admitted_load(&decide(&input, &forecast(0.0, None)), "burn 0"),
            0.0,
            "burn 0 load",
        );
        // L = 1 +/- 1e-12 admits, 1 + 1e-8 does not.
        for (excess, admits) in [(-1e-12, true), (1e-12, true), (1e-8, false)] {
            let input = account(
                open_window(0.0, HOUR, 0),
                vec![live(85_000.0 * (1.0 + excess))],
            );
            assert_eq!(
                decide(&input, &forecast(0.0, None)).outcome.is_admitted(),
                admits,
                "L = 1 + {excess}"
            );
        }
        // At exactly the tolerance edge the comparison admits.
        let edge_cfg = AdmissionConfig {
            margin: 0.0,
            ..cfg()
        };
        let mut window = open_window(0.0, HOUR, 0);
        window.capacity = Some(1.0);
        let edge = 1.0 + ADMISSION_RELATIVE_TOLERANCE;
        let input = account(window, vec![live(edge)]);
        let decision = admit(&input, &forecast(0.0, None), None, NOW, &edge_cfg);
        assert_eq!(admitted_load(&decision, "tolerance edge"), edge);
        // Windows of 0 s, 1 s and 1e9 s.
        let mut zero = open_window(0.0, HOUR, 0);
        zero.length_ms = 0;
        assert_eq!(
            unavailable(&decide(&account(zero, Vec::new()), &candidate)),
            Some(UnavailableReason::UnusableInput)
        );
        let mut one_second = five_hour(vec![reading(0.0, NOW, Some(NOW + 1_000))]);
        one_second.length_ms = 1_000;
        let decision = decide(&account(one_second, Vec::new()), &candidate);
        assert_eq!(decision.binding.map(|b| b.time_left_ms), Some(1_000));
        let mut long = open_window(0.0, HOUR, 0);
        long.length_ms = 1_000_000_000_000;
        // A window longer than 24 hours is never the 5-hour gate's: with
        // no other, the weekly gate reads it.
        assert_eq!(
            decide(&account(long, Vec::new()), &candidate).window,
            GatingWindow::Weekly
        );
        // Clocks at the epoch and at 2^62 ms; ancient and far-future
        // instants.
        for now in [0, 1i64 << 62] {
            let input = account(five_hour(vec![reading(0.0, now, None)]), Vec::new());
            admitted_load(
                &admit(&input, &candidate, None, now, &cfg()),
                "extreme clock",
            );
        }
        let ancient = account(five_hour(vec![reading(0.0, i64::MIN, None)]), Vec::new());
        assert!(matches!(
            unavailable(&decide(&ancient, &candidate)),
            Some(UnavailableReason::StaleReading { .. })
        ));
        let far_reset = account(
            five_hour(vec![reading(0.0, NOW, Some(i64::MAX))]),
            vec![live(1.0)],
        );
        denied_load(&decide(&far_reset, &candidate), "a reset at i64::MAX");
        // An observation after now (within 2 min) never adds capacity.
        let ahead = account(
            five_hour(vec![reading(50.0, NOW + MIN, Some(NOW + HOUR))]),
            vec![live(18_000.0)],
        );
        let decision = decide(&ahead, &forecast(0.0, None));
        assert_close(
            decision.binding.expect("ahead binding").r_eff,
            50_000.0,
            "no negative age",
        );
        // 10^6 live sessions.
        let crowd = account(open_window(0.0, HOUR, 0), vec![live(0.01); 1_000_000]);
        let load = admitted_load(&decide(&crowd, &forecast(0.0, None)), "10^6 sessions");
        assert_close(load, 10_000.0 / 85_000.0, "10^6 sessions load");
    }

    /// SEL-T-105: the correction is applied (W3), capped at the max age, and
    /// never makes the gate looser.
    #[test]
    fn sel_t_105_gate_staleness_correction() {
        check_w3();
        // The used share comes from a 40-minute-old maximum (an unconfirmed
        // lower reading after it): the correction counts at most 15 minutes.
        let reset = Some(NOW + 2 * HOUR);
        let window = five_hour(vec![
            reading(50.0, NOW - 40 * MIN, reset),
            reading(40.0, NOW - MIN, reset),
        ]);
        let decision = decide(&account(window, vec![live(18_000.0)]), &forecast(0.0, None));
        assert_close(
            decision.binding.expect("capped binding").r_eff,
            50_000.0 - 18_000.0 / 4.0,
            "capped correction",
        );
    }

    /// W17: a live session refined by its own history (`#mas-burn` § Progress).
    #[test]
    fn admission_live_session_refinement_w17() {
        let predicted = SessionForecast {
            burn_p50: 6_000.0,
            burn_p90: 12_000.0,
            total_p50: Some(20_000.0),
            total_p90: Some(60_000.0),
            level: Some(EstimatorLevel::Model),
            duration_ms: None,
        };
        let at = |age_ms: i64, spent: f64| {
            refine_live_session(
                &predicted,
                &SessionProgress {
                    age_ms,
                    spent,
                    observed_burn_per_hour: Some(4_000.0),
                },
            )
        };
        assert_close(at(10 * MIN, 0.0).burn_per_hour, 8_000.0, "W17 at 10 min");
        assert_close(at(20 * MIN, 0.0).burn_per_hour, 4_000.0, "W17 at 20 min");
        assert_close(at(30 * MIN, 0.0).burn_per_hour, 4_000.0, "W17 at 30 min");
        let late = at(30 * MIN, 45_000.0);
        assert_eq!(late.total, Some(67_500.0));
        assert_eq!(remaining_of(&late), 22_500.0);
        assert_eq!(at(30 * MIN, 10_000.0).total, Some(60_000.0));
        let unmeasured = refine_live_session(
            &predicted,
            &SessionProgress {
                age_ms: 3 * HOUR,
                spent: 0.0,
                observed_burn_per_hour: None,
            },
        );
        assert_eq!(unmeasured.burn_per_hour, 12_000.0);
    }

    fn remaining_of(session: &LiveSession) -> f64 {
        session.total.map_or(f64::INFINITY, |t| (t - session.spent).max(0.0))
    }

    // ----- Seeded generators and the properties -------------------------

    /// SplitMix64 (<https://prng.di.unimi.it/splitmix64.c>): a small
    /// counter-based generator, so a seed replays bit for bit.
    struct Draw(u64);

    impl Draw {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn unit(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
        fn range(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * self.unit()
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
        fn chance(&mut self, p: f64) -> bool {
            self.unit() < p
        }
        fn ms(&mut self, lo: i64, hi: i64) -> i64 {
            lo + (self.next() % (hi - lo + 1) as u64) as i64
        }
    }

    /// The numeric edge set of the test strategy.
    const EDGE: [f64; 12] = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        -0.0,
        0.0,
        5e-324,
        f64::MAX,
        f64::EPSILON,
        -1.0,
        100.000_000_1,
        1e9,
        9.223_372_036_854_776e18,
    ];

    /// A value in `[lo, hi)`, or in hostile mode sometimes an edge value.
    fn quantity(draw: &mut Draw, lo: f64, hi: f64, hostile: bool) -> f64 {
        if hostile && draw.chance(0.15) {
            EDGE[draw.below(EDGE.len() as u64) as usize]
        } else {
            draw.range(lo, hi)
        }
    }

    /// One generated single-window state.
    #[derive(Debug, Clone)]
    struct Generated {
        cfg: AdmissionConfig,
        input: AccountGateInput,
        candidate: SessionForecast,
        row: Option<GateStateRow>,
    }

    fn generate(seed: u64, hostile: bool) -> Generated {
        let mut d = Draw(seed);
        let cfg = AdmissionConfig {
            margin: [0.15, 0.0, 0.3, 0.9][d.below(4) as usize],
            ..AdmissionConfig::default()
        };
        let length_ms = if d.chance(0.8) {
            FIVE_HOUR_WINDOW_MS
        } else {
            24 * HOUR
        };
        let reset_at_ms = if d.chance(0.15) {
            None
        } else if d.chance(0.05) {
            Some(NOW)
        } else {
            Some(NOW + d.ms(-6 * HOUR, 6 * HOUR))
        };
        let reading = WindowReading {
            observed_at_ms: NOW - d.ms(0, 20 * MIN),
            used_percent: quantity(&mut d, 0.0, 120.0, hostile),
            limited: d.chance(0.05),
            reset_at_ms,
        };
        let window = GateWindow {
            kind: WindowKind::Rolling5h,
            length_ms,
            reset_rule: if d.chance(0.15) {
                ResetRule::Rolling
            } else {
                ResetRule::Fixed
            },
            capacity: if d.chance(0.05) {
                None
            } else {
                Some(quantity(&mut d, 0.0, 1e6, hostile))
            },
            readings: vec![reading],
            first_request_after_reset_ms: None,
            served_since_reset: quantity(&mut d, 0.0, 2e5, hostile),
        };
        let live = (0..d.below(7))
            .map(|_| LiveSession {
                burn_per_hour: quantity(&mut d, 0.0, 1e5, hostile),
                spent: quantity(&mut d, 0.0, 1e5, hostile),
                total: if d.chance(0.5) {
                    Some(quantity(&mut d, 0.0, 2e5, hostile))
                } else {
                    None
                },
                remaining_ms: None,
            })
            .collect();
        let background_drain_per_hour = if d.chance(0.5) {
            Some(quantity(&mut d, 0.0, 1e4, hostile))
        } else {
            None
        };
        let burn = quantity(&mut d, 0.0, 1e5, hostile);
        let candidate = SessionForecast {
            burn_p50: burn,
            burn_p90: burn,
            total_p50: None,
            total_p90: if d.chance(0.5) {
                Some(quantity(&mut d, 0.0, 2e5, hostile))
            } else {
                None
            },
            level: if d.chance(0.05) {
                None
            } else {
                Some(EstimatorLevel::CatalogDefault)
            },
            duration_ms: None,
        };
        let row = d.chance(0.4).then(|| GateStateRow {
            closed_since_ms: NOW - d.ms(0, 30 * MIN),
            last_denial_ms: NOW - d.ms(0, 15 * MIN),
            window_reset_at_ms: if d.chance(0.8) {
                Some(NOW + d.ms(-HOUR, 5 * HOUR))
            } else {
                None
            },
        });
        Generated {
            cfg,
            input: AccountGateInput {
                windows: vec![window],
                live,
                background_drain_per_hour,
                five_hour_limit: FiveHourLimitState::Unknown,
            },
            candidate,
            row,
        }
    }

    /// Whether every quantity of a generated state is usable.
    fn all_usable(g: &Generated) -> bool {
        let q = |x: f64| x.is_finite() && x >= 0.0;
        let oq = |x: Option<f64>| x.is_none_or(q);
        let w = &g.input.windows[0];
        q(w.readings[0].used_percent)
            && oq(w.capacity)
            && q(w.served_since_reset)
            && oq(g.input.background_drain_per_hour)
            && g.input.live.iter().all(|s| q(s.burn_per_hour) && q(s.spent) && oq(s.total))
            && q(g.candidate.burn_p90)
            && oq(g.candidate.total_p90)
    }

    /// `SEL-P-S01` with an oracle that recomputes the spec's formulas for a
    /// single-window, single-reading state, plus the availability rule and
    /// the converse (a state that fits with room to spare is not denied).
    fn check_soundness(seed: u64) -> Result<AdmissionOutcome, String> {
        let g = generate(seed, seed % 2 == 1);
        let decision = admit(&g.input, &g.candidate, g.row.as_ref(), NOW, &g.cfg);
        let w = &g.input.windows[0];
        let r = w.readings[0];
        let age = NOW - r.observed_at_ms;
        let usable = all_usable(&g);
        let available = usable
            && w.capacity.is_some()
            && age <= g.cfg.telemetry_max_age_ms
            && g.candidate.level.is_some();
        if available == matches!(decision.outcome, AdmissionOutcome::Unavailable { .. }) {
            return Err(format!(
                "availability {available} but outcome {:?} for {g:?}",
                decision.outcome
            ));
        }
        if !available {
            return Ok(decision.outcome);
        }
        let capacity = w.capacity.unwrap_or(0.0);
        let mu = g.cfg.margin;
        let used = r.used_percent.min(100.0);
        let used = if r.limited && r.reset_at_ms.is_none_or(|t| t > NOW) {
            100.0
        } else {
            used
        };
        let live_burn: f64 = g.input.live.iter().map(|s| s.burn_per_hour).sum::<f64>()
            + g.input.background_drain_per_hour.unwrap_or(0.0);
        let age_h = age.min(g.cfg.telemetry_max_age_ms) as f64 / HOUR as f64;
        // `inf * 0` is NaN; no age means no correction whatever the burn.
        let since = if age_h == 0.0 || live_burn == 0.0 {
            0.0
        } else {
            live_burn * age_h
        };
        let observed = ((1.0 - used / 100.0) * capacity - since).max(0.0);
        let fresh = (capacity - w.served_since_reset).max(0.0);
        let (t_ms, r_eff) = match (w.reset_rule, r.reset_at_ms) {
            (ResetRule::Rolling, _) => (w.length_ms, observed),
            (ResetRule::Fixed, None) => (w.length_ms, fresh.min(observed)),
            (ResetRule::Fixed, Some(t)) if t > NOW => (t - NOW, observed),
            (ResetRule::Fixed, Some(_)) => (w.length_ms, fresh),
        };
        let t_h = t_ms.max(1) as f64 / HOUR as f64;
        let spend = |b: f64, left: Option<f64>| {
            let by_rate = if b == 0.0 { 0.0 } else { b * t_h };
            left.map_or(by_rate, |l| by_rate.min(l.max(0.0)))
        };
        let live_sum: f64 = g
            .input
            .live
            .iter()
            .map(|s| spend(s.burn_per_hour, s.total.map(|t| t - s.spent)))
            .sum();
        let candidate =
            spend(g.candidate.burn_p90, g.candidate.total_p90).min((1.0 - mu) * capacity);
        let drain = g.input.background_drain_per_hour.unwrap_or(0.0) * t_h;
        let open = match g.row {
            Some(row) => {
                g.input.live.is_empty()
                    || NOW - row.last_denial_ms >= CLOSED_RELEASE_AFTER_MS
                    || row.window_reset_at_ms.is_some_and(|t| NOW >= t)
            }
            None => true,
        };
        let theta = if open {
            1.0
        } else {
            1.0 - g.cfg.hysteresis_band
        };
        let lhs = live_sum + candidate + drain;
        let rhs = theta * (1.0 - mu) * r_eff * (1.0 + ADMISSION_RELATIVE_TOLERANCE);
        let AdmissionOutcome::Admitted { load } = decision.outcome else {
            // The converse of S01: a denial of a state that fits with room to
            // spare is a gate that refuses launches the account could take
            // (`#mas-admission` § Hypothesis). The 1e-6 gap keeps summation
            // order and rounding out of the comparison.
            if r_eff > 0.0 && rhs.is_finite() && rhs > 0.0 && lhs < rhs * (1.0 - 1e-6) {
                return Err(format!(
                    "denied a fitting state: lhs {lhs} rhs {rhs} R_eff {r_eff} {:?} for {g:?}",
                    decision.outcome
                ));
            }
            return Ok(decision.outcome);
        };
        if !(r_eff > 0.0 && lhs <= rhs * (1.0 + 1e-12)) {
            return Err(format!(
                "admitted beyond the bound: lhs {lhs} rhs {rhs} R_eff {r_eff} load {load} for {g:?}"
            ));
        }
        if load > theta * (1.0 + ADMISSION_RELATIVE_TOLERANCE) {
            return Err(format!("admitted load {load} above theta {theta}"));
        }
        Ok(decision.outcome)
    }

    /// A usable open single-window state with no closed row, for the
    /// monotonicity and eta properties.
    fn generate_open(seed: u64) -> Generated {
        let mut g = generate(seed, false);
        let mut d = Draw(seed ^ 0x5EED);
        let w = &mut g.input.windows[0];
        w.reset_rule = ResetRule::Fixed;
        w.capacity = Some(d.range(1e3, 1e6));
        let r = &mut w.readings[0];
        r.limited = false;
        r.used_percent = d.range(0.0, 95.0);
        r.reset_at_ms = Some(NOW + d.ms(MIN, w.length_ms));
        r.observed_at_ms = NOW - d.ms(0, 14 * MIN);
        g.candidate.level = Some(EstimatorLevel::CatalogDefault);
        g.row = None;
        g
    }

    fn load_of(g: &Generated) -> f64 {
        admit(&g.input, &g.candidate, None, NOW, &g.cfg)
            .outcome
            .load()
            .unwrap_or(f64::NAN)
    }

    /// `SEL-P-L12` gate parts: more capacity or lower burn never raises the
    /// load; a later reset at equal remaining capacity never lowers it.
    fn check_monotonicity(seed: u64) -> Result<(), String> {
        let base = generate_open(seed);
        let mut d = Draw(seed ^ 0xA11CE);
        let l0 = load_of(&base);
        let no_more =
            |a: f64, b: f64| a <= b * (1.0 + 1e-12) || (a.is_infinite() && b.is_infinite());

        let mut bigger = base.clone();
        let k = d.range(1.0, 10.0);
        bigger.input.windows[0].capacity = bigger.input.windows[0].capacity.map(|c| c * k);
        let l1 = load_of(&bigger);
        if !no_more(l1, l0) {
            return Err(format!("capacity x{k} raised the load {l0} -> {l1}"));
        }

        let mut slower = base.clone();
        let k = d.range(0.0, 1.0);
        for s in &mut slower.input.live {
            s.burn_per_hour *= k;
        }
        slower.candidate.burn_p90 *= k;
        let l2 = load_of(&slower);
        if !no_more(l2, l0) {
            return Err(format!("burn x{k} raised the load {l0} -> {l2}"));
        }

        let mut later = base.clone();
        let extra = d.ms(1, 6 * HOUR);
        let r = &mut later.input.windows[0].readings[0];
        r.reset_at_ms = r.reset_at_ms.map(|t| t + extra);
        let l3 = load_of(&later);
        if !no_more(l0, l3) {
            return Err(format!(
                "a reset {extra} ms later lowered the load {l0} -> {l3}"
            ));
        }
        Ok(())
    }

    /// `SEL-T-105` property: the correction never makes the gate looser and
    /// equals the live burn times the reading's age.
    fn check_staleness(seed: u64) -> Result<(), String> {
        let aged = generate_open(seed);
        let mut fresh = aged.clone();
        fresh.input.windows[0].readings[0].observed_at_ms = NOW;
        let (l_aged, l_fresh) = (load_of(&aged), load_of(&fresh));
        if !(l_aged >= l_fresh * (1.0 - 1e-12) || (l_aged.is_infinite() && l_fresh.is_infinite())) {
            return Err(format!(
                "staleness loosened the gate: {l_fresh} -> {l_aged}"
            ));
        }
        let decision = admit(&aged.input, &aged.candidate, None, NOW, &aged.cfg);
        let r = aged.input.windows[0].readings[0];
        let capacity = aged.input.windows[0].capacity.unwrap_or(0.0);
        let burn: f64 = aged.input.live.iter().map(|s| s.burn_per_hour).sum::<f64>()
            + aged.input.background_drain_per_hour.unwrap_or(0.0);
        let expected = ((1.0 - r.used_percent / 100.0) * capacity
            - burn * ((NOW - r.observed_at_ms) as f64 / HOUR as f64))
            .max(0.0);
        let actual = decision.binding.map_or(f64::NAN, |b| b.r_eff);
        if (actual - expected).abs() > 1e-9 * expected.abs().max(1.0) {
            return Err(format!("R_eff {actual} != {expected}"));
        }
        Ok(())
    }

    /// `SEL-T-109` property: with no totals and no candidate clamp, the
    /// closed form and the first admitting minute agree within one minute.
    fn check_eta_closed_form(seed: u64) -> Result<bool, String> {
        let mut g = generate_open(seed);
        for s in &mut g.input.live {
            s.total = None;
        }
        g.candidate.total_p90 = None;
        let w = &g.input.windows[0];
        let capacity = w.capacity.unwrap_or(0.0);
        let t_h = (w.readings[0].reset_at_ms.unwrap_or(NOW) - NOW) as f64 / HOUR as f64;
        // Keep the candidate below the clamp so the closed form is exact.
        g.candidate.burn_p90 =
            g.candidate.burn_p90.min(0.5 * (1.0 - g.cfg.margin) * capacity / t_h);
        let Some(eta) = admission_eta(&g.input, &g.candidate, None, NOW, &g.cfg) else {
            return Ok(false);
        };
        let closed_ms = eta.closed_form_hours * HOUR as f64;
        let Some(minute) = eta.first_admitting_minute_ms else {
            return Err(format!("no admitting minute for {g:?}"));
        };
        if (minute as f64 - closed_ms).abs() > (ETA_STEP_MS + 1) as f64 {
            return Err(format!(
                "closed form {closed_ms} ms vs first minute {minute} ms"
            ));
        }
        if eta.eta_ms > minute || eta.eta_ms < 0 {
            return Err(format!(
                "eta {} after the first admitting minute {minute}",
                eta.eta_ms
            ));
        }
        Ok(true)
    }

    /// `SEL-T-120` property: the state follows `reset_at <= now` and `T`
    /// stays in `[1, max(W, reset - now)]`.
    fn check_window_state(seed: u64) -> Result<(), String> {
        let mut d = Draw(seed);
        let offset = d.ms(-10 * HOUR, 10 * HOUR);
        let rule = if d.chance(0.2) {
            ResetRule::Rolling
        } else {
            ResetRule::Fixed
        };
        let mut window = five_hour(vec![reading(d.range(0.0, 100.0), NOW, Some(NOW + offset))]);
        window.reset_rule = rule;
        if d.chance(0.5) {
            window.first_request_after_reset_ms = Some(NOW + d.ms(-10 * HOUR, 0));
        }
        let decision = decide(&account(window, Vec::new()), &forecast(0.0, None));
        let Some(budget) = decision.binding else {
            return Err(format!("no binding window: {:?}", decision.outcome));
        };
        let expected = match rule {
            ResetRule::Rolling => WindowState::Rolling,
            ResetRule::Fixed if offset > 0 => WindowState::Open,
            ResetRule::Fixed => WindowState::Closed,
        };
        if budget.state != expected {
            return Err(format!(
                "offset {offset}: state {:?} != {expected:?}",
                budget.state
            ));
        }
        let upper = FIVE_HOUR_WINDOW_MS.max(offset);
        if budget.time_left_ms < 1 || budget.time_left_ms > upper {
            return Err(format!(
                "offset {offset}: T {} out of range",
                budget.time_left_ms
            ));
        }
        if expected == WindowState::Open && budget.time_left_ms != offset {
            return Err(format!("offset {offset}: open T {}", budget.time_left_ms));
        }
        Ok(())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]

        /// SEL-T-102: S01 over generated states including hostile numerics.
        #[test]
        fn sel_t_102_gate_soundness_property(seed in any::<u64>()) {
            let result = check_soundness(seed);
            prop_assert!(result.is_ok(), "seed {}: {:?}", seed, result);
        }

        /// SEL-T-104: monotonicity (the gate parts of SEL-P-L12).
        #[test]
        fn sel_t_104_gate_monotonicity(seed in any::<u64>()) {
            let result = check_monotonicity(seed);
            prop_assert!(result.is_ok(), "seed {}: {:?}", seed, result);
        }

        /// SEL-T-105: the staleness correction property.
        #[test]
        fn sel_t_105_gate_staleness_property(seed in any::<u64>()) {
            let result = check_staleness(seed);
            prop_assert!(result.is_ok(), "seed {}: {:?}", seed, result);
        }

        /// SEL-T-109: the closed form against the minute search.
        #[test]
        fn sel_t_109_gate_eta_property(seed in any::<u64>()) {
            let result = check_eta_closed_form(seed);
            prop_assert!(result.is_ok(), "seed {}: {:?}", seed, result);
        }

        /// SEL-T-120: the window-state mapping at random offsets.
        #[test]
        fn sel_t_120_window_state_property(seed in any::<u64>()) {
            let result = check_window_state(seed);
            prop_assert!(result.is_ok(), "seed {}: {:?}", seed, result);
        }
    }
}
