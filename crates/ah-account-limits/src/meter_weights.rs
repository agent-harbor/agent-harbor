// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The window meter's weight per token kind, fitted from fleet data under
//! every hypothesis of how a provider meters its accounts
//! (`specs/Credentials-Management.md` § Plan cost, "Mix rescale"; operator
//! decisions of 2026-11-23 and 2026-11-29; milestone M6c of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! A provider's subscription window moves with the tokens an account is
//! served, but not at their list prices: a cache read is cheap on the meter,
//! and how cheap is not published. This module estimates each kind's weight on
//! the meter, relative to uncached input, from the movement of one window kind
//! of many accounts of one provider and the tokens each account was served by
//! kind over the same increments.
//!
//! # The hypotheses
//!
//! For an increment `i` (the span between two readings of one window
//! instance) of account `a`, with `T_ik` the tokens of kind `k` served in it,
//! `Δt_i` its length in hours and `Δu_i` the window's movement in percentage
//! points:
//!
//! ```text
//! Δu_i = s_g(i) · Σ_k w_h(i),k · T_ik + d_a · Δt_i + ε_i        w_·,input = 1
//! ```
//!
//! `s` is a capacity scale (percentage points per input-equivalent token),
//! `w` the weights, `d_a` the account's background drain (percentage points
//! per hour of use the proxy did not serve). The operator could not rule out
//! that providers treat individual accounts differently (2026-11-29), so no
//! grouping of `s` and `w` is assumed; each [`Hypothesis`] is one grouping,
//! and every one is fitted:
//!
//! | Hypothesis | Scale `s` per        | Weights `w` per | Nested in    |
//! | ---------- | -------------------- | --------------- | ------------ |
//! | `H1`       | account              | provider        | H3c, H3, H4  |
//! | `H2`       | plan                 | provider        | H1           |
//! | `H3`       | account              | account         | —            |
//! | `H3c`      | account              | plan (cohort)   | H3           |
//! | `H4`       | account and UTC day  | provider        | —            |
//!
//! An "account" is one account on one plan (a plan change starts a new one).
//! An account whose plan is unmapped is a group of its own wherever a
//! hypothesis groups by plan.
//!
//! # Fitting
//!
//! Each hypothesis is fitted by least squares (Levenberg-Marquardt with
//! Marquardt's diagonal scaling, Nocedal and Wright, _Numerical
//! Optimization_, 2nd ed., § 10.3), the scales eliminated by their Schur
//! complement (each increment has one scale, so their block of the normal
//! equations is diagonal). A fit that does not converge within
//! [`FitOptions::max_iterations`] is refused as [`FitRefusal::DidNotConverge`];
//! only a converged fit has its separation measured, and one below
//! [`MIN_SEPARATION`] is refused as [`FitRefusal::NotSeparable`].
//!
//! # Whole-percent readings
//!
//! No increment is dropped on its movement. Providers report utilization in
//! whole percent, so most short increments of a lightly used account read no
//! movement at all ("still"); dropping them, or the increments a drain
//! dominates, selects on the outcome and biases the fit. Instead every
//! increment is an observation, and the drain is a parameter of the fit
//! rather than a median subtracted first. A reading quantized to `q`
//! percentage points is the true utilization plus a rounding error within
//! `±q/2`; an increment's movement then carries the difference of two such
//! errors, which has mean 0 when the utilization's fractional part is spread
//! over the quantum (as it is once a window has moved more than a few quanta),
//! and which telescopes over consecutive increments, so least squares over
//! every increment is unbiased there and the quantization only adds noise
//! (variance `q²/6`). A window starts at 0, so the first increments of a
//! window that moves only a few quanta in all (a lightly used 5-hour window)
//! carry an error that depends on their movement and can bias the weights;
//! the spec's "Mix rescale, whole-percent readings" gives the size and what a
//! recorded 5-hour entry must state. [`PoolReport::whole_percent`] says
//! whether the pool's readings were whole percent.
//!
//! # Spread, comparison and verdict
//!
//! Each weight's spread is the half-width of its 90% bootstrap interval:
//! [`Z90`] times the weight's standard deviation over [`BOOTSTRAP_REPLICAS`]
//! refits, each on the increments resampled with replacement within every
//! scale group's increments of one account, from a fixed seed. A refit that
//! does not converge, or whose separation is below the threshold, is a failed
//! refit: it is left out of the spread and counted, and a fit with more than
//! one failed refit in ten is refused ([`FitRefusal::Unstable`]).
//!
//! The hypotheses are compared by the Bayesian information criterion
//! ([`HypothesisFit::bic`], Schwarz 1978): a hypothesis whose BIC exceeds the
//! lowest by more than [`BIC_REJECTION`] is rejected. The held-out error on a
//! deterministic split (every [`HELD_OUT_EVERY`]th increment of each account,
//! in time order) guards the choice: the hypothesis the BIC prefers is
//! reported as supported only when no other has a held-out error
//! significantly lower ([`HELD_OUT_Z`]). [`report`] fits them all and gives
//! the [`Verdict`].
//!
//! This module is pure: increments in, a report out. It records nothing:
//! weights are recorded only by a reviewed change to
//! `crates/ah-llm-cost/data/plan-capacity-priors.toml` naming the hypothesis
//! the evidence supports. Reading the fleet's series (Prometheus, through the
//! recorded-series fixture) is `ah_credentials::meter_fit`'s.

use std::collections::BTreeMap;

use crate::plan_cost::{self, Z90};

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

/// One way the provider may meter its accounts: how the capacity scales and
/// the weights are shared (the module's table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Hypothesis {
    /// `H1`: each account has its own scale; the weights are the provider's.
    AccountScale,
    /// `H2`: the accounts on one plan share a scale; the weights are the
    /// provider's.
    PlanScale,
    /// `H3`: each account has its own scale and its own weights.
    AccountWeights,
    /// `H3c`: each account has its own scale; the accounts on one plan (a
    /// provider cohort) share weights.
    CohortWeights,
    /// `H4`: each account's scale changes from one UTC day to the next; the
    /// weights are the provider's.
    DailyScale,
}

impl Hypothesis {
    /// Every hypothesis, in the order they are reported.
    pub const ALL: [Self; 5] = [
        Self::AccountScale,
        Self::PlanScale,
        Self::AccountWeights,
        Self::CohortWeights,
        Self::DailyScale,
    ];

    /// The hypothesis' name in the spec and in a `[[meter_weights]]` entry.
    pub fn id(self) -> &'static str {
        match self {
            Self::AccountScale => "H1",
            Self::PlanScale => "H2",
            Self::AccountWeights => "H3",
            Self::CohortWeights => "H3c",
            Self::DailyScale => "H4",
        }
    }

    /// The hypothesis named `id`.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|hypothesis| hypothesis.id() == id)
    }

    /// What the hypothesis says, in one line.
    pub fn statement(self) -> &'static str {
        match self {
            Self::AccountScale => {
                "a capacity scale per account, the weights shared by the provider"
            }
            Self::PlanScale => "a capacity scale per plan, the weights shared by the provider",
            Self::AccountWeights => "a capacity scale and weights per account",
            Self::CohortWeights => "a capacity scale per account, weights per plan cohort",
            Self::DailyScale => {
                "a capacity scale per account and UTC day, the weights shared by the provider"
            }
        }
    }

    /// Whether the weights are one set for every account of the provider, so
    /// that one `[[meter_weights]]` entry per provider and window states them.
    pub fn weights_shared_by_provider(self) -> bool {
        matches!(
            self,
            Self::AccountScale | Self::PlanScale | Self::DailyScale
        )
    }
}

