// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire contract of a session's usage summary
//! (`specs/REST-Service/API.md` § "Session Usage Summary"; `specs/LLM-Request-Capture.md` LRC-AREQ2 and
//! LRC-AREQ3; milestone M12a of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! `GET /api/v1/sessions/{id}/usage-summary` and the `detail` level of
//! `GET /api/v1/sessions/{id}/watch` carry one [`SessionUsageSummary`]: the figures of the session's status row (its cost,
//! spending rate and context occupancy) for a client that holds no price
//! table and no ledger rules. The server computes them with `ah_llm_cost`
//! from the session's usage records; this module only names the wire shape.
//!
//! Field names are camelCase. Dollars are integer millionths of a dollar
//! (`...MicroUsd`, `...MicroUsdPerHour`) and token counts are unsigned
//! integers, so no figure is a float on the wire. The answer holds no
//! record's text.

use serde::{Deserialize, Serialize};

/// The default width of the spending-rate window, minutes
/// (`ah_llm_cost::session_cost::MAX_RATE_WINDOW_MINUTES`).
pub const USAGE_SUMMARY_RATE_WINDOW_MINUTES: u64 = 5;

/// A session's cost, spending rate and context occupancy, computed by the
/// server from the session's usage records.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionUsageSummary {
    /// The session.
    pub session_id: String,
    /// When the summary was computed (the rate is the rate at this moment),
    /// Unix milliseconds. The only field a stream frame may differ in without
    /// being a change.
    pub as_of_ms: u64,
    /// A usage source is attached to the session: the server holds usage
    /// records of it, or a remote proxy announced it. `false` means a client
    /// shows no cost or context chip.
    pub usage_source: bool,
    /// How many requests are counted (each request id once). `0` with
    /// `usageSource` true is the `0% ctx` of a session before its first main
    /// request.
    pub requests: u64,
    /// Some request is counted only from the agent's transcript, or records
    /// were lost on their way: the true figures are at least these.
    pub partial: bool,
    /// Some request's output was estimated (a cut stream).
    pub estimated: bool,
    /// Requests the price table cannot price; they are in no figure.
    pub unpriced_requests: u64,
    /// The version of the price table the dollars were computed with.
    pub price_table_version: String,
    /// The session's cost.
    pub cost: SessionUsageCost,
    /// The session's spending rate.
    pub rate: SessionUsageRate,
    /// The context occupancy; absent before the first measurable main request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<SessionUsageContext>,
}

/// The session's cost in both figures, and the breakdowns of the cost popup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionUsageCost {
    /// `CostPair::api_equivalent`: what the tokens cost at the provider's API
    /// prices.
    pub api_equivalent_micro_usd: u64,
    /// `CostPair::real`: the real cost where known, the API-equivalent cost of
    /// a request with no real cost in its place.
    pub real_micro_usd: u64,
    /// `CostFigure::approximate` (the `~` mark): true when
    /// `requestsWithoutReal` is not 0.
    pub real_approximate: bool,
    /// Requests that have no real cost (a subscription plan's without a
    /// plan-cost estimate, or an account the record does not name).
    pub requests_without_real: u64,
    /// API-equivalent dollars the providers reported themselves (no token
    /// split), a part of `apiEquivalentMicroUsd`.
    pub provider_reported_micro_usd: u64,
    /// Present when the conversation continues earlier sessions the server
    /// holds the cost of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<SessionUsageLineage>,
    /// By model, in key order.
    pub by_model: Vec<SessionUsageCostRow>,
    /// By role (`main`, `subagent`, `compaction`, `auxiliary`), in key order.
    pub by_role: Vec<SessionUsageCostRow>,
    /// By account (`(unknown)` when a record names none), in key order.
    pub by_account: Vec<SessionUsageCostRow>,
    /// The API-equivalent cost by token kind.
    pub by_kind: SessionUsageCostByKind,
    /// How many requests have each real-cost basis.
    pub by_basis: SessionUsageCostByBasis,
}

/// The cost of the earlier sessions a resumed conversation continues, with
/// this session's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionUsageLineage {
    /// The lineage's API-equivalent cost (the earlier sessions' and this
    /// one's).
    pub api_equivalent_micro_usd: u64,
    /// The lineage's real cost.
    pub real_micro_usd: u64,
    /// How many earlier sessions it covers.
    pub sessions: u64,
    /// Some earlier session's cost could not be read: the lineage total is at
    /// least this.
    pub partial: bool,
}

