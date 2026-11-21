// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EWS8 step 2: the five-hour (binding-window) admission gate wired into the
//! selection library as stage 2 of `MAS-INV1`
//! (`specs/Credentials-Management.md` § Five-hour admission and § Integration
//! into selection; `specs/Account-Selection-Test-Strategy.md` SEL-T-601,
//! SEL-T-108, SEL-T-110, SEL-T-113, SEL-P-S10).
//!
//! # Test doubles
//!
//! None. Every test calls the production entry point
//! (`ah_credentials::select_assignments_admitted` and its repository-policy
//! variant) over in-memory [`AccountCandidate`] values whose usage windows
//! are the [`RateLimitInfo`] rows the account limits telemetry hands both
//! selection sites. The fixtures are invented; no credential is involved.

use std::collections::HashMap;

use ah_credentials::account_limits::AccountLimits;
use ah_credentials::admission::{
    AdmissionConfig, EstimatorLevel, GatingWindow, SessionForecast, UnavailableReason,
    admission_eta,
};
use ah_credentials::{
    Account, AccountCandidate, AdmissionInputs, AgentSoftware, LaunchClass, PolicyWeights,
    RateLimitInfo, RotationState, SHIPPED_MAX_CONCURRENT_PER_ACCOUNT, SlotAdmission,
    gate_input_from_limits, reset_ordering_decided_admitted, select_assignments,
    select_assignments_admitted,
};
use chrono::{DateTime, Duration, Utc};

const NOW_SECS: i64 = 1_800_000_000;
const HOUR: i64 = 3_600;
/// `C-hat` of every fixture's 5-hour window, in requests.
const CAPACITY: u64 = 100_000;

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(NOW_SECS, 0).expect("timestamp")
}

/// A 5-hour window read now that reports counts (`C-hat = CAPACITY`), with
/// `used` of it spent and its reset `reset_in_secs` from now.
fn five_hour(used: u64, reset_in_secs: i64) -> RateLimitInfo {
    RateLimitInfo {
        requests_limit: Some(CAPACITY),
        requests_remaining: Some(CAPACITY - used),
        reset_at: Some(now() + Duration::seconds(reset_in_secs)),
        window_seconds: Some(5 * 3_600),
        observed_at: now(),
        ..RateLimitInfo::default()
    }
}

/// A weekly window 10 % used whose reset is `reset_in_hours` away: an hour
/// away is deep past the 2-day depletion target (a near-saturated overdue
/// boost); 6 days away is before the target (no boost).
fn weekly(reset_in_hours: i64) -> RateLimitInfo {
    RateLimitInfo {
        usage_percent: Some(10),
        reset_at: Some(now() + Duration::hours(reset_in_hours)),
        window_seconds: Some(7 * 86_400),
        observed_at: now(),
        ..RateLimitInfo::default()
    }
}

fn candidate(
    name: &str,
    five: Option<RateLimitInfo>,
    week: Option<RateLimitInfo>,
    live: u32,
) -> AccountCandidate {
    AccountCandidate {
        account: Account::new(name.to_string(), AgentSoftware::Claude),
        limits: AccountLimits {
            rolling_5h: five,
            weekly: week,
            ..AccountLimits::default()
        },
        concurrent_sessions: live,
        overdue_target_seconds: None,
    }
}

fn weights(cap: u32) -> PolicyWeights {
    PolicyWeights {
        max_concurrent_per_account: cap,
        ..PolicyWeights::default()
    }
}

fn burn(b: f64) -> SessionForecast {
    SessionForecast {
        burn_p50: b,
        burn_p90: b,
        total_p50: None,
        total_p90: None,
        level: Some(EstimatorLevel::AgentPool),
        duration_ms: None,
    }
}

fn names(selection: &ah_credentials::AdmittedSelection) -> Vec<&str> {
    selection.assignments.iter().map(|a| a.account_name.as_str()).collect()
}

fn select(
    candidates: &[AccountCandidate],
    slots: usize,
    weights: &PolicyWeights,
    admission: &AdmissionInputs,
) -> ah_credentials::AdmittedSelection {
    select_assignments_admitted(
        candidates,
        slots,
        weights,
        &RotationState::default(),
        &AgentSoftware::Claude,
        now(),
        &[],
        admission,
    )
}

/// The fixture of SEL-P-S10: `overdue` carries the largest overdue boost and
/// is denied by the gate (95 % of its window spent, 4 hours left); `fresh` has
/// no boost and room for the session.
fn overdue_but_denied() -> Vec<AccountCandidate> {
    vec![
        candidate(
            "overdue",
            Some(five_hour(95_000, 4 * HOUR)),
            Some(weekly(1)),
            1,
        ),
        candidate(
            "fresh",
            Some(five_hour(0, 4 * HOUR)),
            Some(weekly(6 * 24)),
            0,
        ),
    ]
}

