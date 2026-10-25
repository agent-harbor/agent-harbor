// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The browser collector's page parsers (`ah_account_limits::browser_pages`;
//! `specs/Account-Limits-Dashboard.md` § Collectors, "Rank 4: browser pages"
//! and § Collector health, "Variant recognition"; milestone AL13).
//!
//! # Mocks
//!
//! None: the parsers are pure. The JSON fixtures are the bodies the
//! `ah-cred-test-server` browser pages serve (invented values in the shapes
//! the spec names); the DOM fixtures are the meters the usage runtime
//! extracts from those pages (`e2e_browser_collector_*` in `ah-cli` read the
//! same pages through a real browser).

use ah_account_limits::WindowKind;
use ah_account_limits::browser_pages::{
    BrowserService, DomMeter, PageReading, PageWindow, matching_page_variants, read_page,
};
use ah_account_limits::headers::parse_reset_time_ms;
use ah_cred_test_server::browser_usage::{
    BROWSER_PAGE_MARKERS, CURSOR_CYCLE_END, FIVE_HOUR_RESET, WEEK_RESET, chatgpt_usage_json,
    claude_usage_json, cursor_usage_json, grok_rate_limits_json,
};
use serde_json::{Value, json};

const NOW_MS: i64 = 1_792_800_000_000;

fn meter(
    label: Option<&str>,
    used: &str,
    limit: Option<&str>,
    seconds: Option<&str>,
    reset: &str,
    text: &str,
) -> DomMeter {
    DomMeter {
        label: label.map(str::to_string),
        used: Some(json!(used)),
        limit: limit.map(|limit| json!(limit)),
        window_seconds: seconds.map(|seconds| json!(seconds)),
        reset_at: Some(reset.to_string()),
        text: Some(text.to_string()),
    }
}

/// The meters the runtime reads from each fixture page.
fn dom_fixture(service: BrowserService) -> Vec<DomMeter> {
    match service {
        BrowserService::Claude => vec![
            meter(
                Some("Current session"),
                "37",
                Some("100"),
                Some("18000"),
                FIVE_HOUR_RESET,
                "5-hour session resets soon",
            ),
            meter(
                Some("Weekly limit"),
                "12",
                Some("100"),
                Some("604800"),
                WEEK_RESET,
                "All models resets next week",
            ),
            meter(
                Some("Opus"),
                "5",
                Some("100"),
                Some("604800"),
                WEEK_RESET,
                "Opus only resets next week",
            ),
        ],
        BrowserService::Chatgpt => vec![
            meter(
                Some("5 hour usage limit"),
                "23",
                Some("100"),
                None,
                FIVE_HOUR_RESET,
                "later",
            ),
            meter(
                Some("Weekly usage limit"),
                "47",
                Some("100"),
                None,
                WEEK_RESET,
                "next week",
            ),
        ],
        BrowserService::Cursor => vec![
            meter(
                Some("gpt-4"),
                "120",
                Some("500"),
                None,
                CURSOR_CYCLE_END,
                "Monthly fast requests cycle end",
            ),
            meter(
                Some("gpt-3.5-turbo"),
                "4",
                None,
                None,
                CURSOR_CYCLE_END,
                "Monthly requests, no cap cycle end",
            ),
        ],
        BrowserService::Grok => Vec::new(),
    }
}

fn json_fixture(service: BrowserService) -> Value {
    match service {
        BrowserService::Claude => claude_usage_json(),
        BrowserService::Chatgpt => chatgpt_usage_json(),
        BrowserService::Cursor => cursor_usage_json(),
        BrowserService::Grok => grok_rate_limits_json(),
    }
}

/// What two readings of one page must agree on.
fn summary(windows: &[PageWindow]) -> Vec<(WindowKind, String, Option<i64>, Option<i64>)> {
    let mut rows: Vec<_> = windows
        .iter()
        .map(|window| {
            (
                window.window_kind,
                window.scope.clone(),
                window.used_percent.map(|percent| (percent * 100.0).round() as i64),
                window.reset_at_ms,
            )
        })
        .collect();
    rows.sort_by(|a, b| (a.0.as_str(), &a.1).cmp(&(b.0.as_str(), &b.1)));
    rows
}

