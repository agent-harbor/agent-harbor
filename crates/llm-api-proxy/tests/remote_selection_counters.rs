// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The selection and admission counters of the remote proxy host (OBS-AREQ17,
//! metacraft-pm `infrastructure/fleet-observability.md` § 4.9 "New proxy
//! counters"; `specs/Remote-LLM-Proxy.md` § Selection and admission counters;
//! milestone EWS11 of `milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`,
//! tests T1 to T10).
//!
//! # Mocks
//!
//! - The ranking tests (T2 to T4) run the real proxy selection with the
//!   admission stage (`candidate_order_admitted`, the call the listener makes
//!   for every opening) over real registry [`Account`] values and a real
//!   [`LimitBook`] that recorded Anthropic's unified limit headers
//!   (`observe_headers`), and turn the bound account into the real
//!   [`BindingDecision`] the listener counts. Nothing is mocked.
//! - The end-to-end tests (T1, T9) run the real `llm-api-proxy serve-remote`
//!   binary and read its `/metrics`. The provider is the loopback simulator of
//!   `tests/support/remote_proxy.rs` (external determinism: no metered or
//!   credentialed call to a real provider); it answers each account's requests
//!   with that account's invented weekly limit headers, so the proxy's limit
//!   book holds the weekly windows the reset ordering is measured on.
//! - Every account name, key and token is an invented test value
//!   (`account-A`, `account-B`, …).

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use ah_credentials::{
    Account, AdmissionInputs, LaunchClass, LiveSessionCounts, OverdueBoostSettings, PolicyWeights,
    RotationState,
};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};
use llm_api_proxy::admin::PrometheusText;
use llm_api_proxy::remote::observability::{SelectionCounters, render_selection_counters};
use llm_api_proxy::remote::selection::{
    AccountLoad, AdmissionCause, AdmissionDecision, AdmissionWindow, AdmittedOrder,
    BindingDecision, LimitBook, OrderInputs, ResetOrderOutcome, SelectionReason, SelectionSettings,
    candidate_order_admitted,
};

#[path = "support/remote_proxy.rs"]
mod support;

const NOW_SECS: i64 = 1_800_000_000;
const HOUR: i64 = 3_600;
/// The fleet's configured cap (`max-concurrent-per-account`).
const FLEET_CAP: u32 = 25;

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(NOW_SECS, 0).expect("timestamp")
}

// ---------------------------------------------------------------------------
// The ranking fixtures (T2 to T4)
// ---------------------------------------------------------------------------

/// One account of a recorded fleet.
#[derive(Clone, Copy)]
struct Spec {
    name: &'static str,
    /// Percent of the 5-hour window used.
    five_used: u32,
    /// Seconds to the 5-hour reset.
    five_reset_secs: i64,
    /// Percent of the weekly window used.
    weekly_used: u32,
    /// Seconds to the weekly reset.
    weekly_reset_secs: i64,
    /// Live sessions bound to it.
    live: u32,
    /// Whether the limit book read its windows (an unread account's gate
    /// cannot decide).
    read: bool,
    /// Whether its answers carry a 5-hour window. Without one the account's
    /// 5-hour limit is `unknown` with no `rolling_5h` row, and the weekly gate
    /// decides it (`gating_window`, `MAS-AREQ9`).
    five_hour_headers: bool,
}

impl Spec {
    /// A healthy account: 10% of its 5-hour window used, reset in an hour.
    const fn weekly(name: &'static str, weekly_used: u32, weekly_reset_secs: i64) -> Self {
        Self {
            name,
            five_used: 10,
            five_reset_secs: HOUR,
            weekly_used,
            weekly_reset_secs,
            live: 0,
            read: true,
            five_hour_headers: true,
        }
    }

    /// An account whose answers carry only its weekly window: the weekly gate
    /// decides it.
    const fn weekly_only(name: &'static str, weekly_used: u32, weekly_reset_secs: i64) -> Self {
        let mut spec = Self::weekly(name, weekly_used, weekly_reset_secs);
        spec.five_hour_headers = false;
        spec
    }

    /// An account whose windows the limit book never read.
    const fn unread(name: &'static str) -> Self {
        let mut spec = Self::weekly(name, 0, 0);
        spec.read = false;
        spec
    }

    const fn live(mut self, live: u32) -> Self {
        self.live = live;
        self
    }

    /// The 5-hour window: `used` percent, `reset_secs` to its reset.
    const fn five_hour(mut self, used: u32, reset_secs: i64) -> Self {
        self.five_used = used;
        self.five_reset_secs = reset_secs;
        self
    }
}

/// A recorded fleet: the registry accounts, the limit book that read both
/// windows of each, and the live load.
struct Fleet {
    accounts: Vec<Account>,
    book: LimitBook,
    live: LiveSessionCounts,
    /// The configured `max-concurrent-per-account`.
    cap: u32,
}

impl Fleet {
    /// This fleet with a configured cap of `cap`.
    fn with_cap(mut self, cap: u32) -> Self {
        self.cap = cap;
        self
    }

    fn record(specs: &[Spec]) -> Self {
        let book = LimitBook::default();
        for spec in specs.iter().filter(|spec| spec.read) {
            let five_reset = (NOW_SECS + spec.five_reset_secs).to_string();
            let weekly_reset = (NOW_SECS + spec.weekly_reset_secs).to_string();
            let five_used = format!("{:.2}", f64::from(spec.five_used) / 100.0);
            let weekly_used = format!("{:.2}", f64::from(spec.weekly_used) / 100.0);
            let five_hour = [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    five_used.as_str(),
                ),
                ("anthropic-ratelimit-unified-5h-reset", five_reset.as_str()),
            ];
            let weekly = [
                ("anthropic-ratelimit-unified-7d-status", "allowed"),
                (
                    "anthropic-ratelimit-unified-7d-utilization",
                    weekly_used.as_str(),
                ),
                (
                    "anthropic-ratelimit-unified-7d-reset",
                    weekly_reset.as_str(),
                ),
            ];
            let headers: Vec<(&str, &str)> = if spec.five_hour_headers {
                five_hour.into_iter().chain(weekly).collect()
            } else {
                weekly.into_iter().collect()
            };
            let recorded =
                book.observe_headers(AgentSoftware::Claude, spec.name, headers, NOW_SECS * 1000);
            let expected = if spec.five_hour_headers { 2 } else { 1 };
            assert!(
                recorded.len() >= expected,
                "the windows of {} were not read: {recorded:?}",
                spec.name
            );
        }
        Self {
            accounts: specs
                .iter()
                .map(|spec| Account::new(spec.name.to_string(), AgentSoftware::Claude))
                .collect(),
            book,
            live: specs.iter().map(|spec| (spec.name.to_string(), spec.live)).collect(),
            cap: FLEET_CAP,
        }
    }

    /// The order the listener's admission-gated selection gives an opening on
    /// this fleet, with the hints `hints` sets.
    fn open(&self, hints: Hints<'_>) -> AdmittedOrder {
        self.open_as(hints, LaunchClass::Interactive)
    }

    /// [`Fleet::open`] for an opening of launch class `class`.
    fn open_as(&self, hints: Hints<'_>, class: LaunchClass) -> AdmittedOrder {
        let weights: PolicyWeights = SelectionSettings {
            max_concurrent_per_account: self.cap,
            ..SelectionSettings::default()
        }
        .weights();
        let (rotation, limited, snapshots) = (
            RotationState::default(),
            HashSet::new(),
            self.book.snapshots(),
        );
        let admission = AdmissionInputs {
            // As the listener passes it (`RemoteAccounts::ranked`).
            no_telemetry_cap: Some(ah_credentials::SHIPPED_MAX_CONCURRENT_PER_ACCOUNT),
            ..AdmissionInputs::new(class)
        };
        candidate_order_admitted(
            &OrderInputs {
                agent: AgentSoftware::Claude,
                accounts: &self.accounts,
                policy: None,
                default_account: None,
                session_affinity: hints.session_affinity,
                // No capture session of this opening is live: a session
                // affinity is a hint like the others, honoured below the bound.
                session_affinity_live: false,
                native_session_affinity: hints.native_session_affinity,
                forked_from_affinity: None,
                associated_account: hints.associated_account,
                exclude: &[],
                alternates_only: false,
                live: &self.live,
                limited: &limited,
                limits: &snapshots,
                weights: &weights,
                overdue: &OverdueBoostSettings::default(),
                rotation: &rotation,
                now: now(),
            },
            &admission,
        )
        .expect("order")
    }

    /// The account an unnamed opening with `hints` binds (the first of the
    /// order, as `select_impl` tries it) and its decision.
    fn bind(&self, hints: Hints<'_>) -> (String, BindingDecision) {
        let order = self.open(hints);
        let first = order.ranked.first().expect("a candidate");
        (
            first.name.clone(),
            BindingDecision::of_admitted(first, &order.reset_order),
        )
    }
}

/// The hints of an opening (named accounts are bound before any ranking).
#[derive(Default, Clone, Copy)]
struct Hints<'a> {
    session_affinity: Option<&'a str>,
    native_session_affinity: Option<&'a str>,
    associated_account: Option<&'a str>,
}

/// Two accounts the ordering tells apart: `account-A` resets in a day,
/// `account-B` in four, both half spent.
fn two_apart() -> [Spec; 2] {
    [
        Spec::weekly("account-A", 50, 24 * HOUR),
        Spec::weekly("account-B", 50, 96 * HOUR),
    ]
}

/// `test_reset_order_named_and_affinity_are_never_applicable` (EWS11 T2,
/// OBS-AREQ17 item 5): on a fleet where an unnamed opening is measured, a
/// named, a session-affinity, a native-session-affinity and an
/// associated-account binding are each `not_applicable`, even when the hint is
/// the earliest-reset account.
///
/// Falsified by deciding applicability from the competitors alone (MUT M2).
#[test]
fn test_reset_order_named_and_affinity_are_never_applicable() {
    let fleet = Fleet::record(&two_apart());

    // Vacuity guard: the same fleet measures an unnamed opening.
    let (bound, decision) = fleet.bind(Hints::default());
    assert_eq!(bound, "account-A", "{decision:?}");
    assert_eq!(decision.reset_order, ResetOrderOutcome::Earliest);

    for hint in ["account-A", "account-B"] {
        for (label, hints, reason) in [
            (
                "session affinity",
                Hints {
                    session_affinity: Some(hint),
                    ..Hints::default()
                },
                SelectionReason::SessionAffinity,
            ),
            (
                "native session affinity",
                Hints {
                    native_session_affinity: Some(hint),
                    ..Hints::default()
                },
                SelectionReason::NativeSessionAffinity,
            ),
            (
                "associated account",
                Hints {
                    associated_account: Some(hint),
                    ..Hints::default()
                },
                SelectionReason::AssociatedAccount,
            ),
        ] {
            let (bound, decision) = fleet.bind(hints);
            assert_eq!(bound, hint, "{label}");
            assert_eq!(decision.reason, reason, "{label}");
            assert_eq!(
                decision.reset_order,
                ResetOrderOutcome::NotApplicable,
                "{label} on {hint}"
            );
        }
    }

    // A named account is bound before any ranking; its decision is the one
    // `select_impl` builds for it, and the measured facts never apply to it.
    let order = fleet.open(Hints::default());
    assert_eq!(
        order.reset_order.outcome("account-A", SelectionReason::Named),
        ResetOrderOutcome::NotApplicable
    );
    assert_eq!(
        BindingDecision::unranked(SelectionReason::Named, None).reset_order,
        ResetOrderOutcome::NotApplicable
    );
}

