// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EWS9: the weekly gate admits or refuses only inside stage 2, at both
//! selection sites (`specs/Credentials-Management.md` § Weekly-window
//! admission, `#mas-weekly-admission`, `MAS-INV32`, `MAS-INV2`, `MAS-INV28`,
//! `OD-25`; `specs/Account-Selection-Test-Strategy.md` SEL-T-129, SEL-T-132,
//! SEL-P-S32, SEL-P-L24 and mutation MUT-110).
//!
//! `test_weekly_gate_only_admits_in_stage_2` is the EWS9 Verification entry of
//! that name:
//!
//! - fixed cases: a candidate stage 1 excluded stays excluded whatever its
//!   boost; the overdue boost never chooses a candidate the weekly gate
//!   refused (without the stage the same boost does choose it); refuse-all
//!   applies `OD-25` (an interactive opening is overridden with the weekly
//!   spelling, `weekly_override`, and a scheduled one waits with
//!   `weekly_admission`); no hint and no load fallback binds a refused
//!   account;
//! - a seeded property over generated fleets (SplitMix64, so a failure names
//!   its seed and decision and reproduces): every account the proxy host
//!   binds other than by an override or the session's own continuing
//!   affinity passed the gate; every admission of an `absent` account fits
//!   its remaining weekly quota less the tapering reserve by an oracle written
//!   from the spec's rule (SEL-P-S32); when the weekly gate refuses every
//!   candidate none has headroom by that oracle and the outcome is
//!   `OD-25`'s (SEL-P-L24); and the proxy host and the local launcher's entry
//!   point give the same account, outcome, refusals and wait on the same
//!   inputs (SEL-T-132, `MAS-CON1`). The vacuity guard is asserted: at least
//!   50 decisions with a weekly refusal and at least 20 refuse-all decisions.
//!
//! # Test doubles
//!
//! None. The proxy site is the production ordering
//! (`llm_api_proxy::remote::selection::candidate_order_admitted`); the local
//! site is the entry point the local launcher's `select_via_policy` calls
//! (`ah_credentials::select_assignments_admitted_with_repo_policy`) and the
//! library's no-bound-left outcome (`ah_credentials::bound_exhausted_outcome`)
//! its fallback ends in. Both read the same `InMemoryLimitSnapshots`, the
//! library's own limit source, seeded with invented readings; the accounts
//! are invented.

use std::collections::HashSet;

use ah_account_limits::{FiveHourLimitState, WindowKind};
use ah_credentials::admission::GatingWindow;
use ah_credentials::{
    Account, AccountStatus, AdmissionInputs, AdmittedSelection, InMemoryLimitSnapshots,
    LaunchClass, LiveSessionCounts, OverdueBoostSettings, PolicyWeights, RateLimitInfo,
    RotationState, SlotAdmission, WEEKLY_ADMISSION_DEFERRED_CAUSE, candidates_with_live_counts,
    select_assignments_admitted_with_repo_policy,
};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};
use llm_api_proxy::remote::selection::{
    AdmittedOrder, OrderInputs, RankedAccount, SelectionReason, SelectionSettings,
    candidate_order_admitted, candidate_order_explained,
};

const NOW_SECS: i64 = 1_800_000_000;
const HOUR_SECS: i64 = 3_600;
/// The fleet's configured `max-concurrent-per-account` (`OD-40`).
const CAP: u32 = 25;
/// The capacity of every weekly row of the fixtures, in units (the rows
/// report counts, so the oracle reads them exactly).
const WEEKLY_CAPACITY: u64 = 10_000;
/// The spec's defaults the oracle is written from (`#mas-weekly-admission`,
/// `OD-37`, `OD-39`): margin `mu`, reserve `R0 / C-hat_w`, the taper's ends,
/// the expected session duration.
const MARGIN: f64 = 0.15;
const RESERVE_FRACTION: f64 = 0.10;
const TAPER_FULL_HOURS: f64 = 48.0;
const TAPER_ZERO_HOURS: f64 = 6.0;
const SESSION_HOURS: f64 = 2.0;
const WEEK_HOURS: f64 = 7.0 * 24.0;

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(NOW_SECS, 0).expect("timestamp")
}

