// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The window meter's weight per token kind, fitted from fleet data
//! (`specs/Credentials-Management.md` § Plan cost, "Mix rescale"; operator
//! decision of 2026-11-23; milestone M6c of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! A provider's subscription window moves with the tokens an account is
//! served, but not at their list prices: a cache read is cheap on the meter,
//! and how cheap is not published. This module estimates each kind's weight on
//! the meter, relative to uncached input, from the movement of one window kind
//! of many accounts of one provider and the tokens each account was served by
//! kind over the same increments.
//!
//! # The model
//!
//! For an increment `i` of account `a` (the span between two readings of the
//! same window instance), with `T_ik` the tokens of kind `k` served in it and
//! `Δu_i` the window's movement in percentage points after background drain:
//!
//! ```text
//! Δu_i = s_a · Σ_k w_k · T_ik        w_input = 1
//! ```
//!
//! `s_a` is the account's own scale (percentage points per input-equivalent
//! token: its capacity, which differs between accounts even on one plan) and
//! `w_k` the weights the provider's accounts share. The fit is least squares
//! over every usable increment of the pool, by Gauss-Newton from equal weights
//! and the scales they give. Because each account has its own scale, the weights are
//! separable only by how the mixes vary between the increments of each
//! account; accounts whose every increment has one mix, even if the mixes
//! differ between accounts, cannot tell a kind's weight from the account's
//! capacity. The fit measures that separation and refuses a pool that lacks
//! it ([`FitRefusal::NotSeparable`]).
//!
//! # Drain
//!
//! As in `crate::plan_cost`: per account, the drain rate is the median
//! `Δu/Δt` of increments with no served token (at least
//! [`plan_cost::MIN_IDLE_INCREMENTS`]); an increment with no movement, or
//! whose drain is at least [`plan_cost::DRAIN_DOMINANCE`] of its movement, is
//! dropped and counted; the rest have the drain subtracted.
//!
//! # Spread
//!
//! Each weight's spread is the half-width of its 90% bootstrap interval:
//! [`plan_cost::Z90`] times the standard deviation of the weight over
//! [`BOOTSTRAP_REPLICAS`] refits, each on the increments of every account
//! resampled with replacement within the account. The resampling sequence is
//! seeded ([`BOOTSTRAP_SEED`]), so a fit is reproducible.
//!
//! This module is pure: increments in, a fit or a refusal out. Reading the
//! fleet's series (Prometheus, through the recorded-series fixture) is
//! `ah_credentials::meter_fit`'s; the versioned weights the rescale reads are
//! in `ah_llm_cost::plan_priors`.

use std::collections::BTreeMap;

use crate::plan_cost::{self, DRAIN_DOMINANCE, MIN_IDLE_INCREMENTS, Z90};

/// A token kind the window meter is fitted on: the `direction` label of
/// `ah_llm_proxy_account_tokens_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TokenKind {
    /// Input neither read from nor written to a cache: the reference kind,
    /// whose weight is 1.
    Input,
    Output,
    CacheRead,
    /// Input written to a cache, every lifetime together.
    CacheCreation,
}

impl TokenKind {
    /// Every kind, in the order of [`KindTokens`].
    pub const ALL: [Self; 4] = [
        Self::Input,
        Self::Output,
        Self::CacheRead,
        Self::CacheCreation,
    ];

    /// The `direction` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
            Self::CacheRead => "cache_read",
            Self::CacheCreation => "cache_creation",
        }
    }

    /// The kind of a `direction` label value.
    pub fn from_direction(direction: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == direction)
    }

    /// The kind's index in a [`KindTokens`].
    pub fn index(self) -> usize {
        self as usize
    }
}

/// Tokens of each kind, indexed by [`TokenKind::index`].
pub type KindTokens = [f64; 4];

/// One increment of one account's window: its movement and the tokens it was
/// served over the same span.
#[derive(Debug, Clone, PartialEq)]
pub struct MeterIncrement {
    pub account: String,
    pub start_ms: i64,
    pub end_ms: i64,
    /// The window's movement, percentage points (utilization × 100).
    pub movement_pct: f64,
    pub tokens: KindTokens,
}

impl MeterIncrement {
    fn hours(&self) -> f64 {
        (self.end_ms - self.start_ms) as f64 / 3_600_000.0
    }

    fn served(&self) -> bool {
        self.tokens.iter().any(|count| *count > 0.0)
    }
}