/// `test_reset_order_competitor_thresholds` (EWS11 T3, OBS-AREQ17 item 5): a
/// candidate under 10% unspent, or with a weekly reset within 6 h of the
/// earliest, is not a competitor, so the binding is `not_applicable`; at
/// exactly 10% unspent and exactly 6 h apart it is one.
///
/// Falsified by dropping or moving the 10% threshold or the 6 h separation
/// (MUT M3).
#[test]
fn test_reset_order_competitor_thresholds() {
    let outcome = |specs: &[Spec]| Fleet::record(specs).bind(Hints::default()).1.reset_order;
    let early = Spec::weekly("account-A", 50, 24 * HOUR);

    // 91% used is 9% unspent: not a competitor; 90% used is 10%: one. The
    // later account is the one that varies, so the earliest stays bound.
    assert_eq!(
        outcome(&[early, Spec::weekly("account-B", 91, 96 * HOUR)]),
        ResetOrderOutcome::NotApplicable,
        "9% unspent is no competitor"
    );
    assert_ne!(
        outcome(&[early, Spec::weekly("account-B", 90, 96 * HOUR)]),
        ResetOrderOutcome::NotApplicable,
        "10% unspent is a competitor"
    );
    // The earliest itself under 10%: the only competitor left is the later one.
    assert_eq!(
        outcome(&[
            Spec::weekly("account-A", 91, 24 * HOUR),
            Spec::weekly("account-B", 50, 96 * HOUR),
        ]),
        ResetOrderOutcome::NotApplicable,
        "an earliest reset with 9% unspent is no competitor"
    );

    // 5 h 59 min apart: told apart from nothing; exactly 6 h: applicable.
    assert_eq!(
        outcome(&[early, Spec::weekly("account-B", 50, 30 * HOUR - 60)]),
        ResetOrderOutcome::NotApplicable,
        "resets 5 h 59 min apart"
    );
    assert_ne!(
        outcome(&[early, Spec::weekly("account-B", 50, 30 * HOUR)]),
        ResetOrderOutcome::NotApplicable,
        "resets 6 h apart"
    );

    // A third account within 6 h of the earliest is part of the leading group:
    // binding it is `earliest`, and it adds no competitor by itself.
    assert_eq!(
        outcome(&[early, Spec::weekly("account-C", 50, 28 * HOUR)]),
        ResetOrderOutcome::NotApplicable,
        "two resets 4 h apart only"
    );
}

/// `test_reset_order_blocked_and_other` (EWS11 T4): a binding elsewhere is
/// `blocked` when the admission stage denied the earliest-reset competitor or
/// it was at its concurrency bound, and `other` when it was not refused (here
/// `select_impl` moving past it, as it does for an account whose credential
/// cannot be resolved); binding the earliest is `earliest`.
///
/// Falsified by counting `blocked` as `other` or the reverse (MUT M4).
#[test]
fn test_reset_order_blocked_and_other() {
    // Admission denies `account-A`: 95% of its 5-hour window spent with 4 h
    // left and a live session (the denial of SEL-P-S10).
    let denied = Fleet::record(&[
        Spec::weekly("account-A", 50, 24 * HOUR).five_hour(95, 4 * HOUR).live(1),
        Spec::weekly("account-B", 50, 96 * HOUR),
    ]);
    let (bound, decision) = denied.bind(Hints::default());
    assert_eq!(
        bound, "account-B",
        "the gate denied account-A: {decision:?}"
    );
    assert_eq!(
        decision.reset_order,
        ResetOrderOutcome::Blocked,
        "admission denial"
    );

    // `account-A` at the configured cap.
    let at_cap = Fleet::record(&[
        Spec::weekly("account-A", 50, 24 * HOUR).live(FLEET_CAP),
        Spec::weekly("account-B", 50, 96 * HOUR),
    ]);
    let (bound, decision) = at_cap.bind(Hints::default());
    assert_eq!(bound, "account-B", "account-A is at its cap: {decision:?}");
    assert_eq!(
        decision.reset_order,
        ResetOrderOutcome::Blocked,
        "cap refusal"
    );

    // Nothing refused `account-A`: it is first; a binding of the second
    // account of the same order is a miss.
    let free = Fleet::record(&two_apart());
    let order = free.open(Hints::default());
    let [first, second] = &order.ranked[..2] else {
        panic!("two ranked accounts: {:?}", order.ranked);
    };
    assert_eq!(first.name, "account-A");
    assert_eq!(
        BindingDecision::of_admitted(first, &order.reset_order).reset_order,
        ResetOrderOutcome::Earliest
    );
    assert_eq!(second.name, "account-B");
    assert_eq!(
        BindingDecision::of_admitted(second, &order.reset_order).reset_order,
        ResetOrderOutcome::Other,
        "a binding elsewhere with no refusal is a miss"
    );
}

/// The decision an opening's first account records, with the load the
/// listener attaches (`RemoteAccounts::ranked`: the account's live sessions
/// and the bound the admission stage applied, else the configured cap).
fn recorded(fleet: &Fleet, order: &AdmittedOrder) -> Option<(AdmissionDecision, AdmissionCause)> {
    let first = order.ranked.first().expect("a candidate");
    let cap = order
        .bounds
        .iter()
        .find(|(name, _)| *name == first.name)
        .map_or(fleet.cap, |(_, bound)| *bound);
    let live = fleet.live.get(&first.name).copied().unwrap_or(0);
    BindingDecision::of_admitted(first, &order.reset_order)
        .with_load(AccountLoad { live, cap })
        .admission_decision()
}

/// `test_admission_decisions_by_decision_and_cause` (EWS11 T5), on the
/// production admission-gated ranking: an admitted opening records
/// (admitted, none); an account whose gate cannot read its window
/// (unavailable, five_hour); an interactive opening nothing admits
/// (overridden, five_hour); the same opening of an automated launch waits,
/// and its wait's cause is five_hour; an interactive opening whose candidates
/// are all at their cap is bound as cap_override (overridden, max_concurrent)
/// and an automated one waits for max_concurrent; a
/// named, affinity or associated binding records nothing. The listener-side
/// recording (one count per opening, named openings and switches excluded,
/// denied) runs end to end in `test_admission_and_cap_counters_end_to_end`.
///
/// Falsified by recording a decision with the wrong cause, or counting a
/// named or affinity binding (MUT M5).
#[test]
fn test_admission_decisions_by_decision_and_cause() {
    // Admitted.
    let fleet = Fleet::record(&two_apart());
    let order = fleet.open(Hints::default());
    assert_eq!(
        recorded(&fleet, &order),
        Some((AdmissionDecision::Admitted, AdmissionCause::None))
    );

    // Unavailable: no window read, the gate cannot decide.
    let fleet = Fleet::record(&[Spec::unread("account-A")]);
    let order = fleet.open(Hints::default());
    assert_eq!(
        recorded(&fleet, &order),
        Some((AdmissionDecision::Unavailable, AdmissionCause::FiveHour)),
        "{:?}",
        order.ranked
    );

    // Nothing admits: every account has spent 95% of its 5-hour window with
    // 4 h left and holds a live session.
    let denied_all = Fleet::record(&[
        Spec::weekly("account-A", 50, 24 * HOUR).five_hour(95, 4 * HOUR).live(1),
        Spec::weekly("account-B", 50, 96 * HOUR).five_hour(95, 4 * HOUR).live(1),
    ]);
    let order = denied_all.open(Hints::default());
    assert_eq!(order.ranked[0].reason, SelectionReason::FiveHourOverride);
    assert_eq!(
        recorded(&denied_all, &order),
        Some((AdmissionDecision::Overridden, AdmissionCause::FiveHour))
    );
    let waiting = denied_all.open_as(Hints::default(), LaunchClass::Automated);
    let wait = waiting.deferred.expect("an automated opening waits");
    assert_eq!(
        AdmissionCause::of_deferral(wait.cause),
        AdmissionCause::FiveHour
    );
    assert_eq!(
        AdmissionCause::of_deferral(ah_credentials::WEEKLY_ADMISSION_DEFERRED_CAUSE),
        AdmissionCause::Weekly
    );
    assert_eq!(
        AdmissionCause::of_deferral(ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE),
        AdmissionCause::MaxConcurrent
    );
    // The weekly twin of the five-hour override records its own window, and
    // the override of the fail-safe cap records max_concurrent, whatever the
    // slot's gate outcome.
    let mut weekly = order.ranked[0].clone();
    weekly.reason = SelectionReason::WeeklyOverride;
    assert_eq!(
        BindingDecision::of(&weekly).admission_decision(),
        Some((AdmissionDecision::Overridden, AdmissionCause::FiveHour)),
        "the slot's denying window, here the five-hour one"
    );
    let mut cap = order.ranked[0].clone();
    cap.reason = SelectionReason::CapOverride;
    assert_eq!(
        BindingDecision::of(&cap).admission_decision(),
        Some((AdmissionDecision::Overridden, AdmissionCause::MaxConcurrent))
    );

    // Every candidate at its cap (2, which the gate admits two sessions
    // under): an interactive opening is bound over it as cap_override.
    let full = Fleet::record(&[
        Spec::weekly("account-A", 50, 24 * HOUR).live(2),
        Spec::weekly("account-B", 50, 96 * HOUR).live(2),
    ])
    .with_cap(2);
    let order = full.open(Hints::default());
    assert_eq!(order.ranked[0].reason, SelectionReason::CapOverride);
    assert_eq!(
        recorded(&full, &order),
        Some((AdmissionDecision::Overridden, AdmissionCause::MaxConcurrent))
    );
    let waiting = full.open_as(Hints::default(), LaunchClass::Automated);
    let wait = waiting.deferred.expect("an automated opening at the cap waits");
    assert_eq!(
        AdmissionCause::of_deferral(wait.cause),
        AdmissionCause::MaxConcurrent
    );
    // A load fallback below the cap (every candidate limited or backed off)
    // is overridden for another cause.
    let mut fallback = order.ranked[0].clone();
    fallback.reason = SelectionReason::LoadFallback;
    let below = BindingDecision::of(&fallback).with_load(AccountLoad { live: 3, cap: 25 });
    assert_eq!(
        below.admission_decision(),
        Some((AdmissionDecision::Overridden, AdmissionCause::Other))
    );

    // Bindings made without admission record nothing.
    let fleet = Fleet::record(&two_apart());
    for hints in [
        Hints {
            session_affinity: Some("account-B"),
            ..Hints::default()
        },
        Hints {
            native_session_affinity: Some("account-B"),
            ..Hints::default()
        },
        Hints {
            associated_account: Some("account-B"),
            ..Hints::default()
        },
    ] {
        let order = fleet.open(hints);
        assert_eq!(recorded(&fleet, &order), None, "{:?}", order.ranked[0]);
    }
    assert_eq!(
        BindingDecision::unranked(SelectionReason::Named, None)
            .with_load(AccountLoad { live: 0, cap: 2 })
            .admission_decision(),
        None
    );
}