/// SEL-T-601 / SEL-P-S10 (`MAS-INV1`, `MAS-INV2`, `MAS-INV28`; MUT-20): the
/// gate runs before the scores and the boost, so the account it denies is
/// never chosen, for any overdue weight up to the largest finite one. Without
/// the stage (the shipped pipeline) the same fixture picks the overdue
/// account: the order of the stages decides the result.
#[test]
fn sel_t_601_admission_precedes_the_scores_and_the_boost() {
    let candidates = overdue_but_denied();
    let admission = AdmissionInputs::new(LaunchClass::Interactive);
    for w_overdue in [0.0, 1.0, 2_500.0, 1.0e12, f64::MAX] {
        let weights = PolicyWeights {
            w_overdue,
            ..weights(25)
        };
        let selection = select(&candidates, 1, &weights, &admission);
        assert_eq!(names(&selection), ["fresh"], "w_overdue = {w_overdue}");
        assert!(
            matches!(selection.admissions[..], [SlotAdmission::Admitted { .. }]),
            "{:?}",
            selection.admissions
        );
        assert_eq!(selection.denied.len(), 1);
        assert_eq!(selection.denied[0].0, "overdue");
        assert!(selection.denied[0].1 > 1.0);
        let shipped = select_assignments(
            &candidates,
            1,
            &weights,
            &RotationState::default(),
            &AgentSoftware::Claude,
            now(),
        );
        if w_overdue >= 2_500.0 {
            assert_eq!(
                shipped[0].account_name, "overdue",
                "w_overdue = {w_overdue}"
            );
        }
    }
}

/// `MAS-AREQ7`'s decision reason through the admission-aware selection
/// (`reset_ordering_decided_admitted`): with the agent's target never
/// arriving and the boost coming only from the account's own target
/// (`[credentials.selection.overdue-boost.accounts]`), the boost still decided
/// the pick, so the neutral run must drop the account's own target as
/// `reset_ordering_decided_with_tiers` does. Both accounts pass the gate.
#[test]
fn the_reset_ordering_reason_neutralises_per_account_targets() {
    let mut candidates = vec![
        candidate("fresh", Some(five_hour(0, 4 * HOUR)), Some(weekly(1)), 0),
        // The same weekly reset as `fresh`, so the weekly pressure is equal;
        // a partly spent 5-hour window and one live session: still admitted,
        // but ranked below `fresh` by the other terms.
        candidate(
            "overdue",
            Some(five_hour(40_000, 4 * HOUR)),
            Some(weekly(1)),
            1,
        ),
    ];
    let admission = AdmissionInputs::new(LaunchClass::Interactive);
    let only_own_target = PolicyWeights {
        overdue_target_seconds: f64::INFINITY,
        ..weights(25)
    };
    // With no target at all the boost is neutral and the other terms pick
    // `fresh`: what the boost has to overturn.
    let neutral = select(&candidates, 1, &only_own_target, &admission);
    assert_eq!(names(&neutral), ["fresh"], "{neutral:?}");

    candidates[1].overdue_target_seconds = Some(2.0 * 86_400.0);
    let boosted = select(&candidates, 1, &only_own_target, &admission);
    assert_eq!(names(&boosted), ["overdue"], "{boosted:?}");
    assert!(matches!(
        boosted.admissions[..],
        [SlotAdmission::Admitted { .. }]
    ));
    assert!(reset_ordering_decided_admitted(
        &candidates,
        &only_own_target,
        &RotationState::default(),
        &AgentSoftware::Claude,
        now(),
        &[],
        &admission,
        "overdue",
    ));
}