/// Fewest usable increments a pool's fit needs.
pub const MIN_FIT_INCREMENTS: usize = 30;
/// Fewest accounts a pool's fit needs: the weights are the provider's, so
/// one account's traffic does not establish them.
pub const MIN_FIT_ACCOUNTS: usize = 2;
/// Fewest usable increments an account needs to take part (the fewest a
/// measurement of `K` needs, `plan_cost::MIN_INCREMENTS`). An account with
/// fewer is left out and counted.
pub const MIN_ACCOUNT_INCREMENTS: usize = plan_cost::MIN_INCREMENTS;
/// The smallest separation ([`MeterFit::separation`]) a fit is reported with.
/// One mix gives a separation of 0, and one whose kinds vary by 1% between
/// increments, as counting noise would, under 0.001; a fleet whose hourly
/// mixes vary by tens of percent per kind gives about 0.05.
pub const MIN_SEPARATION: f64 = 0.01;
/// Bootstrap refits behind each weight's spread.
pub const BOOTSTRAP_REPLICAS: usize = 200;
/// The seed of the bootstrap's resampling sequence.
pub const BOOTSTRAP_SEED: u64 = 0x6d65_7465_725f_7731;
/// Share of the bootstrap refits that must succeed for the spread to stand.
pub const MIN_REPLICA_SHARE: f64 = 0.9;
/// The least-squares fit stops when no weight or scale moves by more than this
/// share in one iteration.
const FIT_TOLERANCE: f64 = 1e-10;
const FIT_MAX_ITERATIONS: usize = 200;
/// How many times a step that does not lower the residuals is halved.
const STEP_HALVINGS: usize = 40;

/// One fitted weight, relative to uncached input.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KindWeight {
    pub weight: f64,
    /// The half-width of the 90% bootstrap interval (0 for the input kind,
    /// which is the reference).
    pub spread: f64,
}

/// One account's part in the fit.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountScale {
    pub account: String,
    /// Percentage points of the window per million input-equivalent tokens.
    pub pct_per_million: f64,
    /// Usable increments behind it.
    pub increments: usize,
    /// The account's background drain, percentage points per hour; `None`
    /// with too few idle increments to estimate it (then none is subtracted).
    pub drain_pct_per_hour: Option<f64>,
}

/// What was left out of the fit, and why.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FitExclusions {
    /// Increments with no served token: they estimate the drain.
    pub idle: usize,
    /// Served increments whose movement was drain for at least half.
    pub drain_dominated: usize,
    /// Served increments with no movement left after drain.
    pub no_movement: usize,
    /// Accounts with fewer than [`MIN_ACCOUNT_INCREMENTS`] usable increments.
    pub thin_accounts: usize,
}

/// A pool's fit: the weights of the kinds the pool was served, each with its
/// spread, and what it rests on.
#[derive(Debug, Clone, PartialEq)]
pub struct MeterFit {
    /// By [`TokenKind::index`]; `None` for a kind no increment was served.
    pub weights: [Option<KindWeight>; 4],
    pub accounts: Vec<AccountScale>,
    /// Usable increments behind the fit.
    pub increments: usize,
    /// The smallest singular value of the fit's column-normalised Jacobian:
    /// 0 when the mixes cannot tell the kinds from the accounts' scales, 1
    /// when every parameter moves the fit in its own direction.
    pub separation: f64,
    /// Root-mean-square of the fit's residuals, percentage points.
    pub rms_residual_pct: f64,
    /// Bootstrap refits that succeeded.
    pub replicas: usize,
    pub exclusions: FitExclusions,
}

impl MeterFit {
    /// The weight of `kind`, when the pool was served it.
    pub fn weight(&self, kind: TokenKind) -> Option<KindWeight> {
        self.weights[kind.index()]
    }

