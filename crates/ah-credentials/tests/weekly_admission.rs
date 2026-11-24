// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EWS9 slice 1: the weekly gate of `MAS-AREQ9` in the admission library
//! (`specs/Credentials-Management.md` § Weekly-window admission,
//! `#mas-weekly-admission`, and its decisions `OD-37`, `OD-39`, `OD-40`,
//! `OD-41`; `specs/Account-Selection-Test-Strategy.md` SEL-T-126, SEL-T-127,
//! SEL-T-128, SEL-T-130, SEL-T-134, SEL-P-S32 and mutations MUT-107, MUT-108,
//! MUT-109, MUT-111, MUT-112, MUT-114).
//!
//! # Test doubles
//!
//! None. Every test runs the production library: the account-limits store
//! source [`StoreLimitSnapshots`] derives each account's 5-hour state from
//! seeded store rows exactly as both selection sites read it, the
//! selection entry point [`select_assignments_admitted`] (which the proxy
//! host and the local launcher call) decides, and the worked cases call the
//! gate [`admit`] over the inputs [`gate_input_from_limits`] builds from
//! seeded readings. The readings and account labels are invented.

use std::collections::HashMap;

use ah_account_limits::{
    FIVE_HOUR_LIMIT_API_SCOPE, FIVE_HOUR_LIMIT_PAGE_SCOPE, FiveHourLimitState, LimitProvider,
    LimitSource, ObservationId, WindowKind, WindowStatus, WindowValues,
};
use ah_credentials::account_limits::AccountLimits;
use ah_credentials::admission::{
    AdmissionConfig, AdmissionDecision, AdmissionOutcome, EstimatorLevel, GatingWindow,
    LiveSession, SessionForecast, UnavailableReason, WeeklyAdmissionConfig, admit,
};
use ah_credentials::{
    Account, AccountCandidate, AdmissionInputs, AdmittedSelection, AgentSoftware, LaunchClass,
    LiveSessionCounts, PolicyWeights, RateLimitInfo, RotationState, SlotAdmission,
    StoreLimitSnapshots, WEEKLY_ADMISSION_DEFERRED_CAUSE, candidates_with_live_counts,
    gate_input_from_limits, select_assignments, select_assignments_admitted,
};
use chrono::{DateTime, Utc};

const NOW_SECS: i64 = 1_800_000_000;
const NOW_MS: i64 = NOW_SECS * 1_000;
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
/// The fleet's configured `max-concurrent-per-account` (`OD-40`).
const CAP: u32 = 25;

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(NOW_SECS, 0).expect("timestamp")
}

fn weights(cap: u32) -> PolicyWeights {
    PolicyWeights {
        max_concurrent_per_account: cap,
        ..PolicyWeights::default()
    }
}

/// A percent-only weekly row (`C-hat_w = 100`), `used` % used, resetting
/// `reset_in_ms` from now, read `age_ms` ago.
fn weekly(used: u8, reset_in_ms: i64, age_ms: i64) -> RateLimitInfo {
    RateLimitInfo {
        usage_percent: Some(used),
        reset_at: DateTime::<Utc>::from_timestamp_millis(NOW_MS + reset_in_ms),
        window_seconds: Some(7 * 86_400),
        observed_at: DateTime::<Utc>::from_timestamp_millis(NOW_MS - age_ms).expect("time"),
        ..RateLimitInfo::default()
    }
}

/// A weekly row that reports counts: `limit` units, `remaining` of them left.
fn weekly_counts(limit: u64, remaining: u64, reset_in_ms: i64) -> RateLimitInfo {
    RateLimitInfo {
        requests_limit: Some(limit),
        requests_remaining: Some(remaining),
        reset_at: DateTime::<Utc>::from_timestamp_millis(NOW_MS + reset_in_ms),
        window_seconds: Some(7 * 86_400),
        observed_at: now(),
        ..RateLimitInfo::default()
    }
}

/// An account whose 5-hour limit is `absent` and whose only row is `week`.
fn absent(name: &str, week: Option<RateLimitInfo>, live: u32) -> AccountCandidate {
    AccountCandidate {
        account: Account::new(name.to_string(), AgentSoftware::Claude),
        limits: AccountLimits {
            weekly: week,
            five_hour_limit: FiveHourLimitState::Absent,
            ..AccountLimits::default()
        },
        concurrent_sessions: live,
        overdue_target_seconds: None,
    }
}

fn select(
    candidates: &[AccountCandidate],
    slots: usize,
    cap: u32,
    admission: &AdmissionInputs,
) -> AdmittedSelection {
    select_assignments_admitted(
        candidates,
        slots,
        &weights(cap),
        &RotationState::default(),
        &AgentSoftware::Claude,
        now(),
        &[],
        admission,
    )
}

