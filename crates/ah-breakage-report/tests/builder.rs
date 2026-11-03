// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The builder cannot produce a report the validator refuses
//! (`specs/Breakage-Ingestion-API.md` § Field paths "Client-side collapsing",
//! § Builder), milestone BI1b.
//!
//! A seeded property test (SplitMix64 from `common`, so every run is the
//! same and a failure names its case number) builds events from arbitrary
//! parser-side inputs: member keys drawn from real member names, random
//! tokens, synthetic secrets, emails, digits, non-ASCII and grammar breakers;
//! dynamic markers; array positions; every error class and expectation. It
//! asserts that every built event, aggregated into a report, passes the real
//! `validate_report` (system clock) and `validate_report_at`, and that a key
//! failing the grammar or a detector comes out as `*`.
//!
//! # Mocks
//!
//! None. The clock is a manual clock (a `Cell`) only so the hour is chosen
//! by the test; it is set to the real system time, and the reports are then
//! checked with `validate_report`, which reads the real system clock.

mod common;

use std::cell::Cell;
use std::time::{SystemTime, UNIX_EPOCH};

use ah_breakage_report::detectors::scan_segment;
use ah_breakage_report::field_path::{check_grammar, is_identifier, split_array_markers};
use ah_breakage_report::{
    BreakageEvent, BuildError, ChangedField, Clock, Component, ErrorClass, Expected, FieldPath,
    HourlyAggregator, MAX_FIELD_PATH_BYTES, MAX_FIELD_PATH_SEGMENTS, Observed, OsFamily,
    ReportingClient, WINDOW_SECONDS, hour_start, validate_report, validate_report_at,
};
use common::{BASE16, BASE32, BASE62, BASE64URL, SplitMix64, TestLog, leak_key};

/// A clock the test sets.
struct ManualClock(Cell<i64>);

impl Clock for ManualClock {
    fn now_unix(&self) -> i64 {
        self.0.get()
    }
}

fn system_now() -> i64 {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock after 1970");
    i64::try_from(elapsed.as_secs()).expect("fits")
}

/// Real member names the account limits parsers expect, plus words that
/// matter to the whole-path detectors (credential words, top-level domains).
const MEMBER_NAMES: &[&str] = &[
    "five_hour",
    "seven_day",
    "utilization",
    "resets_at",
    "limits",
    "rate_limit",
    "primary_window",
    "used_percent",
    "buckets",
    "remainingFraction",
    "resetTime",
    "modelId",
    "tokenType",
    "anthropic-ratelimit-unified-5h-utilization",
    "token",
    "secret",
    "session_id",
    "example",
    "com",
    "io",
    "id",
    "a12",
    "b34",
    "x",
];

/// One arbitrary key, as a parser-side caller might pass it.
fn arbitrary_key(rng: &mut SplitMix64) -> String {
    match rng.in_range(0, 11) {
        0..=3 => MEMBER_NAMES[rng.in_range(0, MEMBER_NAMES.len() - 1)].to_string(),
        4 => {
            let alphabet = [BASE16, BASE32, BASE62, BASE64URL][rng.in_range(0, 3)];
            let len = rng.in_range(1, 70);
            rng.token(alphabet, len)
        }
        // Synthetic secret shapes, assembled at run time.
        5 => format!(
            "{}{}",
            ["sk-", "ant-", "ghp_"][rng.in_range(0, 2)],
            rng.token(BASE62, 32)
        ),
        6 => format!("user{}@example.com", rng.in_range(0, 999)),
        7 => format!("{}", rng.next_u64()),
        8 => [
            "caf\u{e9}",
            "a b",
            "x/y",
            "q?a=1",
            "<b>",
            "\"k\"",
            "",
            "*",
            "[0]",
            "-x",
            "1st",
        ][rng.in_range(0, 10)]
        .to_string(),
        9 => format!(
            "{}_{}",
            MEMBER_NAMES[rng.in_range(0, 5)],
            rng.in_range(0, 99_999)
        ),
        10 => "w".repeat(rng.in_range(60, 70)),
        _ => format!("192.0.2.{}", rng.in_range(0, 255)),
    }
}

