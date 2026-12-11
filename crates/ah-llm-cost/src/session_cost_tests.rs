// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the session cost ledger (LRC-AREQ2, "Spending rate",
//! § Pricing parity). No mocks: the records are typed usage records built
//! from provider usage objects by the one normaliser, as the live feed
//! delivers them, priced with the built-in price table.
//!
//! Every expected dollar figure is computed in the test, independently of
//! the code under test: the per-multiplier tests from the provider's
//! published rates written out as literals (the pricing page quoted in
//! `data/price-table.toml`), the session test from the price table's rows
//! read as plain TOML values, never through `PriceTable`.

use super::*;
use crate::live_usage::{RequestRole, UsageLedger, UsageRecord, UsageSource};
use crate::usage::{UsageDialect, normalize_usage};
use ah_domain_types::TokenUsageSource;
use serde_json::{Value, json};

fn table() -> PriceTable {
    PriceTable::builtin().expect("builtin table")
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < 1e-9
}

/// A proxy's record of one Anthropic request whose response reported
/// `usage` (the provider's usage object, kept verbatim as the live feed
/// keeps it), sent at `started_at_ms` and completed at `completed_at_ms`.
fn anthropic(
    id: &str,
    role: RequestRole,
    model: &str,
    usage: Value,
    (started_at_ms, completed_at_ms): (u64, u64),
) -> UsageRecord {
    UsageRecord {
        request_id: id.to_string(),
        role,
        model: model.to_string(),
        usage: Some(normalize_usage(
            UsageDialect::AnthropicMessages,
            &usage,
            TokenUsageSource::ProxyResponse,
        )),
        estimated: false,
        source: UsageSource::RemoteProxy,
        account: Some("work-api".to_string()),
        window_headers: None,
        provider_host: Some("api.anthropic.com".to_string()),
        started_at_ms,
        completed_at_ms,
        first_usage_at_ms: 0,
        context_window_tokens: None,
    }
}

fn api_cost(record: &UsageRecord) -> f64 {
    request_cost(record, &table()).api_equivalent.expect("priced")
}

fn simple(model: &str, usage: Value) -> UsageRecord {
    anthropic("r", RequestRole::Main, model, usage, (1_000, 2_000))
}

// --- § Pricing parity, one multiplier at a time ------------------------------

/// 1-hour cache writes at 2x base input, 5-minute ones at 1.25x; an untiered
/// write is a 5-minute one. Opus 5.5 ($4 input): $5 / $8 per MTok.
#[test]
fn one_hour_and_five_minute_writes_have_their_own_rates() {
    let record = simple(
        "claude-opus-5-5",
        json!({"input_tokens": 0, "output_tokens": 0, "cache_creation_input_tokens": 3_000_000,
               "cache_creation": {"ephemeral_5m_input_tokens": 1_000_000,
                                  "ephemeral_1h_input_tokens": 2_000_000}}),
    );
    assert!(close(api_cost(&record), 1.0 * 5.0 + 2.0 * 8.0));
    let untiered = simple(
        "claude-opus-5-5",
        json!({"input_tokens": 0, "output_tokens": 0, "cache_creation_input_tokens": 1_000_000}),
    );
    assert!(close(api_cost(&untiered), 5.0));
}

/// Haiku 5.5 above 100,000 prompt tokens (cache reads and writes counted)
/// pays $0.50 / $2.50 instead of $0.10 / $0.50, for every token of the
/// request; at exactly 100,000 it does not.
#[test]
fn the_long_prompt_tier_prices_the_whole_request() {
    let at = simple(
        "claude-haiku-5-5",
        json!({"input_tokens": 50_000, "cache_read_input_tokens": 50_000, "output_tokens": 1_000}),
    );
    let expected_at = 50_000.0 * 0.10 / 1e6 + 50_000.0 * 0.01 / 1e6 + 1_000.0 * 0.50 / 1e6;
    assert!(close(api_cost(&at), expected_at), "{}", api_cost(&at));
    let over = simple(
        "claude-haiku-5-5",
        json!({"input_tokens": 50_000, "cache_read_input_tokens": 50_000,
               "cache_creation_input_tokens": 1, "output_tokens": 1_000}),
    );
    let expected_over =
        50_000.0 * 0.50 / 1e6 + 50_000.0 * 0.05 / 1e6 + 0.625 / 1e6 + 1_000.0 * 2.50 / 1e6;
    assert!(close(api_cost(&over), expected_over), "{}", api_cost(&over));
}