/// OD-10, the cap of EWS8 step 2 (the manager's decision of 2026-11-15):
/// with the gate unavailable (here a reading older than `telemetry-max-age`)
/// the shipped cap of 2 applies although 25 is configured, which is what
/// [`AdmissionInputs::new`] and both sites use; `no_telemetry_cap: None`
/// would apply the configured cap. An account with no reading of any window
/// is unavailable for `NoReading` and keeps 2; one that reports only a fresh
/// weekly reading is decided by the weekly gate and takes the configured 25
/// (`OD-40`, decided 2026-11-17; `MAS-AREQ9`; SEL-T-135). With the gate available the configured 25
/// is only the fail-safe, and the rung-4 default admits exactly 25 sessions
/// on a fresh window (SEL-T-121 through the wiring). A percent-only window is
/// available (operator ruling 2026-11-15: capacity 100, in points).
#[test]
fn unavailable_falls_back_to_the_shipped_cap_and_available_allows_the_fail_safe() {
    let percent_only = RateLimitInfo {
        usage_percent: Some(0),
        reset_at: Some(now() + Duration::hours(5)),
        window_seconds: Some(5 * 3_600),
        observed_at: now(),
        ..RateLimitInfo::default()
    };
    let stale = RateLimitInfo {
        observed_at: now() - Duration::minutes(20),
        ..percent_only.clone()
    };
    let scheduled = AdmissionInputs::new(LaunchClass::Scheduled);
    assert_eq!(
        scheduled.no_telemetry_cap,
        Some(SHIPPED_MAX_CONCURRENT_PER_ACCOUNT)
    );
    let unavailable = select(
        &[candidate("p", Some(stale.clone()), None, 0)],
        30,
        &weights(25),
        &scheduled,
    );
    assert_eq!(unavailable.assignments.len(), 2, "{unavailable:?}");
    assert!(unavailable.admissions.iter().all(|a| matches!(
        a,
        SlotAdmission::Unavailable {
            why: UnavailableReason::StaleReading { .. },
            window: GatingWindow::FiveHour,
        }
    )));
    assert!(unavailable.deferred.is_none(), "the cap is not a denial");
    // An account with no reading of any window is unavailable too, for
    // `NoReading`: 2, never widened (`OD-40` widens only an account that is
    // read).
    let unread = select(
        &[candidate("n", None, None, 0)],
        30,
        &weights(25),
        &scheduled,
    );
    assert_eq!(unread.assignments.len(), 2, "{unread:?}");
    assert!(unread.admissions.iter().all(|a| *a
        == SlotAdmission::Unavailable {
            why: UnavailableReason::NoReading,
            window: GatingWindow::FiveHour,
        }));
    // One that reports only a fresh weekly reading (5-hour state unknown):
    // the weekly gate decides, under the configured 25 (`OD-40`, `MAS-AREQ9`).
    let no_window = select(
        &[candidate("w", None, Some(weekly(3 * 24)), 0)],
        30,
        &weights(25),
        &scheduled,
    );
    assert_eq!(no_window.assignments.len(), 25, "{no_window:?}");
    assert!(no_window.admissions.iter().all(|a| matches!(
        a,
        SlotAdmission::Admitted {
            window: GatingWindow::Weekly,
            ..
        }
    )));
    assert!(no_window.deferred.is_none(), "the cap is not a denial");
    // Without the shipped bound the configured cap would apply.
    let unbounded = AdmissionInputs {
        no_telemetry_cap: None,
        ..AdmissionInputs::new(LaunchClass::Scheduled)
    };
    let configured = select(
        &[candidate("p", Some(stale), None, 0)],
        30,
        &weights(25),
        &unbounded,
    );
    assert_eq!(configured.assignments.len(), 25, "{configured:?}");

    // A fresh percent-only window is gated in points: 25 admitted.
    let points = select(
        &[candidate("p", Some(percent_only.clone()), None, 0)],
        30,
        &weights(25),
        &scheduled,
    );
    assert_eq!(points.assignments.len(), 25, "{points:?}");
    assert!(points.admissions.iter().all(|a| matches!(a, SlotAdmission::Admitted { .. })));

    // Fresh window, counts reported: the gate decides and admits all 25 (the
    // 25th fits exactly, W5's equality); the fail-safe cap then stops the
    // placement. The 26th would not fit the window either, so the gate
    // denies the account at its cap, and a denial at the cap is a denial (the
    // manager decision of 2026-11-16, SEL-T-125): the 26th slot waits.
    let available = select(
        &[candidate("c", Some(five_hour(0, 5 * HOUR)), None, 0)],
        30,
        &weights(25),
        &scheduled,
    );
    assert_eq!(available.assignments.len(), 25, "{available:?}");
    assert!(available.admissions.iter().all(|a| matches!(a, SlotAdmission::Admitted { .. })));
    assert_eq!(
        available.deferred.as_ref().map(|wait| wait.account_name.as_str()),
        Some("c"),
        "{available:?}"
    );
    // With 1 % of the window spent the 25th no longer fits: 24 are admitted
    // and the 25th waits.
    let used = select(
        &[candidate("c", Some(five_hour(1_000, 5 * HOUR)), None, 0)],
        30,
        &weights(25),
        &scheduled,
    );
    assert_eq!(used.assignments.len(), 24, "{used:?}");
    let wait = used.deferred.as_ref().expect("the 25th waits");
    assert_eq!(wait.account_name, "c");
    assert!(wait.retry_after_ms > 0);

    // A tiny burn would admit far more, but 25 is the fail-safe hard cap.
    let tiny = AdmissionInputs {
        candidate: Some(burn(1.0)),
        ..AdmissionInputs::new(LaunchClass::Scheduled)
    };
    let capped = select(
        &[candidate("c", Some(five_hour(0, 5 * HOUR)), None, 0)],
        40,
        &weights(25),
        &tiny,
    );
    assert_eq!(capped.assignments.len(), 25);
    assert!(
        capped.deferred.is_none(),
        "the fail-safe cap is not a denial"
    );

    // A caller's calibrated capacity replaces the 100 of a percent-only
    // window; on a fresh window the rung-4 default scales with it.
    let calibrated = AdmissionInputs {
        calibrated_capacity: HashMap::from([("p".to_string(), CAPACITY as f64)]),
        ..AdmissionInputs::new(LaunchClass::Scheduled)
    };
    let decided = select(
        &[candidate("p", Some(percent_only), None, 0)],
        30,
        &weights(25),
        &calibrated,
    );
    assert_eq!(decided.assignments.len(), 25);
}

