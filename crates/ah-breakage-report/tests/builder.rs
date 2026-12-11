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
use ah_breakage_report::field_path::{
    PathFault, check_grammar, is_identifier, split_array_markers,
};
use ah_breakage_report::{
    BreakageEvent, BuildError, ChangedField, Clock, Component, ErrorClass, Expected, FieldPath,
    HourlyAggregator, MAX_FIELD_PATH_BYTES, MAX_FIELD_PATH_SEGMENTS, MAX_REPORT_BYTES, Observed,
    OsFamily, RejectionReason, ReportingClient, WINDOW_SECONDS, hour_start, validate_report,
    validate_report_at,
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

/// The event wire form gets a report's treatment in a report's order: its
/// size, at most 8 KiB (`MAX_REPORT_BYTES`), is checked before the bytes are
/// parsed (spec § Allow-list validation, step 1, "run these steps in order
/// and stop at the first failure"; `BreakageEvent::from_json_bytes`, "at most
/// `MAX_REPORT_BYTES`, strict JSON …"). One byte over the bound is
/// `body_too_large` whatever the bytes are; at the bound the bytes are parsed
/// and judged as JSON.
#[test]
fn test_bi1b_event_wire_form_checks_its_size_before_parsing() {
    let mut log = TestLog::create("test_bi1b_event_wire_form_checks_its_size_before_parsing");
    let refused = |bytes: &[u8]| {
        BreakageEvent::from_json_bytes(bytes)
            .map(|_| ())
            .map_err(|rejection| (rejection.reason(), rejection.pointer().to_string()))
    };
    // Not JSON at all: only the size decides which reason is first.
    let over = vec![b'x'; MAX_REPORT_BYTES + 1];
    let at_bound = vec![b'x'; MAX_REPORT_BYTES];
    let (over_outcome, at_bound_outcome) = (refused(&over), refused(&at_bound));
    log.line(format!(
        "over the bound: {over_outcome:?}; at the bound: {at_bound_outcome:?}"
    ));
    assert_eq!(
        over_outcome,
        Err((RejectionReason::BodyTooLarge, String::new())),
        "one byte over 8 KiB is too large before it is parsed; see {}",
        log.location()
    );
    assert_eq!(
        at_bound_outcome,
        Err((RejectionReason::MalformedJson, String::new())),
        "8 KiB is within the bound, so the bytes are parsed; see {}",
        log.location()
    );
}

/// Member names of the boundary tests below: two 64-byte identifiers (the
/// longest the grammar allows) of ordinary words, so no detector trips them,
/// and two keys that bring the path to exactly 160 bytes or one past it.
const LONG_FIRST: &str = "remaining_requests_within_the_current_window_for_each_model_tier";
const LONG_SECOND: &str = "percentage_of_the_weekly_allowance_used_across_every_workspace_x";
const KEY_TO_160: &str = "seconds_until_the_window_reset";
const KEY_TO_161: &str = "seconds_until_the_window_resets";

/// The 160-byte bound of a field path is inclusive (spec § Field paths: "At
/// most 8 segments and 160 bytes in total"): the grammar accepts a path of
/// exactly 160 bytes and refuses one of 161 as too long, and the validator
/// accepts the 160-byte path in a report.
#[test]
fn test_bi1b_field_path_bound_is_160_bytes_inclusive() {
    let mut log = TestLog::create("test_bi1b_field_path_bound_is_160_bytes_inclusive");
    let at_bound = format!("{LONG_FIRST}.{LONG_SECOND}.{KEY_TO_160}");
    let over = format!("{LONG_FIRST}.{LONG_SECOND}.{KEY_TO_161}");
    assert_eq!(
        (at_bound.len(), over.len()),
        (MAX_FIELD_PATH_BYTES, MAX_FIELD_PATH_BYTES + 1)
    );
    log.line(format!(
        "160: {:?}; 161: {:?}",
        check_grammar(&at_bound),
        check_grammar(&over)
    ));
    assert_eq!(check_grammar(&at_bound), Ok(()), "see {}", log.location());
    assert_eq!(
        check_grammar(&over),
        Err(PathFault::TooLong),
        "see {}",
        log.location()
    );
    let accepted = common::validate_value(&common::example_with_path(&at_bound));
    log.line(format!(
        "validator on the 160-byte path: {:?}",
        accepted.as_ref().err()
    ));
    assert!(accepted.is_ok(), "see {}", log.location());
}

/// A pushed key counts its `.` separator against the 160-byte bound (spec
/// § Field paths, client-side collapsing rule 2: "A push that would exceed 8
/// segments or 160 bytes is dropped (a key is first tried as `*`)"). A key
/// that brings the path to exactly 160 bytes is kept by name; one byte more
/// and it becomes `*`, so the path never exceeds the bound.
#[test]
fn test_bi1b_field_path_push_counts_the_separator_against_the_bound() {
    let mut log =
        TestLog::create("test_bi1b_field_path_push_counts_the_separator_against_the_bound");
    let base = FieldPath::root().push_key(LONG_FIRST).push_key(LONG_SECOND);
    assert_eq!(base.as_string(), format!("{LONG_FIRST}.{LONG_SECOND}"));

    let fits = base.clone().push_key(KEY_TO_160);
    log.line(format!(
        "160-byte push: {} ({} bytes)",
        fits,
        fits.as_string().len()
    ));
    assert_eq!(
        fits.as_string(),
        format!("{LONG_FIRST}.{LONG_SECOND}.{KEY_TO_160}")
    );
    assert!(!fits.is_truncated());

    let collapsed = base.push_key(KEY_TO_161);
    log.line(format!(
        "161-byte push: {} ({} bytes)",
        collapsed,
        collapsed.as_string().len()
    ));
    assert_eq!(
        collapsed.as_string(),
        format!("{LONG_FIRST}.{LONG_SECOND}.*"),
        "the key that does not fit by name becomes `*`; see {}",
        log.location()
    );
    assert!(collapsed.as_string().len() <= MAX_FIELD_PATH_BYTES);
    assert!(
        !collapsed.is_truncated(),
        "`*` fitted, so nothing was dropped"
    );
}

/// `push_dynamic` reports truncation exactly when it drops the push (spec
/// § Field paths rule 2; `FieldPath::is_truncated`: "Whether a push was
/// dropped because the path was at its segment or byte bound"): a dynamic key
/// that fits is appended as `*` and leaves the path untruncated; at 8
/// segments it is dropped and the path names the deepest ancestor.
#[test]
fn test_bi1b_push_dynamic_truncates_only_at_the_bound() {
    let mut log = TestLog::create("test_bi1b_push_dynamic_truncates_only_at_the_bound");
    let models = FieldPath::root().push_key("models").push_dynamic();
    log.line(format!(
        "models.*: {models} truncated={}",
        models.is_truncated()
    ));
    assert_eq!(models.as_string(), "models.*");
    assert_eq!(models.segment_count(), 2);
    assert!(
        !models.is_truncated(),
        "the push fitted; see {}",
        log.location()
    );

    let full = (0..MAX_FIELD_PATH_SEGMENTS).fold(FieldPath::root(), |path, _| path.push_dynamic());
    assert_eq!(full.segment_count(), MAX_FIELD_PATH_SEGMENTS);
    assert!(
        !full.is_truncated(),
        "eight pushes fit; see {}",
        log.location()
    );
    let over = full.clone().push_dynamic();
    log.line(format!(
        "ninth push: {over} truncated={}",
        over.is_truncated()
    ));
    assert_eq!(
        over.as_string(),
        full.as_string(),
        "the ninth segment is dropped"
    );
    assert!(
        over.is_truncated(),
        "the dropped push is reported; see {}",
        log.location()
    );
}

/// A `FieldPath` converts into the string it renders (`From<FieldPath> for
/// String`, the same text as `as_string` and `Display`), which is what a
/// report's `changed_fields[].path` carries.
#[test]
fn test_bi1b_field_path_converts_to_its_rendered_string() {
    let mut log = TestLog::create("test_bi1b_field_path_converts_to_its_rendered_string");
    let path = FieldPath::root().push_key("limits").push_array().push_key("resets_at");
    let rendered = path.as_string();
    let converted: String = path.clone().into();
    log.line(format!(
        "as_string {rendered:?}, into {converted:?}, display {path}"
    ));
    assert_eq!(rendered, "limits[].resets_at");
    assert_eq!(converted, rendered, "see {}", log.location());
    assert_eq!(path.to_string(), rendered);
}
