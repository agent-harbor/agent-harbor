// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session cost ledger (`specs/LLM-Request-Capture.md` LRC-AREQ2,
//! "Spending rate", § Pricing parity).
//!
//! A session's cost is the sum over its usage records ([`UsageLedger`], each
//! provider request once, LRC-AREQ1) of each request's **API-equivalent**
//! cost and of its **real** cost, kept as two figures. It covers every role
//! (main, subagent, compaction, auxiliary) from the session's first request,
//! whatever the agent did in between (`/clear`, a crash, a restart, a
//! `--resume`): the ledger counts what the proxy saw, never the agent's own
//! counter, so nothing the agent resets can lower it.
//!
//! - **API-equivalent** ([`request_cost`]): the provider's own dollars when it
//!   reported them ([`reported_cost_usd`], used verbatim), else the price
//!   table times the request's usage with every multiplier of § Pricing parity
//!   ([`PricingModifiers`], [`PriceTable::cost_with`]). A request the table
//!   cannot price is unpriced (counted in [`SessionCost::unpriced`], never
//!   as 0 dollars).
//! - **Real** ([`RealCostBasis`]): what the request cost in money. An API-key
//!   account's real cost is its API-equivalent cost
//!   (`specs/Credentials-Management.md` § Plan cost). A subscription
//!   account's is its plan cost, from the serving account's plan-cost
//!   estimate ([`PlanEstimates`], [`request_cost_with_plan`]): an estimate,
//!   which a figure says ([`CostFigure::plan_estimate`], the status row's
//!   `≈`). A subscription request without an estimate (no priced plan for
//!   its account, or no series for its model class and mode) has no real
//!   cost, and a figure that uses its API-equivalent cost in its place says
//!   so ([`CostFigure::approximate`], the status row's `~`).
//!
//! The **spending rate** ([`SessionCost::rate_per_hour`]) is the cost incurred
//! in a trailing window divided by the window, each request's cost spread
//! evenly over the time it ran; [`SessionCost::rate_history`] keeps it in
//! 1-minute buckets over the session's life.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate};

use crate::live_usage::{
    OMITTED_HEADERS_ENTRY, RequestRole, UsageLedger, UsageRecord, UsageSource,
};
use crate::prices::{CostBreakdown, PriceTable, PricingModifiers, reported_cost_usd};
use crate::usage::UsageBreakdown;
use ah_domain_types::TokenUsage;

/// Milliseconds in one minute.
const MINUTE_MS: u64 = 60_000;
/// Milliseconds in one hour.
const HOUR_MS: f64 = 3_600_000.0;

/// The longest spending-rate window (LRC-AREQ2 "Spending rate": "at most 5
/// minutes"), which is also its default.
pub const MAX_RATE_WINDOW_MINUTES: u64 = 5;
/// The shortest spending-rate window ("settable down to 1").
pub const MIN_RATE_WINDOW_MINUTES: u64 = 1;

/// Which of the two figures a view shows (`tui.status-bar.cost`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CostChoice {
    /// The real cost (the default, `"real"`).
    #[default]
    Real,
    /// The API-equivalent cost (`"api-equivalent"`).
    ApiEquivalent,
}

impl CostChoice {
    /// The configuration spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Real => "real",
            Self::ApiEquivalent => "api-equivalent",
        }
    }

    /// Parse the configuration spelling; `None` for anything else.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "real" => Some(Self::Real),
            "api-equivalent" => Some(Self::ApiEquivalent),
            _ => None,
        }
    }

    /// The other figure.
    pub fn other(self) -> Self {
        match self {
            Self::Real => Self::ApiEquivalent,
            Self::ApiEquivalent => Self::Real,
        }
    }
}

/// Why a request has the real cost it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RealCostBasis {
    /// Served on an API key: the real cost is the API-equivalent cost.
    ApiKey,
    /// Served on a subscription plan, whose plan cost is not estimated yet:
    /// no real cost.
    PlanWithoutEstimate,
    /// The record does not say what served it (an agent transcript's, which
    /// carries no response headers): no real cost.
    Unknown,
    /// Served on a subscription plan whose plan cost is estimated from the
    /// plan-capacity oracle (`specs/Credentials-Management.md` § Plan cost):
    /// the real cost is [`PlanEstimate::real_cost`] of the account's
    /// estimate.
    PlanEstimate,
}

