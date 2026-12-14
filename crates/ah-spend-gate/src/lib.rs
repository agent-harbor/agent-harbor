// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The spend circuit-breaker's turn gate for one session
//! (`specs/Spend-Circuit-Breakers.md` §"Boundary 1"; milestone M3 of
//! `milestones/2026-10-22-Spend-Circuit-Breakers.milestones.org`).
//!
//! [`SpendGate`] is the I/O around the pure decisions of
//! `ah_llm_cost::SpendEnforcer`. It belongs to one session and holds that
//! session's scopes (its branch, campaign, role, team and organization), its
//! effective limits and the policy modes. The proxies call it twice per turn:
//!
//! * [`SpendGate::admit`] before a request is sent upstream. It reads the
//!   committed spend of the turn's scopes from the ledger
//!   (`SpendLedgerStore::turn_rollups`) and returns the enforcer's
//!   [`TurnAdmission`].
//! * [`SpendGate::settle`] when the response has completed. It prices the
//!   turn's provider-reported usage, records the turn in the ledger
//!   (`SpendLedgerStore::record_turn`, idempotent per request), and emits a
//!   [`BudgetEvent`] of each limit that crossed its soft threshold for the
//!   first time in its window and each whose breaker this turn armed.
//!
//! The one-per-crossing and one-per-trip guarantees come from the ledger's
//! conditional updates ([`SpendLedgerStore::mark_warned`],
//! [`SpendLedgerStore::arm_breaker`]), so two proxies settling turns of the
//! same window concurrently cannot both emit the same event.
//!
//! [`refusal_body`] builds the structured error of a refused turn: the body of
//! the `429 Too Many Requests` that names the tripped scope, window, unit,
//! limit and spent amount.

use std::sync::Arc;

use ah_domain_types::TokenUsageSource;
use ah_domain_types::spend::{SpendScopeKind, SpendTurnUsage, SpendUnit};
use ah_llm_cost::{
    DispatchAdmission, DispatchScope, PriceTable, RoleReservation, ScopeSpend, SpendEnforcer,
    SpendEnforcerPolicy, SpendLimit, SpendRefusal, SpendUtilization, TurnAdmission, TurnRequest,
    UsageBreakdown, UsageDialect,
};
use ah_local_db::{AnyPool, SpendLedgerStore, SpendRecordOutcome, SpendTurn, SpendTurnScopes};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Result type of the gate: its failures are the ledger's.
pub type Result<T> = std::result::Result<T, ah_local_db::Error>;

/// One session's spend gate: its scopes, limits, policy modes and the ledger.
#[derive(Clone)]
pub struct SpendGate {
    pool: AnyPool,
    prices: Arc<PriceTable>,
    policy: SpendEnforcerPolicy,
    limits: Vec<SpendLimit>,
    scopes: SpendTurnScopes,
}

/// One completed turn as the ledger records it, apart from its scopes.
#[derive(Debug, Clone, PartialEq)]
pub struct SettledTurn<'a> {
    /// The request's id within the session (the ledger's idempotency key).
    pub request_id: &'a str,
    /// The provider that served the turn.
    pub provider: &'a str,
    /// The account that served it, when known.
    pub credential_account: Option<&'a str>,
    /// The turn's tokens, the six categories of the provider's usage.
    pub usage: UsageBreakdown,
    /// When the turn settled, Unix milliseconds.
    pub recorded_at_ms: i64,
}

/// What settling a turn did.
#[derive(Debug, Clone, PartialEq)]
pub struct Settlement {
    /// `false` when the turn was already recorded (a replay): nothing changed.
    pub recorded: bool,
    /// The turn's API-equivalent cost, microdollars; `None` when unpriced.
    pub cost_microdollars: Option<u64>,
    /// Limits this turn took past `soft_warn_percent`, one per window and
    /// first crossing (`SpendWarning`).
    pub warnings: Vec<BudgetEvent>,
    /// Limits this turn took past `hard_limit_percent`, one per window and
    /// arming (`BudgetCircuitBreakerTripped`).
    pub breakers: Vec<BudgetEvent>,
}

/// A scope-window limit that a settled turn crossed, with the thresholds it
/// was checked against.
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetEvent {
    /// The utilization that crossed, in the unit that crossed.
    pub utilization: SpendUtilization,
    /// The limit's `soft_warn_percent`.
    pub soft_warn_percent: u8,
    /// The limit's `hard_limit_percent`.
    pub hard_limit_percent: u8,
}