fn names(selection: &AdmittedSelection) -> Vec<&str> {
    selection.assignments.iter().map(|a| a.account_name.as_str()).collect()
}

fn assert_close(actual: f64, expected: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= 1e-9 * expected.abs().max(1.0),
        "{what}: {actual} != {expected}"
    );
}

// ---------------------------------------------------------------------------
// Store rows, so the 5-hour state is derived by the production source.
// ---------------------------------------------------------------------------

fn row(name: &str, kind: WindowKind, scope: &str, observed_at_ms: i64) -> WindowValues {
    WindowValues {
        account_id: format!("claude:{name}"),
        agent: "claude".into(),
        limit_provider: LimitProvider::Anthropic,
        window_kind: kind,
        scope: scope.into(),
        label: None,
        used_percent: None,
        used: None,
        limit_value: None,
        unit: None,
        status: WindowStatus::Ok,
        reset_at_ms: None,
        window_seconds: None,
        observed_at_ms,
        source: LimitSource::ProviderApi,
        source_detail: None,
        device_id: "dev-1".into(),
        observation_id: ObservationId::derived(observed_at_ms, format!("{name}{scope}").as_bytes()),
    }
}

/// A 5-hour-limit marker row (`present` or `absent`) of `scope`.
fn marker(name: &str, scope: &str, verdict: &str, observed_at_ms: i64) -> WindowValues {
    WindowValues {
        label: Some(verdict.into()),
        ..row(name, WindowKind::Other, scope, observed_at_ms)
    }
}

/// An account-wide window row of `kind`, `used` % used, reset in `reset_in_ms`.
fn window_row(
    name: &str,
    kind: WindowKind,
    used: f64,
    reset_in_ms: i64,
    observed_at_ms: i64,
) -> WindowValues {
    let seconds = match kind {
        WindowKind::Rolling5h => 5 * 3_600,
        _ => 7 * 86_400,
    };
    WindowValues {
        used_percent: Some(used),
        reset_at_ms: Some(NOW_MS + reset_in_ms),
        window_seconds: Some(seconds),
        ..row(name, kind, "", observed_at_ms)
    }
}

/// The candidates of `names` as the selection sites build them: from the
/// store rows, with `live` sessions each.
fn candidates_from(rows: &[WindowValues], names: &[&str], live: u32) -> Vec<AccountCandidate> {
    let source = StoreLimitSnapshots::from_windows(rows.iter().cloned());
    let accounts: Vec<Account> = names
        .iter()
        .map(|name| Account::new((*name).to_string(), AgentSoftware::Claude))
        .collect();
    let counts: LiveSessionCounts = names.iter().map(|name| ((*name).to_string(), live)).collect();
    candidates_with_live_counts(&accounts, &counts, &source)
}

