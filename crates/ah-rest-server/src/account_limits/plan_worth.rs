// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The store join of the plan-cost oracle (`specs/Credentials-Management.md`
//! § Plan cost; `specs/Account-Limits-Dashboard.md` AL-AREQ12; milestone M6).
//!
//! It reads the two inputs of `ah_account_limits::plan_cost` from the local
//! store: the account's served requests, from the session events of kind
//! `llm_usage` of every session (priced by `ah_llm_cost::plan_worth`), and the
//! weekly window's readings, from `AccountLimitStore::history`. The estimate
//! itself is the engine's; this module only assembles its inputs.

use ah_account_limits::model::WindowKind;
use ah_account_limits::plan_cost::{
    self, CapacityEstimate, PlanState, Prior, ServedUsage, WindowReading,
};
use ah_llm_cost::PriceTable;
use ah_llm_cost::plan_priors::{
    PlanPriors, claude_plan_for, plan_price_usd_month, windows_per_month,
};
use ah_llm_cost::plan_worth::{ServedRequest, served_request};
use ah_local_db::{AccountLimitStore, Database, SessionEventStore, WindowKey};
use ah_rest_api_contract::SessionEvent as ContractEvent;
use anyhow::{Result, anyhow};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

/// The session-event kind of a served request's usage record.
pub const LLM_USAGE_KIND: &str = "llm_usage";

/// Every served request the store holds, priced and classed, in the order the
/// store returns them. A record that names no account, has no usage, is in no
/// class or is not priced is left out (see `ah_llm_cost::plan_worth`).
pub async fn served_requests(db: &Database, org_id: &str) -> Result<Vec<ServedRequest>> {
    let table = PriceTable::builtin_shared()
        .ok_or_else(|| anyhow!("the built-in price table does not load"))?;
    let rows = SessionEventStore::for_database(db, org_id)
        .find_with_text(LLM_USAGE_KIND, "")
        .await?;
    let mut served = Vec::new();
    for row in rows {
        let Some(payload) = row.payload.as_deref() else {
            continue;
        };
        // A payload that does not decode, or is not a usage record, is not a
        // served request; the other kinds of this query's rows never are.
        let Ok(ContractEvent::LlmUsage(event)) = serde_json::from_str::<ContractEvent>(payload)
        else {
            continue;
        };
        let record = ah_llm_usage::usage_record(&event);
        if let Some(request) = served_request(&record, table) {
            served.push(request);
        }
    }
    Ok(served)
}

/// One window's readings of an account, oldest first, from the store's history
/// (`AccountLimitStore::history`). An observation without a `used_percent` is
/// not a reading and is left out.
pub async fn window_readings(
    db: &Database,
    org_id: &str,
    account_id: &str,
    window_kind: WindowKind,
    scope: &str,
    limit: i64,
) -> Result<Vec<WindowReading>> {
    let key = WindowKey {
        account_id,
        window_kind,
        scope,
    };
    let rows = AccountLimitStore::for_database(db).history(org_id, key, None, limit).await?;
    let mut readings: Vec<WindowReading> = rows
        .into_iter()
        .filter_map(|row| {
            let values = &row.observation.values;
            Some(WindowReading {
                at_ms: values.observed_at_ms,
                used_percent: values.used_percent?,
                reset_at_ms: values.reset_at_ms,
            })
        })
        .collect();
    readings.sort_by_key(|reading| reading.at_ms);
    Ok(readings)
}

/// The served requests of `account_id`, as the engine reads them. The engine
/// sorts them itself; `at_ms` is the request's completion time.
pub fn engine_usage(served: &[ServedRequest], account_id: &str) -> Vec<ServedUsage> {
    served
        .iter()
        .filter(|request| request.account == account_id)
        .map(|request| ServedUsage {
            at_ms: i64::try_from(request.at_ms).unwrap_or(i64::MAX),
            usd: request.usd,
            class: request.class.to_string(),
            mode: request.mode.to_string(),
        })
        .collect()
}

