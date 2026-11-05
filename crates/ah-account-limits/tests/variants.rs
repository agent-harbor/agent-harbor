// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Variant recognition across every parser of an external shape
//! (`specs/Account-Limits-Dashboard.md` § Collector health, "Variant
//! recognition"; AL-AREQ9; milestone AL24 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Every surface of the account-limits subsystem is covered: the five usage
//! bodies (with the Code Assist collector's `loadCodeAssist` answer), the
//! three agent screens and the four browser pages. Each declared variant has
//! a known fixture, and the tests prove the spec's rules on them: exactly one
//! recogniser matches each fixture (rule 3), recognisers read no value (rule
//! 2), an unknown or ambiguous input is `unknown_variant` drift with
//! identifiers only, and a recognised input that does not parse in full
//! yields no window at all (rules 4 and 5).
//!
//! # Mocks
//!
//! None. The parsers are pure functions of the input; the fixtures are files
//! under `tests/fixtures/usage_bodies/` and `tests/fixtures/agent_screens/`
//! and the `ah-cred-test-server` browser page bodies, all invented values in
//! the shapes the parsers cite.
//!
//! @spec specs/Account-Limits-Dashboard.md

use std::collections::{BTreeMap, BTreeSet};

use ah_account_limits::bodies::{
    LOAD_CODE_ASSIST_VARIANT, UsageBody, UsageEndpoint, read_load_code_assist, read_usage_body,
};
use ah_account_limits::browser_pages::{
    BrowserService, DomMeter, PageReading, matching_page_variants, read_page,
};
use ah_account_limits::screens::{
    ScreenClock, ScreenInput, ScreenRoute, ScreenSurface, read_screen, surface_variant_ids,
};
use ah_account_limits::variants::{
    FieldClass, UNKNOWN_VARIANT, Variant, VariantError, matching_variants, read_variant,
};
use proptest::prelude::*;
use serde_json::{Value, json};

/// 2026-10-24T10:00:00Z, the screens' capture clock and the bodies' clock.
const NOW_MS: i64 = 1_792_836_000_000;

/// Invented identifiers seeded in the fixtures; no error may carry one.
const MARKERS: &[&str] = &[
    "fixture-org-al24-0001",
    "work-a@example.com",
    "account-fixture-al24-0001",
    "screen-fixture-al19@example.com",
    "Fixture Org AL19",
    "42%",
    "37%",
];

macro_rules! body {
    ($surface:literal, $file:literal) => {
        include_str!(concat!("fixtures/usage_bodies/", $surface, "/", $file))
    };
}

macro_rules! screen {
    ($agent:literal, $file:literal) => {
        include_str!(concat!("fixtures/agent_screens/", $agent, "/", $file))
    };
}

/// One input of a surface.
#[derive(Debug, Clone)]
enum Input {
    /// A usage body (or a `loadCodeAssist` answer) of an endpoint.
    Body(UsageEndpoint, Value),
    /// The text a screen route captured.
    Screen(ScreenRoute, String),
    /// A browser page's in-page JSON.
    PageJson(BrowserService, Value),
    /// A browser page's DOM meters.
    PageDom(BrowserService, Vec<DomMeter>),
}