/// One row of a cost breakdown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionUsageCostRow {
    /// The model, role or account the row groups by.
    pub key: String,
    /// The group's API-equivalent cost.
    pub api_equivalent_micro_usd: u64,
    /// The group's real cost.
    pub real_micro_usd: u64,
    /// The group's requests.
    pub requests: u64,
}

/// The API-equivalent cost by token kind (`SessionCost::by_kind`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionUsageCostByKind {
    /// Input billed at the base input rate.
    pub uncached_input: u64,
    /// Input read from the prompt cache.
    pub cache_read: u64,
    /// Input written to a 5-minute cache entry.
    pub cache_write5m: u64,
    /// Input written to a 1-hour cache entry.
    pub cache_write1h: u64,
    /// Input written at the provider's single default cache lifetime.
    pub cache_write_default: u64,
    /// Output tokens, reasoning included.
    pub output: u64,
    /// Server-side web searches.
    pub web_search: u64,
}

/// How many requests have each real-cost basis (`RealCostBasis`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionUsageCostByBasis {
    /// Served on an API key: the real cost is the API-equivalent cost.
    pub api_key: u64,
    /// Served on a subscription plan whose account has no plan-cost estimate
    /// for the request's model class and mode: no real cost.
    pub plan_without_estimate: u64,
    /// The record does not say what served it: no real cost.
    pub unknown: u64,
    /// Served on a subscription plan whose real cost is the plan cost of its
    /// account's estimate (`specs/Credentials-Management.md` § Plan cost):
    /// an estimate, the `≈` of the real figure. Absent from a server that
    /// predates it, read as 0.
    #[serde(default)]
    pub plan_estimate: u64,
}

/// The spending rate at `asOfMs` (`SessionCost::rate_per_hour` and
/// `rate_history`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionUsageRate {
    /// The trailing window the rate is the cost of, minutes.
    pub window_minutes: u64,
    /// The API-equivalent rate, millionths of a dollar per hour.
    pub api_equivalent_micro_usd_per_hour: u64,
    /// The real rate, millionths of a dollar per hour.
    pub real_micro_usd_per_hour: u64,
    /// The rate over the session's life, one bucket per minute, oldest first.
    pub history: SessionUsageRateHistory,
}

/// The per-minute rate history in both figures, of equal length.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionUsageRateHistory {
    /// The API-equivalent rate of each minute, millionths of a dollar per
    /// hour.
    pub api_equivalent_micro_usd_per_hour: Vec<u64>,
    /// The real rate of each minute, millionths of a dollar per hour.
    pub real_micro_usd_per_hour: Vec<u64>,
}

/// The context occupancy of the session's last measurable main request
/// (`ah_llm_cost::occupancy::ContextOccupancy`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionUsageContext {
    /// The request it was measured on.
    pub request_id: String,
    /// The model that served it.
    pub model: String,
    /// `tokens` over the window, whole percent, at most 100.
    pub percent: u8,
    /// `input + cache read + cache write + output`.
    pub tokens: u64,
    /// The model's context window.
    pub window: SessionUsageContextWindow,
    /// The request's output was estimated (a cut stream).
    pub estimated: bool,
    /// Uncached input tokens of the request.
    pub uncached_input_tokens: u64,
    /// Input tokens read from the cache.
    pub cache_read_tokens: u64,
    /// Input tokens written to a 5-minute cache entry.
    pub cache_write5m_tokens: u64,
    /// Input tokens written to a 1-hour cache entry.
    pub cache_write1h_tokens: u64,
    /// Input tokens written at the provider's single default lifetime.
    pub cache_write_default_tokens: u64,
    /// Output tokens.
    pub output_tokens: u64,
    /// The cache-read share of `tokens`, whole percent (the TUI's `Cached` row).
    pub cache_read_percent: u8,
    /// The cache-write share of `tokens` over all three lifetimes, whole percent
    /// (the TUI's `Written` row).
    pub cache_write_percent: u8,
    /// The uncached input share of `tokens`, whole percent (the TUI's `Uncached` row).
    pub uncached_input_percent: u8,
    /// The output share of `tokens`, whole percent (the TUI's `Output` row). Each
    /// share is rounded alone, so the four need not sum to 100.
    pub output_percent: u8,
    /// The session's compactions in the order they completed.
    pub compactions: Vec<SessionUsageCompaction>,
}

/// A model's context window and where it came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionUsageContextWindow {
    /// The window, tokens.
    pub tokens: u64,
    /// `record`, `catalog`, `one-million-variant` or `default`.
    pub source: String,
}