/// One plan's worth row of the listing: one account's Claude plan for one
/// model class (`opus`, standard mode), with its estimate of `K`, its basis and
/// the month's worth (`specs/Account-Limits-Dashboard.md` AL-AREQ12).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PlanWorthRow {
    pub account_id: String,
    /// The `ah_llm_cost` plan row's name, `claude-pro`, `claude-max` or `claude-ultra`.
    pub plan: String,
    /// True for a bare `max` priced as Claude Max by default (operator decision,
    /// 2026-11-15). Every surface shows it.
    pub assumed_tier: bool,
    pub model_class: String,
    /// The window the worth is for (`weekly`).
    pub window: String,
    pub plan_price_usd_month: f64,
    /// The point estimate `K`, API-equivalent USD of one full window.
    pub k_usd: f64,
    /// The 90% interval of `K`.
    pub k_interval_90_usd: (f64, f64),
    /// `prior`, `blended` or `measured`.
    pub state: String,
    /// Usable window observations behind the measurement.
    pub observations: usize,
    /// `K` times the windows of the kind in a month: what a month of the plan is
    /// worth, API-equivalent USD.
    pub worth_month_usd: f64,
    /// `worth_month_usd` per dollar of the plan's price.
    pub worth_per_dollar: Option<f64>,
}

/// The plan-worth listing: every priced account's rows, with the time it was
/// computed (`GET /api/v1/account-limits/plan-worth`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanWorthList {
    pub now_ms: i64,
    pub rows: Vec<PlanWorthRow>,
}