impl Input {
    /// The registry surface the input belongs to.
    fn surface(&self) -> &'static str {
        match self {
            Input::Body(endpoint, _) => endpoint.surface(),
            Input::Screen(route, _) => route.surface().id(),
            Input::PageJson(service, _) | Input::PageDom(service, _) => service.surface(),
        }
    }

    /// The ids of every recogniser of the input's surface that matches it:
    /// for a body, the endpoint's variants and, for Code Assist, the
    /// `loadCodeAssist` answer's; for a page, the JSON and DOM variants; for
    /// a screen, the variants of the route that captured it. A screen surface
    /// spans routes that capture different things (Claude Code's print
    /// output and its TUI screen), and the collector reads each capture
    /// through its own route's list only, so that list is where exactly one
    /// must match. Across routes the sign-in variants share the agent's
    /// login hint (`p_signed_out_v1` and `tui_login_v1` both anchor on
    /// "Please run /login"), which is harmless: a capture is never read
    /// through another route's list.
    fn matching(&self) -> Vec<&'static str> {
        match self {
            Input::Body(endpoint, value) => {
                let body = UsageBody {
                    value: value.clone(),
                    now_ms: NOW_MS,
                };
                endpoint
                    .recognisers()
                    .into_iter()
                    .filter(|(_, recognise)| recognise(&body))
                    .map(|(id, _)| id)
                    .collect()
            }
            Input::Screen(route, text) => {
                let input = ScreenInput::new(text.clone(), ScreenClock::utc(NOW_MS));
                matching_variants(route.variants(), &input)
            }
            Input::PageJson(service, body) => matching_page_variants(
                *service,
                PageReading::Json {
                    body,
                    now_ms: NOW_MS,
                },
            ),
            Input::PageDom(service, meters) => {
                matching_page_variants(*service, PageReading::Dom(meters))
            }
        }
    }

    /// Read the input through its own route's variants: the variant id and
    /// how many windows it yielded, or the variant error.
    fn read(&self) -> Result<(&'static str, usize), VariantError> {
        match self {
            Input::Body(endpoint, value) => {
                let bytes = serde_json::to_vec(value).expect("a fixture serializes");
                let is_load = *endpoint == UsageEndpoint::GeminiRetrieveUserQuota
                    && !value.as_object().is_some_and(|members| {
                        members.contains_key("buckets") || members.is_empty()
                    });
                let result = if is_load {
                    read_load_code_assist(&bytes).map(|(id, _)| (id, 0))
                } else {
                    read_usage_body(*endpoint, &bytes, NOW_MS).map(|(id, w)| (id, w.len()))
                };
                result.map_err(|error| {
                    assert_eq!(error.surface(), endpoint.surface());
                    error.variant_error().clone()
                })
            }
            Input::Screen(route, text) => read_screen(
                *route,
                &ScreenInput::new(text.clone(), ScreenClock::utc(NOW_MS)),
            )
            .map(|read| (read.variant, 0)),
            Input::PageJson(service, body) => read_page(
                *service,
                PageReading::Json {
                    body,
                    now_ms: NOW_MS,
                },
            )
            .map(|(id, windows)| (id, windows.len()))
            .map_err(|drift| drift.error),
            Input::PageDom(service, meters) => read_page(*service, PageReading::Dom(meters))
                .map(|(id, windows)| (id, windows.len()))
                .map_err(|drift| drift.error),
        }
    }
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("a fixture is JSON")
}

fn meter(label: &str, used: &str, limit: Option<&str>, seconds: Option<&str>) -> DomMeter {
    DomMeter {
        label: Some(label.to_string()),
        used: Some(json!(used)),
        limit: limit.map(|limit| json!(limit)),
        window_seconds: seconds.map(|seconds| json!(seconds)),
        reset_at: Some("2026-10-24T15:00:00Z".to_string()),
        text: Some(format!("{label} resets later")),
    }
}

/// The DOM meters the usage runtime reads from each fixture page (invented
/// values; `tests/browser_pages.rs` reads the same layouts).
fn dom_fixture(service: BrowserService) -> Vec<DomMeter> {
    match service {
        BrowserService::Claude => vec![
            meter("Current session", "37", Some("100"), Some("18000")),
            meter("Weekly limit", "12", Some("100"), Some("604800")),
            meter("Opus", "5", Some("100"), Some("604800")),
        ],
        BrowserService::Chatgpt => vec![
            meter("5 hour usage limit", "23", Some("100"), None),
            meter("Weekly usage limit", "47", Some("100"), None),
        ],
        BrowserService::Cursor => vec![
            meter("gpt-4", "120", Some("500"), Some("2592000")),
            meter("gpt-3.5-turbo", "4", None, Some("2592000")),
        ],
        BrowserService::Grok => Vec::new(),
    }
}

