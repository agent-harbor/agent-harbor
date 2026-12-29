// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The usage metrics of `serve-remote` (milestone EWS12 of
//! `milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`;
//! RUM-T-1, RUM-T-2, RUM-T-5, RUM-T-6 and RUM-T-7 of
//! `specs/Remote-LLM-Proxy-Usage-Metrics.md`).
//!
//! The per-dialect tests drive the production reading
//! ([`UsageCounters`], which calls `ah_llm_cost`'s normalization) and the
//! production Prometheus writer over recorded-shape usage objects; the
//! end-to-end test runs the real `serve-remote` binary.
//!
//! # Mocks
//!
//! - **The provider.** The end-to-end test talks to the loopback provider
//!   simulator of `tests/support/remote_proxy.rs`, never to a real provider:
//!   the test needs exact usage objects, a scripted `401` and a malformed
//!   body on cue, which no real provider gives.
//! - **The usage objects** are written by hand in each provider's documented
//!   shape (Anthropic Messages, OpenAI Chat Completions and Responses, Gemini
//!   `usageMetadata`); their numbers are invented.
//!
//! Every account name and key here is synthetic.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use llm_api_proxy::admin::PrometheusText;
use llm_api_proxy::remote::usage_metrics::{
    OTHER_MODEL, UsageCounters, UsageExchange, UsageProvider, allowed_models, render_usage,
};

#[path = "support/remote_proxy.rs"]
mod support;
use support::*;

const TOKENS: &str = "ah_llm_proxy_usage_tokens_total";
const REASONING: &str = "ah_llm_proxy_usage_reasoning_tokens_total";
const EXCHANGES: &str = "ah_llm_proxy_usage_exchanges_total";
const DOLLARS: &str = "ah_llm_proxy_usage_list_price_cost_usd_total";
const UNPRICED: &str = "ah_llm_proxy_usage_unpriced_exchanges_total";

/// The samples of `family` in an exposition, with their labels.
fn samples(text: &str, family: &str) -> Vec<(BTreeMap<String, String>, f64)> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix(family)?;
            let (labels, value) = match rest.strip_prefix('{') {
                Some(rest) => rest.split_once("} ")?,
                None => ("", rest.strip_prefix(' ')?),
            };
            let labels = labels
                .split(',')
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (name, value) = pair.split_once('=').expect("label pair");
                    (name.to_string(), value.trim_matches('"').to_string())
                })
                .collect();
            Some((labels, value.parse().expect("sample value")))
        })
        .collect()
}

/// The sum of the samples of `family` whose labels include every pair of `with`.
fn total(text: &str, family: &str, with: &[(&str, &str)]) -> f64 {
    samples(text, family)
        .into_iter()
        .filter(|(labels, _)| {
            with.iter()
                .all(|(name, value)| labels.get(*name).map(String::as_str) == Some(*value))
        })
        .map(|(_, value)| value)
        .sum()
}

/// The `type` → count map of the token family for `account`.
fn tokens_of(text: &str, account: &str) -> BTreeMap<String, f64> {
    samples(text, TOKENS)
        .into_iter()
        .filter(|(labels, _)| labels["account"] == account)
        .map(|(labels, value)| (labels["type"].clone(), value))
        .collect()
}

fn render(counters: &UsageCounters) -> String {
    let mut text = PrometheusText::new();
    render_usage(&mut text, &counters.snapshot());
    text.finish()
}

/// One recorded exchange of `account` on `host`/`path` answered `status`.
fn exchange<'a>(
    account: &'a str,
    host: &'a str,
    path: &'a str,
    status: u16,
    request: &'a [u8],
    response: &'a [u8],
) -> UsageExchange<'a> {
    UsageExchange {
        agent: "claude",
        account,
        origin_host: host,
        path,
        status,
        request_body: request,
        response_body: response,
    }
}

/// The dialects of RUM-T-1: account, host, path, request, response.
fn dialect_fixtures() -> Vec<(&'static str, &'static str, &'static str, String, String)> {
    vec![
        (
            "account-A",
            "api.anthropic.com",
            "/v1/messages",
            r#"{"model":"claude-sonnet-4-5-20250929"}"#.to_string(),
            serde_json::json!({"usage": {
                "input_tokens": 100, "cache_read_input_tokens": 2000,
                "cache_creation_input_tokens": 300,
                "cache_creation": {"ephemeral_5m_input_tokens": 200, "ephemeral_1h_input_tokens": 100},
                "output_tokens": 50}})
            .to_string(),
        ),
        (
            "account-B",
            "api.openai.com",
            "/v1/chat/completions",
            r#"{"model":"gpt-5"}"#.to_string(),
            serde_json::json!({"usage": {
                "prompt_tokens": 1500,
                "prompt_tokens_details": {"cached_tokens": 1000, "cache_write_tokens": 200},
                "completion_tokens": 80,
                "completion_tokens_details": {"reasoning_tokens": 30}}})
            .to_string(),
        ),
        (
            "account-C",
            "chatgpt.com",
            "/backend-api/codex/responses",
            r#"{"model":"gpt-5.3-codex"}"#.to_string(),
            serde_json::json!({"type": "response.completed", "response": {"usage": {
                "input_tokens": 900,
                "input_tokens_details": {"cached_tokens": 600},
                "output_tokens": 120,
                "output_tokens_details": {"reasoning_tokens": 70}}}})
            .to_string(),
        ),
        (
            "account-D",
            "cloudcode-pa.googleapis.com",
            "/v1internal:generateContent",
            r#"{"model":"gemini-2.5-pro"}"#.to_string(),
            serde_json::json!({"response": {
                "candidates": [{"content": {"parts": [{"text": "ok"}]}, "finishReason": "STOP"}],
                "usageMetadata": {
                "promptTokenCount": 700, "cachedContentTokenCount": 400,
                "candidatesTokenCount": 60, "thoughtsTokenCount": 40}}})
            .to_string(),
        ),
    ]
}