/// SEL-T-108 through the wiring (W16): 50 simultaneous slots on three fresh
/// accounts, each candidate burning 3 000 per hour (15 000 over the window):
/// 5 per account, 15 placed, the rest wait; at 10 000 per hour one each. The
/// cap-only baseline (a 5-hour row with no capacity known, or no reading of
/// any window) places 6, two per account.
#[test]
fn sel_t_108_slots_are_placed_one_at_a_time() {
    let fleet = [
        candidate("a", Some(five_hour(0, 5 * HOUR)), None, 0),
        candidate("b", Some(five_hour(0, 5 * HOUR)), None, 0),
        candidate("c", Some(five_hour(0, 5 * HOUR)), None, 0),
    ];
    for (b, per_account) in [(3_000.0, 5), (10_000.0, 1)] {
        let admission = AdmissionInputs {
            candidate: Some(burn(b)),
            ..AdmissionInputs::new(LaunchClass::Automated)
        };
        let selection = select(&fleet, 50, &weights(25), &admission);
        let mut per: HashMap<&str, usize> = HashMap::new();
        for name in names(&selection) {
            *per.entry(name).or_default() += 1;
        }
        assert_eq!(selection.assignments.len(), 3 * per_account, "b = {b}");
        assert!(per.values().all(|n| *n == per_account), "{per:?}");
        assert!(selection.deferred.is_some(), "the rest wait");
    }
    let shipped_bound = AdmissionInputs {
        no_telemetry_cap: Some(SHIPPED_MAX_CONCURRENT_PER_ACCOUNT),
        ..AdmissionInputs::new(LaunchClass::Automated)
    };
    let no_capacity = RateLimitInfo {
        observed_at: now(),
        ..RateLimitInfo::default()
    };
    let cap_only: Vec<AccountCandidate> = ["a", "b", "c"]
        .iter()
        .map(|name| candidate(name, Some(no_capacity.clone()), None, 0))
        .collect();
    let selection = select(&cap_only, 50, &weights(25), &shipped_bound);
    assert_eq!(selection.assignments.len(), 6);
    assert!(selection.admissions.iter().all(|a| *a
        == SlotAdmission::Unavailable {
            why: UnavailableReason::NoCapacity,
            window: GatingWindow::FiveHour,
        }));
    let no_window: Vec<AccountCandidate> =
        ["a", "b", "c"].iter().map(|name| candidate(name, None, None, 0)).collect();
    let selection = select(&no_window, 50, &weights(25), &shipped_bound);
    assert_eq!(selection.assignments.len(), 6);
    assert!(selection.admissions.iter().all(|a| *a
        == SlotAdmission::Unavailable {
            why: UnavailableReason::NoReading,
            window: GatingWindow::FiveHour,
        }));
}

/// SEL-T-110 (the library half, W6 in kind): when no account passes, an
/// interactive launch is never refused: it is placed on the account with the
/// lowest load with `five_hour_override` and a warning carrying the overshoot,
/// the shared sessions and the eta; a scheduled one waits until the earliest
/// eta of the denied accounts (`Wait { eta }`). A denial on an account with
/// live sessions closes it, and the row is returned for the caller to keep.
#[test]
fn sel_t_110_no_pass_overrides_interactive_and_defers_the_rest() {
    let fleet = [
        candidate("x", Some(five_hour(90_000, 4 * HOUR)), None, 3),
        candidate("y", Some(five_hour(70_000, 2 * HOUR)), None, 2),
        candidate("z", Some(five_hour(97_000, 4 * HOUR)), None, 1),
    ];
    // A heavy candidate (20 000 per hour) against live sessions at the
    // rung-4 default: every account denies it.
    let interactive = AdmissionInputs {
        candidate: Some(burn(20_000.0)),
        ..AdmissionInputs::new(LaunchClass::Interactive)
    };
    let selection = select(&fleet, 1, &weights(25), &interactive);
    assert_eq!(selection.denied.len(), 3, "{selection:?}");
    let lowest = selection
        .denied
        .iter()
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .expect("denied")
        .clone();
    assert_eq!(names(&selection), [lowest.0.as_str()]);
    let SlotAdmission::Overridden {
        load,
        overshoot,
        live_sessions,
        eta_ms,
        window: GatingWindow::FiveHour,
    } = selection.admissions[0]
    else {
        panic!("not overridden: {:?}", selection.admissions);
    };
    assert_eq!(load, lowest.1);
    assert!((overshoot - (load - 1.0)).abs() < 1e-12 && overshoot > 0.0);
    let picked = fleet.iter().find(|c| c.account.name == lowest.0).expect("picked");
    assert_eq!(live_sessions, picked.concurrent_sessions);
    assert!(eta_ms.is_some());
    assert!(selection.admissions[0].warning().expect("warns").contains("running session"));
    assert!(selection.deferred.is_none());
    // Every account with live sessions that the gate denied is now closed.
    assert_eq!(selection.gate_states.len(), 3);
    assert!(selection.gate_states.iter().all(|(_, row)| row.is_some()));

    let scheduled = AdmissionInputs {
        launch_class: LaunchClass::Scheduled,
        ..interactive.clone()
    };
    let waiting = select(&fleet, 1, &weights(25), &scheduled);
    assert!(waiting.assignments.is_empty());
    let wait = waiting.deferred.expect("waits");
    // The eta is the earliest of the denied accounts' own etas, each taken
    // on the closed state the denial left (W20's threshold).
    let earliest = fleet
        .iter()
        .map(|c| {
            let (input, _) = gate_input_from_limits(
                &c.limits,
                c.concurrent_sessions,
                None,
                25,
                AdmissionConfig::default().margin,
            );
            let state = waiting
                .gate_states
                .iter()
                .find(|(name, _)| *name == c.account.name)
                .and_then(|(_, row)| *row);
            admission_eta(
                &input,
                &burn(20_000.0),
                state.as_ref(),
                now().timestamp_millis(),
                &AdmissionConfig::default(),
            )
            .expect("denied")
            .eta_ms
        })
        .min()
        .expect("etas");
    assert_eq!(wait.retry_after_ms, earliest);
    assert_eq!(wait.cause, "five_hour_admission");
}