/// The full label triple an opening's first account records: the decision
/// and cause of [`recorded`] and the window of the account's gate.
fn recorded_in(
    fleet: &Fleet,
    order: &AdmittedOrder,
) -> Option<(AdmissionDecision, AdmissionCause, AdmissionWindow)> {
    let first = order.ranked.first().expect("a candidate");
    let window = BindingDecision::of_admitted(first, &order.reset_order).admission_window();
    recorded(fleet, order).map(|(decision, cause)| (decision, cause, window))
}

/// `test_admission_decisions_by_gating_window` (SEL-T-137, EWS9 S7,
/// `MAS-AREQ9` Observation: admissions and refusals by
/// `window="five_hour"|"weekly"`), on the production admission-gated ranking
/// and the rendered counter. An account whose answers carry a 5-hour window
/// is decided by the 5-hour gate and its opening is counted under
/// `window="five_hour"`; an account whose answers carry only its weekly
/// window (5-hour limit `unknown`, no `rolling_5h` row) is decided by the
/// weekly gate and counted under `window="weekly"`: admitted, refused and
/// overridden on an interactive opening (`weekly_override`), and the wait of
/// an automated one. The 5-hour twins are `five_hour`; the bindings the stage
/// did not rank (a load fallback), the concurrency-cap wait and an opening
/// refused with no account are `none`. The gate's own decision on each
/// account (`AdmittedOrder::evaluations`, the store record of the status
/// surfaces) carries the same window.
///
/// Vacuity guard: at least one admission and one refusal under each gating
/// window, and the rendered family holds every window of the closed set.
///
/// Falsified by dropping the window from the decision (every opening `none`)
/// or deriving it from one value (MUT-121).
#[test]
fn test_admission_decisions_by_gating_window() {
    use AdmissionCause as C;
    use AdmissionDecision as D;
    use AdmissionWindow as W;
    let mut decisions: Vec<(D, C, W)> = Vec::new();

    // The 5-hour gate: admitted, and the override of an opening it refuses.
    let five_hour = Fleet::record(&two_apart());
    let order = five_hour.open(Hints::default());
    let admitted = recorded_in(&five_hour, &order).expect("counted");
    assert_eq!(admitted, (D::Admitted, C::None, W::FiveHour));
    decisions.push(admitted);
    let denied_all = Fleet::record(&[
        Spec::weekly("account-A", 50, 24 * HOUR).five_hour(95, 4 * HOUR).live(1),
        Spec::weekly("account-B", 50, 96 * HOUR).five_hour(95, 4 * HOUR).live(1),
    ]);
    let order = denied_all.open(Hints::default());
    let overridden = recorded_in(&denied_all, &order).expect("counted");
    assert_eq!(overridden, (D::Overridden, C::FiveHour, W::FiveHour));
    decisions.push(overridden);
    let wait = denied_all
        .open_as(Hints::default(), LaunchClass::Automated)
        .deferred
        .expect("an automated opening waits");
    assert_eq!(AdmissionWindow::of_deferral(wait.cause), W::FiveHour);
    decisions.push((
        D::Deferred,
        C::of_deferral(wait.cause),
        W::of_deferral(wait.cause),
    ));

    // The weekly gate: an account that reports only its weekly window, half
    // spent with four days to its reset, is admitted ...
    let weekly = Fleet::record(&[Spec::weekly_only("account-W", 50, 96 * HOUR)]);
    let order = weekly.open(Hints::default());
    let admitted = recorded_in(&weekly, &order).expect("counted");
    assert_eq!(
        admitted,
        (D::Admitted, C::None, W::Weekly),
        "{:?}",
        order.ranked
    );
    decisions.push(admitted);
    let evaluation = order
        .evaluations
        .iter()
        .find(|evaluation| evaluation.account_name == "account-W")
        .expect("the gate's decision on account-W");
    assert_eq!(
        evaluation.decision.window,
        ah_credentials::admission::GatingWindow::Weekly
    );
    assert!(evaluation.decision.outcome.is_admitted());
    let terms = evaluation.decision.weekly.expect("the weekly gate's terms");
    let headroom = evaluation.decision.headroom.expect("the headroom");
    assert_eq!(
        headroom.budget,
        terms.remaining - terms.reserve,
        "the headroom the gate used is the remaining quota less the reserve"
    );
    // ... and one with 1% of its week left and four days to the reset is
    // refused (the reserve exceeds what is left): overridden on an
    // interactive opening, waited for on an automated one.
    let spent = Fleet::record(&[Spec::weekly_only("account-W", 99, 96 * HOUR).live(1)]);
    let order = spent.open(Hints::default());
    assert_eq!(order.ranked[0].reason, SelectionReason::WeeklyOverride);
    let overridden = recorded_in(&spent, &order).expect("counted");
    assert_eq!(overridden, (D::Overridden, C::Weekly, W::Weekly));
    decisions.push(overridden);
    let refusal = order
        .evaluations
        .iter()
        .find(|evaluation| evaluation.account_name == "account-W")
        .expect("the gate's refusal of account-W");
    assert_eq!(
        refusal.decision.refusal_reason(),
        Some(ah_credentials::admission::RefusalReason::NoBudget),
        "{refusal:?}"
    );
    let wait = spent
        .open_as(Hints::default(), LaunchClass::Automated)
        .deferred
        .expect("an automated opening waits");
    assert_eq!(C::of_deferral(wait.cause), C::Weekly);
    assert_eq!(W::of_deferral(wait.cause), W::Weekly);
    decisions.push((D::Deferred, C::Weekly, W::of_deferral(wait.cause)));

    // No one account's gate: the concurrency-cap wait, a load fallback the
    // stage did not rank, an opening refused with no account.
    assert_eq!(
        W::of_deferral(ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE),
        W::None
    );
    let mut fallback = Fleet::record(&two_apart()).open(Hints::default()).ranked[0].clone();
    fallback.reason = SelectionReason::LoadFallback;
    fallback.admission = None;
    assert_eq!(BindingDecision::of(&fallback).admission_window(), W::None);

    // Vacuity guard: an admission and a refusal under each gating window.
    for window in [W::FiveHour, W::Weekly] {
        assert!(
            decisions.iter().any(|(d, _, w)| *w == window && *d == D::Admitted)
                && decisions.iter().any(|(d, _, w)| *w == window && *d != D::Admitted),
            "an admission and a refusal under {}: {decisions:?}",
            window.as_str()
        );
    }

    // The rendered counter: each opening under its window, every other
    // series of the closed set at 0.
    let counters = SelectionCounters::default();
    for (decision, cause, window) in &decisions {
        counters.record_admission("claude", *decision, *cause, *window);
    }
    let found = samples(&render(&counters), "ah_llm_proxy_admission_decisions_total");
    assert_eq!(
        found.len(),
        AdmissionDecision::ALL.len() * AdmissionCause::ALL.len() * AdmissionWindow::ALL.len()
    );
    let windows: HashSet<&str> =
        found.iter().map(|(labels, _)| labels["window"].as_str()).collect();
    assert_eq!(windows, HashSet::from(["five_hour", "weekly", "none"]));
    for (decision, cause, window) in &decisions {
        let expected = decisions.iter().filter(|d| *d == &(*decision, *cause, *window)).count();
        let value = found
            .iter()
            .find(|(labels, _)| {
                labels["decision"] == decision.as_str()
                    && labels["cause"] == cause.as_str()
                    && labels["window"] == window.as_str()
            })
            .map(|(_, value)| *value);
        assert_eq!(
            value,
            Some(expected as f64),
            "{decision:?} {cause:?} {window:?}"
        );
    }
    let by_window = |window: &str| -> f64 {
        found
            .iter()
            .filter(|(labels, _)| labels["window"] == window)
            .map(|(_, value)| value)
            .sum()
    };
    assert_eq!(by_window("five_hour"), 3.0);
    assert_eq!(by_window("weekly"), 3.0);
    assert_eq!(by_window("none"), 0.0);
}

/// `test_cap_gauge_and_over_cap_bindings` (EWS11 T6), on the production
/// ranking: the bound the admission stage reports per account is the
/// configured cap for an account its gate decided and the shipped cap of 2
/// for one it could not (the fail-safe, `OD-10`): the value the cap gauge
/// exports. A binding at or above the cap is over it, one below is not. The
/// live counts by reason run end to end in
/// `test_admission_and_cap_counters_end_to_end`.
///
/// Falsified by comparing strictly above the cap (MUT M6).
#[test]
fn test_cap_gauge_and_over_cap_bindings() {
    let fleet = Fleet::record(&[
        Spec::weekly("account-A", 50, 24 * HOUR),
        Spec::unread("account-B"),
    ]);
    let order = fleet.open(Hints::default());
    let bound = |name: &str| {
        order
            .bounds
            .iter()
            .find(|(bound_name, _)| bound_name == name)
            .map(|(_, bound)| *bound)
    };
    assert_eq!(bound("account-A"), Some(FLEET_CAP), "{:?}", order.bounds);
    assert_eq!(
        bound("account-B"),
        Some(ah_credentials::SHIPPED_MAX_CONCURRENT_PER_ACCOUNT),
        "{:?}",
        order.bounds
    );

    for (live, over) in [
        (FLEET_CAP - 1, false),
        (FLEET_CAP, true),
        (FLEET_CAP + 13, true),
    ] {
        assert_eq!(
            AccountLoad {
                live,
                cap: FLEET_CAP
            }
            .at_or_over_cap(),
            over,
            "{live} live against a cap of {FLEET_CAP}"
        );
    }

    // The limit book keeps the latest bound of each account, which the gauge
    // reads; an account no selection weighed has none.
    let book = LimitBook::default();
    book.store_bounds(&order.bounds, |_| Some(AgentSoftware::Claude));
    assert_eq!(
        book.bound(AgentSoftware::Claude, "account-A"),
        Some(FLEET_CAP)
    );
    assert_eq!(book.bound(AgentSoftware::Claude, "account-C"), None);
    book.store_bounds(&[("account-A".to_string(), 2)], |_| {
        Some(AgentSoftware::Claude)
    });
    assert_eq!(book.bound(AgentSoftware::Claude, "account-A"), Some(2));
}

