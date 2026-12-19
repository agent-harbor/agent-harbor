// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the Fleet popup's ports and view model (STL-M12).
//!
//! Nothing is faked. The vectors are the WebUI's own unit tests' cases
//! (`webui/shared/src/__tests__/fleet-summary-model.test.ts`,
//! `operator-numbers.test.ts`, `fleet-summary-accounts.test.ts`) and the
//! spec's worded examples (Fleet-Summary.md § Balance, § Vital signs); the
//! view model is built from the shared fixtures
//! (`specs/Fleet-Balance/fixtures/`), which are the API's own response
//! bodies, read by path from the repository root. The view model draws at
//! the window's own `FleetPopupStyle` metrics, read from a real
//! `FleetPopupWindow` created on Slint's testing backend
//! (`i_slint_backend_testing::init_no_event_loop`): the style global exists
//! only in a component instance, and the testing backend is the platform
//! that needs no window server; it fakes nothing the view model reads.

use std::path::PathBuf;

use super::{
    DEFAULT_POPUP_KEEP,
    derive::{self, Factor, NearLimitState, PracticalLimitInput},
    parse_popup_keep, popup_metrics,
    reads::{
        self, AccountLimits, Availability, BalancePool, ExecutorCpu, PoolUnknown, PopupInput,
        Remedy,
    },
    view_model::{
        Indicator, PopupMetrics, PopupTarget, PopupView, Role, RowKind, build_popup_view,
    },
};
use crate::tray_activity::ActivityState;

thread_local! {
    /// The style's metrics, read once per test thread (Slint's platform is
    /// per thread).
    static METRICS: PopupMetrics = {
        i_slint_backend_testing::init_no_event_loop();
        let window = crate::FleetPopupWindow::new().expect("a Fleet popup window");
        popup_metrics(&window)
    };
}

fn metrics() -> PopupMetrics {
    METRICS.with(|metrics| *metrics)
}

