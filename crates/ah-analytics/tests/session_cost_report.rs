// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EP14 session cost report (`ah_analytics::session_cost_report`). The report
//! numbers a session's LLM requests from 1, counting the requests alone; it
//! names a request's session, task, provider host and credentials account only
//! when the capture recorded a non-empty one; it counts unpriced requests apart
//! from the cost; it prices each miss that should have been a hit at what all
//! of that request's cache writes cost (the 5-minute, 1-hour and default tiers
//! together); and it totals each credentials account's requests, API-equivalent
//! cost and unpriced requests beside the account's plan quota.
//!
//! Governing text: `specs/LLM-Request-Capture.md` § "Planned Changes: Cost and
//! Cache Accounting" (the "Prices" and "Reports" bullets) and § "Implementation
//! status (EP14)" (the "Classification" and "Reports" bullets: a cost "absent,
//! not zero, for an unpriced model", "the misses that should have been hits",
//! and "per credentials account, the API-equivalent cost beside the plan
//! quota").
//!
//! Mocks: none. The events are `SessionEvent`s as the recorder writes them,
//! priced by a real `ah_llm_cost::PriceTable` (the test table [`PRICES`]) and
//! classified by the real `ah_llm_cost::CacheClassifier`. Each dollar figure is
//! worked out from that table beside the assertion that checks it. Each test
//! writes its full output to its own log (`ah_otel::test_support::TestLog`),
//! whose path is printed only when the test fails.

use std::collections::BTreeMap;
use std::sync::Arc;

use ah_analytics::{RequestCostReport, SessionCostReport, session_cost_report};
use ah_llm_cost::observation::{EncodedChain, OBSERVATION_SCHEMA_VERSION};
use ah_llm_cost::{
    CacheDirectives, CacheObservation, CacheOutcome, CachePoint, MissReason, PlanQuota, PriceTable,
    QuotaStatus, UsageBreakdown, UsageDialect,
};
use ah_otel::test_support::TestLog;
use ah_rest_api_contract::{
    SessionEvent, SessionLlmRequestCapture, SessionLlmRequestEvent, TokenUsage, TokenUsageSource,
};
use chrono::{DateTime, Utc};

/// 2026-10-20T00:00:00Z. No row of [`PRICES`] has a `valid_until`, so every
/// request is priced whatever its day.
const T0: u64 = 1_792_454_400;

/// The model of the priced Anthropic requests: $3/M input and $15/M output,
/// under its provider's 0.1x cache-read multiplier and 1.25x 5-minute / 2x
/// 1-hour cache-write multipliers ([`PRICES`]).
const SONNET: &str = "claude-sonnet-4-5";

/// The model of the OpenAI requests: $2/M input with a 1.25x default-tier
/// cache-write multiplier ([`PRICES`]).
const GPT: &str = "gpt-6.1-sol";

/// USD figures are compared to a nanodollar: far below every figure, and every
/// difference between figures, checked here; far above the `f64` rounding of
/// their sums.
const USD_TOLERANCE: f64 = 1e-9;

/// The prices the reports are computed with. The rates are the built-in table's
/// for these two models (`crates/ah-llm-cost/data/price-table.toml`, version
/// 2026-11-10.1), restated here so that a price update there does not move the
/// figures these tests check: the report prices with the table it is given.
/// `sonnet` and `opus`, agent aliases, are priced by no row.
const PRICES: &str = r#"
schema_version = 1
version = "ah-analytics-session-cost-tests"
currency = "USD"
unit = "per_million_tokens"

[[provider]]
id = "anthropic"
source = "https://platform.claude.com/docs/en/about-claude/pricing"
retrieved = "2026-10-12"
verified = "table"
cache_read_multiplier = 0.1
cache_write_multipliers = { "5m" = 1.25, "1h" = 2.0 }

[[provider.model]]
id = "claude-sonnet-4-5"
input = 3.0
output = 15.0

[[provider]]
id = "openai"
source = "https://platform.openai.com/docs/pricing"
retrieved = "2026-10-12"
verified = "table"
cache_read_multiplier = 0.1
cache_write_multipliers = { "default" = 1.25 }

[[provider.model]]
id = "gpt-6.1-sol"
input = 2.0
output = 10.0
cache_read_multiplier = 0.05
"#;

