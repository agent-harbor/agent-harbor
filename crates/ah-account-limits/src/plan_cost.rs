// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dollar capacity `K` of one window of one account, for one model class
//! and speed mode (`specs/Credentials-Management.md` § "Plan cost and the
//! dollar capacity K", anchor `mas-plan-cost`; `specs/Account-Limits-Dashboard.md`
//! AL-AREQ12).
//!
//! `K` is the API-equivalent USD that one full window holds. It is estimated
//! from two things: a prior (the dated row of `plan-capacity-priors.toml`,
//! passed in as numbers) and a measurement, which regresses the account's
//! served API-equivalent dollars against the window's `used_percent` movement.
//! Background drain (usage outside Agent Harbor moves `used_percent` too) is
//! estimated from increments with no served traffic, subtracted from the
//! others, and increments it dominates are dropped and counted.
//!
//! An increment whose reading did not move is joined to the increments after
//! it until the reading moves (§ Plan cost, _Background drain_). A window read
//! in whole percent moves once per point, so most of its increments are still;
//! dropping them would keep only the increments that happened to cross a
//! point and read `K` too low, by the number of still readings per point.
//!
//! This module is pure: it takes readings and served usage as values and
//! performs no I/O. The join with the stores, and the loading of the priors,
//! are the callers'.

/// One day in milliseconds.
pub const DAY_MS: i64 = 86_400_000;
/// The 90% two-sided normal quantile (`e^{mu +- 1.645 sigma}`).
pub const Z90: f64 = 1.645;
/// The 99% two-sided normal quantile, the step test's band.
pub const Z99: f64 = 2.576;
/// Fewest usable increments a measurement needs (`specs/Credentials-Management.md`
/// § Plan cost: "fewer than 5 increments: no measurement term").
pub const MIN_INCREMENTS: usize = 5;
/// Fewest zero-traffic increments that establish a drain rate.
pub const MIN_IDLE_INCREMENTS: usize = 3;
/// Drain at or above this share of an increment's movement drops the increment.
pub const DRAIN_DOMINANCE: f64 = 0.5;
/// The measurement's state is `measured` when the prior's weight is below this.
pub const MEASURED_PRIOR_WEIGHT: f64 = 0.10;
/// Floor of the measurement's log-scale spread. A window whose increments agree
/// exactly would otherwise claim a certainty no measurement gives.
pub const MIN_LOG_SIGMA: f64 = 0.01;

/// One served request's API-equivalent cost, joined to its account's series.
#[derive(Debug, Clone, PartialEq)]
pub struct ServedUsage {
    /// When the request completed, Unix milliseconds.
    pub at_ms: i64,
    /// API-equivalent USD of the request (`request_cost(..).api_equivalent`).
    pub usd: f64,
    /// The model class (`opus`, `sol`, ...).
    pub class: String,
    /// The speed mode (`standard`, `fast`, ...).
    pub mode: String,
}

/// One reading of one window: its `used_percent` at a time, and its reset.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowReading {
    pub at_ms: i64,
    /// Used share, 0-100 (above 100 while a limit is exceeded).
    pub used_percent: f64,
    /// The window's absolute reset time, when known. A change between two
    /// readings means the window rolled over, and the increment is dropped.
    pub reset_at_ms: Option<i64>,
}

/// A prior for `K`: the 5th, 50th and 95th percentiles, API-equivalent USD.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Prior {
    pub low: f64,
    pub median: f64,
    pub high: f64,
}

/// How the estimate was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanState {
    /// No measurement term: the prior alone.
    Prior,
    /// The measurement carries at least 10% of the weight.
    Blended,
    /// The measurement carries more than 90% of the weight, or there is no prior.
    Measured,
}

impl PlanState {
    /// The spelling the listing and the JSON use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prior => "prior",
            Self::Blended => "blended",
            Self::Measured => "measured",
        }
    }
}

/// The measurement term on its own, before it is combined with the prior.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measurement {
    /// Theil-Sen estimate of `K`, API-equivalent USD.
    pub k_usd: f64,
    /// Its spread: the standard error of `K` in USD.
    pub spread_usd: f64,
    /// Its log-scale standard deviation (`spread_usd / k_usd`, floored).
    pub sigma: f64,
    /// Usable increments behind it.
    pub increments: usize,
}