/// RUM-T-1: one exchange per dialect gives the spec's table; types a
/// response does not carry are not exported; reasoning is apart from output.
#[test]
fn test_usage_tokens_by_type_per_dialect() {
    let mut log = TestLog::new("test_usage_tokens_by_type_per_dialect");
    let counters = UsageCounters::default();
    for (account, host, path, request, response) in dialect_fixtures() {
        counters.record(&exchange(
            account,
            host,
            path,
            200,
            request.as_bytes(),
            response.as_bytes(),
        ));
    }
    let text = render(&counters);
    log.line(&text);
    let expect = |pairs: &[(&str, f64)]| -> BTreeMap<String, f64> {
        pairs.iter().map(|(kind, count)| (kind.to_string(), *count)).collect()
    };
    let cases = [
        (
            "account-A",
            expect(&[
                ("input", 100.0),
                ("cache_read", 2000.0),
                ("cache_write_5m", 200.0),
                ("cache_write_1h", 100.0),
                ("output", 50.0),
            ]),
        ),
        (
            "account-B",
            expect(&[
                ("input", 300.0),
                ("cache_read", 1000.0),
                ("cache_write", 200.0),
                ("output", 80.0),
            ]),
        ),
        (
            "account-C",
            expect(&[("input", 300.0), ("cache_read", 600.0), ("output", 120.0)]),
        ),
        (
            "account-D",
            expect(&[("input", 300.0), ("cache_read", 400.0), ("output", 100.0)]),
        ),
    ];
    for (account, expected) in &cases {
        let found = tokens_of(&text, account);
        log.check(
            &found == expected,
            format!("{account}: {found:?} == {expected:?}"),
        );
    }
    // Vacuity guard: every type is non-zero somewhere, cache_read for both
    // Anthropic and OpenAI.
    for kind in [
        "input",
        "cache_read",
        "cache_write_5m",
        "cache_write_1h",
        "cache_write",
        "output",
    ] {
        log.check(
            total(&text, TOKENS, &[("type", kind)]) > 0.0,
            format!("{kind} is exercised"),
        );
    }
    let labels = samples(&text, TOKENS);
    let models: BTreeMap<String, String> = labels
        .iter()
        .map(|(labels, _)| {
            (
                labels["account"].clone(),
                format!("{}/{}", labels["provider"], labels["model"]),
            )
        })
        .collect();
    log.check(
        models["account-A"] == "anthropic/claude-sonnet-4-5"
            && models["account-B"] == "openai/gpt-5"
            && models["account-C"] == "openai/gpt-5.3-codex"
            && models["account-D"] == "gemini/gemini-2.5-pro",
        format!("provider and model labels: {models:?}"),
    );
    // Reasoning: OpenAI's details and Gemini's thoughts, never added to output.
    let reasoning: BTreeMap<String, f64> = samples(&text, REASONING)
        .into_iter()
        .map(|(labels, value)| (labels["account"].clone(), value))
        .collect();
    log.check(
        reasoning
            == BTreeMap::from([
                ("account-B".to_string(), 30.0),
                ("account-C".to_string(), 70.0),
                ("account-D".to_string(), 40.0),
            ]),
        format!("reasoning: {reasoning:?}"),
    );

    // An Anthropic write reported with no tier split is a 5-minute write
    // (the API's default lifetime); no 1-hour type is exported for it.
    let untiered = UsageCounters::default();
    untiered.record(&exchange(
        "account-E",
        "api.anthropic.com",
        "/v1/messages",
        200,
        br#"{"model":"claude-sonnet-4-5"}"#,
        br#"{"usage":{"input_tokens":10,"cache_creation_input_tokens":500,"output_tokens":1}}"#,
    ));
    let found = tokens_of(&render(&untiered), "account-E");
    log.check(
        found.get("cache_write_5m") == Some(&500.0) && !found.contains_key("cache_write_1h"),
        format!("an untiered write is cache_write_5m: {found:?}"),
    );

    // The same underlying request (100 new tokens, 2000 read from the cache)
    // in Anthropic and OpenAI form has the same input.
    let same = UsageCounters::default();
    same.record(&exchange(
        "account-A",
        "api.anthropic.com",
        "/v1/messages",
        200,
        br#"{"model":"claude-sonnet-4-5"}"#,
        br#"{"usage":{"input_tokens":100,"cache_read_input_tokens":2000,"output_tokens":5}}"#,
    ));
    same.record(&exchange(
        "account-B",
        "api.openai.com",
        "/v1/chat/completions",
        200,
        br#"{"model":"gpt-5"}"#,
        br#"{"usage":{"prompt_tokens":2100,"prompt_tokens_details":{"cached_tokens":2000},"completion_tokens":5}}"#,
    ));
    let text = render(&same);
    log.check(
        tokens_of(&text, "account-A") == tokens_of(&text, "account-B"),
        format!(
            "{:?} == {:?}",
            tokens_of(&text, "account-A"),
            tokens_of(&text, "account-B")
        ),
    );
}

/// A streamed Anthropic response: `message_start` with `start_output`, a text
/// delta of `streamed` characters, and the final `message_delta` when `ends`.
fn anthropic_stream(start_output: u64, streamed: usize, ends: bool) -> String {
    let mut events = vec![
        serde_json::json!({"type": "message_start", "message": {"usage": {
            "input_tokens": 40, "cache_read_input_tokens": 500, "output_tokens": start_output}}}),
        serde_json::json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "x".repeat(streamed)}}),
    ];
    if ends {
        events.push(serde_json::json!({"type": "message_delta", "usage": {"output_tokens": 700}}));
    }
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

/// RUM-T-2: a complete stream is reported, a cut one estimated with only its
/// wire counts; a 429 and a body with no usage are absent with no tokens.
#[test]
fn test_usage_coverage_reported_estimated_absent() {
    let mut log = TestLog::new("test_usage_coverage_reported_estimated_absent");
    let request = br#"{"model":"claude-sonnet-4-5"}"#;
    let host = "api.anthropic.com";
    let path = "/v1/messages";
    // Vacuity guard: the cut stream's text estimate is non-zero and larger
    // than message_start's output.
    let cut = anthropic_stream(1, 4000, false);
    let (estimated, flagged) =
        ah_llm_cost::live_usage::stream_usage(cut.as_bytes()).expect("a stream");
    log.check(
        flagged && estimated["output_tokens"].as_u64().unwrap_or(0) > 1,
        format!("the cut stream carries an estimate: {estimated}"),
    );

    let counters = UsageCounters::default();
    let complete = anthropic_stream(1, 40, true);
    counters.record(&exchange(
        "account-A",
        host,
        path,
        200,
        request,
        complete.as_bytes(),
    ));
    counters.record(&exchange(
        "account-B",
        host,
        path,
        200,
        request,
        cut.as_bytes(),
    ));
    counters.record(&exchange(
        "account-C",
        host,
        path,
        429,
        request,
        br#"{"type":"error","error":{"type":"rate_limit_error"}}"#,
    ));
    counters.record(&exchange(
        "account-D",
        host,
        path,
        200,
        request,
        br#"{"id":"msg_1","content":[]}"#,
    ));
    let text = render(&counters);
    log.line(&text);
    let coverage = |account: &str| -> Vec<(String, f64)> {
        samples(&text, EXCHANGES)
            .into_iter()
            .filter(|(labels, _)| labels["account"] == account)
            .map(|(labels, value)| (labels["usage"].clone(), value))
            .collect()
    };
    log.check(
        coverage("account-A") == [("reported".to_string(), 1.0)],
        format!("complete: {:?}", coverage("account-A")),
    );
    log.check(
        coverage("account-B") == [("estimated".to_string(), 1.0)],
        format!("cut: {:?}", coverage("account-B")),
    );
    log.check(
        coverage("account-C") == [("absent".to_string(), 1.0)],
        format!("429: {:?}", coverage("account-C")),
    );
    log.check(
        coverage("account-D") == [("absent".to_string(), 1.0)],
        format!("no usage: {:?}", coverage("account-D")),
    );
    log.check(
        tokens_of(&text, "account-A")["output"] == 700.0,
        format!(
            "the complete stream's output is the final usage: {:?}",
            tokens_of(&text, "account-A")
        ),
    );
    log.check(
        tokens_of(&text, "account-B")
            == BTreeMap::from([
                ("input".to_string(), 40.0),
                ("cache_read".to_string(), 500.0),
                ("output".to_string(), 1.0),
            ]),
        format!(
            "the cut stream adds its wire counts only: {:?}",
            tokens_of(&text, "account-B")
        ),
    );
    log.check(
        tokens_of(&text, "account-C").is_empty() && tokens_of(&text, "account-D").is_empty(),
        "absent exchanges add no token",
    );

    // A non-2xx answer is absent even when its body carries a usage object.
    let error = UsageCounters::default();
    error.record(&exchange(
        "account-E",
        host,
        path,
        500,
        request,
        br#"{"type":"error","usage":{"input_tokens":10,"output_tokens":1}}"#,
    ));
    let text = render(&error);
    log.check(
        total(&text, EXCHANGES, &[("usage", "absent")]) == 1.0
            && tokens_of(&text, "account-E").is_empty(),
        format!("a 500 with usage is absent with no token: {text}"),
    );

    // Gemini: a stream whose last chunk names no finishReason was cut, and is
    // estimated with its wire counts; the same stream ended is reported.
    let chunk = |text: &str, output: u64, finish: bool| {
        let mut candidate = serde_json::json!({"content": {"parts": [{"text": text}]}});
        if finish {
            candidate["finishReason"] = "STOP".into();
        }
        format!(
            "data: {}\n\n",
            serde_json::json!({"response": {"candidates": [candidate],
                "usageMetadata": {"promptTokenCount": 700, "candidatesTokenCount": output}}})
        )
    };
    let gemini_cut = format!("{}{}", chunk("hel", 1, false), chunk("lo", 2, false));
    let gemini_done = format!("{}{}", chunk("hel", 1, false), chunk("lo", 3, true));
    let gemini = UsageCounters::default();
    for (account, body) in [("account-F", &gemini_cut), ("account-G", &gemini_done)] {
        gemini.record(&exchange(
            account,
            "cloudcode-pa.googleapis.com",
            "/v1internal:streamGenerateContent",
            200,
            br#"{"model":"gemini-2.5-pro"}"#,
            body.as_bytes(),
        ));
    }
    let text = render(&gemini);
    log.line(&text);
    log.check(
        total(
            &text,
            EXCHANGES,
            &[("account", "account-F"), ("usage", "estimated")],
        ) == 1.0
            && total(
                &text,
                EXCHANGES,
                &[("account", "account-G"), ("usage", "reported")],
            ) == 1.0,
        format!(
            "a cut Gemini stream is estimated, an ended one reported: {:?}",
            samples(&text, EXCHANGES)
        ),
    );
    log.check(
        tokens_of(&text, "account-F").get("output") == Some(&2.0),
        "the cut Gemini stream adds the counts it carried",
    );
}