/// Asserts that `actual` is a USD figure within `USD_TOLERANCE` of `expected`.
fn assert_usd(what: &str, actual: Option<f64>, expected: f64) {
    let Some(actual) = actual else {
        panic!("{what}: no figure, expected ${expected}");
    };
    assert!(
        (actual - expected).abs() < USD_TOLERANCE,
        "{what}: ${actual}, expected ${expected}"
    );
}

/// `secs` after the Unix epoch, as the report states a time.
fn utc(secs: u64) -> DateTime<Utc> {
    let secs = i64::try_from(secs).expect("a test time fits an i64");
    DateTime::from_timestamp(secs, 0).expect("a test time is a valid time")
}

/// Anthropic Messages usage as the normaliser types it: `input_tokens`
/// excludes the cache reads and writes reported beside it, and the writes are
/// split by lifetime tier.
fn anthropic(input: u64, output: u64, read: u64, write_5m: u64, write_1h: u64) -> TokenUsage {
    TokenUsage {
        source: TokenUsageSource::ProxyResponse,
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_read_input_tokens: Some(read),
        cache_creation_input_tokens: Some(write_5m + write_1h),
        cache_creation_ephemeral_5m_input_tokens: Some(write_5m),
        cache_creation_ephemeral_1h_input_tokens: Some(write_1h),
        ..TokenUsage::default()
    }
}

/// OpenAI Responses usage as the normaliser types it: `input_tokens` includes
/// the cached tokens (`input_tokens_details.cached_tokens`) and the cache-write
/// tokens (`input_tokens_details.cache_write_tokens`).
fn openai(input: u64, output: u64, cached: u64, written: u64) -> TokenUsage {
    TokenUsage {
        source: TokenUsageSource::ProxyResponse,
        input_tokens: Some(input),
        output_tokens: Some(output),
        input_cached_tokens: Some(cached),
        cache_write_tokens: Some(written),
        ..TokenUsage::default()
    }
}

/// A recorded `LlmRequest` of `model` at `ts` (Unix seconds) with `usage`: the
/// session's own request, served on no named credentials account, with nothing
/// captured beside the usage. Tests set the rest with struct update syntax.
fn request(model: &str, ts: u64, usage: TokenUsage) -> SessionLlmRequestEvent {
    SessionLlmRequestEvent {
        model: model.as_bytes().to_vec(),
        message_count: 3,
        response_summary: b"...".to_vec(),
        has_tool_calls: false,
        usage: Some(Arc::new(usage)),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: ts,
        capture: None,
    }
}

/// [`request`] served on the credentials account named `account`.
fn served(account: &str, model: &str, ts: u64, usage: TokenUsage) -> SessionEvent {
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        serving_credential_account: Some(account.as_bytes().to_vec()),
        ..request(model, ts, usage)
    })
}

/// A cache point through block `block_index` that lives `lifetime_secs`:
/// `explicit` for an Anthropic `cache_control` breakpoint, implicit for
/// OpenAI's automatic caching of the whole prompt.
fn point(block_index: usize, lifetime_secs: u64, explicit: bool) -> CachePoint {
    CachePoint {
        block_index,
        lifetime_secs,
        explicit,
    }
}

/// The request-side cache facts a capture records with request `seq` of its
/// stream (`ah_llm_cost::CacheObservation`, stored as its JSON): the prefix
/// fingerprint chain, here written out in full rather than delta-encoded, and
/// where the request asked the provider to cache. The classifier compares
/// fingerprints as opaque strings: equal entries are an equal prefix.
fn cache_observation(
    dialect: UsageDialect,
    model: &str,
    seq: u64,
    chain: &[&str],
    cache_points: Vec<CachePoint>,
) -> Vec<u8> {
    let observation = CacheObservation {
        schema_version: OBSERVATION_SCHEMA_VERSION,
        stream_id: "capture-stream".to_string(),
        seq,
        dialect,
        model: model.to_string(),
        directives: CacheDirectives::default(),
        block_count: chain.len(),
        cache_points,
        chain: EncodedChain {
            base_seq: None,
            shared: 0,
            appended: chain.iter().map(|&entry| entry.to_owned()).collect(),
        },
        account: None,
    };
    serde_json::to_vec(&observation).expect("a cache observation serializes")
}

/// What a capture recorded beside a request's usage: its cache observation.
fn captured(observation: Vec<u8>) -> Option<Arc<SessionLlmRequestCapture>> {
    Some(Arc::new(SessionLlmRequestCapture {
        cache_observation: Some(observation),
        ..Default::default()
    }))
}