/// `inference_geo = "us"` multiplies every token category by 1.1, the
/// long-prompt rates included; "global" or none is standard.
#[test]
fn us_inference_costs_one_point_one_times() {
    let usage = |geo: Value| {
        json!({"input_tokens": 1_000_000, "output_tokens": 1_000_000,
               "cache_read_input_tokens": 1_000_000, "inference_geo": geo})
    };
    // Sonnet 5.5: $2 in, $10 out, $0.10 cache hits.
    let standard = 2.0 + 10.0 + 0.10;
    assert!(close(
        api_cost(&simple("claude-sonnet-5-5", usage(json!("global")))),
        standard
    ));
    assert!(close(
        api_cost(&simple("claude-sonnet-5-5", usage(Value::Null))),
        standard
    ));
    assert!(close(
        api_cost(&simple("claude-sonnet-5-5", usage(json!("us")))),
        standard * 1.1
    ));
    // Haiku 5.5 over the threshold: 1.1 x the higher prices.
    let haiku = simple(
        "claude-haiku-5-5",
        json!({"input_tokens": 200_000, "output_tokens": 0, "inference_geo": "us"}),
    );
    assert!(close(api_cost(&haiku), 200_000.0 * 0.50 / 1e6 * 1.1));
}

/// `speed = "fast"`: Opus 5.5 at $8 / $40 with the caching multipliers on
/// top (hits 0.05x: $0.40; 5m writes 1.25x: $10; 1h 2x: $16) and US
/// inference on top of that; Opus 4.8 at $10 / $50. A model without fast
/// rates keeps its standard ones, as Claude Code's pricer does.
#[test]
fn fast_mode_has_its_own_rates_and_the_multipliers_stack() {
    let usage = |extra: Value| {
        let mut usage = json!({"input_tokens": 1_000_000, "output_tokens": 1_000_000,
               "cache_read_input_tokens": 1_000_000, "cache_creation_input_tokens": 2_000_000,
               "cache_creation": {"ephemeral_5m_input_tokens": 1_000_000,
                                  "ephemeral_1h_input_tokens": 1_000_000},
               "speed": "fast"});
        if let (Value::Object(usage), Value::Object(extra)) = (&mut usage, extra) {
            usage.extend(extra);
        }
        usage
    };
    let fast = 8.0 + 40.0 + 0.40 + 10.0 + 16.0;
    assert!(close(
        api_cost(&simple("claude-opus-5-5", usage(json!({})))),
        fast
    ));
    assert!(close(
        api_cost(&simple(
            "claude-opus-5-5",
            usage(json!({"inference_geo": "us"}))
        )),
        fast * 1.1
    ));
    // Opus 4.8 fast: $10 / $50, hits 0.1x ($1), writes $12.50 / $20.
    assert!(close(
        api_cost(&simple("claude-opus-4-8", usage(json!({})))),
        10.0 + 50.0 + 1.0 + 12.5 + 20.0
    ));
    // Opus 4.6 fast (Claude Code 2.1.312's table): $30 / $150.
    assert!(close(
        api_cost(&simple("claude-opus-4-6", usage(json!({})))),
        30.0 + 150.0 + 3.0 + 37.5 + 60.0
    ));
    // Sonnet 5.5 has no fast rates: standard ($2, $10, $0.10, $2.50, $4).
    assert!(close(
        api_cost(&simple("claude-sonnet-5-5", usage(json!({})))),
        2.0 + 10.0 + 0.10 + 2.5 + 4.0
    ));
    // A standard request of a model that has fast rates is standard.
    assert!(close(
        api_cost(&simple(
            "claude-opus-5-5",
            usage(json!({"speed": "standard"}))
        )),
        4.0 + 20.0 + 0.20 + 5.0 + 8.0
    ));
}

/// Web searches cost $10 per 1,000 on top of the tokens, and US inference
/// does not multiply them.
#[test]
fn web_searches_are_billed_per_search() {
    let record = simple(
        "claude-sonnet-5-5",
        json!({"input_tokens": 1_000_000, "output_tokens": 0, "inference_geo": "us",
               "server_tool_use": {"web_search_requests": 7}}),
    );
    let cost = request_cost(&record, &table());
    assert!(close(cost.breakdown.web_search, 0.07));
    assert!(close(
        cost.api_equivalent.expect("priced"),
        2.0 * 1.1 + 0.07
    ));
}