/// One increment of one account's window: its movement and the tokens it was
/// served over the same span.
#[derive(Debug, Clone, PartialEq)]
pub struct MeterIncrement {
    pub account: String,
    /// The account's plan over the increment: the `plan` label of
    /// `ah_llm_proxy_account_tokens_total` (a priors `plan`, `claude-max`,
    /// say); `None` for `unmapped`.
    pub plan: Option<String>,
    pub start_ms: i64,
    pub end_ms: i64,
    /// The window's movement, percentage points (utilization × 100), as read:
    /// 0 for an increment whose readings did not move.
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

/// Fewest served increments a pool's fit needs.
pub const MIN_FIT_INCREMENTS: usize = 30;
/// Fewest accounts a pool's fit needs: the weights are the provider's, so
/// one account's traffic does not establish them.
pub const MIN_FIT_ACCOUNTS: usize = 2;
/// Fewest served increments an account needs to take part (the fewest a
/// measurement of `K` needs, `plan_cost::MIN_INCREMENTS`). An account with
/// fewer is left out and counted. It is also the fewest served increments of
/// one day group of [`Hypothesis::DailyScale`]: a day with fewer joins the
/// account's day group before it.
pub const MIN_ACCOUNT_INCREMENTS: usize = plan_cost::MIN_INCREMENTS;
/// The smallest separation ([`HypothesisFit::separation`]) a fit, and each
/// of its bootstrap refits, is accepted with. On the synthetic fleets of the
/// fit's tests (six accounts, three weeks of hours), one mix for every
/// account gives 0, and 0.0015 with 1% counting noise; accounts whose mixes
/// differ but never vary give 0.014 under a scale their plan shares (`H2`);
/// per-kind hourly variation of tens of percent gives 0.03 with weights per
/// account (`H3`) and 0.07 to 0.12 otherwise. The threshold sits about three
/// times above the noise and below the shared-scale case.
pub const MIN_SEPARATION: f64 = 0.005;
/// Bootstrap refits behind each weight's spread.
pub const BOOTSTRAP_REPLICAS: usize = 200;
/// The seed of the bootstrap's resampling sequence.
pub const BOOTSTRAP_SEED: u64 = 0x6d65_7465_725f_7731;
/// Share of the bootstrap refits that must succeed (converge, and stay
/// separable) for the spread to stand.
pub const MIN_REPLICA_SHARE: f64 = 0.9;
/// A hypothesis whose BIC exceeds the lowest by more than this is rejected:
/// a Bayes factor above e^5 ≈ 150, "very strong" evidence on Kass and
/// Raftery's scale ("Bayes factors", _JASA_ 90 (430), 1995, § 3.2).
pub const BIC_REJECTION: f64 = 10.0;
/// Every this-many-th increment of each account, in time order, is held out
/// of the fit that measures the held-out error.
pub const HELD_OUT_EVERY: usize = 5;
/// The one-sided 99% normal quantile: a paired difference of squared
/// held-out errors this many standard errors below 0 is significant.
pub const HELD_OUT_Z: f64 = 2.326;
/// Iterations a fit may take before it is refused as not converged.
pub const MAX_ITERATIONS: usize = 200;
/// A step that lowers the squared residuals by less than this share, taken
/// with little damping, ends the fit.
const CONVERGED_DECREASE: f64 = 1e-12;
/// A step that moves no parameter by more than this share ends the fit.
const CONVERGED_MOVE: f64 = 1e-10;
/// The damping a step must be taken with for a small decrease to end the fit.
const CONVERGED_DAMPING: f64 = 1.0;
/// The damping beyond which no step is tried: the fit is at a minimum.
const MAX_DAMPING: f64 = 1e12;
/// The fit has converged when the residuals are this close to orthogonal to
/// every column of the Jacobian (the cosine of their angle): moving along any
/// one parameter could then lower the squared residuals by no more than its
/// square, `1e-12` of them (Dennis and Schnabel, _Numerical Methods for
/// Unconstrained Optimization and Nonlinear Equations_, 1983, § 7.2; MINPACK's
/// `gtol`). It is what ends a fit in a valley of near-equal residuals, where a
/// pool that cannot separate the weights leaves the parameters free to drift.
const CONVERGED_GRADIENT: f64 = 1e-6;

/// What a fit may be tuned by. The recorded fits use [`FitOptions::default`];
/// the other values exist so that the refusals can be tested.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitOptions {
    /// [`MAX_ITERATIONS`].
    pub max_iterations: usize,
    /// [`MIN_SEPARATION`].
    pub min_separation: f64,
    /// [`BOOTSTRAP_REPLICAS`].
    pub bootstrap_replicas: usize,
}

impl Default for FitOptions {
    fn default() -> Self {
        Self {
            max_iterations: MAX_ITERATIONS,
            min_separation: MIN_SEPARATION,
            bootstrap_replicas: BOOTSTRAP_REPLICAS,
        }
    }
}

/// One fitted weight, relative to uncached input.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KindWeight {
    pub weight: f64,
    /// The half-width of the 90% bootstrap interval (0 for the input kind,
    /// which is the reference).
    pub spread: f64,
}

/// The weights of one weight group: the provider's (`H1`, `H2`, `H4`), an
/// account's (`H3`) or a plan cohort's (`H3c`).
#[derive(Debug, Clone, PartialEq)]
pub struct WeightGroup {
    /// `provider`, an account, or a plan.
    pub group: String,
    /// By [`TokenKind::index`]; `None` for a kind the group was never served.
    pub weights: [Option<KindWeight>; 4],
}

/// One capacity scale.
#[derive(Debug, Clone, PartialEq)]
pub struct ScaleGroup {
    /// An account, a plan, or an account from a day (`acct-1 from 2026-11-02`).
    pub group: String,
    /// Percentage points of the window per million input-equivalent tokens.
    pub pct_per_million: f64,
    /// Served increments behind it.
    pub increments: usize,
}

/// One account's fitted background drain.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountDrain {
    pub account: String,
    /// Percentage points per hour the window moved beyond the served tokens.
    pub pct_per_hour: f64,
}

/// How the bootstrap refits went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BootstrapCounts {
    pub replicas: usize,
    /// Refits behind the spread.
    pub used: usize,
    /// Refits that did not converge.
    pub not_converged: usize,
    /// Refits that converged with a separation below the threshold.
    pub not_separable: usize,
}

/// The error of a fit on the increments it was not fitted on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeldOut {
    pub increments: usize,
    /// Root-mean-square error, percentage points.
    pub rmse_pct: f64,
}

/// What was left out of a pool's fits, and why.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FitExclusions {
    /// Increments with no span, a movement that is not a number, or a token
    /// count below 0.
    pub invalid: usize,
    /// Accounts with fewer than [`MIN_ACCOUNT_INCREMENTS`] served increments.
    pub thin_accounts: usize,
}

/// One hypothesis fitted to a pool.
#[derive(Debug, Clone, PartialEq)]
pub struct HypothesisFit {
    pub hypothesis: Hypothesis,
    pub weights: Vec<WeightGroup>,
    pub scales: Vec<ScaleGroup>,
    pub drains: Vec<AccountDrain>,
    /// Free parameters: scales, weights other than input's, drains.
    pub parameters: usize,
    /// Increments behind the fit, idle ones included.
    pub increments: usize,
    /// The smallest singular value of the fit's Jacobian columns of the
    /// weights and drains, each scaled to unit length, after projecting out
    /// the scale columns, at the converged solution: 0 when the mixes cannot
    /// tell a weight from a scale, 1 when every weight and drain moves the
    /// fit in a direction no scale can.
    pub separation: f64,
    /// Root-mean-square of the residuals, percentage points.
    pub rms_residual_pct: f64,
    /// `n · ln(RSS / n) + parameters · ln n`, the Gaussian log-likelihood's
    /// Schwarz criterion; lower is better.
    pub bic: f64,
    /// `None` when the fit on the held-in increments did not converge or
    /// lost a parameter's every increment.
    pub held_out: Option<HeldOut>,
    pub bootstrap: BootstrapCounts,
    pub iterations: usize,
    /// The held-out residuals, for the paired comparison.
    held_out_residuals: Vec<f64>,
}