impl RealCostBasis {
    /// The basis of `record`'s real cost.
    ///
    /// A response served on a subscription plan carries the plan's usage
    /// windows (`anthropic-ratelimit-unified-*` for a Claude plan,
    /// `x-codex-*` for a ChatGPT plan; LRC-AREQ1 keeps exactly those as the
    /// record's window headers), which a response served on an API key does
    /// not. A proxy's record without them was therefore served on an API
    /// key. A record that gave up some of them for the hub's bounds says so in
    /// [`OMITTED_HEADERS_ENTRY`], which counts as one of them. A transcript
    /// record has no headers at all, so it cannot tell.
    pub fn of(record: &UsageRecord) -> Self {
        let has_plan_windows = record.window_headers.as_ref().is_some_and(|headers| {
            headers.keys().any(|name| {
                name.starts_with("anthropic-ratelimit-unified-")
                    || name.starts_with("x-codex-")
                    || name == OMITTED_HEADERS_ENTRY
            })
        });
        if has_plan_windows {
            Self::PlanWithoutEstimate
        } else if record.source.is_proxy() {
            Self::ApiKey
        } else {
            Self::Unknown
        }
    }

    /// The real cost of a request whose API-equivalent cost is
    /// `api_equivalent`, or `None` when it has none.
    pub fn real_cost(self, api_equivalent: f64) -> Option<f64> {
        match self {
            Self::ApiKey => Some(api_equivalent),
            Self::PlanWithoutEstimate | Self::Unknown | Self::PlanEstimate => None,
        }
    }

    /// How the cost popup states the basis.
    pub fn label(self) -> &'static str {
        match self {
            Self::ApiKey => "API key: real = API-equivalent",
            Self::PlanWithoutEstimate => "subscription: no plan cost yet",
            Self::Unknown => "account not known",
            Self::PlanEstimate => "subscription: plan cost estimated",
        }
    }
}

/// A window's dollar capacity `K` and the plan's price per window: what
/// [`plan_real_cost`] needs of an estimate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanRealCost {
    /// `K`, API-equivalent USD of one full window (prior or measured).
    pub k_usd: f64,
    /// The plan's price per window: the monthly price over the windows of
    /// the kind in a month (`plan_priors::windows_per_month`).
    pub price_per_window_usd: f64,
}

/// The plan cost of a request: its API-equivalent cost over `K`, times the
/// plan's price per window. `None` when `K` is not positive or an input is
/// not a finite non-negative figure.
pub fn plan_real_cost(api_equivalent: f64, plan: PlanRealCost) -> Option<f64> {
    let valid = api_equivalent.is_finite()
        && api_equivalent >= 0.0
        && plan.k_usd.is_finite()
        && plan.k_usd > 0.0
        && plan.price_per_window_usd.is_finite()
        && plan.price_per_window_usd >= 0.0;
    valid.then(|| api_equivalent / plan.k_usd * plan.price_per_window_usd)
}

/// The state of a plan-cost estimate: the oracle's `PlanState`
/// (`ah_account_limits::plan_cost`, which this crate does not depend on), as
/// the listing serves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EstimateState {
    /// The prior alone: no measurement term.
    Prior,
    /// The prior and the measurement.
    Blended,
    /// The measurement carries more than 90% of the weight.
    Measured,
}

impl EstimateState {
    /// The listing's spelling: `prior`, `blended`, `measured`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prior => "prior",
            Self::Blended => "blended",
            Self::Measured => "measured",
        }
    }

    /// Parse the listing's spelling; `None` for anything else.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "prior" => Some(Self::Prior),
            "blended" => Some(Self::Blended),
            "measured" => Some(Self::Measured),
            _ => None,
        }
    }

    /// How the cost popup names the state (operator decision of 2026-11-23,
    /// `specs/Session-Viewer-Status-Bar.md` § Cost popup): `assumed` for the
    /// prior alone, `blended`, `measured`.
    pub fn popup_word(self) -> &'static str {
        match self {
            Self::Prior => "assumed",
            Self::Blended => "blended",
            Self::Measured => "measured",
        }
    }
}