impl SpendGate {
    /// The gate of a session whose turns fall under `scopes`, enforcing
    /// `limits` under `policy` and pricing with `prices`, over the ledger
    /// behind `pool`.
    pub fn new(
        pool: AnyPool,
        prices: Arc<PriceTable>,
        policy: SpendEnforcerPolicy,
        limits: Vec<SpendLimit>,
        scopes: SpendTurnScopes,
    ) -> Self {
        Self {
            pool,
            prices,
            policy,
            limits,
            scopes,
        }
    }

    /// The scopes of the session's turns.
    pub fn scopes(&self) -> &SpendTurnScopes {
        &self.scopes
    }

    /// The enforcer over `limits` (cheap: it borrows the prices).
    fn enforcer(&self, limits: Vec<SpendLimit>) -> SpendEnforcer<'_> {
        SpendEnforcer::new(&self.prices, self.policy, limits)
    }

    /// This gate's limits as they stand at `now_ms`: each policy cap raised
    /// by the top-ups approved for its window (`spend_budget_overrides`), so
    /// the ceiling every decision weighs is `base_policy_ceiling +
    /// sum(active_overrides)` (`specs/Spend-Circuit-Breakers.md` § "Authority
    /// Check and Audit Trail"). A top-up raises only a unit the policy caps;
    /// an uncapped unit stays uncapped. The order is the policy's, so an
    /// index into the result is an index into [`Self::limits`].
    ///
    /// Boxed: it is awaited inside the admission futures of the server's
    /// request handlers, whose frames an unoptimized build keeps close to a
    /// test thread's stack, so it hands them a pointer instead of its state.
    pub fn effective_limits(
        &self,
        now_ms: i64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<SpendLimit>>> + Send + '_>>
    {
        Box::pin(async move {
            let store = SpendLedgerStore::new(&self.pool);
            let org_id = self.scopes.org_id.as_str();
            let mut limits = Vec::with_capacity(self.limits.len());
            for limit in &self.limits {
                let mut effective = limit.clone();
                if let Some(key) =
                    self.scopes.rollup_key(limit.scope_kind, &limit.scope_id, limit.window, now_ms)
                {
                    let (usd, tokens) = store.override_totals(org_id, &key).await?;
                    effective.usd_microdollars =
                        effective.usd_microdollars.map(|cap| cap.saturating_add(usd));
                    effective.tokens = effective.tokens.map(|cap| cap.saturating_add(tokens));
                }
                limits.push(effective);
            }
            Ok(limits)
        })
    }

    /// The committed spend of every scope-window row a turn of this session
    /// at `now_ms` would update, read from the ledger.
    async fn committed_spend(&self, now_ms: i64) -> Result<Vec<ScopeSpend>> {
        let rows = SpendLedgerStore::new(&self.pool).turn_rollups(&self.scopes, now_ms).await?;
        Ok(rows
            .into_iter()
            .map(|row| ScopeSpend {
                scope_kind: row.key.scope_kind,
                scope_id: row.key.scope_id,
                window: row.key.window_kind,
                spent_microdollars: row.spent_microdollars,
                spent_tokens: row.spent_tokens,
            })
            .collect())
    }

    /// The pre-turn decision: whether `request` may be sent upstream, given
    /// the committed spend at `now_ms`.
    pub async fn admit(&self, request: &TurnRequest<'_>, now_ms: i64) -> Result<TurnAdmission> {
        let spend = self.committed_spend(now_ms).await?;
        let limits = self.effective_limits(now_ms).await?;
        Ok(self.enforcer(limits).check_turn_admission(request, &spend))
    }

    /// Settle a completed turn: record it in the ledger, then report the
    /// limits it crossed.
    ///
    /// The entry and every rollup are written in one ledger transaction. A
    /// turn already recorded under the same request id is a no-op
    /// ([`Settlement::recorded`] is `false`), so a replayed settlement emits
    /// nothing twice.
    pub async fn settle(
        &self,
        request: &TurnRequest<'_>,
        turn: &SettledTurn<'_>,
    ) -> Result<Settlement> {
        let limits = self.effective_limits(turn.recorded_at_ms).await?;
        let enforcer = self.enforcer(limits.clone());
        let cost_microdollars =
            self.prices.cost_microdollars(request.model, &turn.usage, request.on);
        let store = SpendLedgerStore::new(&self.pool);
        let entry = SpendTurn {
            scopes: self.scopes.clone(),
            request_id: turn.request_id.to_string(),
            provider: turn.provider.to_string(),
            model: request.model.to_string(),
            credential_account: turn.credential_account.map(str::to_string),
            usage: SpendTurnUsage::from(turn.usage),
            cost_microdollars,
            recorded_at_ms: turn.recorded_at_ms,
        };
        if store.record_turn(&entry).await? == SpendRecordOutcome::AlreadyRecorded {
            return Ok(Settlement {
                recorded: false,
                cost_microdollars,
                warnings: Vec::new(),
                breakers: Vec::new(),
            });
        }

        let spend = self.committed_spend(turn.recorded_at_ms).await?;
        let settlement = enforcer.commit_turn_spend(request, &turn.usage, &spend);
        let org_id = self.scopes.org_id.as_str();
        let mut warnings = Vec::new();
        let mut breakers = Vec::new();
        for crossing in settlement.crossings {
            let limit = &limits[crossing.limit_index];
            let Some(key) = self.scopes.rollup_key(
                limit.scope_kind,
                &limit.scope_id,
                limit.window,
                turn.recorded_at_ms,
            ) else {
                continue;
            };
            let event = BudgetEvent {
                utilization: crossing.utilization,
                soft_warn_percent: limit.soft_warn_percent,
                hard_limit_percent: limit.hard_limit_percent,
            };
            if store.mark_warned(org_id, &key, i64::from(limit.soft_warn_percent)).await? {
                warnings.push(event.clone());
            }
            if crossing.breaker && store.arm_breaker(org_id, &key, turn.recorded_at_ms).await? {
                breakers.push(event);
            }
        }
        Ok(Settlement {
            recorded: true,
            cost_microdollars,
            warnings,
            breakers,
        })
    }
}