/// SEL-T-113 (`MAS-INV5`): a binding made without admission (a named account,
/// an affinity, a load fallback) still counts as load for later launches. The
/// caller's live count carries it, and the gate tests the next candidate
/// against it. Half the window spent with 5 hours left and the rung-4 burn of
/// cap 25: the budget holds 12 sessions, so with 11 live the candidate fits,
/// and once an ungated binding makes it 12 the next one is denied by the gate
/// (the fail-safe cap of 25 is far away).
#[test]
fn sel_t_113_ungated_bindings_count_as_load() {
    let admission = AdmissionInputs::new(LaunchClass::Scheduled);
    let at = |live: u32| {
        select(
            &[candidate(
                "a",
                Some(five_hour(50_000, 5 * HOUR)),
                None,
                live,
            )],
            1,
            &weights(25),
            &admission,
        )
    };
    let before = at(11);
    assert_eq!(names(&before), ["a"]);
    assert!(matches!(
        before.admissions[..],
        [SlotAdmission::Admitted { .. }]
    ));
    let after = at(12);
    assert!(after.assignments.is_empty(), "{after:?}");
    assert_eq!(after.denied.len(), 1);
    assert!(after.deferred.is_some());
}

/// One state of SEL-T-124: the window's used percentage, the time to its
/// reset, the live sessions, the candidate's burn as a share of the window
/// per hour, and whether a denial closed the account a minute ago.
#[derive(Debug, Clone, Copy)]
struct EquivalenceState {
    used_percent: u8,
    reset_in_secs: i64,
    live: u32,
    candidate_share_per_hour: f64,
    closed: bool,
}

/// The decision of one window form: (outcome kind, load, theta, eta in ms,
/// whether the decision closes the account).
fn decide_form(
    state: EquivalenceState,
    five: RateLimitInfo,
    capacity: f64,
) -> (&'static str, Option<f64>, f64, Option<i64>, bool) {
    use ah_credentials::admission::{AdmissionOutcome, GateStateRow, admit};
    let limits = AccountLimits {
        rolling_5h: Some(five),
        ..AccountLimits::default()
    };
    let cfg = AdmissionConfig::default();
    let (input, _) = gate_input_from_limits(&limits, state.live, None, 25, cfg.margin);
    // The candidate's burn in the window's own units: points for a
    // percent-only window, requests for a counted one.
    let candidate = burn(state.candidate_share_per_hour * capacity);
    let now_ms = now().timestamp_millis();
    let row = state.closed.then_some(GateStateRow {
        closed_since_ms: now_ms - 60_000,
        last_denial_ms: now_ms - 60_000,
        window_reset_at_ms: Some(now_ms + state.reset_in_secs * 1_000),
    });
    let decision = admit(&input, &candidate, row.as_ref(), now_ms, &cfg);
    let eta = admission_eta(&input, &candidate, row.as_ref(), now_ms, &cfg).map(|e| e.eta_ms);
    let kind = match decision.outcome {
        AdmissionOutcome::Admitted { .. } => "admitted",
        AdmissionOutcome::Denied { .. } => "denied",
        AdmissionOutcome::Unavailable { .. } => "unavailable",
    };
    (
        kind,
        decision.outcome.load(),
        decision.threshold,
        eta,
        decision.next_state.is_some(),
    )
}

/// Assert that a percent-only window (`C-hat` = 100, points) and the counted
/// window of capacity `capacity` (= 100 x factor) give the same decision, and
/// return that decision's outcome kind.
fn assert_percent_window_equivalent(state: EquivalenceState, capacity: u64) -> &'static str {
    let reset_at = Some(now() + Duration::seconds(state.reset_in_secs));
    let percent = RateLimitInfo {
        usage_percent: Some(state.used_percent),
        reset_at,
        window_seconds: Some(5 * 3_600),
        observed_at: now(),
        ..RateLimitInfo::default()
    };
    let used = capacity * u64::from(state.used_percent) / 100;
    let counted = RateLimitInfo {
        requests_limit: Some(capacity),
        requests_remaining: Some(capacity - used),
        reset_at,
        window_seconds: Some(5 * 3_600),
        observed_at: now(),
        ..RateLimitInfo::default()
    };
    let (pk, pload, ptheta, peta, pclose) = decide_form(state, percent, 100.0);
    let (ck, cload, ctheta, ceta, cclose) = decide_form(state, counted, capacity as f64);
    assert_ne!(
        pk, "unavailable",
        "{state:?}: a percent-only window is gated"
    );
    assert_eq!(pk, ck, "{state:?}");
    assert_eq!(ptheta, ctheta, "{state:?}");
    assert_eq!(pclose, cclose, "{state:?}");
    match (pload, cload) {
        (Some(p), Some(c)) if p.is_finite() || c.is_finite() => assert!(
            (p - c).abs() <= 1e-9 * p.abs().max(c.abs()).max(1.0),
            "{state:?}: load {p} against {c}"
        ),
        (p, c) => assert_eq!(p.map(f64::is_finite), c.map(f64::is_finite), "{state:?}"),
    }
    match (peta, ceta) {
        (Some(p), Some(c)) => assert!((p - c).abs() <= 1, "{state:?}: eta {p} against {c}"),
        (p, c) => assert_eq!(p, c, "{state:?}"),
    }
    pk
}