/// One account's plan-cost estimate for one model class and speed mode, as
/// the plan-worth listing serves it (`specs/Credentials-Management.md`
/// § Plan cost; `specs/Account-Limits-Dashboard.md` AL-AREQ12).
#[derive(Debug, Clone, PartialEq)]
pub struct PlanEstimate {
    /// The prior rows' plan, `claude-max` say.
    pub plan: String,
    /// The window the estimate is for (`weekly`).
    pub window: String,
    /// `K`, API-equivalent USD of one full window.
    pub k_usd: f64,
    /// The 90% interval of `K`.
    pub k_interval_90_usd: (f64, f64),
    /// The plan's price per window, USD.
    pub price_per_window_usd: f64,
    pub state: EstimateState,
    /// The prior is used without the rescale to the account's cache mix
    /// (milestone M6c fits it); the listing marks a prior-state row so.
    pub unrescaled: bool,
    /// The plan-tier mapping is assumed, not confirmed by the operator.
    pub assumed_tier: bool,
}

impl PlanEstimate {
    /// The plan cost of a request of `api_equivalent` USD at this estimate's
    /// `K` (`None` when an input is not a finite non-negative figure or `K`
    /// is not positive).
    pub fn real_cost(&self, api_equivalent: f64) -> Option<f64> {
        plan_real_cost(
            api_equivalent,
            PlanRealCost {
                k_usd: self.k_usd,
                price_per_window_usd: self.price_per_window_usd,
            },
        )
    }

    /// The plan cost of the request at the two ends of `K`'s 90% interval:
    /// a larger `K` makes a request cheaper, so the low end is at `K`'s high
    /// end. `None` when either end is not a usable `K`.
    pub fn real_interval(&self, api_equivalent: f64) -> Option<(f64, f64)> {
        let at = |k_usd| {
            plan_real_cost(
                api_equivalent,
                PlanRealCost {
                    k_usd,
                    price_per_window_usd: self.price_per_window_usd,
                },
            )
        };
        Some((at(self.k_interval_90_usd.1)?, at(self.k_interval_90_usd.0)?))
    }
}

/// The series an estimate is for: an account, a model class and a speed
/// mode (`ah_llm_cost::plan_worth::model_class`, `speed_mode`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlanSeries {
    /// The account id, `<agent>:<name>`.
    pub account: String,
    pub class: String,
    pub mode: String,
}

/// The plan-cost estimates a cost ledger prices subscription requests with:
/// one per account, model class and speed mode, as the plan-worth listing
/// gives them. Empty: no subscription request has a plan cost.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlanEstimates {
    series: BTreeMap<PlanSeries, PlanEstimate>,
    /// Other names of an account (its registry name), to its id.
    aliases: BTreeMap<String, String>,
}

impl PlanEstimates {
    /// Price the series `series` with `estimate`.
    pub fn insert(&mut self, series: PlanSeries, estimate: PlanEstimate) {
        self.series.insert(series, estimate);
    }

    /// Read a record that names its account `name` as the account `account`
    /// (a registry name, which usage records may carry, for its id). A name
    /// two accounts share is left out, so neither is priced by the other's
    /// estimate.
    pub fn alias(&mut self, name: impl Into<String>, account: impl Into<String>) {
        let (name, account) = (name.into(), account.into());
        if name == account {
            return;
        }
        match self.aliases.get(&name) {
            Some(known) if *known != account => {
                // Ambiguous: an empty target matches no series.
                self.aliases.insert(name, String::new());
            }
            Some(_) => {}
            None => {
                self.aliases.insert(name, account);
            }
        }
    }

    /// Whether no series is priced.
    pub fn is_empty(&self) -> bool {
        self.series.is_empty()
    }

    /// Every priced series, in key order.
    pub fn series(&self) -> impl Iterator<Item = (&PlanSeries, &PlanEstimate)> {
        self.series.iter()
    }

    /// The estimate for the account `account` (an id or an alias), `class`
    /// and `mode`.
    pub fn get(
        &self,
        account: &str,
        class: &str,
        mode: &str,
    ) -> Option<(PlanSeries, &PlanEstimate)> {
        let lookup = |account: &str| {
            let series = PlanSeries {
                account: account.to_string(),
                class: class.to_string(),
                mode: mode.to_string(),
            };
            self.series.get(&series).map(|estimate| (series, estimate))
        };
        lookup(account).or_else(|| {
            self.aliases.get(account).filter(|id| !id.is_empty()).and_then(|id| lookup(id))
        })
    }