impl HypothesisFit {
    /// The weight of `kind` under a hypothesis whose weights the provider's
    /// accounts share; `None` otherwise or for a kind never served.
    pub fn weight(&self, kind: TokenKind) -> Option<KindWeight> {
        if !self.hypothesis.weights_shared_by_provider() {
            return None;
        }
        self.weights.first()?.weights[kind.index()]
    }

    /// The fit's weights as a `[[meter_weights]]` entry of
    /// `crates/ah-llm-cost/data/plan-capacity-priors.toml` (the schema of
    /// `ah_llm_cost::plan_priors::MeterWeights`) for `provider`'s `window`
    /// kind, taking effect on `effective_from` (`YYYY-MM-DD`), `fitted_from`
    /// naming the data and `evidence` the comparison that supports the
    /// hypothesis. `None` for a hypothesis whose weights differ between the
    /// provider's accounts, which one entry cannot state. Recording it is a
    /// reviewed change to that file: a new entry, never an edit of an older
    /// one.
    pub fn to_toml_entry(
        &self,
        provider: &str,
        window: &str,
        effective_from: &str,
        fitted_from: &str,
        evidence: &str,
    ) -> Option<String> {
        if !self.hypothesis.weights_shared_by_provider() {
            return None;
        }
        let quoted = |text: &str| format!("{text:?}");
        let accounts: std::collections::BTreeSet<&str> =
            self.drains.iter().map(|drain| drain.account.as_str()).collect();
        let mut entry = format!(
            "[[meter_weights]]\nprovider = {}\nwindow = {}\neffective_from = {}\n\
             hypothesis = {}\nevidence = {}\nfitted_from = {}\naccounts = {}\nincrements = {}\n",
            quoted(provider),
            quoted(window),
            quoted(effective_from),
            quoted(self.hypothesis.id()),
            quoted(evidence),
            quoted(fitted_from),
            accounts.len(),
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
        Some(entry)
    }
}

/// Why a pool, or one hypothesis on it, gives no weights. A refused fit is
/// not reported with weights.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FitRefusal {
    #[error("{have} accounts with enough served increments; a fit needs {need}")]
    TooFewAccounts { have: usize, need: usize },
    #[error("{have} served increments; a fit needs {need}")]
    TooFewIncrements { have: usize, need: usize },
    #[error("no uncached input was served in {group}, so it has no reference kind")]
    NoInputServed { group: String },
    #[error(
        "the mixes cannot separate the weights from the capacity scales: separation \
         {separation:.4} at the converged fit, a fit needs {need}"
    )]
    NotSeparable { separation: f64, need: f64 },
    #[error("the least-squares fit did not converge in {iterations} iterations")]
    DidNotConverge { iterations: usize },
    #[error(
        "the weight of {kind} in {group} fits below zero ({weight}): the data do not describe \
         the meter"
    )]
    NegativeWeight {
        group: String,
        kind: &'static str,
        weight: f64,
    },
    #[error(
        "{used} of {replicas} bootstrap refits succeeded ({not_converged} did not converge, \
         {not_separable} fell below the separation threshold); the spread is not established"
    )]
    Unstable {
        used: usize,
        replicas: usize,
        not_converged: usize,
        not_separable: usize,
    },
}

/// Where a hypothesis stands after the comparison.
#[derive(Debug, Clone, PartialEq)]
pub enum Standing {
    /// Its BIC is more than [`BIC_REJECTION`] above the lowest.
    Rejected { delta_bic: f64 },
    /// Its BIC is within [`BIC_REJECTION`] of the lowest.
    NotRejected { delta_bic: f64 },
    /// It has no converged, separable fit, so the data neither support nor
    /// reject it.
    NotFitted,
}

/// One hypothesis' fit and standing in a [`PoolReport`].
#[derive(Debug, Clone, PartialEq)]
pub struct HypothesisResult {
    pub hypothesis: Hypothesis,
    /// The fit, or why it has none. A fit refused as
    /// [`FitRefusal::Unstable`] was converged and separable and is still
    /// compared: its [`Standing`] is its BIC's.
    pub fit: Result<HypothesisFit, FitRefusal>,
    pub standing: Standing,
    /// The paired difference of its squared held-out errors and those of the
    /// hypothesis with the lowest BIC, in standard errors: positive when its
    /// held-out error is larger. `None` when either has no held-out error.
    pub held_out_z: Option<f64>,
}

/// Why a [`Verdict`] supports no one hypothesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Undecided {
    /// More than one hypothesis has a BIC within [`BIC_REJECTION`] of the
    /// lowest.
    WithinBic,
    /// A hypothesis could not be fitted, so it is not ruled out.
    NotFitted,
    /// Another hypothesis has a significantly lower held-out error than the
    /// one the BIC prefers, or the preferred one has none.
    HeldOutDisagrees,
}

/// What a pool's data say about the hypotheses.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Every hypothesis was compared, every other one is rejected, and the
    /// held-out error agrees. Its weights can be recorded only when its fit
    /// is not refused ([`PoolReport::draft_entry`]).
    Supported(Hypothesis),
    /// The data do not tell these hypotheses apart (or rule them out).
    CannotDistinguish {
        hypotheses: Vec<Hypothesis>,
        reason: Undecided,
    },
}

/// Every hypothesis fitted to one pool, compared.
#[derive(Debug, Clone, PartialEq)]
pub struct PoolReport {
    /// Accounts behind the fits.
    pub accounts: usize,
    /// Increments behind the fits, idle ones included.
    pub increments: usize,
    pub exclusions: FitExclusions,
    /// Every reading the pool's movements come from was a whole percent.
    pub whole_percent: bool,
    /// In [`Hypothesis::ALL`] order.
    pub results: Vec<HypothesisResult>,
    pub verdict: Verdict,
}

impl PoolReport {
    /// The result of `hypothesis`.
    pub fn result(&self, hypothesis: Hypothesis) -> &HypothesisResult {
        self.results
            .iter()
            .find(|result| result.hypothesis == hypothesis)
            .expect("every hypothesis is reported")
    }

