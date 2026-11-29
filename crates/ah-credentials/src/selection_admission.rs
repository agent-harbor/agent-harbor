// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inputs and the answer of stage 2 of `MAS-INV1` inside the selection
//! library: the five-hour (binding-window) admission gate of
//! [`crate::admission`] applied to the candidates of
//! [`crate::selection::select_assignments_admitted`].
//!
//! `specs/Credentials-Management.md` § Integration into selection, "Inputs
//! added to `select_assignments`": per account the window reading and its
//! age, `C-hat`, the live sessions with their burn and the gate state; per
//! slot the session forecast and the launch class. This module turns what the
//! two selection sites know today into those inputs:
//!
//! - the window reading is the account-wide `rolling_5h` row of the account
//!   limits telemetry ([`crate::account_limits::AccountLimits`]), the latest
//!   reading either site holds; an account whose 5-hour limit is `absent`
//!   has no such row to test and gets none invented (`AL48-SEL`, `OD-5`):
//!   the weekly gate tests its weekly row instead (`MAS-AREQ9`,
//!   `#mas-weekly-admission`);
//! - `C-hat` is the window's `requests_limit` when the provider reports
//!   counts; a percent-only window (a subscription window that reports only
//!   a used percentage) has `C-hat` = [`PERCENT_WINDOW_CAPACITY`] = 100, one
//!   percentage point being one unit, so every burn and spend on it is in
//!   points (operator ruling 2026-11-15, via the campaign manager; MAS-AREQ2
//!   and `#mas-admission` § Inputs). A caller-supplied calibrated capacity
//!   ([`AdmissionInputs::calibrated_capacity`]) replaces the 100 when given;
//! - the live sessions are the account's live count, each at the rung-4
//!   default burn of `#mas-burn` (no per-session burn series exists yet), and
//!   the candidate is the caller's forecast or the same rung-4 default;
//! - the gate state is the caller's closed-state rows (in memory at the proxy
//!   host; none locally, where an absent row means open).
//!
//! Everything here is a pure function of its inputs and of the selection's
//! own `now` (`MAS-INV7`): no wall clock, no I/O.

use std::collections::HashMap;

use crate::account_limits::AccountLimits;
use crate::admission::{
    AccountGateInput, AdmissionConfig, AdmissionDecision, FIVE_HOUR_WINDOW_MS, GateStateRow,
    GateWindow, GatingWindow, LiveSession, ResetRule, SessionForecast, UnavailableReason,
    WindowReading, admission_windows, default_forecast, gating_window,
};
use crate::types::RateLimitInfo;
use ah_account_limits::{FiveHourLimitState, WindowKind};

/// The shipped per-account concurrency cap (`max-concurrent-per-account`'s
/// default): while an account's gate is unavailable it bounds a larger
/// configured cap (`OD-10`: "the shipped cap of 2 stays as the no-telemetry
/// fallback"; [`AdmissionInputs::no_telemetry_cap`]), whatever the reason
/// ([`crate::admission::concurrency_bound`]).
pub const SHIPPED_MAX_CONCURRENT_PER_ACCOUNT: u32 = 2;

/// `C-hat` of a percent-only window: 100, so one percentage point is one unit
/// and the gate's burns, spends and drain on such a window are in points
/// (operator ruling 2026-11-15, via the campaign manager; MAS-AREQ2 and
/// `#mas-admission` § Inputs of `specs/Credentials-Management.md`).
pub const PERCENT_WINDOW_CAPACITY: f64 = 100.0;

/// The class of a launch (`MAS-AREQ4`, `#mas-admission` § When no account
/// passes): what happens when the gate admits no account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchClass {
    /// An `ah` launch in a terminal or the TUI, or any opening that does not
    /// say otherwise: never refused. With no admitted account it is placed on
    /// the lowest-load account with `five_hour_override` and a warning.
    Interactive,
    /// Scheduled work: with no admitted account it waits (`Wait { eta }`
    /// locally, `409 remote_proxy_admission_deferred` at the proxy host).
    Scheduled,
    /// Automated work: as [`LaunchClass::Scheduled`].
    Automated,
}