/// Build a path by arbitrary pushes, checking the collapsing rule after
/// each key push.
fn arbitrary_path(rng: &mut SplitMix64, collapsed_keys: &mut usize) -> FieldPath {
    let mut path = FieldPath::root();
    for _ in 0..rng.in_range(0, 12) {
        match rng.in_range(0, 5) {
            0..=2 => {
                // Leaked: `push_key` takes only a `&'static str` (see
                // `common::leak_key`).
                let key = leak_key(arbitrary_key(rng));
                let before = path.segment_count();
                path = path.push_key(key);
                let rendered = path.as_string();
                if path.segment_count() > before
                    && !(is_identifier(key) && scan_segment(key).is_none())
                {
                    let last = rendered.rsplit('.').next().unwrap_or_default();
                    let (base, markers) = split_array_markers(last);
                    assert_eq!(
                        (base, markers),
                        ("*", 0),
                        "a key failing the grammar or a detector comes out as *"
                    );
                    *collapsed_keys += 1;
                }
            }
            3 => path = path.push_dynamic(),
            _ => path = path.push_array(),
        }
        let rendered = path.as_string();
        assert!(rendered.len() <= MAX_FIELD_PATH_BYTES);
        assert!(path.segment_count() <= MAX_FIELD_PATH_SEGMENTS);
        if !path.is_root() {
            assert_eq!(
                check_grammar(&rendered),
                Ok(()),
                "every non-root path is in the grammar"
            );
        }
    }
    path
}

/// The registered `(provider, collection_path, surface, variants)` tuples
/// this build accepts.
fn registered_tuples() -> Vec<(
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    Vec<&'static str>,
)> {
    let mut tuples = Vec::new();
    for subsystem in ah_breakage_report::registry::subsystems() {
        for surface in subsystem.surfaces {
            for collection_path in surface.collection_paths {
                let mut variants = surface.variants.to_vec();
                variants.push("unknown");
                tuples.push((
                    subsystem.id,
                    surface.provider,
                    *collection_path,
                    surface.id,
                    variants,
                ));
            }
        }
    }
    tuples
}

#[test]
fn test_bi1b_builder_output_always_validates() {
    let mut log = TestLog::create("test_bi1b_builder_output_always_validates");
    let mut rng = SplitMix64::new(0xb11b_5eed);
    let tuples = registered_tuples();
    assert!(
        tuples.len() >= 6,
        "the production registry has the usage-body surfaces"
    );
    #[cfg(feature = "test-registry")]
    assert!(
        tuples.iter().any(|t| t.0 == "breakage-selftest"),
        "the selftest subsystem flows too"
    );

    let now = system_now();
    let clock = ManualClock(Cell::new(now));
    let client = ReportingClient::new("0.7.3", Component::Daemon, OsFamily::Linux)
        .expect("a release version");

    const CASES: usize = 5_000;
    let (mut built, mut reports, mut collapsed_keys, mut root_refusals, mut truncated) =
        (0, 0, 0, 0, 0);
    for case in 0..CASES {
        let (subsystem, provider, collection_path, surface, variants) =
            &tuples[rng.in_range(0, tuples.len() - 1)];
        let error_class = ErrorClass::ALL[rng.in_range(0, ErrorClass::ALL.len() - 1)];
        let mut builder = BreakageEvent::builder(subsystem, provider, collection_path, surface)
            .variant(variants[rng.in_range(0, variants.len() - 1)])
            .error_class(error_class);
        let mut has_root = false;
        let field_count = if error_class.requires_changed_fields() {
            rng.in_range(1, 20)
        } else {
            0
        };
        // On `proxy_header` and `agent_output` a changed field is one name
        // (a header, a pattern id or a screen's window label); honest input
        // there is a single named segment (spec § Fields). The agent-screen
        // surfaces (AL19) are the first `agent_output` tuples registered.
        let single_name_only = matches!(*collection_path, "proxy_header" | "agent_output");
        for _ in 0..field_count {
            let path = if single_name_only {
                let mut name = MEMBER_NAMES[rng.in_range(0, MEMBER_NAMES.len() - 1)];
                // A header name is lower-case (the validator refuses
                // capitals on `proxy_header`, spec § Field paths); the
                // first `proxy_header` surfaces were registered by Account
                // Limits AL22, so honest input there is a lower-case name.
                if *collection_path == "proxy_header"
                    && name.bytes().any(|b| b.is_ascii_uppercase())
                {
                    name = "anthropic-ratelimit-unified-5h-utilization";
                }
                FieldPath::root().push_key(name)
            } else {
                arbitrary_path(&mut rng, &mut collapsed_keys)
            };
            has_root |= path.is_root();
            truncated += usize::from(path.is_truncated());
            let expected = Expected::ALL[rng.in_range(0, Expected::ALL.len() - 1)];
            let observed = Observed::ALL[rng.in_range(0, Observed::ALL.len() - 1)];
            builder =
                builder.changed_field(ChangedField::expected(path, expected).observed(observed));
        }
        let event = match builder.build() {
            Ok(event) => event,
            Err(BuildError::RootPath { .. }) if has_root => {
                root_refusals += 1;
                continue;
            }
            // Honest input (a registered tuple, a consistent error class, no
            // root path) must always build: the collapsing absorbs every bad
            // key instead of refusing.
            Err(error) => panic!(
                "case {case}: honest input was refused: {error}; see {}",
                log.location()
            ),
        };
        built += 1;

        // Aggregate it in the current hour and close the hour.
        clock.0.set(now);
        let mut aggregator = HourlyAggregator::new(&clock);
        aggregator.record(&event, &client);
        clock.0.set(hour_start(now) + WINDOW_SECONDS);
        assert_eq!(aggregator.close_elapsed(), 1, "case {case}");
        let report = aggregator.pop_unsent().expect("one report");
        let bytes = report.to_json_bytes().expect("serializes");
        // The validator, exactly as the service runs it, with the real clock.
        let revalidated = validate_report(&bytes)
            .unwrap_or_else(|rejection| panic!("case {case}: {rejection}; see {}", log.location()));
        assert_eq!(revalidated.report(), report.report());
        assert!(validate_report_at(&bytes, now).is_ok(), "case {case}");
        reports += 1;
    }
    log.line(format!(
        "registered tuples {}, cases {CASES}, built {built}, reports validated {reports}, keys collapsed to * {collapsed_keys}, \
         paths truncated {truncated}, root-path refusals {root_refusals}",
        tuples.len()
    ));
    // Vacuity guards: the generator exercised collapsing, truncation and
    // nearly every case built.
    assert!(
        collapsed_keys > 1_000,
        "collapsing exercised; see {}",
        log.location()
    );
    assert!(
        truncated > 0,
        "truncation exercised; see {}",
        log.location()
    );
    assert!(
        built + root_refusals == CASES && built > CASES * 8 / 10,
        "see {}",
        log.location()
    );
}