/// Every known fixture: `(variant id, fixture name, input)`.
fn known_fixtures() -> Vec<(&'static str, &'static str, Input)> {
    use ScreenRoute::*;
    use UsageEndpoint::*;
    let screen = |route, text: &str| Input::Screen(route, text.to_string());
    let mut known = vec![
        (
            "v1",
            "anthropic v1",
            Input::Body(
                AnthropicOauthUsage,
                parse(body!("anthropic.oauth_usage", "v1.json")),
            ),
        ),
        // Milestone AL50: the limits-only body, with windows and empty.
        (
            "v2",
            "anthropic v2",
            Input::Body(
                AnthropicOauthUsage,
                parse(body!("anthropic.oauth_usage", "v2.json")),
            ),
        ),
        (
            "v2",
            "anthropic v2_empty",
            Input::Body(
                AnthropicOauthUsage,
                parse(body!("anthropic.oauth_usage", "v2_empty.json")),
            ),
        ),
        (
            "v1",
            "chatgpt v1",
            Input::Body(
                ChatgptWhamUsage,
                parse(body!("openai_chatgpt.wham_usage", "v1.json")),
            ),
        ),
        (
            "v1",
            "gemini v1",
            Input::Body(
                GeminiRetrieveUserQuota,
                parse(body!("google_code_assist.retrieve_user_quota", "v1.json")),
            ),
        ),
        (
            LOAD_CODE_ASSIST_VARIANT,
            "gemini loadCodeAssist v1",
            Input::Body(
                GeminiRetrieveUserQuota,
                parse(body!(
                    "google_code_assist.retrieve_user_quota",
                    "load_code_assist_v1.json"
                )),
            ),
        ),
        (
            "v1",
            "copilot v1",
            Input::Body(
                CopilotInternalUser,
                parse(body!("github_copilot.copilot_internal_user", "v1.json")),
            ),
        ),
        (
            "v1",
            "openrouter v1",
            Input::Body(OpenRouterKey, parse(body!("openrouter.key", "v1.json"))),
        ),
        (
            "v1",
            "deepseek v1",
            Input::Body(DeepSeekBalance, parse(body!("deepseek.balance", "v1.json"))),
        ),
        (
            "v1",
            "moonshot v1",
            Input::Body(MoonshotBalance, parse(body!("moonshot.balance", "v1.json"))),
        ),
        (
            "v1",
            "zai v1",
            Input::Body(ZaiQuotaLimit, parse(body!("zai.quota_limit", "v1.json"))),
        ),
        (
            "v1",
            "minimax v1",
            Input::Body(MinimaxRemains, parse(body!("minimax.remains", "v1.json"))),
        ),
        (
            "p_usage_v1",
            "claude p_usage_max",
            screen(ClaudePrintUsage, screen!("claude", "p_usage_max.txt")),
        ),
        (
            "p_no_usage_v1",
            "claude p_no_usage",
            screen(ClaudePrintUsage, screen!("claude", "p_no_usage.txt")),
        ),
        (
            "p_cost_only_v1",
            "claude p_cost_only",
            screen(ClaudePrintUsage, screen!("claude", "p_cost_only.txt")),
        ),
        (
            "p_signed_out_v1",
            "claude p_signed_out",
            screen(ClaudePrintUsage, screen!("claude", "p_signed_out.txt")),
        ),
        (
            "tui_usage_wide_v1",
            "claude tui_usage_wide",
            screen(ClaudeUsageScreen, screen!("claude", "tui_usage_wide.txt")),
        ),
        (
            "tui_login_v1",
            "claude tui_login",
            screen(ClaudeUsageScreen, screen!("claude", "tui_login.txt")),
        ),
        (
            "app_server_v2",
            "codex app_server_by_limit_id",
            screen(
                CodexAppServer,
                screen!("codex", "app_server_by_limit_id.json"),
            ),
        ),
        (
            "app_server_no_login",
            "codex app_server_no_login",
            screen(CodexAppServer, screen!("codex", "app_server_no_login.json")),
        ),
        (
            "app_server_api_key",
            "codex app_server_api_key",
            screen(CodexAppServer, screen!("codex", "app_server_api_key.json")),
        ),
        (
            "tui_status_v1",
            "codex tui_status",
            screen(CodexStatusScreen, screen!("codex", "tui_status.txt")),
        ),
        (
            "tui_sign_in_v1",
            "codex tui_sign_in",
            screen(CodexStatusScreen, screen!("codex", "tui_sign_in.txt")),
        ),
        (
            "tui_model_usage_v1",
            "gemini tui_model_usage",
            screen(GeminiModelScreen, screen!("gemini", "tui_model_usage.txt")),
        ),
        (
            "tui_model_no_usage_v1",
            "gemini tui_model_no_usage",
            screen(
                GeminiModelScreen,
                screen!("gemini", "tui_model_no_usage.txt"),
            ),
        ),
        (
            "tui_auth_v1",
            "gemini tui_auth",
            screen(GeminiModelScreen, screen!("gemini", "tui_auth.txt")),
        ),
    ];
    for service in BrowserService::ALL.iter().copied() {
        let (json_id, dom_id) = match service {
            BrowserService::Claude => ("claude_json_v1", Some("claude_dom_meters_v1")),
            BrowserService::Chatgpt => ("chatgpt_json_v1", Some("chatgpt_dom_meters_v1")),
            BrowserService::Cursor => ("cursor_json_v1", Some("cursor_dom_meters_v1")),
            BrowserService::Grok => ("grok_json_v1", None),
        };
        let body = match service {
            BrowserService::Claude => ah_cred_test_server::browser_usage::claude_usage_json(),
            BrowserService::Chatgpt => ah_cred_test_server::browser_usage::chatgpt_usage_json(),
            BrowserService::Cursor => ah_cred_test_server::browser_usage::cursor_usage_json(),
            BrowserService::Grok => ah_cred_test_server::browser_usage::grok_rate_limits_json(),
        };
        known.push((json_id, "page json", Input::PageJson(service, body)));
        // Milestone AL50: claude.ai's limits-only JSON, with windows and
        // empty.
        if service == BrowserService::Claude {
            known.push((
                "claude_json_v2",
                "page json limits only",
                Input::PageJson(
                    service,
                    ah_cred_test_server::browser_usage::claude_usage_json_limits_only(),
                ),
            ));
            known.push((
                "claude_json_v2",
                "page json limits empty",
                Input::PageJson(
                    service,
                    ah_cred_test_server::browser_usage::claude_usage_json_limits_empty(),
                ),
            ));
        }
        if let Some(dom_id) = dom_id {
            known.push((
                dom_id,
                "page dom",
                Input::PageDom(service, dom_fixture(service)),
            ));
        }
    }
    known
}

