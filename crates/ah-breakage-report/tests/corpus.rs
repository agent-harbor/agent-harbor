// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The two corpus tests that pin the detector thresholds
//! (`specs/Breakage-Ingestion-API.md` § Disguised data detectors), milestone
//! BI1:
//!
//! - every field path the current account limits parsers can produce passes;
//! - at least 99.9 % of 10,000 random tokens placed as path segments are
//!   refused.
//!
//! Either failing is a reason to adjust a threshold, recorded in the spec
//! with the measurement this test writes to its log.
//!
//! # Mocks
//!
//! None. The tests call the real validator and detectors; the tokens come
//! from a seeded generator, so the measurement is reproducible.

mod common;

use ah_breakage_report::detectors::scan_path;
use ah_breakage_report::field_path::{check_grammar, is_identifier};
use common::{
    BASE16, BASE32, BASE62, BASE64URL, SplitMix64, TestLog, example_value, validate_value,
};
use serde_json::json;

/// The members the usage-body parsers expect, per surface, as the builder
/// names them (spec § Field paths, rule 3: only expected members; dynamic
/// positions as `*`). Read from `crates/ah-account-limits/src/bodies.rs`:
/// `parse_anthropic_oauth_usage`, `parse_chatgpt_wham_usage` (with
/// `chatgpt_rate_limit` for each `RateLimitStatusDetails`) and
/// `parse_gemini_retrieve_user_quota`; `parse_copilot_internal_user` and
/// `parse_openrouter_key` (milestone AL14).
const BODY_PATHS: &[(&str, &[&str])] = &[
    (
        "anthropic.oauth_usage",
        &[
            "five_hour",
            "five_hour.resets_at",
            "five_hour.utilization",
            "seven_day",
            "seven_day.resets_at",
            "seven_day.utilization",
            "seven_day_opus",
            "seven_day_opus.resets_at",
            "seven_day_opus.utilization",
            "seven_day_sonnet",
            "seven_day_sonnet.resets_at",
            "seven_day_sonnet.utilization",
            // The other `seven_day_<x>` windows, a dynamic position.
            "*",
            "*.resets_at",
            "*.utilization",
            "limits",
            "limits[]",
            "limits[].kind",
            "limits[].percent",
            "limits[].resets_at",
            "limits[].scope",
            "limits[].scope.model",
            "limits[].scope.model.display_name",
            "extra_usage",
            "extra_usage.currency",
            "extra_usage.is_enabled",
            "extra_usage.monthly_limit",
            "extra_usage.used_credits",
            "extra_usage.utilization",
        ],
    ),
    (
        "openai_chatgpt.wham_usage",
        &[
            "plan_type",
            "rate_limit",
            "rate_limit.primary_window",
            "rate_limit.primary_window.limit_window_seconds",
            "rate_limit.primary_window.reset_after_seconds",
            "rate_limit.primary_window.reset_at",
            "rate_limit.primary_window.used_percent",
            "rate_limit.secondary_window",
            "rate_limit.secondary_window.limit_window_seconds",
            "rate_limit.secondary_window.reset_after_seconds",
            "rate_limit.secondary_window.reset_at",
            "rate_limit.secondary_window.used_percent",
            "additional_rate_limits",
            "additional_rate_limits[]",
            "additional_rate_limits[].limit_name",
            "additional_rate_limits[].metered_feature",
            "additional_rate_limits[].rate_limit",
            "additional_rate_limits[].rate_limit.primary_window",
            "additional_rate_limits[].rate_limit.primary_window.limit_window_seconds",
            "additional_rate_limits[].rate_limit.primary_window.reset_after_seconds",
            "additional_rate_limits[].rate_limit.primary_window.reset_at",
            "additional_rate_limits[].rate_limit.primary_window.used_percent",
            "additional_rate_limits[].rate_limit.secondary_window",
            "additional_rate_limits[].rate_limit.secondary_window.limit_window_seconds",
            "additional_rate_limits[].rate_limit.secondary_window.reset_after_seconds",
            "additional_rate_limits[].rate_limit.secondary_window.reset_at",
            "additional_rate_limits[].rate_limit.secondary_window.used_percent",
            "credits",
            "credits.balance",
            "credits.has_credits",
            "credits.unlimited",
        ],
    ),
    (
        "google_code_assist.retrieve_user_quota",
        &[
            "buckets",
            "buckets[]",
            "buckets[].modelId",
            "buckets[].remainingAmount",
            "buckets[].remainingFraction",
            "buckets[].resetTime",
            "buckets[].tokenType",
        ],
    ),
    // Milestone AL14.
    (
        "github_copilot.copilot_internal_user",
        &[
            "quota_reset_date",
            "quota_snapshots",
            "quota_snapshots.chat",
            "quota_snapshots.chat.entitlement",
            "quota_snapshots.chat.percent_remaining",
            "quota_snapshots.chat.remaining",
            "quota_snapshots.chat.unlimited",
            "quota_snapshots.completions",
            "quota_snapshots.completions.entitlement",
            "quota_snapshots.completions.percent_remaining",
            "quota_snapshots.completions.remaining",
            "quota_snapshots.completions.unlimited",
            "quota_snapshots.premium_interactions",
            "quota_snapshots.premium_interactions.entitlement",
            "quota_snapshots.premium_interactions.percent_remaining",
            "quota_snapshots.premium_interactions.remaining",
            "quota_snapshots.premium_interactions.unlimited",
        ],
    ),
    (
        "openrouter.key",
        &[
            "data",
            "data.limit",
            "data.limit_remaining",
            "data.limit_reset",
            "data.usage",
            "data.usage_daily",
            "data.usage_weekly",
            "data.usage_monthly",
            "data.free_model_daily_requests",
            "data.free_model_daily_requests.limit",
            "data.free_model_daily_requests.remaining",
            "data.free_model_daily_requests.used",
        ],
    ),
    // Milestone AL20: `parse_deepseek_balance`, `parse_moonshot_balance` and
    // `parse_zai_quota_limit`.
    (
        "deepseek.balance",
        &[
            "is_available",
            "balance_infos",
            "balance_infos[]",
            "balance_infos[].currency",
            "balance_infos[].total_balance",
            "balance_infos[].granted_balance",
            "balance_infos[].topped_up_balance",
        ],
    ),
    (
        "moonshot.balance",
        &[
            "code",
            "status",
            "data",
            "data.available_balance",
            "data.voucher_balance",
            "data.cash_balance",
        ],
    ),
    (
        "zai.quota_limit",
        &[
            "success",
            "code",
            "data",
            "data.limits",
            "data.limits[]",
            "data.limits[].type",
            "data.limits[].unit",
            "data.limits[].number",
            "data.limits[].percentage",
            "data.limits[].usage",
            "data.limits[].currentValue",
            "data.limits[].remaining",
            "data.limits[].nextResetTime",
            "data.limits[].usageDetails",
        ],
    ),
    // Milestone AL29: `parse_minimax_remains`.
    (
        "minimax.remains",
        &[
            "base_resp",
            "base_resp.status_code",
            "model_remains",
            "model_remains[]",
            "model_remains[].current_interval_total_count",
            "model_remains[].current_interval_usage_count",
            "model_remains[].model_name",
            "model_remains[].start_time",
            "model_remains[].end_time",
            "model_remains[].remains_time",
        ],
    ),
];