// ---------------------------------------------------------------------------
// The exposition of the counters (T9, T10: the reset-order family)
// ---------------------------------------------------------------------------

/// The exposition of `counters`, rendered by the function `render_metrics`
/// calls.
fn render(counters: &SelectionCounters) -> String {
    let mut text = PrometheusText::new();
    render_selection_counters(&mut text, &counters.snapshot());
    text.finish()
}

/// `(labels, value)` of each sample of `family` (with its prefix) in `text`.
fn samples(text: &str, family: &str) -> Vec<(BTreeMap<String, String>, f64)> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix(family)?;
            let (labels, value) = match rest.strip_prefix('{') {
                Some(rest) => {
                    let (labels, value) = rest.split_once("} ")?;
                    (labels, value)
                }
                None => ("", rest.strip_prefix(' ')?),
            };
            let labels = labels
                .split(',')
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (name, value) = pair.split_once('=').expect("label pair");
                    (name.to_string(), value.trim_matches('"').to_string())
                })
                .collect();
            Some((labels, value.parse().expect("sample value")))
        })
        .collect()
}

const RESET_ORDER: &str = "ah_llm_proxy_account_reset_order_bindings_total";

/// `test_selection_counters_exported_at_zero_before_the_first_event` (EWS11 T9,
/// OBS-AREQ17 item 5), on the rendered counters: every seeded agent has the
/// whole closed set at 0 before any binding, the first binding reads 0 to 1,
/// and an agent is never taken back.
///
/// Falsified by creating a series at its first increment, or by dropping an
/// outcome from the closed set (MUT M9).
#[test]
fn test_selection_counters_exported_at_zero_before_the_first_event() {
    let counters = SelectionCounters::default();
    let text = render(&counters);
    assert!(
        text.contains(&format!("# TYPE {RESET_ORDER} counter")),
        "described with no agent known: {text}"
    );
    assert!(samples(&text, RESET_ORDER).is_empty(), "{text}");

    counters.seed_agents(["claude".to_string(), "codex".to_string()]);
    let before = samples(&render(&counters), RESET_ORDER);
    // Vacuity guard: the expected size comes from the closed set, not from
    // the exposition.
    // The closed set as OBS-AREQ17 item 1 writes it, not as the code lists
    // it: an outcome dropped from `ResetOrderOutcome::ALL` is caught here.
    const OUTCOMES: [&str; 4] = ["earliest", "blocked", "other", "not_applicable"];
    assert_eq!(before.len(), 2 * OUTCOMES.len(), "{before:?}");
    for agent in ["claude", "codex"] {
        for outcome in OUTCOMES {
            let found = before
                .iter()
                .find(|(labels, _)| labels["agent"] == agent && labels["outcome"] == outcome)
                .unwrap_or_else(|| panic!("{agent}/{outcome} missing: {before:?}"));
            assert_eq!(found.1, 0.0);
        }
    }

    counters.record_reset_order("claude", ResetOrderOutcome::Earliest);
    // Seeding again with fewer agents takes none back.
    counters.seed_agents(Vec::new());
    let after = samples(&render(&counters), RESET_ORDER);
    assert_eq!(after.len(), before.len(), "{after:?}");
    let value = |agent: &str, outcome: &str| {
        after
            .iter()
            .find(|(labels, _)| labels["agent"] == agent && labels["outcome"] == outcome)
            .map(|(_, value)| *value)
    };
    assert_eq!(value("claude", "earliest"), Some(1.0));
    assert_eq!(value("claude", "other"), Some(0.0));
    assert_eq!(value("codex", "earliest"), Some(0.0));

    // A binding of an agent never seeded brings its whole set.
    counters.record_reset_order("goose", ResetOrderOutcome::Other);
    let grown = samples(&render(&counters), RESET_ORDER);
    assert_eq!(grown.len(), 3 * ResetOrderOutcome::ALL.len(), "{grown:?}");

    // The admission and over-cap families: the whole closed sets of every
    // known agent, at 0 until counted (every decision x cause pair).
    let text = render(&counters);
    let admission = samples(&text, "ah_llm_proxy_admission_decisions_total");
    assert_eq!(
        admission.len(),
        3 * AdmissionDecision::ALL.len() * AdmissionCause::ALL.len() * AdmissionWindow::ALL.len(),
        "{admission:?}"
    );
    for agent in ["claude", "codex", "goose"] {
        for decision in AdmissionDecision::ALL {
            for cause in AdmissionCause::ALL {
                for window in AdmissionWindow::ALL {
                    assert!(
                        admission.iter().any(|(labels, value)| labels["agent"] == agent
                            && labels["decision"] == decision.as_str()
                            && labels["cause"] == cause.as_str()
                            && labels["window"] == window.as_str()
                            && *value == 0.0),
                        "{agent}/{}/{}/{} missing",
                        decision.as_str(),
                        cause.as_str(),
                        window.as_str()
                    );
                }
            }
        }
    }
    let over_cap = samples(&text, "ah_llm_proxy_account_over_cap_bindings_total");
    assert_eq!(
        over_cap.len(),
        3 * SelectionReason::ALL.len(),
        "{over_cap:?}"
    );
    assert!(over_cap.iter().all(|(_, value)| *value == 0.0));
    counters.record_admission(
        "codex",
        AdmissionDecision::Deferred,
        AdmissionCause::Weekly,
        AdmissionWindow::Weekly,
    );
    counters.record_over_cap("codex", SelectionReason::LoadFallback);
    let text = render(&counters);
    let value = |family: &str, pairs: &[(&str, &str)]| {
        samples(&text, family)
            .into_iter()
            .find(|(labels, _)| pairs.iter().all(|(name, v)| labels[*name] == *v))
            .map(|(_, value)| value)
    };
    assert_eq!(
        value(
            "ah_llm_proxy_admission_decisions_total",
            &[
                ("agent", "codex"),
                ("decision", "deferred"),
                ("cause", "weekly"),
                ("window", "weekly")
            ]
        ),
        Some(1.0)
    );
    assert_eq!(
        value(
            "ah_llm_proxy_account_over_cap_bindings_total",
            &[("agent", "codex"), ("reason", "load_fallback")]
        ),
        Some(1.0)
    );
}