/// One input per surface (two for the Code Assist surface, one per call)
/// that no known variant recognises.
fn unknown_fixtures() -> Vec<(&'static str, Input)> {
    use ScreenRoute::*;
    use UsageEndpoint::*;
    let screen = |route, text: &str| Input::Screen(route, text.to_string());
    vec![
        (
            "anthropic unknown",
            Input::Body(
                AnthropicOauthUsage,
                parse(body!("anthropic.oauth_usage", "unknown.json")),
            ),
        ),
        (
            "chatgpt unknown",
            Input::Body(
                ChatgptWhamUsage,
                parse(body!("openai_chatgpt.wham_usage", "unknown.json")),
            ),
        ),
        (
            "gemini unknown",
            Input::Body(
                GeminiRetrieveUserQuota,
                parse(body!(
                    "google_code_assist.retrieve_user_quota",
                    "unknown.json"
                )),
            ),
        ),
        (
            "copilot unknown",
            Input::Body(
                CopilotInternalUser,
                parse(body!(
                    "github_copilot.copilot_internal_user",
                    "unknown.json"
                )),
            ),
        ),
        (
            "openrouter unknown",
            Input::Body(
                OpenRouterKey,
                parse(body!("openrouter.key", "unknown.json")),
            ),
        ),
        (
            "deepseek unknown",
            Input::Body(
                DeepSeekBalance,
                parse(body!("deepseek.balance", "unknown.json")),
            ),
        ),
        (
            "moonshot unknown",
            Input::Body(
                MoonshotBalance,
                parse(body!("moonshot.balance", "unknown.json")),
            ),
        ),
        (
            "zai unknown",
            Input::Body(
                ZaiQuotaLimit,
                parse(body!("zai.quota_limit", "unknown.json")),
            ),
        ),
        (
            "minimax unknown",
            Input::Body(
                MinimaxRemains,
                parse(body!("minimax.remains", "unknown.json")),
            ),
        ),
        (
            "claude p_unknown",
            screen(ClaudePrintUsage, screen!("claude", "p_unknown.txt")),
        ),
        (
            "codex app_server_unknown",
            screen(CodexAppServer, screen!("codex", "app_server_unknown.json")),
        ),
        (
            "gemini tui_model_unknown",
            screen(
                GeminiModelScreen,
                screen!("gemini", "tui_model_unknown.txt"),
            ),
        ),
        (
            "claude page unknown json",
            Input::PageJson(
                BrowserService::Claude,
                json!({"usage_v2": {"windows": [{"name": "session", "pct": "42%"}]},
                       "org": "fixture-org-al24-0001"}),
            ),
        ),
        (
            "chatgpt page unknown json",
            Input::PageJson(
                BrowserService::Chatgpt,
                json!({"plan": {"type": "pro"}, "email": "work-a@example.com"}),
            ),
        ),
        (
            "cursor page no meters",
            Input::PageDom(BrowserService::Cursor, Vec::new()),
        ),
        (
            "grok page unknown json",
            Input::PageJson(
                BrowserService::Grok,
                json!({"limits": [{"window": 7200, "left": 15}]}),
            ),
        ),
    ]
}

