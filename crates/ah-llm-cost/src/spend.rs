// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The spend circuit-breaker's admission decision
//! (`specs/Spend-Circuit-Breakers.md` §"Precision and Accounting Rules" and
//! §"Boundary 1", item 1, "Pre-turn admission check").
//!
//! [`SpendEnforcer::check_turn_admission`] decides, before a request is sent
//! upstream, whether the turn may run. It is pure: the caller reads the
//! committed spend of every scope the turn falls under (the ledger's window
//! rollups, `ah_local_db::SpendLedgerStore`) and, for a subscription-backed
//! turn, the account's live window utilization
//! (`ah_local_db::AccountLimitStore::subscription_window_used_percent`), and
//! passes both in. This crate stays free of I/O, and the decision can be
//! tested against exact numbers.
//!
//! Every amount is an integer: USD as microdollars, tokens as counts. A limit
//! trips when `spent * 100 >= limit * hard_limit_percent`, computed in `u128`,
//! so no rounding can let a turn past a cap.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

pub use ah_domain_types::spend::{
    SpendScopeKind, SpendUnit, SpendWindowKind, SubscriptionAccountingMode, UnpricedModelPolicy,
};

use crate::prices::PriceTable;
use crate::usage::UsageBreakdown;

/// One effective cap of one scope over one window, as the resolved policy
/// states it. Either unit may be absent; a limit with neither caps nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpendLimit {
    /// The kind of scope.
    pub scope_kind: SpendScopeKind,
    /// The scope's id: a session id, a task id, a role id, a team slug or the
    /// organization id.
    pub scope_id: String,
    /// The window the cap accumulates over.
    pub window: SpendWindowKind,
    /// USD cap, microdollars.
    pub usd_microdollars: Option<u64>,
    /// Token cap.
    pub tokens: Option<u64>,
    /// Utilization percentage at which a soft warning is due (0-100).
    pub soft_warn_percent: u8,
    /// Utilization percentage at which the breaker trips (0-100).
    pub hard_limit_percent: u8,
}

/// The committed spend of one scope in its current window: one row of the
/// ledger's window rollups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeSpend {
    /// The kind of scope.
    pub scope_kind: SpendScopeKind,
    /// The scope's id.
    pub scope_id: String,
    /// The window.
    pub window: SpendWindowKind,
    /// Spent USD, microdollars.
    pub spent_microdollars: u64,
    /// Spent tokens.
    pub spent_tokens: u64,
}

/// The policy modes that are not caps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpendEnforcerPolicy {
    /// How subscription-backed turns count toward USD caps.
    pub subscription_accounting: SubscriptionAccountingMode,
    /// What happens to an unpriced model under a USD cap.
    pub unpriced_model_policy: UnpricedModelPolicy,
    /// Cap on a subscription account's primary window utilization (0-100).
    pub subscription_window_max_percent: Option<u8>,
}

/// The subscription account serving a turn, and its live window utilization
/// as the account limits store last recorded it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionWindowReading {
    /// `<agent>:<name>`, the account limits dashboard's account id.
    pub account_id: String,
    /// The account's primary window utilization, 0-100 (above 100 while a
    /// limit is exceeded). `None` when the provider has disclosed none.
    pub used_percent: Option<f64>,
}

/// What the pre-turn gate knows about the request it is asked to admit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurnRequest<'a> {
    /// The request's `model` field.
    pub model: &'a str,
    /// Every input token of the request, cached or not (the long-context and
    /// `max_prompt_tokens` checks of [`PriceTable::rates`] read it).
    pub prompt_tokens: u64,
    /// The day prices apply on (`None`: any).
    pub on: Option<NaiveDate>,
    /// The subscription account serving the request, or `None` when it is
    /// billed per token (an API key).
    pub subscription: Option<&'a SubscriptionWindowReading>,
}

/// One limit's utilization in one unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpendUtilization {
    /// The kind of scope.
    pub scope_kind: SpendScopeKind,
    /// The scope's id.
    pub scope_id: String,
    /// The window.
    pub window: SpendWindowKind,
    /// `usd` (microdollars) or `tokens`.
    pub unit: SpendUnit,
    /// The cap.
    pub limit: u64,
    /// What the scope has spent in the window.
    pub spent: u64,
}

