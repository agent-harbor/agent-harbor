// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the reduced provider usage object (LRC-AREQ1, "Records
//! within the hub's bounds"). No mocks: usage objects as the providers report
//! them, padded with members they do not document, priced by the real readers.

use super::*;
use crate::test_log::TestLog;
use crate::{PricingModifiers, normalize_usage, reported_cost_usd, usage::UsageDialect};
use ah_domain_types::{TokenUsage, TokenUsageSource};
use serde_json::json;

/// The hub's bound for the object
/// (`ah_rest_api_contract::LLM_USAGE_RAW_USAGE_BYTES_MAX`, which this crate
/// does not see).
const BUDGET: usize = 16 * 1024;

/// A nesting limit no object here reaches, but for the tests of the limit.
const DEPTH: usize = 16;

/// What pricing reads from the object of one request.
fn price_inputs(raw: &[u8]) -> (PricingModifiers, Option<f64>) {
    let usage = TokenUsage {
        raw_provider_usage_json: Some(String::from_utf8(raw.to_vec()).expect("UTF-8")),
        ..TokenUsage::default()
    };
    (
        PricingModifiers::from_usage(&usage),
        reported_cost_usd(&usage),
    )
}

/// One provider's object with at least one priced member whose value is not
/// the default of its reader.
fn providers() -> Vec<(&'static str, UsageDialect, Value)> {
    vec![
        (
            "anthropic",
            UsageDialect::AnthropicMessages,
            json!({"input_tokens": 11, "cache_read_input_tokens": 70, "output_tokens": 9,
                   "service_tier": "standard", "inference_geo": "us", "speed": "fast"}),
        ),
        (
            "openai",
            UsageDialect::OpenAiResponses,
            json!({"input_tokens": 90, "input_tokens_details": {"cached_tokens": 64},
                   "output_tokens": 12, "total_tokens": 102, "speed": "fast"}),
        ),
        (
            "gemini",
            UsageDialect::GeminiGenerateContent,
            json!({"promptTokenCount": 40, "candidatesTokenCount": 8, "totalTokenCount": 48,
                   "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 40}],
                   "cost": 0.0125}),
        ),
        (
            "openrouter",
            UsageDialect::OpenAiChatCompletions,
            json!({"prompt_tokens": 30, "completion_tokens": 5, "total_tokens": 35,
                   "cost": 0.95, "cost_details": {"upstream_inference_cost": 0.9}}),
        ),
    ]
}

/// `usage` over the budget, in the ways a provider could get it there. An
/// envelope is a document that contains the object.
fn padded(usage: &Value) -> Vec<(&'static str, Value)> {
    let with = |extra: Vec<(String, Value)>| {
        let mut object = usage.as_object().expect("object").clone();
        object.extend(extra);
        Value::Object(object)
    };
    let one_large = with(vec![("zz_trace".into(), json!("t".repeat(20_000)))]);
    // Names that sort before and after the priced members, so an order by
    // name would not keep them by accident.
    let many_small = with(
        (0..1_500)
            .map(|i| {
                let side = if i % 2 == 0 { "a" } else { "z" };
                (format!("{side}{i:05}"), json!(i))
            })
            .collect(),
    );
    vec![
        ("one large member", one_large.clone()),
        ("many small members", many_small.clone()),
        (
            "a usage envelope",
            json!({"usage": one_large, "id": "msg_1"}),
        ),
        (
            "a response envelope",
            json!({"type": "response.completed",
                   "response": {"usage": many_small, "output": "o".repeat(500)}}),
        ),
        (
            "an envelope whose other members are the large ones",
            json!({"response": {"usage": usage, "output": "o".repeat(20_000)}}),
        ),
    ]
}

/// A reduced object is within the budget and prices as the whole one.
#[test]
fn a_reduced_object_prices_as_the_whole_one() {
    let mut log = TestLog::new("a_reduced_object_prices_as_the_whole_one");
    let default = (PricingModifiers::default(), None);
    for (provider, dialect, usage) in providers() {
        for (how, whole) in padded(&usage) {
            let raw = serde_json::to_vec(&whole).expect("JSON");
            let reduced = reduce_raw_usage(&raw, BUDGET, DEPTH, 0);
            log.line(format!(
                "{provider}, {how}: {} to {} bytes, {:?}",
                raw.len(),
                reduced.len(),
                raw_usage_reduction(&reduced)
            ));
            assert!(raw.len() > BUDGET, "{provider}, {how}: over the budget");
            assert_ne!(price_inputs(&raw), default, "{provider}, {how}: priced");
            assert!(reduced.len() <= BUDGET, "{provider}, {how}");
            assert_eq!(
                price_inputs(&reduced),
                price_inputs(&raw),
                "{provider}, {how}"
            );
            // The provider's own small members are kept too, so the counts
            // can still be read from the object.
            if how == "one large member" {
                let counts = |raw: &[u8]| {
                    let value = serde_json::from_slice(raw).expect("JSON");
                    let mut usage =
                        normalize_usage(dialect, &value, TokenUsageSource::ProxyResponse);
                    usage.raw_provider_usage_json = None;
                    usage
                };
                assert_eq!(counts(&reduced), counts(&raw), "{provider}");
            }
        }
    }
}