/// The surfaces of the account-limits subsystem with their declared variant
/// ids: every usage body, agent screen and browser page surface
/// (`ah_breakage_report`'s registry test proves these are the registered
/// ones).
fn declared_surfaces() -> BTreeMap<&'static str, Vec<&'static str>> {
    let mut surfaces = BTreeMap::new();
    for endpoint in UsageEndpoint::ALL {
        surfaces.insert(endpoint.surface(), endpoint.variant_ids());
    }
    for surface in ScreenSurface::ALL {
        surfaces.insert(surface.id(), surface_variant_ids(*surface));
    }
    for service in BrowserService::ALL {
        surfaces.insert(service.surface(), service.variant_ids());
    }
    surfaces
}

fn assert_no_marker(error: &impl std::fmt::Debug, shown: &str) {
    let text = format!("{shown} {error:?}");
    for marker in MARKERS {
        assert!(
            !text.contains(marker),
            "an error carried {marker:?}: {text}"
        );
    }
}

#[test]
fn test_every_known_variant_fixture_matches_exactly_one_recogniser() {
    let declared = declared_surfaces();
    // Vacuity guard: at least one variant per surface of the subsystem.
    assert_eq!(
        declared.len(),
        UsageEndpoint::ALL.len() + ScreenSurface::ALL.len() + BrowserService::ALL.len()
    );
    let known = known_fixtures();
    let mut covered: BTreeMap<&'static str, BTreeSet<&'static str>> = BTreeMap::new();
    for (variant, name, input) in &known {
        let surface = input.surface();
        assert!(
            declared[surface].contains(variant),
            "{name}: {variant} is not a declared variant of {surface}"
        );
        assert_eq!(
            input.matching(),
            vec![*variant],
            "{name}: exactly one recogniser of {surface}, its own"
        );
        let (read, _) = input.read().unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(read, *variant, "{name}");
        covered.entry(surface).or_default().insert(variant);
    }
    // Every declared variant of every surface has a fixture.
    for (surface, ids) in &declared {
        assert!(!ids.is_empty(), "{surface} declares no variant");
        let ids: BTreeSet<&'static str> = ids.iter().copied().collect();
        assert_eq!(
            covered.get(surface),
            Some(&ids),
            "{surface}: every declared variant has a known fixture"
        );
    }
}

/// A fixture no variant knows is `unknown_variant` drift with no window and
/// identifiers only, on every surface.
#[test]
fn test_unknown_variant_fixtures_drift_with_ids_only_and_no_window() {
    let unknown = unknown_fixtures();
    // Vacuity guard: an unknown fixture per kind of surface, every body
    // surface among them.
    for endpoint in UsageEndpoint::ALL {
        assert!(
            unknown.iter().any(|(_, input)| input.surface() == endpoint.surface()),
            "{} has an unknown fixture",
            endpoint.surface()
        );
    }
    for (name, input) in &unknown {
        assert!(input.matching().is_empty(), "{name}: no recogniser matches");
        let error = input.read().expect_err(name);
        assert_eq!(
            error,
            VariantError::UnknownVariant {
                matched: Vec::new()
            },
            "{name}"
        );
        assert_eq!(error.error_class(), "unknown_variant");
        assert_eq!(error.variant(), UNKNOWN_VARIANT);
        assert_no_marker(&error, &error.to_string());
    }
    // Not JSON at all is unknown too, never a guess.
    for endpoint in UsageEndpoint::ALL {
        let error = read_usage_body(*endpoint, b"<html>fixture-org-al24-0001</html>", NOW_MS)
            .expect_err("not JSON");
        assert_eq!(error.error_class(), "unknown_variant");
        assert_no_marker(&error, &error.to_string());
    }
}