/// A change of `K` the step test found: a provider changing a plan's limits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CapacityStep {
    /// The end of the first increment that started the new level.
    pub at_ms: i64,
    pub from_usd: f64,
    pub to_usd: f64,
}

/// What was left out of the fit, and why. Counts cover the whole history, so
/// the listing can say how much of the window record the estimate ignores.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Exclusions {
    /// The window rolled over (its reset changed, or its usage fell).
    pub reset: usize,
    /// Background drain made up at least half of the movement.
    pub drain_dominated: usize,
    /// Increments with no `used_percent` movement that were joined to the
    /// moving increment after them: not left out, but not spans of their own.
    pub joined: usize,
    /// Spans of still increments that a reset ended before the reading moved:
    /// their dollars have no movement to calibrate against.
    pub still_at_reset: usize,
    /// Two or more classes or modes were served in the same increment, so its
    /// movement cannot be assigned to one series.
    pub mixed: usize,
}

/// The estimate of `K` for one account, window, model class and mode.
#[derive(Debug, Clone, PartialEq)]
pub struct CapacityEstimate {
    pub state: PlanState,
    /// The point estimate `e^mu`, API-equivalent USD of one full window.
    pub k_usd: f64,
    /// The 90% interval `e^{mu +- 1.645 sigma}`: the prior's `(low, high)` when
    /// the state is `prior`.
    pub interval_90: (f64, f64),
    /// The measurement term, when there is one.
    pub measurement: Option<Measurement>,
    /// Usable window observations behind the measurement since the last step.
    pub observations: usize,
    /// The background drain rate, percentage points per hour, estimated from
    /// zero-traffic increments. `None` when there were too few to estimate it.
    pub drain_pct_per_hour: Option<f64>,
    pub exclusions: Exclusions,
    pub steps: Vec<CapacityStep>,
}

/// Switches of the fit. The defaults are the specified behaviour; turning
/// drain handling off exists so the tests can show what it is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FitOptions {
    /// Subtract the estimated drain and drop the increments it dominates.
    pub exclude_drain: bool,
}

impl Default for FitOptions {
    fn default() -> Self {
        Self {
            exclude_drain: true,
        }
    }
}

/// The estimate of `K` for the series `(class, mode)` of one account.
///
/// `readings` are one window's observations (any order), `served` the
/// account's served requests (any order). Returns `None` when there is neither
/// a prior nor a measurement term: "no calibration means capacity unknown".
pub fn estimate(
    prior: Option<Prior>,
    readings: &[WindowReading],
    served: &[ServedUsage],
    class: &str,
    mode: &str,
) -> Option<CapacityEstimate> {
    estimate_with(prior, readings, served, class, mode, FitOptions::default())
}

/// [`estimate`] with explicit [`FitOptions`].
pub fn estimate_with(
    prior: Option<Prior>,
    readings: &[WindowReading],
    served: &[ServedUsage],
    class: &str,
    mode: &str,
    options: FitOptions,
) -> Option<CapacityEstimate> {
    let mut readings = readings.to_vec();
    readings.sort_by_key(|reading| reading.at_ms);
    let mut served = served.to_vec();
    served.sort_by_key(|usage| usage.at_ms);

    let mut exclusions = Exclusions::default();
    let steps = increments(&readings, &served, class, mode, &mut exclusions);

    // Background drain: the movement of the raw increments (not the joined
    // spans) with no served traffic at all. Its median rate is the drain the
    // other increments carry.
    let idle: Vec<f64> = steps
        .iter()
        .filter_map(|step| match step {
            Step::Increment(inc) => Some(inc),
            Step::Reset => None,
        })
        .filter(|inc| inc.own_usd + inc.other_usd == 0.0)
        .map(|inc| inc.du / inc.dt_hours())
        .collect();
    let drain_pct_per_hour = (idle.len() >= MIN_IDLE_INCREMENTS).then(|| median(&idle));
    let drain_rate = drain_pct_per_hour.unwrap_or(0.0);

    // The spans the fit reads: each still increment joined to the ones after
    // it until the reading moves.
    let spans = join_still(steps, &mut exclusions);

    // The usable spans: this series' own traffic, no other series in the same
    // span, movement left after drain. Each gives beta = percentage points per
    // USD.
    let mut usable: Vec<UsableIncrement> = Vec::new();
    for inc in &spans {
        if inc.own_usd == 0.0 {
            // Another series' traffic (or none): not this series' calibration.
            continue;
        }
        if inc.other_usd > 0.0 {
            exclusions.mixed += 1;
            continue;
        }
        let drain = if options.exclude_drain {
            drain_rate * inc.dt_hours()
        } else {
            0.0
        };
        // A span always moved (`join_still`), and drain is never negative, so
        // a span drain does not dominate keeps a positive net movement.
        if options.exclude_drain && drain >= DRAIN_DOMINANCE * inc.du {
            exclusions.drain_dominated += 1;
            continue;
        }
        let net = inc.du - drain;
        usable.push(UsableIncrement {
            end_ms: inc.end_ms,
            beta: net / inc.own_usd,
        });
    }

    let (steps, segment_start) = find_steps(&usable);
    let segment = &usable[segment_start..];
    let measurement = measure(segment);

    let (state, k_usd, interval_90) = combine(prior, measurement)?;
    Some(CapacityEstimate {
        state,
        k_usd,
        interval_90,
        measurement,
        observations: segment.len(),
        drain_pct_per_hour,
        exclusions,
        steps,
    })
}