    /// The fit as a `[[meter_weights]]` entry of
    /// `crates/ah-llm-cost/data/plan-capacity-priors.toml` (the schema of
    /// `ah_llm_cost::plan_priors::MeterWeights`), for `provider`'s `window`
    /// kind, taking effect on `effective_from` (`YYYY-MM-DD`), with
    /// `fitted_from` naming the data. A kind without a weight is left out.
    /// Recording it is a reviewed change to that file: a new entry, never an
    /// edit of an older one.
    pub fn to_toml_entry(
        &self,
        provider: &str,
        window: &str,
        effective_from: &str,
        fitted_from: &str,
    ) -> String {
        let quoted = |text: &str| format!("{:?}", text);
        let mut entry = format!(
            "[[meter_weights]]\nprovider = {}\nwindow = {}\neffective_from = {}\n\
             fitted_from = {}\naccounts = {}\nincrements = {}\n",
            quoted(provider),
            quoted(window),
            quoted(effective_from),
            quoted(fitted_from),
            self.accounts.len(),
            self.increments,
        );
        for kind in TokenKind::ALL {
            if let Some(weight) = self.weight(kind) {
                entry.push_str(&format!(
                    "{} = {{ weight = {:?}, spread = {:?} }}\n",
                    kind.as_str(),
                    weight.weight,
                    weight.spread
                ));
            }
        }
        entry
    }
}

/// Why a pool's data give no weights. A refused fit is not reported: the
/// rescale keeps the prior unrescaled.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FitRefusal {
    #[error("{have} accounts with enough usable increments; a fit needs {need}")]
    TooFewAccounts { have: usize, need: usize },
    #[error("{have} usable increments; a fit needs {need}")]
    TooFewIncrements { have: usize, need: usize },
    #[error("no uncached input was served, so there is no reference kind")]
    NoInputServed,
    #[error(
        "the mixes cannot separate the kinds from the accounts' capacities: separation \
         {separation:.4}, a fit needs {need}"
    )]
    NotSeparable { separation: f64, need: f64 },
    #[error("the weight of {kind} fits below zero ({weight}): the data do not describe the meter")]
    NegativeWeight { kind: &'static str, weight: f64 },
    #[error("the least-squares fit did not settle")]
    DidNotConverge,
    #[error("{succeeded} of {replicas} bootstrap refits succeeded; the spread is not established")]
    Unstable { succeeded: usize, replicas: usize },
}

/// One account's usable increments: the movement left after drain, and the
/// tokens.
struct AccountRows {
    account: String,
    drain_pct_per_hour: Option<f64>,
    rows: Vec<(f64, KindTokens)>,
}

/// Fit the weights of one pool (one provider's window kind).
///
/// `increments` may come in any order and mix any accounts; each account's
/// drain is estimated from its own idle increments.
pub fn fit(increments: &[MeterIncrement]) -> Result<MeterFit, FitRefusal> {
    let mut exclusions = FitExclusions::default();
    let accounts = usable_rows(increments, &mut exclusions);
    let have_increments: usize = accounts.iter().map(|account| account.rows.len()).sum();
    if accounts.len() < MIN_FIT_ACCOUNTS {
        return Err(FitRefusal::TooFewAccounts {
            have: accounts.len(),
            need: MIN_FIT_ACCOUNTS,
        });
    }
    if have_increments < MIN_FIT_INCREMENTS {
        return Err(FitRefusal::TooFewIncrements {
            have: have_increments,
            need: MIN_FIT_INCREMENTS,
        });
    }
    // The kinds the pool was served; the others have no weight to fit.
    let served: Vec<TokenKind> = TokenKind::ALL
        .into_iter()
        .filter(|kind| {
            accounts
                .iter()
                .any(|account| account.rows.iter().any(|(_, tokens)| tokens[kind.index()] > 0.0))
        })
        .collect();
    if !served.contains(&TokenKind::Input) {
        return Err(FitRefusal::NoInputServed);
    }
    let data: Vec<&[(f64, KindTokens)]> =
        accounts.iter().map(|account| account.rows.as_slice()).collect();
    let Some((weights, scales)) = least_squares(&data, &served, None) else {
        // When the mixes cannot separate the kinds the weight step is
        // singular or never settles; the refusal says so, measured at the
        // starting weights, rather than only that the fit did not settle.
        let start = starting_weights(&served, None);
        let start_scales = scales_given(&data, &start).ok_or(FitRefusal::DidNotConverge)?;
        not_separable(separation(&data, &served, &start, &start_scales))?;
        return Err(FitRefusal::DidNotConverge);
    };
    let separation = separation(&data, &served, &weights, &scales);
    not_separable(separation)?;
    if let Some(kind) = served.iter().find(|kind| weights[kind.index()] < 0.0) {
        return Err(FitRefusal::NegativeWeight {
            kind: kind.as_str(),
            weight: weights[kind.index()],
        });
    }

    // The bootstrap: every account's increments resampled within the account.
    let mut random = SplitMix64(BOOTSTRAP_SEED);
    let mut replicas: Vec<KindTokens> = Vec::new();
    for _ in 0..BOOTSTRAP_REPLICAS {
        let resampled: Vec<Vec<(f64, KindTokens)>> = data
            .iter()
            .map(|rows| (0..rows.len()).map(|_| rows[random.below(rows.len())]).collect())
            .collect();
        let views: Vec<&[(f64, KindTokens)]> = resampled.iter().map(Vec::as_slice).collect();
        if let Some((replica, _)) = least_squares(&views, &served, Some(weights)) {
            replicas.push(replica);
        }
    }
    if (replicas.len() as f64) < MIN_REPLICA_SHARE * BOOTSTRAP_REPLICAS as f64 {
        return Err(FitRefusal::Unstable {
            succeeded: replicas.len(),
            replicas: BOOTSTRAP_REPLICAS,
        });
    }
    let mut fitted = [None; 4];
    for kind in &served {
        let at = kind.index();
        let spread = if *kind == TokenKind::Input {
            0.0
        } else {
            Z90 * standard_deviation(replicas.iter().map(|replica| replica[at]))
        };
        fitted[at] = Some(KindWeight {
            weight: weights[at],
            spread,
        });
    }

    let mut squares = 0.0;
    for (rows, scale) in data.iter().zip(&scales) {
        for (movement, tokens) in rows.iter() {
            let residual = movement - scale * dot(&weights, tokens);
            squares += residual * residual;
        }
    }
    Ok(MeterFit {
        weights: fitted,
        accounts: accounts
            .iter()
            .zip(&scales)
            .map(|(account, scale)| AccountScale {
                account: account.account.clone(),
                pct_per_million: scale * 1e6,
                increments: account.rows.len(),
                drain_pct_per_hour: account.drain_pct_per_hour,
            })
            .collect(),
        increments: have_increments,
        separation,
        rms_residual_pct: (squares / have_increments as f64).sqrt(),
        replicas: replicas.len(),
        exclusions,
    })
}