    /// The comparison in one line: each hypothesis' ΔBIC and held-out error,
    /// or why it was not fitted, and the verdict. It is the `evidence` of an
    /// entry recorded from this report.
    pub fn evidence(&self) -> String {
        let parts: Vec<String> = self
            .results
            .iter()
            .map(|result| match (&result.fit, &result.standing) {
                (
                    Ok(fit),
                    Standing::Rejected { delta_bic } | Standing::NotRejected { delta_bic },
                ) => {
                    let held_out = fit.held_out.map_or_else(
                        || "no held-out".to_string(),
                        |held| format!("held-out RMSE {:.4} pp", held.rmse_pct),
                    );
                    format!(
                        "{} dBIC {:.1}{} ({held_out})",
                        result.hypothesis.id(),
                        delta_bic,
                        if matches!(result.standing, Standing::Rejected { .. }) {
                            " rejected"
                        } else {
                            ""
                        }
                    )
                }
                (
                    Err(refusal),
                    Standing::Rejected { delta_bic } | Standing::NotRejected { delta_bic },
                ) => {
                    format!(
                        "{} dBIC {:.1}{} (weights refused: {refusal})",
                        result.hypothesis.id(),
                        delta_bic,
                        if matches!(result.standing, Standing::Rejected { .. }) {
                            " rejected"
                        } else {
                            ""
                        }
                    )
                }
                (Err(refusal), Standing::NotFitted) => {
                    format!("{} not fitted: {refusal}", result.hypothesis.id())
                }
                (Ok(_), Standing::NotFitted) => format!("{} not compared", result.hypothesis.id()),
            })
            .collect();
        let verdict = match &self.verdict {
            Verdict::Supported(hypothesis) => format!("supported: {}", hypothesis.id()),
            Verdict::CannotDistinguish { hypotheses, reason } => format!(
                "cannot distinguish {} ({reason:?})",
                hypotheses
                    .iter()
                    .map(|hypothesis| hypothesis.id())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        format!(
            "{} accounts, {} increments; {}; {verdict}",
            self.accounts,
            self.increments,
            parts.join("; ")
        )
    }

    /// The `[[meter_weights]]` entry a reviewed change could record from this
    /// report: only when the verdict supports a hypothesis whose weights the
    /// provider's accounts share.
    pub fn draft_entry(
        &self,
        provider: &str,
        window: &str,
        effective_from: &str,
        fitted_from: &str,
    ) -> Option<String> {
        let Verdict::Supported(hypothesis) = self.verdict else {
            return None;
        };
        let fit = self.result(hypothesis).fit.as_ref().ok()?;
        fit.to_toml_entry(
            provider,
            window,
            effective_from,
            fitted_from,
            &self.evidence(),
        )
    }
}

/// Fit every hypothesis to one pool (one provider's window kind) and compare
/// them. Refused as a whole only when the pool is short of the minimum data;
/// a hypothesis that cannot be fitted is reported as such.
pub fn report(
    increments: &[MeterIncrement],
    options: FitOptions,
) -> Result<PoolReport, FitRefusal> {
    let pool = Pool::new(increments)?;
    // The converged, separable fits are compared whether or not their
    // bootstrap was stable: an unstable spread says the weights cannot be
    // recorded, not that the hypothesis fits the data worse.
    let fits: Vec<(Hypothesis, Result<HypothesisFit, FitRefusal>)> = Hypothesis::ALL
        .into_iter()
        .map(|hypothesis| (hypothesis, pool.fit(hypothesis, options)))
        .collect();
    // The fitted hypothesis with the lowest BIC, its BIC and its held-out
    // residuals, against which every other is compared.
    let best: Option<(Hypothesis, f64, Vec<f64>)> = fits
        .iter()
        .filter_map(|(hypothesis, fit)| fit.as_ref().ok().map(|fit| (*hypothesis, fit)))
        .min_by(|(_, a), (_, b)| a.bic.total_cmp(&b.bic))
        .map(|(hypothesis, fit)| (hypothesis, fit.bic, fit.held_out_residuals.clone()));
    let mut results = Vec::with_capacity(fits.len());
    for (hypothesis, fit) in fits {
        let (standing, held_out_z) = match (&fit, &best) {
            (Ok(fit), Some((_, best_bic, best_residuals))) => {
                let delta_bic = fit.bic - best_bic;
                let standing = if delta_bic > BIC_REJECTION {
                    Standing::Rejected { delta_bic }
                } else {
                    Standing::NotRejected { delta_bic }
                };
                (standing, paired_z(&fit.held_out_residuals, best_residuals))
            }
            _ => (Standing::NotFitted, None),
        };
        results.push(HypothesisResult {
            hypothesis,
            fit: fit.and_then(|fit| stable(fit, options)),
            standing,
            held_out_z,
        });
    }
    let verdict = verdict(&results, best.map(|(hypothesis, ..)| hypothesis));
    Ok(PoolReport {
        accounts: pool.units.len(),
        increments: pool.rows.len(),
        exclusions: pool.exclusions,
        whole_percent: pool.whole_percent,
        results,
        verdict,
    })
}

/// Fit one hypothesis to one pool.
pub fn fit(
    increments: &[MeterIncrement],
    hypothesis: Hypothesis,
    options: FitOptions,
) -> Result<HypothesisFit, FitRefusal> {
    stable(Pool::new(increments)?.fit(hypothesis, options)?, options)
}

/// `fit`, unless more than one bootstrap refit in ten failed (did not
/// converge, or fell below the separation threshold): its spread is then not
/// established, and its weights are refused.
fn stable(fit: HypothesisFit, options: FitOptions) -> Result<HypothesisFit, FitRefusal> {
    let counts = fit.bootstrap;
    if (counts.used as f64) < MIN_REPLICA_SHARE * options.bootstrap_replicas as f64 {
        return Err(FitRefusal::Unstable {
            used: counts.used,
            replicas: counts.replicas,
            not_converged: counts.not_converged,
            not_separable: counts.not_separable,
        });
    }
    Ok(fit)
}

/// The verdict of the compared `results`, `best` the fitted hypothesis with
/// the lowest BIC.
fn verdict(results: &[HypothesisResult], best: Option<Hypothesis>) -> Verdict {
    let not_fitted: Vec<Hypothesis> = results
        .iter()
        .filter(|result| result.standing == Standing::NotFitted)
        .map(|result| result.hypothesis)
        .collect();
    let survivors: Vec<Hypothesis> = results
        .iter()
        .filter(|result| matches!(result.standing, Standing::NotRejected { .. }))
        .map(|result| result.hypothesis)
        .collect();
    let undecided = |mut hypotheses: Vec<Hypothesis>, reason| {
        hypotheses.sort();
        hypotheses.dedup();
        Verdict::CannotDistinguish { hypotheses, reason }
    };
    let Some(best) = best else {
        return undecided(not_fitted, Undecided::NotFitted);
    };
    if !not_fitted.is_empty() {
        return undecided([survivors, not_fitted].concat(), Undecided::NotFitted);
    }
    if survivors.len() > 1 {
        return undecided(survivors, Undecided::WithinBic);
    }
    // The held-out error must not contradict the BIC's choice: the chosen
    // hypothesis has one, and no other's is significantly lower.
    let best_has_held_out = results
        .iter()
        .any(|result| result.hypothesis == best && result.held_out_z.is_some());
    let lower: Vec<Hypothesis> = results
        .iter()
        .filter(|result| result.held_out_z.is_some_and(|z| z < -HELD_OUT_Z))
        .map(|result| result.hypothesis)
        .collect();
    if !best_has_held_out || !lower.is_empty() {
        return undecided([vec![best], lower].concat(), Undecided::HeldOutDisagrees);
    }
    Verdict::Supported(best)
}

/// The paired difference of the squared residuals `of` and `against` (same
/// held-out increments, same order), in standard errors of its mean; `None`
/// when either is empty or their lengths differ.
fn paired_z(of: &[f64], against: &[f64]) -> Option<f64> {
    if of.is_empty() || of.len() != against.len() {
        return None;
    }
    let differences: Vec<f64> = of.iter().zip(against).map(|(a, b)| a * a - b * b).collect();
    let n = differences.len() as f64;
    let mean = differences.iter().sum::<f64>() / n;
    let deviation = standard_deviation(differences.iter().copied());
    if deviation == 0.0 {
        return Some(if mean == 0.0 {
            0.0
        } else {
            mean.signum() * f64::INFINITY
        });
    }
    Some(mean / (deviation / n.sqrt()))
}

// ---------------------------------------------------------------------------
// The pool and its layouts
// ---------------------------------------------------------------------------

/// One account on one plan.
#[derive(Debug, Clone)]
struct Unit {
    account: String,
    plan: Option<String>,
}

impl Unit {
    fn label(&self) -> String {
        match &self.plan {
            Some(plan) => format!("{} ({plan})", self.account),
            None => self.account.clone(),
        }
    }
}

/// One usable increment.
#[derive(Debug, Clone, Copy)]
struct Row {
    movement: f64,
    tokens: KindTokens,
    hours: f64,
    unit: usize,
    /// The UTC day it started on.
    day: i64,
    served: bool,
    held_out: bool,
}

/// A pool's usable increments, grouped by account, in time order within each.
struct Pool {
    units: Vec<Unit>,
    rows: Vec<Row>,
    exclusions: FitExclusions,
    whole_percent: bool,
}

/// How one hypothesis groups the pool's parameters.
struct Layout {
    /// Per row: its scale group, weight group and bootstrap stratum.
    scale_of: Vec<usize>,
    weights_of: Vec<usize>,
    stratum_of: Vec<usize>,
    scale_names: Vec<String>,
    weight_names: Vec<String>,
    /// Per weight group: the kinds other than input it was served, whose
    /// weights are free parameters, and where they start in the parameter
    /// vector of the weights and drains.
    free: Vec<Vec<usize>>,
    offsets: Vec<usize>,
    free_total: usize,
    units: usize,
}

impl Layout {
    /// Parameters other than the scales: the free weights and the drains.
    fn others(&self) -> usize {
        self.free_total + self.units
    }
}

impl Pool {
    fn new(increments: &[MeterIncrement]) -> Result<Self, FitRefusal> {
        let mut exclusions = FitExclusions::default();
        let mut by_unit: BTreeMap<(&str, Option<&str>), Vec<&MeterIncrement>> = BTreeMap::new();
        for increment in increments {
            let valid = increment.end_ms > increment.start_ms
                && increment.movement_pct.is_finite()
                && increment.tokens.iter().all(|count| count.is_finite() && *count >= 0.0);
            if !valid {
                exclusions.invalid += 1;
                continue;
            }
            by_unit
                .entry((increment.account.as_str(), increment.plan.as_deref()))
                .or_default()
                .push(increment);
        }
        let mut units = Vec::new();
        let mut rows = Vec::new();
        for ((account, plan), mut increments) in by_unit {
            if increments.iter().filter(|increment| increment.served()).count()
                < MIN_ACCOUNT_INCREMENTS
            {
                exclusions.thin_accounts += 1;
                continue;
            }
            increments.sort_by_key(|increment| increment.start_ms);
            let unit = units.len();
            units.push(Unit {
                account: account.to_string(),
                plan: plan.map(str::to_string),
            });
            for (position, increment) in increments.into_iter().enumerate() {
                rows.push(Row {
                    movement: increment.movement_pct,
                    tokens: increment.tokens,
                    hours: increment.hours(),
                    unit,
                    day: increment.start_ms.div_euclid(86_400_000),
                    served: increment.served(),
                    held_out: position % HELD_OUT_EVERY == HELD_OUT_EVERY - 1,
                });
            }
        }
        if units.len() < MIN_FIT_ACCOUNTS {
            return Err(FitRefusal::TooFewAccounts {
                have: units.len(),
                need: MIN_FIT_ACCOUNTS,
            });
        }
        let served = rows.iter().filter(|row| row.served).count();
        if served < MIN_FIT_INCREMENTS {
            return Err(FitRefusal::TooFewIncrements {
                have: served,
                need: MIN_FIT_INCREMENTS,
            });
        }
        if !rows.iter().any(|row| row.tokens[TokenKind::Input.index()] > 0.0) {
            return Err(FitRefusal::NoInputServed {
                group: "the pool".to_string(),
            });
        }
        let whole_percent =
            rows.iter().all(|row| (row.movement - row.movement.round()).abs() < 1e-6);
        Ok(Self {
            units,
            rows,
            exclusions,
            whole_percent,
        })
    }

    /// The groups `hypothesis` gives the rows.
    fn layout(&self, hypothesis: Hypothesis) -> Result<Layout, FitRefusal> {
        let plan_or_unit = |unit: usize| match &self.units[unit].plan {
            Some(plan) => format!("plan {plan}"),
            None => self.units[unit].label(),
        };
        let unit_label = |unit: usize| self.units[unit].label();
        let scale_keys: Vec<String> = match hypothesis {
            Hypothesis::AccountScale | Hypothesis::AccountWeights | Hypothesis::CohortWeights => {
                self.rows.iter().map(|row| unit_label(row.unit)).collect()
            }
            Hypothesis::PlanScale => self.rows.iter().map(|row| plan_or_unit(row.unit)).collect(),
            Hypothesis::DailyScale => self.day_groups(),
        };
        let weight_keys: Vec<String> = match hypothesis {
            Hypothesis::AccountScale | Hypothesis::PlanScale | Hypothesis::DailyScale => {
                vec!["provider".to_string(); self.rows.len()]
            }
            Hypothesis::AccountWeights => {
                self.rows.iter().map(|row| unit_label(row.unit)).collect()
            }
            Hypothesis::CohortWeights => {
                self.rows.iter().map(|row| plan_or_unit(row.unit)).collect()
            }
        };
        let (scale_of, scale_names) = index(&scale_keys);
        let (weights_of, weight_names) = index(&weight_keys);
        // A day group of `H4` is one account's: its stratum is the group. The
        // other hypotheses resample within each account.
        let stratum_of = if hypothesis == Hypothesis::DailyScale {
            scale_of.clone()
        } else {
            self.rows.iter().map(|row| row.unit).collect()
        };
        let mut served_kinds = vec![[false; 4]; weight_names.len()];
        for (row, group) in self.rows.iter().zip(&weights_of) {
            for kind in TokenKind::ALL {
                served_kinds[*group][kind.index()] |= row.tokens[kind.index()] > 0.0;
            }
        }
        let mut free = Vec::with_capacity(weight_names.len());
        let mut offsets = Vec::with_capacity(weight_names.len());
        let mut free_total = 0;
        for (group, kinds) in served_kinds.iter().enumerate() {
            if !kinds[TokenKind::Input.index()] {
                return Err(FitRefusal::NoInputServed {
                    group: weight_names[group].clone(),
                });
            }
            let group_free: Vec<usize> = TokenKind::ALL
                .into_iter()
                .filter(|kind| *kind != TokenKind::Input && kinds[kind.index()])
                .map(TokenKind::index)
                .collect();
            offsets.push(free_total);
            free_total += group_free.len();
            free.push(group_free);
        }
        Ok(Layout {
            scale_of,
            weights_of,
            stratum_of,
            scale_names,
            weight_names,
            free,
            offsets,
            free_total,
            units: self.units.len(),
        })
    }

    /// The day group of every row under [`Hypothesis::DailyScale`]: one per
    /// account and UTC day with at least [`MIN_ACCOUNT_INCREMENTS`] served
    /// increments, a day with fewer joining the account's group before it
    /// (the first such days, the group after them).
    fn day_groups(&self) -> Vec<String> {
        let mut keys = vec![String::new(); self.rows.len()];
        let mut start = 0;
        while start < self.rows.len() {
            let unit = self.rows[start].unit;
            let end = (start..self.rows.len())
                .find(|at| self.rows[*at].unit != unit)
                .unwrap_or(self.rows.len());
            let mut served_per_day: BTreeMap<i64, usize> = BTreeMap::new();
            for row in &self.rows[start..end] {
                *served_per_day.entry(row.day).or_insert(0) += usize::from(row.served);
            }
            // The day each day's group starts on.
            let mut group_of_day: BTreeMap<i64, i64> = BTreeMap::new();
            let mut current: Option<i64> = None;
            let mut leading = Vec::new();
            for (day, served) in &served_per_day {
                if *served >= MIN_ACCOUNT_INCREMENTS {
                    current = Some(*day);
                    for early in leading.drain(..) {
                        group_of_day.insert(early, *day);
                    }
                    group_of_day.insert(*day, *day);
                } else if let Some(group) = current {
                    group_of_day.insert(*day, group);
                } else {
                    leading.push(*day);
                }
            }
            // No day reached the minimum: one group for the account.
            let first = *served_per_day.keys().next().unwrap_or(&0);
            for early in leading {
                group_of_day.insert(early, first);
            }
            let label = self.units[unit].label();
            for (row, key) in self.rows[start..end].iter().zip(&mut keys[start..end]) {
                let day = group_of_day[&row.day];
                let date = chrono::DateTime::from_timestamp(day * 86_400, 0)
                    .map_or_else(|| day.to_string(), |at| at.date_naive().to_string());
                *key = format!("{label} from {date}");
            }
            start = end;
        }
        keys
    }

    /// The fit of `hypothesis`, or why it has none. A fit whose bootstrap
    /// refits failed too often is returned too (with its counts): it was
    /// converged and separable, so it can be compared; [`stable`] refuses
    /// its weights.
    fn fit(
        &self,
        hypothesis: Hypothesis,
        options: FitOptions,
    ) -> Result<HypothesisFit, FitRefusal> {
        let layout = self.layout(hypothesis)?;
        let all: Vec<usize> = (0..self.rows.len()).collect();
        let problem = Problem {
            rows: &self.rows,
            layout: &layout,
        };
        let start = problem.initial(&all, None).ok_or(FitRefusal::NotSeparable {
            separation: 0.0,
            need: options.min_separation,
        })?;
        let solution =
            problem
                .solve(&all, start, options.max_iterations)
                .map_err(|error| match error {
                    SolveError::Structural => FitRefusal::NotSeparable {
                        separation: 0.0,
                        need: options.min_separation,
                    },
                    SolveError::NotConverged { iterations } => {
                        FitRefusal::DidNotConverge { iterations }
                    }
                })?;
        let separation = solution.normal.separation();
        if separation.is_nan() || separation < options.min_separation {
            return Err(FitRefusal::NotSeparable {
                separation: if separation.is_nan() { 0.0 } else { separation },
                need: options.min_separation,
            });
        }
        let params = &solution.params;
        for (group, kinds) in layout.free.iter().enumerate() {
            for &kind in kinds {
                let weight = params.weights[group][kind];
                if weight < 0.0 {
                    return Err(FitRefusal::NegativeWeight {
                        group: layout.weight_names[group].clone(),
                        kind: TokenKind::ALL[kind].as_str(),
                        weight,
                    });
                }
            }
        }

        // The bootstrap: the rows resampled within each stratum.
        let mut strata: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (row, stratum) in layout.stratum_of.iter().enumerate() {
            strata.entry(*stratum).or_default().push(row);
        }
        let mut random = SplitMix64(BOOTSTRAP_SEED);
        let mut counts = BootstrapCounts {
            replicas: options.bootstrap_replicas,
            ..BootstrapCounts::default()
        };
        let mut replicas: Vec<Vec<KindTokens>> = Vec::new();
        let mut resampled = Vec::with_capacity(self.rows.len());
        for _ in 0..options.bootstrap_replicas {
            resampled.clear();
            for rows in strata.values() {
                resampled.extend((0..rows.len()).map(|_| rows[random.below(rows.len())]));
            }
            match problem.solve(&resampled, params.clone(), options.max_iterations) {
                Ok(refit) if refit.normal.separation() >= options.min_separation => {
                    counts.used += 1;
                    replicas.push(refit.params.weights);
                }
                Ok(_) | Err(SolveError::Structural) => counts.not_separable += 1,
                Err(SolveError::NotConverged { .. }) => counts.not_converged += 1,
            }
        }
        let weights = layout
            .weight_names
            .iter()
            .enumerate()
            .map(|(group, name)| {
                let mut fitted = [None; 4];
                fitted[TokenKind::Input.index()] = Some(KindWeight {
                    weight: 1.0,
                    spread: 0.0,
                });
                for &kind in &layout.free[group] {
                    fitted[kind] = Some(KindWeight {
                        weight: params.weights[group][kind],
                        spread: Z90
                            * standard_deviation(
                                replicas.iter().map(|replica| replica[group][kind]),
                            ),
                    });
                }
                WeightGroup {
                    group: name.clone(),
                    weights: fitted,
                }
            })
            .collect();

        // The held-out error: the fit on the held-in rows, from the full
        // fit's solution, evaluated on the rows held out.
        let held_in: Vec<usize> =
            all.iter().copied().filter(|row| !self.rows[*row].held_out).collect();
        let held_out_rows: Vec<usize> =
            all.iter().copied().filter(|row| self.rows[*row].held_out).collect();
        let held_out_residuals =
            match problem.solve(&held_in, params.clone(), options.max_iterations) {
                Ok(held) if !held_out_rows.is_empty() => {
                    held_out_rows.iter().map(|row| problem.residual(*row, &held.params)).collect()
                }
                _ => Vec::new(),
            };
        let held_out = (!held_out_residuals.is_empty()).then(|| HeldOut {
            increments: held_out_residuals.len(),
            rmse_pct: (held_out_residuals.iter().map(|e| e * e).sum::<f64>()
                / held_out_residuals.len() as f64)
                .sqrt(),
        });

        let n = self.rows.len() as f64;
        let rss = problem.squared_residuals(&all, params);
        let parameters = layout.scale_names.len() + layout.others();
        let mut scale_increments = vec![0; layout.scale_names.len()];
        for (row, group) in self.rows.iter().zip(&layout.scale_of) {
            scale_increments[*group] += usize::from(row.served);
        }
        Ok(HypothesisFit {
            hypothesis,
            weights,
            scales: layout
                .scale_names
                .iter()
                .zip(&params.scales)
                .zip(scale_increments)
                .map(|((name, scale), increments)| ScaleGroup {
                    group: name.clone(),
                    pct_per_million: scale * 1e6,
                    increments,
                })
                .collect(),
            drains: self
                .units
                .iter()
                .zip(&params.drains)
                .map(|(unit, drain)| AccountDrain {
                    account: unit.label(),
                    pct_per_hour: *drain,
                })
                .collect(),
            parameters,
            increments: self.rows.len(),
            separation,
            rms_residual_pct: (rss / n).sqrt(),
            bic: n * (rss.max(f64::MIN_POSITIVE) / n).ln() + parameters as f64 * n.ln(),
            held_out,
            bootstrap: counts,
            iterations: solution.iterations,
            held_out_residuals,
        })
    }
}

/// Each distinct key's index, in order of first appearance, and the keys.
fn index(keys: &[String]) -> (Vec<usize>, Vec<String>) {
    let mut names: Vec<String> = Vec::new();
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let indices = keys
        .iter()
        .map(|key| {
            *seen.entry(key.as_str()).or_insert_with(|| {
                names.push(key.clone());
                names.len() - 1
            })
        })
        .collect();
    (indices, names)
}

// ---------------------------------------------------------------------------
// Least squares
// ---------------------------------------------------------------------------

/// The parameters of one layout.
#[derive(Debug, Clone)]
struct Params {
    scales: Vec<f64>,
    /// Per weight group, by kind: 1 for input, 0 for a kind not served.
    weights: Vec<KindTokens>,
    drains: Vec<f64>,
}

/// The normal equations of the linearized problem at one point, the scales'
/// block diagonal: `[D C; Cᵀ E] [δs; δo] = [gs; go]`, `o` the free weights
/// then the drains.
struct Normal {
    d: Vec<f64>,
    /// `scales × others`, row-major.
    c: Vec<f64>,
    /// `others × others`, row-major.
    e: Vec<f64>,
    gs: Vec<f64>,
    go: Vec<f64>,
    others: usize,
}

impl Normal {
    /// Whether a parameter has no increment that moves it.
    fn structural(&self) -> bool {
        self.d.iter().any(|value| !(*value > 0.0 && value.is_finite()))
            || (0..self.others).any(|at| {
                let value = self.e[at * self.others + at];
                !(value > 0.0 && value.is_finite())
            })
    }

    /// Whether the residuals, `squares` their sum of squares, are within
    /// [`CONVERGED_GRADIENT`] of orthogonal to every column of the Jacobian.
    fn orthogonal(&self, squares: f64) -> bool {
        if squares <= 0.0 {
            return true;
        }
        let residual = squares.sqrt();
        let scales = self.d.iter().zip(&self.gs);
        let others = (0..self.others).map(|at| (&self.e[at * self.others + at], &self.go[at]));
        scales.chain(others).all(|(diagonal, gradient)| {
            gradient.abs() <= CONVERGED_GRADIENT * diagonal.sqrt() * residual
        })
    }

    /// The Levenberg-Marquardt step with damping `lambda` (each diagonal
    /// entry times `1 + lambda`), by the Schur complement of the scales;
    /// `None` when the reduced system is singular.
    fn step(&self, lambda: f64) -> Option<(Vec<f64>, Vec<f64>)> {
        let others = self.others;
        let damped: Vec<f64> = self.d.iter().map(|value| value * (1.0 + lambda)).collect();
        let mut reduced = self.e.clone();
        for at in 0..others {
            reduced[at * others + at] *= 1.0 + lambda;
        }
        let mut right = self.go.clone();
        for (scale, diagonal) in damped.iter().enumerate() {
            let row = &self.c[scale * others..(scale + 1) * others];
            for (a, ca) in row.iter().enumerate() {
                if *ca == 0.0 {
                    continue;
                }
                right[a] -= ca * self.gs[scale] / diagonal;
                for (b, cb) in row.iter().enumerate() {
                    reduced[a * others + b] -= ca * cb / diagonal;
                }
            }
        }
        let delta_others = if others == 0 {
            Vec::new()
        } else {
            solve_preconditioned(reduced, right, others)?
        };
        let delta_scales = damped
            .iter()
            .enumerate()
            .map(|(scale, diagonal)| {
                let row = &self.c[scale * others..(scale + 1) * others];
                let coupled: f64 = row.iter().zip(&delta_others).map(|(c, delta)| c * delta).sum();
                (self.gs[scale] - coupled) / diagonal
            })
            .collect();
        Some((delta_scales, delta_others))
    }

    /// The separation: the square root of the smallest eigenvalue of the
    /// Gram matrix of the weight and drain columns, each of unit length,
    /// with the scale columns projected out (`Ê − Ĉᵀ Ĉ`, the scale columns
    /// being orthogonal to each other). 0 when a parameter has no increment.
    fn separation(&self) -> f64 {
        if self.structural() {
            return 0.0;
        }
        let others = self.others;
        if others == 0 {
            return 1.0;
        }
        let norm: Vec<f64> = (0..others).map(|at| self.e[at * others + at].sqrt()).collect();
        let mut gram = vec![vec![0.0; others]; others];
        for (a, row) in gram.iter_mut().enumerate() {
            for (b, cell) in row.iter_mut().enumerate() {
                *cell = self.e[a * others + b] / (norm[a] * norm[b]);
            }
        }
        for (scale, diagonal) in self.d.iter().enumerate() {
            let row = &self.c[scale * others..(scale + 1) * others];
            for a in 0..others {
                if row[a] == 0.0 {
                    continue;
                }
                for b in 0..others {
                    gram[a][b] -= row[a] * row[b] / (diagonal * norm[a] * norm[b]);
                }
            }
        }
        smallest_eigenvalue(gram).max(0.0).sqrt()
    }
}

/// A converged fit.
struct Solution {
    params: Params,
    iterations: usize,
    /// The normal equations at the solution, undamped.
    normal: Normal,
}

enum SolveError {
    /// A parameter has no increment that moves it.
    Structural,
    NotConverged {
        iterations: usize,
    },
}

/// The rows of a pool under one layout.
struct Problem<'a> {
    rows: &'a [Row],
    layout: &'a Layout,
}

impl Problem<'_> {
    /// The input-equivalent tokens of `row` under `params`.
    fn units(&self, row: usize, params: &Params) -> f64 {
        dot(
            &params.weights[self.layout.weights_of[row]],
            &self.rows[row].tokens,
        )
    }