/// RUM-T-5: a thousand model strings outside the allow-list add one `other`
/// series per family; an allow-listed model keeps its own; an id of another
/// provider is `other`; no label is a session, request or device id.
#[test]
fn test_usage_model_label_is_bounded_and_account_joins() {
    let mut log = TestLog::new("test_usage_model_label_is_bounded_and_account_joins");
    let counters = UsageCounters::default();
    let response = br#"{"usage":{"input_tokens":1,"output_tokens":1}}"#;
    for index in 0..1000 {
        let request = format!(
            r#"{{"model":"client-chosen-{index}","metadata":{{"user_id":"session-{index}"}}}}"#
        );
        counters.record(&exchange(
            "account-A",
            "api.anthropic.com",
            "/v1/messages",
            200,
            request.as_bytes(),
            response,
        ));
    }
    counters.record(&exchange(
        "account-A",
        "api.anthropic.com",
        "/v1/messages",
        200,
        br#"{"model":"claude-opus-4-1"}"#,
        response,
    ));
    // An OpenAI id served on a Claude account is not one of its models.
    counters.record(&exchange(
        "account-A",
        "api.anthropic.com",
        "/v1/messages",
        200,
        br#"{"model":"gpt-5"}"#,
        response,
    ));
    let text = render(&counters);
    let models: Vec<String> = samples(&text, EXCHANGES)
        .into_iter()
        .map(|(labels, _)| labels["model"].clone())
        .collect();
    log.check(
        models == [OTHER_MODEL.to_string(), "claude-opus-4-1".to_string()]
            || models == ["claude-opus-4-1".to_string(), OTHER_MODEL.to_string()],
        format!("one series per model: {models:?}"),
    );
    log.check(
        total(&text, EXCHANGES, &[("model", OTHER_MODEL)]) == 1001.0,
        "the thousand strings and the other provider's id are other",
    );
    for family in [TOKENS, EXCHANGES] {
        for (labels, _) in samples(&text, family) {
            let names: Vec<&str> = labels.keys().map(String::as_str).collect();
            log.check(
                names.iter().all(|name| {
                    ["agent", "provider", "account", "model", "type", "usage"].contains(name)
                }),
                format!("{family} labels: {names:?}"),
            );
            log.check(
                labels
                    .values()
                    .all(|value| !value.contains("session-") && !value.contains("client-chosen")),
                format!("no client string in {family}: {labels:?}"),
            );
        }
    }
}