impl SpendGate {
    /// The breaker a turn refusal stands for, for the session's recorder
    /// (`specs/Spend-Circuit-Breakers.md` §"Boundary 1", item 1: a refused
    /// turn signals the recorder so the session parks in `PausedByBudget`).
    ///
    /// A refused turn of a session whose own settlement never armed the
    /// breaker is how a campaign's running sibling learns that a shared cap
    /// tripped: it finished its turn, and its next one is refused here.
    /// `Some` for a tripped USD or token cap of this gate, with that limit's
    /// thresholds; `None` for a subscription-window or unpriced-model
    /// refusal, which no budget approval clears.
    ///
    /// Two limits can cap one scope-window: a task's own ceiling and the
    /// policy's `per_campaign` cap are both caps on the task's `campaign`
    /// row. The limit that refused is the one that caps the refused unit, so
    /// its thresholds, not the other's, are the trip's.
    pub fn refused_breaker(&self, refusal: &SpendRefusal) -> Option<BudgetEvent> {
        let SpendRefusal::BudgetExhausted(utilization) = refusal else {
            return None;
        };
        let limit = self.limits.iter().find(|limit| {
            limit.scope_kind == utilization.scope_kind
                && limit.scope_id == utilization.scope_id
                && limit.window == utilization.window
                && match utilization.unit {
                    SpendUnit::Usd => limit.usd_microdollars.is_some(),
                    SpendUnit::Tokens => limit.tokens.is_some(),
                    SpendUnit::SubscriptionWindowPercent => false,
                }
        })?;
        Some(BudgetEvent {
            utilization: utilization.clone(),
            soft_warn_percent: limit.soft_warn_percent,
            hard_limit_percent: limit.hard_limit_percent,
        })
    }

    /// The committed spend of every limit's scope and window at `now_ms`,
    /// read per limit from the ledger (`SpendLedgerStore::rollup`). A limit
    /// with no row has spent nothing and is absent from the result.
    ///
    /// Unlike [`SpendGate::admit`]'s reads, this does not walk the turn's own
    /// rollup keys: a dispatch or a warning concerns limits whose scope is not
    /// the turn's (a role's cap evaluated for a child that has no turn yet).
    pub async fn committed_by_limit(&self, now_ms: i64) -> Result<Vec<ScopeSpend>> {
        let store = SpendLedgerStore::new(&self.pool);
        let org_id = self.scopes.org_id.as_str();
        let mut committed = Vec::new();
        for limit in &self.limits {
            let Some(key) =
                self.scopes.rollup_key(limit.scope_kind, &limit.scope_id, limit.window, now_ms)
            else {
                continue;
            };
            if let Some(row) = store.rollup(org_id, &key).await? {
                committed.push(ScopeSpend {
                    scope_kind: row.key.scope_kind,
                    scope_id: row.key.scope_id,
                    window: row.key.window_kind,
                    spent_microdollars: row.spent_microdollars,
                    spent_tokens: row.spent_tokens,
                });
            }
        }
        Ok(committed)
    }