/// `test_selection_counter_labels_are_bounded` (EWS11 T10, OBS-AREQ17 item 5,
/// LOSS-INV3), for the reset-order family: exactly the labels `agent` and
/// `outcome`, every outcome in the closed set.
///
/// Falsified by adding a label (a session id, a model) or an outcome outside
/// the set (MUT M10).
#[test]
fn test_selection_counter_labels_are_bounded() {
    let counters = SelectionCounters::default();
    for outcome in ResetOrderOutcome::ALL {
        counters.record_reset_order("claude", outcome);
    }
    let closed: HashSet<&str> = ResetOrderOutcome::ALL.iter().map(|o| o.as_str()).collect();
    let found = samples(&render(&counters), RESET_ORDER);
    assert_eq!(found.len(), closed.len(), "{found:?}");
    for (labels, _) in &found {
        let names: Vec<&str> = labels.keys().map(String::as_str).collect();
        assert_eq!(names, ["agent", "outcome"], "{labels:?}");
        assert!(closed.contains(labels["outcome"].as_str()), "{labels:?}");
    }

    // The admission and over-cap families: exactly their labels, every value
    // in its closed set.
    for decision in AdmissionDecision::ALL {
        for cause in AdmissionCause::ALL {
            for window in AdmissionWindow::ALL {
                counters.record_admission("claude", decision, cause, window);
            }
        }
    }
    for reason in SelectionReason::ALL {
        counters.record_over_cap("claude", reason);
    }
    let text = render(&counters);
    let decisions: HashSet<&str> = AdmissionDecision::ALL.iter().map(|d| d.as_str()).collect();
    let causes: HashSet<&str> = AdmissionCause::ALL.iter().map(|c| c.as_str()).collect();
    let windows: HashSet<&str> = AdmissionWindow::ALL.iter().map(|w| w.as_str()).collect();
    let admission = samples(&text, "ah_llm_proxy_admission_decisions_total");
    assert_eq!(
        admission.len(),
        decisions.len() * causes.len() * windows.len()
    );
    for (labels, _) in &admission {
        let names: BTreeMap<&str, ()> = labels.keys().map(|k| (k.as_str(), ())).collect();
        assert_eq!(
            names.keys().copied().collect::<Vec<_>>(),
            ["agent", "cause", "decision", "window"],
            "{labels:?}"
        );
        assert!(
            decisions.contains(labels["decision"].as_str())
                && causes.contains(labels["cause"].as_str())
                && windows.contains(labels["window"].as_str())
        );
    }
    let reasons: HashSet<&str> = SelectionReason::ALL.iter().map(|r| r.as_str()).collect();
    let over_cap = samples(&text, "ah_llm_proxy_account_over_cap_bindings_total");
    assert_eq!(over_cap.len(), reasons.len());
    for (labels, _) in &over_cap {
        let names: Vec<&str> = labels.keys().map(String::as_str).collect();
        assert_eq!(names, ["agent", "reason"], "{labels:?}");
        assert!(reasons.contains(labels["reason"].as_str()), "{labels:?}");
    }

    // The limit-event and interrupted-session families (S3): exactly their
    // labels, every value in its closed set, and no per-session or
    // per-account label beyond the ones OBS-AREQ17 names.
    for window in LIMIT_EVENT_WINDOWS {
        for cause in LimitCause::ALL {
            counters.record_limit_event("claude", window, cause);
        }
    }
    let states = ["present", "absent", "unknown"];
    for state in states {
        counters.record_interrupted("claude", "account-A", state, 2);
    }
    let text = render(&counters);
    let windows: HashSet<&str> = LIMIT_EVENT_WINDOWS.into_iter().collect();
    let limit_causes: HashSet<&str> = LimitCause::ALL.iter().map(|c| c.as_str()).collect();
    let limit_events = samples(&text, "ah_llm_proxy_account_limit_events_total");
    assert_eq!(
        limit_events.len(),
        windows.len() * limit_causes.len(),
        "{limit_events:?}"
    );
    for (labels, _) in &limit_events {
        let names: BTreeMap<&str, ()> = labels.keys().map(|k| (k.as_str(), ())).collect();
        assert_eq!(
            names.keys().copied().collect::<Vec<_>>(),
            ["agent", "cause", "window"],
            "{labels:?}"
        );
        assert!(
            windows.contains(labels["window"].as_str())
                && limit_causes.contains(labels["cause"].as_str()),
            "{labels:?}"
        );
    }
    let interrupted = samples(
        &text,
        "ah_llm_proxy_account_weekly_limit_interrupted_sessions_total",
    );
    assert_eq!(interrupted.len(), states.len(), "{interrupted:?}");
    for (labels, _) in &interrupted {
        let names: BTreeMap<&str, ()> = labels.keys().map(|k| (k.as_str(), ())).collect();
        assert_eq!(
            names.keys().copied().collect::<Vec<_>>(),
            ["account", "agent", "five_hour_state"],
            "{labels:?}"
        );
        assert!(
            states.contains(&labels["five_hour_state"].as_str()),
            "{labels:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// End to end through `serve-remote` (T1, T9)
// ---------------------------------------------------------------------------

use support::*;

/// A throwaway admin token (listed by digest in the hashes file).
const ADMIN_TOKEN: &str = "ahadm_test_admin_token_selmetrics";

/// The invented accounts of the end-to-end fleet: Claude `account-A` (weekly
/// reset in a day) and `account-B` (in four days), both half spent, each with
/// its own invented key, and one Codex account.
const E2E_CLAUDE: [(&str, &str, i64); 2] = [
    ("account-A", "sk-ant-test-account-a", 24 * HOUR),
    ("account-B", "sk-ant-test-account-b", 96 * HOUR),
];

/// A provider answering each Claude account's requests with that account's
/// weekly window (half used) and a quiet 5-hour window.
async fn weekly_provider(dir: &std::path::Path) -> ProviderSim {
    let start = chrono::Utc::now().timestamp();
    ProviderSim::start_with(
        dir,
        Arc::new(move |request: &ObservedRequest| {
            let mut response = SimResponse::ok();
            let key = request.header_values("x-api-key").into_iter().next().unwrap_or_default();
            let Some((_, _, weekly)) = E2E_CLAUDE.iter().find(|(_, k, _)| *k == key) else {
                return response;
            };
            response.headers.extend(
                [
                    (
                        "anthropic-ratelimit-unified-5h-status",
                        "allowed".to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-5h-utilization",
                        "0.10".to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-5h-reset",
                        (start + HOUR).to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-7d-status",
                        "allowed".to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-7d-utilization",
                        "0.50".to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-7d-reset",
                        (start + weekly).to_string(),
                    ),
                ]
                .map(|(name, value)| (name.to_string(), value)),
            );
            response
        }),
    )
    .await
}

/// The `/metrics` exposition, read with the admin token.
async fn scrape(proxy: &ProxyProcess, ca_pem: &str) -> String {
    let admin = bearer(ADMIN_TOKEN);
    let request = format!(
        "GET /.well-known/agent-harbor/metrics HTTP/1.1\r\nHost: proxy\r\nAuthorization: {admin}\r\nConnection: close\r\n\r\n"
    );
    let response = fetch(proxy.addr(), ca_pem, &request).await;
    assert_eq!(response.status, 200, "metrics: {}", response.body_text());
    response.body_text()
}

/// Open a capture session with `body` and send one request through it, so
/// the provider's limit headers reach the proxy's limit book.
async fn open_and_use(proxy: &ProxyProcess, ca_pem: &str, body: serde_json::Value) {
    let response = open_capture_session(proxy.addr(), ca_pem, VALID_TOKEN, &body).await;
    assert_eq!(response.status, 201, "{body}: {}", response.body_text());
    let session = basic(&capture_session_id(&response), VALID_TOKEN);
    let answer = fetch(
        proxy.addr(),
        ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            Some(&session),
            r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#,
        ),
    )
    .await;
    assert_eq!(answer.status, 200, "{body}: {}", answer.body_text());
}

/// Sum of the samples of `family` per `agent` label.
fn per_agent(text: &str, family: &str) -> BTreeMap<String, f64> {
    let mut sums = BTreeMap::new();
    for (labels, value) in samples(text, family) {
        *sums.entry(labels["agent"].clone()).or_insert(0.0) += value;
    }
    sums
}

/// The expositions before and after the recorded binding set every
/// end-to-end test reads: a real `serve-remote` with Claude `account-A` and
/// `account-B` (the shipped cap of 2) and Codex `account-C`; then two named
/// openings (which bring both weekly windows into the limit book), 20 unnamed
/// openings each of a new AH session, two reopenings of the first (session
/// affinity), one named opening of an account the host does not have
/// (refused, without admission) and one unnamed opening of an agent no
/// account serves (refused: `denied`).
async fn recorded_fleet(log: &mut TestLog, run: &str) -> (String, String) {
    let work = tempfile::tempdir().expect("tempdir");
    let provider = weekly_provider(work.path()).await;
    let mut setup = ProxySetup::bare(work.path()).with_provider(&provider);
    for (name, key, _) in E2E_CLAUDE {
        setup
            .add_account(
                AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": key }),
            )
            .await;
    }
    setup
        .add_account(
            AgentSoftware::Codex,
            "account-C",
            serde_json::json!({ "OPENAI_API_KEY": "sk-test-account-c" }),
        )
        .await;
    let hashes = work.path().join("admin-token-hashes");
    std::fs::write(
        &hashes,
        format!(
            "# throwaway admin token\n{} ops\n",
            DeviceToken::new(ADMIN_TOKEN).sha256_hex()
        ),
    )
    .expect("write admin hashes");
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let proxy = setup.start(log, run).await;
    let ca_pem = setup.ca_pem();

    let before = scrape(&proxy, &ca_pem).await;
    for (name, _, _) in E2E_CLAUDE {
        open_and_use(
            &proxy,
            &ca_pem,
            serde_json::json!({ "ah_session_id": format!("named-{name}"), "agent": "claude", "account": name }),
        )
        .await;
    }
    for index in 0..20 {
        open_and_use(
            &proxy,
            &ca_pem,
            serde_json::json!({ "ah_session_id": format!("unnamed-{index}"), "agent": "claude" }),
        )
        .await;
    }
    for _ in 0..2 {
        open_and_use(
            &proxy,
            &ca_pem,
            serde_json::json!({ "ah_session_id": "unnamed-0", "agent": "claude" }),
        )
        .await;
    }
    for (body, what) in [
        (
            serde_json::json!({ "ah_session_id": "named-missing", "agent": "claude", "account": "account-Z" }),
            "a named account the host does not have",
        ),
        (
            serde_json::json!({ "ah_session_id": "no-account", "agent": "goose" }),
            "an agent no account serves",
        ),
    ] {
        let response = open_capture_session(proxy.addr(), &ca_pem, VALID_TOKEN, &body).await;
        log.check(
            response.status >= 400,
            format!(
                "{what} is refused: {} {}",
                response.status,
                response.body_text()
            ),
        );
    }
    let after = scrape(&proxy, &ca_pem).await;
    log.line(format!("metrics after:\n{after}"));
    (before, after)
}

/// The sum of `family`'s samples whose labels include every pair of `with`.
fn total(text: &str, family: &str, with: &[(&str, &str)]) -> f64 {
    samples(text, family)
        .into_iter()
        .filter(|(labels, _)| {
            with.iter()
                .all(|(name, value)| labels.get(*name).map(String::as_str) == Some(*value))
        })
        .map(|(_, value)| value)
        .sum()
}

const BINDINGS: &str = "ah_llm_proxy_account_bindings_total";
const ADMISSION: &str = "ah_llm_proxy_admission_decisions_total";
const OVER_CAP: &str = "ah_llm_proxy_account_over_cap_bindings_total";
const CAP: &str = "ah_llm_proxy_account_max_concurrent_sessions";

/// `test_reset_order_outcomes_partition_the_bindings` (EWS11 T1, OBS-AREQ17
/// item 5), with T9 on the live exposition: before any session every agent the
/// registry holds is exported at 0 for every outcome; after the recorded
/// binding set ([`recorded_fleet`]), per agent, `earliest + blocked + other +
/// not_applicable` equals the bindings `account_bindings_total` counted.
///
/// Falsified by skipping the reset-order count on one binding path (MUT M1),
/// and (the zero series) by creating a series at its first increment (MUT M9).
#[tokio::test]
async fn test_reset_order_outcomes_partition_the_bindings() {
    let mut log = TestLog::new("test_reset_order_outcomes_partition_the_bindings");
    let (before, after) = recorded_fleet(&mut log, "selmetrics-t1").await;

    let zero = samples(&before, RESET_ORDER);
    log.check(
        zero.len() == 2 * ResetOrderOutcome::ALL.len() && zero.iter().all(|(_, v)| *v == 0.0),
        format!("every outcome of claude and codex at 0 before a binding: {zero:?}"),
    );

    let bindings = per_agent(&after, BINDINGS);
    let reset_order = per_agent(&after, RESET_ORDER);
    let outcome = |name: &str| {
        total(
            &after,
            RESET_ORDER,
            &[("agent", "claude"), ("outcome", name)],
        )
    };
    // The property first, so that a binding left uncounted fails here.
    for (agent, count) in &bindings {
        log.check(
            reset_order.get(agent) == Some(count),
            format!(
                "{agent}: reset-order outcomes {reset_order:?} add up to the bindings {bindings:?}"
            ),
        );
    }
    // Vacuity guard: 24 Claude bindings, of which exactly the two named and
    // the two affinity ones are not applicable, and measured ones.
    log.check(
        bindings.get("claude") == Some(&24.0),
        format!("24 Claude bindings counted: {bindings:?}"),
    );
    log.check(
        outcome("not_applicable") == 4.0,
        format!("the named and affinity bindings are not applicable: {reset_order:?}"),
    );
    log.check(
        outcome("earliest") >= 1.0,
        format!("at least one measured binding went to the earliest reset: {reset_order:?}"),
    );
    log.check(
        reset_order.get("codex") == Some(&0.0),
        format!("codex keeps its zero series: {reset_order:?}"),
    );
}

/// `test_admission_and_cap_counters_end_to_end` (EWS11 T5, T6 and T9 through
/// the listener): before any opening every decision x cause pair and every
/// over-cap reason of both registry agents is at 0 and the cap gauge shows
/// the configured cap of every account; after the recorded binding set
/// ([`recorded_fleet`]) each of the 20 unnamed openings counts one decision
/// and nothing else does (named, affinity and refused named openings count
/// none); each decision agrees with the binding reasons
/// `account_bindings_total` counted (admitted = policy + only_account,
/// overridden five_hour = five_hour_override, overridden max_concurrent =
/// cap_override + load_fallback, all of them over the shipped cap of 2); the
/// opening of an agent no account serves is `denied`; every `cap_override` and
/// `load_fallback` binding and both affinity reopenings (of an account far
/// over its cap) count over the cap,
/// and the named bindings (made on idle accounts) do not.
///
/// Falsified by counting a named or affinity opening (MUT M5), or by
/// comparing strictly above the cap (MUT M6).
#[tokio::test]
async fn test_admission_and_cap_counters_end_to_end() {
    let mut log = TestLog::new("test_admission_and_cap_counters_end_to_end");
    let (before, after) = recorded_fleet(&mut log, "selmetrics-t5").await;

    // T9 for these families: the whole closed sets, at 0.
    let zero = samples(&before, ADMISSION);
    log.check(
        zero.len()
            == 2 * AdmissionDecision::ALL.len()
                * AdmissionCause::ALL.len()
                * AdmissionWindow::ALL.len()
            && zero.iter().all(|(_, v)| *v == 0.0),
        format!(
            "every decision x cause x window of claude and codex at 0: {} series",
            zero.len()
        ),
    );
    let zero = samples(&before, OVER_CAP);
    log.check(
        zero.len() == 2 * SelectionReason::ALL.len() && zero.iter().all(|(_, v)| *v == 0.0),
        format!("every over-cap reason of claude and codex at 0: {zero:?}"),
    );
    let caps = samples(&before, CAP);
    log.check(
        caps.len() == 3 && caps.iter().all(|(_, v)| *v == 2.0),
        format!("the configured cap of the three accounts: {caps:?}"),
    );

    let claude = |family: &str, with: &[(&str, &str)]| {
        let mut with = with.to_vec();
        with.push(("agent", "claude"));
        total(&after, family, &with)
    };
    let admitted = claude(ADMISSION, &[("decision", "admitted"), ("cause", "none")]);
    let override_5h = claude(
        ADMISSION,
        &[("decision", "overridden"), ("cause", "five_hour")],
    );
    let fallback = claude(
        ADMISSION,
        &[("decision", "overridden"), ("cause", "max_concurrent")],
    );
    log.line(format!(
        "admitted {admitted}, five-hour overrides {override_5h}, fallbacks {fallback}"
    ));
    log.check(
        claude(ADMISSION, &[]) == 20.0,
        "the 20 unnamed openings count one decision each, and nothing else counts",
    );
    log.check(
        admitted
            == claude(BINDINGS, &[("reason", "policy")])
                + claude(BINDINGS, &[("reason", "only_account")]),
        "admitted openings are the policy and only-account bindings",
    );
    log.check(
        override_5h == claude(BINDINGS, &[("reason", "five_hour_override")]),
        "five-hour overrides are the five_hour_override bindings",
    );
    log.check(
        fallback
            == claude(BINDINGS, &[("reason", "cap_override")])
                + claude(BINDINGS, &[("reason", "load_fallback")])
            && claude(BINDINGS, &[("reason", "cap_override")]) >= 1.0,
        "the openings bound over the cap (cap_override, and any load fallback at the cap) are \
         overridden for max_concurrent (vacuity: at least one cap_override)",
    );
    log.check(
        claude(OVER_CAP, &[("reason", "cap_override")])
            == claude(BINDINGS, &[("reason", "cap_override")]),
        "every cap_override binding counts over the cap",
    );
    log.check(
        total(
            &after,
            ADMISSION,
            &[
                ("agent", "goose"),
                ("decision", "denied"),
                ("cause", "other"),
            ],
        ) == 1.0,
        "the opening of an agent no account serves is denied",
    );
    // MAS-AREQ9 (SEL-T-137): every account of this fleet reports a 5-hour
    // window, so each decision on one is the 5-hour gate's; the refused
    // opening concerns no account.
    log.check(
        claude(ADMISSION, &[("window", "weekly")]) == 0.0
            && claude(
                ADMISSION,
                &[("decision", "admitted"), ("window", "five_hour")],
            ) == admitted
            && claude(ADMISSION, &[("window", "five_hour")])
                + claude(ADMISSION, &[("window", "none")])
                == 20.0,
        "the claude openings are under the 5-hour window (none for a load fallback)",
    );
    log.check(
        total(
            &after,
            ADMISSION,
            &[
                ("agent", "goose"),
                ("decision", "denied"),
                ("window", "none"),
            ],
        ) == 1.0,
        "the opening refused with no account is under window none",
    );

    log.check(
        claude(OVER_CAP, &[("reason", "load_fallback")])
            == claude(BINDINGS, &[("reason", "load_fallback")]),
        "every load-fallback binding (made at or over the cap) counts over the cap",
    );
    log.check(
        claude(OVER_CAP, &[("reason", "session_affinity")]) == 2.0,
        "both affinity reopenings bind an account over its cap",
    );
    log.check(
        claude(OVER_CAP, &[("reason", "named")]) == 0.0,
        "the named bindings were made on idle accounts",
    );
    let caps = samples(&after, CAP);
    log.check(
        caps.iter().all(|(_, v)| *v == 2.0),
        format!("the cap in force stays the shipped cap: {caps:?}"),
    );
}

/// The invented weekly-only account of the end-to-end weekly test.
const WEEKLY_ONLY: (&str, &str) = ("account-W", "sk-ant-test-account-w");

/// `test_weekly_gated_openings_end_to_end` (SEL-T-137 and SEL-T-139 through
/// the listener, EWS9 S7): a real `serve-remote` with one Claude account whose
/// provider answers carry only its weekly window (half spent, four days to
/// the reset): its 5-hour limit is `unknown` with no `rolling_5h` row, so the
/// weekly gate decides it; the configured cap is the fleet's 25. After a named opening brings the window into the
/// limit book, each of three unnamed openings is counted as
/// `admitted`/`none` under `window="weekly"` and none under `five_hour`; the
/// proxy host's store holds the account's latest admission
/// (`account-admissions.json`): the weekly window, `admitted`, and the
/// headroom the gate used, the remaining quota less the reserve, with the
/// reserve of `OD-37` four days out (10 points).
///
/// Vacuity guard: three weekly admissions counted, and a stored record.
///
/// Falsified by MUT-121 (the window dropped: the openings under `none`) and
/// MUT-123 at the proxy (the record not written, or its headroom not the
/// gate's).
#[tokio::test]
async fn test_weekly_gated_openings_end_to_end() {
    let mut log = TestLog::new("test_weekly_gated_openings_end_to_end");
    let work = tempfile::tempdir().expect("tempdir");
    let start = chrono::Utc::now().timestamp();
    let provider = ProviderSim::start_with(
        work.path(),
        Arc::new(move |request: &ObservedRequest| {
            let mut response = SimResponse::ok();
            let key = request.header_values("x-api-key").into_iter().next().unwrap_or_default();
            if key == WEEKLY_ONLY.1 {
                response.headers.extend(
                    [
                        (
                            "anthropic-ratelimit-unified-7d-status",
                            "allowed".to_string(),
                        ),
                        (
                            "anthropic-ratelimit-unified-7d-utilization",
                            "0.50".to_string(),
                        ),
                        (
                            "anthropic-ratelimit-unified-7d-reset",
                            (start + 96 * HOUR).to_string(),
                        ),
                    ]
                    .map(|(name, value)| (name.to_string(), value)),
                );
            }
            response
        }),
    )
    .await;
    let mut setup = ProxySetup::bare(work.path()).with_provider(&provider);
    setup
        .add_account(
            AgentSoftware::Claude,
            WEEKLY_ONLY.0,
            serde_json::json!({ "ANTHROPIC_API_KEY": WEEKLY_ONLY.1 }),
        )
        .await;
    // The fleet's cap, so that the four live sessions stay below it and each
    // unnamed opening is the gate's admission (at the shipped cap of 2 the
    // later ones are cap overrides).
    setup.set_config_extra("[credentials.selection]\nmax-concurrent-per-account = 25\n");
    let hashes = work.path().join("admin-token-hashes");
    std::fs::write(
        &hashes,
        format!(
            "# throwaway admin token\n{} ops\n",
            DeviceToken::new(ADMIN_TOKEN).sha256_hex()
        ),
    )
    .expect("write admin hashes");
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let proxy = setup.start(&mut log, "selmetrics-weekly").await;
    let ca_pem = setup.ca_pem();
    open_and_use(
        &proxy,
        &ca_pem,
        serde_json::json!({ "ah_session_id": "named-w", "agent": "claude", "account": WEEKLY_ONLY.0 }),
    )
    .await;
    for index in 0..3 {
        open_and_use(
            &proxy,
            &ca_pem,
            serde_json::json!({ "ah_session_id": format!("weekly-{index}"), "agent": "claude" }),
        )
        .await;
    }
    let after = scrape(&proxy, &ca_pem).await;
    let claude = |with: &[(&str, &str)]| {
        let mut with = with.to_vec();
        with.push(("agent", "claude"));
        total(&after, ADMISSION, &with)
    };
    log.line(format!(
        "counted: {:?}",
        samples(&after, ADMISSION)
            .into_iter()
            .filter(|(_, value)| *value > 0.0)
            .collect::<Vec<_>>()
    ));
    log.line(format!(
        "weekly {}, five_hour {}, none {}",
        claude(&[("window", "weekly")]),
        claude(&[("window", "five_hour")]),
        claude(&[("window", "none")])
    ));
    log.check(
        claude(&[
            ("decision", "admitted"),
            ("cause", "none"),
            ("window", "weekly"),
        ]) == 3.0,
        "the three unnamed openings are weekly admissions",
    );
    log.check(
        claude(&[("window", "five_hour")]) == 0.0 && claude(&[("window", "none")]) == 0.0,
        "no opening is counted under another window",
    );

    let store = ah_credentials::account_admissions::read_account_admissions(&setup.credentials_dir)
        .expect("the proxy host's store holds the latest admissions");
    let record = store
        .accounts
        .get(&format!("claude:{}", WEEKLY_ONLY.0))
        .unwrap_or_else(|| panic!("no record of account-W: {store:?}"));
    log.line(format!("stored: {record:?}"));
    let weekly = record.weekly.expect("the weekly gate's terms");
    log.check(
        record.window == "weekly" && record.outcome == "admitted" && record.reason.is_none(),
        "the record names the weekly gate's admission",
    );
    log.check(
        weekly.capacity == 100.0
            && weekly.remaining > 49.0
            && weekly.remaining <= 50.0
            && (weekly.reserve - 10.0).abs() < 1e-9,
        "the weekly terms: capacity 100 points, 50 left (less what the live sessions spent \
         since the reading), the full reserve four days out",
    );
    log.check(
        record.budget == Some(weekly.remaining - weekly.reserve)
            && record.projected == Some(weekly.projected),
        "the headroom is the remaining quota less the reserve, as the gate used it",
    );
}

/// `test_cap_gauge_reports_the_bound_applied_not_the_configured_cap` (EWS11
/// T6 through the listener): with `max-concurrent-per-account = 4` and one
/// Claude account whose provider answers carry no limit headers, the gauge
/// shows the configured 4 before any selection, and after one unnamed opening
/// the bound the admission stage applied to the unread account: the shipped
/// cap of 2 (`concurrency_bound`, `MUT-111`), not the configured 4.
///
/// Falsified by reading only the configured cap (MUT M11).
#[tokio::test]
async fn test_cap_gauge_reports_the_bound_applied_not_the_configured_cap() {
    let mut log = TestLog::new("test_cap_gauge_reports_the_bound_applied_not_the_configured_cap");
    let work = tempfile::tempdir().expect("tempdir");
    // The responder adds limit headers only for the keys of `E2E_CLAUDE`, so
    // this account's answers leave it unread.
    let provider = weekly_provider(work.path()).await;
    let mut setup = ProxySetup::bare(work.path()).with_provider(&provider);
    setup
        .add_account(
            AgentSoftware::Claude,
            "account-D",
            serde_json::json!({ "ANTHROPIC_API_KEY": "sk-ant-test-account-d" }),
        )
        .await;
    setup.set_config_extra("[credentials.selection]\nmax-concurrent-per-account = 4\n");
    let hashes = work.path().join("admin-token-hashes");
    std::fs::write(
        &hashes,
        format!(
            "# throwaway admin token\n{} ops\n",
            DeviceToken::new(ADMIN_TOKEN).sha256_hex()
        ),
    )
    .expect("write admin hashes");
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let proxy = setup.start(&mut log, "selmetrics-t6-bound").await;
    let ca_pem = setup.ca_pem();
    let account_d = [("agent", "claude"), ("account", "account-D")];

    let before = scrape(&proxy, &ca_pem).await;
    log.check(
        total(&before, CAP, &account_d) == 4.0,
        format!(
            "before any selection the configured cap: {:?}",
            samples(&before, CAP)
        ),
    );
    open_and_use(
        &proxy,
        &ca_pem,
        serde_json::json!({ "ah_session_id": "unnamed-bound", "agent": "claude" }),
    )
    .await;
    let after = scrape(&proxy, &ca_pem).await;
    log.check(
        total(&after, CAP, &account_d)
            == f64::from(ah_credentials::SHIPPED_MAX_CONCURRENT_PER_ACCOUNT),
        format!(
            "after it the bound applied to the unread account: {:?}",
            samples(&after, CAP)
        ),
    );
}

// ---------------------------------------------------------------------------
// Limit events and interrupted sessions (T7, T8)
// ---------------------------------------------------------------------------

use llm_api_proxy::remote::selection::{LIMIT_EVENT_WINDOWS, LimitCause};

/// Anthropic's unified headers of one response: the weekly window `weekly`
/// (`allowed` or `rejected`), and the 5-hour one when `five_hour` is set.
fn unified(weekly: &str, five_hour: Option<&str>, reset_secs: i64) -> Vec<(String, String)> {
    let reset = reset_secs.to_string();
    let mut headers = vec![
        (
            "anthropic-ratelimit-unified-7d-status".to_string(),
            weekly.to_string(),
        ),
        (
            "anthropic-ratelimit-unified-7d-utilization".to_string(),
            if weekly == "rejected" { "1.00" } else { "0.50" }.to_string(),
        ),
        (
            "anthropic-ratelimit-unified-7d-reset".to_string(),
            reset.clone(),
        ),
    ];
    if let Some(status) = five_hour {
        headers.extend([
            (
                "anthropic-ratelimit-unified-5h-status".to_string(),
                status.to_string(),
            ),
            (
                "anthropic-ratelimit-unified-5h-utilization".to_string(),
                if status == "rejected" { "1.00" } else { "0.10" }.to_string(),
            ),
            ("anthropic-ratelimit-unified-5h-reset".to_string(), reset),
        ]);
    }
    headers
}

/// `test_limit_events_count_transitions_by_window_and_cause` (EWS11 T7): the
/// limit book enters a window once per limit episode, whichever way it learns
/// of it (a limited reading, a provider limit answer), by window (`weekly`,
/// `rolling_5h`, `other` for an answer that names none); the repeats while it
/// stays limited enter nothing, and a new limit after a reading that shows the
/// window not limited enters again. The cause follows MAS-AREQ2: `forced` only
/// for named sessions and the overrides (`five_hour_override`,
/// `weekly_override`, `cap_override`), `placed` for every other one
/// (affinity and associated included) and whenever one placed session is live,
/// `outside` with none. The listener counting both runs end to end in
/// `test_weekly_limit_interrupted_sessions_by_five_hour_state`.
///
/// Falsified by counting every limited reading or answer (no transition), or
/// by counting affinity as forced (MUT M7).
#[test]
fn test_limit_events_count_transitions_by_window_and_cause() {
    let book = LimitBook::default();
    let now_ms = NOW_SECS * 1000;
    let reset = NOW_SECS + 24 * HOUR;
    let read = |headers: Vec<(String, String)>, at_ms: i64| {
        let observations = book.observe_headers(
            AgentSoftware::Claude,
            "account-A",
            headers.iter().map(|(n, v)| (n.as_str(), v.as_str())),
            at_ms,
        );
        book.limit_entries_of_readings(AgentSoftware::Claude, "account-A", &observations, at_ms)
    };

    // Vacuity guard: the readings are parsed at all.
    assert_eq!(
        read(unified("allowed", Some("allowed"), reset), now_ms),
        Vec::<&str>::new()
    );
    assert_eq!(
        read(unified("rejected", Some("allowed"), reset), now_ms),
        ["weekly"]
    );
    for repeat in 1..=3 {
        assert!(
            read(unified("rejected", Some("allowed"), reset), now_ms + repeat).is_empty(),
            "repeat {repeat} of the same limit"
        );
    }
    // The provider's 429 for the same window is the same limit.
    assert_eq!(
        book.limit_entry_of_answer(
            AgentSoftware::Claude,
            "account-A",
            Some("weekly"),
            reset * 1000,
            now_ms + 10
        ),
        None
    );
    // Recovery, then a new limit.
    assert!(read(unified("allowed", Some("allowed"), reset), now_ms + 20).is_empty());
    assert_eq!(
        read(unified("rejected", Some("allowed"), reset), now_ms + 30),
        ["weekly"]
    );
    // The 5-hour window is its own episode.
    assert_eq!(
        read(unified("rejected", Some("rejected"), reset), now_ms + 40),
        ["rolling_5h"]
    );
    // An answer naming no window while an episode is open is that episode.
    assert_eq!(
        book.limit_entry_of_answer(
            AgentSoftware::Claude,
            "account-A",
            None,
            reset * 1000,
            now_ms + 50
        ),
        None
    );
    // Both windows recover: an unnamed answer enters `other`, once.
    assert!(read(unified("allowed", Some("allowed"), reset), now_ms + 60).is_empty());
    assert_eq!(
        book.limit_entry_of_answer(
            AgentSoftware::Claude,
            "account-A",
            None,
            now_ms + 5_000,
            now_ms + 70
        ),
        Some("other")
    );
    assert_eq!(
        book.limit_entry_of_answer(
            AgentSoftware::Claude,
            "account-A",
            None,
            now_ms + 5_000,
            now_ms + 80
        ),
        None
    );
    // That episode ends at its `until`: a later unnamed answer enters again.
    assert_eq!(
        book.limit_entry_of_answer(
            AgentSoftware::Claude,
            "account-A",
            None,
            now_ms + 99_000,
            now_ms + 6_000
        ),
        Some("other")
    );
    // Another account's limit is its own.
    assert_eq!(
        book.limit_entry_of_answer(
            AgentSoftware::Claude,
            "account-B",
            Some("rolling_5h"),
            reset * 1000,
            now_ms
        ),
        Some("rolling_5h")
    );
    assert!(LIMIT_EVENT_WINDOWS.contains(&"other"));

    // The cause.
    assert_eq!(
        LimitCause::of_live(1, 3),
        LimitCause::Placed,
        "one placed session decides"
    );
    assert_eq!(LimitCause::of_live(0, 2), LimitCause::Forced);
    assert_eq!(LimitCause::of_live(0, 0), LimitCause::Outside);
    let forced: Vec<&str> = SelectionReason::ALL
        .into_iter()
        .filter(|reason| reason.is_forced())
        .map(SelectionReason::as_str)
        .collect();
    assert_eq!(
        forced,
        [
            "named",
            "five_hour_override",
            "weekly_override",
            "cap_override"
        ]
    );
}

/// What the T8 provider answers one account's requests with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Answer {
    /// 200 with an allowed weekly window.
    Allowed,
    /// 429 with the weekly window rejected.
    WeeklyRejected,
    /// One 429 that reports a usage limit in its body and names no window
    /// (no limit headers), then [`Answer::Allowed`]. (A bare 429 with only
    /// `retry-after` is the fleet's capacity throttle, not an account limit.)
    UsageLimitOnce,
}

/// The T8 accounts: (name, key, whether its responses carry a 5-hour window).
const T8_ACCOUNTS: [(&str, &str, bool); 3] = [
    ("account-A", "sk-ant-test-t8-a", true),
    ("account-B", "sk-ant-test-t8-b", true),
    ("account-C", "sk-ant-test-t8-c", false),
];

/// `test_weekly_limit_interrupted_sessions_by_five_hour_state` (EWS11 T8, and
/// T7 through the listener): through `serve-remote`, with three named sessions
/// live on `account-A` (responses with a 5-hour window: `present`), its weekly
/// window entering a limit counts one `weekly`/`forced` event and adds the 3
/// live sessions under `present`; the two repeats add nothing; after a reading
/// that shows it allowed, a second limit adds one event and 3 sessions again.
/// An associated-account session on `account-C` (responses with no 5-hour
/// window: `unknown`) entering its weekly limit counts `weekly`/`placed` and
/// one session under `unknown`; a usage-limit 429 naming no window on `account-B` counts
/// `other`/`placed` and no interrupted session. Before any of it every
/// series is at 0.
///
/// Falsified by adding 1 per entry instead of the live sessions, reading
/// another account's 5-hour state (MUT M8), or counting the repeats (MUT M7).
#[tokio::test]
async fn test_weekly_limit_interrupted_sessions_by_five_hour_state() {
    let mut log = TestLog::new("test_weekly_limit_interrupted_sessions_by_five_hour_state");
    let work = tempfile::tempdir().expect("tempdir");
    let answers: Arc<std::sync::Mutex<BTreeMap<String, Answer>>> = Arc::new(std::sync::Mutex::new(
        T8_ACCOUNTS
            .iter()
            .map(|(_, key, _)| (key.to_string(), Answer::Allowed))
            .collect(),
    ));
    let start = chrono::Utc::now().timestamp();
    let provider = {
        let answers = Arc::clone(&answers);
        ProviderSim::start_with(
            work.path(),
            Arc::new(move |request: &ObservedRequest| {
                let mut response = SimResponse::ok();
                let key = request.header_values("x-api-key").into_iter().next().unwrap_or_default();
                let Some((_, _, five_hour)) = T8_ACCOUNTS.iter().find(|(_, k, _)| *k == key) else {
                    return response;
                };
                let mut answers = answers.lock().expect("answers");
                let answer = answers.get(&key).copied().unwrap_or(Answer::Allowed);
                let weekly = match answer {
                    Answer::Allowed => "allowed",
                    Answer::WeeklyRejected => {
                        response.status = 429;
                        "rejected"
                    }
                    Answer::UsageLimitOnce => {
                        answers.insert(key.clone(), Answer::Allowed);
                        response.status = 429;
                        response.body = br#"{"type":"error","error":{"type":"rate_limit_error","message":"usage limit reached"}}"#.to_vec();
                        return response;
                    }
                };
                response.headers.extend(unified(
                    weekly,
                    five_hour.then_some("allowed"),
                    start + 24 * HOUR,
                ));
                response
            }),
        )
        .await
    };
    let mut setup = ProxySetup::bare(work.path()).with_provider(&provider);
    for (name, key, _) in T8_ACCOUNTS {
        setup
            .add_account(
                AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": key }),
            )
            .await;
    }
    let hashes = work.path().join("admin-token-hashes");
    std::fs::write(
        &hashes,
        format!(
            "# throwaway admin token\n{} ops\n",
            DeviceToken::new(ADMIN_TOKEN).sha256_hex()
        ),
    )
    .expect("write admin hashes");
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let proxy = setup.start(&mut log, "selmetrics-t8").await;
    let ca_pem = setup.ca_pem();
    let set = |key: &str, answer: Answer| {
        answers.lock().expect("answers").insert(key.to_string(), answer);
    };

    const EVENTS: &str = "ah_llm_proxy_account_limit_events_total";
    const INTERRUPTED: &str = "ah_llm_proxy_account_weekly_limit_interrupted_sessions_total";
    let before = scrape(&proxy, &ca_pem).await;
    let zero = samples(&before, EVENTS);
    log.check(
        zero.len() == LIMIT_EVENT_WINDOWS.len() * LimitCause::ALL.len()
            && zero.iter().all(|(_, v)| *v == 0.0),
        format!("every window x cause of claude at 0: {zero:?}"),
    );
    let zero = samples(&before, INTERRUPTED);
    log.check(
        zero.len() == 3 * 3 && zero.iter().all(|(_, v)| *v == 0.0),
        format!("every 5-hour state of the three accounts at 0: {zero:?}"),
    );

    // A request through an open session, whatever it is answered.
    let send = |session: String| {
        let addr = proxy.addr();
        let ca_pem = ca_pem.clone();
        async move {
            fetch(
                addr,
                &ca_pem,
                &post(
                    &format!("/p/{PROVIDER_HOST}/v1/messages"),
                    Some(&session),
                    r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#,
                ),
            )
            .await
            .status
        }
    };
    let open = |body: serde_json::Value| {
        let addr = proxy.addr();
        let ca_pem = ca_pem.clone();
        async move {
            let response = open_capture_session(addr, &ca_pem, VALID_TOKEN, &body).await;
            assert_eq!(response.status, 201, "{body}: {}", response.body_text());
            basic(&capture_session_id(&response), VALID_TOKEN)
        }
    };
    // Read `family` with `with` until it reaches `expected` (an entry seen in
    // a response's readings is counted by a task), or give up after 10 s.
    let settle = |family: &'static str, with: Vec<(&'static str, &'static str)>, expected: f64| {
        let proxy = &proxy;
        let ca_pem = ca_pem.clone();
        async move {
            let mut value = f64::NAN;
            for _ in 0..50 {
                value = total(&scrape(proxy, &ca_pem).await, family, &with);
                if value == expected {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            value
        }
    };

    // Three named sessions live on account-A.
    let mut named = Vec::new();
    for index in 0..3 {
        let session = open(serde_json::json!({
            "ah_session_id": format!("t8-named-{index}"), "agent": "claude", "account": "account-A"
        }))
        .await;
        log.check(
            send(session.clone()).await == 200,
            "account-A answers while allowed",
        );
        named.push(session);
    }
    set("sk-ant-test-t8-a", Answer::WeeklyRejected);
    for session in &named {
        let status = send(session.clone()).await;
        log.line(format!("account-A while limited: {status}"));
    }
    let weekly_forced = vec![
        ("agent", "claude"),
        ("window", "weekly"),
        ("cause", "forced"),
    ];
    let a_present = vec![("account", "account-A"), ("five_hour_state", "present")];
    log.check(
        settle(EVENTS, weekly_forced.clone(), 1.0).await == 1.0,
        "the first weekly limit of account-A is one forced event; the two repeats add none",
    );
    log.check(
        settle(INTERRUPTED, a_present.clone(), 3.0).await == 3.0,
        "it interrupts the 3 live sessions, under present",
    );
    // Recovery, then a second limit.
    set("sk-ant-test-t8-a", Answer::Allowed);
    log.check(send(named[0].clone()).await == 200, "account-A recovers");
    set("sk-ant-test-t8-a", Answer::WeeklyRejected);
    send(named[1].clone()).await;
    log.check(
        settle(EVENTS, weekly_forced.clone(), 2.0).await == 2.0,
        "a limit after a recovery is a new event",
    );
    log.check(
        settle(INTERRUPTED, a_present.clone(), 6.0).await == 6.0,
        "and interrupts the 3 sessions again",
    );

    // An associated-account session on account-C (no 5-hour window).
    let on_c = open(serde_json::json!({
        "ah_session_id": "t8-c", "agent": "claude", "associated_account": "account-C"
    }))
    .await;
    log.check(
        send(on_c.clone()).await == 200,
        "account-C answers while allowed",
    );
    set("sk-ant-test-t8-c", Answer::WeeklyRejected);
    send(on_c).await;
    log.check(
        settle(
            EVENTS,
            vec![
                ("agent", "claude"),
                ("window", "weekly"),
                ("cause", "placed"),
            ],
            1.0,
        )
        .await
            == 1.0,
        "an associated-account session is placed",
    );
    log.check(
        settle(
            INTERRUPTED,
            vec![("account", "account-C"), ("five_hour_state", "unknown")],
            1.0,
        )
        .await
            == 1.0,
        "account-C's weekly limit interrupts its one session, under unknown",
    );

    // A usage-limit 429 naming no window on account-B: `other`, placed,
    // nothing interrupted.
    let on_b = open(serde_json::json!({
        "ah_session_id": "t8-b", "agent": "claude", "associated_account": "account-B"
    }))
    .await;
    log.check(
        send(on_b.clone()).await == 200,
        "account-B answers while allowed",
    );
    set("sk-ant-test-t8-b", Answer::UsageLimitOnce);
    let status = send(on_b).await;
    log.line(format!("account-B after a usage-limit 429: {status}"));
    log.check(
        settle(
            EVENTS,
            vec![
                ("agent", "claude"),
                ("window", "other"),
                ("cause", "placed"),
            ],
            1.0,
        )
        .await
            == 1.0,
        "a 429 naming no window is an `other` event",
    );

    let after = scrape(&proxy, &ca_pem).await;
    log.line(format!("metrics after:\n{after}"));
    log.check(
        total(&after, EVENTS, &[("agent", "claude")]) == 4.0,
        "four limit events in all: two forced weekly, one placed weekly, one other",
    );
    log.check(
        total(&after, EVENTS, &[("window", "rolling_5h")]) == 0.0
            && total(&after, EVENTS, &[("cause", "outside")]) == 0.0,
        "no 5-hour limit and nothing outside",
    );
    log.check(
        total(&after, INTERRUPTED, &[]) == 7.0
            && total(&after, INTERRUPTED, &[("account", "account-B")]) == 0.0,
        "7 interrupted sessions in all, none on account-B",
    );
}

/// `test_extra_usage_rejected_enters_no_limit_event` (EWS11 T7): a
/// successful response to an account without extra usage carries
/// `anthropic-ratelimit-unified-overage-status: rejected`, which the limit
/// book stores as a `limited` overage window. That says extra usage is not
/// available (`is_plan_limit`, `specs/Account-Limits-Dashboard.md`
/// § Availability), not that the account entered a limit, so it enters no
/// limit event; the weekly window read limited in the same response still
/// does.
///
/// Falsified by reading the overage window as a plan window (the S3 review's
/// probe).
#[test]
fn test_extra_usage_rejected_enters_no_limit_event() {
    let book = LimitBook::default();
    let now_ms = NOW_SECS * 1000;
    let reset = NOW_SECS + 24 * HOUR;
    let with_overage_rejected = |weekly: &str| {
        let mut headers = unified(weekly, Some("allowed"), reset);
        headers.push((
            "anthropic-ratelimit-unified-overage-status".to_string(),
            "rejected".to_string(),
        ));
        headers
    };
    let read = |headers: &[(String, String)], at_ms: i64| {
        let observations = book.observe_headers(
            AgentSoftware::Claude,
            "account-A",
            headers.iter().map(|(n, v)| (n.as_str(), v.as_str())),
            at_ms,
        );
        assert!(
            observations.iter().any(|o| {
                o.values.window_kind == ah_account_limits::WindowKind::Overage
                    && o.values.status == ah_account_limits::WindowStatus::Limited
            }),
            "the response is read as a limited overage window: {observations:?}"
        );
        book.limit_entries_of_readings(AgentSoftware::Claude, "account-A", &observations, at_ms)
    };
    assert_eq!(
        read(&with_overage_rejected("allowed"), now_ms),
        Vec::<&str>::new()
    );
    assert_eq!(
        read(&with_overage_rejected("rejected"), now_ms + 1_000),
        vec!["weekly"]
    );
}
