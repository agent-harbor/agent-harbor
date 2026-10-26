// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The privacy test prints its leak counts (never a marker) to the test output.
#![allow(clippy::disallowed_methods)]

//! The agent-screen parsers (`specs/Account-Limits-Dashboard.md` § "Rank 3,
//! active: the agents' own usage screens" and § Variant recognition;
//! milestone AL19 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Every input is a fixture under `tests/fixtures/agent_screens/`: invented
//! screens shaped like what `claude -p /usage` prints, what the Codex app
//! server answers to `account/rateLimits/read`, and the text grids of Claude
//! Code `/usage`, Codex `/status` and Gemini CLI `/model` (each cited in its
//! parser). No mock: the parsers are pure functions of the text and a clock,
//! and these tests call them directly.
//!
//! @spec specs/Account-Limits-Dashboard.md

use ah_account_limits::model::{ResetBasis, WindowKind};
use ah_account_limits::screens::{
    ScreenClock, ScreenInput, ScreenRoute, ScreenState, ScreenSurface, read_screen,
    surface_variant_ids,
};
use ah_account_limits::variants::{VariantError, matching_variants};

/// 2026-10-24T10:00:00Z, when every fixture was "captured".
const NOW_MS: i64 = 1_792_836_000_000;
const HOUR_MS: i64 = 3_600_000;
/// 2026-10-24T15:00:00Z.
const TODAY_1500: i64 = NOW_MS + 5 * HOUR_MS;
/// 2026-10-24T13:30:00Z.
const TODAY_1330: i64 = NOW_MS + 7 * HOUR_MS / 2;
/// 2026-10-30T09:00:00Z.
const OCT_30_0900: i64 = 1_793_350_800_000;

/// The seeded markers: an invented email, organization and account id that
/// some fixtures show, and that no outcome may carry.
const IDENTITY_MARKERS: &[&str] = &[
    "screen-fixture-al19@example.com",
    "Fixture Org AL19",
    "account-fixture-al19-0001",
];

/// What a known fixture must read as.
#[derive(Debug)]
enum Expect {
    /// These windows, in order: kind, scope, used percent, reset.
    Windows(
        &'static [(WindowKind, &'static str, f64, Option<i64>)],
        Option<&'static str>,
    ),
    SignedOut,
    NoReading,
    NoPlanUsage,
}

struct Known {
    route: ScreenRoute,
    name: &'static str,
    text: &'static str,
    variant: &'static str,
    expect: Expect,
}

macro_rules! fixture {
    ($agent:literal, $file:literal) => {
        (
            $file,
            include_str!(concat!("fixtures/agent_screens/", $agent, "/", $file)),
        )
    };
}