    /// The estimate that prices `record`: its account's, for its model's
    /// class and its speed mode. `None` for a record that names no account,
    /// has no usage, or whose model is in no class.
    pub fn for_record(&self, record: &UsageRecord) -> Option<(PlanSeries, &PlanEstimate)> {
        let account = record.account.as_deref().filter(|name| !name.is_empty())?;
        let class = crate::plan_worth::model_class(&record.model)?;
        let mode = crate::plan_worth::speed_mode(record.usage.as_ref()?);
        self.get(account, class, mode)
    }
}

/// The plan cost a request got from its account's estimate.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestPlan {
    pub series: PlanSeries,
    pub estimate: PlanEstimate,
    /// The request's plan cost at the ends of `K`'s 90% interval.
    pub real_interval: (f64, f64),
}

/// [`request_cost`] with the serving accounts' plan estimates. A request
/// served on a subscription plan (basis `PlanWithoutEstimate`) gets the plan
/// cost of its series' estimate as its real cost (basis `PlanEstimate`), so
/// the first request of a plan with a prior already has one; every other
/// request, and one whose series has no estimate, is unchanged.
pub fn request_cost_with_plan(
    record: &UsageRecord,
    table: &PriceTable,
    plans: &PlanEstimates,
) -> RequestCost {
    let mut cost = request_cost(record, table);
    if cost.basis != RealCostBasis::PlanWithoutEstimate {
        return cost;
    }
    let Some(api) = cost.api_equivalent else {
        return cost;
    };
    let Some((series, estimate)) = plans.for_record(record) else {
        return cost;
    };
    if let (Some(real), Some(real_interval)) =
        (estimate.real_cost(api), estimate.real_interval(api))
    {
        cost.real = Some(real);
        cost.basis = RealCostBasis::PlanEstimate;
        cost.plan = Some(RequestPlan {
            series,
            estimate: estimate.clone(),
            real_interval,
        });
    }
    cost
}

/// How a request's API-equivalent cost was arrived at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiCostSource {
    /// The price table times the usage, every multiplier applied.
    PriceTable,
    /// The provider's own dollars, verbatim.
    ProviderReported,
}

/// One request's cost.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestCost {
    pub request_id: String,
    pub role: RequestRole,
    pub model: String,
    pub account: Option<String>,
    /// API-equivalent USD; `None` when the request is unpriced.
    pub api_equivalent: Option<f64>,
    /// By billing category (zero when unpriced or provider-reported).
    pub breakdown: CostBreakdown,
    /// Where [`Self::api_equivalent`] came from.
    pub api_source: ApiCostSource,
    /// Real USD; `None` when the request has no real cost
    /// ([`RealCostBasis::real_cost`]).
    pub real: Option<f64>,
    pub basis: RealCostBasis,
    /// The plan estimate the real cost came from (basis `PlanEstimate`).
    pub plan: Option<RequestPlan>,
    /// When the request was sent, when its response's first usage event
    /// arrived (0: unknown) and when it completed, Unix ms
    /// ([`RequestCost::span_ms`]).
    pub started_at_ms: u64,
    pub first_usage_at_ms: u64,
    pub completed_at_ms: u64,
}

impl RequestCost {
    /// The value of `choice` for this request: the real cost, or the
    /// API-equivalent cost in its place where it has none; 0 when unpriced.
    pub fn value(&self, choice: CostChoice) -> f64 {
        let api = self.api_equivalent.unwrap_or(0.0);
        match choice {
            CostChoice::ApiEquivalent => api,
            CostChoice::Real => self.real.unwrap_or(api),
        }
    }

    /// The span the request's cost is spread over (LRC-AREQ2 "Spending
    /// rate"): from its response's first usage event to its completion. A
    /// record that does not say when its first usage event arrived (a
    /// producer that predates the field, a response not seen streaming)
    /// spreads from when the request was sent; one that says neither (a
    /// transcript's) is a point at its completion.
    pub fn span_ms(&self) -> (u64, u64) {
        let end = self.completed_at_ms;
        let start = [self.first_usage_at_ms, self.started_at_ms]
            .into_iter()
            .find(|start| *start > 0 && *start <= end)
            .unwrap_or(end);
        (start, end)
    }

    /// The part of this request's `choice` value incurred in `(from, to]`.
    fn value_in(&self, choice: CostChoice, from: u64, to: u64) -> f64 {
        let value = self.value(choice);
        if value == 0.0 {
            return 0.0;
        }
        let (start, end) = self.span_ms();
        if start == end {
            return if end > from && end <= to { value } else { 0.0 };
        }
        let overlap = end.min(to).saturating_sub(start.max(from));
        value * overlap as f64 / (end - start) as f64
    }
}