impl SpendUtilization {
    /// `spent / limit` as a percentage, for display. A zero cap with any
    /// spend reads as infinitely used.
    pub fn used_percent(&self) -> f64 {
        if self.limit == 0 {
            return f64::INFINITY;
        }
        self.spent as f64 * 100.0 / self.limit as f64
    }

    /// Whether `spent` has reached `percent` of `limit`, in exact integers.
    fn reached(&self, percent: u8) -> bool {
        u128::from(self.spent) * 100 >= u128::from(self.limit) * u128::from(percent)
    }

    /// Whether `self` is used more than `other` (`spent / limit` compared by
    /// cross-multiplication; a zero cap is the most used).
    fn more_used_than(&self, other: &Self) -> bool {
        match (self.limit, other.limit) {
            (0, 0) => false,
            (0, _) => true,
            (_, 0) => false,
            _ => {
                u128::from(self.spent) * u128::from(other.limit)
                    > u128::from(other.spent) * u128::from(self.limit)
            }
        }
    }
}

/// Something the admitted turn's caller should surface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpendNotice {
    /// A limit is at or above its `soft_warn_percent` and below its hard
    /// limit.
    SoftWarning(SpendUtilization),
    /// The window cap applies to this subscription turn, but the account
    /// limits store holds no utilization for the account. The turn is
    /// admitted: a percentage is never estimated (spec §"Non-Goals").
    SubscriptionWindowUnknown {
        /// The account.
        account_id: String,
    },
}

/// Why a turn is refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpendRefusal {
    /// A USD or token cap is at or above its `hard_limit_percent`. When
    /// several are, the most used one.
    BudgetExhausted(SpendUtilization),
    /// The serving subscription account's window is at or above
    /// `subscription_window_max_percent`.
    SubscriptionWindowExhausted {
        /// The account.
        account_id: String,
        /// Its live utilization.
        used_percent: f64,
        /// The cap.
        max_percent: u8,
    },
    /// The request's model is unpriced while a USD cap applies, and the
    /// policy does not admit it.
    UnpricedModelUnderUsdBudget {
        /// The request's model.
        model: String,
        /// The kind of the USD-capped scope that refuses it.
        scope_kind: SpendScopeKind,
        /// Its id.
        scope_id: String,
    },
}

impl SpendRefusal {
    /// The refusal's error `code` on the wire (spec §"Boundary 1" and
    /// §"Precision and Accounting Rules", item 4).
    pub fn code(&self) -> &'static str {
        match self {
            SpendRefusal::BudgetExhausted(_) | SpendRefusal::SubscriptionWindowExhausted { .. } => {
                "budget_exhausted"
            }
            SpendRefusal::UnpricedModelUnderUsdBudget { .. } => "unpriced_model_under_usd_budget",
        }
    }

    /// The unit that tripped.
    pub fn unit(&self) -> SpendUnit {
        match self {
            SpendRefusal::BudgetExhausted(utilization) => utilization.unit,
            SpendRefusal::SubscriptionWindowExhausted { .. } => {
                SpendUnit::SubscriptionWindowPercent
            }
            SpendRefusal::UnpricedModelUnderUsdBudget { .. } => SpendUnit::Usd,
        }
    }
}

/// The admission decision for one turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum TurnAdmission {
    /// The turn may run.
    Admitted {
        /// Warnings to surface; empty when every scope is below its soft
        /// threshold.
        notices: Vec<SpendNotice>,
    },
    /// The turn must not be sent upstream.
    Refused {
        /// Why.
        refusal: SpendRefusal,
    },
}

impl TurnAdmission {
    /// Whether the turn may run.
    pub fn is_admitted(&self) -> bool {
        matches!(self, TurnAdmission::Admitted { .. })
    }

    /// The refusal, if the turn was refused.
    pub fn refusal(&self) -> Option<&SpendRefusal> {
        match self {
            TurnAdmission::Refused { refusal } => Some(refusal),
            TurnAdmission::Admitted { .. } => None,
        }
    }
}