    fn residual(&self, row: usize, params: &Params) -> f64 {
        let data = &self.rows[row];
        data.movement
            - params.scales[self.layout.scale_of[row]] * self.units(row, params)
            - params.drains[data.unit] * data.hours
    }

    fn squared_residuals(&self, rows: &[usize], params: &Params) -> f64 {
        rows.iter()
            .map(|row| {
                let residual = self.residual(*row, params);
                residual * residual
            })
            .sum()
    }

    /// The starting point: `start`'s weights (all 1 when `None`), no drain,
    /// and each scale its least-squares value given those weights; `None`
    /// when a scale group has no served token.
    fn initial(&self, rows: &[usize], start: Option<&[KindTokens]>) -> Option<Params> {
        let layout = self.layout;
        let weights: Vec<KindTokens> = (0..layout.weight_names.len())
            .map(|group| {
                let mut weights = [0.0; 4];
                weights[TokenKind::Input.index()] = 1.0;
                for &kind in &layout.free[group] {
                    weights[kind] = start.map_or(1.0, |start| start[group][kind]);
                }
                weights
            })
            .collect();
        let mut xy = vec![0.0; layout.scale_names.len()];
        let mut xx = vec![0.0; layout.scale_names.len()];
        for &row in rows {
            let x = dot(&weights[layout.weights_of[row]], &self.rows[row].tokens);
            xy[layout.scale_of[row]] += x * self.rows[row].movement;
            xx[layout.scale_of[row]] += x * x;
        }
        let scales = xy
            .iter()
            .zip(&xx)
            .map(|(xy, xx)| (*xx > 0.0).then(|| xy / xx))
            .collect::<Option<Vec<f64>>>()?;
        Some(Params {
            scales,
            weights,
            drains: vec![0.0; layout.units],
        })
    }