/// A provider's own dollars (OpenRouter's `usage.cost`) are used verbatim;
/// a model the table does not price is unpriced, never $0; `[1m]` is the
/// model's own price.
#[test]
fn provider_dollars_are_verbatim_and_unknown_models_unpriced() {
    let reported = UsageRecord {
        model: "some/unlisted-model".to_string(),
        usage: Some(normalize_usage(
            UsageDialect::OpenAiChatCompletions,
            &json!({"prompt_tokens": 100, "completion_tokens": 10, "cost": 0.012_345}),
            TokenUsageSource::ProxyResponse,
        )),
        ..simple("x", json!({}))
    };
    let cost = request_cost(&reported, &table());
    assert_eq!(cost.api_source, ApiCostSource::ProviderReported);
    assert!(close(cost.api_equivalent.expect("reported"), 0.012_345));
    let unknown = simple(
        "claude-opus-9",
        json!({"input_tokens": 10, "output_tokens": 1}),
    );
    assert_eq!(request_cost(&unknown, &table()).api_equivalent, None);
    let one_m = simple(
        "claude-sonnet-4-5[1m]",
        json!({"input_tokens": 1_000_000, "output_tokens": 0}),
    );
    assert!(close(api_cost(&one_m), 3.0));
}

// --- LRC-AREQ2: one monotone total ------------------------------------------

/// The price table's row for `model`, read as plain TOML, never through
/// `PriceTable`: (input, output, cache-read multiplier, 5m and 1h write
/// multipliers), the row's own multipliers over its provider's.
fn row_rates(model: &str) -> (f64, f64, f64, f64, f64) {
    let document: toml::Value =
        toml::from_str(crate::prices::BUILTIN_PRICE_TABLE).expect("table parses");
    for provider in document["provider"].as_array().expect("providers") {
        for row in provider.get("model").and_then(toml::Value::as_array).into_iter().flatten() {
            if row["id"].as_str() != Some(model) {
                continue;
            }
            let number = |value: &toml::Value| {
                value
                    .as_float()
                    .or_else(|| value.as_integer().map(|i| i as f64))
                    .expect("number")
            };
            let read =
                row.get("cache_read_multiplier").unwrap_or(&provider["cache_read_multiplier"]);
            let writes = |tier: &str| {
                row.get("cache_write_multipliers")
                    .and_then(|m| m.get(tier))
                    .unwrap_or(&provider["cache_write_multipliers"][tier])
                    .clone()
            };
            return (
                number(&row["input"]),
                number(&row["output"]),
                number(read),
                number(&writes("5m")),
                number(&writes("1h")),
            );
        }
    }
    panic!("no row {model}");
}

/// `[input, read, write_5m, write_1h, output]` at `model`'s row.
fn expected_usd(model: &str, [input, read, write_5m, write_1h, output]: [u64; 5]) -> f64 {
    let (rate_in, rate_out, read_m, w5, w1) = row_rates(model);
    (input as f64 * rate_in
        + read as f64 * rate_in * read_m
        + write_5m as f64 * rate_in * w5
        + write_1h as f64 * rate_in * w1
        + output as f64 * rate_out)
        / 1e6
}

fn tokens_usage([input, read, write_5m, write_1h, output]: [u64; 5]) -> Value {
    json!({"input_tokens": input, "output_tokens": output, "cache_read_input_tokens": read,
           "cache_creation_input_tokens": write_5m + write_1h,
           "cache_creation": {"ephemeral_5m_input_tokens": write_5m,
                              "ephemeral_1h_input_tokens": write_1h}})
}