/// Request `seq` of a recorded Anthropic conversation whose system prompt
/// (block 0) sits behind a 1-hour `cache_control` breakpoint and whose
/// messages (block 1) sit behind a default one, which lives 5 minutes. The
/// provider billed it as writing both entries, 31,250 tokens to the 1-hour one
/// and 25,000 to the 5-minute one, and as reading nothing.
fn anthropic_rewrite(seq: u64, ts: u64) -> SessionEvent {
    let observation = cache_observation(
        UsageDialect::AnthropicMessages,
        SONNET,
        seq,
        &["system", "system+messages"],
        vec![point(0, 3600, true), point(1, 300, true)],
    );
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        capture: captured(observation),
        ..request(SONNET, ts, anthropic(12, 80, 0, 25_000, 31_250))
    })
}

/// Request `seq` of a recorded OpenAI Responses conversation whose whole prompt
/// (one block) is implicitly cached for the default 5 minutes. The provider
/// billed it as writing 75,000 of its 80,000 input tokens to the cache and as
/// reading none.
fn openai_rewrite(seq: u64, ts: u64) -> SessionEvent {
    let observation = cache_observation(
        UsageDialect::OpenAiResponses,
        GPT,
        seq,
        &["prompt"],
        vec![point(0, 300, false)],
    );
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        capture: captured(observation),
        ..request(GPT, ts, openai(80_000, 120, 0, 75_000))
    })
}

/// A report line's `[session, task, provider host, credentials account]`.
fn attribution(line: &RequestCostReport) -> [Option<&str>; 4] {
    [
        line.session_id.as_deref(),
        line.task_id.as_deref(),
        line.provider_host.as_deref(),
        line.credential_account.as_deref(),
    ]
}

/// The report of `events` under [`PRICES`] and `quotas`, logged. It names the
/// version of the table it was priced with, so every figure traces to its
/// prices.
fn report_of(
    log: &mut TestLog,
    events: &[SessionEvent],
    quotas: &BTreeMap<String, Option<PlanQuota>>,
) -> SessionCostReport {
    let table = PriceTable::from_toml_str(PRICES).expect("the test price table parses");
    let report = session_cost_report(events, &table, quotas);
    log.record("report", &report);
    assert_eq!(
        report.price_table_version,
        "ah-analytics-session-cost-tests"
    );
    report
}

/// The report has one line per `LlmRequest`, in order, numbered from 1 among
/// the requests alone: the session's other events are no requests. A line
/// names the session, task, provider host and credentials account the capture
/// recorded, and none where it recorded nothing or an empty value; only a
/// named account gets an account line.
#[test]
fn requests_are_numbered_and_keep_only_recorded_attribution() {
    let mut log = TestLog::new("requests_are_numbered_and_keep_only_recorded_attribution");
    let usage = || anthropic(1000, 200, 4000, 0, 0);
    let events = [
        SessionEvent::session_started(T0 - 10),
        // A capture that knew the session, the task and the serving account.
        SessionEvent::LlmRequest(SessionLlmRequestEvent {
            serving_credential_account: Some(b"max".to_vec()),
            capture: Some(Arc::new(SessionLlmRequestCapture {
                session_id: Some(b"sess-cost".to_vec()),
                task_id: Some(b"task-7".to_vec()),
                provider_host: Some(b"api.anthropic.com".to_vec()),
                ..Default::default()
            })),
            ..request(SONNET, T0, usage())
        }),
        SessionEvent::turn_complete("end_turn", 1000, 200, T0 + 5),
        // A legacy recording: nothing captured beside the usage.
        SessionEvent::LlmRequest(request(SONNET, T0 + 30, usage())),
        // A capture that recorded an empty host and an empty account.
        SessionEvent::LlmRequest(SessionLlmRequestEvent {
            serving_credential_account: Some(Vec::new()),
            capture: Some(Arc::new(SessionLlmRequestCapture {
                provider_host: Some(Vec::new()),
                ..Default::default()
            })),
            ..request(SONNET, T0 + 60, usage())
        }),
    ];
    let report = report_of(&mut log, &events, &BTreeMap::new());

    let numbered: Vec<_> = report.requests.iter().map(|r| (r.index, r.timestamp)).collect();
    assert_eq!(
        numbered,
        [(1, utc(T0)), (2, utc(T0 + 30)), (3, utc(T0 + 60))],
        "one line per LlmRequest, numbered from 1 among the requests"
    );
    let attributions: Vec<_> = report.requests.iter().map(attribution).collect();
    assert_eq!(
        attributions,
        [
            [
                Some("sess-cost"),
                Some("task-7"),
                Some("api.anthropic.com"),
                Some("max"),
            ],
            [None; 4],
            [None; 4],
        ],
        "[session, task, provider host, account] as recorded, none when empty"
    );
    let accounts: Vec<_> = report.accounts.iter().map(|a| a.account.as_str()).collect();
    assert_eq!(
        accounts,
        ["max"],
        "only a named account gets an account line"
    );
}