/// One limit a settled turn brought to its soft threshold or beyond
/// ([`SpendEnforcer::commit_turn_spend`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendCrossing {
    /// The index of the limit in [`SpendEnforcer::limits`].
    pub limit_index: usize,
    /// The limit's utilization after the turn, in the unit that crossed.
    pub utilization: SpendUtilization,
    /// Whether utilization is at or above the limit's `hard_limit_percent`:
    /// the breaker is armed. A crossing that is not `breaker` reached the
    /// soft threshold only.
    pub breaker: bool,
}

/// What settling one completed turn priced and crossed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnSettlement {
    /// The turn's API-equivalent cost, microdollars; `None` when unpriced.
    pub cost_microdollars: Option<u64>,
    /// Every limit the turn brought to its soft threshold or beyond.
    pub crossings: Vec<SpendCrossing>,
}

/// The reservation one dispatch asks the budget to hold: the work about to
/// start (a `spawnSession`, an `ask` or a Manager tool call) estimated per unit.
///
/// The estimate is the role's, priced at the model the work will run
/// (`specs/Task-Orchestration-SDK.md` §"Spend budget": "the reservation is the
/// role's token estimate priced at the session's model"). It is held against
/// every scope the work falls under until it finishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleReservation {
    /// The organization role the work runs as (`implementation`, `reviewer`,
    /// `ask`, ...). Named in refusals; not itself a cap.
    pub role: String,
    /// The model the work will run, as the request names it. Named in the
    /// unpriced refusal.
    pub model: String,
    /// The estimate in USD microdollars at the model's rates. `None` when the
    /// model is not priced: under a USD cap that is refused, never guessed.
    pub usd_microdollars: Option<u64>,
    /// The token estimate.
    pub tokens: u64,
}

/// The spend a dispatch is weighed against: the committed spend of every
/// scope and window the work falls under, and the reservations of the work
/// already admitted and not yet finished.
///
/// Both slices hold [`ScopeSpend`] rows. In `reserved` the `spent_*` fields
/// carry the reserved amounts, not spend. A key with no row has nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DispatchScope<'a> {
    /// Committed spend, read from the ledger's window rollups.
    pub committed: &'a [ScopeSpend],
    /// Active sub-session reservations, in the same shape.
    pub reserved: &'a [ScopeSpend],
}

/// The admission decision for one dispatch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum DispatchAdmission {
    /// The work may start: it fits every cap after committed spend and
    /// in-flight reservations are counted.
    Admitted,
    /// The work must not start. Nothing in flight is affected.
    Refused(DispatchRefusal),
}

impl DispatchAdmission {
    /// Whether the work may start.
    pub fn is_admitted(&self) -> bool {
        matches!(self, DispatchAdmission::Admitted)
    }
}

/// Why a dispatch is refused, with the numbers the caller must report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchRefusal {
    /// The refusal: the most used cap that the work would exceed, or the
    /// unpriced-model refusal.
    pub refusal: SpendRefusal,
    /// What active reservations hold against that cap, in its unit.
    pub reserved: u64,
    /// What the work needs, in its unit.
    pub required: u64,
}

/// The committed spend of `limit`'s scope in its window, if any row holds it.
fn spend_row<'s>(spend: &'s [ScopeSpend], limit: &SpendLimit) -> Option<&'s ScopeSpend> {
    spend.iter().find(|row| {
        row.scope_kind == limit.scope_kind
            && row.scope_id == limit.scope_id
            && row.window == limit.window
    })
}

/// The pre-turn spend gate over one session's hierarchy: its effective limits
/// on every scope, the policy modes, and the price table that decides whether
/// a model is priced.
#[derive(Debug, Clone)]
pub struct SpendEnforcer<'a> {
    prices: &'a PriceTable,
    policy: SpendEnforcerPolicy,
    limits: Vec<SpendLimit>,
}