impl LaunchClass {
    /// The wire spelling (`launch_class` of the capture-session request).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Scheduled => "scheduled",
            Self::Automated => "automated",
        }
    }

    /// Whether a launch of this class is never refused (it is overridden
    /// onto the lowest-load account instead of waiting).
    pub fn is_interactive(self) -> bool {
        self == Self::Interactive
    }
}

/// What stage 2 reads besides the candidates (`#mas-integration`, "Inputs
/// added to `select_assignments`").
#[derive(Debug, Clone, PartialEq)]
pub struct AdmissionInputs {
    /// The launch class of the slots.
    pub launch_class: LaunchClass,
    /// `C-hat` of each account's 5-hour window by account name, in the
    /// account's units, for a window that reports only a used percentage,
    /// replacing the [`PERCENT_WINDOW_CAPACITY`] such a window otherwise has.
    /// Empty at both sites: no calibration of `#mas-forecast` exists, so a
    /// percent-only window is gated in percentage points.
    pub calibrated_capacity: HashMap<String, f64>,
    /// The closed-state rows (`account_gate_state`) by account name; an
    /// absent row is open.
    pub gate_states: HashMap<String, GateStateRow>,
    /// The candidate session's forecast, when the caller has one (a device's
    /// `burn_hint`); `None` uses the rung-4 default of each account.
    pub candidate: Option<SessionForecast>,
    /// The gate's tunables.
    pub config: AdmissionConfig,
    /// The cap that applies while an account's gate is unavailable
    /// (`MAS-INV4`): `Some(n)` is
    /// `min(configured, n)`; `None` is the configured cap
    /// (`max-concurrent-per-account`). [`AdmissionInputs::new`] and both
    /// selection sites use `Some(`[`SHIPPED_MAX_CONCURRENT_PER_ACCOUNT`]`)`:
    /// an account whose binding window the gate cannot read is never above
    /// the shipped cap of 2 (`OD-10`, "the shipped cap of 2 stays as the
    /// no-telemetry fallback"; the manager's decision of 2026-11-15). An
    /// account with no window of 24 hours or less that is read now is
    /// decided by the weekly gate, under the configured cap (`OD-40`,
    /// `MAS-AREQ9`; [`crate::admission::concurrency_bound`]).
    pub no_telemetry_cap: Option<u32>,
}

impl AdmissionInputs {
    /// The inputs for a launch of `launch_class` with nothing calibrated, no
    /// closed-state row, no forecast and the spec's defaults.
    pub fn new(launch_class: LaunchClass) -> Self {
        Self {
            launch_class,
            calibrated_capacity: HashMap::new(),
            gate_states: HashMap::new(),
            candidate: None,
            config: AdmissionConfig::default(),
            no_telemetry_cap: Some(SHIPPED_MAX_CONCURRENT_PER_ACCOUNT),
        }
    }
}