/// RUM-T-7: the real `promtool check metrics` accepts the exposition, empty
/// and filled. Fails, never skips, without promtool: the dev shell carries it
/// (`nix/package-sets/tools.nix`, `metricsValidators`).
#[cfg(unix)]
#[test]
fn test_usage_exposition_passes_promtool() {
    let mut log = TestLog::new("test_usage_exposition_passes_promtool");
    let check = |log: &mut TestLog, what: &str, text: &str| {
        use std::io::Write as _;
        let mut child = std::process::Command::new("promtool")
            .args(["check", "metrics"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("promtool runs (it is in the dev shell)");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(text.as_bytes())
            .expect("write exposition");
        let output = ah_process_output::ReliableWaitWithOutput::reliable_wait_with_output(child)
            .expect("promtool output");
        let report = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        log.line(format!("{what}: {report}"));
        // promtool exits 3 for lint findings only (it then names each); a
        // malformed exposition is exit 1. The usage families must produce no
        // finding at all.
        log.check(
            output.status.success(),
            format!("{what}: promtool accepts it: {report}"),
        );
    };
    let empty = render(&UsageCounters::default());
    let counters = UsageCounters::default();
    for (account, host, path, request, response) in dialect_fixtures() {
        counters.record(&exchange(
            account,
            host,
            path,
            200,
            request.as_bytes(),
            response.as_bytes(),
        ));
    }
    // A rate-limit reading with a fractional reset, so the gauges' samples go
    // through promtool too.
    counters.observe_rate_limits(
        "codex",
        "account-B",
        &[
            (
                "x-ratelimit-limit-tokens".to_string(),
                "30000000".to_string(),
            ),
            (
                "x-ratelimit-remaining-tokens".to_string(),
                "29990000".to_string(),
            ),
            ("x-ratelimit-reset-tokens".to_string(), "120ms".to_string()),
        ],
        chrono::Utc::now(),
    );
    let filled = render(&counters);
    log.check(
        filled.contains("ah_llm_proxy_account_ratelimit_reset_timestamp_seconds{"),
        "vacuity: the filled exposition carries a rate-limit sample",
    );
    for text in [&empty, &filled] {
        for family in [TOKENS, REASONING, EXCHANGES, DOLLARS, UNPRICED] {
            log.check(
                text.contains(&format!("# TYPE {family} counter")),
                format!("{family} is described"),
            );
        }
        for family in ["limit", "remaining", "reset_timestamp_seconds"] {
            let family = format!("ah_llm_proxy_account_ratelimit_{family}");
            log.check(
                text.contains(&format!("# TYPE {family} gauge")),
                format!("{family} is described"),
            );
        }
    }
    check(&mut log, "empty", &empty);
    check(&mut log, "filled", &filled);
}

// ---------------------------------------------------------------------------
// List-price dollars (RUM-T-3)
// ---------------------------------------------------------------------------

/// The dialect of each fixture account's path.
fn dialect_of(path: &str) -> ah_llm_cost::UsageDialect {
    ah_llm_cost::UsageDialect::from_path(path)
}

/// What the session viewer computes for the same exchange: `request_cost`
/// over the usage record the proxy's feed would carry, completed on `day`.
fn viewer_cost(path: &str, request: &str, response: &str, day: chrono::NaiveDate) -> Option<f64> {
    let model = serde_json::from_str::<serde_json::Value>(request).expect("request")["model"]
        .as_str()
        .expect("model")
        .to_string();
    let usage = ah_llm_cost::response_usage(response.as_bytes()).map(|usage| {
        ah_llm_cost::normalize_usage(
            dialect_of(path),
            &usage,
            ah_domain_types::TokenUsageSource::ProxyResponse,
        )
    });
    let completed_at_ms =
        day.and_hms_opt(12, 0, 0).expect("noon").and_utc().timestamp_millis() as u64;
    let record = ah_llm_cost::live_usage::UsageRecord {
        request_id: "r".to_string(),
        role: ah_llm_cost::live_usage::RequestRole::Main,
        model,
        usage,
        estimated: false,
        source: ah_llm_cost::live_usage::UsageSource::RemoteProxy,
        account: None,
        window_headers: None,
        provider_host: None,
        started_at_ms: completed_at_ms - 1_000,
        completed_at_ms,
        first_usage_at_ms: 0,
        context_window_tokens: None,
    };
    let table = ah_llm_cost::PriceTable::builtin_shared().expect("builtin table");
    ah_llm_cost::session_cost::request_cost(&record, table).api_equivalent
}

/// RUM-T-3: the dollars equal the session viewer's `request_cost` for one
/// exchange per dialect; a model whose price changes on a date is priced by
/// the row of the exchange's day; an unknown model raises the unpriced count
/// and not the dollars; a provider's `usage.cost` is counted verbatim as
/// `provider_reported`.
#[test]
fn test_usage_list_price_dollars_match_request_cost() {
    let mut log = TestLog::new("test_usage_list_price_dollars_match_request_cost");
    let day = chrono::NaiveDate::from_ymd_opt(2026, 11, 20).expect("day");
    let counters = UsageCounters::default();
    let mut expected = BTreeMap::new();
    for (account, host, path, request, response) in dialect_fixtures() {
        counters.record_on(
            &exchange(
                account,
                host,
                path,
                200,
                request.as_bytes(),
                response.as_bytes(),
            ),
            day,
        );
        expected.insert(
            account.to_string(),
            viewer_cost(path, &request, &response, day).expect("priced"),
        );
    }
    // Vacuity guard: the four figures are non-zero and pairwise different.
    let figures: Vec<f64> = expected.values().copied().collect();
    log.check(
        figures.iter().all(|usd| *usd > 0.0)
            && figures
                .iter()
                .enumerate()
                .all(|(i, a)| figures.iter().skip(i + 1).all(|b| (a - b).abs() > 1e-12)),
        format!("the dialects price differently: {expected:?}"),
    );
    // A model whose price doubles on 2027-01-01 (gemini-3.8-flash: input
    // $0.75 -> $1.50, output $3.75 -> $7.50), answered on each side of it.
    let dated = br#"{"model":"gemini-3.8-flash"}"#;
    let gemini = br#"{"usageMetadata":{"promptTokenCount":1000,"candidatesTokenCount":100}}"#;
    let gemini_path = "/v1beta/models/gemini-3.8-flash:generateContent";
    let gemini_host = "generativelanguage.googleapis.com";
    let before = chrono::NaiveDate::from_ymd_opt(2026, 12, 31).expect("day");
    let after = chrono::NaiveDate::from_ymd_opt(2027, 1, 5).expect("day");
    let dated_cost = |on| {
        viewer_cost(
            gemini_path,
            r#"{"model":"gemini-3.8-flash"}"#,
            std::str::from_utf8(gemini).expect("utf8"),
            on,
        )
        .expect("gemini-3.8-flash priced")
    };
    let (cost_before, cost_after) = (dated_cost(before), dated_cost(after));
    log.check(
        cost_before > 0.0 && (cost_after - 2.0 * cost_before).abs() < 1e-12,
        format!("vacuity: each day's row prices the request: {cost_before} then {cost_after}"),
    );
    counters.record_on(
        &exchange("account-E", gemini_host, gemini_path, 200, dated, gemini),
        before,
    );
    counters.record_on(
        &exchange("account-F", gemini_host, gemini_path, 200, dated, gemini),
        after,
    );
    // A model no table has.
    counters.record_on(
        &exchange(
            "account-G",
            "api.anthropic.com",
            "/v1/messages",
            200,
            br#"{"model":"claude-not-in-any-table"}"#,
            br#"{"usage":{"input_tokens":10,"output_tokens":10}}"#,
        ),
        day,
    );
    // The provider's own dollars (OpenRouter's usage.cost).
    counters.record_on(
        &exchange(
            "account-H",
            "api.anthropic.com",
            "/v1/messages",
            200,
            br#"{"model":"claude-sonnet-4-5"}"#,
            br#"{"usage":{"input_tokens":10,"output_tokens":10,"cost":0.4375}}"#,
        ),
        day,
    );
    let text = render(&counters);
    log.line(&text);
    for (account, usd) in &expected {
        let found = total(
            &text,
            DOLLARS,
            &[("account", account), ("source", "price_table")],
        );
        log.check(
            (found - usd).abs() < 1e-9,
            format!("{account}: {found} == request_cost {usd}"),
        );
        log.check(
            total(&text, UNPRICED, &[("account", account)]) == 0.0,
            format!("{account} is priced"),
        );
    }
    for (account, usd) in [("account-E", cost_before), ("account-F", cost_after)] {
        let found = total(&text, DOLLARS, &[("account", account)]);
        log.check(
            (found - usd).abs() < 1e-9 && total(&text, UNPRICED, &[("account", account)]) == 0.0,
            format!("{account}: priced by its day's row, {found} == {usd}"),
        );
    }
    log.check(
        total(&text, DOLLARS, &[("account", "account-G")]) == 0.0
            && total(&text, UNPRICED, &[("account", "account-G")]) == 1.0,
        "account-G: unpriced, and no dollar",
    );
    log.check(
        total(
            &text,
            DOLLARS,
            &[("account", "account-H"), ("source", "provider_reported")],
        ) == 0.4375
            && total(
                &text,
                DOLLARS,
                &[("account", "account-H"), ("source", "price_table")],
            ) == 0.0,
        "usage.cost is used verbatim as provider_reported",
    );
    // RUM-INV2: two huge provider figures never make the counter infinite.
    let huge = UsageCounters::default();
    for _ in 0..2 {
        huge.record_on(
            &exchange(
                "account-I",
                "api.anthropic.com",
                "/v1/messages",
                200,
                br#"{"model":"claude-sonnet-4-5"}"#,
                br#"{"usage":{"input_tokens":1,"output_tokens":1,"cost":1e308}}"#,
            ),
            day,
        );
    }
    let huge_usd = total(&render(&huge), DOLLARS, &[("account", "account-I")]);
    log.check(
        huge_usd.is_finite() && huge_usd == 1e308,
        format!("a sum past the finite range is not added: {huge_usd}"),
    );
    // RUM-INV3: no series carries both tokens and dollars.
    log.check(
        samples(&text, DOLLARS).iter().all(|(labels, _)| !labels.contains_key("type"))
            && samples(&text, TOKENS).iter().all(|(labels, _)| !labels.contains_key("source")),
        "tokens and dollars are separate families",
    );
}

/// A tracing writer that keeps what the code under test logs.
#[derive(Clone, Default)]
struct CapturedLog(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLog {
    type Writer = CapturedLog;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl CapturedLog {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("log lock")).into_owned()
    }

    /// The lines of event `event`.
    fn events(&self, event: &str) -> Vec<String> {
        let marker = format!("event=\"{event}\"");
        self.text()
            .lines()
            .filter(|line| line.contains(&marker))
            .map(str::to_string)
            .collect()
    }
}

/// One Anthropic exchange of `model` on `account`: a million input and a
/// million output tokens, so its list price is the row's input plus output
/// rate.
fn anthropic_exchange<'a>(account: &'a str, request: &'a [u8]) -> UsageExchange<'a> {
    exchange(
        account,
        "api.anthropic.com",
        "/v1/messages",
        200,
        request,
        br#"{"usage":{"input_tokens":1000000,"output_tokens":1000000}}"#,
    )
}

/// RUM-T-9: the newest Claude models are priced at the published rates and
/// log nothing; a model no table has raises the unpriced counter and logs
/// exactly one `llm_proxy_model_unpriced` naming it, however often it is
/// seen; a hostile name is logged bounded; past the cap one `capped` event.
#[test]
fn test_usage_unpriced_model_is_logged_once() {
    let mut log = TestLog::new("test_usage_unpriced_model_is_logged_once");
    let captured = CapturedLog::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 28).expect("day");
    let counters = UsageCounters::default();

    // Known new models: input + output rate of the pricing page
    // (https://platform.claude.com/docs/en/about-claude/pricing, 2026-12-28).
    let known: [(&str, &[u8], f64); 4] = [
        ("account-K1", br#"{"model":"claude-opus-5-6"}"#, 4.0 + 20.0),
        (
            "account-K2",
            br#"{"model":"claude-sonnet-5-6"}"#,
            2.0 + 10.0,
        ),
        ("account-K3", br#"{"model":"claude-fable-5-2"}"#, 8.0 + 40.0),
        (
            "account-K4",
            br#"{"model":"claude-mythos-5-2"}"#,
            8.0 + 40.0,
        ),
    ];
    for (account, request, _) in known {
        counters.record_on(&anthropic_exchange(account, request), day);
    }
    // An unknown model, twice, on two accounts.
    let unknown = br#"{"model":"claude-unreleased-9-9"}"#;
    counters.record_on(&anthropic_exchange("account-U1", unknown), day);
    counters.record_on(&anthropic_exchange("account-U2", unknown), day);

    let text = render(&counters);
    log.line(&text);
    log.line(captured.text());
    for (account, _, usd) in known {
        let found = total(
            &text,
            DOLLARS,
            &[("account", account), ("source", "price_table")],
        );
        log.check(
            (found - usd).abs() < 1e-9 && total(&text, UNPRICED, &[("account", account)]) == 0.0,
            format!("{account}: priced at {usd}, found {found}, and not unpriced"),
        );
    }
    log.check(
        total(&text, UNPRICED, &[("model", OTHER_MODEL)]) == 2.0
            && total(&text, DOLLARS, &[("account", "account-U1")]) == 0.0,
        "the unknown model raises the unpriced counter twice and adds no dollar",
    );
    let named = captured.events("llm_proxy_model_unpriced");
    log.check(
        named.len() == 1,
        format!("exactly one warning for two unpriced exchanges: {named:?}"),
    );
    log.check(
        named.iter().all(|line| {
            line.contains(" WARN ")
                && line.contains("model=\"claude-unreleased-9-9\"")
                && line.contains("provider=\"anthropic\"")
                && !line.contains("account-U")
        }),
        "the warning names the model and provider and no account",
    );
    log.check(
        !captured.text().contains("claude-opus-5-6")
            && !captured.text().contains("claude-fable-5-2"),
        "a priced model logs nothing",
    );

    // A hostile name: a line break, a control character and 5,000 more
    // characters is logged once, on one line, bounded.
    let hostile_model = format!("evil\nFAKE event=\"x\"\u{7}{}", "y".repeat(5_000));
    let hostile = serde_json::json!({"model": hostile_model}).to_string();
    counters.record_on(&anthropic_exchange("account-U3", hostile.as_bytes()), day);
    let named = captured.events("llm_proxy_model_unpriced");
    let hostile_line = named.iter().find(|line| line.contains("evil")).cloned().unwrap_or_default();
    log.line(&hostile_line);
    log.check(
        named.len() == 2
            && hostile_line.contains("evil?FAKE")
            && hostile_line.contains("...")
            && hostile_line.len() < 600
            && !captured.text().lines().any(|line| line.starts_with("FAKE")),
        format!(
            "the hostile name is bounded to one short line: {} bytes",
            hostile_line.len()
        ),
    );

    // The cap: 40 more names log only up to 32 in all, then one cap event.
    for n in 0..40 {
        let request = format!(r#"{{"model":"claude-unknown-{n}"}}"#);
        counters.record_on(&anthropic_exchange("account-U4", request.as_bytes()), day);
    }
    let named = captured.events("llm_proxy_model_unpriced");
    let capped = captured.events("llm_proxy_unpriced_models_capped");
    log.check(
        named.len() == llm_api_proxy::remote::usage_metrics::MAX_UNPRICED_MODELS_LOGGED
            && capped.len() == 1
            && capped[0].contains("logged=32"),
        format!("{} names and {} cap events", named.len(), capped.len()),
    );
    log.check(
        total(&render(&counters), UNPRICED, &[("account", "account-U4")]) == 40.0,
        "every capped exchange is still counted",
    );
}

// ---------------------------------------------------------------------------
// Rate-limit headroom (RUM-T-4)
// ---------------------------------------------------------------------------

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

/// RUM-T-4: Anthropic's and OpenAI's API-key rate-limit headers set the
/// three gauges per resource, an RFC 3339 reset and a duration reset both as
/// Unix seconds; a subscription response sets none of them.
#[test]
fn test_usage_ratelimit_headroom_gauges() {
    let mut log = TestLog::new("test_usage_ratelimit_headroom_gauges");
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-23T12:00:00Z")
        .expect("now")
        .with_timezone(&chrono::Utc);
    let counters = UsageCounters::default();
    counters.observe_rate_limits(
        "claude",
        "account-A",
        &headers(&[
            ("anthropic-ratelimit-requests-limit", "4000"),
            ("anthropic-ratelimit-requests-remaining", "3999"),
            ("anthropic-ratelimit-requests-reset", "2026-11-23T12:00:07Z"),
            ("anthropic-ratelimit-input-tokens-limit", "2000000"),
            ("anthropic-ratelimit-input-tokens-remaining", "1990000"),
            (
                "anthropic-ratelimit-input-tokens-reset",
                "2026-11-23T12:00:01Z",
            ),
            ("anthropic-ratelimit-output-tokens-limit", "400000"),
            ("anthropic-ratelimit-output-tokens-remaining", "399000"),
            (
                "anthropic-ratelimit-output-tokens-reset",
                "2026-11-23T12:00:02Z",
            ),
            ("anthropic-ratelimit-tokens-limit", "2400000"),
            ("anthropic-ratelimit-tokens-remaining", "2389000"),
            ("anthropic-ratelimit-tokens-reset", "2026-11-23T12:00:01Z"),
        ]),
        now,
    );
    counters.observe_rate_limits(
        "codex",
        "account-B",
        &headers(&[
            ("x-ratelimit-limit-requests", "10000"),
            ("x-ratelimit-remaining-requests", "9998"),
            ("x-ratelimit-reset-requests", "6m0s"),
            ("x-ratelimit-limit-tokens", "30000000"),
            ("x-ratelimit-remaining-tokens", "29990000"),
            ("x-ratelimit-reset-tokens", "120ms"),
        ]),
        now,
    );
    // A subscription answer: the unified windows the account_window_* families
    // read (vacuity guard: these headers are present), and no API-key header.
    counters.observe_rate_limits(
        "claude",
        "account-C",
        &headers(&[
            ("anthropic-ratelimit-unified-5h-status", "allowed"),
            ("anthropic-ratelimit-unified-5h-utilization", "0.10"),
            ("anthropic-ratelimit-unified-5h-reset", "1795410000"),
            ("anthropic-ratelimit-unified-7d-status", "allowed"),
            ("anthropic-ratelimit-unified-7d-reset", "1795900000"),
        ]),
        now,
    );
    let text = render(&counters);
    log.line(&text);
    let gauge = |family: &str, account: &str, resource: &str| {
        total(
            &text,
            &format!("ah_llm_proxy_account_ratelimit_{family}"),
            &[("account", account), ("resource", resource)],
        )
    };
    let now_secs = now.timestamp() as f64;
    for (resource, limit, remaining, reset) in [
        ("requests", 4000.0, 3999.0, 7.0),
        ("input_tokens", 2_000_000.0, 1_990_000.0, 1.0),
        ("output_tokens", 400_000.0, 399_000.0, 2.0),
        ("tokens", 2_400_000.0, 2_389_000.0, 1.0),
    ] {
        log.check(
            gauge("limit", "account-A", resource) == limit
                && gauge("remaining", "account-A", resource) == remaining
                && gauge("reset_timestamp_seconds", "account-A", resource) == now_secs + reset,
            format!("Anthropic {resource}"),
        );
    }
    log.check(
        gauge("limit", "account-B", "requests") == 10_000.0
            && gauge("remaining", "account-B", "requests") == 9_998.0
            && gauge("reset_timestamp_seconds", "account-B", "requests") == now_secs + 360.0,
        "OpenAI requests, a 6m0s reset",
    );
    log.check(
        (gauge("reset_timestamp_seconds", "account-B", "tokens") - (now_secs + 0.12)).abs() < 1e-6,
        "OpenAI tokens, a 120ms reset",
    );
    log.check(
        !text.lines().any(|line| line.contains("account=\"account-C\"")),
        "the subscription response sets no rate-limit gauge",
    );
    // A later response carrying only the limit replaces the whole reading:
    // the three gauges never mix two responses.
    counters.observe_rate_limits(
        "codex",
        "account-B",
        &headers(&[("x-ratelimit-limit-requests", "12000")]),
        now,
    );
    let later = render(&counters);
    let requests_b = [("account", "account-B"), ("resource", "requests")];
    log.check(
        total(&later, "ah_llm_proxy_account_ratelimit_limit", &requests_b) == 12_000.0
            && samples(&later, "ah_llm_proxy_account_ratelimit_remaining").iter().all(
                |(labels, _)| {
                    !(labels["account"] == "account-B" && labels["resource"] == "requests")
                },
            ),
        "the latest response's reading replaces the older one",
    );
    for family in ["limit", "remaining", "reset_timestamp_seconds"] {
        log.check(
            text.contains(&format!(
                "# TYPE ah_llm_proxy_account_ratelimit_{family} gauge"
            )),
            format!("{family} is a gauge"),
        );
    }
}
// ---------------------------------------------------------------------------
// End to end (RUM-T-6, and RUM-T-5's account join)
// ---------------------------------------------------------------------------

/// A throwaway admin token (listed by digest in the hashes file).
const ADMIN_TOKEN: &str = "ahadm_test_admin_token_usage_metrics";

fn key_of(account: &str) -> String {
    format!("sk-ant-api03-fake-{account}-usage-key")
}

/// The provider's answer to each key: `401` while the key's count lasts,
/// else the body the test set for it.
type Script = Arc<Mutex<HashMap<String, (u32, Vec<u8>)>>>;

/// The API-key rate-limit headers every scripted `200` carries (Anthropic's
/// shape, <https://docs.anthropic.com/en/api/rate-limits#response-headers>).
const API_KEY_LIMITS: [(&str, &str); 3] = [
    ("anthropic-ratelimit-requests-limit", "50"),
    ("anthropic-ratelimit-requests-remaining", "49"),
    ("anthropic-ratelimit-requests-reset", "2026-11-23T12:00:30Z"),
];

fn scripted_provider_responder(script: Script) -> Responder {
    Arc::new(move |request: &ObservedRequest| {
        let key = request.header_values("x-api-key").concat();
        let mut script = script.lock().expect("script");
        match script.get_mut(&key) {
            Some((failures, _)) if *failures > 0 => {
                *failures -= 1;
                SimResponse {
                    status: 401,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: br#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#.to_vec(),
                }
            }
            Some((_, body)) => SimResponse {
                status: 200,
                headers: std::iter::once((
                    "content-type".to_string(),
                    "application/json".to_string(),
                ))
                .chain(
                    API_KEY_LIMITS
                        .iter()
                        .map(|(name, value)| (name.to_string(), value.to_string())),
                )
                .collect(),
                body: body.clone(),
            },
            None => SimResponse::ok(),
        }
    })
}

async fn scrape(proxy: &ProxyProcess, ca_pem: &str) -> String {
    let admin = bearer(ADMIN_TOKEN);
    let request = format!(
        "GET /.well-known/agent-harbor/metrics HTTP/1.1\r\nHost: proxy\r\nAuthorization: {admin}\r\nConnection: close\r\n\r\n"
    );
    let response = fetch(proxy.addr(), ca_pem, &request).await;
    assert_eq!(response.status, 200, "metrics: {}", response.body_text());
    response.body_text()
}

/// RUM-T-8, through the real binary: before any exchange the rare series
/// exist at 0 for every configured account and every allow-listed model of
/// its provider (and `other`); one unpriced exchange then reads as 1 on the
/// series that was 0.
#[tokio::test]
async fn test_usage_rare_counters_are_zero_born() {
    let mut log = TestLog::new("test_usage_rare_counters_are_zero_born");
    let work = tempfile::tempdir().expect("tempdir");
    let script: Script = Arc::default();
    let provider =
        ProviderSim::start_with(work.path(), scripted_provider_responder(script.clone())).await;
    let mut setup = ProxySetup::bare(work.path()).with_provider(&provider);
    for name in ["account-A", "account-B"] {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": key_of(name) }),
            )
            .await;
    }
    setup
        .add_account(
            ah_credentials::AgentSoftware::Codex,
            "account-C",
            serde_json::json!({ "OPENAI_API_KEY": "sk-test-usage-account-c" }),
        )
        .await;
    setup.set_default_account("claude", "account-A");
    let hashes = work.path().join("admin-token-hashes");
    std::fs::write(
        &hashes,
        format!(
            "# throwaway admin token\n{} ops\n",
            DeviceToken::new(ADMIN_TOKEN).sha256_hex()
        ),
    )
    .expect("write admin hashes");
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let proxy = setup.start(&mut log, "usage-zero-born").await;
    let ca_pem = setup.ca_pem();

    let first = scrape(&proxy, &ca_pem).await;
    let anthropic = allowed_models(UsageProvider::Anthropic);
    let openai = allowed_models(UsageProvider::OpenAi);
    // Vacuity guard: the expected set is the sum over the accounts of their
    // provider's allow-list plus other, and both providers have several ids.
    let expected = 2 * anthropic.len() + openai.len();
    log.check(
        anthropic.len() > 2 && openai.len() > 2,
        "both allow-lists are non-trivial",
    );
    for family in [UNPRICED, DOLLARS] {
        let zero = samples(&first, family);
        let with_source = |labels: &BTreeMap<String, String>| {
            family == UNPRICED
                || labels.get("source").map(String::as_str) == Some("provider_reported")
        };
        let rare: Vec<_> = zero.iter().filter(|(labels, _)| with_source(labels)).collect();
        log.check(
            rare.len() == expected && rare.iter().all(|(_, value)| *value == 0.0),
            format!("{family}: {} series at 0, expected {expected}", rare.len()),
        );
        for (account, agent, provider, models) in [
            ("account-A", "claude", "anthropic", &anthropic),
            ("account-B", "claude", "anthropic", &anthropic),
            ("account-C", "codex", "openai", &openai),
        ] {
            for model in models.iter() {
                log.check(
                    rare.iter().any(|(labels, _)| {
                        labels["account"] == account
                            && labels["agent"] == agent
                            && labels["provider"] == provider
                            && &labels["model"] == model
                    }),
                    format!("{family} has {account} {model} at 0"),
                );
            }
        }
    }
    log.check(
        samples(&first, DOLLARS)
            .iter()
            .all(|(labels, _)| labels["source"] == "provider_reported"),
        "the price_table series are not pre-created",
    );

    // One unpriced exchange on account-A: a model no table has.
    script.lock().expect("script").insert(
        key_of("account-A"),
        (
            0,
            br#"{"id":"msg_1","usage":{"input_tokens":5,"output_tokens":5}}"#.to_vec(),
        ),
    );
    let opened = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": "usage-zero", "agent": "claude" }),
    )
    .await;
    assert_eq!(opened.status, 201, "{}", opened.body_text());
    let session = basic(&capture_session_id(&opened), VALID_TOKEN);
    let answer = fetch(
        proxy.addr(),
        &ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            Some(&session),
            r#"{"model":"claude-not-in-any-table","messages":[{"role":"user","content":"hi"}]}"#,
        ),
    )
    .await;
    assert_eq!(answer.status, 200, "{}", answer.body_text());
    let unpriced_a = [
        ("agent", "claude"),
        ("provider", "anthropic"),
        ("account", "account-A"),
        ("model", OTHER_MODEL),
    ];
    let mut second = String::new();
    for _ in 0..50 {
        second = scrape(&proxy, &ca_pem).await;
        if total(&second, UNPRICED, &unpriced_a) >= 1.0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    log.check(
        total(&first, UNPRICED, &unpriced_a) == 0.0 && total(&second, UNPRICED, &unpriced_a) == 1.0,
        format!(
            "increase over the two scrapes is 1: {} -> {}",
            total(&first, UNPRICED, &unpriced_a),
            total(&second, UNPRICED, &unpriced_a)
        ),
    );
    log.check(
        total(&second, DOLLARS, &[("account", "account-A")]) == 0.0,
        "the unpriced exchange adds no dollar",
    );
    log.check(
        total(&second, UNPRICED, &[]) == 1.0,
        "the one unpriced exchange moved only the series that was 0",
    );
}

/// RUM-AREQ5: an account the proxy had not seeded (its agent speaks to
/// several providers, or it was added since the last scrape) gets the rare
/// series of every other model of its provider at 0 with its first exchange,
/// so the next unpriced exchange of another model is not lost to
/// `increase()`.
#[test]
fn test_usage_rare_series_of_a_new_account_are_zero_born() {
    let mut log = TestLog::new("test_usage_rare_series_of_a_new_account_are_zero_born");
    let counters = UsageCounters::default();
    counters.record(&exchange(
        "account-N",
        "api.anthropic.com",
        "/v1/messages",
        200,
        br#"{"model":"claude-not-in-any-table"}"#,
        br#"{"usage":{"input_tokens":5,"output_tokens":5}}"#,
    ));
    let text = render(&counters);
    let models = allowed_models(UsageProvider::Anthropic);
    // Vacuity guard: the provider has more models than the one counted.
    log.check(models.len() > 2, "several allow-listed models");
    for model in &models {
        let labels = [
            ("account", "account-N"),
            ("provider", "anthropic"),
            ("model", model.as_str()),
        ];
        let expected = if model == OTHER_MODEL { 1.0 } else { 0.0 };
        log.check(
            samples(&text, UNPRICED).iter().any(|(found, _)| {
                labels
                    .iter()
                    .all(|(name, value)| found.get(*name).map(String::as_str) == Some(*value))
            }) && total(&text, UNPRICED, &labels) == expected,
            format!("account-N {model} unpriced at {expected}"),
        );
        let reported = [
            labels[0],
            labels[1],
            labels[2],
            ("source", "provider_reported"),
        ];
        log.check(
            samples(&text, DOLLARS).iter().any(|(found, _)| {
                reported
                    .iter()
                    .all(|(name, value)| found.get(*name).map(String::as_str) == Some(*value))
            }),
            format!("account-N {model} provider_reported dollars exist"),
        );
    }
}

/// RUM-T-6 (and the account join of RUM-T-5), through the real binary: a
/// malformed body is relayed unchanged and counts absent; a well-formed one
/// is relayed unchanged and counts reported with its tokens; a `401` the
/// proxy detours is one absent exchange of the account it was sent on.
#[tokio::test]
async fn test_usage_counting_never_changes_the_relayed_response() {
    let mut log = TestLog::new("test_usage_counting_never_changes_the_relayed_response");
    let work = tempfile::tempdir().expect("tempdir");
    let script: Script = Arc::default();
    let provider =
        ProviderSim::start_with(work.path(), scripted_provider_responder(script.clone())).await;
    let mut setup = ProxySetup::bare(work.path()).with_provider(&provider);
    for name in ["account-A", "account-B"] {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": key_of(name) }),
            )
            .await;
    }
    setup.set_default_account("claude", "account-A");
    let hashes = work.path().join("admin-token-hashes");
    std::fs::write(
        &hashes,
        format!(
            "# throwaway admin token\n{} ops\n",
            DeviceToken::new(ADMIN_TOKEN).sha256_hex()
        ),
    )
    .expect("write admin hashes");
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let proxy = setup.start(&mut log, "usage-metrics-e2e").await;
    let ca_pem = setup.ca_pem();

    let malformed = b"{\"usage\": {\"input_tokens\": 12, ".to_vec();
    let usage = br#"{"id":"msg_1","usage":{"input_tokens":12,"cache_read_input_tokens":300,"output_tokens":7}}"#.to_vec();
    script
        .lock()
        .expect("script")
        .insert(key_of("account-A"), (0, malformed.clone()));

    let empty = scrape(&proxy, &ca_pem).await;
    for family in [TOKENS, REASONING, EXCHANGES, DOLLARS, UNPRICED] {
        log.check(
            empty.contains(&format!("# TYPE {family} counter")),
            format!("{family} described before any exchange"),
        );
    }

    let opened = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": "usage-e2e", "agent": "claude" }),
    )
    .await;
    assert_eq!(opened.status, 201, "{}", opened.body_text());
    let session = basic(&capture_session_id(&opened), VALID_TOKEN);
    let send = || async {
        fetch(
            proxy.addr(),
            &ca_pem,
            &post(
                &format!("/p/{PROVIDER_HOST}/v1/messages"),
                Some(&session),
                r#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]}"#,
            ),
        )
        .await
    };

    let answer = send().await;
    log.check(
        answer.status == 200 && answer.body == malformed,
        format!(
            "the malformed body is relayed byte for byte: {} {:?}",
            answer.status,
            answer.body_text()
        ),
    );
    script.lock().expect("script").insert(key_of("account-A"), (0, usage.clone()));
    let answer = send().await;
    log.check(
        answer.status == 200 && answer.body == usage,
        format!(
            "the usage body is relayed unchanged: {}",
            answer.body_text()
        ),
    );
    // One 401 on account-A: the proxy detours the request to account-B.
    script.lock().expect("script").insert(key_of("account-A"), (1, usage.clone()));
    script.lock().expect("script").insert(key_of("account-B"), (0, usage.clone()));
    let answer = send().await;
    log.check(
        answer.status == 200,
        format!("the detour answers 200: {}", answer.body_text()),
    );

    // The counters are updated after the relay: wait for them.
    let mut text = String::new();
    for _ in 0..50 {
        text = scrape(&proxy, &ca_pem).await;
        if total(&text, EXCHANGES, &[]) >= 4.0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    log.line(&text);
    let a = [
        ("account", "account-A"),
        ("agent", "claude"),
        ("provider", "anthropic"),
        ("model", "claude-sonnet-4-5"),
    ];
    let with = |extra: (&'static str, &'static str), base: &[(&'static str, &'static str)]| {
        let mut all = base.to_vec();
        all.push(extra);
        all
    };
    log.check(
        total(&text, EXCHANGES, &with(("usage", "absent"), &a)) == 2.0,
        format!(
            "account-A: the malformed body and the detoured 401 are absent: {:?}",
            samples(&text, EXCHANGES)
        ),
    );
    log.check(
        total(&text, EXCHANGES, &with(("usage", "reported"), &a)) == 1.0,
        "account-A: the well-formed body is reported",
    );
    log.check(
        total(
            &text,
            EXCHANGES,
            &[("account", "account-B"), ("usage", "reported")],
        ) == 1.0,
        "account-B: the detoured attempt is reported under the account it was sent on",
    );
    log.check(
        total(&text, TOKENS, &with(("type", "cache_read"), &a)) == 300.0
            && total(
                &text,
                TOKENS,
                &[("account", "account-B"), ("type", "output")],
            ) == 7.0,
        "the reported tokens are counted on each account",
    );
    // RUM-AREQ4, through the replay loop's response hook: the API-key
    // headers of account-A's answers set its gauges; the 401 carried none.
    let requests_a = [
        ("account", "account-A"),
        ("agent", "claude"),
        ("resource", "requests"),
    ];
    log.check(
        total(&text, "ah_llm_proxy_account_ratelimit_limit", &requests_a) == 50.0
            && total(
                &text,
                "ah_llm_proxy_account_ratelimit_remaining",
                &requests_a,
            ) == 49.0
            && total(
                &text,
                "ah_llm_proxy_account_ratelimit_reset_timestamp_seconds",
                &requests_a,
            ) == 1_795_435_230.0,
        format!(
            "account-A's rate-limit gauges: {:?}",
            samples(&text, "ah_llm_proxy_account_ratelimit_limit")
        ),
    );
    // RUM-T-5: every account value on the usage series is one the account_*
    // series carry, byte-equal (the cap gauge has one series per account).
    let known: Vec<String> = samples(&text, "ah_llm_proxy_account_max_concurrent_sessions")
        .into_iter()
        .filter(|(labels, _)| labels["agent"] == "claude")
        .map(|(labels, _)| labels["account"].clone())
        .collect();
    log.check(
        known.len() == 2,
        format!("the cap gauge lists both accounts: {known:?}"),
    );
    for family in [TOKENS, EXCHANGES] {
        for (labels, _) in samples(&text, family) {
            log.check(
                known.contains(&labels["account"]),
                format!(
                    "{family} account {} is an account_healthy account {known:?}",
                    labels["account"]
                ),
            );
        }
    }
}

/// A refusal of the organization's OAuth, the answer that makes the proxy
/// mark the account and switch the session (decision Q95).
fn organization_refusal_body() -> Vec<u8> {
    serde_json::json!({"type": "error", "error": {"type": "permission_error",
        "message": "OAuth authentication is currently not allowed for this organization."}})
    .to_string()
    .into_bytes()
}

/// A proxy over `responder` with Claude accounts `account-A` (the default)
/// and `account-B`, and the admin token for its `/metrics`.
async fn two_account_proxy(
    log: &mut TestLog,
    work: &std::path::Path,
    responder: Responder,
    name: &str,
) -> (ProxyProcess, String, ProviderSim, ProxySetup) {
    let provider = ProviderSim::start_with(work, responder).await;
    let mut setup = ProxySetup::bare(work).with_provider(&provider);
    for name in ["account-A", "account-B"] {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": key_of(name) }),
            )
            .await;
    }
    setup.set_default_account("claude", "account-A");
    let hashes = work.join("admin-token-hashes");
    std::fs::write(
        &hashes,
        format!(
            "# throwaway admin token\n{} ops\n",
            DeviceToken::new(ADMIN_TOKEN).sha256_hex()
        ),
    )
    .expect("write admin hashes");
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let proxy = setup.start(log, name).await;
    let ca_pem = setup.ca_pem();
    (proxy, ca_pem, provider, setup)
}