/// Every header name of the header table in
/// `crates/ah-account-limits/src/headers.rs` (`parse_limit_headers`), with
/// the Codex limit id at its default (`codex`): the Anthropic unified family
/// for the windows `5h`, `7d`, `7d_oi` and `overage` and its aggregate
/// headers, the Anthropic API-key family, the OpenAI-compatible family and
/// the Codex families.
fn header_names() -> Vec<String> {
    let mut names = Vec::new();
    for window in ["5h", "7d", "7d_oi", "overage"] {
        for suffix in ["utilization", "reset", "status", "surpassed-threshold"] {
            names.push(format!("anthropic-ratelimit-unified-{window}-{suffix}"));
        }
    }
    for aggregate in ["status", "reset", "representative-claim"] {
        names.push(format!("anthropic-ratelimit-unified-{aggregate}"));
    }
    for counter in ["input-tokens", "output-tokens", "requests", "tokens"] {
        for part in ["limit", "remaining", "reset"] {
            names.push(format!("anthropic-ratelimit-{counter}-{part}"));
        }
    }
    for part in ["limit", "remaining", "reset"] {
        for counter in ["requests", "tokens"] {
            names.push(format!("x-ratelimit-{part}-{counter}"));
        }
    }
    names.push("x-codex-limit-name".into());
    for slot in ["primary", "secondary"] {
        for part in [
            "used-percent",
            "window-minutes",
            "reset-at",
            "reset-after-seconds",
        ] {
            names.push(format!("x-codex-{slot}-{part}"));
        }
    }
    for part in ["has-credits", "unlimited", "balance"] {
        names.push(format!("x-codex-credits-{part}"));
    }
    names
}