/// SEL-T-126, SEL-P-S32 (the window part), `MAS-INV31`, MUT-107: the window
/// that gates a candidate is derived from its readings at every decision.
///
/// - `acct-p` (an `api` marker `present`, a 95 %-used 5-hour row and a 10 %
///   weekly row) is gated on its 5-hour window: denied by it, although its
///   weekly window has room.
/// - `acct-v` (an `api` marker `absent`, a superseded 95 % 5-hour row read
///   before the marker, a 10 % weekly row) is gated on its weekly window:
///   admitted by it, and denied by it once its weekly row reads 97 %.
/// - `acct-u` (an `api` marker `present` and a newer `page` marker `absent`,
///   which disagree, so `unknown`) is gated as before AL48, on its 5-hour
///   window: denied by its 95 % row.
/// - `acct-n` (no marker and no 5-hour row, only a weekly row read now, so
///   `unknown` with no evidence: the account a verified one looks like when
///   only response headers pass the proxy) is gated on its weekly window
///   too, never left to the configured cap untested: admitted on a 10 %
///   week, refused on a 97 % one, and the decision records the derived
///   5-hour state `unknown` beside the window.
/// - A 5-hour row read after `acct-v`'s marker turns it `present` and its
///   next decision is the 5-hour gate's; without that row the decision after
///   is the weekly gate's again. Nothing is stored between decisions: each
///   is built from the rows alone.
///
/// With the driver's addendum: the weekly gate only admits or refuses, it
/// feeds no score term (`MAS-INV28`), so with three `absent` accounts all
/// admitted the selection's order is the shipped selection's order.
///
/// Vacuity guard: every trace has one candidate in each 5-hour state and an
/// `unknown` one with no 5-hour row, and one trace has a 5-hour row
/// appearing; the counts are asserted.
#[test]
fn test_weekly_gate_window_is_derived() {
    let marker_at = NOW_MS - 2 * HOUR_MS;
    let base_rows = |weekly_v_used: f64| {
        vec![
            marker("acct-p", FIVE_HOUR_LIMIT_API_SCOPE, "present", marker_at),
            window_row("acct-p", WindowKind::Rolling5h, 95.0, 4 * HOUR_MS, NOW_MS),
            window_row("acct-p", WindowKind::Weekly, 10.0, 72 * HOUR_MS, NOW_MS),
            marker("acct-v", FIVE_HOUR_LIMIT_API_SCOPE, "absent", marker_at),
            window_row(
                "acct-v",
                WindowKind::Rolling5h,
                95.0,
                HOUR_MS,
                marker_at - HOUR_MS,
            ),
            window_row(
                "acct-v",
                WindowKind::Weekly,
                weekly_v_used,
                72 * HOUR_MS,
                NOW_MS,
            ),
            marker(
                "acct-u",
                FIVE_HOUR_LIMIT_API_SCOPE,
                "present",
                marker_at - HOUR_MS,
            ),
            marker("acct-u", FIVE_HOUR_LIMIT_PAGE_SCOPE, "absent", marker_at),
            window_row("acct-u", WindowKind::Rolling5h, 95.0, 4 * HOUR_MS, NOW_MS),
            window_row("acct-u", WindowKind::Weekly, 10.0, 72 * HOUR_MS, NOW_MS),
            window_row(
                "acct-n",
                WindowKind::Weekly,
                weekly_v_used,
                72 * HOUR_MS,
                NOW_MS,
            ),
        ]
    };
    let admission = AdmissionInputs::new(LaunchClass::Scheduled);
    let names_all = ["acct-p", "acct-v", "acct-u", "acct-n"];
    let mut unknown_without_five_hour_row = 0;
    // One decision per candidate, alone, so each records its own outcome.
    let decide =
        |candidate: &AccountCandidate| select(std::slice::from_ref(candidate), 1, CAP, &admission);

    let mut states_seen: HashMap<FiveHourLimitState, usize> = HashMap::new();
    let mut traces = 0;
    let mut traces_with_every_state = 0;
    for weekly_v_used in [10.0, 97.0] {
        let candidates = candidates_from(&base_rows(weekly_v_used), &names_all, 3);
        let mut in_trace: HashMap<FiveHourLimitState, usize> = HashMap::new();
        for candidate in &candidates {
            *states_seen.entry(candidate.limits.five_hour_limit).or_default() += 1;
            *in_trace.entry(candidate.limits.five_hour_limit).or_default() += 1;
        }
        if [
            FiveHourLimitState::Present,
            FiveHourLimitState::Absent,
            FiveHourLimitState::Unknown,
        ]
        .iter()
        .all(|state| in_trace.contains_key(state))
        {
            traces_with_every_state += 1;
        }
        let by_name = |name: &str| {
            candidates.iter().find(|c| c.account.name == name).cloned().expect("candidate")
        };
        let p = by_name("acct-p");
        assert_eq!(p.limits.five_hour_limit, FiveHourLimitState::Present);
        let decision = decide(&p);
        assert!(decision.assignments.is_empty(), "{decision:?}");
        assert_eq!(
            decision.denied_windows,
            [GatingWindow::FiveHour],
            "{decision:?}"
        );

        let u = by_name("acct-u");
        assert_eq!(u.limits.five_hour_limit, FiveHourLimitState::Unknown);
        let decision = decide(&u);
        assert!(decision.assignments.is_empty(), "{decision:?}");
        assert_eq!(
            decision.denied_windows,
            [GatingWindow::FiveHour],
            "{decision:?}"
        );

        let v = by_name("acct-v");
        assert_eq!(v.limits.five_hour_limit, FiveHourLimitState::Absent);
        let decision = decide(&v);
        if weekly_v_used < 50.0 {
            assert_eq!(names(&decision), ["acct-v"], "{decision:?}");
            assert!(
                matches!(
                    decision.admissions[..],
                    [SlotAdmission::Admitted {
                        window: GatingWindow::Weekly,
                        ..
                    }]
                ),
                "{decision:?}"
            );
            assert_eq!(decision.admissions[0].as_str(), "weekly_admitted");
        } else {
            // 3 % of the week left, less the 10 % reserve: nothing fits.
            assert!(decision.assignments.is_empty(), "{decision:?}");
            assert_eq!(
                decision.denied_windows,
                [GatingWindow::Weekly],
                "{decision:?}"
            );
            let wait = decision.deferred.expect("a scheduled launch waits");
            assert_eq!(wait.cause, WEEKLY_ADMISSION_DEFERRED_CAUSE);
        }

        // `unknown`, no 5-hour row, a fresh weekly reading: the weekly gate.
        let n = by_name("acct-n");
        assert_eq!(n.limits.five_hour_limit, FiveHourLimitState::Unknown);
        assert!(n.limits.rolling_5h.is_none());
        let decision = decide(&n);
        if weekly_v_used < 50.0 {
            assert!(
                matches!(
                    decision.admissions[..],
                    [SlotAdmission::Admitted {
                        window: GatingWindow::Weekly,
                        ..
                    }]
                ),
                "{decision:?}"
            );
        } else {
            assert!(decision.assignments.is_empty(), "{decision:?}");
            assert_eq!(
                decision.denied_windows,
                [GatingWindow::Weekly],
                "{decision:?}"
            );
        }
        let (input, forecast) = gate_input_from_limits(&n.limits, 3, None, CAP, 0.15);
        let gate = admit(
            &input,
            &forecast.expect("rung 4 of the weekly window"),
            None,
            NOW_MS,
            &AdmissionConfig::default(),
        );
        assert_eq!(gate.window, GatingWindow::Weekly, "{gate:?}");
        assert_eq!(gate.five_hour_limit, FiveHourLimitState::Unknown);
        assert_eq!(gate.outcome.is_admitted(), weekly_v_used < 50.0, "{gate:?}");
        unknown_without_five_hour_row += 1;
        traces += 1;
    }

    // A 5-hour row read after the absent marker (from the usage API, so it
    // can flip the verdict): `acct-v` is `present` from the next decision,
    // gated on that row (95 % used: denied), whatever its weekly room.
    let before = candidates_from(&base_rows(10.0), &["acct-v"], 3)[0].limits.five_hour_limit;
    let mut rows = base_rows(10.0);
    rows.retain(|r| !(r.account_id == "claude:acct-v" && r.window_kind == WindowKind::Rolling5h));
    rows.push(window_row(
        "acct-v",
        WindowKind::Rolling5h,
        95.0,
        4 * HOUR_MS,
        NOW_MS,
    ));
    let reappeared = candidates_from(&rows, &["acct-v"], 3);
    *states_seen.entry(reappeared[0].limits.five_hour_limit).or_default() += 1;
    assert_eq!(
        reappeared[0].limits.five_hour_limit,
        FiveHourLimitState::Present
    );
    let decision = decide(&reappeared[0]);
    assert!(decision.assignments.is_empty(), "{decision:?}");
    assert_eq!(
        decision.denied_windows,
        [GatingWindow::FiveHour],
        "{decision:?}"
    );
    // The trace in which a 5-hour row appears: the same account, `absent`
    // and weekly-gated before, `present` and 5-hour-gated after.
    let five_hour_appeared = usize::from(
        before == FiveHourLimitState::Absent
            && reappeared[0].limits.five_hour_limit == FiveHourLimitState::Present
            && decision.denied_windows == [GatingWindow::FiveHour],
    );
    // Rebuilt from the first rows: the weekly gate again, nothing remembered.
    let again = candidates_from(&base_rows(10.0), &["acct-v"], 3);
    assert!(matches!(
        decide(&again[0]).admissions[..],
        [SlotAdmission::Admitted {
            window: GatingWindow::Weekly,
            ..
        }]
    ));

    // The weekly gate feeds no score: three `absent` accounts, every one
    // admitted, ordered by their weekly resets exactly as the shipped
    // selection orders them.
    let fleet = [
        absent("late", Some(weekly(10, 6 * 24 * HOUR_MS, 0)), 0),
        absent("early", Some(weekly(10, HOUR_MS, 0)), 0),
        absent("middle", Some(weekly(10, 40 * HOUR_MS, 0)), 0),
    ];
    let gated = select(&fleet, 6, CAP, &admission);
    assert_eq!(gated.admissions.len(), 6, "{gated:?}");
    assert!(
        gated.admissions.iter().all(|a| matches!(
            a,
            SlotAdmission::Admitted {
                window: GatingWindow::Weekly,
                ..
            }
        )),
        "{gated:?}"
    );
    let shipped: Vec<String> = select_assignments(
        &fleet,
        6,
        &weights(CAP),
        &RotationState::default(),
        &AgentSoftware::Claude,
        now(),
    )
    .into_iter()
    .map(|a| a.account_name)
    .collect();
    assert_eq!(names(&gated), shipped, "the weekly gate reorders nothing");
    assert_eq!(names(&gated)[0], "early", "{gated:?}");

    // Vacuity guard.
    assert_eq!(traces, 2);
    assert_eq!(traces_with_every_state, traces, "{states_seen:?}");
    for state in [
        FiveHourLimitState::Present,
        FiveHourLimitState::Absent,
        FiveHourLimitState::Unknown,
    ] {
        assert!(
            states_seen.get(&state).copied().unwrap_or(0) >= traces,
            "{state:?} in every trace: {states_seen:?}"
        );
    }
    assert_eq!(five_hour_appeared, 1);
    assert_eq!(unknown_without_five_hour_row, traces);
}