/// The refusal of a separation below [`MIN_SEPARATION`] (or not a number).
fn not_separable(separation: f64) -> Result<(), FitRefusal> {
    if separation.is_nan() || separation < MIN_SEPARATION {
        return Err(FitRefusal::NotSeparable {
            separation: if separation.is_nan() { 0.0 } else { separation },
            need: MIN_SEPARATION,
        });
    }
    Ok(())
}

/// The weights a least-squares fit starts from: `start` for the
/// served kinds, else 1; the input's is always 1, a kind not served 0.
fn starting_weights(served: &[TokenKind], start: Option<KindTokens>) -> KindTokens {
    let mut weights: KindTokens = [0.0; 4];
    for kind in served {
        weights[kind.index()] = start.map_or(1.0, |start| start[kind.index()]);
    }
    weights[TokenKind::Input.index()] = 1.0;
    weights
}

/// Each account's scale given the weights: a one-parameter least-squares
/// regression of its movements on its weighted tokens. `None` when an account
/// has no weighted tokens.
fn scales_given(data: &[&[(f64, KindTokens)]], weights: &KindTokens) -> Option<Vec<f64>> {
    data.iter()
        .map(|rows| {
            let (mut xy, mut xx) = (0.0, 0.0);
            for (movement, tokens) in rows.iter() {
                let x = dot(weights, tokens);
                xy += x * movement;
                xx += x * x;
            }
            (xx > 0.0).then(|| xy / xx)
        })
        .collect()
}