/// The marker says how large the object was and what is really missing, and a
/// whole object has none.
#[test]
fn a_reader_tells_a_reduced_object_from_a_whole_one() {
    let mut log = TestLog::new("a_reader_tells_a_reduced_object_from_a_whole_one");
    for (provider, _, usage) in providers() {
        assert_eq!(
            raw_usage_reduction(&serde_json::to_vec(&usage).expect("JSON")),
            None,
            "{provider}"
        );
    }
    assert_eq!(raw_usage_reduction(b"not JSON"), None);
    assert_eq!(raw_usage_reduction(b"[1,2]"), None);

    let long_name = format!("{}é", "n".repeat(OMITTED_NAME_BYTES_MAX - 1));
    let mut whole = json!({"input_tokens": 3, "speed": "fast"});
    let members = whole.as_object_mut().expect("object");
    for i in 0..10usize {
        members.insert(format!("large_{i}"), json!("x".repeat(3_000 + i)));
    }
    members.insert(long_name.clone(), json!("y".repeat(9_000)));
    let raw = serde_json::to_vec(&whole).expect("JSON");
    let reduced = reduce_raw_usage(&raw, BUDGET, DEPTH, 0);
    let says = raw_usage_reduction(&reduced).expect("reduced");
    log.line(format!("{says:?}"));

    let kept: Map<String, Value> = serde_json::from_slice(&reduced).expect("object");
    let absent = whole
        .as_object()
        .expect("object")
        .keys()
        .filter(|name| !kept.contains_key(*name))
        .collect::<Vec<_>>();
    assert_eq!(says.original_bytes, raw.len() as u64);
    assert_eq!(says.omitted_count, absent.len() as u64);
    assert!(says.omitted_count > 1 && kept.len() > 3, "some of each");
    assert_eq!(says.omitted_modality_details, 0);
    // The largest first, cut at a character boundary; every name is absent.
    assert_eq!(says.omitted[0], "n".repeat(OMITTED_NAME_BYTES_MAX - 1));
    assert_eq!(says.omitted[1], "large_9");
    for name in &says.omitted[1..] {
        assert!(absent.contains(&name), "{name} is absent");
    }
    // What is kept is kept whole.
    for (name, value) in kept.iter().filter(|(name, _)| *name != REDUCED_MEMBER) {
        assert_eq!(Some(value), whole.get(name), "{name}");
    }

    // At most eight names; a member beside the usage object is named with
    // its parent.
    let around = json!({"response": {"usage": whole, "output": "o".repeat(30_000)}});
    let reduced = reduce_raw_usage(&serde_json::to_vec(&around).expect("JSON"), 1_000, DEPTH, 0);
    let says = raw_usage_reduction(&reduced).expect("reduced");
    assert_eq!(says.omitted.len(), OMITTED_NAMES_MAX);
    assert_eq!(says.omitted[0], "response.output");
    assert_eq!(says.omitted_count, 12);
}