fn fixtures() -> PathBuf {
    reads::fixtures_root(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn case(name: &str) -> PopupInput {
    reads::fleet_popup_case(&fixtures(), name).unwrap_or_else(|err| panic!("{name}: {err:#}"))
}

fn view(name: &str) -> PopupView {
    build_popup_view(&case(name), &metrics())
}

fn texts(view: &PopupView, kind: RowKind) -> Vec<String> {
    view.rows_of(kind).map(|row| row.text.clone()).collect()
}

fn pool(state: &str, throughput: f64, deficit: f64) -> BalancePool {
    BalancePool {
        pool: "any".to_owned(),
        compute: 14.0,
        inference: 22.0,
        backlog: Some(6.0),
        operator: Some(16.0),
        throughput,
        state: state.to_owned(),
        deficit_sessions: Some(deficit),
        unknown: PoolUnknown::default(),
    }
}

fn remedy(action: &str) -> Remedy {
    Remedy {
        id: action.to_owned(),
        kind: action.split('.').next().unwrap_or_default().to_owned(),
        action: action.to_owned(),
        summary: action.to_owned(),
        runs_inline: false,
        href: Some("/".to_owned()),
    }
}

#[test]
fn durations_and_counts_use_the_summary_formats() {
    assert_eq!(derive::fmt_duration(45.0), "45s");
    assert_eq!(derive::fmt_duration(240.0), "4m");
    assert_eq!(derive::fmt_duration(7200.0), "2h");
    assert_eq!(derive::fmt_duration(7080.0), "1h58m");
    assert_eq!(derive::fmt_duration(200_100.0), "55h35m");
    assert_eq!(derive::fmt_duration(-1.0), "–");
    assert_eq!(derive::fmt_sessions(6.0), "6");
    assert_eq!(derive::fmt_sessions(9.5), "9.5");
    assert_eq!(derive::fmt_sessions(11.8), "12");
    assert_eq!(derive::fmt_count(830.0), "830");
    assert_eq!(derive::fmt_count(1234.0), "1.2k");
    assert_eq!(derive::fmt_count(12_400.0), "12k");
    assert_eq!(derive::fmt_count(1_200_000.0), "1.2M");
    assert_eq!(derive::usd(15_734.0), "$15.7k");
    assert_eq!(derive::usd(184.0), "$184");
}

/// fleet-summary-model.test.ts, "the balance headline".
#[test]
fn balance_headline_matches_the_webui_vectors() {
    let mut p = pool("backlog", 6.0, 8.0);
    assert_eq!(
        derive::balance_headline(&p),
        "Limited by backlog: 6 of 14 sessions"
    );
    p.state = "backlog+compute".to_owned();
    p.deficit_sessions = Some(16.0);
    assert_eq!(
        derive::balance_headline(&p),
        "Limited by backlog and compute: 6 of 22 sessions"
    );
    let balanced = pool("balanced", 9.0, 0.0);
    assert_eq!(derive::balance_headline(&balanced), "Balanced: 9 sessions");
    let mut unknown = pool("unknown", 6.0, 8.0);
    unknown.unknown.accounts = 3;
    assert_eq!(
        derive::balance_headline(&unknown),
        "Balance unknown: 3 accounts not checked"
    );
}

/// Fleet-Summary.md § Balance's worded examples.
#[test]
fn bottleneck_sentence_uses_the_spec_wording_in_each_case() {
    assert_eq!(
        derive::bottleneck_sentence(&pool("backlog", 6.0, 8.0), false),
        "The current bottleneck is ready work: 6 sessions can run; 14 could without it."
    );
    assert_eq!(
        derive::bottleneck_sentence(&pool("backlog+compute", 6.0, 16.0), false),
        "The current bottleneck is ready work and machines: 6 sessions can run; 22 could without them."
    );
    assert_eq!(
        derive::bottleneck_sentence(&pool("balanced", 9.0, 0.0), false),
        "There is no bottleneck: the four capacities are balanced at 9 sessions."
    );
    assert_eq!(
        derive::bottleneck_sentence(&pool("backlog", 0.0, 6.0), false),
        "The current bottleneck is ready work: nothing can run."
    );
    let mut unknown = pool("unknown", 6.0, 0.0);
    unknown.operator = None;
    assert_eq!(
        derive::bottleneck_sentence(&unknown, false),
        "The current bottleneck is not known: operator not measured."
    );
    assert_eq!(
        derive::bottleneck_sentence(&pool("inference", 18.0, 12.0), true),
        "The current bottleneck is inference: 18 sessions can run; 30 could without it. Inference is at the workspace's limit."
    );
    // Capped acquisition says nothing while inference does not bind.
    assert_eq!(
        derive::bottleneck_sentence(&pool("operator", 9.0, 5.0), true),
        "The current bottleneck is your answers: 9 sessions can run; 14 could without it."
    );
}

/// operator-numbers.test.ts, "near the practical limit".
#[test]
fn practical_limit_matches_the_webui_vectors() {
    const WEEK: i64 = 7 * 86_400_000;
    let base = PracticalLimitInput {
        operator_binds: true,
        answers: 6.0,
        for_you: 34.0,
        active_seconds: 30.0 * 3600.0,
        span_ms: WEEK,
        remedies: Some(&[]),
    };
    let l = derive::practical_limit(&base);
    assert_eq!(l.state, NearLimitState::NearPracticalLimit);
    assert!((l.share.unwrap() - 0.85).abs() < 1e-9);
    assert_eq!(l.healthy_hours, 25.0);
    assert!(l.left.is_empty());

    let offered = [
        remedy("backlog.unblock"),
        remedy("operator.interview"),
        remedy("release.stop_rented"),
        remedy("operator.away_work"),
    ];
    let l = derive::practical_limit(&PracticalLimitInput {
        remedies: Some(&offered),
        ..base.clone()
    });
    assert_eq!(l.state, NearLimitState::RemediesLeft);
    let actions: Vec<&str> = l.left.iter().map(|r| r.action.as_str()).collect();
    assert_eq!(actions, ["operator.away_work", "operator.interview"]);
    let other = [remedy("inference.add_subscription")];
    assert_eq!(
        derive::practical_limit(&PracticalLimitInput {
            remedies: Some(&other),
            ..base.clone()
        })
        .state,
        NearLimitState::RemediesLeft
    );
    let not_towards = [remedy("backlog.unblock"), remedy("release.stop_rented")];
    assert_eq!(
        derive::practical_limit(&PracticalLimitInput {
            remedies: Some(&not_towards),
            ..base.clone()
        })
        .state,
        NearLimitState::NearPracticalLimit
    );
    assert_eq!(
        derive::practical_limit(&PracticalLimitInput {
            remedies: None,
            ..base.clone()
        })
        .state,
        NearLimitState::RemediesLeft
    );
    assert_eq!(
        derive::practical_limit(&PracticalLimitInput {
            for_you: 10.0,
            remedies: Some(&offered),
            ..base.clone()
        })
        .state,
        NearLimitState::Normal
    );
    assert!(derive::keeps_from_limit(&remedy("compute.rent_managed")));
    for failing in [
        PracticalLimitInput {
            operator_binds: false,
            ..base.clone()
        },
        PracticalLimitInput {
            for_you: 10.0,
            ..base.clone()
        },
        PracticalLimitInput {
            active_seconds: 10.0 * 3600.0,
            ..base.clone()
        },
    ] {
        assert_eq!(
            derive::practical_limit(&failing).state,
            NearLimitState::Normal
        );
    }
    assert_eq!(
        derive::practical_limit(&PracticalLimitInput {
            answers: 1.0,
            for_you: 9.0,
            ..base.clone()
        })
        .share,
        None
    );
    assert_eq!(
        derive::practical_limit(&PracticalLimitInput {
            span_ms: 86_400_000,
            active_seconds: 4.0 * 3600.0,
            ..base
        })
        .state,
        NearLimitState::NearPracticalLimit
    );
}

/// fleet-summary-accounts.test.ts's availability classes.
#[test]
fn accounts_are_summarized_by_availability() {
    let account = |state: &str, at: Option<i64>, reason: Option<&str>| AccountLimits {
        name: "team-pool-a".to_owned(),
        availability: Availability {
            state: state.to_owned(),
            available_at_ms: at.map(|ms| ms as f64),
            reason: reason.map(str::to_owned),
        },
    };
    let summary = derive::summarize_accounts(&[
        account("now", None, None),
        account("at", Some(2_000), None),
        account("at", Some(1_000), None),
        account("unknown", None, Some("signed_out")),
        account("unknown", None, Some("invalid")),
        account("unknown", None, Some("no_source")),
    ]);
    assert_eq!(summary.total, 6);
    assert_eq!(summary.usable, 1);
    assert_eq!(summary.at_limit, 2);
    assert_eq!(summary.soonest_available_at, Some(1_000));
    assert_eq!(summary.needs_sign_in, 2);
    assert_eq!(summary.unknown, 1);
}

/// burn-grade.ts: the tray's classifier grades, mapped to the summary's
/// positions, tones and glyphs (Fleet-Summary.md § Vital signs, the grade
/// table).
#[test]
fn burn_grade_maps_the_tray_classifier_to_words_and_glyphs() {
    use derive::{BurnPosition as P, Tone as T};
    let table = [
        (ActivityState::IdleFresh, true, P::Idle, T::Error, "○"),
        (ActivityState::IdleSettling, true, P::Idle, T::Warning, "○"),
        (ActivityState::IdleCalm, true, P::Idle, T::Neutral, "○"),
        (ActivityState::Stalled, true, P::Stalled, T::Error, "!"),
        (ActivityState::Low, true, P::Below, T::Warning, "▼"),
        (ActivityState::BelowTarget, true, P::Below, T::Warning, "▼"),
        (ActivityState::NearTarget, true, P::On, T::Success, "●"),
        (
            ActivityState::NearTarget,
            false,
            P::Untargeted,
            T::Success,
            "",
        ),
        (ActivityState::AboveTarget, true, P::Above, T::Active, "▲"),
    ];
    for (state, has_target, position, tone, glyph) in table {
        assert_eq!(
            derive::burn_position(state, has_target),
            position,
            "{state:?}"
        );
        assert_eq!(derive::burn_tone(state), tone, "{state:?}");
        assert_eq!(derive::burn_glyph(position), glyph, "{state:?}");
    }
    assert_eq!(
        derive::burn_detail(P::Below, Some(73.0), "3.9k"),
        "below target: 73% of 3.9k"
    );
    assert_eq!(
        derive::burn_detail(P::Untargeted, None, "0"),
        "no target set"
    );
}

/// cpu-profile.ts / cpu-series.ts: load = util + pressure, the overload
/// rules, and the fleet's three loads over the online executors.
#[test]
fn cpu_loads_follow_the_profile_rules() {
    let e = |util: f64, load1: Option<f64>, psi: Option<f64>, steal: Option<f64>, online: bool| {
        ExecutorCpu {
            executor: "build-01".to_owned(),
            cores: 16.0,
            cpu_util: util,
            load1,
            psi_cpu_some: psi,
            steal,
            online,
        }
    };
    let (load, overloaded) = derive::cpu_demand(&e(0.6, Some(40.0), Some(0.3), None, true));
    assert!(
        (load - 0.9).abs() < 1e-9 && overloaded,
        "PSI wins over load1"
    );
    let (load, overloaded) = derive::cpu_demand(&e(0.9, Some(20.0), None, None, true));
    assert!(
        (load - 1.15).abs() < 1e-9 && !overloaded,
        "load per core 1.25 → pressure 0.25"
    );
    let (_, overloaded) = derive::cpu_demand(&e(0.9, Some(25.0), None, None, true));
    assert!(overloaded, "load1 over 1.5 × cores");
    let (load, overloaded) = derive::cpu_demand(&e(0.5, None, None, Some(0.2), true));
    assert!((load - 0.7).abs() < 1e-9 && overloaded, "steal");

    let stat = derive::cpu_stat(
        &[
            e(0.2, None, Some(0.0), None, true),
            e(0.6, None, Some(0.0), None, true),
            e(0.9, None, Some(0.0), None, false),
        ],
        7,
    );
    assert_eq!((stat.online, stat.total), (2, 3));
    assert!((stat.mean.unwrap() - 0.4).abs() < 1e-9);
    assert_eq!((stat.min, stat.max), (Some(0.2), Some(0.6)));
    let none = derive::cpu_stat(&[e(0.9, None, None, None, false)], 7);
    assert_eq!((none.online, none.mean), (0, None));
    assert_eq!(derive::fmt_load(0.62), "62%");
    assert_eq!(derive::cpu_scale([0.3, 0.5]), 1.125);
    assert_eq!(derive::cpu_scale([1.0]), 1.25);
}

/// indicators.ts `stepSeries`: rounded means per step, gaps kept, the last
/// step held to the latest sample.
#[test]
fn step_series_buckets_and_holds_to_now() {
    let points = [
        (0, Some(1.0)),
        (60_000, Some(2.0)),
        (300_000, Some(4.0)),
        (360_000, None),
        (420_000, Some(6.0)),
        (500_000, Some(8.0)),
    ];
    assert_eq!(
        derive::step_series(&points, 300_000),
        vec![
            (0, Some(2.0)),
            (300_000, Some(4.0)),
            (360_000, None),
            (300_000, Some(7.0)),
            (500_000, Some(7.0)),
        ]
    );
}

#[test]
fn response_stat_prefers_the_median_then_the_longest_wait() {
    use derive::ResponseStat;
    assert_eq!(
        derive::response_stat(Some(250.0), Some(720.0)),
        Some(ResponseStat::Median("4m".to_owned()))
    );
    assert_eq!(
        derive::response_stat(None, Some(720.0)),
        Some(ResponseStat::Oldest("12m".to_owned()))
    );
    assert_eq!(derive::response_stat(None, None), None);
}

#[test]
fn popup_keep_parses_seconds_and_warns_on_bad_values() {
    assert_eq!(parse_popup_keep(None), (DEFAULT_POPUP_KEEP, None));
    assert_eq!(parse_popup_keep(Some("1")).0.as_secs(), 1);
    assert_eq!(parse_popup_keep(Some(" 0 ")).0.as_secs(), 0);
    for bad in ["-1", "soon", "90000"] {
        let (keep, warning) = parse_popup_keep(Some(bad));
        assert_eq!(keep, DEFAULT_POPUP_KEEP, "{bad}");
        assert!(warning.is_some(), "{bad}");
    }
}

#[test]
fn every_case_loads_from_the_shared_fixtures() {
    for name in reads::fleet_popup_case_names() {
        let view = view(name);
        assert!(!view.rows.is_empty(), "{name}");
        assert_eq!(view.rows.last().unwrap().kind, RowKind::Footer, "{name}");
    }
}

#[test]
fn the_header_gives_the_tooltip_numbers_in_words() {
    let busy = view("busy");
    let header = busy.rows_of(RowKind::Header).next().unwrap();
    assert_eq!(header.text, "11 active · 10 waiting · answer 5m");
    assert_eq!(
        header.detail,
        "2.8k tok/s · 73% of target · across 6 machines"
    );
    let today = view("today");
    let header = today.rows_of(RowKind::Header).next().unwrap();
    assert!(
        header.text.contains(" · longest wait "),
        "without G6 the longest wait: {}",
        header.text
    );
}

#[test]
fn the_saving_line_needs_a_recorded_price() {
    let busy = view("busy");
    let saving = texts(&busy, RowKind::Saving);
    assert_eq!(saving.len(), 1);
    assert!(
        saving[0].starts_with("Subscriptions saved $") && saving[0].ends_with(" this week"),
        "{saving:?}"
    );
    assert!(texts(&view("today"), RowKind::Saving).is_empty());
    // A G10 without a recorded price: no line.
    let mut input = case("busy");
    if let Some(reads) = input.reads.as_mut() {
        if let reads::Read::Ready(by_model) = &mut reads.by_model {
            by_model.subscription_cost_usd = None;
        }
    }
    assert!(texts(&build_popup_view(&input, &metrics()), RowKind::Saving).is_empty());
}

/// FBAL-M4 serves `"href": null` until the remedy page is specified: the
/// popup reads such an item (serde's `default` alone would refuse the
/// `null` and lose the whole list), lists it, and gives it no link. The
/// shared fixtures, whose items all carry a path, still read as before.
#[test]
fn a_remedy_with_a_null_href_is_listed_without_a_link() {
    let served: reads::RemediesList = serde_json::from_value(serde_json::json!({
        "items": [{
            "id": "rem_01JD0000000000000000000004",
            "kind": "operator",
            "action": "operator.delegate",
            "pool": "any",
            "summary": "Make Agent Harbor more autonomous by letting the manager answer routine permission prompts",
            "runs_inline": false,
            "href": null
        }]
    }))
    .expect("a null href reads");
    assert_eq!(served.items[0].href, None);

    let mut input = case("busy");
    let fixture_hrefs: Vec<Option<String>> = input
        .reads
        .as_ref()
        .and_then(|reads| reads.remedies.ready())
        .map(|list| list.items.iter().map(|item| item.href.clone()).collect())
        .unwrap_or_default();
    assert!(
        !fixture_hrefs.is_empty() && fixture_hrefs.iter().all(Option::is_some),
        "the fixtures' paths still read: {fixture_hrefs:?}"
    );
    if let Some(reads) = input.reads.as_mut() {
        reads.remedies = reads::Read::Ready(served);
    }
    let view = build_popup_view(&input, &metrics());
    let remedies: Vec<_> = view.rows_of(RowKind::Remedy).collect();
    assert_eq!(remedies.len(), 1, "the item is listed");
    assert!(matches!(
        &remedies[0].target,
        Some(PopupTarget::Remedy { href: None, .. })
    ));
    assert_eq!(
        remedies[0].target.as_ref().and_then(PopupTarget::link),
        None
    );
}

#[test]
fn normal_state_lists_the_first_two_remedies_the_first_highlighted() {
    let busy = view("busy");
    assert_eq!(
        texts(&busy, RowKind::Verdict),
        ["The current bottleneck is your answers: 19 sessions can run; 24 could without it."]
    );
    let remedies: Vec<_> = busy.rows_of(RowKind::Remedy).collect();
    assert_eq!(remedies.len(), 2);
    assert!(remedies[0].text.starts_with("Make Agent Harbor more autonomous"));
    assert!(remedies[0].strong && !remedies[1].strong);
    assert!(remedies[1].text.starts_with("Use the hours you're away"));
}

#[test]
fn remedies_left_lists_whats_left_away_hours_first_without_unblock() {
    let v = view("remedies-left");
    assert!(texts(&v, RowKind::Verdict)[0].starts_with("The current bottleneck is your answers:"));
    let headings = texts(&v, RowKind::Heading);
    assert_eq!(headings[0], "What's left before the practical limit");
    let remedies: Vec<_> = v.rows_of(RowKind::Remedy).collect();
    assert!(remedies[0].text.starts_with("Use the hours you're away") && remedies[0].strong);
    assert!(remedies[1].text.starts_with("Make Agent Harbor more autonomous"));
    assert!(remedies.iter().all(|r| !r.text.contains("by answering them")));
}

#[test]
fn near_the_practical_limit_reassures_and_lists_nothing_to_do() {
    let v = view("limit");
    let verdict = texts(&v, RowKind::Verdict);
    assert!(
        verdict[0].starts_with(
            "The fleet is running close to what's practically possible: the manager already resolves "
        ) && verdict[0].ends_with(" over the last 7 days."),
        "{verdict:?}"
    );
    assert!(
        texts(&v, RowKind::VerdictNote)[0].ends_with("That is expected at this level of autonomy.")
    );
    assert!(
        texts(&v, RowKind::Note).contains(&"✓ Nothing to do: this is a healthy load.".to_owned())
    );
    assert_eq!(
        v.rows_of(RowKind::Remedy).count(),
        0,
        "backlog.unblock is not offered"
    );
}

#[test]
fn capped_acquisition_ends_the_sentence() {
    let v = view("capped");
    assert!(texts(&v, RowKind::Verdict)[0].ends_with(" Inference is at the workspace's limit."));
}

#[test]
fn release_remedies_have_their_own_going_to_waste_line() {
    for name in ["calm", "remedies-left", "away"] {
        let v = view(name);
        let rows: Vec<_> = v.rows.iter().collect();
        let release = rows
            .iter()
            .position(|r| r.kind == RowKind::Remedy && r.text.starts_with("Stop paying"))
            .unwrap_or_else(|| panic!("{name}: no release line"));
        assert_eq!(rows[release - 1].kind, RowKind::Heading, "{name}");
        assert_eq!(rows[release - 1].text, "Going to waste", "{name}");
        assert!(!rows[release].strong, "{name}");
        let first_remedy = rows.iter().find(|r| r.kind == RowKind::Remedy).unwrap();
        assert!(!first_remedy.text.starts_with("Stop paying"), "{name}");
    }
}

#[test]
fn going_to_waste_shows_a_perishable_entry_before_an_away_one() {
    let waste = |name: &str| texts(&view(name), RowKind::Waste);
    assert_eq!(
        waste("calm"),
        ["ci-pool's quota resets in 16h, 31 session-hours unused"]
    );
    assert_eq!(
        waste("capped"),
        ["Machine capacity unused while you're away, about 115 session-hours a night"]
    );
    let row = view("calm").rows_of(RowKind::Waste).next().unwrap().clone();
    assert_eq!(row.role, Role::Waiting);
}

#[test]
fn a_server_of_today_shows_each_gap_by_what_is_missing() {
    let v = view("today");
    assert_eq!(
        texts(&v, RowKind::Verdict),
        [
            "The current bottleneck is not measured: the server does not measure the four capacities yet."
        ]
    );
    let gap = v.rows_of(RowKind::Gap).next().expect("the remedies' gap");
    assert_eq!(
        (gap.text.as_str(), gap.detail.as_str()),
        (
            "Remedies: not reported",
            "The server does not suggest remedies."
        )
    );
    let indicators: Vec<_> = v.rows_of(RowKind::Indicator).collect();
    assert_eq!(indicators[0].note, "collecting since this popup opened");
    assert_eq!(indicators[1].note, "collecting since this popup opened");
    assert_eq!(
        indicators[2].note,
        "Machines report their load and free slots, not their CPU use, yet."
    );
    assert_eq!(indicators[2].value, "6", "A5 still counts the machines");
    let capacities: Vec<_> = v.rows_of(RowKind::Capacity).collect();
    assert!(
        capacities[0].detail.contains(" waiting, the longest "),
        "{}",
        capacities[0].detail
    );
    assert!(
        capacities[1].detail.contains(" accounts usable"),
        "{}",
        capacities[1].detail
    );
    assert_eq!(capacities[2].detail, "6 of 6 machines up");
    assert_eq!(capacities[3].detail, "ready work not reported");
    assert!(capacities.iter().all(|c| c.value.is_empty() && c.fraction == 0.0));
    assert_eq!(v.rows_of(RowKind::CapacityKey).count(), 0);
    assert!(texts(&v, RowKind::Note).contains(
        &"Not measured: the server does not measure the four capacities yet.".to_owned()
    ));
    assert!(texts(&v, RowKind::Saving).is_empty());
}

#[test]
fn asleep_and_stale_cases_show_the_age_and_the_wake_button() {
    let asleep = view("asleep");
    assert_eq!(texts(&asleep, RowKind::Stale), ["as of 2h ago"]);
    assert_eq!(asleep.rows_of(RowKind::Wake).count(), 1);
    assert!(
        asleep.rows_of(RowKind::Capacity).count() == 4,
        "the last snapshot is shown"
    );

    let empty = view("asleep-empty");
    let kinds: Vec<RowKind> = empty.rows.iter().map(|r| r.kind).collect();
    assert_eq!(kinds, [RowKind::Wake, RowKind::Divider, RowKind::Footer]);

    let stale = view("stale");
    assert_eq!(texts(&stale, RowKind::Stale), ["as of 12m ago"]);
    assert_eq!(stale.rows_of(RowKind::Wake).count(), 0);
    assert!(
        texts(&view("busy"), RowKind::Stale).is_empty(),
        "a fresh snapshot has no age"
    );
}

#[test]
fn every_control_names_its_agent_harbor_target() {
    let v = view("busy");
    let targets = v.targets();
    let links: Vec<Option<String>> = targets.iter().map(PopupTarget::link).collect();
    for expected in [
        "agent-harbor://fleet?focus=sessions",
        "agent-harbor://fleet?focus=burn",
        "agent-harbor://fleet?focus=cpu",
        "agent-harbor://fleet/capacity/factor:operator",
        "agent-harbor://fleet/capacity/factor:inference",
        "agent-harbor://fleet/capacity/factor:compute",
        "agent-harbor://fleet/capacity/factor:backlog",
        "agent-harbor://",
        "agent-harbor://account-limits",
    ] {
        assert!(
            links.contains(&Some(expected.to_owned())),
            "{expected} in {links:?}"
        );
    }
    assert_eq!(targets[0], PopupTarget::Indicator(Indicator::Sessions));
    assert!(targets.contains(&PopupTarget::Health));
    assert!(targets.iter().any(|t| matches!(
        t,
        PopupTarget::Remedy { id, runs_inline: true, href } if id == "rem_away" && href.as_deref() == Some("/")
    )));
    assert!(view("asleep-empty").targets().contains(&PopupTarget::WakeDaemon));
}

#[test]
fn capacity_rows_name_their_value_and_the_bottleneck() {
    let v = view("busy");
    let names: Vec<String> = v.rows_of(RowKind::Capacity).map(|r| r.accessible.clone()).collect();
    assert_eq!(
        names,
        [
            "You: 19 sessions, the bottleneck. Show the operator details",
            "Inference: 24 sessions. Show the inference details",
            "Machines: 29 sessions. Show the compute details",
            "Ready work: 32 sessions. Show the backlog details",
        ]
    );
    let you = v.rows_of(RowKind::Capacity).next().unwrap();
    assert!(you.strong && you.fraction > 0.0 && (you.rule - you.fraction).abs() < 1e-6);
    assert_eq!(
        texts(&v, RowKind::CapacityKey),
        ["The rule is what runs (19); a bar past it is spare."]
    );
    let _ = Factor::Backlog;
}

#[test]
fn indicators_print_their_numbers_and_draw_the_hour() {
    let v = view("busy");
    let rows: Vec<_> = v.rows_of(RowKind::Indicator).collect();
    assert_eq!(rows[0].detail, "11 working · 10 waiting · answer 5m");
    assert_eq!(rows[1].detail, "▼ 2.8k tok/s · 73% of target");
    assert_eq!(rows[1].role, Role::Warning);
    assert!(rows[2].detail.ends_with(" highest") && rows[2].detail.contains(" average · "));
    assert_eq!(
        (rows[2].value.as_str(), rows[2].value_role),
        ("6", Role::Success)
    );
    for row in &rows {
        assert!(row.note.is_empty(), "{}: {}", row.text, row.note);
        assert!(
            row.lines.iter().any(|l| l.commands.starts_with("M ")),
            "{}",
            row.text
        );
    }
    // The waiting line is dashed: many separate segments.
    assert!(rows[0].lines[1].commands.matches('M').count() > 10);
    // An offline machine turns the corner into a red offline count.
    let away = view("overloaded");
    let cpu = away.rows_of(RowKind::Indicator).nth(2).unwrap();
    assert!(
        cpu.value == "5" || cpu.value.starts_with('◌'),
        "{}",
        cpu.value
    );
}

#[test]
fn no_dollar_figure_but_the_saving_line() {
    for name in reads::fleet_popup_case_names() {
        let v = view(name);
        // Not vacuous: every case shows its words (the asleep case without
        // a snapshot, at least the button and the footer's links).
        assert!(v.texts().len() >= 4, "{name}: {:?}", v.texts());
        for row in &v.rows {
            if row.kind == RowKind::Saving {
                continue;
            }
            for text in [
                &row.text,
                &row.detail,
                &row.value,
                &row.note,
                &row.accessible,
            ] {
                assert!(!text.contains('$'), "{name}: {text}");
            }
        }
    }
}

/// Fleet-Summary.md § Accessibility: "dashed frames on unavailable data".
/// On a server of today the remedies' gap, the CPU indicator (G4 is a gap)
/// and the "Not measured" waste line are unavailable; with every read
/// served, nothing is.
#[test]
fn unavailable_data_is_drawn_in_a_dashed_frame() {
    let today = view("today");
    let gap = today.rows_of(RowKind::Gap).next().expect("the remedies' gap");
    assert!(gap.unavailable, "the remedies' gap");
    let cpu = today.rows_of(RowKind::Indicator).nth(2).expect("the CPU indicator");
    assert!(cpu.unavailable, "the CPU gap: {}", cpu.note);
    let waste = today
        .rows
        .iter()
        .find(|row| row.text.starts_with("Not measured: "))
        .expect("the waste line");
    assert!(waste.unavailable, "{}", waste.text);
    // Collecting since the popup opened is not a gap: the frames extend it.
    let sessions = today.rows_of(RowKind::Indicator).next().expect("sessions");
    assert!(!sessions.unavailable, "{}", sessions.note);
    for name in ["busy", "calm", "stale"] {
        let v = view(name);
        let marked: Vec<&str> = v
            .rows
            .iter()
            .filter(|row| row.unavailable)
            .map(|row| row.text.as_str())
            .collect();
        assert!(marked.is_empty(), "{name}: {marked:?}");
    }
}

/// Fleet-Popup.md § Testing Strategy's states the shared fixtures lack (two
/// binding, balanced, unknown, no remedies), derived in code from `calm`
/// with the WebUI stories' supplies (`BALANCE_SHAPES`,
/// webui/app/src/stand-ins/fleet-pulse.ts). The sentences are
/// Fleet-Summary.md § Balance's wordings, filled in by hand.
#[test]
fn derived_cases_render_two_binding_balanced_unknown_and_no_remedies() {
    let names = reads::fleet_popup_case_names();
    for name in ["two-binding", "balanced", "unknown", "no-remedies"] {
        assert!(names.contains(&name), "{name} not in {names:?}");
    }

    let two = view("two-binding");
    assert_eq!(
        texts(&two, RowKind::Verdict),
        [
            "The current bottleneck is ready work and machines: 6 sessions can run; 15 could without them."
        ]
    );
    let names: Vec<String> = two.rows_of(RowKind::Capacity).map(|r| r.accessible.clone()).collect();
    assert_eq!(
        names,
        [
            "You: 15 sessions. Show the operator details",
            "Inference: 18 sessions. Show the inference details",
            "Machines: 6 sessions, the bottleneck. Show the compute details",
            "Ready work: 6.2 sessions, the bottleneck. Show the backlog details",
        ]
    );

    let balanced = view("balanced");
    assert_eq!(
        texts(&balanced, RowKind::Verdict),
        ["There is no bottleneck: the four capacities are balanced at 9 sessions."]
    );
    assert!(balanced.rows_of(RowKind::Capacity).all(|row| !row.strong));

    let unknown = view("unknown");
    assert_eq!(
        texts(&unknown, RowKind::Verdict),
        ["The current bottleneck is not known: operator not measured."]
    );
    let you = unknown.rows_of(RowKind::Capacity).next().expect("You");
    assert!(
        you.value.is_empty() && !you.detail.is_empty(),
        "an unmeasured operator shows what it reports today: {you:?}"
    );

    let none = view("no-remedies");
    assert_eq!(
        texts(&none, RowKind::Verdict),
        texts(&view("calm"), RowKind::Verdict),
        "the same balance as calm"
    );
    assert_eq!(none.rows_of(RowKind::Remedy).count(), 0);
    assert_eq!(none.rows_of(RowKind::Gap).count(), 0, "served, just empty");
    assert!(
        !texts(&none, RowKind::Heading)
            .contains(&"What's left before the practical limit".to_owned())
    );
}

/// The CPU indicator's name says "Fleet CPU" as its title does
/// (Fleet-Summary.md § Tray presentation), not lower-cased.
#[test]
fn the_cpu_indicator_is_named_fleet_cpu() {
    let v = view("busy");
    let cpu = v.rows_of(RowKind::Indicator).nth(2).expect("the CPU indicator");
    assert!(
        cpu.accessible.starts_with("Fleet CPU, the last hour: ")
            && cpu.accessible.ends_with(". Show the Fleet CPU details"),
        "{}",
        cpu.accessible
    );
    assert!(!cpu.accessible.contains("cpu"), "{}", cpu.accessible);
}

/// The saving's period is G10's window (`from`/`to`), in the words the
/// dialog uses for it (`SPAN_WORDS`, FleetDialog.tsx), the week as the tray
/// presentation words it ("this week").
#[test]
fn the_saving_line_names_the_window_g10_covers() {
    let with_window = |from: &str, to: &str| {
        let mut input = case("busy");
        if let Some(reads) = input.reads.as_mut() {
            if let reads::Read::Ready(by_model) = &mut reads.by_model {
                by_model.from = Some(from.to_owned());
                by_model.to = Some(to.to_owned());
            }
        }
        texts(&build_popup_view(&input, &metrics()), RowKind::Saving)
    };
    let week = with_window("2026-11-17T11:30:00Z", "2026-11-24T11:30:00Z");
    assert!(week[0].ends_with(" this week"), "{week:?}");
    let day = with_window("2026-11-23T11:30:00Z", "2026-11-24T11:30:00Z");
    assert!(day[0].ends_with(" over the last 24 h"), "{day:?}");
    let month = with_window("2026-10-25T11:30:00Z", "2026-11-24T11:30:00Z");
    assert!(month[0].ends_with(" over the last 30 days"), "{month:?}");
}

/// A server with no source of ready work (Balance-Model.md § Backlog supply
/// `B`, decided 2026-11-27) reports the backlog and `fleet.work.ready` as
/// `null`. The popup reads that snapshot, the shared contract fixture
/// `fixtures/fleet-balance/snapshots/backlog-unknown.json`, and says the
/// ready work is not known: never 0, and never left out. The refined
/// rendering is the popup owner's (issues/2026-11-27-the-fleet-popup-renders-
/// unknown-backlog-and-ready-work.org); this pins only the narrow reading.
#[test]
fn an_unknown_backlog_reads_as_not_known() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/fleet-balance/snapshots/backlog-unknown.json");
    let text = std::fs::read_to_string(&path).expect("the backlog-unknown fixture");
    let snapshot: reads::BalanceSnapshot =
        serde_json::from_str(&text).expect("the popup reads a snapshot with a null backlog");
    let mut input = case("calm");
    if let Some(reads) = input.reads.as_mut() {
        reads.balance = reads::Read::Ready(snapshot);
    }
    let v = build_popup_view(&input, &metrics());

    assert_eq!(
        texts(&v, RowKind::Verdict),
        [
            "The current bottleneck is not known: ready work not known, 1 account not checked, 1 machine not reporting."
        ]
    );
    let ready = v.rows_of(RowKind::Capacity).last().expect("the Ready work row");
    assert_eq!(ready.detail, "ready work not known");
    assert_eq!(
        ready.accessible,
        "Ready work: ready work not known. Show the backlog details"
    );
    assert!(
        ready.value.is_empty() && ready.fraction == 0.0,
        "no bar for an unknown backlog: {ready:?}"
    );
}