/// Each account's usable increments, with its drain subtracted; accounts with
/// too few are dropped and counted.
fn usable_rows(increments: &[MeterIncrement], exclusions: &mut FitExclusions) -> Vec<AccountRows> {
    let mut by_account: BTreeMap<&str, Vec<&MeterIncrement>> = BTreeMap::new();
    for increment in increments {
        if increment.end_ms > increment.start_ms
            && increment.movement_pct.is_finite()
            && increment.tokens.iter().all(|count| count.is_finite() && *count >= 0.0)
        {
            by_account.entry(increment.account.as_str()).or_default().push(increment);
        }
    }
    let mut accounts = Vec::new();
    for (account, mut increments) in by_account {
        increments.sort_by_key(|increment| increment.start_ms);
        let idle: Vec<f64> = increments
            .iter()
            .filter(|increment| !increment.served())
            .map(|increment| increment.movement_pct / increment.hours())
            .collect();
        exclusions.idle += idle.len();
        let drain_pct_per_hour =
            (idle.len() >= MIN_IDLE_INCREMENTS).then(|| plan_cost::median(&idle));
        let drain_rate = drain_pct_per_hour.unwrap_or(0.0);
        let mut rows = Vec::new();
        for increment in increments.iter().filter(|increment| increment.served()) {
            let drain = drain_rate * increment.hours();
            if increment.movement_pct <= 0.0 {
                exclusions.no_movement += 1;
                continue;
            }
            if drain >= DRAIN_DOMINANCE * increment.movement_pct {
                exclusions.drain_dominated += 1;
                continue;
            }
            let net = increment.movement_pct - drain;
            if net <= 0.0 {
                exclusions.no_movement += 1;
                continue;
            }
            rows.push((net, increment.tokens));
        }
        if rows.len() < MIN_ACCOUNT_INCREMENTS {
            exclusions.thin_accounts += 1;
            continue;
        }
        accounts.push(AccountRows {
            account: account.to_string(),
            drain_pct_per_hour,
            rows,
        });
    }
    accounts
}

fn dot(weights: &KindTokens, tokens: &KindTokens) -> f64 {
    weights.iter().zip(tokens).map(|(weight, count)| weight * count).sum()
}

/// The weights (by kind index; 0 for a kind not served) and the per-account
/// scales minimizing the squared residuals, by Gauss-Newton with step halving
/// from `start` (all weights 1 when `None`) and the scales those weights give
/// (Nocedal and Wright, _Numerical Optimization_, 2nd ed., § 10.3). `None` when
/// a step is singular or the iterations do not settle.
fn least_squares(
    data: &[&[(f64, KindTokens)]],
    served: &[TokenKind],
    start: Option<KindTokens>,
) -> Option<(KindTokens, Vec<f64>)> {
    let mut weights = starting_weights(served, start);
    let mut scales = scales_given(data, &weights)?;
    let free: Vec<usize> = served
        .iter()
        .filter(|kind| **kind != TokenKind::Input)
        .map(|kind| kind.index())
        .collect();
    let accounts = data.len();
    let size = accounts + free.len();
    let mut squares = squared_residuals(data, &weights, &scales);
    for _ in 0..FIT_MAX_ITERATIONS {
        // The normal equations of the linearized problem. Each row's
        // derivatives are non-zero only for its account's scale and the
        // free weights.
        let mut normal = vec![vec![0.0; size]; size];
        let mut gradient = vec![0.0; size];
        let mut entries: Vec<(usize, f64)> = Vec::with_capacity(1 + free.len());
        for (account, rows) in data.iter().enumerate() {
            let scale = scales[account];
            for (movement, tokens) in rows.iter() {
                let units = dot(&weights, tokens);
                let residual = movement - scale * units;
                entries.clear();
                entries.push((account, units));
                for (offset, &kind) in free.iter().enumerate() {
                    entries.push((accounts + offset, scale * tokens[kind]));
                }
                for &(row, derivative) in &entries {
                    gradient[row] += derivative * residual;
                    for &(column, other) in &entries {
                        normal[row][column] += derivative * other;
                    }
                }
            }
        }
        let step = solve_preconditioned(normal, gradient)?;
        let mut factor = 1.0;
        let mut accepted = None;
        for _ in 0..STEP_HALVINGS {
            let mut next_scales = scales.clone();
            for (scale, delta) in next_scales.iter_mut().zip(&step) {
                *scale += factor * delta;
            }
            let mut next_weights = weights;
            for (&kind, delta) in free.iter().zip(&step[accounts..]) {
                next_weights[kind] += factor * delta;
            }
            let next_squares = squared_residuals(data, &next_weights, &next_scales);
            if next_squares <= squares {
                accepted = Some((next_weights, next_scales, next_squares));
                break;
            }
            factor /= 2.0;
        }
        // No step lowers the residuals: the fit is at their minimum.
        let Some((next_weights, next_scales, next_squares)) = accepted else {
            return Some((weights, scales));
        };
        let moved = scales
            .iter()
            .zip(&next_scales)
            .chain(free.iter().map(|&kind| (&weights[kind], &next_weights[kind])))
            .fold(0.0_f64, |largest, (from, to)| {
                largest.max(relative_change(*from, *to))
            });
        (weights, scales, squares) = (next_weights, next_scales, next_squares);
        if moved < FIT_TOLERANCE {
            return Some((weights, scales));
        }
    }
    None
}