/// The worked case of `#mas-weekly-admission` § The rule, 27 hours before
/// the weekly reset: the gate's input built from the seeded weekly row, with
/// the live sessions `(b_i, d_i)` of the case.
fn worked_case(
    week: RateLimitInfo,
    scale: f64,
) -> (ah_credentials::admission::AccountGateInput, SessionForecast) {
    let (mut input, _) =
        gate_input_from_limits(&absent("acct-w", Some(week), 0).limits, 0, None, CAP, 0.15);
    input.live = [(1.0, 4), (0.5, 10), (0.25, 26)]
        .into_iter()
        .map(|(burn, hours)| LiveSession {
            burn_per_hour: burn * scale,
            spent: 0.0,
            total: None,
            remaining_ms: Some(hours * HOUR_MS),
        })
        .collect();
    let candidate = SessionForecast {
        burn_p50: 0.5 * scale,
        burn_p90: 0.5 * scale,
        total_p50: None,
        total_p90: None,
        level: Some(EstimatorLevel::AgentPool),
        duration_ms: Some(48 * HOUR_MS),
    };
    (input, candidate)
}

fn weekly_terms(decision: &AdmissionDecision) -> ah_credentials::admission::WeeklyBudget {
    assert_eq!(decision.window, GatingWindow::Weekly, "{decision:?}");
    decision.weekly.expect("the weekly gate decided")
}

