// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics generic derivations, token and occupancy side. The default
//! registry names its two derivations. `TokenAndModelDerivation` counts an LLM
//! request's EP14 cache reads and writes per billing tier (`Metric::Tokens`
//! buckets `cache_read`, `cache_write_5m`, `cache_write_1h` and
//! `cache_write_default`, from `processor::llm_request_tokens`) and writes no
//! row for a category, or a turn direction, that has no tokens.
//! `ContextOccupancyDerivation` records the absolute resident tokens when the
//! context window is unknown or zero.
//!
//! Governing text: `specs/LLM-Request-Capture.md` § "Implementation status
//! (EP14)", the "Reports" bullet ("The analytics processor sums cache reads and
//! writes by tier per session"); `specs/Session-Analytics.md` § "Overall tokens
//! spent per workspace" and § "Context-size heatmap per project and per agent
//! role" ("Percent occupancy (and absolute tokens)");
//! `milestones/Session-Analytics.milestones.org` M0 (the generic processor and
//! its derivations).
//!
//! Mocks: none. The events are `SessionEvent`s as the recorder writes them,
//! replayed through the real `MetricProcessor` into a real `AnalyticsStore`.
//! Each test writes its full output to its own log
//! (`ah_otel::test_support::TestLog`), whose path is printed only when the test
//! fails.

use std::sync::Arc;

use ah_otel::test_support::TestLog;

use ah_analytics::{AnalyticsStore, Metric, MetricProcessor, Scope, SessionContext};
use ah_rest_api_contract::{SessionEvent, SessionLlmRequestEvent, TokenUsage, TokenUsageSource};

const SONNET: &str = "claude-sonnet-4-5";
const GPT: &str = "gpt-6.1-sol";

/// A recorded `LlmRequest` of `model` that reported `usage`, as the session
/// event the recorder writes.
fn event(model: &str, usage: TokenUsage) -> SessionEvent {
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: model.as_bytes().to_vec(),
        message_count: 3,
        response_summary: b"...".to_vec(),
        has_tool_calls: false,
        usage: Some(Arc::new(usage)),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: 1_792_454_400,
        capture: None,
    })
}

/// A `TurnComplete` reporting `input` and `output` tokens.
fn turn(input: u64, output: u64) -> SessionEvent {
    SessionEvent::turn_complete("end_turn", input, output, 1_792_454_460)
}

/// Anthropic Messages usage (input excludes the cache): 1,000 uncached input
/// tokens, 4,000 read from the cache, 1,000 written to a 5-minute entry and
/// 600 to a 1-hour one, and 200 output tokens.
fn anthropic_usage() -> TokenUsage {
    TokenUsage {
        source: TokenUsageSource::ProxyResponse,
        input_tokens: Some(1000),
        output_tokens: Some(200),
        cache_read_input_tokens: Some(4000),
        cache_creation_input_tokens: Some(1600),
        cache_creation_ephemeral_5m_input_tokens: Some(1000),
        cache_creation_ephemeral_1h_input_tokens: Some(600),
        ..TokenUsage::default()
    }
}

/// OpenAI Responses usage (input includes the cache): 2,000 input tokens, of
/// which 300 were read from the cache and 700 written to it, and 100 output
/// tokens.
fn openai_usage() -> TokenUsage {
    TokenUsage {
        source: TokenUsageSource::ProxyResponse,
        input_tokens: Some(2000),
        output_tokens: Some(100),
        input_cached_tokens: Some(300),
        cache_write_tokens: Some(700),
        ..TokenUsage::default()
    }
}

/// Usage that reports no cache field at all: every input token is uncached.
fn uncached_usage() -> TokenUsage {
    TokenUsage {
        source: TokenUsageSource::ProviderReported,
        input_tokens: Some(800),
        output_tokens: Some(90),
        ..TokenUsage::default()
    }
}

/// Replays `events` as session `session` through the default registry into a
/// fresh store, and logs what it wrote.
fn replay(log: &mut TestLog, session: &str, events: &[SessionEvent]) -> AnalyticsStore {
    let mut store = AnalyticsStore::new();
    let processor = MetricProcessor::with_default_generic_derivations();
    processor.process(&SessionContext::new(session), events, &mut store);
    log.record(session, events);
    log.record("counters", store.counters().collect::<Vec<_>>());
    store
}

/// Every `Metric::Tokens` counter of `session`, as `(bucket, value)` in bucket
/// order, zero-valued rows included: a row the derivation wrote with nothing
/// in it is a row it should not have written.
fn token_rows(store: &AnalyticsStore, session: &str) -> Vec<(String, u64)> {
    let scope = Scope::Session(session.to_string());
    let mut rows: Vec<_> = store
        .counters()
        .filter(|c| c.scope == scope && c.metric == Metric::Tokens)
        .map(|c| (c.bucket, c.value))
        .collect();
    rows.sort();
    rows
}

