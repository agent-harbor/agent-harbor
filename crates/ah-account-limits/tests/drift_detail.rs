// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The drift detail the parsers build where they fail (milestone AL22 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § Collector health, "Breakage
//! telemetry"; `specs/Breakage-Ingestion-API.md` § Field paths).
//!
//! The usage-body parsers and the limit-header table are pure functions of
//! their input, so every test here feeds them invented bodies and headers
//! and builds the breakage event with the contract's real builder; the event
//! is then read back through `BreakageEvent::from_json_bytes`, the validator
//! the daemon's outbox route runs. Nothing is mocked.
//!
//! Every fixture is seeded with markers (an invented email, organization
//! name, account name, member name, usage values and reset times). No event
//! may carry any of them: a path names only members the parser expects, and
//! nothing else in an event comes from the input.

use ah_account_limits::breakage::Breakage;
use ah_account_limits::{
    HeaderDrift, LimitProvider, LimitSource, UsageEndpoint, read_limit_headers,
};
use ah_breakage_report::{BreakageEvent, ErrorClass, Expected, Observed};
use proptest::prelude::*;
use serde_json::{Value, json};

const NOW_MS: i64 = 1_792_840_000_000;

/// The markers seeded into every fixture. None may reach an event.
const MARKERS: &[&str] = &[
    "drift.marker@example.invalid",
    "Acme Marker Org",
    "acme_marker_member",
    "al22-marker-account",
    "73.456789",
    "1792846801",
];

fn fixture(endpoint: UsageEndpoint) -> Value {
    let text = match endpoint {
        UsageEndpoint::AnthropicOauthUsage => {
            include_str!("fixtures/usage_bodies/anthropic.oauth_usage/v1.json")
        }
        UsageEndpoint::ChatgptWhamUsage => {
            include_str!("fixtures/usage_bodies/openai_chatgpt.wham_usage/v1.json")
        }
        UsageEndpoint::GeminiRetrieveUserQuota => {
            include_str!("fixtures/usage_bodies/google_code_assist.retrieve_user_quota/v1.json")
        }
        UsageEndpoint::CopilotInternalUser => {
            include_str!("fixtures/usage_bodies/github_copilot.copilot_internal_user/v1.json")
        }
        UsageEndpoint::OpenRouterKey => {
            include_str!("fixtures/usage_bodies/openrouter.key/v1.json")
        }
        UsageEndpoint::DeepSeekBalance => {
            include_str!("fixtures/usage_bodies/deepseek.balance/v1.json")
        }
        UsageEndpoint::MoonshotBalance => {
            include_str!("fixtures/usage_bodies/moonshot.balance/v1.json")
        }
        UsageEndpoint::ZaiQuotaLimit => {
            include_str!("fixtures/usage_bodies/zai.quota_limit/v1.json")
        }
        UsageEndpoint::MinimaxRemains => {
            include_str!("fixtures/usage_bodies/minimax.remains/v1.json")
        }
    };
    let mut body: Value = serde_json::from_str(text).expect("fixture JSON");
    // The markers: an unexpected member with identifying values, beside the
    // members the parser reads.
    body.as_object_mut().expect("an object").insert(
        "acme_marker_member".to_string(),
        json!({
            "email": "drift.marker@example.invalid",
            "organization": "Acme Marker Org",
            "account": "al22-marker-account",
            "used": 73.456789,
            "resets_at": 1792846801
        }),
    );
    body
}

fn set(body: &mut Value, pointer: &str, value: Value) {
    *body.pointer_mut(pointer).unwrap_or_else(|| panic!("{pointer} exists")) = value;
}

fn remove(body: &mut Value, pointer: &str) {
    let (parent, member) = pointer.rsplit_once('/').expect("a member pointer");
    body.pointer_mut(parent)
        .and_then(Value::as_object_mut)
        .and_then(|object| object.remove(member))
        .unwrap_or_else(|| panic!("{pointer} exists"));
}