/// The cost of one request as a share of the plan: `plan cost = API-eq / K x
/// P_w`, where `P_w` is the plan's monthly price divided by the windows of the
/// kind in a month (`specs/Credentials-Management.md` § Plan cost).
pub fn plan_cost_usd(
    api_equivalent_usd: f64,
    k_usd: f64,
    plan_price_usd_month: f64,
    windows_per_month: f64,
) -> Option<f64> {
    let valid = k_usd > 0.0 && windows_per_month > 0.0 && plan_price_usd_month >= 0.0;
    if !valid {
        return None;
    }
    Some(api_equivalent_usd / k_usd * (plan_price_usd_month / windows_per_month))
}

/// One day's comparison of a window's movement with the account's served
/// usage: probe P10 (`specs/Credentials-Management.md` § Probe table). The
/// residual movement is what the served traffic does not explain: background
/// drain, if the estimate of `K` is right.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct P10Residual {
    /// Movement of `used_percent` over the readings' same-reset increments.
    pub movement_pct: f64,
    /// The percentage the served API-equivalent dollars take of `K`.
    pub served_pct: f64,
    /// `movement_pct - served_pct`.
    pub residual_pct: f64,
    /// The residual per hour over the hours the increments cover.
    pub residual_pct_per_hour: f64,
    /// Increments the comparison used.
    pub increments: usize,
}

/// The P10 comparison of one account's window over one day. `served` should
/// hold the account's requests of that day (all classes and modes: P10 compares
/// the whole window). `None` when `k_usd` is not positive or the readings give
/// no same-reset increment.
pub fn p10_residual(
    readings: &[WindowReading],
    served: &[ServedUsage],
    k_usd: f64,
) -> Option<P10Residual> {
    if !(k_usd.is_finite() && k_usd > 0.0) {
        return None;
    }
    let mut readings = readings.to_vec();
    readings.sort_by_key(|reading| reading.at_ms);
    let mut served = served.to_vec();
    served.sort_by_key(|usage| usage.at_ms);
    let (mut movement, mut usd, mut hours, mut increments) = (0.0, 0.0, 0.0, 0);
    for pair in readings.windows(2) {
        let (start, end) = (&pair[0], &pair[1]);
        let dt_ms = end.at_ms - start.at_ms;
        let rolled = start.reset_at_ms != end.reset_at_ms || end.used_percent < start.used_percent;
        if dt_ms <= 0 || rolled {
            continue;
        }
        let from = served.partition_point(|usage| usage.at_ms <= start.at_ms);
        let to = served.partition_point(|usage| usage.at_ms <= end.at_ms);
        usd += served[from..to].iter().map(|usage| usage.usd).sum::<f64>();
        movement += end.used_percent - start.used_percent;
        hours += dt_ms as f64 / 3_600_000.0;
        increments += 1;
    }
    if increments == 0 {
        return None;
    }
    let served_pct = usd / k_usd * 100.0;
    let residual_pct = movement - served_pct;
    Some(P10Residual {
        movement_pct: movement,
        served_pct,
        residual_pct,
        residual_pct_per_hour: residual_pct / hours,
        increments,
    })
}

/// The window's record between consecutive readings, in time order: an
/// increment, or a reset between two readings.
enum Step {
    Increment(Increment),
    Reset,
}