fn known_fixtures() -> Vec<Known> {
    use ScreenRoute::*;
    use WindowKind::*;
    let known = |route, (name, text), variant, expect| Known {
        route,
        name,
        text,
        variant,
        expect,
    };
    vec![
        known(
            ClaudePrintUsage,
            fixture!("claude", "p_usage_max.txt"),
            "p_usage_v1",
            Expect::Windows(
                &[
                    (Rolling5h, "", 37.0, Some(TODAY_1500)),
                    (Weekly, "", 12.0, Some(OCT_30_0900)),
                    (Weekly, "sonnet", 5.0, Some(OCT_30_0900)),
                    (Weekly, "opus", 61.0, Some(OCT_30_0900 + HOUR_MS / 2)),
                ],
                None,
            ),
        ),
        known(
            ClaudePrintUsage,
            fixture!("claude", "p_usage_pro_next_year.txt"),
            "p_usage_v1",
            Expect::Windows(
                &[
                    (Rolling5h, "", 4.0, Some(TODAY_1500 + HOUR_MS / 2)),
                    // 2027-01-02T09:00:00Z.
                    (Weekly, "", 29.0, Some(1_798_880_400_000)),
                ],
                None,
            ),
        ),
        known(
            ClaudePrintUsage,
            fixture!("claude", "p_no_usage.txt"),
            "p_no_usage_v1",
            Expect::NoReading,
        ),
        known(
            ClaudePrintUsage,
            fixture!("claude", "p_cost_only.txt"),
            "p_cost_only_v1",
            Expect::NoPlanUsage,
        ),
        known(
            ClaudePrintUsage,
            fixture!("claude", "p_signed_out.txt"),
            "p_signed_out_v1",
            Expect::SignedOut,
        ),
        known(
            ClaudeUsageScreen,
            fixture!("claude", "tui_usage_wide.txt"),
            "tui_usage_wide_v1",
            Expect::Windows(
                &[
                    (Rolling5h, "", 37.0, Some(TODAY_1500)),
                    (Weekly, "", 12.0, Some(OCT_30_0900)),
                    (Weekly, "sonnet", 5.0, Some(OCT_30_0900)),
                ],
                None,
            ),
        ),
        known(
            ClaudeUsageScreen,
            fixture!("claude", "tui_login.txt"),
            "tui_login_v1",
            Expect::SignedOut,
        ),
        known(
            CodexAppServer,
            fixture!("codex", "app_server_by_limit_id.json"),
            "app_server_v2",
            Expect::Windows(
                &[
                    (Rolling5h, "", 23.0, Some(TODAY_1500)),
                    (Weekly, "", 47.0, Some(OCT_30_0900)),
                    (Rolling5h, "codex_other", 8.0, Some(TODAY_1500)),
                ],
                Some("pro"),
            ),
        ),
        known(
            CodexAppServer,
            fixture!("codex", "app_server_single.json"),
            "app_server_v2",
            Expect::Windows(
                &[
                    (Rolling5h, "", 91.0, Some(TODAY_1330)),
                    (Weekly, "", 40.0, None),
                ],
                Some("plus"),
            ),
        ),
        known(
            CodexAppServer,
            fixture!("codex", "app_server_no_login.json"),
            "app_server_no_login",
            Expect::SignedOut,
        ),
        known(
            CodexAppServer,
            fixture!("codex", "app_server_api_key.json"),
            "app_server_api_key",
            Expect::NoPlanUsage,
        ),
        known(
            CodexStatusScreen,
            fixture!("codex", "tui_status.txt"),
            "tui_status_v1",
            Expect::Windows(
                &[
                    (Rolling5h, "", 45.0, Some(TODAY_1500)),
                    (Weekly, "", 30.0, Some(OCT_30_0900)),
                ],
                None,
            ),
        ),
        known(
            CodexStatusScreen,
            fixture!("codex", "tui_status_12h.txt"),
            "tui_status_v1",
            Expect::Windows(
                &[
                    (Rolling5h, "", 91.0, Some(TODAY_1330)),
                    (Weekly, "", 40.0, Some(OCT_30_0900)),
                ],
                None,
            ),
        ),
        known(
            CodexStatusScreen,
            fixture!("codex", "tui_status_no_data.txt"),
            "tui_status_v1",
            Expect::NoReading,
        ),
        known(
            CodexStatusScreen,
            fixture!("codex", "tui_sign_in.txt"),
            "tui_sign_in_v1",
            Expect::SignedOut,
        ),
        known(
            GeminiModelScreen,
            fixture!("gemini", "tui_model_usage.txt"),
            "tui_model_usage_v1",
            Expect::Windows(
                &[
                    (Other, "pro", 25.0, Some(TODAY_1330)),
                    (Other, "flash", 3.0, Some(TODAY_1330)),
                    (Other, "flash_lite", 0.0, None),
                ],
                None,
            ),
        ),
        known(
            GeminiModelScreen,
            fixture!("gemini", "tui_model_no_usage.txt"),
            "tui_model_no_usage_v1",
            Expect::NoReading,
        ),
        known(
            GeminiModelScreen,
            fixture!("gemini", "tui_auth.txt"),
            "tui_auth_v1",
            Expect::SignedOut,
        ),
    ]
}

/// Screens no variant knows: a changed layout of each surface, and (the
/// negative control) the screen of an unrelated command.
fn unknown_fixtures() -> Vec<(ScreenRoute, &'static str, &'static str)> {
    use ScreenRoute::*;
    let unknown = |route, (name, text)| (route, name, text);
    vec![
        unknown(ClaudePrintUsage, fixture!("claude", "p_unknown.txt")),
        unknown(ClaudeUsageScreen, fixture!("claude", "tui_unknown.txt")),
        unknown(CodexAppServer, fixture!("codex", "app_server_unknown.json")),
        unknown(
            CodexStatusScreen,
            fixture!("codex", "tui_status_unknown.txt"),
        ),
        unknown(
            GeminiModelScreen,
            fixture!("gemini", "tui_model_unknown.txt"),
        ),
        // Unrelated commands.
        unknown(ClaudeUsageScreen, fixture!("claude", "tui_help.txt")),
        unknown(
            CodexAppServer,
            fixture!("codex", "app_server_other_method.json"),
        ),
        unknown(CodexStatusScreen, fixture!("codex", "tui_model_picker.txt")),
        unknown(
            GeminiModelScreen,
            fixture!("gemini", "tui_stats_session.txt"),
        ),
    ]
}