/// The breakage event of `body`'s drift through `endpoint`, observed as
/// `source`.
fn drift_event(endpoint: UsageEndpoint, body: &Value, source: LimitSource) -> BreakageEvent {
    let bytes = serde_json::to_vec(body).expect("serialize");
    let error = endpoint.read(&bytes, NOW_MS).expect_err("the body drifted");
    Breakage::Drift {
        surface: error.surface(),
        detail: error.detail(),
    }
    .event(source, None)
    .expect("a drift detail always makes a valid event")
}

/// The event passes the outbox route's validator and holds no marker.
fn assert_valid_and_clean(event: &BreakageEvent) -> Vec<u8> {
    let wire = event.to_json_bytes().expect("wire form");
    let read_back =
        BreakageEvent::from_json_bytes(&wire).expect("the route's validator accepts it");
    assert_eq!(&read_back, event);
    let text = String::from_utf8(wire.clone()).expect("utf-8");
    for marker in MARKERS {
        assert!(
            !text.contains(marker),
            "the event carries a seeded marker: {text}"
        );
    }
    wire
}

#[test]
fn test_al22_body_parsers_report_drift_detail() {
    // (endpoint, how the body is broken, class, path, expected, observed)
    type Break = fn(&mut Value);
    let cases: &[(UsageEndpoint, Break, ErrorClass, &str, Expected, Observed)] = &[
        // Anthropic.
        (
            UsageEndpoint::AnthropicOauthUsage,
            |body| set(body, "/five_hour/utilization", json!("42%")),
            ErrorClass::TypeMismatch,
            "five_hour.utilization",
            Expected::Number,
            Observed::String,
        ),
        (
            UsageEndpoint::AnthropicOauthUsage,
            |body| remove(body, "/limits/0/percent"),
            ErrorClass::MissingField,
            "limits[].percent",
            Expected::Number,
            Observed::Missing,
        ),
        (
            UsageEndpoint::AnthropicOauthUsage,
            |body| set(body, "/seven_day/utilization", json!(151.5)),
            ErrorClass::ValueOutOfRange,
            "seven_day.utilization",
            Expected::Number,
            Observed::OutOfRange,
        ),
        // A `seven_day_<x>` member is named by the provider: its path is `*`.
        (
            UsageEndpoint::AnthropicOauthUsage,
            |body| {
                body.as_object_mut().expect("object").insert(
                    "seven_day_acme_marker_member".to_string(),
                    json!({"utilization": "drift.marker@example.invalid"}),
                );
            },
            ErrorClass::TypeMismatch,
            "*.utilization",
            Expected::Number,
            Observed::String,
        ),
        // ChatGPT.
        (
            UsageEndpoint::ChatgptWhamUsage,
            |body| {
                set(
                    body,
                    "/rate_limit/primary_window/reset_at",
                    json!("Acme Marker Org"),
                )
            },
            ErrorClass::TypeMismatch,
            "rate_limit.primary_window.reset_at",
            Expected::Number,
            Observed::String,
        ),
        (
            UsageEndpoint::ChatgptWhamUsage,
            |body| remove(body, "/rate_limit/secondary_window/used_percent"),
            ErrorClass::MissingField,
            "rate_limit.secondary_window.used_percent",
            Expected::Number,
            Observed::Missing,
        ),
        (
            UsageEndpoint::ChatgptWhamUsage,
            |body| {
                set(
                    body,
                    "/additional_rate_limits/0/rate_limit/primary_window/used_percent",
                    json!(400),
                )
            },
            ErrorClass::ValueOutOfRange,
            "additional_rate_limits[].rate_limit.primary_window.used_percent",
            Expected::Number,
            Observed::OutOfRange,
        ),
        // Gemini Code Assist.
        (
            UsageEndpoint::GeminiRetrieveUserQuota,
            |body| set(body, "/buckets/0/remainingFraction", json!("half")),
            ErrorClass::TypeMismatch,
            "buckets[].remainingFraction",
            Expected::Number,
            Observed::String,
        ),
        // Its buckets have no required member (Gemini CLI skips a bucket
        // without one); `buckets` itself is required beside other members.
        (
            UsageEndpoint::GeminiRetrieveUserQuota,
            |body| set(body, "/buckets", Value::Null),
            ErrorClass::MissingField,
            "buckets",
            Expected::Array,
            Observed::Null,
        ),
        (
            UsageEndpoint::GeminiRetrieveUserQuota,
            |body| set(body, "/buckets/1/remainingFraction", json!(1.5)),
            ErrorClass::ValueOutOfRange,
            "buckets[].remainingFraction",
            Expected::Number,
            Observed::OutOfRange,
        ),
        // DeepSeek (milestone AL20): a balance that is no decimal, and a
        // currency DeepSeek does not document.
        (
            UsageEndpoint::DeepSeekBalance,
            |body| {
                set(
                    body,
                    "/balance_infos/0/total_balance",
                    json!("Acme Marker Org"),
                )
            },
            ErrorClass::TypeMismatch,
            "balance_infos[].total_balance",
            Expected::String,
            Observed::Unparseable,
        ),
        (
            UsageEndpoint::DeepSeekBalance,
            |body| set(body, "/balance_infos/1/currency", json!("EUR")),
            ErrorClass::TypeMismatch,
            "balance_infos[].currency",
            Expected::Enum,
            Observed::UnknownValue,
        ),
        // Kimi.
        (
            UsageEndpoint::MoonshotBalance,
            |body| set(body, "/data/available_balance", json!("49.5 USD")),
            ErrorClass::TypeMismatch,
            "data.available_balance",
            Expected::Number,
            Observed::String,
        ),
        (
            UsageEndpoint::MoonshotBalance,
            |body| set(body, "/code", json!(401)),
            ErrorClass::ValueOutOfRange,
            "code",
            Expected::Number,
            Observed::OutOfRange,
        ),
        // Z.ai: a camel-case member, and a window length code it does not
        // know.
        (
            UsageEndpoint::ZaiQuotaLimit,
            |body| set(body, "/data/limits/1/currentValue", json!("73.456789")),
            ErrorClass::TypeMismatch,
            "data.limits[].currentValue",
            Expected::Number,
            Observed::String,
        ),
        (
            UsageEndpoint::ZaiQuotaLimit,
            |body| set(body, "/data/limits/0/unit", json!(9)),
            ErrorClass::ValueOutOfRange,
            "data.limits[].unit",
            Expected::Number,
            Observed::OutOfRange,
        ),
        // A reset further ahead than its window (AL20 review): the
        // five-hour one eight hours ahead, the weekly one nine days ahead.
        (
            UsageEndpoint::ZaiQuotaLimit,
            |body| {
                set(
                    body,
                    "/data/limits/0/nextResetTime",
                    json!(NOW_MS + 8 * 3_600_000),
                )
            },
            ErrorClass::ValueOutOfRange,
            "data.limits[].nextResetTime",
            Expected::Number,
            Observed::OutOfRange,
        ),
        (
            UsageEndpoint::ZaiQuotaLimit,
            |body| {
                set(
                    body,
                    "/data/limits/1/nextResetTime",
                    json!(NOW_MS + 9 * 86_400_000),
                )
            },
            ErrorClass::ValueOutOfRange,
            "data.limits[].nextResetTime",
            Expected::Number,
            Observed::OutOfRange,
        ),
    ];
    for (endpoint, break_body, class, path, expected, observed) in cases {
        // Vacuity guard: the well-formed (seeded) body parses.
        let intact = fixture(*endpoint);
        let bytes = serde_json::to_vec(&intact).expect("serialize");
        let (variant, windows) = endpoint.read(&bytes, NOW_MS).expect("the intact body parses");
        assert_eq!(variant, "v1");
        assert!(!windows.is_empty(), "{endpoint:?}");

        let mut broken = intact.clone();
        break_body(&mut broken);
        for source in [LimitSource::ProviderApi, LimitSource::ProxyBody] {
            let event = drift_event(*endpoint, &broken, source);
            assert_eq!(event.surface(), endpoint.surface());
            assert_eq!(event.collection_path(), source.as_str());
            assert_eq!(event.provider(), endpoint.limit_provider().as_str());
            assert_eq!(event.variant(), "v1", "{endpoint:?} {path}");
            assert_eq!(event.error_class(), *class, "{endpoint:?} {path}");
            assert_eq!(event.changed_fields().len(), 1, "{endpoint:?} {path}");
            let field = &event.changed_fields()[0];
            assert_eq!(field.path, *path, "{endpoint:?}");
            assert_eq!(
                (field.expected, field.observed),
                (*expected, *observed),
                "{path}"
            );
            assert_valid_and_clean(&event);
        }
    }
}