#[test]
fn test_bi1b_builder_refuses_arbitrary_tuples_rather_than_emitting_them() {
    let mut log =
        TestLog::create("test_bi1b_builder_refuses_arbitrary_tuples_rather_than_emitting_them");
    let mut rng = SplitMix64::new(0x0700_0000_b11b);
    let now = system_now();
    let clock = ManualClock(Cell::new(now));
    let client = ReportingClient::new("1.0.0-rc.2", Component::Proxy, OsFamily::Macos)
        .expect("a release version");
    // Start from a registered tuple and replace each member with probability
    // 1/3 by another registry id or an arbitrary key, so both registered and
    // unregistered tuples, and both consistent and inconsistent error
    // classes, occur.
    let tuples = registered_tuples();
    let ids = [
        "account-limits",
        "anthropic",
        "openai-chatgpt",
        "provider_api",
        "proxy_header",
        "agent_output",
        "anthropic.oauth_usage",
        "breakage-selftest",
        "selftest_api",
        "selftest.alpha",
        "v1",
        "v2",
        "unknown",
    ];
    let mutate = |rng: &mut SplitMix64, original: &str| -> String {
        match rng.in_range(0, 5) {
            0 => arbitrary_key(rng),
            1 => ids[rng.in_range(0, ids.len() - 1)].to_string(),
            _ => original.to_string(),
        }
    };
    let (mut built, mut refused) = (0, 0);
    for case in 0..3_000 {
        let (subsystem, provider, collection_path, surface, variants) =
            &tuples[rng.in_range(0, tuples.len() - 1)];
        let variant = variants[rng.in_range(0, variants.len() - 1)];
        let error_class = ErrorClass::ALL[rng.in_range(0, ErrorClass::ALL.len() - 1)];
        let mut builder = BreakageEvent::builder(
            &mutate(&mut rng, subsystem),
            &mutate(&mut rng, provider),
            &mutate(&mut rng, collection_path),
            &mutate(&mut rng, surface),
        )
        .variant(&mutate(&mut rng, variant))
        .error_class(error_class)
        .component_version(["1.2.3", "1.2.3+build", "12345.0.0"][rng.in_range(0, 2)]);
        for _ in 0..rng.in_range(0, 3) {
            let path = arbitrary_path(&mut rng, &mut 0);
            builder = builder.changed_field(
                ChangedField::expected(path, Expected::Number).observed(Observed::Missing),
            );
        }
        let Ok(event) = builder.build() else {
            refused += 1;
            continue;
        };
        built += 1;
        let mut aggregator = HourlyAggregator::new(&clock);
        clock.0.set(now);
        aggregator.record(&event, &client);
        clock.0.set(hour_start(now) + WINDOW_SECONDS);
        assert_eq!(aggregator.close_elapsed(), 1, "case {case}");
        let bytes = aggregator
            .pop_unsent()
            .expect("one report")
            .to_json_bytes()
            .expect("serializes");
        assert!(
            validate_report(&bytes).is_ok(),
            "case {case}; see {}",
            log.location()
        );
    }
    log.line(format!("built {built}, refused {refused}"));
    assert!(
        built > 0 && refused > 0,
        "both outcomes exercised; see {}",
        log.location()
    );
}