/// One compaction with the occupancy before and after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionUsageCompaction {
    /// The compaction request's id.
    pub request_id: String,
    /// When it completed, Unix milliseconds (0 when unknown).
    pub completed_at_ms: u64,
    /// The occupancy of the last main request before it; omitted when none
    /// completed before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_percent: Option<u8>,
    /// The occupancy of the first main request after it; omitted until one
    /// has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_percent: Option<u8>,
}

/// The SSE event name of the first frame of a watch stream
/// (`GET /api/v1/sessions/{id}/watch`): the complete object at its level.
pub const WATCH_SNAPSHOT_SSE_EVENT: &str = "snapshot";

/// The SSE event name of a later frame of a watch stream.
pub const WATCH_CHANGE_SSE_EVENT: &str = "change";

/// The `level` query value of the card watch.
pub const WATCH_LEVEL_CARD: &str = "card";

/// The `level` query value of the detail watch.
pub const WATCH_LEVEL_DETAIL: &str = "detail";

/// A session's compact cost figure, the `cost` of each item of
/// `GET /api/v1/sessions` (`specs/REST-Service/API.md` § list sessions, and
/// § Session watch streams). The three fields are those of
/// [`SessionUsageCost`] for the same usage records, with the same names,
/// units and meaning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionListCost {
    /// `SessionUsageCost::api_equivalent_micro_usd`.
    pub api_equivalent_micro_usd: u64,
    /// `SessionUsageCost::real_micro_usd`.
    pub real_micro_usd: u64,
    /// `SessionUsageCost::real_approximate` (the `~` mark of the real figure).
    pub real_approximate: bool,
}

/// The card of a session's watch stream at `level=card`
/// (`specs/REST-Service/API.md` § Session watch streams): the figures a task
/// card or list row shows for the session. The stream's `data` is this object
/// with the stream's `sessionId` and `level` added.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionWatchCard {
    /// The session's status, as its list item carries it. Absent for a session
    /// this hub holds no row for (its usage records are bound to the caller
    /// by a remote proxy), which has no status here to report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<crate::types::SessionStatus>,
    /// Whether the session is waiting for user input (`activity.awaitingInput`).
    pub awaits_input: bool,
    /// The compact cost figure. Absent when the caller may not read the
    /// session's usage records or the session has no usage source, so a card
    /// shows no chip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<SessionListCost>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire names the spec's example uses, including the digit-bearing
    /// ones serde's camelCase would otherwise spell differently.
    #[test]
    fn digit_bearing_fields_use_the_specs_spelling() {
        let by_kind = serde_json::to_value(SessionUsageCostByKind::default()).unwrap();
        for name in ["cacheWrite5m", "cacheWrite1h", "cacheWriteDefault"] {
            assert!(by_kind.get(name).is_some(), "{name} in {by_kind}");
        }
        let context = serde_json::json!({
            "requestId": "r", "model": "m", "percent": 1, "tokens": 2,
            "window": {"tokens": 3, "source": "catalog"}, "estimated": false,
            "uncachedInputTokens": 0, "cacheReadTokens": 0, "cacheWrite5mTokens": 4,
            "cacheWrite1hTokens": 5, "cacheWriteDefaultTokens": 0, "outputTokens": 0,
            "cacheReadPercent": 0, "cacheWritePercent": 0, "uncachedInputPercent": 0,
            "outputPercent": 0, "compactions": [],
        });
        let parsed: SessionUsageContext = serde_json::from_value(context.clone()).unwrap();
        assert_eq!(
            (parsed.cache_write5m_tokens, parsed.cache_write1h_tokens),
            (4, 5)
        );
        assert_eq!(serde_json::to_value(&parsed).unwrap(), context);
    }

    /// The `planEstimate` bucket of `byBasis` (operator decision of
    /// 2026-11-23): spelled as the spec's example spells it, and read as 0
    /// from a server that predates it.
    #[test]
    fn by_basis_has_the_plan_estimate_bucket() {
        let basis = SessionUsageCostByBasis {
            api_key: 36,
            plan_without_estimate: 3,
            unknown: 0,
            plan_estimate: 3,
        };
        assert_eq!(
            serde_json::to_value(&basis).unwrap(),
            serde_json::json!({"apiKey": 36, "planWithoutEstimate": 3, "unknown": 0, "planEstimate": 3})
        );
        let older: SessionUsageCostByBasis = serde_json::from_value(
            serde_json::json!({"apiKey": 39, "planWithoutEstimate": 3, "unknown": 0}),
        )
        .unwrap();
        assert_eq!(older.plan_estimate, 0);
    }
}