    /// The dispatch decision for work that would run as this gate's scopes
    /// (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", item 1): whether
    /// `role` may start, given the committed spend of its scopes and the
    /// `reserved` amounts of sibling sub-sessions already admitted.
    ///
    /// `reserved` is built by the caller from its own view of in-flight work,
    /// because only the caller knows which sessions are still running.
    pub async fn admit_dispatch(
        &self,
        reserved: &[ScopeSpend],
        role: &RoleReservation,
        now_ms: i64,
    ) -> Result<DispatchAdmission> {
        let committed = self.committed_by_limit(now_ms).await?;
        let limits = self.effective_limits(now_ms).await?;
        Ok(self.enforcer(limits).check_dispatch_admission(
            &DispatchScope {
                committed: &committed,
                reserved,
            },
            role,
        ))
    }

    /// The soft warning due at `now_ms`: the most used scope-window that is
    /// at or above its `soft_warn_percent` and below its hard threshold
    /// ([`active_warning`]). `None` when no scope is in that band.
    pub async fn warning(&self, now_ms: i64) -> Result<Option<BudgetWarning>> {
        let committed = self.committed_by_limit(now_ms).await?;
        Ok(active_warning(
            &self.effective_limits(now_ms).await?,
            &committed,
        ))
    }
}

/// The soft warning a set of committed spend puts a campaign's scopes in, as
/// `GET /api/v1/tasks/{taskId}/budget` reports it and the Manager's context
/// carries it (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", item 2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetWarning {
    /// The scope in its wire spelling: `branch`, `campaign`, `role:<id>`,
    /// `department:<id>` or `org`.
    pub scope: String,
    /// The window: `per_branch`, `per_campaign`, `daily`, `weekly` or `monthly`.
    pub window: String,
    /// The most used unit of that scope and window, as a percentage of its cap.
    pub used_percent: f64,
    /// What is left of the scope's USD cap in this window, in dollars; `None`
    /// when the window has no USD cap.
    pub remaining_usd: Option<f64>,
    /// What is left of the scope's token cap in this window; `None` when it
    /// has no token cap.
    pub remaining_tokens: Option<u64>,
}

/// The most used scope-window whose committed spend is at or above its
/// `soft_warn_percent` and below its `hard_limit_percent`, or `None`.
///
/// Exact integer arithmetic (`spent * 100 >= cap * percent`), as the turn gate
/// uses. A scope at or past its hard threshold is not a warning: it is
/// refused, and the refusal reports it.
pub fn active_warning(limits: &[SpendLimit], committed: &[ScopeSpend]) -> Option<BudgetWarning> {
    let mut best: Option<(&SpendLimit, f64, u64)> = None;
    for limit in limits {
        let row = committed.iter().find(|row| {
            row.scope_kind == limit.scope_kind
                && row.scope_id == limit.scope_id
                && row.window == limit.window
        });
        let spent_usd = row.map_or(0, |row| row.spent_microdollars);
        let spent_tokens = row.map_or(0, |row| row.spent_tokens);
        for (cap, spent) in [
            (limit.usd_microdollars, spent_usd),
            (limit.tokens, spent_tokens),
        ] {
            let Some(cap) = cap else { continue };
            let in_band = u128::from(spent) * 100
                >= u128::from(cap) * u128::from(limit.soft_warn_percent)
                && u128::from(spent) * 100 < u128::from(cap) * u128::from(limit.hard_limit_percent);
            if !in_band {
                continue;
            }
            let used = if cap == 0 {
                f64::INFINITY
            } else {
                spent as f64 * 100.0 / cap as f64
            };
            if best.as_ref().is_none_or(|(_, best_used, _)| used > *best_used) {
                best = Some((limit, used, cap));
            }
        }
    }
    let (limit, used_percent, _) = best?;
    let remaining = |cap: Option<u64>, spent: fn(&ScopeSpend) -> u64| {
        cap.map(|cap| {
            let row = committed.iter().find(|row| {
                row.scope_kind == limit.scope_kind
                    && row.scope_id == limit.scope_id
                    && row.window == limit.window
            });
            cap.saturating_sub(row.map_or(0, spent))
        })
    };
    let remaining_usd = remaining(limit.usd_microdollars, |row| row.spent_microdollars);
    let remaining_tokens = remaining(limit.tokens, |row| row.spent_tokens);
    Some(BudgetWarning {
        scope: scope_name(limit.scope_kind, &limit.scope_id),
        window: limit.window.as_str().to_string(),
        used_percent,
        remaining_usd: remaining_usd.map(|micro| micro as f64 / 1_000_000.0),
        remaining_tokens,
    })
}