fn at(secs: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(secs, 0).expect("timestamp")
}

/// A weekly row reporting counts: `remaining` of [`WEEKLY_CAPACITY`] units
/// left, resetting `reset_hours` from now, read now.
fn weekly_row(remaining: u64, reset_hours: i64) -> RateLimitInfo {
    RateLimitInfo {
        requests_limit: Some(WEEKLY_CAPACITY),
        requests_remaining: Some(remaining),
        reset_at: Some(at(NOW_SECS + reset_hours * HOUR_SECS)),
        window_seconds: Some(7 * 86_400),
        observed_at: now(),
        ..RateLimitInfo::default()
    }
}

/// A 5-hour row reporting counts: `remaining` of 1 000 left, resetting
/// `reset_secs` from now, read now.
fn five_hour_row(remaining: u64, reset_secs: i64) -> RateLimitInfo {
    RateLimitInfo {
        requests_limit: Some(1_000),
        requests_remaining: Some(remaining),
        reset_at: Some(at(NOW_SECS + reset_secs)),
        window_seconds: Some(5 * 3_600),
        observed_at: now(),
        ..RateLimitInfo::default()
    }
}

/// One fixture account.
#[derive(Clone, Debug)]
struct Spec {
    name: String,
    /// `None`: an `absent` account (no 5-hour limit, gated on its weekly
    /// row). `Some((remaining, reset_secs))`: a `present` account with that
    /// 5-hour row.
    five_hour: Option<(u64, i64)>,
    weekly_remaining: u64,
    weekly_reset_hours: i64,
    live: u32,
    /// Excluded at stage 1 (not active).
    inactive: bool,
}

/// A fleet: the accounts, their readings and their live load.
struct Fleet {
    specs: Vec<Spec>,
    accounts: Vec<Account>,
    limits: InMemoryLimitSnapshots,
    live: LiveSessionCounts,
}

impl Fleet {
    fn new(specs: Vec<Spec>) -> Self {
        let mut limits = InMemoryLimitSnapshots::new();
        let mut accounts = Vec::new();
        for spec in &specs {
            let mut account = Account::new(spec.name.clone(), AgentSoftware::Claude);
            if spec.inactive {
                account.status = AccountStatus::Inactive;
            }
            accounts.push(account);
            limits.insert(
                AgentSoftware::Claude,
                &spec.name,
                WindowKind::Weekly,
                "",
                weekly_row(spec.weekly_remaining, spec.weekly_reset_hours),
            );
            let state = match spec.five_hour {
                None => FiveHourLimitState::Absent,
                Some((remaining, reset_secs)) => {
                    limits.insert(
                        AgentSoftware::Claude,
                        &spec.name,
                        WindowKind::Rolling5h,
                        "",
                        five_hour_row(remaining, reset_secs),
                    );
                    FiveHourLimitState::Present
                }
            };
            limits = limits.with_five_hour_limit(AgentSoftware::Claude, &spec.name, state);
        }
        let live = specs.iter().map(|spec| (spec.name.clone(), spec.live)).collect();
        Self {
            specs,
            accounts,
            limits,
            live,
        }
    }

    fn spec(&self, name: &str) -> &Spec {
        self.specs.iter().find(|spec| spec.name == name).expect("a fixture account")
    }
}

/// The hints of one opening.
#[derive(Clone, Copy, Debug, Default)]
struct Hints<'a> {
    session_affinity: Option<&'a str>,
    session_affinity_live: bool,
    native_session_affinity: Option<&'a str>,
    associated_account: Option<&'a str>,
}

fn weights(w_overdue: f64) -> PolicyWeights {
    PolicyWeights {
        w_overdue,
        ..SelectionSettings {
            max_concurrent_per_account: CAP,
            ..SelectionSettings::default()
        }
        .weights()
    }
}