impl<'a> SpendEnforcer<'a> {
    /// An enforcer of `limits` under `policy`, pricing with `prices`.
    pub fn new(
        prices: &'a PriceTable,
        policy: SpendEnforcerPolicy,
        limits: Vec<SpendLimit>,
    ) -> Self {
        Self {
            prices,
            policy,
            limits,
        }
    }

    /// The limits this enforcer evaluates.
    pub fn limits(&self) -> &[SpendLimit] {
        &self.limits
    }

    /// Decide whether `request` may be sent upstream, given the committed
    /// `spend` of the scopes it falls under. A limit with no spend row has
    /// spent nothing.
    ///
    /// The checks, in order:
    ///
    /// 1. Every USD and token cap. A subscription-backed turn is held to
    ///    the USD caps only when `subscription_accounting` is
    ///    `api_equivalent` or `both`. When several caps have tripped, the
    ///    most used one is reported (spec §"Layered Precedence and
    ///    Monotonic Tightening", item 3).
    /// 2. For a subscription-backed turn under `quota_only` or `both`, the
    ///    account's live window utilization against
    ///    `subscription_window_max_percent`.
    /// 3. When a USD cap applies and the price table cannot price the
    ///    request, `unpriced_model_policy`.
    pub fn check_turn_admission(
        &self,
        request: &TurnRequest<'_>,
        spend: &[ScopeSpend],
    ) -> TurnAdmission {
        let usd_applies = request
            .subscription
            .is_none_or(|_| self.policy.subscription_accounting.enforces_usd());
        let mut notices = Vec::new();
        let mut tripped: Option<SpendUtilization> = None;

        for limit in &self.limits {
            let spent = spend_row(spend, limit);
            let units = [
                (
                    SpendUnit::Usd,
                    limit.usd_microdollars.filter(|_| usd_applies),
                    spent.map_or(0, |row| row.spent_microdollars),
                ),
                (
                    SpendUnit::Tokens,
                    limit.tokens,
                    spent.map_or(0, |row| row.spent_tokens),
                ),
            ];
            for (unit, cap, spent) in units {
                let Some(cap) = cap else { continue };
                let utilization = SpendUtilization {
                    scope_kind: limit.scope_kind,
                    scope_id: limit.scope_id.clone(),
                    window: limit.window,
                    unit,
                    limit: cap,
                    spent,
                };
                if utilization.reached(limit.hard_limit_percent) {
                    if tripped.as_ref().is_none_or(|worst| utilization.more_used_than(worst)) {
                        tripped = Some(utilization);
                    }
                } else if utilization.reached(limit.soft_warn_percent) {
                    notices.push(SpendNotice::SoftWarning(utilization));
                }
            }
        }
        if let Some(utilization) = tripped {
            return TurnAdmission::Refused {
                refusal: SpendRefusal::BudgetExhausted(utilization),
            };
        }

        let window_cap = self
            .policy
            .subscription_window_max_percent
            .filter(|_| self.policy.subscription_accounting.enforces_window());
        if let (Some(reading), Some(max_percent)) = (request.subscription, window_cap) {
            match reading.used_percent {
                Some(used_percent) if used_percent >= f64::from(max_percent) => {
                    return TurnAdmission::Refused {
                        refusal: SpendRefusal::SubscriptionWindowExhausted {
                            account_id: reading.account_id.clone(),
                            used_percent,
                            max_percent,
                        },
                    };
                }
                Some(_) => {}
                None => notices.push(SpendNotice::SubscriptionWindowUnknown {
                    account_id: reading.account_id.clone(),
                }),
            }
        }

        if usd_applies
            && self.prices.rates(request.model, request.prompt_tokens, request.on).is_none()
        {
            if let Some(refusing) = self.unpriced_refusing_scope() {
                return TurnAdmission::Refused {
                    refusal: SpendRefusal::UnpricedModelUnderUsdBudget {
                        model: request.model.to_string(),
                        scope_kind: refusing.scope_kind,
                        scope_id: refusing.scope_id.clone(),
                    },
                };
            }
        }

        TurnAdmission::Admitted { notices }
    }