/// SEL-T-124 (operator ruling 2026-11-15, via the campaign manager; MAS-AREQ2,
/// `#mas-admission` § Inputs; MUT-105): a percent-only window is gated with
/// `C-hat` = 100, one point per unit, and gives the same decision (outcome,
/// load, theta, eta, closing) as the counted window whose readings, capacity
/// and burns are scaled by one factor. Table half.
#[test]
fn sel_t_124_percent_window_equivalence_table() {
    // Each row names the outcome both forms must reach, so the equivalence is
    // not met by two forms that agree on a wrong answer.
    let table = [
        // A fresh window: the candidate fits.
        (0, 5 * HOUR, 0, 0.05, false, "admitted"),
        // W1 in kind: 40 % spent, an hour left, two live: admitted.
        (40, HOUR, 2, 0.2, false, "admitted"),
        // The same with a heavy candidate: denied, with an eta.
        (40, HOUR, 2, 0.6, false, "denied"),
        // Nearly spent: denied.
        (97, 4 * HOUR, 1, 0.01, false, "denied"),
        // Closed: theta = 1 - h.
        (50, 2 * HOUR, 3, 0.1, true, "admitted"),
        // Spent out: limited, R_eff = 0.
        (100, 3 * HOUR, 1, 0.01, false, "denied"),
    ];
    for (used_percent, reset_in_secs, live, share, closed, expected) in table {
        let state = EquivalenceState {
            used_percent,
            reset_in_secs,
            live,
            candidate_share_per_hour: share,
            closed,
        };
        for capacity in [100, 1_000, 100_000, 7_000_000] {
            let kind = assert_percent_window_equivalent(state, capacity);
            assert_eq!(kind, expected, "{state:?} at capacity {capacity}");
        }
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(512))]

    /// SEL-T-124, property half: the equivalence over random states and
    /// scale factors.
    #[test]
    fn sel_t_124_percent_window_equivalence_property(
        used_percent in 0u8..=100,
        reset_in_secs in 60i64..=5 * HOUR,
        live in 0u32..=30,
        share in 0.0f64..1.5,
        closed in proptest::bool::ANY,
        factor in 1u64..=100_000,
    ) {
        assert_percent_window_equivalent(
            EquivalenceState {
                used_percent,
                reset_in_secs,
                live,
                candidate_share_per_hour: share,
                closed,
            },
            100 * factor,
        );
    }
}

/// The fixture of SEL-T-125: two accounts at the configured cap of 3, the
/// fail-safe while their gates decide. `full` (95 % of its 5-hour window
/// spent, 4 hours left, the largest overdue boost and the earliest weekly
/// reset) is also denied by the gate; `capped` (a fresh window that resets in
/// 30 minutes) is admitted by the gate and only at its cap.
fn at_cap_one_denied() -> Vec<AccountCandidate> {
    vec![
        candidate(
            "capped",
            Some(five_hour(0, 30 * 60)),
            Some(weekly(5 * 24)),
            3,
        ),
        candidate(
            "full",
            Some(five_hour(95_000, 4 * HOUR)),
            Some(weekly(1)),
            3,
        ),
    ]
}

/// SEL-T-125 (`MAS-INV2`, `MAS-CON3`; the manager decision of 2026-11-16;
/// MUT-106), at the local launcher's entry point
/// (`select_assignments_admitted_with_repo_policy`): the gate tests an account
/// at its concurrency cap too, and an at-cap account it denies is a denied
/// account. So the no-pass rule applies: a scheduled launch waits, with the
/// account on the denied list (which no fallback may choose from), and an
/// interactive one is overridden onto it, the only way onto a denied account.
/// An account that is only at its cap is no denial: alone, it leaves the
/// caller's shipped fallback (no assignment, no wait).
#[test]
fn sel_t_125_an_at_cap_account_the_gate_denies_is_denied() {
    let local = |candidates: &[AccountCandidate], class: LaunchClass| {
        ah_credentials::select_assignments_admitted_with_repo_policy(
            candidates,
            1,
            &weights(3),
            &RotationState::default(),
            &AgentSoftware::Claude,
            now(),
            None,
            &AdmissionInputs::new(class),
        )
        .expect("no repository policy")
    };
    let fleet = at_cap_one_denied();

    let scheduled = local(&fleet, LaunchClass::Scheduled);
    let denied: Vec<&str> = scheduled.denied.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(denied, ["full"], "{scheduled:?}");
    assert!(scheduled.assignments.is_empty(), "{scheduled:?}");
    let wait = scheduled.deferred.as_ref().expect("nothing admitted, one denied: it waits");
    assert_eq!(wait.account_name, "full");
    // The denial closed the account (it has live sessions): the row is
    // returned for the caller to keep.
    assert!(
        scheduled.gate_states.iter().any(|(name, row)| name == "full" && row.is_some()),
        "{scheduled:?}"
    );

    let interactive = local(&fleet, LaunchClass::Interactive);
    assert_eq!(names(&interactive), ["full"], "{interactive:?}");
    assert!(
        matches!(
            interactive.admissions[..],
            [SlotAdmission::Overridden { .. }]
        ),
        "{interactive:?}"
    );

    // Only at its cap, not denied: the shipped behaviour, the caller's
    // fallback decides.
    let only_capped = local(&fleet[..1], LaunchClass::Scheduled);
    assert!(only_capped.denied.is_empty(), "{only_capped:?}");
    assert!(
        only_capped.assignments.is_empty() && only_capped.deferred.is_none(),
        "{only_capped:?}"
    );
}