/// The proxy host's ordering with the admission stage.
fn proxy(
    fleet: &Fleet,
    weights: &PolicyWeights,
    class: LaunchClass,
    hints: Hints<'_>,
) -> AdmittedOrder {
    let (rotation, limited, overdue) = (
        RotationState::default(),
        HashSet::new(),
        OverdueBoostSettings::default(),
    );
    candidate_order_admitted(
        &OrderInputs {
            agent: AgentSoftware::Claude,
            accounts: &fleet.accounts,
            policy: None,
            default_account: None,
            session_affinity: hints.session_affinity,
            session_affinity_live: hints.session_affinity_live,
            native_session_affinity: hints.native_session_affinity,
            forked_from_affinity: None,
            associated_account: hints.associated_account,
            exclude: &[],
            alternates_only: false,
            live: &fleet.live,
            limited: &limited,
            limits: &fleet.limits,
            weights,
            overdue: &overdue,
            rotation: &rotation,
            now: now(),
        },
        &AdmissionInputs::new(class),
    )
    .expect("no policy refuses nothing")
}

/// The proxy host's ordering without the stage (the shipped order), to show
/// what the boost alone would choose.
fn proxy_without_the_stage(fleet: &Fleet, weights: &PolicyWeights) -> Vec<RankedAccount> {
    let (rotation, limited, overdue) = (
        RotationState::default(),
        HashSet::new(),
        OverdueBoostSettings::default(),
    );
    candidate_order_explained(&OrderInputs {
        agent: AgentSoftware::Claude,
        accounts: &fleet.accounts,
        policy: None,
        default_account: None,
        session_affinity: None,
        session_affinity_live: false,
        native_session_affinity: None,
        forked_from_affinity: None,
        associated_account: None,
        exclude: &[],
        alternates_only: false,
        live: &fleet.live,
        limited: &limited,
        limits: &fleet.limits,
        weights,
        overdue: &overdue,
        rotation: &rotation,
        now: now(),
    })
    .expect("no policy refuses nothing")
}

/// The local launcher's entry point over the accounts stage 1 leaves (it
/// drops inactive accounts before selection, as the launcher's registry read
/// does).
fn local(fleet: &Fleet, weights: &PolicyWeights, class: LaunchClass) -> AdmittedSelection {
    let active: Vec<Account> = fleet
        .accounts
        .iter()
        .filter(|account| account.status == AccountStatus::Active)
        .cloned()
        .collect();
    let candidates = candidates_with_live_counts(&active, &fleet.live, &fleet.limits);
    select_assignments_admitted_with_repo_policy(
        &candidates,
        1,
        weights,
        &RotationState::default(),
        &AgentSoftware::Claude,
        now(),
        None,
        &AdmissionInputs::new(class),
    )
    .expect("no policy refuses nothing")
}

/// The weekly rule of `#mas-weekly-admission`, written from the spec rather
/// than read from the library: the remaining weekly quota less the tapering
/// reserve (`OD-37`) minus the expected consumption of the live sessions and
/// the candidate up to the earlier of their end and the reset, each burning
/// the rung-4 default `(1 - mu) C / (W n_cap)`. Positive: room to spare;
/// negative: refused. In units of the weekly row.
fn oracle_weekly_slack(spec: &Spec) -> f64 {
    let capacity = WEEKLY_CAPACITY as f64;
    let remaining = spec.weekly_remaining as f64;
    let t_r = spec.weekly_reset_hours as f64;
    let burn = (1.0 - MARGIN) * capacity / (WEEK_HOURS * f64::from(CAP));
    let taper = if t_r >= TAPER_FULL_HOURS {
        1.0
    } else if t_r <= TAPER_ZERO_HOURS {
        0.0
    } else {
        (t_r - TAPER_ZERO_HOURS) / (TAPER_FULL_HOURS - TAPER_ZERO_HOURS)
    };
    let live_burn = f64::from(spec.live) * burn;
    let reserve = taper * (RESERVE_FRACTION * capacity).max(live_burn * 1.0);
    let consumption = f64::from(spec.live + 1) * burn * SESSION_HOURS.min(t_r);
    remaining - reserve - consumption
}