/// A request whose model the table does not price (an agent alias such as
/// `sonnet`, which resolves differently per agent version) is counted as
/// unpriced, has no cost rather than a zero one, and stays out of the
/// session's cost; its tokens still count.
#[test]
fn unpriced_requests_are_counted_apart_from_the_cost() {
    let mut log = TestLog::new("unpriced_requests_are_counted_apart_from_the_cost");
    let events = [
        SessionEvent::LlmRequest(request(SONNET, T0, anthropic(1000, 200, 4000, 0, 0))),
        SessionEvent::LlmRequest(request("sonnet", T0 + 30, anthropic(1000, 200, 0, 0, 0))),
        SessionEvent::LlmRequest(request("opus", T0 + 60, anthropic(500, 100, 0, 0, 0))),
    ];
    let report = report_of(&mut log, &events, &BTreeMap::new());

    assert_eq!(
        report.unpriced_requests, 2,
        "`sonnet` and `opus` are priced by no row"
    );
    for line in &report.requests[1..] {
        assert_eq!(
            (line.cost, line.cost_usd, line.priced_as.as_deref()),
            (None, None, None),
            "an unpriced request's cost is absent, not zero"
        );
    }
    let priced = &report.requests[0];
    assert_eq!(
        priced.priced_as.as_deref(),
        Some("anthropic/claude-sonnet-4-5")
    );
    // 1,000 x $3/M + 4,000 x $0.30/M + 200 x $15/M = $0.003 + $0.0012 + $0.003
    // (the 0.1x read multiplier makes a cache read $0.30/M).
    assert_usd("the priced request", priced.cost_usd, 0.0072);
    assert_usd("the session", Some(report.cost_usd), 0.0072);
    assert_eq!(
        report.tokens,
        UsageBreakdown {
            uncached_input: 2500,
            cache_read: 4000,
            output: 500,
            ..UsageBreakdown::default()
        },
        "every request's tokens count, priced or not"
    );
}

/// Each credentials account gets one line, in account order, with its
/// requests, its tokens, the API-equivalent cost of the requests the table
/// prices and the count of those it does not, beside the plan quota the
/// account's telemetry reports (unknown for an account without telemetry).
#[test]
fn accounts_total_requests_api_cost_and_unpriced_requests() {
    let mut log = TestLog::new("accounts_total_requests_api_cost_and_unpriced_requests");
    // `max`, a subscription account with plan telemetry, and `api`, an API-key
    // account without.
    let events = [
        served("max", SONNET, T0, anthropic(1000, 200, 4000, 0, 0)),
        served("max", SONNET, T0 + 30, anthropic(2000, 400, 0, 0, 0)),
        served("max", "sonnet", T0 + 60, anthropic(500, 50, 0, 0, 0)),
        served("api", SONNET, T0 + 90, anthropic(100, 10, 0, 0, 0)),
        served("max", "opus", T0 + 120, anthropic(300, 30, 0, 0, 0)),
    ];
    let plan = PlanQuota {
        used: Some(40),
        limit: Some(100),
        remaining: Some(60),
        ..PlanQuota::default()
    };
    let quotas = BTreeMap::from([("max".to_string(), Some(plan.clone()))]);
    let report = report_of(&mut log, &events, &quotas);

    let [api, max] = report.accounts.as_slice() else {
        panic!("one line per named account");
    };
    assert_eq!(
        (max.account.as_str(), max.requests, max.unpriced_requests),
        ("max", 4, 2),
        "max served 4 requests, 2 of them unpriced"
    );
    // 1,000 x $3/M + 4,000 x $0.30/M + 200 x $15/M = $0.0072, plus
    // 2,000 x $3/M + 400 x $15/M = $0.012;
    // the two unpriced requests add nothing.
    assert_usd("max", Some(max.api_equivalent_cost_usd), 0.0192);
    assert_eq!(
        max.tokens,
        UsageBreakdown {
            uncached_input: 3800,
            cache_read: 4000,
            output: 680,
            ..UsageBreakdown::default()
        },
        "max's tokens, its unpriced requests' included"
    );
    assert_eq!(
        max.quota,
        QuotaStatus::Reported { quota: plan },
        "max's quota is what its telemetry reports"
    );
    assert_eq!(
        (api.account.as_str(), api.requests, api.unpriced_requests),
        ("api", 1, 0)
    );
    // 100 x $3/M + 10 x $15/M = $0.0003 + $0.00015.
    assert_usd("api", Some(api.api_equivalent_cost_usd), 0.00045);
    assert!(
        matches!(api.quota, QuotaStatus::Unknown { .. }),
        "an account without telemetry has an unknown quota"
    );
    assert_usd("the session", Some(report.cost_usd), 0.01965);
    assert_eq!(report.unpriced_requests, 2);
}