/// The account of SEL-T-135 with no 5-hour reading: the weekly window only
/// (resetting in `weekly_reset_hours`), its 5-hour state `five_hour_state`, and
/// when `superseded` the 95 % `rolling_5h` row a reading taken before
/// verification left behind, which `AL48-SEL` drops for an `absent` account.
/// With either state it reports no window of 24 hours or less (the
/// superseded row aside), so the weekly gate decides it (`MAS-AREQ9`).
fn verified(
    name: &str,
    five_hour_state: ah_account_limits::FiveHourLimitState,
    superseded: bool,
    weekly_reset_hours: i64,
    live: u32,
) -> AccountCandidate {
    let mut account = candidate(
        name,
        superseded.then(|| five_hour(95_000, HOUR)),
        Some(weekly(weekly_reset_hours)),
        live,
    );
    account.limits.five_hour_limit = five_hour_state;
    account
}

/// SEL-T-135 (`OD-40`, decided 2026-11-17; `#mas-admission`
/// § Availability and the concurrency cap; MUT-115, MUT-116, MUT-117,
/// MUT-118, and the denied-list rule of SEL-T-125 / MUT-106 alongside),
/// through both library
/// entry points: [`select_assignments_admitted`], which the proxy's
/// `candidate_order_admitted` calls, and
/// `select_assignments_admitted_with_repo_policy`, which the local
/// launcher's `select_via_policy` calls. At a configured cap of 25:
///
/// - an account with no window of 24 hours or less and a fresh weekly
///   reading (5-hour state unknown, or absent with or without the superseded
///   5-hour row) is decided by the weekly gate, which admits all 25 on its
///   fresh, 10 %-used week, each recorded as `Admitted` on the weekly window
///   (`MAS-AREQ9`, `OD-40`); it is never above the configured cap and is
///   still ranked by the score and the overdue boost (the earlier weekly
///   reset wins);
/// - an account whose 5-hour reading is stale, or that has no 5-hour row and
///   only a stale weekly reading, takes 2, each recorded as
///   `Unavailable { StaleReading }`;
/// - an account with no reading of any window takes 2, each recorded as
///   `Unavailable { NoReading }` (MUT-117), and so does one whose 5-hour
///   limit is `present` but has no `rolling_5h` row (MUT-118);
/// - a 5-hour-limited account the gate denies stays on the denied list and
///   takes nothing, beside a weekly-gated account that takes the slots.
///
/// The recorded reasons are the vacuity guard: the counts cannot be met by
/// a fixture that never reached either reason.
#[test]
fn sel_t_135_no_binding_window_takes_the_configured_cap_at_both_entry_points() {
    use ah_account_limits::FiveHourLimitState::{Absent, Present, Unknown};
    let local = |candidates: &[AccountCandidate], slots: usize| {
        ah_credentials::select_assignments_admitted_with_repo_policy(
            candidates,
            slots,
            &weights(25),
            &RotationState::default(),
            &AgentSoftware::Claude,
            now(),
            None,
            &AdmissionInputs::new(LaunchClass::Scheduled),
        )
        .expect("no repository policy")
    };
    let proxy = |candidates: &[AccountCandidate], slots: usize| {
        select(
            candidates,
            slots,
            &weights(25),
            &AdmissionInputs::new(LaunchClass::Scheduled),
        )
    };
    let weekly_admitted = |a: &SlotAdmission| {
        matches!(
            a,
            SlotAdmission::Admitted {
                window: GatingWindow::Weekly,
                ..
            }
        )
    };
    for account in [
        verified("v", Unknown, false, 3 * 24, 0),
        verified("v", Absent, false, 3 * 24, 0),
        verified("v", Absent, true, 3 * 24, 0),
    ] {
        let expected = weekly_admitted;
        let fleet = [account.clone()];
        let (p, l) = (proxy(&fleet, 30), local(&fleet, 30));
        assert_eq!(p, l, "one library, one answer");
        assert_eq!(p.assignments.len(), 25, "{p:?}");
        assert!(p.admissions.iter().all(expected), "{p:?}");
        assert!(p.deferred.is_none() && p.denied.is_empty(), "{p:?}");
        // At 24 live it takes the 25th; at 25 it takes nothing and is no
        // denial: the caller's shipped fallback decides.
        let mut at = fleet[0].clone();
        at.concurrent_sessions = 24;
        let last = proxy(std::slice::from_ref(&at), 1).admissions;
        assert!(last.len() == 1 && expected(&last[0]), "{last:?}");
        at.concurrent_sessions = 25;
        let full = local(std::slice::from_ref(&at), 1);
        assert!(
            full.assignments.is_empty() && full.deferred.is_none() && full.denied.is_empty(),
            "{full:?}"
        );
    }

    // No reading of any window (MUT-117): `NoReading`, the shipped cap of 2.
    let fleet = [candidate("u", None, None, 0)];
    let (p, l) = (proxy(&fleet, 30), local(&fleet, 30));
    assert_eq!(p, l, "one library, one answer");
    assert_eq!(p.assignments.len(), 2, "{p:?}");
    assert!(
        p.admissions.iter().all(|a| *a
            == SlotAdmission::Unavailable {
                why: UnavailableReason::NoReading,
                window: GatingWindow::FiveHour,
            }),
        "{p:?}"
    );
    // A 5-hour limit known `present` with no `rolling_5h` row and a fresh
    // weekly reading: its binding window exists and is unread, so
    // `NoReading` and 2, never the configured cap.
    let fleet = [verified("p", Present, false, 3 * 24, 0)];
    let (p, l) = (proxy(&fleet, 30), local(&fleet, 30));
    assert_eq!(p, l, "one library, one answer");
    assert_eq!(p.assignments.len(), 2, "{p:?}");
    assert!(
        p.admissions.iter().all(|a| *a
            == SlotAdmission::Unavailable {
                why: UnavailableReason::NoReading,
                window: GatingWindow::FiveHour,
            }),
        "{p:?}"
    );
    // A weekly reading older than `telemetry-max-age` and no 5-hour row: the
    // account is not known to be read now, so `StaleReading` and 2.
    let fleet = [candidate(
        "o",
        None,
        Some(RateLimitInfo {
            observed_at: now() - Duration::minutes(20),
            ..weekly(3 * 24)
        }),
        0,
    )];
    let p = proxy(&fleet, 30);
    assert_eq!(p.assignments.len(), 2, "{p:?}");
    assert!(
        p.admissions.iter().all(|a| matches!(
            a,
            SlotAdmission::Unavailable {
                why: UnavailableReason::StaleReading { .. },
                window: GatingWindow::Weekly,
            }
        )),
        "{p:?}"
    );

    // A stale 5-hour reading keeps the shipped cap of 2.
    let stale = RateLimitInfo {
        observed_at: now() - Duration::minutes(20),
        ..five_hour(0, 5 * HOUR)
    };
    let fleet = [candidate("s", Some(stale), Some(weekly(3 * 24)), 0)];
    let (p, l) = (proxy(&fleet, 30), local(&fleet, 30));
    assert_eq!(p, l, "one library, one answer");
    assert_eq!(p.assignments.len(), 2, "{p:?}");
    assert!(
        p.admissions.iter().all(|a| matches!(
            a,
            SlotAdmission::Unavailable {
                why: UnavailableReason::StaleReading { .. },
                window: GatingWindow::FiveHour,
            }
        )),
        "{p:?}"
    );

    // Mixed: the no-binding-window account still takes part in the ranking
    // (its weekly reset in 1 hour carries the boost and wins the first slot
    // over the one resetting in 6 days), the stale one stops at 2, and every
    // slot names its own reason.
    let fleet = [
        verified("late", Unknown, false, 6 * 24, 0),
        candidate(
            "stale",
            Some(RateLimitInfo {
                observed_at: now() - Duration::minutes(20),
                ..five_hour(0, 5 * HOUR)
            }),
            Some(weekly(6 * 24)),
            0,
        ),
        verified("early", Absent, true, 1, 0),
    ];
    let (p, l) = (proxy(&fleet, 60), local(&fleet, 60));
    assert_eq!(p, l, "one library, one answer");
    assert_eq!(names(&p)[0], "early", "{p:?}");
    let mut per: HashMap<&str, usize> = HashMap::new();
    for (assignment, admission) in p.assignments.iter().zip(&p.admissions) {
        *per.entry(assignment.account_name.as_str()).or_default() += 1;
        match assignment.account_name.as_str() {
            "stale" => assert!(
                matches!(
                    admission,
                    SlotAdmission::Unavailable {
                        why: UnavailableReason::StaleReading { .. },
                        window: GatingWindow::FiveHour,
                    }
                ),
                "{admission:?}"
            ),
            _ => assert!(weekly_admitted(admission), "{admission:?}"),
        }
    }
    assert_eq!(per.get("early"), Some(&25), "{per:?}");
    assert_eq!(per.get("late"), Some(&25), "{per:?}");
    assert_eq!(per.get("stale"), Some(&2), "{per:?}");

    // The denied-list rule still holds beside it (SEL-T-125, MUT-106): a
    // 5-hour-limited account at its cap that the gate denies is on the
    // denied list and takes no slot; the weekly-gated account takes it.
    let mut full = candidate(
        "full",
        Some(five_hour(95_000, 4 * HOUR)),
        Some(weekly(1)),
        25,
    );
    full.limits.five_hour_limit = ah_account_limits::FiveHourLimitState::Present;
    let fleet = [full, verified("v", Unknown, false, 5 * 24, 3)];
    let (p, l) = (proxy(&fleet, 1), local(&fleet, 1));
    assert_eq!(p, l, "one library, one answer");
    assert_eq!(names(&p), ["v"], "{p:?}");
    assert!(p.admissions.iter().all(weekly_admitted), "{p:?}");
    let denied: Vec<&str> = p.denied.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(denied, ["full"], "{p:?}");
}