/// Whatever the provider sent, the result is a marked object within the hub's
/// bound, and with no budget at all it keeps the priced members and little
/// else.
#[test]
fn a_reduction_always_fits() {
    let worst_names = (0..40)
        .map(|i| {
            (
                format!("{i:02}{}", "\u{1}".repeat(400)),
                json!("v".repeat(900)),
            )
        })
        .collect::<Map<_, _>>();
    let mut worst = worst_names;
    for member in PricedMember::ALL {
        // At the most a priced value takes: two quotes and the text.
        worst.insert(
            member.name().into(),
            json!("p".repeat(PRICED_VALUE_BYTES_MAX - 2)),
        );
    }
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("not JSON", vec![0xff; 20_000]),
        ("a number", b"17".to_vec()),
        (
            "an array",
            serde_json::to_vec(&vec![1; 20_000]).expect("JSON"),
        ),
        ("the worst names", serde_json::to_vec(&worst).expect("JSON")),
        (
            "a priced member that is no price",
            serde_json::to_vec(&json!({"speed": "s".repeat(20_000), "cost": 0.5})).expect("JSON"),
        ),
    ];
    for (what, raw) in cases {
        for budget in [0, 5_000, BUDGET] {
            let reduced = reduce_raw_usage(&raw, budget, DEPTH, 3);
            let says = raw_usage_reduction(&reduced).expect(what);
            assert_eq!(says.original_bytes, raw.len() as u64, "{what}");
            assert_eq!(says.omitted_modality_details, 3, "{what}");
            assert!(reduced.len() <= budget.max(8 * 1024), "{what}, {budget}");
        }
    }
    let kept: Value =
        serde_json::from_slice(&reduce_raw_usage(br#"{"speed":"fast","a":1}"#, 0, DEPTH, 0))
            .expect("JSON");
    assert_eq!(kept["speed"], "fast");
    assert!(kept.get("a").is_none());

    // The readers trim a text: one that is long only by the whitespace around
    // it is still a price input.
    let raw =
        serde_json::to_vec(&json!({"speed": format!("fast{}", " ".repeat(20_000))})).expect("JSON");
    assert!(price_inputs(&raw).0.fast);
    assert_eq!(
        price_inputs(&reduce_raw_usage(&raw, BUDGET, DEPTH, 0)),
        price_inputs(&raw)
    );
}

/// A usage object with a member that is itself a usage object is not read as
/// a document around it once it is reduced.
#[test]
fn a_reduced_object_is_not_read_as_an_envelope() {
    let whole = json!({"usage": {
        "speed": "fast", "input_tokens": 2, "pad": "p".repeat(20_000),
        "message": {"usage": {"speed": "standard"}},
    }});
    let raw = serde_json::to_vec(&whole).expect("JSON");
    assert!(price_inputs(&raw).0.fast);
    let reduced = reduce_raw_usage(&raw, BUDGET, DEPTH, 0);
    assert!(price_inputs(&reduced).0.fast);
    let kept: Value = serde_json::from_slice(&reduced).expect("JSON");
    assert_eq!(kept["input_tokens"], 2);
}

/// A small member that nests the object past the limit is left out, counted
/// and named, bare and in an envelope; one at the limit is kept.
#[test]
fn a_member_nested_too_deeply_is_left_out_and_named() {
    let nested = |levels: usize| (0..levels).fold(json!(1), |inner, _| json!([inner]));
    assert_eq!(nesting_depth(&json!("text")), 0);
    assert_eq!(nesting_depth(&json!({"a": [], "b": 1})), 2);
    let usage = json!({
        "input_tokens": 2, "speed": "fast", "at": nested(DEPTH - 1), "past": nested(DEPTH),
        // A priced member the readers take nothing from.
        "cost": nested(DEPTH),
    });
    assert_eq!(nesting_depth(&usage), DEPTH + 1);
    for whole in [
        usage.clone(),
        json!({"usage": usage}),
        json!({"response": {"usage": usage}}),
    ] {
        let raw = whole.to_string().into_bytes();
        assert!(raw.len() < BUDGET, "the size is no reason");
        let reduced = reduce_raw_usage(&raw, BUDGET, DEPTH, 0);
        assert_eq!(price_inputs(&reduced), price_inputs(&raw));
        let says = raw_usage_reduction(&reduced).expect("reduced");
        assert_eq!((says.omitted_count, says.omitted.len()), (2, 2));
        let kept: Value = serde_json::from_slice(&reduced).expect("JSON");
        assert_eq!(nesting_depth(&kept), DEPTH);
        assert_eq!(kept["at"], usage["at"]);
        for name in ["past", "cost"] {
            assert!(says.omitted.contains(&name.to_string()), "{name}");
            assert!(kept.get(name).is_none(), "{name}");
        }
    }
}

/// The provider's own member with the marker's name is renamed wherever a
/// reader or a reduction would meet it, in every envelope a usage object
/// comes in, and nothing else changes.
#[test]
fn a_providers_marker_member_is_renamed_in_every_envelope() {
    let usage = json!({"input_tokens": 2, "ah_reduced": {"mine": true}});
    let renamed = json!({"input_tokens": 2, "provider_ah_reduced": {"mine": true}});
    let envelopes: [fn(&Value) -> Value; 6] = [
        Value::clone,
        |usage| json!({"usage": usage, "id": 1}),
        |usage| json!({"usageMetadata": usage}),
        |usage| json!({"message": {"usage": usage, "id": 1}}),
        |usage| json!({"response": {"usage": usage}}),
        |usage| json!({"response": {"usageMetadata": usage}}),
    ];
    for envelope in envelopes {
        let mut document = envelope(&usage);
        assert!(rename_provider_marker(&mut document));
        assert_eq!(document, envelope(&renamed));
        assert!(!rename_provider_marker(&mut document), "renamed twice");
        assert_eq!(document, envelope(&renamed));
    }
    assert!(!rename_provider_marker(&mut json!([1, 2])));
}