/// Open a capture session and send one request to `path`; the session's
/// proxy authorization.
async fn send_one(
    proxy: &ProxyProcess,
    ca_pem: &str,
    session_id: &str,
    path: &str,
) -> HttpResponse {
    let opened = open_capture_session(
        proxy.addr(),
        ca_pem,
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": session_id, "agent": "claude" }),
    )
    .await;
    assert_eq!(opened.status, 201, "{}", opened.body_text());
    let session = basic(&capture_session_id(&opened), VALID_TOKEN);
    fetch(
        proxy.addr(),
        ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}{path}"),
            Some(&session),
            r#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]}"#,
        ),
    )
    .await
}

/// RUM-AREQ2 ("each under its own account"), through the real binary: an
/// organization refusal switches the session to account-B, which answers;
/// the refused attempt was sent on account-A and is account-A's absent
/// exchange, though the session's account changed before it was counted.
#[tokio::test]
async fn test_usage_switch_counts_the_fault_on_the_account_it_was_sent_on() {
    let mut log = TestLog::new("test_usage_switch_counts_the_fault_on_the_account_it_was_sent_on");
    let work = tempfile::tempdir().expect("tempdir");
    let refused = key_of("account-A");
    let usage = br#"{"id":"msg_1","usage":{"input_tokens":12,"output_tokens":7}}"#.to_vec();
    let responder: Responder = Arc::new(move |request: &ObservedRequest| {
        if request.header_values("x-api-key").concat() == refused {
            SimResponse {
                status: 403,
                headers: vec![("content-type".into(), "application/json".into())],
                body: organization_refusal_body(),
            }
        } else {
            SimResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: usage.clone(),
            }
        }
    });
    let (proxy, ca_pem, _provider, _setup) =
        two_account_proxy(&mut log, work.path(), responder, "usage-switch").await;
    let answer = send_one(&proxy, &ca_pem, "usage-switch", "/v1/messages").await;
    log.line(format!("answer: {} {}", answer.status, answer.body_text()));
    let mut text = String::new();
    for _ in 0..50 {
        text = scrape(&proxy, &ca_pem).await;
        if total(&text, EXCHANGES, &[]) >= 2.0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let all = samples(&text, EXCHANGES);
    // Vacuity guard: the session did switch (account-B served the request).
    log.check(
        answer.status == 200
            && total(
                &text,
                EXCHANGES,
                &[("account", "account-B"), ("usage", "reported")],
            ) == 1.0,
        format!("the switched request is account-B's: {all:?}"),
    );
    log.check(
        total(
            &text,
            EXCHANGES,
            &[("account", "account-A"), ("usage", "absent")],
        ) == 1.0
            && total(
                &text,
                EXCHANGES,
                &[("account", "account-B"), ("usage", "absent")],
            ) == 0.0,
        format!("the refused attempt is account-A's: {all:?}"),
    );
}