/// A window step between two readings (or, once joined, a span of them), with
/// the rest of the window's record.
struct Increment {
    end_ms: i64,
    dt_ms: i64,
    du: f64,
    own_usd: f64,
    other_usd: f64,
}

impl Increment {
    fn dt_hours(&self) -> f64 {
        self.dt_ms as f64 / 3_600_000.0
    }
}

/// An increment this series can calibrate against.
struct UsableIncrement {
    end_ms: i64,
    beta: f64,
}

/// Builds the increments between consecutive readings, with a [`Step::Reset`]
/// where the window rolled over. Served usage is summed over `(start, end]`,
/// so a request belongs to the increment it completed in.
fn increments(
    readings: &[WindowReading],
    served: &[ServedUsage],
    class: &str,
    mode: &str,
    exclusions: &mut Exclusions,
) -> Vec<Step> {
    let mut out = Vec::new();
    for pair in readings.windows(2) {
        let (start, end) = (&pair[0], &pair[1]);
        let dt_ms = end.at_ms - start.at_ms;
        if dt_ms <= 0 {
            continue;
        }
        let rolled = start.reset_at_ms != end.reset_at_ms || end.used_percent < start.used_percent;
        if rolled {
            exclusions.reset += 1;
            out.push(Step::Reset);
            continue;
        }
        let from = served.partition_point(|usage| usage.at_ms <= start.at_ms);
        let to = served.partition_point(|usage| usage.at_ms <= end.at_ms);
        let (mut own_usd, mut other_usd) = (0.0, 0.0);
        for usage in &served[from..to] {
            if usage.class == class && usage.mode == mode {
                own_usd += usage.usd;
            } else {
                other_usd += usage.usd;
            }
        }
        out.push(Step::Increment(Increment {
            end_ms: end.at_ms,
            dt_ms,
            du: end.used_percent - start.used_percent,
            own_usd,
            other_usd,
        }));
    }
    out
}

/// Joins each increment with no movement to the increments after it until the
/// reading moves (§ Plan cost, _Background drain_): the span keeps the first
/// increment's start (its `dt_ms` covers them all), ends with the moving one,
/// and carries the dollars served across it. A run of still increments that a
/// reset ends is left out and counted in `still_at_reset`; one still open at
/// the end of the record is left out uncounted, since its movement is yet to
/// come. Each still increment that becomes part of a span is counted in
/// `joined`.
fn join_still(steps: Vec<Step>, exclusions: &mut Exclusions) -> Vec<Increment> {
    let mut spans = Vec::new();
    let mut pending: Option<(Increment, usize)> = None;
    for step in steps {
        let inc = match step {
            Step::Increment(inc) => inc,
            Step::Reset => {
                if pending.take().is_some() {
                    exclusions.still_at_reset += 1;
                }
                continue;
            }
        };
        let (span, still) = match pending.take() {
            None => (inc, 0),
            Some((mut span, still)) => {
                span.end_ms = inc.end_ms;
                span.dt_ms += inc.dt_ms;
                span.du += inc.du;
                span.own_usd += inc.own_usd;
                span.other_usd += inc.other_usd;
                (span, still + 1)
            }
        };
        if span.du > 0.0 {
            exclusions.joined += still;
            spans.push(span);
        } else {
            // `still` counts the increments added after the run's first; when
            // the moving one closes the span, that equals its still ones.
            pending = Some((span, still));
        }
    }
    spans
}