#[test]
fn test_al22_unknown_bodies_report_unknown_variant_without_fields() {
    for endpoint in UsageEndpoint::ALL {
        for body in [
            json!({"acme_marker_member": {"email": "drift.marker@example.invalid"}}),
            json!(["Acme Marker Org"]),
        ] {
            let event = drift_event(*endpoint, &body, LimitSource::ProviderApi);
            assert_eq!(event.error_class(), ErrorClass::UnknownVariant);
            assert_eq!(event.variant(), "unknown");
            assert!(event.changed_fields().is_empty());
            assert_valid_and_clean(&event);
        }
        let error = endpoint.read(b"<html>al22-marker-account</html>", NOW_MS).expect_err("html");
        assert_eq!(error.detail().error_class, ErrorClass::UnknownVariant);
    }
}

/// The header drift of `pairs` for `provider`, and the windows.
fn header_drift(provider: LimitProvider, pairs: &[(&str, &str)]) -> (usize, Vec<HeaderDrift>) {
    let reading = read_limit_headers(provider, pairs.iter().copied(), NOW_MS);
    (reading.windows.len(), reading.drifts)
}

fn header_event(drift: &HeaderDrift) -> BreakageEvent {
    drift
        .breakage()
        .event(LimitSource::ProxyHeader, None)
        .expect("a valid proxy_header event")
}