/// An input that carries the anchors of two variants is refused, never
/// resolved by the order of the list (rule 3).
#[test]
fn test_an_ambiguous_fixture_is_unknown_variant_drift() {
    // A real list: Claude Code's print route, a screen with the anchors of
    // the no-usage and the signed-out variants.
    let ambiguous = Input::Screen(
        ScreenRoute::ClaudePrintUsage,
        screen!("claude", "p_ambiguous.txt").to_string(),
    );
    assert_eq!(
        ambiguous.matching(),
        vec!["p_no_usage_v1", "p_signed_out_v1"]
    );
    assert_eq!(
        ambiguous.read(),
        Err(VariantError::UnknownVariant {
            matched: vec!["p_no_usage_v1", "p_signed_out_v1"]
        })
    );
    // A body: a provider canary added as `v9` whose recogniser overlaps
    // `v1`'s. Both match the v1 fixture, so the body reads as nothing.
    let v1 = &UsageEndpoint::AnthropicOauthUsage.variants()[0];
    let with_canary = [
        Variant {
            id: v1.id,
            recognise: v1.recognise,
            parse: v1.parse,
        },
        Variant {
            id: "v9",
            recognise: v1.recognise,
            parse: v1.parse,
        },
    ];
    let body = UsageBody {
        value: parse(body!("anthropic.oauth_usage", "v1.json")),
        now_ms: NOW_MS,
    };
    let error = read_variant(&with_canary, &body).expect_err("ambiguous");
    assert_eq!(
        error,
        VariantError::UnknownVariant {
            matched: vec!["v1", "v9"]
        }
    );
    assert_eq!(error.error_class(), "unknown_variant");
    assert_no_marker(&error, &error.to_string());
}

/// Remove the member at `path` (object keys and array indexes) of `value`.
fn remove(value: &mut Value, path: &[&str]) {
    let (last, parents) = path.split_last().expect("a path");
    let mut node = value;
    for step in parents {
        node = match node {
            Value::Array(items) => &mut items[step.parse::<usize>().expect("an index")],
            other => other.get_mut(*step).expect("the fixture has the member"),
        };
    }
    node.as_object_mut()
        .expect("an object")
        .remove(*last)
        .expect("the member exists");
}

/// Set the member at `path` of `value` to `replacement`.
fn set(value: &mut Value, path: &[&str], replacement: Value) {
    let mut node = value;
    for step in path {
        node = match node {
            Value::Array(items) => &mut items[step.parse::<usize>().expect("an index")],
            other => other.get_mut(*step).expect("the fixture has the member"),
        };
    }
    *node = replacement;
}

#[test]
fn test_drift_in_a_known_variant_records_no_partial_window() {
    use UsageEndpoint::*;
    // Each v1 fixture, how many windows it yields intact, and one window's
    // member removed. Code Assist's buckets have no required member (Gemini
    // CLI skips a bucket without `modelId` or `remainingFraction`, and so do
    // we), so its broken window carries a mistyped member instead.
    // `(endpoint, v1 fixture, windows intact, member path, replacement (none:
    // removed), the field class)`.
    type Case = (
        UsageEndpoint,
        Value,
        usize,
        Vec<&'static str>,
        Option<Value>,
        FieldClass,
    );
    let cases: Vec<Case> = vec![
        (
            AnthropicOauthUsage,
            parse(body!("anthropic.oauth_usage", "v1.json")),
            // Six windows and the 5-hour-limit marker (AL48).
            7,
            vec!["limits", "0", "percent"],
            None,
            FieldClass::MissingField,
        ),
        (
            ChatgptWhamUsage,
            parse(body!("openai_chatgpt.wham_usage", "v1.json")),
            4,
            vec!["rate_limit", "secondary_window", "used_percent"],
            None,
            FieldClass::MissingField,
        ),
        (
            GeminiRetrieveUserQuota,
            parse(body!("google_code_assist.retrieve_user_quota", "v1.json")),
            3,
            vec!["buckets", "0", "remainingAmount"],
            Some(json!("many")),
            FieldClass::TypeMismatch,
        ),
        (
            CopilotInternalUser,
            parse(body!("github_copilot.copilot_internal_user", "v1.json")),
            3,
            vec![
                "quota_snapshots",
                "premium_interactions",
                "percent_remaining",
            ],
            None,
            FieldClass::MissingField,
        ),
        (
            OpenRouterKey,
            parse(body!("openrouter.key", "v1.json")),
            5,
            vec!["data", "free_model_daily_requests", "limit"],
            None,
            FieldClass::MissingField,
        ),
        (
            DeepSeekBalance,
            parse(body!("deepseek.balance", "v1.json")),
            2,
            vec!["balance_infos", "1", "total_balance"],
            None,
            FieldClass::MissingField,
        ),
        (
            MoonshotBalance,
            parse(body!("moonshot.balance", "v1.json")),
            1,
            vec!["data", "voucher_balance"],
            Some(json!(-1.0)),
            FieldClass::OutOfRange,
        ),
        (
            ZaiQuotaLimit,
            parse(body!("zai.quota_limit", "v1.json")),
            3,
            vec!["data", "limits", "2", "percentage"],
            None,
            FieldClass::MissingField,
        ),
        (
            MinimaxRemains,
            parse(body!("minimax.remains", "v1.json")),
            2,
            vec!["model_remains", "1", "end_time"],
            None,
            FieldClass::MissingField,
        ),
    ];
    assert_eq!(cases.len(), UsageEndpoint::ALL.len(), "every endpoint");
    for (endpoint, intact, windows, path, replacement, class) in cases {
        // Negative control: the intact fixture yields every window.
        let bytes = serde_json::to_vec(&intact).expect("serialize");
        let (variant, read) = read_usage_body(endpoint, &bytes, NOW_MS).expect("intact parses");
        assert_eq!(variant, "v1");
        assert_eq!(read.len(), windows, "{endpoint:?}: {read:#?}");

        let mut broken = intact.clone();
        match replacement {
            Some(value) => set(&mut broken, &path, value),
            None => remove(&mut broken, &path),
        }
        let bytes = serde_json::to_vec(&broken).expect("serialize");
        let result = endpoint.read(&bytes, NOW_MS);
        let drift = result.as_ref().expect_err("the other windows parsed, none is returned");
        assert_eq!(drift.surface(), endpoint.surface());
        assert!(
            matches!(
                drift.variant_error(),
                VariantError::Parse { variant: "v1", class: got, field: Some(_) } if *got == class
            ),
            "{endpoint:?}: the recognised variant, the class and the member that failed: {drift:?}"
        );
        let error = result.expect_err("drift");
        assert_eq!(error.variant(), "v1");
        assert_eq!(error.error_class(), class.as_str());
        assert_no_marker(&error, &error.to_string());
    }
}

