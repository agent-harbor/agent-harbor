// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The operator supply `O` (Balance-Model.md, Operator supply `O`;
//! Operator-Capacity.md).
//!
//! ```text
//! a     = attention_per_session      operator-seconds one session needs per session-hour
//! A_H   = (1/H) × Σ over the hours h of the horizon of p_present(h) × A_present
//! O_fit = A_H / a
//! O     = O_fit                                                  unless the verdict is overwhelmed
//! O     = min(O_fit, demand × target_response / present_latency_p50)   when it is
//! ```
//!
//! The model works in minutes, the unit the snapshot reports `a` and `A_H`
//! in; the ratio is the same.

use ah_rest_api_contract::fleet_balance::{OperatorBasis, OperatorVerdict};

use crate::ModelError;
use crate::config::{OperatorConfig, seconds};
use crate::inputs::{AttentionSignals, OperatorInput};

/// The operator supply and the numbers the snapshot's `operator` block
/// reports with it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OperatorSupply {
    /// `O` in sustainable sessions, at most `max-sessions`; `None` when the
    /// verdict is `unknown`, which is never counted as zero supply.
    pub supply: Option<f64>,
    /// `a`, operator minutes one session needs per session-hour.
    pub attention_per_session_minutes: f64,
    /// `A_H`, operator minutes available per hour over the horizon.
    pub attention_available_minutes_per_hour: f64,
    /// What `a` and `A_present` were computed from.
    pub basis: OperatorBasis,
    /// Whether `O` was limited by `max-sessions`.
    pub capped: bool,
}

/// Whether `presence_forecast` covers `horizon_hours` with probabilities,
/// which [`attention_available`] requires.
pub fn forecast_covers(presence_forecast: &[f64], horizon_hours: f64) -> bool {
    let hours_needed = horizon_hours.ceil() as usize;
    presence_forecast.len() >= hours_needed
        && presence_forecast.iter().take(hours_needed).all(|p| (0.0..=1.0).contains(p))
}

/// `A_H`: the mean over the horizon of the presence forecast times
/// `A_present`. Each hour of the horizon weighs 1, a partial last hour by its
/// fraction, so `A_H` is a per-hour figure for any horizon.
///
/// The forecast must cover the horizon and hold probabilities; anything else
/// is refused rather than guessed, because a missing hour read as "present"
/// or as "away" would move `O` either way.
pub fn attention_available(
    presence_forecast: &[f64],
    attention_per_present_hour_minutes: f64,
    horizon_hours: f64,
) -> Result<f64, ModelError> {
    let hours_needed = horizon_hours.ceil() as usize;
    if presence_forecast.len() < hours_needed {
        return Err(ModelError::input(
            "operator.presence_forecast",
            format!(
                "{} hours forecast for a horizon of {horizon_hours} hours",
                presence_forecast.len()
            ),
        ));
    }
    let mut sum = 0.0;
    for (h, p) in presence_forecast.iter().take(hours_needed).enumerate() {
        if !(0.0..=1.0).contains(p) {
            return Err(ModelError::input(
                "operator.presence_forecast",
                format!("hour {h}: {p} is not a probability"),
            ));
        }
        let weight = (horizon_hours - h as f64).min(1.0);
        sum += weight * p * attention_per_present_hour_minutes;
    }
    Ok(sum / horizon_hours)
}