/// `(bucket, value)` rows as `token_rows` returns them.
fn rows(expected: &[(&str, u64)]) -> Vec<(String, u64)> {
    expected.iter().map(|&(bucket, value)| (bucket.to_string(), value)).collect()
}

/// The `Metric::ContextOccupancy` values one turn of 1,500 resident (input)
/// tokens records in a session whose context window is `window` tokens.
fn occupancy(log: &mut TestLog, window: Option<u64>) -> Vec<f64> {
    let ctx = SessionContext {
        context_window_tokens: window,
        ..SessionContext::new("occupancy")
    };
    let mut store = AnalyticsStore::new();
    let processor = MetricProcessor::with_default_generic_derivations();
    processor.process(&ctx, &[turn(1500, 10)], &mut store);
    let values: Vec<f64> = store
        .samples()
        .filter(|s| s.metric == Metric::ContextOccupancy)
        .map(|s| s.value)
        .collect();
    log.record("occupancy", (window, &values));
    values
}

/// The default registry is the two generic derivations; their names are the
/// registry's diagnostics.
#[test]
fn default_registry_names_its_two_generic_derivations() {
    let mut log = TestLog::new("default_registry_names_its_two_generic_derivations");
    let names = MetricProcessor::with_default_generic_derivations().derivation_names();
    log.record("derivation names", &names);
    assert_eq!(names, ["tokens_and_models", "context_occupancy"]);
    assert_eq!(
        MetricProcessor::default().derivation_names(),
        names,
        "the default processor is the default registry"
    );
}

/// Each cache category of an LLM request is counted in its own
/// `Metric::Tokens` bucket beside the input and output counts (and OpenAI's
/// `cached` read count), and a category the request has no tokens in gets no
/// row.
#[test]
fn llm_request_cache_tiers_are_counted_in_their_own_buckets() {
    let mut log = TestLog::new("llm_request_cache_tiers_are_counted_in_their_own_buckets");
    let claude = replay(&mut log, "claude", &[event(SONNET, anthropic_usage())]);
    assert_eq!(
        token_rows(&claude, "claude"),
        rows(&[
            ("cache_read", 4000),
            ("cache_write_1h", 600),
            ("cache_write_5m", 1000),
            ("input", 1000),
            ("output", 200),
        ]),
        "no cache_write_default row: nothing was written at that tier"
    );
    let openai = replay(&mut log, "openai", &[event(GPT, openai_usage())]);
    assert_eq!(
        token_rows(&openai, "openai"),
        rows(&[
            ("cache_read", 300),
            ("cache_write_default", 700),
            ("cached", 300),
            ("input", 2000),
            ("output", 100),
        ]),
        "no 5-minute or 1-hour rows: OpenAI has a single cache lifetime"
    );
}

/// A request without cache use writes its input and output rows and nothing
/// else: no zero-valued cache rows.
#[test]
fn llm_request_without_cache_use_writes_no_cache_rows() {
    let mut log = TestLog::new("llm_request_without_cache_use_writes_no_cache_rows");
    let store = replay(&mut log, "plain", &[event(SONNET, uncached_usage())]);
    assert_eq!(
        token_rows(&store, "plain"),
        rows(&[("input", 800), ("output", 90)])
    );
}

/// A turn that reports no input tokens, or no output tokens, writes no row for
/// that direction. Each turn is its own session, so a zero row cannot hide in
/// another turn's sum.
#[test]
fn turn_without_input_or_output_tokens_writes_no_zero_row() {
    let mut log = TestLog::new("turn_without_input_or_output_tokens_writes_no_zero_row");
    let no_input = replay(&mut log, "no-input", &[turn(0, 30)]);
    assert_eq!(
        token_rows(&no_input, "no-input"),
        rows(&[("output", 30)]),
        "a turn without input tokens writes no input row"
    );
    let no_output = replay(&mut log, "no-output", &[turn(1500, 0)]);
    assert_eq!(
        token_rows(&no_output, "no-output"),
        rows(&[("input", 1500)]),
        "a turn without output tokens writes no output row"
    );
}

/// Occupancy is a share of the window only when the window is known and not
/// zero; a zero-token window, like an unknown one, records the absolute
/// resident tokens instead of a division by zero.
#[test]
fn zero_context_window_records_absolute_occupancy() {
    let mut log = TestLog::new("zero_context_window_records_absolute_occupancy");
    assert_eq!(
        occupancy(&mut log, Some(0)),
        [1500.0],
        "a zero window records the absolute tokens"
    );
    assert_eq!(
        occupancy(&mut log, None),
        [1500.0],
        "an unknown window records the absolute tokens"
    );
    assert_eq!(
        occupancy(&mut log, Some(2000)),
        [0.75],
        "a known window records the share it holds"
    );
}