/// A session as a recording replays it: the main conversation and a
/// subagent, then a `/clear` (the agent's own ledger restarts: the next main
/// request's context is small again), a compaction and an auxiliary title
/// call, then the agent crashes and is restarted with `--resume` (its
/// requests continue; its transcript repeats an earlier request, and a
/// retried request reaches the feed twice). The session's total after every
/// record never decreases and ends at the sum of its requests, computed
/// here from the price table's rows.
fn resumed_session() -> (Vec<UsageRecord>, f64) {
    let requests: &[(&str, RequestRole, &str, [u64; 5])] = &[
        (
            "req_01",
            RequestRole::Main,
            "claude-opus-5-5",
            [1_200, 0, 18_000, 0, 900],
        ),
        (
            "req_02",
            RequestRole::Subagent,
            "claude-sonnet-5-5",
            [3_000, 0, 9_000, 0, 2_000],
        ),
        (
            "req_03",
            RequestRole::Main,
            "claude-opus-5-5",
            [400, 18_000, 3_000, 0, 1_500],
        ),
        // `/clear`: a fresh, small context.
        (
            "req_04",
            RequestRole::Main,
            "claude-opus-5-5",
            [900, 0, 0, 12_000, 300],
        ),
        (
            "req_05",
            RequestRole::Compaction,
            "claude-opus-5-5",
            [200, 12_000, 0, 0, 4_000],
        ),
        (
            "req_06",
            RequestRole::Auxiliary,
            "claude-haiku-4-5",
            [600, 0, 0, 0, 20],
        ),
        // The agent crashed; `--resume` restores the conversation.
        (
            "req_07",
            RequestRole::Main,
            "claude-opus-5-5",
            [1_000, 0, 30_000, 0, 700],
        ),
        (
            "req_08",
            RequestRole::Main,
            "claude-opus-5-5",
            [300, 30_000, 2_000, 0, 1_100],
        ),
    ];
    let mut records = Vec::new();
    let mut expected = 0.0;
    for (index, &(id, role, model, tokens)) in requests.iter().enumerate() {
        let completed = 1_700_000_000_000 + (index as u64 + 1) * 30_000;
        records.push(anthropic(
            id,
            role,
            model,
            tokens_usage(tokens),
            (completed - 8_000, completed),
        ));
        expected += expected_usd(model, tokens);
    }
    // The resumed agent's transcript repeats req_07 (de-duplicated by its
    // request id), and req_08 was retried through the proxy.
    let mut transcript = records[6].clone();
    transcript.source = UsageSource::Transcript;
    records.push(transcript);
    records.push(records[7].clone());
    (records, expected)
}

#[test]
fn a_session_with_a_clear_and_a_resume_has_one_monotone_total() {
    let (records, expected) = resumed_session();
    let table = table();
    let mut ledger = UsageLedger::new();
    let mut previous = 0.0;
    for record in &records {
        ledger.ingest(record.clone());
        let total = SessionCost::from_ledger(&ledger, &table).total(CostChoice::ApiEquivalent).usd;
        assert!(
            total + 1e-12 >= previous,
            "the total decreased: {previous} -> {total}"
        );
        previous = total;
    }
    let cost = SessionCost::from_ledger(&ledger, &table);
    assert!(
        close(cost.total(CostChoice::ApiEquivalent).usd, expected),
        "{} != {expected}",
        cost.total(CostChoice::ApiEquivalent).usd
    );
    assert_eq!(cost.requests().len(), 8);
    // API-key account: the real cost is the API-equivalent one, exact.
    assert_eq!(
        cost.total(CostChoice::Real),
        CostFigure {
            usd: cost.total(CostChoice::ApiEquivalent).usd,
            approximate: false,
            plan_estimate: false
        }
    );
    // Every role is counted.
    assert_eq!(
        cost.by_role().keys().copied().collect::<Vec<_>>(),
        ["auxiliary", "compaction", "main", "subagent"]
    );
    let by_role: f64 = cost.by_role().values().map(|pair| pair.api_equivalent).sum();
    assert!(close(by_role, expected));
    let by_kind = cost.by_kind();
    assert!(close(by_kind.total(), expected));
}

/// Negative control: the same recording read twice (a replayed feed) counts
/// each request once.
#[test]
fn replaying_the_requests_does_not_change_the_total() {
    let (records, expected) = resumed_session();
    let mut ledger = UsageLedger::new();
    for record in records.iter().chain(records.iter()) {
        ledger.ingest(record.clone());
    }
    let total = SessionCost::from_ledger(&ledger, &table()).total(CostChoice::ApiEquivalent).usd;
    assert!(close(total, expected), "{total} != {expected}");
}