    /// Settle a turn that was admitted and has completed
    /// (`specs/Spend-Circuit-Breakers.md` §"Boundary 1", item 3, "Post-turn
    /// settlement").
    ///
    /// The turn is priced once with [`PriceTable::cost_microdollars`] from its
    /// provider-reported `usage`. `spend_after` is the committed spend of the
    /// scopes the turn falls under, read after the turn's entry was recorded,
    /// so it already includes the turn. Each limit at or above its
    /// `soft_warn_percent` is reported as a [`SpendCrossing`], and one at or
    /// above its `hard_limit_percent` also has its breaker armed.
    ///
    /// The function is pure. The caller persists the crossings with the
    /// ledger's conditional updates, which decide whether a crossing is the
    /// first one of its window, so a warning is emitted once per crossing.
    pub fn commit_turn_spend(
        &self,
        request: &TurnRequest<'_>,
        usage: &UsageBreakdown,
        spend_after: &[ScopeSpend],
    ) -> TurnSettlement {
        let cost_microdollars = self.prices.cost_microdollars(request.model, usage, request.on);
        let usd_applies = request
            .subscription
            .is_none_or(|_| self.policy.subscription_accounting.enforces_usd());
        let mut crossings = Vec::new();
        for (limit_index, limit) in self.limits.iter().enumerate() {
            let spent = spend_row(spend_after, limit);
            let units = [
                (
                    SpendUnit::Usd,
                    limit.usd_microdollars.filter(|_| usd_applies),
                    spent.map_or(0, |row| row.spent_microdollars),
                ),
                (
                    SpendUnit::Tokens,
                    limit.tokens,
                    spent.map_or(0, |row| row.spent_tokens),
                ),
            ];
            for (unit, cap, spent) in units {
                let Some(cap) = cap else { continue };
                let utilization = SpendUtilization {
                    scope_kind: limit.scope_kind,
                    scope_id: limit.scope_id.clone(),
                    window: limit.window,
                    unit,
                    limit: cap,
                    spent,
                };
                if utilization.reached(limit.soft_warn_percent) {
                    crossings.push(SpendCrossing {
                        limit_index,
                        breaker: utilization.reached(limit.hard_limit_percent),
                        utilization,
                    });
                }
            }
        }
        TurnSettlement {
            cost_microdollars,
            crossings,
        }
    }