/// SEL-T-127 and SEL-T-128, MUT-108, MUT-109, MUT-112: the worked case of
/// `#mas-weekly-admission` to the digit. `C-hat_w = 100`, 66 % used
/// (`C-hat_w rf = 34`), 27 hours to the reset (`taper = 0.5`, `R = 0.5 *
/// max(10, 1.75) = 5`), live sessions `(1.0/h, 4 h)`, `(0.5/h, 10 h)`,
/// `(0.25/h, 26 h)` counting `4 + 5 + 6.5 = 15.5`, and a candidate at
/// `0.5/h` expected to run 48 hours, which passes the reset and counts
/// `0.5 * 27 = 13.5`, not 24. Projected 29 against a budget of `34 - 5 = 29`:
/// admitted at equality; at 67 % used (budget 28) refused, load `29/28`. A
/// row reporting counts (1 000 units, 340 left; burns ten times larger)
/// decides identically. With the same 34 points left and no live session,
/// the nearer the reset the more such candidates the gate admits.
///
/// Vacuity guard: at least 3 live sessions, and a candidate whose duration
/// passes the reset.
#[test]
fn test_weekly_admission_rule_and_reset_horizon() {
    let reset = 27 * HOUR_MS;
    let decide = |input: &ah_credentials::admission::AccountGateInput,
                  candidate: &SessionForecast| {
        admit(input, candidate, None, NOW_MS, &AdmissionConfig::default())
    };

    // Percent-only, at equality.
    let (input, candidate) = worked_case(weekly(66, reset, 0), 1.0);
    assert!(input.live.len() >= 3, "vacuity: live sessions");
    assert!(
        candidate.duration_ms.expect("duration") > reset,
        "vacuity: the candidate outlives the reset"
    );
    let at_equality = decide(&input, &candidate);
    let terms = weekly_terms(&at_equality);
    assert_close(terms.capacity, 100.0, "C-hat_w");
    assert_close(terms.remaining, 34.0, "C-hat_w rf");
    assert_eq!(terms.time_left_ms, reset);
    assert_close(terms.reserve, 5.0, "R(27 h)");
    assert_close(terms.projected, 29.0, "15.5 live + 13.5 candidate");
    let headroom = at_equality.headroom.expect("headroom");
    assert_close(headroom.budget, 29.0, "budget");
    assert_close(headroom.projected, 29.0, "projected");
    assert!(
        matches!(at_equality.outcome, AdmissionOutcome::Admitted { load } if (load - 1.0).abs() < 1e-9),
        "admitted at equality: {at_equality:?}"
    );

    // One point of quota short.
    let (input, candidate) = worked_case(weekly(67, reset, 0), 1.0);
    let short = decide(&input, &candidate);
    assert_close(weekly_terms(&short).remaining, 33.0, "C-hat_w rf");
    assert!(
        matches!(short.outcome, AdmissionOutcome::Denied { load } if (load - 29.0 / 28.0).abs() < 1e-9),
        "refused one point short: {short:?}"
    );

    // The absolute-capacity row decides the same, at the same loads.
    for (remaining, expected) in [(340, at_equality.outcome), (330, short.outcome)] {
        let (input, candidate) = worked_case(weekly_counts(1_000, remaining, reset), 10.0);
        let counted = decide(&input, &candidate);
        let terms = weekly_terms(&counted);
        assert_close(terms.capacity, 1_000.0, "C-hat_w in units");
        match (counted.outcome, expected) {
            (AdmissionOutcome::Admitted { load: a }, AdmissionOutcome::Admitted { load: b })
            | (AdmissionOutcome::Denied { load: a }, AdmissionOutcome::Denied { load: b }) => {
                assert_close(a, b, "same load in units and in points");
            }
            other => panic!("percent-only and counts disagree: {other:?}"),
        }
    }

    // The consumption stops at the reset: the same candidate expected to end
    // before it counts its whole duration.
    let (input, short_candidate) = worked_case(weekly(66, reset, 0), 1.0);
    let ends_first = SessionForecast {
        duration_ms: Some(10 * HOUR_MS),
        ..short_candidate
    };
    assert_close(
        weekly_terms(&decide(&input, &ends_first)).projected,
        15.5 + 5.0,
        "a session that ends before the reset counts b d",
    );

    // SEL-T-128: the same 34 points admit more sessions the nearer the reset
    // (the counted horizon `min(d, T_r)` shrinks, and so does the reserve).
    let mut admitted_by_horizon = Vec::new();
    for hours in [72, 27, 12, 3] {
        let (mut input, candidate) = worked_case(weekly(66, hours * HOUR_MS, 0), 1.0);
        input.live.clear();
        let mut admitted = 0;
        while admitted < 1_000 && decide(&input, &candidate).outcome.is_admitted() {
            ah_credentials::admission::join_live_set(&mut input, &candidate);
            admitted += 1;
        }
        admitted_by_horizon.push(admitted);
    }
    // 72 h: 24 / 24; 27 h: 29 / 13.5; 12 h: (34 - 10/7) / 6; 3 h: 34 / 1.5.
    assert_eq!(admitted_by_horizon, [1, 2, 5, 22]);
}

