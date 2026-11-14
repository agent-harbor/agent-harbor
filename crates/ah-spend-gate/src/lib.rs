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
    PriceTable, ScopeSpend, SpendEnforcer, SpendEnforcerPolicy, SpendLimit, SpendRefusal,
    SpendUtilization, TurnAdmission, TurnRequest, UsageBreakdown, UsageDialect,
};
use ah_local_db::{AnyPool, SpendLedgerStore, SpendRecordOutcome, SpendTurn, SpendTurnScopes};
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

    /// The enforcer over this gate's limits (cheap: it borrows the prices).
    fn enforcer(&self) -> SpendEnforcer<'_> {
        SpendEnforcer::new(&self.prices, self.policy, self.limits.clone())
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
        Ok(self.enforcer().check_turn_admission(request, &spend))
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
        let enforcer = self.enforcer();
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
            let limit = &self.limits[crossing.limit_index];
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
/// `department:<id>` or `org`, as `specs/Spend-Circuit-Breakers.md` writes it.
pub fn scope_name(kind: SpendScopeKind, id: &str) -> String {
    match kind {
        SpendScopeKind::Branch => "branch".to_string(),
        SpendScopeKind::Campaign => "campaign".to_string(),
        SpendScopeKind::Role => format!("role:{id}"),
        SpendScopeKind::Department => format!("department:{id}"),
        SpendScopeKind::Org => "org".to_string(),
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