/// A miss that should have been a hit is priced at what its request's cache
/// writes cost, every tier together. The recorded conversation caches its
/// system prompt behind a 1-hour breakpoint and its messages behind a default
/// (5-minute) one. Its second request, a minute after the first wrote both, is
/// billed as writing both again instead of reading them: a predicted hit billed
/// as a miss (`unexplained`). The first request, a cold start, is no such miss.
#[test]
fn avoidable_miss_costs_its_5m_and_1h_cache_writes() {
    let mut log = TestLog::new("avoidable_miss_costs_its_5m_and_1h_cache_writes");
    let events = [anthropic_rewrite(1, T0), anthropic_rewrite(2, T0 + 60)];
    let report = report_of(&mut log, &events, &BTreeMap::new());

    let [first, second] = report.requests.as_slice() else {
        panic!("one line per request");
    };
    assert_eq!(
        first.cache.miss_reason,
        Some(MissReason::ColdStart),
        "nothing was cached before the first request"
    );
    assert!(
        !first.cache.should_have_been_hit,
        "a cold start is no avoidable miss"
    );
    assert_eq!(
        (second.cache.outcome, second.cache.predicted_hit),
        (CacheOutcome::Miss, true),
        "a hit on the live prefixes was predicted, a miss billed"
    );
    let [miss] = report.misses_that_should_have_been_hits.as_slice() else {
        panic!("exactly one miss that should have been a hit");
    };
    assert_eq!(
        (miss.index, &miss.reason),
        (2, &MissReason::Unexplained),
        "the second request is the miss that should have been a hit"
    );
    // 25,000 x $3.75/M (5-minute writes: $3/M x 1.25) + 31,250 x $6/M (1-hour
    // writes: $3/M x 2) + no default-tier writes = $0.09375 + $0.1875 + $0
    // Each term, and the sum, is an exact
    // binary fraction, and the two non-zero terms differ.
    assert_usd("write cost", miss.write_cost_usd, 0.28125);
    // Both entries were written again by the second request, and each is
    // predicted to expire its own lifetime after that.
    let expiries: Vec<_> =
        report.prefixes.iter().map(|p| (p.block_index, p.predicted_expiry)).collect();
    assert_eq!(
        expiries,
        [(0, utc(T0 + 60 + 3600)), (1, utc(T0 + 60 + 300))],
        "each prefix expires its own lifetime after its last write"
    );
}

/// The same for a provider with a single cache lifetime: an OpenAI request
/// whose whole prompt is implicitly cached, repeated a minute later and billed
/// as writing its 75,000 cached tokens again, is a miss that should have been a
/// hit, priced at its default-tier writes.
#[test]
fn avoidable_miss_costs_its_default_tier_cache_writes() {
    let mut log = TestLog::new("avoidable_miss_costs_its_default_tier_cache_writes");
    let events = [openai_rewrite(1, T0), openai_rewrite(2, T0 + 60)];
    let report = report_of(&mut log, &events, &BTreeMap::new());

    let [miss] = report.misses_that_should_have_been_hits.as_slice() else {
        panic!("exactly one miss that should have been a hit");
    };
    assert_eq!(
        (miss.index, &miss.reason),
        (2, &MissReason::Unexplained),
        "the repeat is the miss that should have been a hit"
    );
    // 75,000 x $2.50/M ($2/M x 1.25), and
    // no 5-minute or 1-hour writes: $0.1875, an exact binary fraction.
    assert_usd("write cost", miss.write_cost_usd, 0.1875);
}