/// The oracle's band: a slack this close to 0 may go either way (the library
/// admits within a relative tolerance of 1e-9); outside it the oracle decides.
const ORACLE_BAND: f64 = 1e-6;

fn is_override(reason: SelectionReason) -> bool {
    matches!(
        reason,
        SelectionReason::FiveHourOverride
            | SelectionReason::WeeklyOverride
            | SelectionReason::CapOverride
    )
}

fn absent(name: &str, remaining: u64, reset_hours: i64, live: u32) -> Spec {
    Spec {
        name: name.to_string(),
        five_hour: None,
        weekly_remaining: remaining,
        weekly_reset_hours: reset_hours,
        live,
        inactive: false,
    }
}

/// The fixed cases of SEL-T-129.
fn check_fixed_cases() {
    // `boosted` resets in 50 h with 10.5 % of its week unspent and 20 live
    // sessions: past the default depletion target, so the overdue boost
    // favours it, but 1 050 units less the reserve of 1 000 do not cover the
    // 21 sessions' 85 units, so the weekly gate refuses it. `fresh` resets
    // in 150 h, nearly unspent, and is admitted.
    let fleet = Fleet::new(vec![
        absent("boosted", 1_050, 50, 20),
        absent("fresh", 9_500, 150, 0),
    ]);
    assert!(oracle_weekly_slack(fleet.spec("boosted")) < -ORACLE_BAND);
    assert!(oracle_weekly_slack(fleet.spec("fresh")) > ORACLE_BAND);
    for w_overdue in [0.0, PolicyWeights::default().w_overdue, 1.0e12, f64::MAX] {
        let weights = weights(w_overdue);
        for class in [LaunchClass::Interactive, LaunchClass::Scheduled] {
            let order = proxy(&fleet, &weights, class, Hints::default());
            assert_eq!(
                order.ranked.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
                ["fresh"],
                "the refused account is neither ranked nor a fallback (w_overdue {w_overdue}, \
                 {class:?}): {:?}",
                order.ranked
            );
            let local = local(&fleet, &weights, class);
            assert_eq!(local.assignments[0].account_name, "fresh");
            assert_eq!(local.denied_windows, [GatingWindow::Weekly]);
            assert_eq!(
                local.admissions[0],
                order.ranked[0].admission.expect("admitted")
            );
        }
    }
    let shipped = proxy_without_the_stage(&fleet, &weights(1.0e12));
    assert_eq!(
        shipped[0].name, "boosted",
        "without the stage the boost does choose the refused account, so the stage decides"
    );

    // An account stage 1 excluded (inactive) stays excluded, whatever its
    // boost, its hints and the launch class.
    let mut excluded = absent("excluded", 9_000, 30, 0);
    excluded.inactive = true;
    let fleet = Fleet::new(vec![excluded, absent("other", 9_500, 150, 0)]);
    for class in [LaunchClass::Interactive, LaunchClass::Scheduled] {
        let hints = Hints {
            session_affinity: Some("excluded"),
            session_affinity_live: true,
            native_session_affinity: Some("excluded"),
            associated_account: Some("excluded"),
        };
        let order = proxy(&fleet, &weights(1.0e12), class, hints);
        assert!(
            order.ranked.iter().all(|r| r.name != "excluded"),
            "{:?}",
            order.ranked
        );
    }

    // Refuse-all: both accounts are refused by their weekly gate.
    let fleet = Fleet::new(vec![
        absent("near", 1_050, 50, 20),
        absent("spent", 600, 100, 4),
    ]);
    assert!(fleet.specs.iter().all(|s| oracle_weekly_slack(s) < -ORACLE_BAND));
    let weights = weights(PolicyWeights::default().w_overdue);
    let interactive = proxy(&fleet, &weights, LaunchClass::Interactive, Hints::default());
    let first = interactive.ranked.first().expect("an interactive opening is never refused");
    assert_eq!(
        first.reason,
        SelectionReason::WeeklyOverride,
        "the weekly override has the weekly spelling: {first:?}"
    );
    assert_eq!(first.reason.as_str(), "weekly_override");
    let overridden = first.admission.expect("the override's outcome");
    assert_eq!(overridden.as_str(), "weekly_override");
    assert!(overridden.warning().is_some_and(|w| w.contains("weekly admission gate")));
    let local_interactive = local(&fleet, &weights, LaunchClass::Interactive);
    assert_eq!(local_interactive.assignments[0].account_name, first.name);
    assert_eq!(local_interactive.admissions, [overridden], "site parity");
    let scheduled = proxy(&fleet, &weights, LaunchClass::Scheduled, Hints::default());
    assert!(scheduled.ranked.is_empty(), "{:?}", scheduled.ranked);
    let wait = scheduled.deferred.clone().expect("a scheduled opening waits");
    assert_eq!(wait.cause, WEEKLY_ADMISSION_DEFERRED_CAUSE);
    assert_eq!(
        local(&fleet, &weights, LaunchClass::Scheduled).deferred,
        Some(wait)
    );

    // No hint binds a refused account as a new session: not the AH session's
    // affinity when that session is no longer live there, not the
    // conversation's, not the device's. Refuse-all then applies `OD-25`. The
    // AH session's own continuing affinity is no new session and leads.
    for (hints, what) in [
        (
            Hints {
                session_affinity: Some("near"),
                ..Hints::default()
            },
            "session affinity",
        ),
        (
            Hints {
                native_session_affinity: Some("near"),
                ..Hints::default()
            },
            "native session affinity",
        ),
        (
            Hints {
                associated_account: Some("near"),
                ..Hints::default()
            },
            "associated account",
        ),
    ] {
        let scheduled = proxy(&fleet, &weights, LaunchClass::Scheduled, hints);
        assert!(
            scheduled.ranked.is_empty() && scheduled.deferred.is_some(),
            "the {what} hint bound a refused account: {:?}",
            scheduled.ranked
        );
        let interactive = proxy(&fleet, &weights, LaunchClass::Interactive, hints);
        assert!(
            interactive.ranked.iter().all(|r| is_override(r.reason)),
            "the {what} hint bound a refused account: {:?}",
            interactive.ranked
        );
    }
    let continuing = Hints {
        session_affinity: Some("near"),
        session_affinity_live: true,
        ..Hints::default()
    };
    let order = proxy(&fleet, &weights, LaunchClass::Scheduled, continuing);
    assert_eq!(order.ranked[0].name, "near");
    assert_eq!(order.ranked[0].reason, SelectionReason::SessionAffinity);
    assert!(order.deferred.is_none());
}