/// A subscription request has no real cost before the plan-cost estimate
/// exists: the real figure is the API-equivalent one, marked approximate;
/// a transcript record cannot tell either. A lineage prior adds the
/// earlier sessions.
#[test]
fn subscription_requests_make_the_real_figure_approximate() {
    let api = anthropic(
        "a",
        RequestRole::Main,
        "claude-opus-5-5",
        tokens_usage([1_000_000, 0, 0, 0, 0]),
        (0, 1_000),
    );
    let mut plan = anthropic(
        "b",
        RequestRole::Main,
        "claude-opus-5-5",
        tokens_usage([0, 0, 0, 0, 1_000_000]),
        (0, 2_000),
    );
    plan.account = Some("max".to_string());
    plan.window_headers = Some(
        [(
            "anthropic-ratelimit-unified-5h-utilization".to_string(),
            json!("0.2"),
        )]
        .into_iter()
        .collect(),
    );
    let mut transcript = api.clone();
    transcript.request_id = "c".to_string();
    transcript.source = UsageSource::Transcript;
    assert_eq!(RealCostBasis::of(&api), RealCostBasis::ApiKey);
    assert_eq!(RealCostBasis::of(&plan), RealCostBasis::PlanWithoutEstimate);
    assert_eq!(RealCostBasis::of(&transcript), RealCostBasis::Unknown);

    let mut ledger = UsageLedger::new();
    ledger.ingest(api);
    let only_api = SessionCost::from_ledger(&ledger, &table());
    assert!(!only_api.total(CostChoice::Real).approximate);
    ledger.ingest(plan);
    let cost = SessionCost::from_ledger(&ledger, &table());
    assert_eq!(
        cost.total(CostChoice::Real),
        CostFigure {
            usd: 4.0 + 20.0,
            approximate: true,
            plan_estimate: false
        }
    );
    assert!(!cost.total(CostChoice::ApiEquivalent).approximate);
    assert_eq!(cost.by_account()["max"].without_real, 1);
    assert_eq!(cost.lineage_total(CostChoice::Real), None);
    let prior = LineagePrior {
        totals: CostPair {
            api_equivalent: 10.0,
            real: 10.0,
            without_real: 0,
            with_plan_estimate: 0,
            requests: 3,
        },
        sessions: 1,
        partial: false,
    };
    let lineage = cost.with_lineage(prior).lineage_total(CostChoice::ApiEquivalent);
    assert_eq!(
        lineage,
        Some(CostFigure {
            usd: 34.0,
            approximate: false,
            plan_estimate: false
        })
    );
}

// --- Plan cost from the account's estimate (operator decision, 2026-11-23) ----

/// A subscription request of `account` on `model`: `output` output tokens,
/// served with a Claude plan's window headers.
fn plan_request(id: &str, account: &str, model: &str, output: u64, fast: bool) -> UsageRecord {
    let mut usage = tokens_usage([0, 0, 0, 0, output]);
    if fast {
        usage["speed"] = json!("fast");
    }
    let mut record = anthropic(id, RequestRole::Main, model, usage, (0, 2_000));
    record.account = Some(account.to_string());
    record.window_headers = Some(
        [(
            "anthropic-ratelimit-unified-7d-utilization".to_string(),
            json!("0.2"),
        )]
        .into_iter()
        .collect(),
    );
    record
}

/// Claude Max's weekly prior as the listing serves it: K = 775, its 90%
/// interval, $100 a month over 4.35 weeks.
fn max_prior() -> PlanEstimate {
    PlanEstimate {
        plan: "claude-max".to_string(),
        window: "weekly".to_string(),
        k_usd: 775.0,
        k_interval_90_usd: (520.0, 1316.0),
        price_per_window_usd: 100.0 / (30.45 / 7.0),
        state: EstimateState::Prior,
        unrescaled: true,
        assumed_tier: false,
    }
}

fn estimates_for(account: &str, class: &str, mode: &str, estimate: PlanEstimate) -> PlanEstimates {
    let mut plans = PlanEstimates::default();
    plans.insert(
        PlanSeries {
            account: account.to_string(),
            class: class.to_string(),
            mode: mode.to_string(),
        },
        estimate,
    );
    plans
}

/// A subscription request on a priced plan has its plan cost as its real
/// cost, an estimate (`≈`); the real cost is its share of the window times
/// the price per window, computed here from the published figures.
#[test]
fn a_priced_plan_request_costs_its_share_of_the_window_and_is_marked_an_estimate() {
    // 1 MTok of Opus 5.5 output: $20 API-equivalent.
    let record = plan_request("p1", "claude:work", "claude-opus-5-5", 1_000_000, false);
    let plans = estimates_for("claude:work", "opus", "standard", max_prior());
    let cost = request_cost_with_plan(&record, &table(), &plans);
    let per_window = 100.0 / (30.45 / 7.0);
    assert!(close(cost.api_equivalent.unwrap(), 20.0));
    assert!(close(cost.real.unwrap(), 20.0 / 775.0 * per_window));
    assert_eq!(cost.basis, RealCostBasis::PlanEstimate);
    let plan = cost.plan.as_ref().expect("the estimate is kept");
    assert!(close(plan.real_interval.0, 20.0 / 1316.0 * per_window));
    assert!(close(plan.real_interval.1, 20.0 / 520.0 * per_window));

    let mut ledger = UsageLedger::new();
    ledger.ingest(record);
    let session = SessionCost::from_ledger_with_plans(&ledger, &table(), &plans);
    let real = session.total(CostChoice::Real);
    assert_eq!(real.mark(), CostMark::PlanEstimate);
    assert_eq!(real.mark().text(), "\u{2248}");
    assert_eq!(
        session.total(CostChoice::ApiEquivalent).mark(),
        CostMark::None
    );
    assert_eq!(session.by_basis()[&RealCostBasis::PlanEstimate], 1);
    let (low, high) = session.real_interval().expect("an interval");
    assert!(close(low, plan.real_interval.0) && close(high, plan.real_interval.1));
    let group = &session.by_plan()[&plan.series];
    assert_eq!(
        (group.requests, group.estimate.state),
        (1, EstimateState::Prior)
    );
    // The same ledger without estimates keeps the M5 behaviour: `~`.
    let without = SessionCost::from_ledger(&ledger, &table());
    assert_eq!(
        without.total(CostChoice::Real).mark(),
        CostMark::Approximate
    );
    assert!(without.real_interval().is_none());
}