#[test]
fn test_al22_header_parser_reports_rejected_values_only() {
    let reset = ((NOW_MS / 1000) + 3_600).to_string();
    // A utilization of 7 (700 %) is outside [0, 1.5]; a reset that is not a
    // number.
    let (_, drifts) = header_drift(
        LimitProvider::Anthropic,
        &[
            ("Anthropic-Ratelimit-Unified-5h-Utilization", "7"),
            ("anthropic-ratelimit-unified-5h-reset", &reset),
            ("anthropic-ratelimit-unified-7d-utilization", "0.4"),
            ("anthropic-ratelimit-unified-7d-reset", "Acme Marker Org"),
        ],
    );
    assert_eq!(drifts.len(), 2, "{drifts:#?}");
    let events: Vec<BreakageEvent> = drifts.iter().map(header_event).collect();
    let by_path = |path: &str| {
        events
            .iter()
            .find(|event| event.changed_fields()[0].path == path)
            .unwrap_or_else(|| panic!("an event names {path}: {events:#?}"))
    };
    let utilization = by_path("anthropic-ratelimit-unified-5h-utilization");
    assert_eq!(utilization.error_class(), ErrorClass::ValueOutOfRange);
    assert_eq!(
        utilization.changed_fields()[0].observed,
        Observed::OutOfRange
    );
    let reset_event = by_path("anthropic-ratelimit-unified-7d-reset");
    assert_eq!(reset_event.error_class(), ErrorClass::TypeMismatch);
    for event in &events {
        assert_eq!(event.collection_path(), "proxy_header");
        assert_eq!(event.surface(), "anthropic.ratelimit_unified_headers");
        assert_eq!(event.provider(), "anthropic");
        assert_eq!(
            event.variant(),
            "unknown",
            "the header parser has no variants"
        );
        assert_valid_and_clean(event);
    }

    // A label the table does not know (its meaning is not known) and a
    // `-status` value it ignores are not breakage.
    let (_, ignored) = header_drift(
        LimitProvider::Anthropic,
        &[
            ("anthropic-ratelimit-unified-slow-budget-utilization", "7"),
            (
                "anthropic-ratelimit-unified-slow-budget-reset",
                "Acme Marker Org",
            ),
            (
                "anthropic-ratelimit-unified-slow-status",
                "budget_exhausted",
            ),
            (
                "anthropic-ratelimit-unified-5h-status",
                "al22-marker-account",
            ),
        ],
    );
    assert!(ignored.is_empty(), "{ignored:#?}");

    // Negative control: in-range values yield windows and no drift.
    let (windows, none) = header_drift(
        LimitProvider::Anthropic,
        &[
            ("anthropic-ratelimit-unified-5h-utilization", "0.42"),
            ("anthropic-ratelimit-unified-5h-reset", &reset),
            ("anthropic-ratelimit-unified-7d-utilization", "1.2"),
            ("anthropic-ratelimit-unified-7d-reset", &reset),
            ("anthropic-ratelimit-unified-reset", &reset),
        ],
    );
    // The 5h and 7d windows, and the aggregate standing in for the unnamed
    // claim.
    assert_eq!(windows, 3);
    assert!(none.is_empty(), "{none:#?}");

    // The other families: a reset the family's format does not read.
    let (_, codex) = header_drift(
        LimitProvider::OpenAiChatgpt,
        &[
            ("x-codex-primary-used-percent", "40"),
            ("x-codex-primary-reset-at", "al22-marker-account"),
            // A limit id the provider names is not the table's own.
            ("x-acme-marker-primary-used-percent", "40"),
            ("x-acme-marker-primary-reset-at", "soon"),
            ("x-ratelimit-reset-requests", "Acme Marker Org"),
        ],
    );
    let codex_paths: Vec<String> = codex
        .iter()
        .map(|drift| header_event(drift).changed_fields()[0].path.clone())
        .collect();
    assert_eq!(
        codex_paths,
        ["x-codex-primary-reset-at", "x-ratelimit-reset-requests"],
        "{codex:#?}"
    );
    assert_eq!(
        header_event(&codex[0]).surface(),
        "openai_chatgpt.codex_headers"
    );
    assert_eq!(
        header_event(&codex[1]).surface(),
        "openai_api.ratelimit_headers"
    );
    let (_, api) = header_drift(
        LimitProvider::AnthropicApi,
        &[(
            "anthropic-ratelimit-requests-reset",
            "drift.marker@example.invalid",
        )],
    );
    assert_eq!(api.len(), 1);
    let api_event = header_event(&api[0]);
    assert_eq!(
        (api_event.surface(), api_event.provider()),
        ("anthropic_api.ratelimit_headers", "anthropic-api")
    );
    assert_valid_and_clean(&api_event);
    // `x-ratelimit-*` of another provider's gateway is not OpenAI's surface.
    let (_, gateway) = header_drift(
        LimitProvider::Xai,
        &[("x-ratelimit-reset-requests", "Acme Marker Org")],
    );
    assert!(gateway.is_empty(), "{gateway:#?}");
}