fn utc(text: &str) -> ScreenInput {
    ScreenInput::new(text, ScreenClock::utc(NOW_MS))
}

#[test]
fn test_agent_screen_parsers_read_every_known_variant() {
    let known = known_fixtures();
    // Vacuity guard: each agent has fixtures, and every declared variant of
    // every surface is exercised by at least one of them.
    for surface in ScreenSurface::ALL {
        let routes = surface.routes();
        assert!(
            known.iter().any(|fixture| routes.contains(&fixture.route)),
            "{surface:?} has no fixture"
        );
        for id in surface_variant_ids(*surface) {
            assert!(
                known
                    .iter()
                    .any(|fixture| fixture.variant == id && routes.contains(&fixture.route)),
                "variant {id} of {surface:?} has no fixture"
            );
        }
    }

    for fixture in &known {
        let input = utc(fixture.text);
        // Exactly one recogniser matches each known fixture (rule 3).
        assert_eq!(
            matching_variants(fixture.route.variants(), &input),
            vec![fixture.variant],
            "{}",
            fixture.name
        );
        let read = read_screen(fixture.route, &input)
            .unwrap_or_else(|error| panic!("{}: {error:?}", fixture.name));
        assert_eq!(read.variant, fixture.variant, "{}", fixture.name);
        match (&fixture.expect, &read.state) {
            (Expect::Windows(expected, expected_plan), ScreenState::Reading { windows, plan }) => {
                assert!(
                    !windows.is_empty(),
                    "{}: a known fixture yields a window",
                    fixture.name
                );
                let actual: Vec<(WindowKind, &str, f64, Option<i64>)> = windows
                    .iter()
                    .map(|window| {
                        (
                            window.window_kind,
                            window.scope.as_str(),
                            window.used_percent,
                            window.reset_at_ms,
                        )
                    })
                    .collect();
                assert_eq!(actual, expected.to_vec(), "{}", fixture.name);
                assert_eq!(plan.as_deref(), *expected_plan, "{}", fixture.name);
            }
            (Expect::SignedOut, ScreenState::SignedOut)
            | (Expect::NoReading, ScreenState::NoReading)
            | (Expect::NoPlanUsage, ScreenState::NoPlanUsage) => {}
            (expected, actual) => {
                panic!("{}: expected {expected:?}, read {actual:?}", fixture.name)
            }
        }
    }

    // Gemini's duration is relative to the capture; the clock times of the
    // other screens are absolute.
    let gemini = read_screen(
        ScreenRoute::GeminiModelScreen,
        &utc(include_str!(
            "fixtures/agent_screens/gemini/tui_model_usage.txt"
        )),
    )
    .expect("gemini");
    let ScreenState::Reading { windows, .. } = gemini.state else {
        panic!("gemini reads windows");
    };
    assert_eq!(windows[0].reset_basis, ResetBasis::Relative);
    assert_eq!(windows[0].label.as_deref(), Some("Pro"));

    // Unknown screens and the screens of unrelated commands: Drift with
    // `unknown_variant` and no window (negative control).
    let unknown = unknown_fixtures();
    assert!(!unknown.is_empty());
    for (route, name, text) in unknown {
        let error = read_screen(route, &utc(text)).expect_err(name);
        assert_eq!(error.error_class(), "unknown_variant", "{name}");
        assert_eq!(error.variant(), "unknown", "{name}");
    }

    // A recognised layout whose row changed: Drift with the field class and
    // the variant, still no window.
    let changed = read_screen(
        ScreenRoute::GeminiModelScreen,
        &utc(include_str!(
            "fixtures/agent_screens/gemini/tui_model_changed_row.txt"
        )),
    )
    .expect_err("changed row");
    assert_eq!(
        changed,
        VariantError::Parse {
            variant: "tui_model_usage_v1",
            class: ah_account_limits::variants::FieldClass::MissingField,
            field: None,
        }
    );

    // The fixture's time zone: Claude Code names its zone, and a reset is read
    // in it; under a clock for another zone the same screen is refused rather
    // than guessed.
    let sofia_text = include_str!("fixtures/agent_screens/claude/p_usage_sofia.txt");
    let sofia_clock = ScreenClock {
        now_ms: NOW_MS,
        utc_offset_minutes: 180,
        zone_name: Some("Europe/Sofia".to_string()),
    };
    let sofia = read_screen(
        ScreenRoute::ClaudePrintUsage,
        &ScreenInput::new(sofia_text, sofia_clock),
    )
    .expect("sofia");
    let ScreenState::Reading { windows, .. } = sofia.state else {
        panic!("sofia reads windows");
    };
    assert_eq!(windows[0].reset_at_ms, Some(TODAY_1500), "18:00 at UTC+3");
    assert_eq!(windows[1].reset_at_ms, Some(OCT_30_0900), "12:00 at UTC+3");
    let misplaced = read_screen(ScreenRoute::ClaudePrintUsage, &utc(sofia_text))
        .expect_err("a zone the clock cannot place");
    assert_eq!(misplaced.error_class(), "type_mismatch");
}