/// `~` stays for a request with no plan cost: an account with no priced
/// plan, a class or mode with no estimate, and it wins over `≈` in a figure
/// that has both.
#[test]
fn an_unpriced_plan_request_keeps_the_api_equivalent_in_its_place() {
    let plans = estimates_for("claude:work", "opus", "standard", max_prior());
    let other_account = plan_request("u1", "claude:team", "claude-opus-5-5", 1_000_000, false);
    let fast = plan_request("u2", "claude:work", "claude-opus-5-5", 1_000_000, true);
    let haiku = plan_request("u3", "claude:work", "claude-haiku-4-5", 1_000_000, false);
    for record in [&other_account, &fast, &haiku] {
        let cost = request_cost_with_plan(record, &table(), &plans);
        assert_eq!(
            cost.basis,
            RealCostBasis::PlanWithoutEstimate,
            "{}",
            record.request_id
        );
        assert_eq!(cost.real, None);
        assert!(cost.plan.is_none());
    }
    let mut ledger = UsageLedger::new();
    ledger.ingest(plan_request(
        "p1",
        "claude:work",
        "claude-opus-5-5",
        1_000_000,
        false,
    ));
    ledger.ingest(other_account);
    let session = SessionCost::from_ledger_with_plans(&ledger, &table(), &plans);
    let real = session.total(CostChoice::Real);
    assert!(real.approximate && real.plan_estimate);
    assert_eq!(real.mark(), CostMark::Approximate);
    assert_eq!(real.mark().text(), "~");
    assert_eq!(
        session.by_account()["claude:team"].figure(CostChoice::Real).mark(),
        CostMark::Approximate
    );
    assert_eq!(
        session.by_account()["claude:work"].figure(CostChoice::Real).mark(),
        CostMark::PlanEstimate
    );
}

/// An API-key request is never re-priced by an estimate, and a record that
/// names its account by a registry name finds the estimate through its
/// alias; a name two accounts share finds neither.
#[test]
fn estimates_price_only_subscription_requests_and_follow_aliases() {
    let mut plans = estimates_for("claude:work", "opus", "standard", max_prior());
    let mut api_key = simple("claude-opus-5-5", tokens_usage([0, 0, 0, 0, 1_000_000]));
    api_key.account = Some("claude:work".to_string());
    let cost = request_cost_with_plan(&api_key, &table(), &plans);
    assert_eq!((cost.basis, cost.real), (RealCostBasis::ApiKey, Some(20.0)));

    let by_name = plan_request("n1", "work", "claude-opus-5-5", 1_000_000, false);
    assert!(request_cost_with_plan(&by_name, &table(), &plans).plan.is_none());
    plans.alias("work", "claude:work");
    assert_eq!(
        request_cost_with_plan(&by_name, &table(), &plans).basis,
        RealCostBasis::PlanEstimate
    );
    plans.alias("work", "codex:work");
    assert!(request_cost_with_plan(&by_name, &table(), &plans).plan.is_none());
}

/// The popup's words for the three states, and the listing's spelling.
#[test]
fn estimate_states_have_the_listings_spelling_and_the_popups_words() {
    for (state, listed, word) in [
        (EstimateState::Prior, "prior", "assumed"),
        (EstimateState::Blended, "blended", "blended"),
        (EstimateState::Measured, "measured", "measured"),
    ] {
        assert_eq!(state.as_str(), listed);
        assert_eq!(EstimateState::parse(listed), Some(state));
        assert_eq!(state.popup_word(), word);
    }
    assert_eq!(EstimateState::parse("assumed"), None);
}

// --- LRC-AREQ2 "Spending rate" ------------------------------------------------