/// Every leaf of `value`, as a JSON pointer.
fn leaves(value: &Value, pointer: String, out: &mut Vec<String>) {
    match value {
        Value::Object(members) => {
            for (key, member) in members {
                leaves(member, format!("{pointer}/{key}"), out);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                leaves(item, format!("{pointer}/{index}"), out);
            }
        }
        _ => out.push(pointer),
    }
}

/// A seeded secret or identifier in a shape a detector or a reader would
/// recognise, assembled at run time from the generated parts.
fn seeded_value(kind: u8, part: &str) -> String {
    match kind % 6 {
        0 => ["sk-", "ant-", "oat01-", part].concat(),
        1 => format!("{part}@example.invalid"),
        2 => format!("eyJ{part}.eyJ{part}.sig{part}"),
        3 => format!("acme-{part}.example.invalid"),
        4 => format!("Acme {part} Workspace"),
        _ => format!("ya29.{part}"),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Property: whatever values, member names and secrets a body or a
    /// header set carries, and wherever the drift is, no seeded string or
    /// number reaches an event. Each case replaces leaves of a fixture with
    /// seeded strings and numbers (making most cases drift), adds a member
    /// named by the seed, and feeds the same seeds to the header table.
    #[test]
    fn test_al22_no_event_carries_a_seeded_value(
        endpoint_index in 0usize..5,
        kind in any::<u8>(),
        part in "[A-Za-z0-9]{12,24}",
        word in "[a-z]{6,14}",
        number in 1_000_000.0f64..9_000_000.0,
        picks in proptest::collection::vec(any::<prop::sample::Index>(), 1..4),
    ) {
        let endpoint = UsageEndpoint::ALL[endpoint_index];
        let secret = seeded_value(kind, &part);
        let number_text = format!("{number}");
        let mut body = fixture(endpoint);
        let mut paths = Vec::new();
        leaves(&body, String::new(), &mut paths);
        for (index, pick) in picks.iter().enumerate() {
            let pointer = pick.get(&paths).clone();
            let value = if index % 2 == 0 { json!(secret) } else { json!(number) };
            set(&mut body, &pointer, value);
        }
        let member = format!("member_{part}");
        body.as_object_mut().expect("object").insert(member.clone(), json!({"value": secret}));
        // A member whose name the provider chooses and the parser reads (a
        // `seven_day_<x>` of the Anthropic body): its name is a seeded word,
        // readable so that `FieldPath` would not collapse it on its own, and
        // its drift must name it `*`, never by the seeded name.
        let provider_named = format!("seven_day_{word}");
        body.as_object_mut()
            .expect("object")
            .insert(provider_named.clone(), json!({"utilization": secret}));
        let bytes = serde_json::to_vec(&body).expect("serialize");

        let mut events = Vec::new();
        if let Err(error) = endpoint.read(&bytes, NOW_MS) {
            for source in [LimitSource::ProviderApi, LimitSource::ProxyBody] {
                events.push(
                    Breakage::Drift { surface: error.surface(), detail: error.detail() }
                        .event(source, None)
                        .expect("a drift detail always makes a valid event"),
                );
            }
        }
        let headers = [
            ("anthropic-ratelimit-unified-5h-utilization", secret.as_str()),
            ("anthropic-ratelimit-unified-7d-utilization", number_text.as_str()),
            ("anthropic-ratelimit-unified-7d-reset", secret.as_str()),
            ("anthropic-ratelimit-unified-reset", part.as_str()),
            ("x-codex-primary-used-percent", number_text.as_str()),
            ("x-codex-primary-reset-at", secret.as_str()),
            ("x-ratelimit-reset-tokens", secret.as_str()),
        ];
        for provider in [LimitProvider::Anthropic, LimitProvider::OpenAiChatgpt] {
            let reading = read_limit_headers(provider, headers.iter().copied(), NOW_MS);
            prop_assert!(!reading.drifts.is_empty(), "the seeded headers are rejected");
            for drift in &reading.drifts {
                events.push(header_event(drift));
            }
        }
        for event in &events {
            let wire = event.to_json_bytes().expect("wire");
            prop_assert!(BreakageEvent::from_json_bytes(&wire).is_ok());
            let text = String::from_utf8(wire).expect("utf-8");
            for seed in [
                secret.as_str(),
                part.as_str(),
                member.as_str(),
                provider_named.as_str(),
                number_text.as_str(),
            ] {
                prop_assert!(!text.contains(seed), "a seeded value reached an event: {text}");
            }
            for marker in MARKERS {
                prop_assert!(!text.contains(marker), "a fixture marker reached an event: {text}");
            }
        }
    }
}