    fn normal(&self, rows: &[usize], params: &Params) -> Normal {
        let layout = self.layout;
        let scales = layout.scale_names.len();
        let others = layout.others();
        let mut normal = Normal {
            d: vec![0.0; scales],
            c: vec![0.0; scales * others],
            e: vec![0.0; others * others],
            gs: vec![0.0; scales],
            go: vec![0.0; others],
            others,
        };
        let mut entries: Vec<(usize, f64)> = Vec::with_capacity(4);
        for &row in rows {
            let data = &self.rows[row];
            let (scale, group) = (layout.scale_of[row], layout.weights_of[row]);
            let x = self.units(row, params);
            let residual = self.residual(row, params);
            entries.clear();
            for (offset, &kind) in layout.free[group].iter().enumerate() {
                entries.push((
                    layout.offsets[group] + offset,
                    params.scales[scale] * data.tokens[kind],
                ));
            }
            entries.push((layout.free_total + data.unit, data.hours));
            normal.d[scale] += x * x;
            normal.gs[scale] += x * residual;
            for &(a, value) in &entries {
                normal.c[scale * others + a] += x * value;
                normal.go[a] += value * residual;
                for &(b, other) in &entries {
                    normal.e[a * others + b] += value * other;
                }
            }
        }
        normal
    }