/// One request of `usd` API-equivalent dollars ($1 per MTok of Opus 5.5
/// output costs $20, so `usd / 20` MTok), running from `start` to `end`
/// seconds.
fn costing(id: &str, usd: f64, start_s: u64, end_s: u64) -> UsageRecord {
    let output = (usd / 20.0 * 1e6).round() as u64;
    anthropic(
        id,
        RequestRole::Main,
        "claude-opus-5-5",
        tokens_usage([0, 0, 0, 0, output]),
        (start_s * 1_000, end_s * 1_000),
    )
}

fn cost_of(records: impl IntoIterator<Item = UsageRecord>) -> SessionCost {
    let mut ledger = UsageLedger::new();
    for record in records {
        ledger.ingest(record);
    }
    SessionCost::from_ledger(&ledger, &table())
}

/// Each request's cost is spread over its span; the rate is the window's
/// cost over the window, the session's age (at least a minute) while it is
/// younger, and falls to zero one window after the last response.
#[test]
fn the_rate_spreads_each_request_over_its_span() {
    let rate = |cost: &SessionCost, now_s: u64, window: u64| {
        cost.rate_per_hour(CostChoice::ApiEquivalent, now_s * 1_000, window, Some(0))
    };
    // $6 over 10 minutes (600 s to 1,200 s): $36/h while it runs.
    let cost = cost_of([costing("a", 6.0, 600, 1_200)]);
    // Half-way: a 5-minute window holds 5 minutes of it, $3 -> $36/h.
    assert!(close(rate(&cost, 900, 5), 36.0), "{}", rate(&cost, 900, 5));
    // A 1-minute window: $0.60 in one minute -> $36/h as well.
    assert!(close(rate(&cost, 900, 1), 36.0));
    // 2 minutes after it ended a 5-minute window holds 3 of its minutes.
    assert!(close(rate(&cost, 1_320, 5), 1.8 * 12.0));
    // One window after the last response the rate is zero.
    assert!(close(rate(&cost, 1_500, 5), 0.0));
    // The window is at most 5 minutes and at least 1.
    assert!(close(rate(&cost, 900, 60), rate(&cost, 900, 5)));
    assert!(close(rate(&cost, 900, 0), rate(&cost, 900, 1)));

    // A session 30 s old divides by its age floored at one minute: a $1
    // point-in-time request at 20 s is $60/h, not $12/h over 5 minutes.
    let young = cost_of([costing("b", 1.0, 20, 20)]);
    assert!(close(rate(&young, 30, 5), 60.0));
    // At 3 minutes old: $1 over 3 minutes is $20/h.
    assert!(close(rate(&young, 180, 5), 20.0));
}

/// The history keeps one bucket per minute over the session's life, each
/// request's cost spread over the minutes it ran.
#[test]
fn the_rate_history_has_one_bucket_per_minute() {
    // $3 from 30 s to 150 s: $0.75 in minute 0, $1.50 in minute 1, $0.75
    // in minute 2; then a $1 point at 250 s, in minute 4.
    let cost = cost_of([costing("a", 3.0, 30, 150), costing("b", 1.0, 250, 250)]);
    let history = cost.rate_history(CostChoice::ApiEquivalent, 330_000, Some(0));
    let expected = [0.75 * 60.0, 1.5 * 60.0, 0.75 * 60.0, 0.0, 60.0, 0.0];
    assert_eq!(history.len(), expected.len(), "{history:?}");
    for (actual, expected) in history.iter().zip(expected) {
        assert!(close(*actual, expected), "{history:?}");
    }
    // The buckets hold the whole session's cost.
    let sum: f64 = history.iter().map(|rate| rate / 60.0).sum();
    assert!(close(sum, 4.0));
}

/// LRC-AREQ2 "Spending rate": a request's cost is spread from its
/// response's first usage event to its completion when the record says when
/// that was; from its send otherwise; a point when it says neither.
#[test]
fn the_span_starts_at_the_first_usage_event() {
    let mut record = costing("a", 6.0, 0, 600);
    record.first_usage_at_ms = 540_000;
    let cost = request_cost(&record, &table());
    assert_eq!(cost.span_ms(), (540_000, 600_000));
    // Over the last minute all $6 were incurred: $360/h.
    let ledger = {
        let mut ledger = UsageLedger::new();
        ledger.ingest(record.clone());
        ledger
    };
    let rate = SessionCost::from_ledger(&ledger, &table()).rate_per_hour(
        CostChoice::ApiEquivalent,
        600_000,
        1,
        Some(0),
    );
    assert!(close(rate, 360.0), "{rate}");
    // Without it: from the send (here the session's start, 0, which counts
    // as unknown, so a point at the completion) ...
    record.first_usage_at_ms = 0;
    assert_eq!(
        request_cost(&record, &table()).span_ms(),
        (600_000, 600_000)
    );
    // ... and from a real send time.
    record.started_at_ms = 300_000;
    assert_eq!(
        request_cost(&record, &table()).span_ms(),
        (300_000, 600_000)
    );
    // A first usage event after the completion is not believed.
    record.first_usage_at_ms = 700_000;
    assert_eq!(
        request_cost(&record, &table()).span_ms(),
        (300_000, 600_000)
    );
}