/// The day a request was billed on, for the price table's `valid_until`.
fn billing_day(record: &UsageRecord) -> Option<NaiveDate> {
    let ms = i64::try_from(record.completed_at_ms).ok().filter(|ms| *ms > 0)?;
    DateTime::from_timestamp_millis(ms).map(|stamp| stamp.date_naive())
}

/// The API-equivalent dollars of one request of `model` that reported
/// `usage`, billed on `day`: the provider's dollars verbatim when it reported
/// them ([`reported_cost_usd`]), else the price table's with every multiplier
/// of § Pricing parity; `None` for a model the table does not price on that
/// day. The one computation [`request_cost`] and the remote proxy's usage
/// metrics share, so the session viewer and the proxy cannot differ
/// (`specs/Remote-LLM-Proxy-Usage-Metrics.md` RUM-AREQ3).
pub fn api_equivalent_cost(
    model: &str,
    usage: &TokenUsage,
    day: Option<NaiveDate>,
    table: &PriceTable,
) -> (Option<f64>, CostBreakdown, ApiCostSource) {
    if let Some(usd) = reported_cost_usd(usage) {
        return (
            Some(usd),
            CostBreakdown::default(),
            ApiCostSource::ProviderReported,
        );
    }
    let tokens = UsageBreakdown::from_usage(usage);
    let modifiers = PricingModifiers::from_usage(usage);
    match table.cost_with(model, &tokens, &modifiers, day) {
        Some((_, cost)) => (Some(cost.total()), cost, ApiCostSource::PriceTable),
        None => (None, CostBreakdown::default(), ApiCostSource::PriceTable),
    }
}

/// The cost of one usage record: the provider's dollars verbatim when it
/// reported them, else the price table's with every multiplier of § Pricing
/// parity; a request without usage, or of a model the table does not price,
/// is unpriced.
pub fn request_cost(record: &UsageRecord, table: &PriceTable) -> RequestCost {
    let basis = RealCostBasis::of(record);
    let (api_equivalent, breakdown, api_source) = match record.usage.as_ref() {
        Some(usage) => api_equivalent_cost(&record.model, usage, billing_day(record), table),
        None => (None, CostBreakdown::default(), ApiCostSource::PriceTable),
    };
    RequestCost {
        request_id: record.request_id.clone(),
        role: record.role,
        model: record.model.clone(),
        account: record.account.clone(),
        real: api_equivalent.and_then(|api| basis.real_cost(api)),
        api_equivalent,
        breakdown,
        api_source,
        basis,
        plan: None,
        started_at_ms: record.started_at_ms,
        first_usage_at_ms: record.first_usage_at_ms,
        completed_at_ms: record.completed_at_ms,
    }
}

/// One figure as a view shows it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostFigure {
    pub usd: f64,
    /// The real cost was chosen but some request had none, so its
    /// API-equivalent cost stands in (`~$` in the status row,
    /// `specs/Session-Viewer-Status-Bar.md` § Segments).
    pub approximate: bool,
    /// The real cost was chosen and some request's is a plan-cost estimate
    /// (`≈$` in the status row).
    pub plan_estimate: bool,
}

/// The mark before a figure (`specs/Session-Viewer-Status-Bar.md`
/// § Segments).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CostMark {
    /// Exact: no mark.
    #[default]
    None,
    /// Some request's real cost is a plan-cost estimate: `≈`.
    PlanEstimate,
    /// Some request has no real cost and its API-equivalent stands in: `~`.
    /// It wins over `≈`, since the figure is then not an estimate of the
    /// real cost alone.
    Approximate,
}

impl CostMark {
    /// The mark's text: ``, `≈` or `~`.
    pub fn text(self) -> &'static str {
        match self {
            Self::None => "",
            Self::PlanEstimate => "\u{2248}",
            Self::Approximate => "~",
        }
    }
}

impl CostFigure {
    /// The figure's mark.
    pub fn mark(&self) -> CostMark {
        if self.approximate {
            CostMark::Approximate
        } else if self.plan_estimate {
            CostMark::PlanEstimate
        } else {
            CostMark::None
        }
    }
}