    fn apply(&self, params: &Params, delta_scales: &[f64], delta_others: &[f64]) -> Params {
        let layout = self.layout;
        let mut next = params.clone();
        for (scale, delta) in next.scales.iter_mut().zip(delta_scales) {
            *scale += delta;
        }
        for (group, kinds) in layout.free.iter().enumerate() {
            for (offset, &kind) in kinds.iter().enumerate() {
                next.weights[group][kind] += delta_others[layout.offsets[group] + offset];
            }
        }
        for (drain, delta) in next.drains.iter_mut().zip(&delta_others[layout.free_total..]) {
            *drain += delta;
        }
        next
    }

    /// The largest relative change of any parameter from `from` to `to`.
    fn moved(&self, from: &Params, to: &Params) -> f64 {
        let weights =
            from.weights.iter().zip(&to.weights).flat_map(|(a, b)| a.iter().zip(b.iter()));
        from.scales
            .iter()
            .zip(&to.scales)
            .chain(weights)
            .chain(from.drains.iter().zip(&to.drains))
            .fold(0.0_f64, |largest, (a, b)| {
                largest.max(relative_change(*a, *b))
            })
    }

    /// `params` with the scales and drains replaced by their least-squares
    /// values over `rows` given its weights (the linear half of the problem:
    /// Golub and Pereyra, "Separable nonlinear least squares", _Inverse
    /// Problems_ 19, 2003); `None` when a scale group has no served token or
    /// the drains are not determined.
    fn project(&self, rows: &[usize], params: &Params) -> Option<Params> {
        let layout = self.layout;
        let (scales, units) = (layout.scale_names.len(), layout.units);
        let mut d = vec![0.0; scales];
        let mut bs = vec![0.0; scales];
        let mut c = vec![0.0; scales * units];
        let mut e = vec![0.0; units];
        let mut bd = vec![0.0; units];
        for &row in rows {
            let data = &self.rows[row];
            let (scale, unit) = (layout.scale_of[row], data.unit);
            let x = self.units(row, params);
            d[scale] += x * x;
            bs[scale] += x * data.movement;
            c[scale * units + unit] += x * data.hours;
            e[unit] += data.hours * data.hours;
            bd[unit] += data.hours * data.movement;
        }
        if d.iter().chain(&e).any(|value| !(*value > 0.0 && value.is_finite())) {
            return None;
        }
        let mut reduced = vec![0.0; units * units];
        for (unit, value) in e.iter().enumerate() {
            reduced[unit * units + unit] = *value;
        }
        let mut right = bd;
        for scale in 0..scales {
            let row = &c[scale * units..(scale + 1) * units];
            for (a, ca) in row.iter().enumerate() {
                if *ca == 0.0 {
                    continue;
                }
                right[a] -= ca * bs[scale] / d[scale];
                for (b, cb) in row.iter().enumerate() {
                    reduced[a * units + b] -= ca * cb / d[scale];
                }
            }
        }
        let drains = solve_preconditioned(reduced, right, units)?;
        let mut next = params.clone();
        for scale in 0..scales {
            let row = &c[scale * units..(scale + 1) * units];
            let coupled: f64 = row.iter().zip(&drains).map(|(c, drain)| c * drain).sum();
            next.scales[scale] = (bs[scale] - coupled) / d[scale];
        }
        next.drains = drains;
        Some(next)
    }