/// `tui.status-bar.cost` spellings: both figures parse (surrounding
/// whitespace ignored) and read back as themselves, `other` toggles between
/// them, the default is the real cost, and anything else is not a choice.
#[test]
fn cost_choice_parses_its_configuration_spellings() {
    for choice in [CostChoice::Real, CostChoice::ApiEquivalent] {
        assert_eq!(
            CostChoice::parse(choice.as_str()),
            Some(choice),
            "{choice:?}"
        );
        assert_ne!(choice.other(), choice);
        assert_eq!(choice.other().other(), choice);
    }
    assert_eq!(CostChoice::parse("real"), Some(CostChoice::Real));
    assert_eq!(
        CostChoice::parse("  api-equivalent\n"),
        Some(CostChoice::ApiEquivalent)
    );
    assert_eq!(CostChoice::default(), CostChoice::Real);
    assert_eq!(CostChoice::parse("cheapest"), None);
    assert_eq!(CostChoice::parse(""), None);
}

/// A provider's own dollars (OpenRouter's `usage.cost`) count in the
/// session's API-equivalent total with no token split: the ledger keeps them
/// apart (`SessionCost::provider_reported`), and its by-kind split holds only
/// the price-table-priced requests' dollars (LRC-AREQ2, "API-equivalent
/// cost": the provider's own dollars verbatim).
#[test]
fn provider_reported_dollars_are_kept_apart_from_the_token_split() {
    // 1 MTok of Opus 5.5 input: $4 by the price table.
    let priced = anthropic(
        "req_01",
        RequestRole::Main,
        "claude-opus-5-5",
        tokens_usage([1_000_000, 0, 0, 0, 0]),
        (1_000, 2_000),
    );
    let reported = UsageRecord {
        request_id: "gen-01".to_string(),
        model: "some/unlisted-model".to_string(),
        usage: Some(normalize_usage(
            UsageDialect::OpenAiChatCompletions,
            &json!({"prompt_tokens": 100, "completion_tokens": 10, "cost": 0.012_345}),
            TokenUsageSource::ProxyResponse,
        )),
        provider_host: Some("openrouter.ai".to_string()),
        ..priced.clone()
    };
    let cost = cost_of([priced, reported]);
    assert!(
        close(cost.provider_reported(), 0.012_345),
        "{}",
        cost.provider_reported()
    );
    assert!(close(cost.by_kind().total(), 4.0), "{:?}", cost.by_kind());
    assert!(close(
        cost.total(CostChoice::ApiEquivalent).usd,
        4.0 + 0.012_345
    ));
}

/// The figures are partial while some request is counted only from the
/// agent's transcript, which omits requests, or once a gap marker says
/// records were lost on their way (`SessionCost::partial`,
/// `UsageLedger::figures_partial`; LRC-AREQ1: the transcript fallback marks
/// its figures partial). A proxy's record of the transcript's request
/// replaces it, and the figures are whole again.
#[test]
fn transcript_requests_and_lost_records_make_the_figures_partial() {
    let proxy = anthropic(
        "req_01",
        RequestRole::Main,
        "claude-opus-5-5",
        tokens_usage([1_200, 0, 18_000, 0, 900]),
        (1_000, 9_000),
    );
    let seen_by_proxy = anthropic(
        "req_02",
        RequestRole::Main,
        "claude-opus-5-5",
        tokens_usage([400, 18_000, 3_000, 0, 1_500]),
        (10_000, 19_000),
    );
    let transcript = UsageRecord {
        source: UsageSource::Transcript,
        ..seen_by_proxy.clone()
    };
    let gap = UsageRecord {
        request_id: String::new(),
        role: RequestRole::Auxiliary,
        usage: None,
        source: UsageSource::Gap,
        ..proxy.clone()
    };
    assert!(!cost_of([proxy.clone()]).partial());
    assert!(cost_of([proxy.clone(), transcript.clone()]).partial());
    // The proxy's record of the transcript's request supersedes it.
    assert!(!cost_of([proxy.clone(), transcript, seen_by_proxy]).partial());
    assert!(cost_of([proxy, gap]).partial());
}