    /// Decide whether a dispatch of `role_reservation` may start, given the
    /// committed spend and the in-flight reservations of the scopes it falls
    /// under (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", item 1:
    /// `remaining - reserved >= required`).
    ///
    /// For every limit and every unit it configures, the work fits when
    /// `committed + reserved + required` stays at or below the cap's
    /// effective hard threshold, `cap * hard_limit_percent / 100`. The
    /// comparison is exact, in `u128`. A limit whose threshold the work would
    /// exceed refuses it; when several do, the most used one is reported.
    ///
    /// A USD cap refuses a dispatch whose model is unpriced
    /// (`role_reservation.usd_microdollars` is `None`), under the same
    /// `unpriced_model_policy` the turn gate applies. Nothing is cancelled to
    /// make room: an admitted dispatch runs to completion, and only the next
    /// dispatch is refused.
    pub fn check_dispatch_admission(
        &self,
        scope: &DispatchScope<'_>,
        role_reservation: &RoleReservation,
    ) -> DispatchAdmission {
        // The most used tripped cap so far: its utilization, the exact total
        // the work would bring it to, and the figures the refusal reports.
        // Compared by `total / cap` through cross-multiplication, as
        // `SpendUtilization::more_used_than` does.
        let mut worst: Option<(SpendUtilization, u128, u64, u64)> = None;
        for limit in &self.limits {
            let committed_row = spend_row(scope.committed, limit);
            let reserved_row = spend_row(scope.reserved, limit);
            let units = [
                (
                    SpendUnit::Usd,
                    limit.usd_microdollars,
                    committed_row.map_or(0, |row| row.spent_microdollars),
                    reserved_row.map_or(0, |row| row.spent_microdollars),
                    role_reservation.usd_microdollars,
                ),
                (
                    SpendUnit::Tokens,
                    limit.tokens,
                    committed_row.map_or(0, |row| row.spent_tokens),
                    reserved_row.map_or(0, |row| row.spent_tokens),
                    Some(role_reservation.tokens),
                ),
            ];
            for (unit, cap, committed, reserved, required) in units {
                // An unpriced dispatch has no USD figure to weigh. It is
                // refused below, not skipped here, so a USD cap cannot be
                // bypassed by an unpriced model.
                let (Some(cap), Some(required)) = (cap, required) else {
                    continue;
                };
                let total = u128::from(committed) + u128::from(reserved) + u128::from(required);
                let threshold = u128::from(cap) * u128::from(limit.hard_limit_percent);
                if total * 100 <= threshold {
                    continue;
                }
                let utilization = SpendUtilization {
                    scope_kind: limit.scope_kind,
                    scope_id: limit.scope_id.clone(),
                    window: limit.window,
                    unit,
                    limit: cap,
                    spent: committed,
                };
                let more_used = match &worst {
                    None => true,
                    Some((worst_utilization, worst_total, _, _)) => {
                        total * u128::from(worst_utilization.limit) > *worst_total * u128::from(cap)
                    }
                };
                if more_used {
                    worst = Some((utilization, total, reserved, required));
                }
            }
        }
        if let Some((utilization, _, reserved, required)) = worst {
            return DispatchAdmission::Refused(DispatchRefusal {
                refusal: SpendRefusal::BudgetExhausted(utilization),
                reserved,
                required,
            });
        }

        if role_reservation.usd_microdollars.is_none()
            && self.limits.iter().any(|limit| limit.usd_microdollars.is_some())
        {
            if let Some(refusing) = self.unpriced_refusing_scope() {
                return DispatchAdmission::Refused(DispatchRefusal {
                    refusal: SpendRefusal::UnpricedModelUnderUsdBudget {
                        model: role_reservation.model.clone(),
                        scope_kind: refusing.scope_kind,
                        scope_id: refusing.scope_id.clone(),
                    },
                    reserved: 0,
                    required: 0,
                });
            }
        }
        DispatchAdmission::Admitted
    }

    /// The USD-capped limit that refuses an unpriced request, if any:
    /// under `refuse`, the first USD-capped limit; under
    /// `allow_if_token_capped`, the first USD-capped limit whose scope has no
    /// finite token cap on any window.
    fn unpriced_refusing_scope(&self) -> Option<&SpendLimit> {
        let mut usd_capped = self.limits.iter().filter(|limit| limit.usd_microdollars.is_some());
        match self.policy.unpriced_model_policy {
            UnpricedModelPolicy::Refuse => usd_capped.next(),
            UnpricedModelPolicy::AllowIfTokenCapped => usd_capped.find(|capped| {
                !self.limits.iter().any(|other| {
                    other.scope_kind == capped.scope_kind
                        && other.scope_id == capped.scope_id
                        && other.tokens.is_some()
                })
            }),
        }
    }
}

#[cfg(test)]
mod dispatch_tests {
    //! Pure decisions over exact integers: no mock stands in for the price
    //! table or the ledger, and the caps are the ones the test writes.
    //! `PriceTable::builtin` is the table the daemon itself uses.

    use super::*;

    fn role_limit(window: SpendWindowKind, tokens: Option<u64>, usd: Option<u64>) -> SpendLimit {
        SpendLimit {
            scope_kind: SpendScopeKind::Role,
            scope_id: "implementation".to_string(),
            window,
            usd_microdollars: usd,
            tokens,
            soft_warn_percent: 80,
            hard_limit_percent: 100,
        }
    }

    fn row(kind: SpendScopeKind, id: &str, window: SpendWindowKind, tokens: u64) -> ScopeSpend {
        ScopeSpend {
            scope_kind: kind,
            scope_id: id.to_string(),
            window,
            spent_microdollars: 0,
            spent_tokens: tokens,
        }
    }

    fn reservation(tokens: u64, usd: Option<u64>) -> RoleReservation {
        RoleReservation {
            role: "implementation".to_string(),
            model: "claude-sonnet-5-5".to_string(),
            usd_microdollars: usd,
            tokens,
        }
    }