/// The operator supply for `demand_sessions` (the running sessions plus the
/// sessions waiting on the operator, read only by the latency cap).
///
/// - **Basis.** Before `min-observed-hours` of present time both priors
///   apply (`attention-per-session-hour`, `attention-per-present-hour`) and
///   the basis is `priors`. The spec names the prior of `a` explicitly and
///   gives `A_present` a prior without saying when; the model reads the same
///   threshold for both, so one basis describes the whole computation. With
///   enough present time, attention signals give `measured`, and responses
///   alone give `responses_only`: `a` is items per session-hour times their
///   median handling time, and `A_present`, which only the attention signals
///   measure, keeps its prior.
/// - **The latency cap** applies when the verdict is `overwhelmed` and a
///   present latency median exists. The verdict can be `overwhelmed` from the
///   oldest wait alone, without the 3 responses a median needs; then there is
///   no latency to scale by, and `O` stays `O_fit`.
/// - **Unreadable signals** (negative or not a number) fall back to the
///   priors with the basis `priors`; a latency median that is not a positive
///   number applies no cap. A presence forecast that does not cover the
///   horizon or holds non-probabilities is an error here; the snapshot
///   reads such an operator as `unknown` before calling this.
/// - **No upper bound.** `O` is limited to `max-sessions` and `capped` says
///   so; `a = 0` makes `O_fit` infinite and so always capped. `A_H = 0` gives
///   0 whatever `a` is.
pub fn operator_supply(
    input: &OperatorInput,
    demand_sessions: f64,
    horizon_hours: f64,
    config: &OperatorConfig,
) -> Result<OperatorSupply, ModelError> {
    // An unknown verdict makes `O` unknown, "never counted as zero supply";
    // nothing about the operator is read then, so no forecast or attention
    // signal is needed. The block reports the priors as `a` and `A_H`, with
    // the basis `priors`, because they are numbers the schema requires and
    // they claim nothing measured.
    if input.verdict == OperatorVerdict::Unknown {
        return Ok(OperatorSupply {
            supply: None,
            attention_per_session_minutes: config.attention_per_session_hour_minutes,
            attention_available_minutes_per_hour: config.attention_per_present_hour_minutes,
            basis: OperatorBasis::Priors,
            capped: false,
        });
    }
    // A signal that is negative or not a number is no measurement: the
    // computation falls back to the priors, with the basis `priors`, rather
    // than abort the snapshot (FBAL-M2: a missing input is not guessed, and
    // the priors are the spec's own answer for "nothing measured").
    let ok = |v: f64| v.is_finite() && v >= 0.0;
    let priors = (
        config.attention_per_session_hour_minutes,
        config.attention_per_present_hour_minutes,
        OperatorBasis::Priors,
    );
    let observed = input.observed_present_hours;
    let (a, a_present, basis) = if !ok(observed) || observed < config.min_observed_hours {
        priors
    } else {
        match input.attention {
            AttentionSignals::Measured {
                attention_per_session_minutes: a,
                attention_per_present_hour_minutes: a_present,
            } if ok(a) && ok(a_present) => (a, a_present, OperatorBasis::Measured),
            AttentionSignals::ResponsesOnly {
                items_per_session_hour: items,
                median_handling_seconds: handling,
            } if ok(items) && ok(handling) => (
                items * handling / 60.0,
                config.attention_per_present_hour_minutes,
                OperatorBasis::ResponsesOnly,
            ),
            _ => priors,
        }
    };
    let a_h = attention_available(&input.presence_forecast, a_present, horizon_hours)?;

    let fit = if a_h <= 0.0 {
        0.0
    } else if a <= 0.0 {
        f64::INFINITY
    } else {
        a_h / a
    };
    let mut supply = fit;
    if input.verdict == OperatorVerdict::Overwhelmed {
        if let Some(p50) = input.present_latency_p50_seconds.filter(|p| p.is_finite() && *p > 0.0) {
            let target = seconds(config.target_response);
            supply = supply.min(demand_sessions.max(0.0) * target / p50);
        }
    }
    let capped = supply > config.max_sessions;
    if capped {
        supply = config.max_sessions;
    }
    // An unknown verdict has no supply, so nothing was capped.
    let known = input.verdict != OperatorVerdict::Unknown;
    Ok(OperatorSupply {
        supply: known.then_some(supply),
        attention_per_session_minutes: a,
        attention_available_minutes_per_hour: a_h,
        basis,
        capped: capped && known,
    })
}