/// A small deterministic generator for the value replacements.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64* (Vigna, <https://vigna.di.unimi.it/ftp/papers/xorshift.pdf>).
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    fn word(&mut self) -> String {
        let length = 1 + self.below(16) as usize;
        (0..length).map(|_| (b'a' + self.below(26) as u8) as char).collect()
    }
}

/// `value` with every number, string and boolean replaced by another value
/// of the same type; the members and array lengths are kept. With
/// `strings` false, strings are kept (a structured screen's error message is
/// a fixed label, not a value).
fn replace_values(value: &Value, rng: &mut Rng, strings: bool) -> Value {
    match value {
        Value::Null => Value::Null,
        Value::Bool(_) => Value::Bool(rng.below(2) == 0),
        Value::Number(number) => {
            if number.is_f64() {
                json!(rng.below(100_000) as f64 / 7.0)
            } else {
                json!(rng.below(1_000_000))
            }
        }
        Value::String(text) if strings => {
            // Timestamps stay timestamps of another time, other text
            // becomes other text.
            if text.len() >= 10 && text.as_bytes()[4] == b'-' {
                Value::String(format!(
                    "20{:02}-{:02}-{:02}T{:02}:00:00Z",
                    rng.below(90) + 10,
                    rng.below(12) + 1,
                    rng.below(28) + 1,
                    rng.below(24)
                ))
            } else {
                Value::String(rng.word())
            }
        }
        Value::String(text) => Value::String(text.clone()),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| replace_values(item, rng, strings)).collect())
        }
        Value::Object(members) => Value::Object(
            members
                .iter()
                .map(|(key, member)| (key.clone(), replace_values(member, rng, strings)))
                .collect(),
        ),
    }
}