/// How one placed slot passed stage 2 (`#mas-admission` § Observability:
/// `Admitted`, `Unavailable { why }`, `Overridden { overshoot }`). A denial
/// never places a slot, so it is not a slot outcome; the denied accounts are
/// in [`AdmittedSelection::denied`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SlotAdmission {
    /// The gate admitted the slot; `load` is the binding gate load.
    Admitted {
        /// `L_a` with the slot included (for the weekly gate, the projected
        /// consumption over the weekly budget).
        load: f64,
        /// The window that gated the slot (`MAS-INV31`).
        window: GatingWindow,
    },
    /// The gate could not decide; the slot was placed under the shipped cap
    /// (the smaller of the configured cap and 2).
    Unavailable {
        /// Why the gate could not decide.
        why: UnavailableReason,
        /// The window that would have gated the slot.
        window: GatingWindow,
    },
    /// No account passed and the launch is never refused: the slot was placed
    /// on the account with the lowest load (`five_hour_override`, or
    /// `weekly_override` when the weekly gate denied that account).
    Overridden {
        /// `L_a` of the account with the slot included.
        load: f64,
        /// `L_a - 1`: how far the projected spend exceeds the budget.
        overshoot: f64,
        /// The live sessions on the account before the slot (they would lose
        /// their caches if the account hits its limit).
        live_sessions: u32,
        /// When the account would admit the slot, milliseconds after now.
        eta_ms: Option<i64>,
        /// The window whose gate denied the account.
        window: GatingWindow,
    },
    /// No account could take the slot within its concurrency bound (the
    /// configured cap while its gate decides, the smaller of it and 2 while
    /// the gate is unavailable), none was refused by the gate, and the launch
    /// is never refused: the slot was placed above the bound of the account
    /// [`crate::selection::bound_exhausted_outcome`] chose (`cap_override`,
    /// the reasoned override of the fail-safe cap; the manager's answer of
    /// 2026-11-17).
    CapOverridden {
        /// The live sessions on the account before the slot.
        live_sessions: u32,
        /// The account's concurrency bound, which the slot goes above.
        bound: u32,
        /// The window that gates the account (`MAS-INV31`).
        window: GatingWindow,
    },
}

impl SlotAdmission {
    /// A stable identifier for logs and decision reasons: the 5-hour
    /// spellings are unchanged, and the weekly gate has its own.
    pub fn as_str(&self) -> &'static str {
        match (self, self.window()) {
            (Self::Admitted { .. }, GatingWindow::FiveHour) => "five_hour_admitted",
            (Self::Unavailable { .. }, GatingWindow::FiveHour) => "five_hour_unavailable",
            (Self::Overridden { .. }, GatingWindow::FiveHour) => "five_hour_override",
            (Self::Admitted { .. }, GatingWindow::Weekly) => "weekly_admitted",
            (Self::Unavailable { .. }, GatingWindow::Weekly) => "weekly_unavailable",
            (Self::Overridden { .. }, GatingWindow::Weekly) => "weekly_override",
            // The fail-safe cap is not a window's: one spelling for both.
            (Self::CapOverridden { .. }, _) => "cap_override",
        }
    }

    /// The window that gated (or would have gated) the slot.
    pub fn window(&self) -> GatingWindow {
        match self {
            Self::Admitted { window, .. }
            | Self::Unavailable { window, .. }
            | Self::Overridden { window, .. }
            | Self::CapOverridden { window, .. } => *window,
        }
    }

    /// The warning an override carries (`#mas-admission` § When no account
    /// passes): by how much the projected spend exceeds the capacity, how
    /// many live sessions share the account, and the earliest admission
    /// time; for a [`SlotAdmission::CapOverridden`], the account's cap and
    /// its live sessions. `None` for every other outcome.
    pub fn warning(&self) -> Option<String> {
        if let Self::CapOverridden {
            live_sessions,
            bound,
            ..
        } = self
        {
            return Some(format!(
                "no account can take another session within its concurrency cap: this account's \
                 cap is {bound} and {live_sessions} running session(s) share it, so this session \
                 goes above the cap"
            ));
        }
        let Self::Overridden {
            overshoot,
            live_sessions,
            eta_ms,
            window,
            ..
        } = self
        else {
            return None;
        };
        let percent = if overshoot.is_finite() {
            format!("{:.1}%", overshoot * 100.0)
        } else {
            "an unbounded share".to_string()
        };
        let eta = match eta_ms {
            Some(ms) => format!(
                "; it would admit in about {} min",
                ms.saturating_add(59_999) / 60_000
            ),
            None => String::new(),
        };
        let gate = match window {
            GatingWindow::FiveHour => "five-hour",
            GatingWindow::Weekly => "weekly",
        };
        Some(format!(
            "no account passes the {gate} admission gate: the projected spend is {percent} \
             over this account's remaining capacity, and {live_sessions} running session(s) \
             share it{eta}"
        ))
    }
}