/// SEL-T-130, MUT-111 (`OD-40`, `OD-41`): an `absent` account is bounded by
/// the configured cap while its weekly gate decides, and by the smaller of
/// the configured cap and 2 while the gate is `Unavailable`: its weekly
/// reading is older than `telemetry-max-age` (15 min), it has no weekly
/// reading, or the candidate has no estimator level. A weekly refusal is a
/// stage-2 denial: the refused account takes no slot, is on the denied list,
/// a scheduled launch waits with the weekly cause, and only an interactive
/// launch's reasoned override is placed on it (`weekly_override`).
///
/// Vacuity guard: one decision in each of the available, stale and
/// no-estimator states, each recording its own outcome.
#[test]
fn test_weekly_gate_failsafe_cap() {
    let scheduled = AdmissionInputs::new(LaunchClass::Scheduled);
    // The state each decision recorded, for the vacuity guard.
    let mut states: Vec<&'static str> = Vec::new();

    // Available: the weekly gate decides, the configured cap bounds it.
    for cap in [CAP, 50] {
        let fleet = [absent("acct-a", Some(weekly(10, 72 * HOUR_MS, 0)), 0)];
        let available = select(&fleet, 60, cap, &scheduled);
        assert_eq!(available.assignments.len(), cap as usize, "{available:?}");
        assert!(
            available.admissions.iter().all(|a| matches!(
                a,
                SlotAdmission::Admitted {
                    window: GatingWindow::Weekly,
                    ..
                }
            )),
            "{available:?}"
        );
        states.push(available.admissions[0].as_str());
        let mut full = fleet[0].clone();
        full.concurrent_sessions = cap;
        let at_cap = select(std::slice::from_ref(&full), 1, cap, &scheduled);
        assert!(
            at_cap.assignments.is_empty() && at_cap.denied.is_empty(),
            "{at_cap:?}"
        );
    }

    // Unavailable: the shipped cap of 2. Returns the recorded reason.
    let unavailable =
        |selection: &AdmittedSelection, expected: fn(UnavailableReason) -> bool| -> &'static str {
            assert_eq!(selection.assignments.len(), 2, "{selection:?}");
            assert!(
                selection.admissions.iter().all(|a| match a {
                    SlotAdmission::Unavailable {
                        why,
                        window: GatingWindow::Weekly,
                    } => expected(*why),
                    _ => false,
                }),
                "{selection:?}"
            );
            assert_eq!(selection.admissions[0].as_str(), "weekly_unavailable");
            match selection.admissions[0] {
                SlotAdmission::Unavailable { why, .. } => why.as_str(),
                _ => "not unavailable",
            }
        };
    let stale = [absent(
        "acct-s",
        Some(weekly(10, 72 * HOUR_MS, 16 * MINUTE_MS)),
        0,
    )];
    states.push(unavailable(&select(&stale, 30, CAP, &scheduled), |why| {
        why == UnavailableReason::StaleReading {
            age_ms: 16 * MINUTE_MS,
        }
    }));
    // A reading exactly `telemetry-max-age` old is still usable.
    let edge = [absent(
        "acct-e",
        Some(weekly(10, 72 * HOUR_MS, 15 * MINUTE_MS)),
        0,
    )];
    assert_eq!(select(&edge, 30, CAP, &scheduled).assignments.len(), 25);

    let no_level = AdmissionInputs {
        candidate: Some(SessionForecast {
            burn_p50: 0.1,
            burn_p90: 0.1,
            total_p50: None,
            total_p90: None,
            level: None,
            duration_ms: None,
        }),
        ..AdmissionInputs::new(LaunchClass::Scheduled)
    };
    let fresh = [absent("acct-n", Some(weekly(10, 72 * HOUR_MS, 0)), 0)];
    states.push(unavailable(&select(&fresh, 30, CAP, &no_level), |why| {
        why == UnavailableReason::NoEstimate
    }));
    let unread = [absent("acct-r", None, 0)];
    unavailable(&select(&unread, 30, CAP, &scheduled), |why| {
        why == UnavailableReason::NoReading
    });
    // A configured cap below 2 bounds every state.
    assert_eq!(select(&stale, 30, 1, &scheduled).assignments.len(), 1);
    assert_eq!(select(&fresh, 30, 1, &scheduled).assignments.len(), 1);

    // A weekly refusal, at the cap or under it, is a denial no fallback
    // takes: 97 % used leaves nothing above the reserve.
    let refused = |live| absent("acct-x", Some(weekly(97, 72 * HOUR_MS, 0)), live);
    for live in [3, CAP] {
        let waits = select(&[refused(live)], 1, CAP, &scheduled);
        assert!(waits.assignments.is_empty(), "{waits:?}");
        assert_eq!(names_denied(&waits), ["acct-x"]);
        assert_eq!(waits.denied_windows, [GatingWindow::Weekly]);
        let wait = waits.deferred.expect("a scheduled launch waits");
        assert_eq!(wait.cause, WEEKLY_ADMISSION_DEFERRED_CAUSE);
        assert!(wait.retry_after_ms > 0, "{wait:?}");
    }
    // Beside an account the gate admits, the refused one takes nothing.
    let mixed = select(
        &[
            refused(3),
            absent("acct-a", Some(weekly(10, 72 * HOUR_MS, 0)), 0),
        ],
        5,
        CAP,
        &scheduled,
    );
    assert_eq!(names(&mixed), ["acct-a"; 5], "{mixed:?}");
    // Interactive: the reasoned override, named as the weekly gate's.
    let interactive = select(
        &[refused(3)],
        1,
        CAP,
        &AdmissionInputs::new(LaunchClass::Interactive),
    );
    assert_eq!(names(&interactive), ["acct-x"], "{interactive:?}");
    assert_eq!(interactive.admissions[0].as_str(), "weekly_override");
    assert!(
        interactive.admissions[0]
            .warning()
            .is_some_and(|w| w.contains("weekly admission gate")),
        "{interactive:?}"
    );

    // Vacuity guard: available, stale and no-estimator each decided, as
    // recorded by the decisions themselves.
    for state in ["weekly_admitted", "stale_reading", "no_estimate"] {
        assert!(states.contains(&state), "{state} not decided: {states:?}");
    }
}