/// The step test. A step is a full day of increments whose Theil-Sen `K` differs
/// from the segment before it by more than the 99% band of the two estimates'
/// combined log-scale spread (`Z99 x sqrt(sigma_segment^2 + sigma_day^2)`; each
/// estimate carries its own noise, so the segment's alone would flag noise).
/// Returns the steps, and the index of the first increment of the last segment.
fn find_steps(usable: &[UsableIncrement]) -> (Vec<CapacityStep>, usize) {
    let mut steps = Vec::new();
    let mut start = 0;
    for j in 1..usable.len() {
        let segment = &usable[start..j];
        let span_end = usable[j].end_ms + DAY_MS;
        // The day after the candidate's end must be on record: a run that ends
        // before a day has passed is not yet a step.
        let has_full_day = usable.last().is_some_and(|last| last.end_ms >= span_end);
        if !has_full_day || segment.len() < MIN_INCREMENTS {
            continue;
        }
        let span: Vec<f64> = usable[j..]
            .iter()
            .take_while(|inc| inc.end_ms <= span_end)
            .map(|inc| inc.beta)
            .collect();
        if span.len() < MIN_INCREMENTS {
            continue;
        }
        let seg_betas: Vec<f64> = segment.iter().map(|inc| inc.beta).collect();
        let (Some(seg), Some(day)) = (measure_betas(&seg_betas), measure_betas(&span)) else {
            continue;
        };
        let combined = (seg.sigma * seg.sigma + day.sigma * day.sigma).sqrt();
        if (day.k_usd.ln() - seg.k_usd.ln()).abs() > Z99 * combined {
            steps.push(CapacityStep {
                at_ms: usable[j].end_ms,
                from_usd: seg.k_usd,
                to_usd: day.k_usd,
            });
            start = j;
        }
    }
    (steps, start)
}

/// The measurement of a segment's increments.
fn measure(segment: &[UsableIncrement]) -> Option<Measurement> {
    let betas: Vec<f64> = segment.iter().map(|inc| inc.beta).collect();
    measure_betas(&betas)
}

/// Theil-Sen through the origin: the median of the increments' slopes
/// `beta_i = movement_i / served_i`, so `K = 100 / beta`. Its spread is the
/// standard error of that median, `1.2533 x sigma_beta / sqrt(n)`, with
/// `sigma_beta` the normal-consistent IQR, converted to `K` and to the log scale.
fn measure_betas(betas: &[f64]) -> Option<Measurement> {
    let n = betas.len();
    if n < MIN_INCREMENTS {
        return None;
    }
    let beta = median(betas);
    if beta.is_nan() || beta <= 0.0 {
        return None;
    }
    let mut sorted = betas.to_vec();
    sorted.sort_by(f64::total_cmp);
    let iqr = quantile_sorted(&sorted, 0.75) - quantile_sorted(&sorted, 0.25);
    let sigma_beta = iqr / 1.349;
    let se_beta = 1.2533 * sigma_beta / (n as f64).sqrt();
    let sigma = (se_beta / beta).max(MIN_LOG_SIGMA);
    let k_usd = 100.0 / beta;
    Some(Measurement {
        k_usd,
        spread_usd: k_usd * sigma,
        sigma,
        increments: n,
    })
}

/// The state, point estimate and 90% interval from the prior and the
/// measurement, by precision weighting in log space.
fn combine(
    prior: Option<Prior>,
    measurement: Option<Measurement>,
) -> Option<(PlanState, f64, (f64, f64))> {
    let prior_term = prior.map(|p| {
        let mu = p.median.ln();
        let sigma = (p.high.ln() - p.low.ln()) / (2.0 * Z90);
        (mu, sigma)
    });
    match (prior_term, measurement) {
        (None, None) => None,
        (Some((mu, sigma)), None) => Some(interval(PlanState::Prior, mu, sigma)),
        (None, Some(m)) => Some(interval(PlanState::Measured, m.k_usd.ln(), m.sigma)),
        (Some((mu0, sigma0)), Some(m)) => {
            let tau0 = 1.0 / (sigma0 * sigma0);
            let taum = 1.0 / (m.sigma * m.sigma);
            let mu = (mu0 * tau0 + m.k_usd.ln() * taum) / (tau0 + taum);
            let sigma = (1.0 / (tau0 + taum)).sqrt();
            let prior_weight = (sigma * sigma) / (sigma0 * sigma0);
            let state = if prior_weight < MEASURED_PRIOR_WEIGHT {
                PlanState::Measured
            } else {
                PlanState::Blended
            };
            Some(interval(state, mu, sigma))
        }
    }
}

fn interval(state: PlanState, mu: f64, sigma: f64) -> (PlanState, f64, (f64, f64)) {
    (
        state,
        mu.exp(),
        ((mu - Z90 * sigma).exp(), (mu + Z90 * sigma).exp()),
    )
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    quantile_sorted(&sorted, 0.5)
}

/// The linearly interpolated quantile of an ascending slice.
fn quantile_sorted(sorted: &[f64], q: f64) -> f64 {
    let position = q * (sorted.len() - 1) as f64;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    let fraction = position - lower as f64;
    sorted[lower] + (sorted[upper] - sorted[lower]) * fraction
}