    /// Levenberg-Marquardt from `start` over `rows` (a row may repeat), each
    /// step followed by the projection of the linear parameters
    /// ([`Self::project`]).
    fn solve(
        &self,
        rows: &[usize],
        start: Params,
        max_iterations: usize,
    ) -> Result<Solution, SolveError> {
        let mut params = self.project(rows, &start).unwrap_or(start);
        let mut squares = self.squared_residuals(rows, &params);
        let mut lambda = 1e-3;
        for iteration in 1..=max_iterations {
            let normal = self.normal(rows, &params);
            if normal.structural() {
                return Err(SolveError::Structural);
            }
            if normal.orthogonal(squares) {
                return Ok(Solution {
                    params,
                    iterations: iteration,
                    normal,
                });
            }
            let mut accepted = None;
            while lambda <= MAX_DAMPING {
                if let Some((delta_scales, delta_others)) = normal.step(lambda) {
                    let stepped = self.apply(&params, &delta_scales, &delta_others);
                    // Variable projection: the scales and drains enter the
                    // model linearly, so for the stepped weights they are
                    // solved exactly, which keeps the iteration out of the
                    // valley the product of a scale and a weight makes.
                    let next = self.project(rows, &stepped).unwrap_or(stepped);
                    let next_squares = self.squared_residuals(rows, &next);
                    if next_squares.is_finite() && next_squares <= squares {
                        accepted = Some((next, next_squares, lambda));
                        break;
                    }
                }
                lambda *= 10.0;
            }
            // No step lowers the residuals, however damped: a minimum.
            let Some((next, next_squares, used)) = accepted else {
                return Ok(Solution {
                    params,
                    iterations: iteration,
                    normal,
                });
            };
            let decrease = squares - next_squares;
            let moved = self.moved(&params, &next);
            params = next;
            squares = next_squares;
            lambda = (lambda / 10.0).max(1e-12);
            let settled = (used <= CONVERGED_DAMPING
                && decrease <= CONVERGED_DECREASE * squares.max(f64::MIN_POSITIVE))
                || moved < CONVERGED_MOVE;
            if settled {
                return Ok(Solution {
                    normal: self.normal(rows, &params),
                    params,
                    iterations: iteration,
                });
            }
        }
        Err(SolveError::NotConverged {
            iterations: max_iterations,
        })
    }
}

fn dot(weights: &KindTokens, tokens: &KindTokens) -> f64 {
    weights.iter().zip(tokens).map(|(weight, count)| weight * count).sum()
}

fn relative_change(from: f64, to: f64) -> f64 {
    let base = from.abs().max(to.abs());
    if base == 0.0 {
        0.0
    } else {
        (to - from).abs() / base
    }
}

/// [`solve`] of the `size × size` row-major `matrix` after scaling it to a
/// unit diagonal (Jacobi preconditioning), since weights and drains differ by
/// orders of magnitude; `None` when a diagonal entry is not positive or the
/// system is singular.
fn solve_preconditioned(matrix: Vec<f64>, mut right: Vec<f64>, size: usize) -> Option<Vec<f64>> {
    let diagonal: Vec<f64> = (0..size)
        .map(|at| {
            let value = matrix[at * size + at];
            (value > 0.0 && value.is_finite()).then(|| 1.0 / value.sqrt())
        })
        .collect::<Option<_>>()?;
    // Each entry is the mean of the matrix's two mirrored entries, which
    // symmetrizes what rounding left uneven; the scaling is symmetric too.
    let rows: Vec<Vec<f64>> = (0..size)
        .map(|row| {
            (0..size)
                .map(|column| {
                    let mean = (matrix[row * size + column] + matrix[column * size + row]) / 2.0;
                    mean * diagonal[row] * diagonal[column]
                })
                .collect()
        })
        .collect();
    for (value, scale) in right.iter_mut().zip(&diagonal) {
        *value *= scale;
    }
    let solved = solve(rows, right)?;
    Some(solved.iter().zip(&diagonal).map(|(value, scale)| value * scale).collect())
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
    fn directions_and_hypotheses_round_trip() {
        for kind in TokenKind::ALL {
            assert_eq!(TokenKind::from_direction(kind.as_str()), Some(kind));
        }
        assert_eq!(TokenKind::from_direction("cache_write"), None);
        for hypothesis in Hypothesis::ALL {
            assert_eq!(Hypothesis::from_id(hypothesis.id()), Some(hypothesis));
        }
        assert_eq!(Hypothesis::from_id("H5"), None);
    }

    /// The paired comparison: equal residuals give 0, larger ones a positive
    /// figure, and residuals of different increments none.
    #[test]
    fn the_paired_held_out_comparison() {
        assert_eq!(paired_z(&[1.0, 2.0], &[1.0, 2.0]), Some(0.0));
        let worse = paired_z(&[2.0, 3.0, 2.5, 3.5], &[1.0, 1.0, 1.0, 1.1]).unwrap();
        assert!(worse > HELD_OUT_Z, "{worse}");
        assert_eq!(paired_z(&[1.0], &[1.0, 2.0]), None);
        assert_eq!(paired_z(&[], &[]), None);
    }
}