fn names_denied(selection: &AdmittedSelection) -> Vec<&str> {
    selection.denied.iter().map(|(name, _)| name.as_str()).collect()
}

/// SEL-T-134, MUT-114 (`OD-37`, decided by the operator on 2026-11-17): the
/// weekly reserve is `R0` (10 % of the capacity) at and above 48 hours to the
/// reset, 0 at and below 6 hours, linear between (half of `R0` at 27 hours)
/// and monotone; the one-hour floor of live burn is 0 whenever the taper is
/// 0. Decisions at 49, 27, 7, 6 and 5 hours to the reset of one account with
/// 10 points of its week left and three live sessions at `1/h` for 2 hours
/// (6 points) plus a like candidate (2 points): the constant reserve `R0 =
/// 10` would leave no budget and refuse all five; the tapered one refuses at
/// 49 and 27 hours (budgets 0 and 5) and admits at 7, 6 and 5 hours.
///
/// Vacuity guard: decisions at 49, 27, 7, 6 and 5 hours, and at least one
/// that the constant reserve refuses and the taper admits.
#[test]
fn test_weekly_reserve_tapers() {
    let cfg = WeeklyAdmissionConfig::default();
    // The taper itself.
    assert_close(cfg.reserve(100.0, 0.0, 49 * HOUR_MS), 10.0, "R(49 h)");
    assert_close(cfg.reserve(100.0, 0.0, 48 * HOUR_MS), 10.0, "R(48 h)");
    assert_close(cfg.reserve(100.0, 0.0, 27 * HOUR_MS), 5.0, "R(27 h)");
    assert_close(cfg.reserve(100.0, 0.0, 7 * HOUR_MS), 10.0 / 42.0, "R(7 h)");
    assert_close(cfg.reserve(100.0, 0.0, 6 * HOUR_MS), 0.0, "R(6 h)");
    assert_close(cfg.reserve(100.0, 0.0, 5 * HOUR_MS), 0.0, "R(5 h)");
    // The floor: one hour of a 30/h live burn, tapering with the reserve.
    assert_close(
        cfg.reserve(100.0, 30.0, 49 * HOUR_MS),
        30.0,
        "floor far out",
    );
    assert_close(cfg.reserve(100.0, 30.0, 27 * HOUR_MS), 15.0, "floor tapers");
    assert_close(cfg.reserve(100.0, 30.0, 6 * HOUR_MS), 0.0, "floor at 6 h");
    assert_close(cfg.reserve(100.0, 30.0, 5 * HOUR_MS), 0.0, "floor at 5 h");
    // Monotone in `T_r`, minute by minute from 0 to 60 hours.
    let mut previous = 0.0;
    for minute in 0..=60 * 60 {
        let reserve = cfg.reserve(100.0, 3.0, minute * MINUTE_MS);
        assert!(reserve + 1e-12 >= previous, "R falls at minute {minute}");
        previous = reserve;
    }

    let decide = |hours: i64, burn: f64, duration_h: i64| {
        let (mut input, _) = gate_input_from_limits(
            &absent("acct-t", Some(weekly(90, hours * HOUR_MS, 0)), 0).limits,
            0,
            None,
            CAP,
            0.15,
        );
        input.live = (0..3)
            .map(|_| LiveSession {
                burn_per_hour: burn,
                spent: 0.0,
                total: None,
                remaining_ms: Some(duration_h * HOUR_MS),
            })
            .collect();
        let candidate = SessionForecast {
            burn_p50: 1.0,
            burn_p90: 1.0,
            total_p50: None,
            total_p90: None,
            level: Some(EstimatorLevel::AgentPool),
            duration_ms: Some(2 * HOUR_MS),
        };
        admit(
            &input,
            &candidate,
            None,
            NOW_MS,
            &AdmissionConfig::default(),
        )
    };
    let mut decisions = Vec::new();
    let mut constant_refuses_taper_admits = 0;
    for (hours, admitted, reserve) in [
        (49, false, 10.0),
        (27, false, 5.0),
        (7, true, 10.0 / 42.0),
        (6, true, 0.0),
        (5, true, 0.0),
    ] {
        let decision = decide(hours, 1.0, 2);
        let terms = weekly_terms(&decision);
        assert_close(terms.remaining, 10.0, "10 points left");
        assert_close(terms.projected, 8.0, "3 x 2 + 2");
        assert_close(terms.reserve, reserve, "R(T_r)");
        assert_eq!(
            decision.outcome.is_admitted(),
            admitted,
            "{hours} h: {decision:?}"
        );
        let r0 = 0.10 * terms.capacity;
        if decision.outcome.is_admitted() && terms.remaining - r0 < terms.projected {
            constant_refuses_taper_admits += 1;
        }
        decisions.push(hours);
    }
    // At 5 hours with a live burn of 15/h (above `R0` per hour) for a
    // quarter hour more each: the floor would be 15, but the taper is 0, so
    // it is too, and 3.75 + 2 fits in the 10 points.
    let quarter = {
        let (mut input, _) = gate_input_from_limits(
            &absent("acct-t", Some(weekly(90, 5 * HOUR_MS, 0)), 0).limits,
            0,
            None,
            CAP,
            0.15,
        );
        input.live = (0..3)
            .map(|_| LiveSession {
                burn_per_hour: 5.0,
                spent: 0.0,
                total: None,
                remaining_ms: Some(15 * MINUTE_MS),
            })
            .collect();
        let candidate = SessionForecast {
            burn_p50: 1.0,
            burn_p90: 1.0,
            total_p50: None,
            total_p90: None,
            level: Some(EstimatorLevel::AgentPool),
            duration_ms: Some(2 * HOUR_MS),
        };
        admit(
            &input,
            &candidate,
            None,
            NOW_MS,
            &AdmissionConfig::default(),
        )
    };
    let terms = weekly_terms(&quarter);
    assert_close(terms.projected, 3.75 + 2.0, "3 x 5/4 + 2");
    assert_close(terms.reserve, 0.0, "the floor of 15 is tapered to 0");
    assert!(quarter.outcome.is_admitted(), "{quarter:?}");
    // Far from the reset the same live burn sets the reserve by its floor.
    assert_close(
        cfg.reserve(100.0, 15.0, 49 * HOUR_MS),
        15.0,
        "floor above R0",
    );

    // Vacuity guard.
    assert_eq!(decisions, [49, 27, 7, 6, 5]);
    assert!(
        constant_refuses_taper_admits >= 1,
        "no case the taper decides"
    );
}