/// A launch that waits: no account passed and the launch class is not
/// interactive (`Wait { eta, cause }` locally, `409
/// remote_proxy_admission_deferred` with `retry_after_ms` at the proxy host).
#[derive(Debug, Clone, PartialEq)]
pub struct AdmissionWait {
    /// The earliest an account the gate denied would admit the slot,
    /// milliseconds after now (at least 1): an upper bound on the wait.
    pub retry_after_ms: i64,
    /// The account that eta belongs to.
    pub account_name: String,
    /// Why: [`ADMISSION_DEFERRED_CAUSE`] when the account's 5-hour gate
    /// denied it, [`WEEKLY_ADMISSION_DEFERRED_CAUSE`] when its weekly gate did.
    pub cause: &'static str,
}

/// The `cause` of a wait that the five-hour gate decided.
pub const ADMISSION_DEFERRED_CAUSE: &str = "five_hour_admission";
/// The `cause` of a wait that the weekly gate decided (`MAS-AREQ9`).
pub const WEEKLY_ADMISSION_DEFERRED_CAUSE: &str = "weekly_admission";

/// The answer of [`crate::selection::select_assignments_admitted`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AdmittedSelection {
    /// One assignment per placed slot, in slot order.
    pub assignments: Vec<crate::selection::AccountAssignment>,
    /// How each placed slot passed stage 2, index-aligned with
    /// [`Self::assignments`].
    pub admissions: Vec<SlotAdmission>,
    /// Set when a slot could not be placed because nothing passed and the
    /// launch waits; the slots after it are not placed either.
    pub deferred: Option<AdmissionWait>,
    /// The accounts the gate denied for the first slot, with their load,
    /// including those also at their concurrency bound (manager decision
    /// 2026-11-16): never placed on except by an override, and never by a
    /// caller's fallback (`MAS-INV2`).
    pub denied: Vec<(String, f64)>,
    /// The window whose gate denied each account of [`Self::denied`],
    /// index-aligned with it (`MAS-AREQ9` Observation: refusals by window).
    pub denied_windows: Vec<GatingWindow>,
    /// The closed-state row of every account the gate decided on, as it
    /// stands after the call (`None`: open). The caller stores them.
    pub gate_states: Vec<(String, Option<GateStateRow>)>,
    /// The concurrency bound each candidate that passed the hard exclusions
    /// was held to for the first slot, in candidate order: the configured cap,
    /// or the shipped cap while its gate is unavailable
    /// ([`crate::admission::concurrency_bound`]; without the admission stage,
    /// the configured cap). Reported for the proxy's metrics (OBS-AREQ17: the
    /// reset-order outcome and the per-account cap in force); nothing in the
    /// selection reads it back.
    pub bounds: Vec<(String, u32)>,
    /// The gate's own decision on every account stage 2 tested for the first
    /// slot, in the order it tested them (`MAS-AREQ9` Observation, `MAS-CON1`):
    /// the window that gated it, the outcome and the terms it was decided
    /// on. The status surfaces show these, so what they print is what the
    /// gate decided, never a re-evaluation. Empty without the stage.
    pub evaluations: Vec<AccountEvaluation>,
}

/// The gate's decision on one account for the first slot of a selection
/// ([`AdmittedSelection::evaluations`]).
#[derive(Debug, Clone, PartialEq)]
pub struct AccountEvaluation {
    /// The account's registry name.
    pub account_name: String,
    /// The live sessions on it the decision counted (the candidate aside).
    pub live_sessions: u32,
    /// The decision [`crate::admission::admit`] returned.
    pub decision: AdmissionDecision,
}