/// The estimate of `K` for one account's Claude plan, weekly window, model
/// class `opus`, standard mode, as the listing shows it. `None` when the plan
/// tier is unpriced, no prior row is in force on `today`, or there is neither a
/// prior nor a measurement.
pub fn plan_worth_row(
    priors: &PlanPriors,
    account_id: &str,
    plan_tier: &str,
    served: &[ServedUsage],
    readings: &[WindowReading],
    today: NaiveDate,
) -> Option<PlanWorthRow> {
    let choice = claude_plan_for(plan_tier)?;
    let row = priors.row_in_force("anthropic", choice.plan, "opus", "weekly", today);
    let prior = row.map(|row| Prior {
        low: row.low,
        median: row.median,
        high: row.high,
    });
    let estimate: CapacityEstimate =
        plan_cost::estimate(prior, readings, served, "opus", "standard")?;
    let price = plan_price_usd_month(None, row)?;
    let per_month = windows_per_month("weekly")?;
    let worth_month_usd = estimate.k_usd * per_month;
    let state = match estimate.state {
        PlanState::Prior => "prior",
        PlanState::Blended => "blended",
        PlanState::Measured => "measured",
    };
    Some(PlanWorthRow {
        account_id: account_id.to_string(),
        plan: choice.plan.to_string(),
        assumed_tier: choice.assumed_tier,
        model_class: "opus".to_string(),
        window: "weekly".to_string(),
        plan_price_usd_month: price,
        k_usd: estimate.k_usd,
        k_interval_90_usd: estimate.interval_90,
        state: state.to_string(),
        observations: estimate.observations,
        worth_month_usd,
        worth_per_dollar: (price > 0.0).then(|| worth_month_usd / price),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::DEFAULT_TENANT_ID;
    use ah_rest_api_contract::{SessionLlmUsageEvent, TokenUsage};
    use std::sync::Arc;

    fn request(account: &str, at_ms: u64, class: &'static str) -> ServedRequest {
        ServedRequest {
            account: account.to_string(),
            at_ms,
            usd: 2.5,
            class,
            mode: "standard",
        }
    }

    #[test]
    fn a_bare_max_is_claude_max_and_marked_assumed_and_other_labels_are_unpriced() {
        let priors = PlanPriors::builtin().unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        // No readings and no served usage: the prior alone is the estimate.
        let max = plan_worth_row(&priors, "claude:work", "max", &[], &[], today).unwrap();
        assert_eq!(max.plan, "claude-max");
        assert!(max.assumed_tier);
        assert_eq!(max.state, "prior");
        assert!(
            (max.k_usd - 775.0).abs() < 1e-9,
            "Max's weekly median is 775"
        );
        assert!((max.worth_month_usd - 775.0 * 30.45 / 7.0).abs() < 1e-6);
        let ultra = plan_worth_row(&priors, "claude:big", "max_20x", &[], &[], today).unwrap();
        assert_eq!(ultra.plan, "claude-ultra");
        assert!(!ultra.assumed_tier);
        let pro = plan_worth_row(&priors, "claude:pro", "pro", &[], &[], today).unwrap();
        assert!(!pro.assumed_tier);
        assert!(plan_worth_row(&priors, "claude:team", "team", &[], &[], today).is_none());
    }

    #[test]
    fn engine_usage_keeps_only_the_account_and_converts_its_fields() {
        let served = vec![
            request("claude:work", 1_000, "opus"),
            request("claude:home", 2_000, "opus"),
            request("claude:work", 3_000, "sol"),
        ];
        let usage = engine_usage(&served, "claude:work");
        assert_eq!(usage.len(), 2);
        assert_eq!(usage[0].at_ms, 1_000);
        assert_eq!(usage[0].class, "opus");
        assert_eq!(usage[0].mode, "standard");
        assert!((usage[1].usd - 2.5).abs() < 1e-12);
        assert!(engine_usage(&served, "claude:none").is_empty());
    }

    /// A usage event of `account` on `model`, completed at `at_ms`, with
    /// `input` uncached input tokens and no account when `account` is empty.
    fn usage_event(account: &str, model: &str, at_ms: u64, input: u64) -> SessionLlmUsageEvent {
        SessionLlmUsageEvent {
            request_id: format!("{account}-{at_ms}").into_bytes(),
            role: b"main".to_vec(),
            model: model.as_bytes().to_vec(),
            usage: Some(Arc::new(TokenUsage {
                input_tokens: Some(input),
                output_tokens: Some(0),
                ..TokenUsage::default()
            })),
            source: b"remote-proxy".to_vec(),
            account: (!account.is_empty()).then(|| account.as_bytes().to_vec()),
            started_at_ms: at_ms - 1_000,
            completed_at_ms: at_ms,
            ..Default::default()
        }
    }

    /// The store join reads the `llm_usage` events of every session of the
    /// organization, in session order, and skips what is not a served request
    /// (another kind, an undecodable payload, no account). A model in no
    /// described class is kept as `other`, so its movement is not read as drain.
    #[tokio::test]
    async fn served_requests_reads_every_session_and_keeps_other_classes() {
        let db = Database::open_in_memory().await.expect("database");
        let store = SessionEventStore::for_database(&db, DEFAULT_TENANT_ID);
        let payload = |event: SessionLlmUsageEvent| {
            serde_json::to_string(&ContractEvent::LlmUsage(event)).expect("json")
        };
        store
            .append(
                "sess-a",
                LLM_USAGE_KIND,
                Some(&payload(usage_event(
                    "claude:work",
                    "claude-opus-5-5",
                    1_000_000,
                    1_000_000,
                ))),
            )
            .await
            .expect("append");
        store.append("sess-a", "status", Some("{}")).await.expect("append");
        store
            .append("sess-a", LLM_USAGE_KIND, Some("not a usage record"))
            .await
            .expect("append");
        store
            .append(
                "sess-b",
                LLM_USAGE_KIND,
                Some(&payload(usage_event(
                    "claude:work",
                    "claude-sonnet-5-5",
                    2_000_000,
                    1_000_000,
                ))),
            )
            .await
            .expect("append");
        store
            .append(
                "sess-b",
                LLM_USAGE_KIND,
                Some(&payload(usage_event(
                    "claude:home",
                    "claude-opus-5-5",
                    3_000_000,
                    1_000_000,
                ))),
            )
            .await
            .expect("append");
        store
            .append(
                "sess-b",
                LLM_USAGE_KIND,
                Some(&payload(usage_event(
                    "",
                    "claude-opus-5-5",
                    4_000_000,
                    1_000_000,
                ))),
            )
            .await
            .expect("append");

        let served = served_requests(&db, DEFAULT_TENANT_ID).await.expect("join");
        let seen: Vec<(&str, &str, u64)> = served
            .iter()
            .map(|request| (request.account.as_str(), request.class, request.at_ms))
            .collect();
        assert_eq!(
            seen,
            [
                ("claude:work", "opus", 1_000_000),
                ("claude:work", "other", 2_000_000),
                ("claude:home", "opus", 3_000_000),
            ]
        );
        assert!(served.iter().all(|request| request.usd > 0.0));
    }
}