    #[test]
    fn dispatch_fits_exactly_at_the_hard_threshold() {
        let prices = PriceTable::builtin().expect("built-in price table");
        let enforcer = SpendEnforcer::new(
            &prices,
            SpendEnforcerPolicy::default(),
            vec![role_limit(SpendWindowKind::Daily, Some(100_000), None)],
        );
        // 30,000 committed + 40,000 reserved + 30,000 required = the cap.
        let committed = [row(
            SpendScopeKind::Role,
            "implementation",
            SpendWindowKind::Daily,
            30_000,
        )];
        let reserved = [row(
            SpendScopeKind::Role,
            "implementation",
            SpendWindowKind::Daily,
            40_000,
        )];
        let admission = enforcer.check_dispatch_admission(
            &DispatchScope {
                committed: &committed,
                reserved: &reserved,
            },
            &reservation(30_000, None),
        );
        assert_eq!(admission, DispatchAdmission::Admitted);
    }

    #[test]
    fn dispatch_refused_one_token_past_the_threshold_reports_the_numbers() {
        let prices = PriceTable::builtin().expect("built-in price table");
        let enforcer = SpendEnforcer::new(
            &prices,
            SpendEnforcerPolicy::default(),
            vec![role_limit(SpendWindowKind::Daily, Some(100_000), None)],
        );
        let committed = [row(
            SpendScopeKind::Role,
            "implementation",
            SpendWindowKind::Daily,
            30_000,
        )];
        let reserved = [row(
            SpendScopeKind::Role,
            "implementation",
            SpendWindowKind::Daily,
            40_000,
        )];
        let admission = enforcer.check_dispatch_admission(
            &DispatchScope {
                committed: &committed,
                reserved: &reserved,
            },
            &reservation(30_001, None),
        );
        let DispatchAdmission::Refused(refusal) = admission else {
            panic!("one token past the threshold must be refused, got {admission:?}");
        };
        assert_eq!(refusal.reserved, 40_000);
        assert_eq!(refusal.required, 30_001);
        let SpendRefusal::BudgetExhausted(utilization) = refusal.refusal else {
            panic!("a tripped token cap is budget_exhausted");
        };
        assert_eq!(utilization.scope_id, "implementation");
        assert_eq!(utilization.unit, SpendUnit::Tokens);
        assert_eq!(utilization.limit, 100_000);
        assert_eq!(
            utilization.spent, 30_000,
            "the refusal names committed spend"
        );
    }

    #[test]
    fn in_flight_reservations_count_against_the_cap_not_only_committed_spend() {
        let prices = PriceTable::builtin().expect("built-in price table");
        let enforcer = SpendEnforcer::new(
            &prices,
            SpendEnforcerPolicy::default(),
            vec![role_limit(
                SpendWindowKind::PerCampaign,
                Some(100_000),
                None,
            )],
        );
        // Nothing committed yet: the cap would admit 20,000 on its own, but a
        // sibling's 90,000 reservation leaves no room.
        let reserved = [row(
            SpendScopeKind::Role,
            "implementation",
            SpendWindowKind::PerCampaign,
            90_000,
        )];
        let admission = enforcer.check_dispatch_admission(
            &DispatchScope {
                committed: &[],
                reserved: &reserved,
            },
            &reservation(20_000, None),
        );
        assert!(
            matches!(admission, DispatchAdmission::Refused(ref r) if r.reserved == 90_000),
            "the sibling's reservation must be counted: {admission:?}"
        );
        let alone = enforcer.check_dispatch_admission(
            &DispatchScope {
                committed: &[],
                reserved: &[],
            },
            &reservation(20_000, None),
        );
        assert_eq!(alone, DispatchAdmission::Admitted);
    }