/// The token usage of a completed response body, normalized the way every
/// consumer reads it (`ah_llm_cost::response_usage` then
/// `ah_llm_cost::normalize_usage`). Works on a JSON document and on a
/// streamed SSE body. `None` when the body reports no usage.
pub fn usage_of_response(dialect: UsageDialect, body: &[u8]) -> Option<UsageBreakdown> {
    let usage = ah_llm_cost::response_usage(body)?;
    let typed = ah_llm_cost::normalize_usage(dialect, &usage, TokenUsageSource::ProxyResponse);
    Some(UsageBreakdown::from_usage(&typed))
}

/// The wire name of a scope: `branch`, `campaign`, `role:<id>`,
/// `department:<id>`, `org` or `manager-own:<user>`, as `specs/Spend-Circuit-Breakers.md` writes it.
pub fn scope_name(kind: SpendScopeKind, id: &str) -> String {
    match kind {
        SpendScopeKind::Branch => "branch".to_string(),
        SpendScopeKind::Campaign => "campaign".to_string(),
        SpendScopeKind::Role => format!("role:{id}"),
        SpendScopeKind::Department => format!("department:{id}"),
        SpendScopeKind::Org => "org".to_string(),
        SpendScopeKind::ManagerOwn => format!("manager-own:{id}"),
    }
}

/// A limit value on the wire: USD as decimal dollars, tokens as a count.
fn wire_value(unit: SpendUnit, value: u64) -> Value {
    match unit {
        SpendUnit::Usd => json!(value as f64 / 1_000_000.0),
        _ => json!(value),
    }
}

/// The wire name of a unit.
fn unit_name(unit: SpendUnit) -> &'static str {
    match unit {
        SpendUnit::Usd => "usd",
        SpendUnit::Tokens => "tokens",
        SpendUnit::SubscriptionWindowPercent => "subscription_window_percent",
    }
}

/// The structured error of a refused turn (`specs/Spend-Circuit-Breakers.md`
/// §"Boundary 1", item 1): a budget tripped names its scope, window, unit,
/// limit and spent amount. A refusal of an unpriced model names the model and
/// the scope that refuses it, under the code `unpriced_model_under_usd_budget`.
pub fn refusal_body(refusal: &SpendRefusal, session_id: &str, campaign_id: Option<&str>) -> Value {
    let (error_type, code, message, detail) = match refusal {
        SpendRefusal::BudgetExhausted(utilization) => {
            let scope = scope_name(utilization.scope_kind, &utilization.scope_id);
            let message = format!(
                "Session paused by hard spend circuit-breaker ({scope} {window} {unit}: {spent} / {limit}).",
                window = utilization.window.as_str(),
                unit = unit_name(utilization.unit),
                spent = wire_value(utilization.unit, utilization.spent),
                limit = wire_value(utilization.unit, utilization.limit),
            );
            (
                "budget_circuit_breaker_tripped",
                "budget_exhausted",
                message,
                json!({
                    "scope": scope,
                    "window": utilization.window.as_str(),
                    "unit": unit_name(utilization.unit),
                    "limit": wire_value(utilization.unit, utilization.limit),
                    "spent": wire_value(utilization.unit, utilization.spent),
                }),
            )
        }
        SpendRefusal::SubscriptionWindowExhausted {
            account_id,
            used_percent,
            max_percent,
        } => (
            "budget_circuit_breaker_tripped",
            "budget_exhausted",
            format!(
                "Subscription account {account_id} is at {used_percent:.1}% of its window (cap {max_percent}%)."
            ),
            json!({
                "scope": format!("subscription_account:{account_id}"),
                "window": "subscription_window",
                "unit": unit_name(SpendUnit::SubscriptionWindowPercent),
                "limit": max_percent,
                "spent": used_percent,
            }),
        ),
        SpendRefusal::UnpricedModelUnderUsdBudget {
            model,
            scope_kind,
            scope_id,
        } => (
            "budget_refused",
            "unpriced_model_under_usd_budget",
            format!(
                "Model {model} has no price while a USD cap applies to {}.",
                scope_name(*scope_kind, scope_id)
            ),
            json!({ "model": model }),
        ),
    };
    let mut error = json!({
        "type": error_type,
        "code": code,
        "message": message,
        "sessionId": session_id,
        "campaignId": campaign_id,
    });
    if let (Value::Object(fields), Value::Object(extra)) = (&mut error, detail) {
        fields.extend(extra);
    }
    json!({ "error": error })
}