/// Every known fixture of every page surface matches exactly one variant,
/// its own, and parses; the JSON route and the DOM fallback of a page read
/// the same windows (kinds, scopes, shares, resets), and no meter is summed
/// with another.
#[test]
fn test_every_known_browser_page_fixture_matches_exactly_one_variant() {
    for service in BrowserService::ALL.iter().copied() {
        let body = json_fixture(service);
        let json = PageReading::Json {
            body: &body,
            now_ms: NOW_MS,
        };
        let json_variant = format!("{}_json_v1", service.as_str());
        assert_eq!(
            matching_page_variants(service, json),
            vec![json_variant.as_str()]
        );
        let (variant, json_windows) = read_page(service, json).expect("the JSON reads");
        assert_eq!(variant, json_variant);
        assert!(!json_windows.is_empty(), "{service:?}: no window");

        let meters = dom_fixture(service);
        if meters.is_empty() {
            continue; // Grok has no DOM fallback.
        }
        let dom = PageReading::Dom(&meters);
        let dom_variant = format!("{}_dom_meters_v1", service.as_str());
        assert_eq!(
            matching_page_variants(service, dom),
            vec![dom_variant.as_str()]
        );
        let (_, dom_windows) = read_page(service, dom).expect("the DOM reads");
        // The DOM shows the plan windows; the JSON can hold more (credits).
        let json_summary = summary(&json_windows);
        for row in summary(&dom_windows) {
            assert!(
                json_summary.contains(&row),
                "{service:?}: DOM {row:?} not in JSON {json_summary:?}"
            );
        }
        assert_eq!(
            dom_windows.len(),
            meters.len(),
            "one window per meter, none summed"
        );
    }

    // The Claude page: the 5-hour, weekly and per-model weekly windows apart.
    let meters = dom_fixture(BrowserService::Claude);
    let (_, windows) = read_page(BrowserService::Claude, PageReading::Dom(&meters)).expect("reads");
    assert_eq!(
        summary(&windows),
        vec![
            (
                WindowKind::Rolling5h,
                String::new(),
                Some(3700),
                parse_reset_time_ms(FIVE_HOUR_RESET)
            ),
            (
                WindowKind::Weekly,
                String::new(),
                Some(1200),
                parse_reset_time_ms(WEEK_RESET)
            ),
            (
                WindowKind::Weekly,
                "opus".to_string(),
                Some(500),
                parse_reset_time_ms(WEEK_RESET)
            ),
        ]
    );
}

/// An unknown page layout (no meter), an unknown JSON shape and an
/// ambiguous meter list yield drift with `unknown_variant` or a field class
/// and no window; the errors name identifiers only, never a fixture value.
#[test]
fn test_unknown_browser_page_layouts_drift_with_no_window() {
    let unknown_json = json!({"usage_v9": {"meters": [{"name": "session", "pct": "42%",
        "owner": BROWSER_PAGE_MARKERS[0]}]}});
    let no_meters: Vec<DomMeter> = Vec::new();
    let unnamed = vec![DomMeter {
        used: Some(json!("42")),
        text: Some(BROWSER_PAGE_MARKERS[1].to_string()),
        ..DomMeter::default()
    }];
    for service in BrowserService::ALL.iter().copied() {
        for reading in [
            PageReading::Json {
                body: &unknown_json,
                now_ms: NOW_MS,
            },
            PageReading::Dom(&no_meters),
            PageReading::Dom(&unnamed),
        ] {
            let drift = read_page(service, reading).expect_err("an unknown layout drifts");
            assert_eq!(drift.error.error_class(), "unknown_variant", "{service:?}");
            assert_eq!(drift.surface, service.surface());
            let printed = format!("{drift} {drift:?}");
            for marker in BROWSER_PAGE_MARKERS {
                assert!(!printed.contains(marker), "an error quotes the page");
            }
        }
    }

    // A known variant with a member missing records no window at all, even
    // though the other windows parsed.
    let mut body = claude_usage_json();
    body["five_hour"]["utilization"] = json!("thirty-seven");
    let drift = read_page(
        BrowserService::Claude,
        PageReading::Json {
            body: &body,
            now_ms: NOW_MS,
        },
    )
    .expect_err("a known variant that does not parse");
    assert_eq!(drift.error.variant(), "claude_json_v1");
    let mut meters = dom_fixture(BrowserService::Chatgpt);
    meters[1].used = Some(json!("forty-seven"));
    let drift = read_page(BrowserService::Chatgpt, PageReading::Dom(&meters)).expect_err("drift");
    assert_eq!(drift.error.variant(), "chatgpt_dom_meters_v1");
    assert_eq!(drift.error.error_class(), "type_mismatch");
}

/// Milestone AL24: the runtime's `unknown_variant` answer (a JSON lookup of
/// an unknown shape) is a capture of its own, never the DOM fallback.
#[test]
fn test_the_runtime_s_unknown_variant_answer_is_a_capture_of_its_own() {
    use ah_account_limits::browser_pages::PageCapture;
    let capture: PageCapture =
        serde_json::from_value(json!({"outcome": "unknown_variant"})).expect("a known form");
    assert_eq!(capture, PageCapture::UnknownVariant);
}