/// A screen with every percentage replaced by another percentage (the
/// screens' values; their labels, which may hold digits such as `5h limit`,
/// are anchors and stay).
fn replace_percentages(text: &str, rng: &mut Rng) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index].is_ascii_digit() {
            let start = index;
            while index < chars.len() && chars[index].is_ascii_digit() {
                index += 1;
            }
            if chars.get(index) == Some(&'%') {
                out.push_str(&rng.below(101).to_string());
            } else {
                out.extend(&chars[start..index]);
            }
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

fn replace_meter(meter: &DomMeter, rng: &mut Rng) -> DomMeter {
    let number = |rng: &mut Rng, present: &Option<Value>| {
        present.as_ref().map(|_| json!(rng.below(1_000).to_string()))
    };
    DomMeter {
        label: meter.label.as_ref().map(|_| rng.word()),
        used: number(rng, &meter.used),
        limit: number(rng, &meter.limit),
        window_seconds: number(rng, &meter.window_seconds),
        reset_at: meter.reset_at.as_ref().map(|_| rng.word()),
        text: meter.text.as_ref().map(|_| rng.word()),
    }
}

/// `input` with its values replaced (see the helpers).
fn with_values_replaced(input: &Input, rng: &mut Rng) -> Input {
    match input {
        Input::Body(endpoint, value) => Input::Body(*endpoint, replace_values(value, rng, true)),
        Input::Screen(route, text) => match serde_json::from_str::<Value>(text.trim()) {
            Ok(answer) => Input::Screen(
                *route,
                serde_json::to_string(&replace_values(&answer, rng, false)).expect("serialize"),
            ),
            Err(_) => Input::Screen(*route, replace_percentages(text, rng)),
        },
        Input::PageJson(service, body) => {
            Input::PageJson(*service, replace_values(body, rng, true))
        }
        Input::PageDom(service, meters) => Input::PageDom(
            *service,
            meters.iter().map(|meter| replace_meter(meter, rng)).collect(),
        ),
    }
}

proptest! {
    // No regression file: the generator is a seed, and a failure prints it.
    #![proptest_config(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Rule 2: recognisers look at anchors only. Replacing every value of a
    /// known fixture (numbers, strings, timestamps, booleans; a screen's
    /// percentages) by another value of the same type never changes which
    /// variant is recognised, though the reading may then fail to parse.
    #[test]
    fn test_recognisers_read_no_values(seed in 1u64..u64::MAX) {
        let mut rng = Rng(seed);
        for (variant, name, input) in known_fixtures() {
            let replaced = with_values_replaced(&input, &mut rng);
            prop_assert_eq!(replaced.matching(), vec![variant], "{} (seed {})", name, seed);
        }
    }
}

/// Milestone AL50: the Anthropic body (`v1`, `v2`) and the claude.ai page
/// JSON (`claude_json_v1`, `claude_json_v2`) each read a fixture through
/// exactly one variant of their surface. The `v2` anchors exclude `v1`'s, so
/// a body with `five_hour` (or `seven_day`) and a `limits[]` stays `v1`.
#[test]
fn test_al50_every_anthropic_fixture_matches_exactly_one_variant() {
    use ah_cred_test_server::browser_usage::{
        claude_usage_json, claude_usage_json_limits_empty, claude_usage_json_limits_only,
        claude_usage_json_verified,
    };
    let anthropic = UsageEndpoint::AnthropicOauthUsage;
    let claude = BrowserService::Claude;
    assert_eq!(anthropic.variant_ids(), vec!["v1", "v2"]);
    assert_eq!(
        claude.variant_ids(),
        vec!["claude_json_v1", "claude_json_v2", "claude_dom_meters_v1"]
    );
    // The mixed case: `five_hour` and a `limits[]` with only `v2` kinds.
    let mut mixed = parse(body!("anthropic.oauth_usage", "v2.json"));
    mixed["five_hour"] = json!({"utilization": 3.0, "resets_at": null});
    let cases = [
        (
            "v1",
            Input::Body(anthropic, parse(body!("anthropic.oauth_usage", "v1.json"))),
        ),
        ("v1", Input::Body(anthropic, mixed.clone())),
        (
            "v2",
            Input::Body(anthropic, parse(body!("anthropic.oauth_usage", "v2.json"))),
        ),
        (
            "v2",
            Input::Body(
                anthropic,
                parse(body!("anthropic.oauth_usage", "v2_empty.json")),
            ),
        ),
        (
            "claude_json_v1",
            Input::PageJson(claude, claude_usage_json()),
        ),
        (
            "claude_json_v1",
            Input::PageJson(claude, claude_usage_json_verified()),
        ),
        ("claude_json_v1", Input::PageJson(claude, mixed)),
        (
            "claude_json_v2",
            Input::PageJson(claude, claude_usage_json_limits_only()),
        ),
        (
            "claude_json_v2",
            Input::PageJson(claude, claude_usage_json_limits_empty()),
        ),
    ];
    for (variant, input) in &cases {
        assert_eq!(input.matching(), vec![*variant], "{input:?}");
        let (read, _) = input.read().unwrap_or_else(|error| panic!("{input:?}: {error}"));
        assert_eq!(read, *variant);
    }
    // Neither anchor set: no `limits` array (or not an array) is unknown.
    for body in [json!({"limits": {"session": 1}}), json!({"invented": []})] {
        assert!(
            Input::Body(anthropic, body.clone()).matching().is_empty(),
            "{body}"
        );
        assert!(
            Input::PageJson(claude, body.clone()).matching().is_empty(),
            "{body}"
        );
    }
}