fn squared_residuals(data: &[&[(f64, KindTokens)]], weights: &KindTokens, scales: &[f64]) -> f64 {
    data.iter()
        .zip(scales)
        .flat_map(|(rows, scale)| {
            rows.iter().map(move |(movement, tokens)| {
                let residual = movement - scale * dot(weights, tokens);
                residual * residual
            })
        })
        .sum()
}

/// [`solve`] after scaling the system to a unit diagonal (Jacobi
/// preconditioning), since the scales and the weights differ by orders of
/// magnitude; `None` when a diagonal entry is 0 or the system is singular.
fn solve_preconditioned(mut matrix: Vec<Vec<f64>>, mut right: Vec<f64>) -> Option<Vec<f64>> {
    let diagonal: Vec<f64> = (0..right.len())
        .map(|index| {
            let value = matrix[index][index];
            (value > 0.0 && value.is_finite()).then(|| 1.0 / value.sqrt())
        })
        .collect::<Option<_>>()?;
    for (row, scale_row) in matrix.iter_mut().zip(&diagonal) {
        for (cell, scale_column) in row.iter_mut().zip(&diagonal) {
            *cell *= scale_row * scale_column;
        }
    }
    for (value, scale) in right.iter_mut().zip(&diagonal) {
        *value *= scale;
    }
    let solved = solve(matrix, right)?;
    Some(solved.iter().zip(&diagonal).map(|(value, scale)| value * scale).collect())
}

fn relative_change(from: f64, to: f64) -> f64 {
    let base = from.abs().max(to.abs());
    if base == 0.0 {
        0.0
    } else {
        (to - from).abs() / base
    }
}

/// Solves `matrix · x = right` by Gaussian elimination with partial pivoting;
/// `None` when the matrix is singular.
fn solve(mut matrix: Vec<Vec<f64>>, mut right: Vec<f64>) -> Option<Vec<f64>> {
    let size = right.len();
    let scale = matrix.iter().flatten().fold(0.0_f64, |largest, value| largest.max(value.abs()));
    if size == 0 {
        return Some(Vec::new());
    }
    if scale == 0.0 || !scale.is_finite() {
        return None;
    }
    for column in 0..size {
        let pivot = (column..size)
            .max_by(|&a, &b| matrix[a][column].abs().total_cmp(&matrix[b][column].abs()))?;
        if matrix[pivot][column].abs() <= scale * 1e-14 {
            return None;
        }
        matrix.swap(column, pivot);
        right.swap(column, pivot);
        let (upper, lower) = matrix.split_at_mut(column + 1);
        let pivot_row = &upper[column];
        let pivot_right = right[column];
        for (row, target) in lower.iter_mut().zip(right[column + 1..].iter_mut()) {
            let factor = row[column] / pivot_row[column];
            for (cell, above) in row[column..].iter_mut().zip(&pivot_row[column..]) {
                *cell -= factor * above;
            }
            *target -= factor * pivot_right;
        }
    }
    let mut solution = vec![0.0; size];
    for row in (0..size).rev() {
        let tail: f64 = (row + 1..size).map(|k| matrix[row][k] * solution[k]).sum();
        solution[row] = (right[row] - tail) / matrix[row][row];
    }
    solution.iter().all(|value| value.is_finite()).then_some(solution)
}