#[test]
fn test_agent_screen_errors_and_logs_carry_no_screen_text() {
    let mut inputs: Vec<(ScreenRoute, &str, &str)> = known_fixtures()
        .into_iter()
        .map(|fixture| (fixture.route, fixture.name, fixture.text))
        .chain(unknown_fixtures())
        .collect();
    inputs.push((
        ScreenRoute::GeminiModelScreen,
        "tui_model_changed_row.txt",
        include_str!("fixtures/agent_screens/gemini/tui_model_changed_row.txt"),
    ));
    // Every input is also read through every other route of every surface,
    // so each parser meets screens it does not know.
    let mut outcomes: Vec<String> = Vec::new();
    let mut log: Vec<String> = Vec::new();
    for (_, name, text) in &inputs {
        for route in ScreenRoute::ALL {
            match read_screen(*route, &utc(text)) {
                Ok(read) => {
                    // The reading keeps window fields only: no identity.
                    outcomes.push(format!("{read:?}"));
                    log.push(format!("{name} via {route:?}: variant {}", read.variant));
                }
                Err(error) => {
                    outcomes.push(format!("{error} {error:?}"));
                    log.push(format!(
                        "{name} via {route:?}: drift {} ({})",
                        error.error_class(),
                        error.variant()
                    ));
                }
            }
        }
    }

    // Vacuity guard: the markers occur in the fixtures read above.
    let mut seeded = 0;
    for marker in IDENTITY_MARKERS {
        let in_fixtures = inputs.iter().filter(|(_, _, text)| text.contains(marker)).count();
        assert!(
            in_fixtures > 0,
            "the marker {marker:?} is seeded in a fixture"
        );
        seeded += in_fixtures;
    }
    // The usage values of the fixtures are markers for the errors: an error
    // names a class and a variant, never a value.
    let value_markers = ["37%", "12%", "61%", "25%", "55% left"];
    for marker in value_markers {
        assert!(
            inputs.iter().any(|(_, _, text)| text.contains(marker)),
            "{marker} is seeded"
        );
    }

    let mut leaks = 0usize;
    for text in outcomes.iter().chain(log.iter()) {
        leaks += IDENTITY_MARKERS.iter().filter(|marker| text.contains(**marker)).count();
    }
    let error_value_leaks = outcomes
        .iter()
        .chain(log.iter())
        .filter(|text| {
            text.contains("drift") || text.contains("Variant") || text.contains("variant")
        })
        .filter(|text| !text.starts_with("Screen"))
        .map(|text| value_markers.iter().filter(|marker| text.contains(**marker)).count())
        .sum::<usize>();
    // A count is reported, never the marker.
    println!(
        "{} outcomes, {seeded} seeded identity occurrences, {leaks} identity leaks, \
         {error_value_leaks} value leaks in errors",
        outcomes.len()
    );
    assert_eq!(leaks, 0, "an outcome or the log carried an identity marker");
    assert_eq!(error_value_leaks, 0, "an error carried a usage value");
}
