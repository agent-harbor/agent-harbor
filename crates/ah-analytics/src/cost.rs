// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-request and per-session cost and cache reports (Enabled Practices
//! EP14; `specs/LLM-Request-Capture.md` § "Planned Changes: Cost and Cache
//! Accounting").
//!
//! [`session_cost_report`] replays a session's recorded `LlmRequest` events
//! through the price table and the cache classifier of `ah_llm_cost` and
//! reports, per request and for the session: tokens by billing category, the
//! cache hit rate, the cost, each request's hit/partial/miss classification and
//! the misses that should have been hits, the per-prefix cache state with its
//! predicted expiry, and — for traffic attributed to a credentials account —
//! the API-equivalent cost beside the plan quota the account's telemetry
//! reports. Fork, alias and practice roll-ups are EP15.

use std::collections::BTreeMap;

use ah_llm_cost::{
    CacheClassifier, CacheObservation, CostBreakdown, PlanQuota, PrefixState, PriceTable,
    QuotaStatus, RequestCacheClass, UsageBreakdown,
};
use ah_rest_api_contract::{SessionEvent, SessionLlmRequestEvent};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// One request's line in a cost report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestCostReport {
    /// Position among the session's LLM requests, from 1.
    pub index: usize,
    pub timestamp: DateTime<Utc>,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_account: Option<String>,
    pub tokens: UsageBreakdown,
    /// `None` when the price table does not price the model: the report says
    /// so instead of inventing a rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<CostBreakdown>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// The price-table row the request was priced with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priced_as: Option<String>,
    pub cache: RequestCacheClass,
    /// Cache directives the request carried, when the capture recorded them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_directives: Option<ah_llm_cost::CacheDirectives>,
}

/// A miss a different schedule or layout would have turned into a hit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvoidableMiss {
    pub index: usize,
    pub reason: ah_llm_cost::MissReason,
    /// What the request's cache writes cost; a hit would have read instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_cost_usd: Option<f64>,
}

/// Subscription (or any credentials-account) traffic: API-equivalent cost
/// beside the plan quota the account's telemetry reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountCostReport {
    pub account: String,
    pub requests: usize,
    pub tokens: UsageBreakdown,
    /// What the traffic would cost at the providers' API rates.
    pub api_equivalent_cost_usd: f64,
    /// Requests the price table could not price (excluded from the cost).
    pub unpriced_requests: usize,
    pub quota: QuotaStatus,
}

/// The whole session report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCostReport {
    /// The price table's `version`, so every figure traces to its prices.
    pub price_table_version: String,
    pub requests: Vec<RequestCostReport>,
    pub tokens: UsageBreakdown,
    pub cost: CostBreakdown,
    pub cost_usd: f64,
    /// Requests whose model the table does not price (their cost is absent,
    /// not zero, and is not in `cost_usd`).
    pub unpriced_requests: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_rate: Option<f64>,
    pub misses_that_should_have_been_hits: Vec<AvoidableMiss>,
    /// Each cached prefix with its last write/read and predicted expiry.
    pub prefixes: Vec<PrefixState>,
    pub accounts: Vec<AccountCostReport>,
}

fn utf8(bytes: &Option<Vec<u8>>) -> Option<String> {
    bytes
        .as_ref()
        .map(|bytes| String::from_utf8_lossy(bytes).to_string())
        .filter(|s| !s.is_empty())
}

fn llm_requests(events: &[SessionEvent]) -> impl Iterator<Item = &SessionLlmRequestEvent> {
    events.iter().filter_map(|event| match event {
        SessionEvent::LlmRequest(request) => Some(request),
        _ => None,
    })
}

/// Build the cost report of one session's events.
///
/// `quotas` maps a credentials account name to its plan-usage telemetry
/// (`None` when the account has none); an account that is not in the map at
/// all is reported with an unknown quota too.
pub fn session_cost_report(
    events: &[SessionEvent],
    table: &PriceTable,
    quotas: &BTreeMap<String, Option<PlanQuota>>,
) -> SessionCostReport {
    let mut classifier = CacheClassifier::new();
    let mut requests = Vec::new();
    let mut tokens_total = UsageBreakdown::default();
    let mut cost_total = CostBreakdown::default();
    let mut unpriced = 0usize;
    let mut avoidable = Vec::new();
    let mut accounts: BTreeMap<String, AccountCostReport> = BTreeMap::new();

    for (position, request) in llm_requests(events).enumerate() {
        let index = position + 1;
        // Current producers stamp requests in milliseconds, older builds in
        // seconds; the price row and the cache lifetimes need the real time.
        let timestamp = crate::activity::event_datetime(request.timestamp).unwrap_or_default();
        let model = String::from_utf8_lossy(&request.model).to_string();
        let tokens = request
            .usage
            .as_ref()
            .map(|usage| {
                UsageBreakdown::from_usage(&ah_domain_types::TokenUsage::from(usage.as_ref()))
            })
            .unwrap_or_default();
        let capture = request.capture.as_deref();
        let observation = capture
            .and_then(|capture| capture.cache_observation.as_deref())
            .and_then(|bytes| CacheObservation::from_json_slice(bytes).ok());
        let cache = classifier.observe(timestamp, observation.as_ref(), &tokens);
        let priced = table.cost(&model, &tokens, Some(timestamp.date_naive()));

        tokens_total.add(&tokens);
        let (cost, cost_usd, priced_as) = match &priced {
            Some((rates, cost)) => {
                cost_total.add(cost);
                (
                    Some(*cost),
                    Some(cost.total()),
                    Some(format!("{}/{}", rates.provider, rates.model)),
                )
            }
            None => {
                unpriced += 1;
                (None, None, None)
            }
        };
        if cache.should_have_been_hit {
            if let Some(reason) = cache.miss_reason.clone() {
                avoidable.push(AvoidableMiss {
                    index,
                    reason,
                    write_cost_usd: cost.map(|cost| {
                        cost.cache_write_5m + cost.cache_write_1h + cost.cache_write_default
                    }),
                });
            }
        }

        let account = utf8(&request.serving_credential_account);
        if let Some(account) = account.as_ref() {
            let entry = accounts.entry(account.clone()).or_insert_with(|| AccountCostReport {
                account: account.clone(),
                requests: 0,
                tokens: UsageBreakdown::default(),
                api_equivalent_cost_usd: 0.0,
                unpriced_requests: 0,
                quota: QuotaStatus::from_telemetry(quotas.get(account).cloned().flatten()),
            });
            entry.requests += 1;
            entry.tokens.add(&tokens);
            match cost_usd {
                Some(usd) => entry.api_equivalent_cost_usd += usd,
                None => entry.unpriced_requests += 1,
            }
        }

        requests.push(RequestCostReport {
            index,
            timestamp,
            model,
            session_id: capture.and_then(|capture| utf8(&capture.session_id)),
            task_id: capture.and_then(|capture| utf8(&capture.task_id)),
            provider_host: capture.and_then(|capture| utf8(&capture.provider_host)),
            credential_account: account,
            tokens,
            cost,
            cost_usd,
            priced_as,
            cache,
            cache_directives: observation.map(|observation| observation.directives),
        });
    }

    SessionCostReport {
        price_table_version: table.version.clone(),
        requests,
        tokens: tokens_total,
        cost: cost_total,
        cost_usd: cost_total.total(),
        unpriced_requests: unpriced,
        cache_hit_rate: tokens_total.cache_hit_rate(),
        misses_that_should_have_been_hits: avoidable,
        prefixes: classifier.prefix_states(),
        accounts: accounts.into_values().collect(),
    }
}