/// The gate inputs of one account from its account-limits telemetry, and the
/// rung-4 default forecast of a session on it (`None` without a capacity).
///
/// - The account's 5-hour state is carried into the input, so the window
///   that gates it is derived from these readings at every decision
///   ([`gating_window`], `MAS-INV31`): nothing is stored to mark it.
/// - The 5-hour gate's window is the account-wide `rolling_5h` row, unless
///   the account's 5-hour limit is `absent` ([`admission_windows`],
///   `AL48-SEL`): the telemetry holds no other window of 24 hours or less.
/// - The weekly row is added after the 5-hour row for an account whose
///   5-hour limit is not `present`. It is the gated window of an `absent`
///   account, and of an `unknown` one with no `rolling_5h` row (its 5-hour
///   window is unreported): the weekly gate decides both (`MAS-AREQ9`; with
///   no weekly reading, or a stale one, it is unavailable and the shipped
///   cap applies). An `unknown` account with a `rolling_5h` row, read or
///   not, is gated on that row by the 5-hour gate (unread, it is
///   unavailable at the shipped cap). An account whose 5-hour limit
///   is `present` but has no `rolling_5h` row is not handed its weekly row:
///   its binding window exists and is unread, so it is `NoReading` at the
///   shipped cap (`MUT-118`).
/// - `C-hat` is the row's `requests_limit` when it reports counts; for a
///   percent-only row it is `calibrated_capacity` when given, else
///   [`PERCENT_WINDOW_CAPACITY`] (one point, one unit). With neither counts
///   nor a percentage there is no reading and no capacity.
/// - The reading's used share is `(limit - remaining) / limit` when the row
///   reports counts, else its `usage_percent`; with neither there is no
///   reading. A row at its limit (nothing remaining, or 100 %) is `limited`.
/// - Each of the `live_sessions` burns the rung-4 default `b_def` of the
///   gating window with an unbounded total and the default expected
///   duration, `n_cap` being the configured cap, so that on a fresh window
///   the 5-hour gate admits exactly the sessions that cap allows
///   (`#mas-burn`, `SEL-T-121`). For the weekly gate `b_def` is the same
///   formula over the weekly window (`n_cap` sessions running the whole week
///   spend `(1 - mu)` of it), in the weekly row's units. With no capacity
///   their burn is 0: the gate is unavailable before it reads them.
pub fn gate_input_from_limits(
    limits: &AccountLimits,
    live_sessions: u32,
    calibrated_capacity: Option<f64>,
    n_cap: u32,
    margin: f64,
) -> (AccountGateInput, Option<SessionForecast>) {
    let windows: Vec<GateWindow> = limits
        .rolling_5h
        .as_ref()
        .map(|rl| {
            gate_window(
                rl,
                WindowKind::Rolling5h,
                FIVE_HOUR_WINDOW_MS,
                calibrated_capacity,
            )
        })
        .into_iter()
        .collect();
    let mut windows = admission_windows(limits.five_hour_limit, windows);
    let five_hour_forecast = windows
        .iter()
        .find_map(|window| default_forecast(window.capacity?, window.length_ms, margin, n_cap));
    // The weekly row is the weekly gate's window for an account whose 5-hour
    // limit is not `present` and that reports no window of 24 hours or less
    // (`gating_window`). An account whose 5-hour limit is `present` has a
    // binding window by definition: with no `rolling_5h` row that window is
    // unread, so the weekly row is withheld and the gate is `NoReading` (the
    // shipped cap), never the weekly gate (`MUT-118`).
    if limits.five_hour_limit != FiveHourLimitState::Present {
        windows.extend(
            limits
                .weekly
                .as_ref()
                .map(|rl| gate_window(rl, WindowKind::Weekly, WEEKLY_WINDOW_MS, None)),
        );
    }
    let mut input = AccountGateInput {
        windows,
        live: Vec::new(),
        background_drain_per_hour: None,
        five_hour_limit: limits.five_hour_limit,
    };
    // The rung-4 default of the window that gates the account, in that
    // window's units.
    let forecast = match gating_window(&input) {
        GatingWindow::FiveHour => five_hour_forecast,
        GatingWindow::Weekly => input
            .windows
            .iter()
            .filter(|window| window.kind == WindowKind::Weekly)
            .find_map(|window| default_forecast(window.capacity?, window.length_ms, margin, n_cap)),
    };
    let live_burn = forecast.map_or(0.0, |f| f.burn_p90);
    input.live = (0..live_sessions)
        .map(|_| LiveSession {
            burn_per_hour: live_burn,
            spent: 0.0,
            total: None,
            remaining_ms: None,
        })
        .collect();
    (input, forecast)
}