/// The two figures of a group of requests (a model, a role, an account).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CostPair {
    pub api_equivalent: f64,
    /// Real dollars where known, API-equivalent in their place elsewhere.
    pub real: f64,
    /// Requests of the group without a real cost.
    pub without_real: usize,
    /// Requests of the group whose real cost is a plan-cost estimate.
    pub with_plan_estimate: usize,
    pub requests: usize,
}

impl CostPair {
    fn add(&mut self, request: &RequestCost) {
        self.api_equivalent += request.value(CostChoice::ApiEquivalent);
        self.real += request.value(CostChoice::Real);
        self.without_real +=
            usize::from(request.real.is_none() && request.api_equivalent.is_some());
        self.with_plan_estimate += usize::from(request.plan.is_some());
        self.requests += 1;
    }

    /// The figure of `choice`.
    pub fn figure(&self, choice: CostChoice) -> CostFigure {
        match choice {
            CostChoice::ApiEquivalent => CostFigure {
                usd: self.api_equivalent,
                approximate: false,
                plan_estimate: false,
            },
            CostChoice::Real => CostFigure {
                usd: self.real,
                approximate: self.without_real > 0,
                plan_estimate: self.with_plan_estimate > 0,
            },
        }
    }
}

/// The requests of one plan series in a session and their plan cost.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanCostGroup {
    /// The estimate they were priced with (the latest request's, should two
    /// differ).
    pub estimate: PlanEstimate,
    pub requests: usize,
    /// Their API-equivalent cost.
    pub api_equivalent: f64,
    /// Their plan cost.
    pub real: f64,
    /// Their plan cost at the ends of `K`'s 90% interval.
    pub real_interval: (f64, f64),
}

/// The cost of the sessions a resumed conversation continues (LRC-AREQ2's
/// lineage total), added to this session's.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LineagePrior {
    pub totals: CostPair,
    /// How many earlier sessions it covers.
    pub sessions: usize,
    /// Whether some earlier session's cost could not be read, so the lineage
    /// total is at least this.
    pub partial: bool,
}

/// A session's cost ledger, built from its usage ledger.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionCost {
    /// Each counted request's cost, ordered by completion time (ties: the
    /// order the ledger first saw them).
    requests: Vec<RequestCost>,
    totals: CostPair,
    by_model: BTreeMap<String, CostPair>,
    by_role: BTreeMap<&'static str, CostPair>,
    by_account: BTreeMap<String, CostPair>,
    by_basis: BTreeMap<RealCostBasis, usize>,
    by_plan: BTreeMap<PlanSeries, PlanCostGroup>,
    by_kind: CostBreakdown,
    provider_reported: f64,
    unpriced: usize,
    partial: bool,
    estimated: bool,
    lineage: Option<LineagePrior>,
}

/// The account label of a request the record names no account for.
pub const UNKNOWN_ACCOUNT: &str = "(unknown)";

impl SessionCost {
    /// The cost of every request of `ledger`, priced with `table`, without
    /// plan estimates: a subscription request has no real cost.
    pub fn from_ledger(ledger: &UsageLedger, table: &PriceTable) -> Self {
        Self::from_ledger_with_plans(ledger, table, &PlanEstimates::default())
    }

    /// The cost of every request of `ledger`, priced with `table`, each
    /// subscription request's real cost from its account's estimate in
    /// `plans` ([`request_cost_with_plan`]).
    pub fn from_ledger_with_plans(
        ledger: &UsageLedger,
        table: &PriceTable,
        plans: &PlanEstimates,
    ) -> Self {
        let mut requests: Vec<RequestCost> = ledger
            .records()
            .iter()
            .filter(|record| record.source != UsageSource::Gap)
            .map(|record| request_cost_with_plan(record, table, plans))
            .collect();
        // Stable: ties keep the ledger's order.
        requests.sort_by_key(|request| request.completed_at_ms);
        let mut cost = Self {
            partial: ledger.figures_partial(),
            estimated: ledger.figures_estimated(),
            ..Self::default()
        };
        for request in &requests {
            cost.totals.add(request);
            cost.by_model.entry(request.model.clone()).or_default().add(request);
            cost.by_role.entry(request.role.as_str()).or_default().add(request);
            cost.by_account
                .entry(request.account.clone().unwrap_or_else(|| UNKNOWN_ACCOUNT.to_string()))
                .or_default()
                .add(request);
            *cost.by_basis.entry(request.basis).or_default() += 1;
            if let (Some(plan), Some(api), Some(real)) =
                (&request.plan, request.api_equivalent, request.real)
            {
                let group =
                    cost.by_plan.entry(plan.series.clone()).or_insert_with(|| PlanCostGroup {
                        estimate: plan.estimate.clone(),
                        requests: 0,
                        api_equivalent: 0.0,
                        real: 0.0,
                        real_interval: (0.0, 0.0),
                    });
                group.estimate = plan.estimate.clone();
                group.requests += 1;
                group.api_equivalent += api;
                group.real += real;
                group.real_interval.0 += plan.real_interval.0;
                group.real_interval.1 += plan.real_interval.1;
            }
            match (request.api_equivalent, request.api_source) {
                (None, _) => cost.unpriced += 1,
                (Some(usd), ApiCostSource::ProviderReported) => cost.provider_reported += usd,
                (Some(_), ApiCostSource::PriceTable) => cost.by_kind.add(&request.breakdown),
            }
        }
        cost.requests = requests;
        cost
    }