/// A request that is not inference (`count_tokens`) is no exchange of the
/// usage families: its answer is not counted, so its replayed fault is not
/// either, or the coverage share would fall for no lost usage.
#[tokio::test]
async fn test_usage_non_inference_faults_are_not_exchanges() {
    let mut log = TestLog::new("test_usage_non_inference_faults_are_not_exchanges");
    let work = tempfile::tempdir().expect("tempdir");
    let script: Script = Arc::default();
    script
        .lock()
        .expect("script")
        .insert(key_of("account-A"), (1, br#"{"input_tokens":12}"#.to_vec()));
    script
        .lock()
        .expect("script")
        .insert(key_of("account-B"), (0, br#"{"input_tokens":12}"#.to_vec()));
    let (proxy, ca_pem, mut provider, _setup) = two_account_proxy(
        &mut log,
        work.path(),
        scripted_provider_responder(script.clone()),
        "usage-count-tokens",
    )
    .await;
    let answer = send_one(&proxy, &ca_pem, "usage-count", "/v1/messages/count_tokens").await;
    log.line(format!("answer: {} {}", answer.status, answer.body_text()));
    // Vacuity guard: the 401 was replayed (both accounts were asked).
    let asked: Vec<String> = provider
        .drain()
        .iter()
        .map(|request| request.header_values("x-api-key").concat())
        .collect();
    log.check(
        asked.len() == 2,
        format!("the count_tokens 401 was detoured: {asked:?}"),
    );
    let text = scrape(&proxy, &ca_pem).await;
    let all = samples(&text, EXCHANGES);
    log.check(
        all.is_empty(),
        format!("no exchange for count_tokens: {all:?}"),
    );
}