    #[test]
    fn the_most_used_tripped_cap_is_reported() {
        let prices = PriceTable::builtin().expect("built-in price table");
        let org = SpendLimit {
            scope_kind: SpendScopeKind::Org,
            scope_id: "org".to_string(),
            window: SpendWindowKind::Daily,
            usd_microdollars: None,
            tokens: Some(1_000_000),
            soft_warn_percent: 80,
            hard_limit_percent: 100,
        };
        let enforcer = SpendEnforcer::new(
            &prices,
            SpendEnforcerPolicy::default(),
            vec![org, role_limit(SpendWindowKind::Daily, Some(100_000), None)],
        );
        let committed = [
            row(SpendScopeKind::Org, "org", SpendWindowKind::Daily, 999_000),
            row(
                SpendScopeKind::Role,
                "implementation",
                SpendWindowKind::Daily,
                90_000,
            ),
        ];
        let admission = enforcer.check_dispatch_admission(
            &DispatchScope {
                committed: &committed,
                reserved: &[],
            },
            &reservation(20_000, None),
        );
        let DispatchAdmission::Refused(refusal) = admission else {
            panic!("both caps are exceeded, so the dispatch is refused");
        };
        let SpendRefusal::BudgetExhausted(utilization) = refusal.refusal else {
            panic!("expected budget_exhausted");
        };
        // 110,000 / 100,000 (role) is more used than 1,019,000 / 1,000,000 (org).
        assert_eq!(utilization.scope_kind, SpendScopeKind::Role);
    }

    #[test]
    fn an_unpriced_dispatch_is_refused_under_a_usd_cap_and_admitted_without_one() {
        let prices = PriceTable::builtin().expect("built-in price table");
        let capped = SpendEnforcer::new(
            &prices,
            SpendEnforcerPolicy::default(),
            vec![role_limit(SpendWindowKind::Daily, None, Some(1_000_000))],
        );
        let admission = capped.check_dispatch_admission(
            &DispatchScope {
                committed: &[],
                reserved: &[],
            },
            &reservation(1_000, None),
        );
        assert!(
            matches!(
                admission,
                DispatchAdmission::Refused(DispatchRefusal {
                    refusal: SpendRefusal::UnpricedModelUnderUsdBudget { .. },
                    ..
                })
            ),
            "an unpriced model under a usd cap is refused, never guessed: {admission:?}"
        );

        let priced = capped.check_dispatch_admission(
            &DispatchScope {
                committed: &[],
                reserved: &[],
            },
            &reservation(1_000, Some(400_000)),
        );
        assert_eq!(priced, DispatchAdmission::Admitted);
    }

    /// Each limit is the cap of ONE scope over ONE window, so a turn is
    /// weighed only against that scope's spend in that window: a sibling
    /// scope of the same kind, another kind of scope with the same id, or
    /// the same scope's spend in another window never trips it, however far
    /// over the cap that spend is. The limit's own row still does.
    #[test]
    fn a_turn_limit_reads_only_its_own_scope_in_its_own_window() {
        let prices = PriceTable::builtin().expect("built-in price table");
        let enforcer = SpendEnforcer::new(
            &prices,
            SpendEnforcerPolicy::default(),
            vec![role_limit(SpendWindowKind::Daily, Some(100_000), None)],
        );
        let request = TurnRequest {
            model: "claude-sonnet-5-5",
            prompt_tokens: 1_000,
            on: None,
            subscription: None,
        };
        let elsewhere = [
            row(
                SpendScopeKind::Role,
                "review",
                SpendWindowKind::Daily,
                500_000,
            ),
            row(
                SpendScopeKind::Department,
                "implementation",
                SpendWindowKind::Daily,
                500_000,
            ),
            row(
                SpendScopeKind::Role,
                "implementation",
                SpendWindowKind::Weekly,
                500_000,
            ),
        ];
        assert!(
            matches!(
                enforcer.check_turn_admission(&request, &elsewhere),
                TurnAdmission::Admitted { .. }
            ),
            "spend of other scopes and windows tripped the limit"
        );
        let mut with_own = elsewhere.to_vec();
        with_own.push(row(
            SpendScopeKind::Role,
            "implementation",
            SpendWindowKind::Daily,
            100_000,
        ));
        assert!(matches!(
            enforcer.check_turn_admission(&request, &with_own),
            TurnAdmission::Refused { .. }
        ));
    }
}