#[test]
fn test_bi1_detectors_accept_every_known_parser_path() {
    let mut log = TestLog::create("test_bi1_detectors_accept_every_known_parser_path");
    let mut checked = 0;

    // Body paths: the whole report validates, on both collection paths the
    // surface is registered for.
    for (surface, paths) in BODY_PATHS {
        let provider = match *surface {
            "anthropic.oauth_usage" => "anthropic",
            "openai_chatgpt.wham_usage" => "openai-chatgpt",
            "github_copilot.copilot_internal_user" => "github-copilot",
            "openrouter.key" => "openrouter",
            "deepseek.balance" => "deepseek",
            "moonshot.balance" => "moonshot",
            "zai.quota_limit" => "zai",
            "minimax.remains" => "minimax",
            _ => "google-code-assist",
        };
        for collection_path in ["proxy_body", "provider_api"] {
            for path in *paths {
                let mut value = example_value();
                value["provider"] = json!(provider);
                value["surface"] = json!(surface);
                value["collection_path"] = json!(collection_path);
                value["changed_fields"] =
                    json!([{ "path": path, "expected": "number", "observed": "missing" }]);
                let result = validate_value(&value);
                log.line(format!("{surface} {collection_path} {path}: {result:?}"));
                assert!(
                    result.is_ok(),
                    "{surface} {collection_path} {path} refused: {:?}; see {}",
                    result.err(),
                    log.location()
                );
                checked += 1;
            }
        }
    }

    // Header names: no header surface is registered yet (they arrive with
    // their collectors, server first), so check what a `proxy_header` report
    // would be checked against: the grammar, the single lower-case name rule
    // and every detector.
    let headers = header_names();
    assert_eq!(headers.len(), 16 + 3 + 12 + 6 + 1 + 8 + 3);
    for name in &headers {
        let grammar = check_grammar(name);
        let single = is_identifier(name) && !name.bytes().any(|b| b.is_ascii_uppercase());
        let detector = scan_path(name);
        log.line(format!(
            "header {name}: grammar={grammar:?} single={single} detector={detector:?}"
        ));
        assert!(
            grammar.is_ok() && single && detector.is_none(),
            "header {name} refused; see {}",
            log.location()
        );
        checked += 1;
    }
    log.line(format!("checked {checked} paths"));
}

#[test]
fn test_bi1_detectors_refuse_random_token_corpus() {
    let mut log = TestLog::create("test_bi1_detectors_refuse_random_token_corpus");
    const TOKENS: usize = 10_000;
    let alphabets: [(&str, &[u8]); 4] = [
        ("base16", BASE16),
        ("base32", BASE32),
        ("base62", BASE62),
        ("base64url", BASE64URL),
    ];
    let mut rng = SplitMix64::new(0xb1c0_ffee);
    let mut refused = 0usize;
    let mut grammar_valid = 0usize;
    let mut refused_by_detectors = 0usize;
    let mut passed_by_alphabet = [0usize; 4];
    for index in 0..TOKENS {
        let (_, alphabet) = alphabets[index % alphabets.len()];
        let len = rng.in_range(8, 64);
        let token = rng.token(alphabet, len);
        if check_grammar(&token).is_ok() {
            grammar_valid += 1;
        }
        match validate_value(&common::example_with_path(&token)) {
            Err(_) => {
                refused += 1;
                if check_grammar(&token).is_ok() {
                    refused_by_detectors += 1;
                }
            }
            Ok(_) => {
                passed_by_alphabet[index % alphabets.len()] += 1;
                // A token that passed is random filler, not a secret; logging
                // it lets a threshold change be judged against it.
                log.line(format!("passed: {token}"));
            }
        }
    }
    let rate = refused as f64 / TOKENS as f64;
    let detector_rate = refused_by_detectors as f64 / grammar_valid.max(1) as f64;
    log.line(format!(
        "refused {refused}/{TOKENS} = {:.2} %; grammar-valid tokens {grammar_valid}, refused by the detectors {refused_by_detectors} = {:.2} %",
        rate * 100.0,
        detector_rate * 100.0
    ));
    for ((name, _), passed) in alphabets.iter().zip(passed_by_alphabet) {
        log.line(format!("{name}: {passed} passed"));
    }
    assert!(
        rate >= 0.999,
        "only {:.2} % of the random-token corpus was refused; see {}",
        rate * 100.0,
        log.location()
    );
    // The grammar alone refuses many tokens (a leading digit or `-`); the
    // detectors must hold the same bar on the tokens that fit it.
    assert!(
        detector_rate >= 0.999,
        "the detectors refused only {:.2} % of the grammar-valid tokens; see {}",
        detector_rate * 100.0,
        log.location()
    );
}