/// SplitMix64: a fixed sequence for a seed on every platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

/// One generated fleet. Most accounts are `absent` with a weekly row drawn
/// so that the weekly gate both admits and refuses; some are `present` (a
/// 5-hour row and a weekly one) and some are inactive.
fn generate_fleet(rng: &mut Rng) -> Fleet {
    let count = 2 + rng.below(4) as usize;
    let specs = (0..count)
        .map(|index| {
            let reset_hours = 1 + rng.below(160) as i64;
            // Around the reserve, so the gate's decision varies: the reserve
            // is at most 10 % of the capacity, and the live sessions add up
            // to about 100 units at the cap.
            let weekly_remaining = match rng.below(4) {
                0 => 1 + rng.below(400),
                1 => 400 + rng.below(800),
                2 => 900 + rng.below(400),
                _ => 1_300 + rng.below(8_000),
            };
            let five_hour =
                rng.chance(25).then(|| (rng.below(1_001), 600 + rng.below(18_000) as i64));
            Spec {
                name: format!("acct-{index:03}"),
                five_hour,
                weekly_remaining,
                weekly_reset_hours: reset_hours,
                live: rng.below(u64::from(CAP)) as u32,
                inactive: rng.chance(10),
            }
        })
        .collect();
    Fleet::new(specs)
}