    /// Add the cost of the sessions this one continues (the lineage total).
    pub fn with_lineage(mut self, prior: LineagePrior) -> Self {
        self.lineage = Some(prior);
        self
    }

    /// The session total of `choice`.
    pub fn total(&self, choice: CostChoice) -> CostFigure {
        self.totals.figure(choice)
    }

    /// Both figures of the session.
    pub fn totals(&self) -> &CostPair {
        &self.totals
    }

    /// The lineage total of `choice` (the earlier sessions' and this
    /// one's), when the conversation continues earlier sessions.
    pub fn lineage_total(&self, choice: CostChoice) -> Option<CostFigure> {
        let prior = self.lineage?;
        let session = self.total(choice);
        let earlier = prior.totals.figure(choice);
        Some(CostFigure {
            usd: earlier.usd + session.usd,
            approximate: earlier.approximate || session.approximate,
            plan_estimate: earlier.plan_estimate || session.plan_estimate,
        })
    }

    /// The lineage prior, when there is one.
    pub fn lineage(&self) -> Option<&LineagePrior> {
        self.lineage.as_ref()
    }

    /// Each request's cost, by completion time.
    pub fn requests(&self) -> &[RequestCost] {
        &self.requests
    }

    /// By model, by role (`main`, `subagent`, `compaction`, `auxiliary`) and
    /// by account ([`UNKNOWN_ACCOUNT`] when the record names none).
    pub fn by_model(&self) -> &BTreeMap<String, CostPair> {
        &self.by_model
    }