/// The smallest singular value of the fit's Jacobian with unit columns: one
/// column per account scale, one per free weight. One mix per account makes
/// every weight column a combination of the scale columns, and the value 0.
fn separation(
    data: &[&[(f64, KindTokens)]],
    served: &[TokenKind],
    weights: &KindTokens,
    scales: &[f64],
) -> f64 {
    let free: Vec<usize> = served
        .iter()
        .filter(|kind| **kind != TokenKind::Input)
        .map(|kind| kind.index())
        .collect();
    let parameters = data.len() + free.len();
    let mut columns: Vec<Vec<f64>> = vec![Vec::new(); parameters];
    for (account, rows) in data.iter().enumerate() {
        for (_, tokens) in rows.iter() {
            for (index, column) in columns.iter_mut().enumerate() {
                let value = if index < data.len() {
                    if index == account {
                        dot(weights, tokens)
                    } else {
                        0.0
                    }
                } else {
                    scales[account] * tokens[free[index - data.len()]]
                };
                column.push(value);
            }
        }
    }
    for column in &mut columns {
        let norm = column.iter().map(|value| value * value).sum::<f64>().sqrt();
        if norm == 0.0 {
            return 0.0;
        }
        column.iter_mut().for_each(|value| *value /= norm);
    }
    let mut gram = vec![vec![0.0; parameters]; parameters];
    for row in 0..parameters {
        for column in row..parameters {
            let product: f64 = columns[row].iter().zip(&columns[column]).map(|(a, b)| a * b).sum();
            gram[row][column] = product;
            gram[column][row] = product;
        }
    }
    smallest_eigenvalue(gram).max(0.0).sqrt()
}

/// The smallest eigenvalue of a symmetric matrix, by cyclic Jacobi rotations
/// (Golub and Van Loan, _Matrix Computations_, 4th ed., § 8.5).
fn smallest_eigenvalue(mut matrix: Vec<Vec<f64>>) -> f64 {
    let size = matrix.len();
    for _ in 0..100 {
        let off: f64 = (0..size)
            .flat_map(|row| (0..size).filter(move |column| *column != row).map(move |c| (row, c)))
            .map(|(row, column)| matrix[row][column] * matrix[row][column])
            .sum();
        if off < 1e-24 {
            break;
        }
        for p in 0..size {
            for q in p + 1..size {
                if matrix[p][q].abs() < 1e-300 {
                    continue;
                }
                let theta = (matrix[q][q] - matrix[p][p]) / (2.0 * matrix[p][q]);
                // `signum` of 0 is 1: equal diagonal entries rotate by 45°.
                let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
                let c = 1.0 / (t * t + 1.0).sqrt();
                let s = t * c;
                for row in matrix.iter_mut() {
                    let (kp, kq) = (row[p], row[q]);
                    row[p] = c * kp - s * kq;
                    row[q] = s * kp + c * kq;
                }
                let (row_p, row_q) = (matrix[p].clone(), matrix[q].clone());
                for (k, (pk, qk)) in row_p.iter().zip(&row_q).enumerate() {
                    matrix[p][k] = c * pk - s * qk;
                    matrix[q][k] = s * pk + c * qk;
                }
            }
        }
    }
    (0..size).map(|index| matrix[index][index]).fold(f64::INFINITY, f64::min)
}

fn standard_deviation(values: impl Iterator<Item = f64>) -> f64 {
    let values: Vec<f64> = values.collect();
    let n = values.len() as f64;
    if n < 2.0 {
        return 0.0;
    }
    let mean = values.iter().sum::<f64>() / n;
    (values.iter().map(|value| (value - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt()
}

/// SplitMix64 (Steele, Lea and Flood, "Fast splittable pseudorandom number
/// generators", OOPSLA 2014): the bootstrap's seeded resampling sequence.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A uniform index below `bound` (`bound > 0`).
    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solve_finds_the_solution_and_refuses_a_singular_system() {
        let solved = solve(vec![vec![2.0, 1.0], vec![1.0, 3.0]], vec![5.0, 10.0]).unwrap();
        assert!((solved[0] - 1.0).abs() < 1e-12 && (solved[1] - 3.0).abs() < 1e-12);
        assert!(solve(vec![vec![1.0, 2.0], vec![2.0, 4.0]], vec![1.0, 2.0]).is_none());
    }

    #[test]
    fn the_smallest_eigenvalue_of_a_known_matrix() {
        // Eigenvalues 1 and 3.
        let value = smallest_eigenvalue(vec![vec![2.0, 1.0], vec![1.0, 2.0]]);
        assert!((value - 1.0).abs() < 1e-12, "{value}");
        let singular = smallest_eigenvalue(vec![vec![1.0, 1.0], vec![1.0, 1.0]]);
        assert!(singular.abs() < 1e-12, "{singular}");
    }

    #[test]
    fn directions_round_trip() {
        for kind in TokenKind::ALL {
            assert_eq!(TokenKind::from_direction(kind.as_str()), Some(kind));
        }
        assert_eq!(TokenKind::from_direction("cache_write"), None);
    }
}