/// The seeded property of SEL-T-129, SEL-P-S32, SEL-P-L24 and SEL-T-132.
fn check_property() {
    const SEED: u64 = 0x5E1_7129;
    const DECISIONS: usize = 600;
    let mut rng = Rng(SEED);
    let mut with_weekly_refusal = 0;
    let mut refuse_all = 0;
    let mut admitted_absent = 0;
    for decision in 0..DECISIONS {
        let fleet = generate_fleet(&mut rng);
        let class = if rng.chance(50) {
            LaunchClass::Interactive
        } else {
            LaunchClass::Scheduled
        };
        let w_overdue = match rng.below(3) {
            0 => 0.0,
            1 => PolicyWeights::default().w_overdue,
            _ => 1.0e12,
        };
        let weights = weights(w_overdue);
        let pick = |rng: &mut Rng| -> Option<String> {
            rng.chance(30)
                .then(|| fleet.specs[rng.below(fleet.specs.len() as u64) as usize].name.clone())
        };
        let (affinity, native, associated) = (pick(&mut rng), pick(&mut rng), pick(&mut rng));
        let affinity_live = affinity.is_some() && rng.chance(30);
        let hints = Hints {
            session_affinity: affinity.as_deref(),
            session_affinity_live: affinity_live,
            native_session_affinity: native.as_deref(),
            associated_account: associated.as_deref(),
        };
        let context = format!(
            "seed {SEED:#x}, decision {decision}: {:?}, {class:?}, {hints:?}",
            fleet.specs
        );

        let order = proxy(&fleet, &weights, class, hints);
        let local = local(&fleet, &weights, class);
        let refused: HashSet<&str> = local.denied.iter().map(|(name, _)| name.as_str()).collect();
        let weekly_refused: Vec<&str> = local
            .denied
            .iter()
            .zip(&local.denied_windows)
            .filter(|(_, window)| **window == GatingWindow::Weekly)
            .map(|((name, _), _)| name.as_str())
            .collect();
        if !weekly_refused.is_empty() {
            with_weekly_refusal += 1;
        }
        let eligible: Vec<&Spec> = fleet.specs.iter().filter(|s| !s.inactive).collect();

        // SEL-P-S32 soundness of the refusal: each account the weekly gate
        // refused has no room by the oracle, and each `absent` account it
        // admitted has room.
        for name in &weekly_refused {
            assert!(
                oracle_weekly_slack(fleet.spec(name)) < ORACLE_BAND,
                "{name} refused with room: {context}"
            );
        }
        for spec in &eligible {
            if spec.five_hour.is_none() && !refused.contains(spec.name.as_str()) && spec.live < CAP
            {
                assert!(
                    oracle_weekly_slack(spec) > -ORACLE_BAND,
                    "{} not refused without room: {context}",
                    spec.name
                );
            }
        }

        for ranked in &order.ranked {
            // Stage 1 exclusions stay excluded.
            assert!(
                !fleet.spec(&ranked.name).inactive,
                "an inactive account was ranked: {ranked:?}; {context}"
            );
            // A refused account is bound only by the reasoned override or by
            // the session's own continuing affinity, never by the score, the
            // boost, a hint or the load fallback (`MAS-INV2`, `MAS-INV32`).
            let continuing = ranked.reason == SelectionReason::SessionAffinity && affinity_live;
            if refused.contains(ranked.name.as_str()) {
                assert!(
                    is_override(ranked.reason) || continuing,
                    "a refused account was bound as {:?}: {context}",
                    ranked.reason
                );
            }
            // An override carries the spelling of the window that refused.
            if matches!(
                ranked.reason,
                SelectionReason::FiveHourOverride | SelectionReason::WeeklyOverride
            ) {
                let window = ranked.admission.expect("an override's outcome").window();
                let expected = match window {
                    GatingWindow::FiveHour => SelectionReason::FiveHourOverride,
                    GatingWindow::Weekly => SelectionReason::WeeklyOverride,
                };
                assert_eq!(ranked.reason, expected, "{context}");
            }
            if matches!(
                ranked.reason,
                SelectionReason::Policy | SelectionReason::OnlyAccount
            ) {
                if let Some(SlotAdmission::Admitted {
                    window: GatingWindow::Weekly,
                    ..
                }) = ranked.admission
                {
                    admitted_absent += 1;
                    assert!(
                        oracle_weekly_slack(fleet.spec(&ranked.name)) > -ORACLE_BAND,
                        "{} admitted without room: {context}",
                        ranked.name
                    );
                }
            }
        }

        // Refuse-all (SEL-P-L24, `OD-25`): every eligible account refused.
        let all_refused = !eligible.is_empty()
            && eligible.iter().all(|spec| refused.contains(spec.name.as_str()));
        if all_refused {
            refuse_all += 1;
            for spec in &eligible {
                if spec.five_hour.is_none() {
                    assert!(oracle_weekly_slack(spec) < ORACLE_BAND, "{context}");
                }
            }
            let led_by_continuing = order
                .ranked
                .first()
                .is_some_and(|r| r.reason == SelectionReason::SessionAffinity && affinity_live);
            if !led_by_continuing {
                if class.is_interactive() {
                    let first = order.ranked.first().unwrap_or_else(|| panic!("{context}"));
                    assert!(is_override(first.reason), "{first:?}: {context}");
                } else {
                    assert!(order.ranked.is_empty(), "{:?}: {context}", order.ranked);
                    assert!(order.deferred.is_some(), "{context}");
                }
            }
        }

        // Site parity (SEL-T-132, `MAS-CON1`): with no hint honoured ahead of
        // step 4 (a hint binds the opening and ends the proxy's search when
        // nothing passes, which the local entry point has no counterpart of),
        // the proxy's first account of step 4 is the local entry point's,
        // with the same outcome; the wait is the same wait.
        let hinted = order.ranked.iter().any(|r| {
            matches!(
                r.reason,
                SelectionReason::SessionAffinity
                    | SelectionReason::NativeSessionAffinity
                    | SelectionReason::AssociatedAccount
            )
        });
        if hinted {
            continue;
        }
        let step4 = order.ranked.iter().find(|r| {
            matches!(
                r.reason,
                SelectionReason::Policy
                    | SelectionReason::OnlyAccount
                    | SelectionReason::FiveHourOverride
                    | SelectionReason::WeeklyOverride
            )
        });
        match (step4, local.assignments.first()) {
            (Some(ranked), Some(assignment)) => {
                assert_eq!(ranked.name, assignment.account_name, "{context}");
                assert_eq!(
                    ranked.admission.as_ref(),
                    local.admissions.first(),
                    "{context}"
                );
            }
            (None, None) => {}
            (proxy_first, local_first) => {
                panic!("the sites differ: {proxy_first:?} / {local_first:?}: {context}")
            }
        }
        if order.ranked.is_empty() {
            assert_eq!(order.deferred, local.deferred, "{context}");
        }
    }
    assert!(
        with_weekly_refusal >= 50,
        "vacuity: only {with_weekly_refusal} decisions with a weekly refusal"
    );
    assert!(
        refuse_all >= 20,
        "vacuity: only {refuse_all} refuse-all decisions"
    );
    assert!(
        admitted_absent >= 50,
        "vacuity: only {admitted_absent} weekly admissions"
    );
}

/// The EWS9 Verification entry `test_weekly_gate_only_admits_in_stage_2`
/// (SEL-T-129, SEL-P-S32, SEL-P-L24, SEL-T-132; MUT-110).
#[test]
fn test_weekly_gate_only_admits_in_stage_2() {
    check_fixed_cases();
    check_property();
}