    /// See [`Self::by_model`].
    pub fn by_role(&self) -> &BTreeMap<&'static str, CostPair> {
        &self.by_role
    }

    /// See [`Self::by_model`].
    pub fn by_account(&self) -> &BTreeMap<String, CostPair> {
        &self.by_account
    }

    /// How many requests have each real-cost basis.
    pub fn by_basis(&self) -> &BTreeMap<RealCostBasis, usize> {
        &self.by_basis
    }

    /// The requests priced by each plan series' estimate, with the
    /// estimate's state and interval (the cost popup's basis rows).
    pub fn by_plan(&self) -> &BTreeMap<PlanSeries, PlanCostGroup> {
        &self.by_plan
    }

    /// The session's real cost at the ends of the estimates' 90% intervals of
    /// `K`, every other request at its own figure; `None` when no request's
    /// real cost is a plan-cost estimate. The requests of one series share
    /// their `K`, so its ends add exactly; the sum over several series is
    /// wider than their joint 90% interval.
    pub fn real_interval(&self) -> Option<(f64, f64)> {
        if self.by_plan.is_empty() {
            return None;
        }
        let estimated: f64 = self.by_plan.values().map(|group| group.real).sum();
        let rest = self.totals.real - estimated;
        let (low, high) = self.by_plan.values().fold((0.0, 0.0), |(low, high), group| {
            (low + group.real_interval.0, high + group.real_interval.1)
        });
        Some((rest + low, rest + high))
    }

    /// The API-equivalent cost of the price-table-priced requests by token
    /// kind (uncached input, cache reads, 5-minute and 1-hour writes, the
    /// provider's single-lifetime writes, output, web searches).
    pub fn by_kind(&self) -> &CostBreakdown {
        &self.by_kind
    }

    /// API-equivalent dollars the providers reported themselves (no token
    /// split).
    pub fn provider_reported(&self) -> f64 {
        self.provider_reported
    }

    /// Requests the price table could not price (their cost is not in any
    /// figure).
    pub fn unpriced(&self) -> usize {
        self.unpriced
    }

    /// Whether some request is counted only from the agent's transcript or
    /// records were lost on their way (`UsageLedger::figures_partial`).
    pub fn partial(&self) -> bool {
        self.partial
    }

    /// Whether some request's output was estimated (a cut stream).
    pub fn estimated(&self) -> bool {
        self.estimated
    }

    /// When the session's first request started to accrue cost, Unix ms;
    /// `None` without requests.
    pub fn first_request_ms(&self) -> Option<u64> {
        self.requests.iter().map(|request| request.span_ms().0).min()
    }

    /// The `choice` cost incurred in `(from, to]`.
    fn cost_in(&self, choice: CostChoice, from: u64, to: u64) -> f64 {
        // Only requests that end after `from` can overlap the interval.
        let first = self.requests.partition_point(|request| request.completed_at_ms <= from);
        self.requests[first..]
            .iter()
            .map(|request| request.value_in(choice, from, to))
            .sum()
    }

    /// The spending rate of `choice` at `now_ms`, USD per hour (LRC-AREQ2
    /// "Spending rate"): the cost incurred in the trailing `window_minutes`
    /// (clamped to 1..=5) divided by the window; a session younger than the
    /// window (counted from `session_start_ms`, else its first request)
    /// divides by its age, at least one minute.
    pub fn rate_per_hour(
        &self,
        choice: CostChoice,
        now_ms: u64,
        window_minutes: u64,
        session_start_ms: Option<u64>,
    ) -> f64 {
        let window =
            window_minutes.clamp(MIN_RATE_WINDOW_MINUTES, MAX_RATE_WINDOW_MINUTES) * MINUTE_MS;
        let Some(start) = session_start_ms.or_else(|| self.first_request_ms()) else {
            return 0.0;
        };
        let age = now_ms.saturating_sub(start);
        let divisor = window.min(age.max(MINUTE_MS));
        let cost = self.cost_in(choice, now_ms.saturating_sub(window), now_ms);
        cost / (divisor as f64 / HOUR_MS)
    }

    /// The session's rate of `choice` over its life, one bucket per minute
    /// from the minute of `session_start_ms` (else of its first request) to
    /// the minute of `now_ms`, oldest first: each bucket's cost in USD per
    /// hour.
    pub fn rate_history(
        &self,
        choice: CostChoice,
        now_ms: u64,
        session_start_ms: Option<u64>,
    ) -> Vec<f64> {
        let Some(start) = session_start_ms.or_else(|| self.first_request_ms()) else {
            return Vec::new();
        };
        let first_bucket = start / MINUTE_MS;
        let last_bucket = now_ms.max(start) / MINUTE_MS;
        let count = usize::try_from(last_bucket - first_bucket + 1).unwrap_or(usize::MAX);
        let mut buckets = vec![0.0; count];
        for request in &self.requests {
            let value = request.value(choice);
            if value == 0.0 {
                continue;
            }
            let (span_start, span_end) = request.span_ms();
            let from = span_start.max(first_bucket * MINUTE_MS);
            let to = span_end.min((last_bucket + 1) * MINUTE_MS);
            if span_start == span_end {
                if let Some(slot) = (span_end / MINUTE_MS)
                    .checked_sub(first_bucket)
                    .and_then(|index| buckets.get_mut(usize::try_from(index).ok()?))
                {
                    *slot += value;
                }
                continue;
            }
            let mut minute = from / MINUTE_MS;
            while minute * MINUTE_MS < to {
                let bucket_from = (minute * MINUTE_MS).max(from);
                let bucket_to = ((minute + 1) * MINUTE_MS).min(to);
                let share =
                    value * (bucket_to - bucket_from) as f64 / (span_end - span_start) as f64;
                if let Some(slot) =
                    buckets.get_mut(usize::try_from(minute - first_bucket).unwrap_or(usize::MAX))
                {
                    *slot += share;
                }
                minute += 1;
            }
        }
        // A bucket's cost over its minute, per hour.
        buckets.iter().map(|cost| cost * 60.0).collect()
    }
}

#[cfg(test)]
#[path = "session_cost_tests.rs"]
mod tests;
