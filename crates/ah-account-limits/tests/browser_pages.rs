// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The browser collector's page parsers (`ah_account_limits::browser_pages`;
//! `specs/Account-Limits-Dashboard.md` § Collectors, "Rank 4: browser pages"
//! and § Collector health, "Variant recognition"; milestone AL13, and AL50
//! of `milestones/2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org`).
//!
//! # Mocks
//!
//! None: the parsers are pure. The JSON fixtures are the bodies the
//! `ah-cred-test-server` browser pages serve (invented values in the shapes
//! the spec names); the DOM fixtures are the meters the usage runtime
//! extracts from those pages (`e2e_browser_collector_*` in `ah-cli` read the
//! same pages through a real browser).

use ah_account_limits::browser_pages::{
    BrowserService, DomMeter, PageReading, PageWindow, matching_page_variants, read_page,
};
use ah_account_limits::headers::parse_reset_time_ms;
use ah_account_limits::{
    FIVE_HOUR_LIMIT_API_SCOPE, FIVE_HOUR_LIMIT_PAGE_SCOPE, WindowKind, is_five_hour_limit_marker,
};
use ah_cred_test_server::browser_usage::{
    BROWSER_PAGE_MARKERS, CURSOR_CYCLE_END, FIVE_HOUR_RESET, WEEK_RESET, chatgpt_usage_json,
    claude_usage_json, claude_usage_json_limits_empty, claude_usage_json_limits_only,
    claude_usage_json_verified, cursor_usage_json, grok_rate_limits_json,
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
/// The windows' kinds, scopes, shares and resets, the 5-hour-limit marker
/// (AL48) left out: it is no window, and the JSON and DOM routes write it
/// under their own signals (asserted on its own).
fn summary(windows: &[PageWindow]) -> Vec<(WindowKind, String, Option<i64>, Option<i64>)> {
    let mut rows: Vec<_> = windows
        .iter()
        .filter(|window| !is_five_hour_limit_marker(window.window_kind, &window.scope))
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
            summary(&dom_windows).len(),
            meters.len(),
            "one window per meter, none summed"
        );
        // Milestone AL48: the claude.ai page draws its "Current session"
        // bar, so both routes carry a `present` 5-hour-limit marker, each
        // under its own signal; no other page carries one.
        let marker = |windows: &[PageWindow], scope: &str| {
            windows
                .iter()
                .find(|window| window.window_kind == WindowKind::Other && window.scope == scope)
                .and_then(|window| window.label.clone())
        };
        let (json_marker, dom_marker) = match service {
            BrowserService::Claude => (Some("present".to_string()), Some("present".to_string())),
            _ => (None, None),
        };
        assert_eq!(
            marker(&json_windows, FIVE_HOUR_LIMIT_API_SCOPE),
            json_marker,
            "{service:?}: JSON marker"
        );
        assert_eq!(
            marker(&dom_windows, FIVE_HOUR_LIMIT_PAGE_SCOPE),
            dom_marker,
            "{service:?}: DOM marker"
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

/// The 5-hour-limit marker a page's windows carry under `scope`, by its
/// verdict (milestone AL48); `None` when the page carried none.
fn page_marker(windows: &[PageWindow], scope: &str) -> Option<String> {
    windows
        .iter()
        .find(|window| window.window_kind == WindowKind::Other && window.scope == scope)
        .and_then(|window| window.label.clone())
}

/// Milestone AL48, signal (b): the claude.ai Settings > Usage page of a
/// verified account draws no "Current session" bar. Its DOM meters (the
/// fixture page's weekly and per-model meters, the session meter left out:
/// invented, modelled on the existing fixture) read as `absent`; a page that
/// drew only a per-model meter is no evidence; the page with the bar is
/// `present`. The weekly windows are recorded either way.
#[test]
fn test_al48_a_claude_page_without_its_current_session_bar_reads_as_no_five_hour_limit() {
    let full = dom_fixture(BrowserService::Claude);
    let verified: Vec<DomMeter> = full
        .iter()
        .filter(|meter| meter.label.as_deref() != Some("Current session"))
        .cloned()
        .collect();
    assert_eq!(verified.len(), full.len() - 1);
    let (variant, windows) =
        read_page(BrowserService::Claude, PageReading::Dom(&verified)).expect("reads");
    assert_eq!(variant, "claude_dom_meters_v1");
    assert_eq!(
        page_marker(&windows, FIVE_HOUR_LIMIT_PAGE_SCOPE).as_deref(),
        Some("absent")
    );
    assert!(
        !windows.iter().any(|window| window.window_kind == WindowKind::Rolling5h),
        "no 5-hour window is invented"
    );
    assert_eq!(
        summary(&windows).len(),
        verified.len(),
        "the weekly meters are kept"
    );

    // Only a per-model meter: the page did not draw the account's limits.
    let opus_only: Vec<DomMeter> = full
        .iter()
        .filter(|meter| meter.label.as_deref() == Some("Opus"))
        .cloned()
        .collect();
    let (_, windows) =
        read_page(BrowserService::Claude, PageReading::Dom(&opus_only)).expect("reads");
    assert_eq!(page_marker(&windows, FIVE_HOUR_LIMIT_PAGE_SCOPE), None);

    // The bar is drawn: still 5-hour limited.
    let (_, windows) = read_page(BrowserService::Claude, PageReading::Dom(&full)).expect("reads");
    assert_eq!(
        page_marker(&windows, FIVE_HOUR_LIMIT_PAGE_SCOPE).as_deref(),
        Some("present")
    );

    // Another provider's page carries no marker, whatever its meters.
    let (_, windows) = read_page(
        BrowserService::Chatgpt,
        PageReading::Dom(&dom_fixture(BrowserService::Chatgpt)[1..]),
    )
    .expect("reads");
    assert_eq!(page_marker(&windows, FIVE_HOUR_LIMIT_PAGE_SCOPE), None);
}

/// Milestone AL48, signal (b), partial evidence: a page whose session bar
/// is drawn with a length no window kind names (an invented `4 hours`
/// meter, read as an `other` window) has not shown that it lacks the bar,
/// so it is no evidence, never `absent`, beside its weekly meter.
#[test]
fn test_al48_a_claude_page_with_an_unclassified_meter_is_no_five_hour_evidence() {
    let full = dom_fixture(BrowserService::Claude);
    let mut meters: Vec<DomMeter> = full
        .iter()
        .filter(|meter| meter.label.as_deref() != Some("Current session"))
        .cloned()
        .collect();
    let mut odd = full
        .iter()
        .find(|meter| meter.label.as_deref() == Some("Current session"))
        .cloned()
        .expect("the fixture's session meter");
    odd.window_seconds = Some(json!(14_400));
    meters.push(odd);
    let (_, windows) = read_page(BrowserService::Claude, PageReading::Dom(&meters)).expect("reads");
    assert!(
        windows.iter().any(|window| window.window_kind == WindowKind::Other
            && !is_five_hour_limit_marker(window.window_kind, &window.scope)),
        "the odd meter is an `other` window: {windows:#?}"
    );
    assert_eq!(page_marker(&windows, FIVE_HOUR_LIMIT_PAGE_SCOPE), None);
}

/// Milestone AL48, signal (a) on the page's JSON route: `claude_json_v1`
/// recognises a usage JSON with `seven_day` and no `five_hour` (as a verified
/// account's may be), reads its weekly windows, and, when its `limits[]`
/// holds no `session` entry, carries the usage-API marker `absent`. Without
/// `limits[]` the same body is no evidence.
#[test]
fn test_al48_the_claude_json_route_reads_a_body_without_five_hour() {
    let verified = claude_usage_json_verified();
    let reading = PageReading::Json {
        body: &verified,
        now_ms: NOW_MS,
    };
    assert_eq!(
        matching_page_variants(BrowserService::Claude, reading),
        vec!["claude_json_v1"]
    );
    let (_, windows) = read_page(BrowserService::Claude, reading).expect("reads");
    assert_eq!(
        page_marker(&windows, FIVE_HOUR_LIMIT_API_SCOPE).as_deref(),
        Some("absent")
    );
    assert!(
        summary(&windows)
            .iter()
            .any(|(kind, scope, ..)| *kind == WindowKind::Weekly && scope.is_empty())
    );
    assert!(!summary(&windows).iter().any(|(kind, ..)| *kind == WindowKind::Rolling5h));

    // The same body without `limits[]`: the shape a body had before
    // `limits[]` existed, so it says nothing about the 5-hour limit.
    let mut partial = verified.clone();
    partial.as_object_mut().expect("an object").remove("limits");
    let (_, windows) = read_page(
        BrowserService::Claude,
        PageReading::Json {
            body: &partial,
            now_ms: NOW_MS,
        },
    )
    .expect("reads");
    assert_eq!(page_marker(&windows, FIVE_HOUR_LIMIT_API_SCOPE), None);
}

/// Milestone AL50: a claude.ai capture whose JSON carries its windows only in
/// `limits[]` (no `five_hour`, no `seven_day`) is `claude_json_v2`, read
/// through the body variant `v2` into `browser_page` windows of the JSON
/// route with the usage-API marker `present` (a `session` entry); the
/// unknown kind adds nothing. An empty `limits[]` is a successful read with
/// no window and no marker, never drift and never the DOM fallback.
#[test]
fn test_al50_the_claude_json_route_reads_a_limits_only_body() {
    use ah_account_limits::browser_pages::PageRoute;
    use ah_account_limits::headers::ObservedAccount;
    use ah_account_limits::{LimitProvider, LimitSource};

    let body = claude_usage_json_limits_only();
    let reading = PageReading::Json {
        body: &body,
        now_ms: NOW_MS,
    };
    assert_eq!(
        matching_page_variants(BrowserService::Claude, reading),
        vec!["claude_json_v2"]
    );
    let (variant, windows) = read_page(BrowserService::Claude, reading).expect("reads");
    assert_eq!(variant, "claude_json_v2");
    // The same windows as the page's other routes state (the fixture's
    // values), the scale kept.
    let meters = dom_fixture(BrowserService::Claude);
    let (_, dom_windows) =
        read_page(BrowserService::Claude, PageReading::Dom(&meters)).expect("reads");
    assert_eq!(summary(&windows), summary(&dom_windows));
    assert_eq!(
        page_marker(&windows, FIVE_HOUR_LIMIT_API_SCOPE).as_deref(),
        Some("present")
    );
    assert!(windows.iter().all(|window| window.route == PageRoute::Json));
    let account = ObservedAccount {
        account_id: "claude:fixture-al50".to_string(),
        agent: "claude".to_string(),
        limit_provider: LimitProvider::Anthropic,
    };
    for window in windows {
        let observation =
            window.into_observation(BrowserService::Claude, &account, "device-al50", NOW_MS);
        assert_eq!(observation.values.source, LimitSource::BrowserPage);
        assert_eq!(
            observation.values.source_detail.as_deref(),
            Some(BrowserService::Claude.source_detail(PageRoute::Json))
        );
    }

    // The empty `limits[]`: no subscription windows.
    let empty = claude_usage_json_limits_empty();
    let reading = PageReading::Json {
        body: &empty,
        now_ms: NOW_MS,
    };
    assert_eq!(
        matching_page_variants(BrowserService::Claude, reading),
        vec!["claude_json_v2"]
    );
    let (variant, windows) = read_page(BrowserService::Claude, reading).expect("not drift");
    assert_eq!(variant, "claude_json_v2");
    assert!(windows.is_empty(), "{windows:#?}");
}