/// The length of a weekly window whose row does not report one.
const WEEKLY_WINDOW_MS: i64 = 7 * 24 * 3_600_000;

/// The gate window of an account-wide row of `kind` (`rolling_5h`, or the
/// weekly row: the window of the weekly gate, and for the 5-hour gate only
/// a sign that the account is read), `default_length_ms` long when the row
/// does not report its length. A percent-only weekly row has capacity
/// [`PERCENT_WINDOW_CAPACITY`], as a percent-only 5-hour row does.
fn gate_window(
    rl: &RateLimitInfo,
    kind: WindowKind,
    default_length_ms: i64,
    calibrated_capacity: Option<f64>,
) -> GateWindow {
    let counts = match (rl.requests_limit, rl.requests_remaining) {
        (Some(limit), Some(remaining)) if limit > 0 => Some((limit, remaining.min(limit))),
        _ => None,
    };
    let capacity = match counts {
        Some((limit, _)) => Some(limit as f64),
        None if rl.usage_percent.is_some() => {
            Some(calibrated_capacity.unwrap_or(PERCENT_WINDOW_CAPACITY))
        }
        None => calibrated_capacity,
    };
    let used_percent = match counts {
        Some((limit, remaining)) => Some(100.0 * (limit - remaining) as f64 / limit as f64),
        None => rl.usage_percent.map(f64::from),
    };
    let readings = used_percent
        .map(|used_percent| WindowReading {
            observed_at_ms: rl.observed_at.timestamp_millis(),
            used_percent,
            limited: used_percent >= 100.0,
            reset_at_ms: rl.reset_at.map(|reset| reset.timestamp_millis()),
        })
        .into_iter()
        .collect();
    let length_ms = rl
        .window_seconds
        .filter(|seconds| *seconds > 0)
        .map_or(default_length_ms, |seconds| i64::from(seconds) * 1_000);
    GateWindow {
        kind,
        length_ms,
        // The providers' windows reset at an instant they report; a
        // reading without one is "none open" (`window_state`).
        reset_rule: ResetRule::Fixed,
        capacity,
        readings,
        first_request_after_reset_ms: None,
        served_since_reset: 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(secs, 0).expect("timestamp")
    }

    fn five_hour(limit: Option<u64>, remaining: Option<u64>, percent: Option<u8>) -> AccountLimits {
        AccountLimits {
            rolling_5h: Some(RateLimitInfo {
                requests_limit: limit,
                requests_remaining: remaining,
                usage_percent: percent,
                reset_at: Some(at(1_800_003_600)),
                observed_at: at(1_800_000_000),
                ..RateLimitInfo::default()
            }),
            ..AccountLimits::default()
        }
    }

    /// Counts give the capacity and the used share; a percent-only row has
    /// capacity 100 (points), or the caller's calibrated one when given;
    /// an absent 5-hour limit has no 5-hour window (AL48-SEL) and is gated
    /// on its weekly row (MAS-AREQ9); live sessions burn the rung-4 default
    /// of the gating window and the configured cap.
    #[test]
    fn gate_inputs_come_from_the_account_limits_telemetry() {
        let (input, forecast) =
            gate_input_from_limits(&five_hour(Some(1_000), Some(250), None), 3, None, 25, 0.15);
        assert_eq!(input.windows.len(), 1);
        assert_eq!(input.windows[0].capacity, Some(1_000.0));
        assert_eq!(input.windows[0].readings[0].used_percent, 75.0);
        assert_eq!(
            input.windows[0].readings[0].observed_at_ms,
            1_800_000_000_000
        );
        let burn = forecast.expect("rung 4").burn_p90;
        assert!(
            (burn - 0.85 * 1_000.0 / (5.0 * 25.0)).abs() < 1e-12,
            "{burn}"
        );
        assert_eq!(input.live.len(), 3);
        assert!(input.live.iter().all(|s| s.burn_per_hour == burn && s.total.is_none()));

        let (percent_only, none) =
            gate_input_from_limits(&five_hour(None, None, Some(40)), 1, None, 25, 0.15);
        // Operator ruling 2026-11-15: a percent-only window has C-hat = 100.
        assert_eq!(percent_only.windows[0].capacity, Some(100.0));
        assert_eq!(percent_only.windows[0].readings[0].used_percent, 40.0);
        let points = none.expect("rung 4 in points").burn_p90;
        assert!(
            (points - 0.85 * 100.0 / (5.0 * 25.0)).abs() < 1e-12,
            "{points}"
        );
        assert_eq!(percent_only.live[0].burn_per_hour, points);

        let (calibrated, some) =
            gate_input_from_limits(&five_hour(None, None, Some(40)), 0, Some(5_000.0), 2, 0.15);
        assert_eq!(calibrated.windows[0].capacity, Some(5_000.0));
        assert!(some.is_some());

        let absent = AccountLimits {
            five_hour_limit: FiveHourLimitState::Absent,
            ..five_hour(Some(1_000), Some(1_000), None)
        };
        let (input, forecast) = gate_input_from_limits(&absent, 0, None, 2, 0.15);
        assert!(input.windows.is_empty() && forecast.is_none());
        assert_eq!(gating_window(&input), GatingWindow::Weekly);
        // With its weekly row, an absent account is gated on it, and the
        // rung-4 default is that window's, in its units (points per hour).
        let verified = AccountLimits {
            weekly: Some(RateLimitInfo {
                usage_percent: Some(30),
                window_seconds: Some(7 * 86_400),
                observed_at: at(1_800_000_000),
                ..RateLimitInfo::default()
            }),
            ..absent.clone()
        };
        let (input, forecast) = gate_input_from_limits(&verified, 2, None, 25, 0.15);
        assert_eq!(input.five_hour_limit, FiveHourLimitState::Absent);
        assert_eq!(
            input.windows.iter().map(|w| w.kind).collect::<Vec<_>>(),
            [WindowKind::Weekly]
        );
        let weekly_burn = forecast.expect("rung 4 of the weekly window").burn_p90;
        assert!(
            (weekly_burn - 0.85 * 100.0 / (7.0 * 24.0 * 25.0)).abs() < 1e-12,
            "{weekly_burn}"
        );
        assert!(input.live.iter().all(|s| s.burn_per_hour == weekly_burn));

        let (spent, _) =
            gate_input_from_limits(&five_hour(Some(10), Some(0), None), 0, None, 2, 0.15);
        assert!(spent.windows[0].readings[0].limited);

        let nothing = AccountLimits {
            rolling_5h: Some(RateLimitInfo::default()),
            ..AccountLimits::default()
        };
        let (no_reading, forecast) = gate_input_from_limits(&nothing, 0, None, 2, 0.15);
        assert_eq!(no_reading.windows[0].capacity, None);
        assert!(no_reading.windows[0].readings.is_empty() && forecast.is_none());
    }

    /// The override's warning names the overshoot, the shared sessions and
    /// the eta; no other outcome warns.
    #[test]
    fn only_an_override_warns() {
        let warning = SlotAdmission::Overridden {
            load: 1.0588,
            overshoot: 0.0588,
            live_sessions: 2,
            eta_ms: Some(19 * 60_000 + 40_000),
            window: GatingWindow::FiveHour,
        }
        .warning()
        .expect("warning");
        assert!(
            warning.contains("5.9%") && warning.contains("2 running") && warning.contains("20 min")
        );
        assert!(
            warning.contains("five-hour admission gate"),
            "the 5-hour override keeps its text: {warning}"
        );
        assert!(
            SlotAdmission::Admitted {
                load: 0.5,
                window: GatingWindow::FiveHour
            }
            .warning()
            .is_none()
        );
        assert_eq!(LaunchClass::Scheduled.as_str(), "scheduled");
        assert!(LaunchClass::Interactive.is_interactive());
    }
}
