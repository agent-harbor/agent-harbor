// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remedy core against `specs/Fleet-Balance/Remedies.md` (FBAL-M4):
//! § Lifecycle over every (status, event) pair under a test clock,
//! § Lifecycle Verification (the generic supply rule and an action's own
//! verification), § Ranking with `offer-count` and ranking out, the
//! unverified penalty, offering again after a record ends, and condition 4
//! of § Near the practical limit over the remedies of every pool.
//!
//! One test double, `TestKind`, an implementation of the `RemedyKind`
//! trait. It is justified because no real remedy kind exists (each
//! catalogue action is a later plan: "It does not create remedies by
//! itself", FBAL-M4), yet the shared rules (`propose`, `verify`,
//! `reoffer_after`) take a kind. `TestKind` stands in for a catalogue
//! action and nothing else: it returns the summary, options and artifact
//! verdict its fields hold, and optionally an own verification that judges
//! exactly as Away-Hours.md § Lifecycle describes (pending inside the
//! window, inconclusive after it when the evidence cannot judge). Every
//! rule under test is the crate's real code; the clock is a parameter.
//! `CampaignKind` wraps it to answer one more question the same way, the
//! campaign verify window, and delegates the rest; `EarlyUnverifiedKind`
//! likewise, with an own verification that judges before its window ends.

use ah_fleet_balance::remedies::RemedyConfig;
use ah_fleet_balance::remedies::kind::{
    NewRemedy, OwnVerdict, RemedyKind, Reoffer, SupplyEvidence, SupplySample, VerificationOutcome,
    VerifyError, VerifyWindow, VerifyWindowClass, baseline, propose, reoffer_after,
    resolve_autonomy, unverified_penalty, verify,
};
use ah_fleet_balance::remedies::lifecycle::{
    ApplyRefused, RemedyEvent, RemedyEventKind, TransitionRefused, apply, transition,
};
use ah_fleet_balance::remedies::near_limit::{
    OperatorNumbers, StandingRemedy, near_limit, reasonable_remedies_exhausted,
};
use ah_fleet_balance::remedies::ranking::{CostClass, RankCandidate, RankError, rank};
use ah_rest_api_contract::fleet_balance::NearLimit;
use ah_rest_api_contract::fleet_remedies::{
    AcceptedBy, InvalidRemedy, Remedy, RemedyAutonomy, RemedyCategory, RemedyId, RemedyOption,
    RemedyStatus,
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::json;

// ---------------------------------------------------------------------------
// Clock, ids and records
// ---------------------------------------------------------------------------

/// The test clock's origin, 2026-12-09T08:00:00Z.
fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 9, 8, 0, 0).single().expect("valid time")
}

/// `t0` plus `minutes`.
fn at(minutes: i64) -> DateTime<Utc> {
    t0() + Duration::minutes(minutes)
}

/// A distinct id per `n`, created at `t0`.
fn id(n: u8) -> RemedyId {
    RemedyId::from_parts(t0().timestamp_millis(), [n; 10])
}

fn option(effect_sessions: f64, time_to_effect_seconds: u64) -> RemedyOption {
    RemedyOption {
        effect_sessions,
        time_to_effect_seconds,
        price: None,
        detail: json!({}),
    }
}

/// A `status` record of `action` in `pool`, created and last changed at
/// `t0`.
fn record(n: u8, action: &str, pool: &str, status: RemedyStatus) -> Remedy {
    Remedy {
        id: id(n),
        kind: RemedyCategory::of_action(action).expect("catalogue name"),
        action: action.to_string(),
        pool: pool.to_string(),
        condition: format!("balance:deficit:{pool}:test"),
        options: vec![option(4.0, 600)],
        autonomy: RemedyAutonomy::Prepare,
        status,
        accepted_by: None,
        accepted_option: None,
        accepted_at: None,
        evidence: Vec::new(),
        created_at: t0(),
        updated_at: t0(),
        summary: "Get more throughput by testing".to_string(),
        runs_inline: false,
        href: None,
    }
}

// ---------------------------------------------------------------------------
// The test double: one catalogue action
// ---------------------------------------------------------------------------

/// What `TestKind` reads.
struct TestFacts {
    /// Whether the artifact exists (an executor that ran a session, …).
    artifact: bool,
    /// For the own verification: whether the window's evidence can judge
    /// the remedy (Away-Hours.md: presence known, enough away hours).
    evidence_can_judge: bool,
    /// For the own verification: whether the condition cleared.
    condition_cleared: bool,
}

/// A catalogue action whose answers are its fields (see the file header).
struct TestKind {
    action: &'static str,
    highest: RemedyAutonomy,
    default: RemedyAutonomy,
    /// Whether it defines its own verification.
    own_verification: bool,
}

impl TestKind {
    /// An action verified by the generic supply rule.
    fn generic(action: &'static str) -> Self {
        Self {
            action,
            highest: RemedyAutonomy::Execute,
            default: RemedyAutonomy::Prepare,
            own_verification: false,
        }
    }

    /// An action with its own verification, like `operator.away_work`.
    fn with_own_verification(action: &'static str) -> Self {
        Self {
            own_verification: true,
            ..Self::generic(action)
        }
    }
}

impl RemedyKind for TestKind {
    type Facts = TestFacts;

    fn action(&self) -> &str {
        self.action
    }

    fn summary(&self, _facts: &TestFacts) -> String {
        "Use the hours you're away by asking the manager to plan for them".to_string()
    }

    fn options(&self, _facts: &TestFacts) -> Vec<RemedyOption> {
        vec![option(4.0, 600), option(8.0, 1200)]
    }

    fn artifact_exists(&self, _remedy: &Remedy, facts: &TestFacts) -> bool {
        facts.artifact
    }

    fn highest_autonomy(&self) -> RemedyAutonomy {
        self.highest
    }

    fn default_autonomy(&self) -> RemedyAutonomy {
        self.default
    }

    fn own_verification(
        &self,
        _remedy: &Remedy,
        facts: &TestFacts,
        window: VerifyWindow,
        now: DateTime<Utc>,
    ) -> Option<OwnVerdict> {
        if !self.own_verification {
            return None;
        }
        Some(if facts.evidence_can_judge && facts.condition_cleared {
            OwnVerdict::Verified
        } else if now < window.ends_at {
            OwnVerdict::Pending
        } else if facts.evidence_can_judge {
            OwnVerdict::Unverified
        } else {
            OwnVerdict::Inconclusive
        })
    }
}

/// [`TestKind`] as a campaign: the 24-hour verify window
/// (Remedies.md § Lifecycle, Verification), everything else delegated.
struct CampaignKind(TestKind);

impl RemedyKind for CampaignKind {
    type Facts = TestFacts;

    fn action(&self) -> &str {
        self.0.action()
    }

    fn summary(&self, facts: &TestFacts) -> String {
        self.0.summary(facts)
    }

    fn options(&self, facts: &TestFacts) -> Vec<RemedyOption> {
        self.0.options(facts)
    }

    fn artifact_exists(&self, remedy: &Remedy, facts: &TestFacts) -> bool {
        self.0.artifact_exists(remedy, facts)
    }

    fn highest_autonomy(&self) -> RemedyAutonomy {
        self.0.highest_autonomy()
    }

    fn verify_window_class(&self) -> VerifyWindowClass {
        VerifyWindowClass::Campaign
    }
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

/// A representative event of each kind, valid at `now` (the window of
/// `WindowPassed` has ended).
fn event_of(kind: RemedyEventKind, now: DateTime<Utc>) -> RemedyEvent {
    match kind {
        RemedyEventKind::RankedIn => RemedyEvent::RankedIn,
        RemedyEventKind::RankedOut => RemedyEvent::RankedOut,
        RemedyEventKind::ConditionCleared => RemedyEvent::ConditionCleared,
        RemedyEventKind::Accepted => RemedyEvent::Accepted {
            by: AcceptedBy::Person("user_1".into()),
            option: 0,
        },
        RemedyEventKind::Dismissed => RemedyEvent::Dismissed,
        RemedyEventKind::Started => RemedyEvent::Started,
        RemedyEventKind::NeedsPerson => RemedyEvent::NeedsPerson,
        RemedyEventKind::RequestCompleted => RemedyEvent::RequestCompleted,
        RemedyEventKind::Declined => RemedyEvent::Declined,
        RemedyEventKind::RequestCancelled => RemedyEvent::RequestCancelled,
        RemedyEventKind::RequestExpired => RemedyEvent::RequestExpired,
        RemedyEventKind::StepsFinished => RemedyEvent::StepsFinished,
        RemedyEventKind::Failed => RemedyEvent::Failed,
        RemedyEventKind::Verified => RemedyEvent::Verified,
        RemedyEventKind::WindowPassed => RemedyEvent::WindowPassed {
            window_ends_at: now,
        },
        RemedyEventKind::Inconclusive => RemedyEvent::Inconclusive,
    }
}

/// Every edge of the Remedies.md § Lifecycle diagram (post-approval edges
/// included, and `accepted → failed` of agent-upgrades 2026-12-09), as
/// (from, event, to). Nothing else is allowed.
const ALLOWED: &[(RemedyStatus, RemedyEventKind, RemedyStatus)] = {
    use RemedyEventKind as E;
    use RemedyStatus as S;
    &[
        (S::Proposed, E::RankedIn, S::Offered),
        (S::Offered, E::RankedOut, S::Proposed),
        (S::Proposed, E::ConditionCleared, S::Expired),
        (S::Offered, E::ConditionCleared, S::Expired),
        (S::Offered, E::Accepted, S::Accepted),
        (S::Offered, E::Dismissed, S::Dismissed),
        (S::Accepted, E::Started, S::InProgress),
        (S::Accepted, E::Failed, S::Failed),
        (S::InProgress, E::NeedsPerson, S::WaitingOnPerson),
        (S::WaitingOnPerson, E::RequestCompleted, S::InProgress),
        (S::InProgress, E::Declined, S::Dismissed),
        (S::WaitingOnPerson, E::Declined, S::Dismissed),
        (S::WaitingOnPerson, E::RequestCancelled, S::Failed),
        (S::WaitingOnPerson, E::RequestExpired, S::Failed),
        (S::InProgress, E::StepsFinished, S::Done),
        (S::InProgress, E::Failed, S::Failed),
        (S::Done, E::Verified, S::Verified),
        (S::Done, E::WindowPassed, S::Unverified),
        (S::Done, E::Inconclusive, S::Inconclusive),
    ]
};

#[test]
fn test_remedy_lifecycle_transitions_follow_the_spec() {
    let now = at(0);
    let mut checked = 0;
    for from in RemedyStatus::ALL {
        for kind in RemedyEventKind::ALL {
            let event = event_of(kind, now);
            assert_eq!(event.kind(), kind, "event_of builds the kind asked for");
            let expected =
                ALLOWED.iter().find(|(f, e, _)| *f == from && *e == kind).map(|(_, _, to)| *to);
            let got = transition(from, &event, now);
            match expected {
                Some(to) => assert_eq!(got, Ok(to), "{from} on {kind:?} goes to {to}"),
                None if from.is_terminal() => assert_eq!(
                    got,
                    Err(TransitionRefused::Terminal { from, event: kind }),
                    "{from} is final, {kind:?} refused"
                ),
                None => assert_eq!(
                    got,
                    Err(TransitionRefused::NotAllowed { from, event: kind }),
                    "{from} on {kind:?} refused"
                ),
            }
            checked += 1;
        }
    }
    assert_eq!(checked, 12 * 16, "every (status, event) pair");
    // The table names each edge once, and from a status that is not final.
    for (index, (from, kind, _)) in ALLOWED.iter().enumerate() {
        assert!(!from.is_terminal());
        assert!(
            !ALLOWED[index + 1..].iter().any(|(f, e, _)| f == from && e == kind),
            "{from} on {kind:?} is listed twice"
        );
    }
}

#[test]
fn test_unverified_waits_for_the_window_to_end() {
    let ends = at(120);
    let event = RemedyEvent::WindowPassed {
        window_ends_at: ends,
    };
    assert_eq!(
        transition(RemedyStatus::Done, &event, at(119)),
        Err(TransitionRefused::WindowOpen {
            window_ends_at: ends,
            now: at(119)
        })
    );
    assert_eq!(
        transition(RemedyStatus::Done, &event, ends),
        Ok(RemedyStatus::Unverified)
    );
}

#[test]
fn test_apply_records_acceptance_and_leaves_refusals_unchanged() {
    let mut remedy = record(1, "compute.rent_managed", "any", RemedyStatus::Offered);
    remedy.options.push(option(8.0, 600));

    let missing = RemedyEvent::Accepted {
        by: AcceptedBy::Policy("fleet.balance.remedies.compute.rent_managed.policy".into()),
        option: 2,
    };
    let before = remedy.clone();
    assert_eq!(
        apply(&mut remedy, &missing, at(5)),
        Err(ApplyRefused::NoSuchOption {
            option: 2,
            count: 2
        })
    );
    assert_eq!(remedy, before, "a refusal changes nothing");

    let accept = RemedyEvent::Accepted {
        by: AcceptedBy::Person("user_1".into()),
        option: 1,
    };
    assert_eq!(
        apply(&mut remedy, &accept, at(5)),
        Ok(RemedyStatus::Accepted)
    );
    assert_eq!(
        remedy.accepted_by,
        Some(AcceptedBy::Person("user_1".into()))
    );
    assert_eq!(remedy.chosen_option().map(|o| o.effect_sessions), Some(8.0));
    assert_eq!(remedy.updated_at, at(5));

    let before = remedy.clone();
    assert_eq!(
        apply(&mut remedy, &RemedyEvent::Started, at(4)),
        Err(ApplyRefused::ClockBehind {
            now: at(4),
            updated_at: at(5)
        })
    );
    assert_eq!(
        apply(&mut remedy, &RemedyEvent::ConditionCleared, at(6)),
        Err(ApplyRefused::Transition(TransitionRefused::NotAllowed {
            from: RemedyStatus::Accepted,
            event: RemedyEventKind::ConditionCleared
        })),
        "an accepted remedy runs to its end when its condition clears"
    );
    assert_eq!(remedy, before);
}

#[test]
fn test_a_person_can_decline_and_a_lost_request_fails_the_remedy() {
    // Dismissal from in_progress and waiting_on_person, and a cancelled or
    // expired request, walked on a record as the server will.
    let accept = RemedyEvent::Accepted {
        by: AcceptedBy::Person("user_1".into()),
        option: 0,
    };
    let walk = |events: &[RemedyEvent]| {
        let mut remedy = record(1, "inference.upgrade_plan", "any", RemedyStatus::Offered);
        for (minute, event) in events.iter().enumerate() {
            apply(&mut remedy, event, at(minute as i64)).expect("allowed step");
        }
        remedy.status
    };
    let to_waiting = [
        accept.clone(),
        RemedyEvent::Started,
        RemedyEvent::NeedsPerson,
    ];
    assert_eq!(
        walk(&[accept.clone(), RemedyEvent::Started, RemedyEvent::Declined]),
        RemedyStatus::Dismissed
    );
    for (last, expected) in [
        (RemedyEvent::Declined, RemedyStatus::Dismissed),
        (RemedyEvent::RequestCancelled, RemedyStatus::Failed),
        (RemedyEvent::RequestExpired, RemedyStatus::Failed),
        (RemedyEvent::RequestCompleted, RemedyStatus::InProgress),
    ] {
        let mut events = to_waiting.to_vec();
        events.push(last.clone());
        assert_eq!(walk(&events), expected, "waiting_on_person on {last:?}");
    }
}

// ---------------------------------------------------------------------------
// Verification and offering again
// ---------------------------------------------------------------------------

/// Proposes a record of `kind` at `now`, offers, accepts option 0, starts
/// and finishes it at `done_at`.
fn run_to_done(kind: &TestKind, n: u8, facts: &TestFacts, done_at: DateTime<Utc>) -> Remedy {
    run_option_to_done(kind, n, facts, done_at, 0)
}

/// [`run_to_done`], accepting option `option`.
fn run_option_to_done<K: RemedyKind<Facts = TestFacts>>(
    kind: &K,
    n: u8,
    facts: &TestFacts,
    done_at: DateTime<Utc>,
    option: u32,
) -> Remedy {
    let new = NewRemedy {
        id: id(n),
        pool: "any".into(),
        condition: "balance:away-capacity-unused".into(),
        configured_autonomy: None,
    };
    let mut remedy = propose(kind, facts, new, t0()).expect("valid record");
    assert_eq!(remedy.status, RemedyStatus::Proposed);
    for event in [
        RemedyEvent::RankedIn,
        RemedyEvent::Accepted {
            by: AcceptedBy::Person("user_1".into()),
            option,
        },
        RemedyEvent::Started,
    ] {
        apply(&mut remedy, &event, t0()).expect("allowed step");
    }
    apply(&mut remedy, &RemedyEvent::StepsFinished, done_at).expect("done");
    remedy
}

/// The supply was 10 at acceptance (`t0`, as [`run_to_done`] accepts) and
/// grew by 3 sessions (more than half of option 0's 4) one hour after
/// `done_at`.
fn supply_moved(done_at: DateTime<Utc>) -> SupplyEvidence {
    SupplyEvidence {
        samples: vec![
            SupplySample {
                at: t0(),
                supply: 10.0,
            },
            SupplySample {
                at: done_at + Duration::hours(1),
                supply: 13.0,
            },
        ],
    }
}

#[test]
fn test_an_action_with_its_own_verification_can_end_inconclusive() {
    let config = RemedyConfig::default();
    let kind = TestKind::with_own_verification("operator.away_work");
    let facts = TestFacts {
        artifact: true,
        evidence_can_judge: false,
        condition_cleared: false,
    };
    let done_at = at(10);
    let mut remedy = run_to_done(&kind, 1, &facts, done_at);
    let supply = supply_moved(done_at);
    let window = config.verify_window_operator;
    assert_eq!(kind.verify_window_class(), VerifyWindowClass::Operator);

    // Inside its 7-day window it is pending, although the supply moved:
    // the generic rule is not consulted.
    let (outcome, _) =
        verify(&kind, &remedy, &facts, &supply, &config, at(120)).expect("done record");
    assert_eq!(outcome, VerificationOutcome::Pending);

    // When the window ends with evidence that cannot judge, it ends
    // inconclusive, not verified.
    let ends = done_at + window;
    let (outcome, verify_window) =
        verify(&kind, &remedy, &facts, &supply, &config, ends).expect("done record");
    assert_eq!(outcome, VerificationOutcome::Inconclusive);
    assert_eq!(verify_window.ends_at, ends);
    let event = outcome.event(verify_window).expect("a final outcome");
    assert_eq!(
        apply(&mut remedy, &event, ends),
        Ok(RemedyStatus::Inconclusive)
    );
    assert_eq!(
        transition(remedy.status, &RemedyEvent::RankedIn, ends),
        Err(TransitionRefused::Terminal {
            from: RemedyStatus::Inconclusive,
            event: RemedyEventKind::RankedIn
        }),
        "the inconclusive record is final"
    );

    // It is offered again after its window, as a new record.
    let snooze = kind.snooze(&config);
    let again = reoffer_after(&remedy, window, snooze, false);
    assert_eq!(again, Reoffer::From(ends + window));
    let new = NewRemedy {
        id: RemedyId::from_parts((ends + window).timestamp_millis(), [9; 10]),
        pool: remedy.pool.clone(),
        condition: remedy.condition.clone(),
        configured_autonomy: None,
    };
    let mut second = propose(&kind, &facts, new, ends + window).expect("valid record");
    assert_ne!(second.id, remedy.id, "a new record, with a new id");
    assert_eq!(
        apply(&mut second, &RemedyEvent::RankedIn, ends + window),
        Ok(RemedyStatus::Offered)
    );

    // Control: an action with the generic rule ends verified on the same
    // supply move, inside the standard 2-hour window.
    let generic = TestKind::generic("compute.rent_managed");
    let mut control = run_to_done(&generic, 2, &facts, done_at);
    let (outcome, control_window) = verify(
        &generic,
        &control,
        &facts,
        &supply,
        &config,
        done_at + Duration::hours(1),
    )
    .expect("done record");
    assert_eq!(outcome, VerificationOutcome::Verified);
    assert_eq!(control_window.ends_at, done_at + config.verify_window);
    let event = outcome.event(control_window).expect("a final outcome");
    assert_eq!(
        apply(&mut control, &event, done_at + Duration::hours(1)),
        Ok(RemedyStatus::Verified)
    );
}

#[test]
fn test_generic_verification_needs_the_artifact_and_half_the_effect() {
    let config = RemedyConfig::default();
    let kind = TestKind::generic("compute.rent_managed");
    let with_artifact = TestFacts {
        artifact: true,
        evidence_can_judge: true,
        condition_cleared: false,
    };
    let done_at = at(10);
    let remedy = run_to_done(&kind, 1, &with_artifact, done_at);
    let ends = done_at + config.verify_window;
    let grew = |by: f64, after: Duration| SupplyEvidence {
        samples: vec![
            SupplySample {
                at: t0(),
                supply: 10.0,
            },
            SupplySample {
                at: done_at + after,
                supply: 10.0 + by,
            },
        ],
    };
    let judge = |facts: &TestFacts, supply: &SupplyEvidence, now| {
        verify(&kind, &remedy, facts, supply, &config, now).expect("done record").0
    };
    let hour = Duration::hours(1);
    // Exactly half of option 0's 4 sessions is enough.
    assert_eq!(
        judge(&with_artifact, &grew(2.0, hour), at(100)),
        VerificationOutcome::Verified
    );
    // Less than half: pending inside the window, unverified at its end.
    assert_eq!(
        judge(&with_artifact, &grew(1.9, hour), at(100)),
        VerificationOutcome::Pending
    );
    assert_eq!(
        judge(&with_artifact, &grew(1.9, hour), ends),
        VerificationOutcome::Unverified
    );
    // A move after the window does not count.
    assert_eq!(
        judge(
            &with_artifact,
            &grew(3.0, Duration::hours(3)),
            ends + hour * 2
        ),
        VerificationOutcome::Unverified
    );
    // No artifact, no verification, whatever the supply did.
    let without_artifact = TestFacts {
        artifact: false,
        ..with_artifact
    };
    assert_eq!(
        judge(&without_artifact, &grew(4.0, hour), ends),
        VerificationOutcome::Unverified
    );
    // Only a done record is verified.
    let offered = record(3, "compute.rent_managed", "any", RemedyStatus::Offered);
    assert!(matches!(
        verify(
            &kind,
            &offered,
            &without_artifact,
            &grew(4.0, hour),
            &config,
            ends
        ),
        Err(VerifyError::NotDone { .. })
    ));
}

/// The growth is measured from the supply at acceptance (agent-upgrades
/// 2026-12-10): supply the action added while in progress, before `done`,
/// counts. Measured from `done` it would not move at all here. With no
/// sample from before the acceptance there is no baseline.
#[test]
fn test_verification_measures_the_growth_from_acceptance() {
    let config = RemedyConfig::default();
    let kind = TestKind::generic("compute.rent_managed");
    let facts = TestFacts {
        artifact: true,
        evidence_can_judge: true,
        condition_cleared: false,
    };
    let done_at = at(60);
    let remedy = run_to_done(&kind, 1, &facts, done_at);
    assert_eq!(
        remedy.accepted_at,
        Some(t0()),
        "apply records the acceptance"
    );
    let sample = |minute: i64, supply: f64| SupplySample {
        at: at(minute),
        supply,
    };
    // 10 at acceptance; the executor came up mid-way (13); still 13 after.
    let supply = SupplyEvidence {
        samples: vec![
            sample(-5, 9.0),
            sample(0, 10.0),
            sample(30, 13.0),
            sample(90, 13.0),
        ],
    };
    assert_eq!(baseline(&supply, t0()), Some(10.0));
    let (outcome, _) =
        verify(&kind, &remedy, &facts, &supply, &config, at(100)).expect("done record");
    assert_eq!(outcome, VerificationOutcome::Verified);

    let late = SupplyEvidence {
        samples: vec![sample(30, 13.0), sample(90, 13.0)],
    };
    assert_eq!(
        verify(&kind, &remedy, &facts, &late, &config, at(100)),
        Err(VerifyError::NoBaseline(remedy.id.clone()))
    );
}

#[test]
fn test_unverified_lowers_the_action_until_the_next_success() {
    let ended = |n: u8, pool: &str, status: RemedyStatus, minute: i64| {
        let mut remedy = record(n, "compute.rent_managed", pool, status);
        remedy.updated_at = at(minute);
        remedy
    };
    let action = "compute.rent_managed";
    let unverified = ended(1, "any", RemedyStatus::Unverified, 10);
    assert!(unverified_penalty(
        action,
        "any",
        std::slice::from_ref(&unverified)
    ));
    assert!(
        !unverified_penalty(action, "macos", std::slice::from_ref(&unverified)),
        "per pool"
    );
    assert!(!unverified_penalty(
        "compute.rent_spot",
        "any",
        std::slice::from_ref(&unverified)
    ));
    // An inconclusive end changes nothing; the next verified one lifts it.
    let history = vec![
        unverified.clone(),
        ended(2, "any", RemedyStatus::Inconclusive, 20),
    ];
    assert!(unverified_penalty(action, "any", &history));
    let history = vec![unverified, ended(3, "any", RemedyStatus::Verified, 30)];
    assert!(!unverified_penalty(action, "any", &history));
}

#[test]
fn test_offering_again_after_an_end() {
    let window = Duration::hours(2);
    let snooze = Duration::hours(24);
    let ended = |status| {
        let mut remedy = record(1, "compute.rent_managed", "any", status);
        remedy.updated_at = at(30);
        remedy
    };
    assert_eq!(
        reoffer_after(&ended(RemedyStatus::Offered), window, snooze, false),
        Reoffer::WhileOpen
    );
    assert_eq!(
        reoffer_after(&ended(RemedyStatus::Done), window, snooze, false),
        Reoffer::WhileOpen
    );
    for status in [
        RemedyStatus::Verified,
        RemedyStatus::Unverified,
        RemedyStatus::Failed,
        RemedyStatus::Expired,
    ] {
        assert_eq!(
            reoffer_after(&ended(status), window, snooze, false),
            Reoffer::From(at(30)),
            "{status}"
        );
    }
    assert_eq!(
        reoffer_after(&ended(RemedyStatus::Dismissed), window, snooze, false),
        Reoffer::From(at(30) + snooze)
    );
    assert_eq!(
        reoffer_after(&ended(RemedyStatus::Inconclusive), window, snooze, false),
        Reoffer::From(at(30) + window)
    );
    assert_eq!(
        reoffer_after(&ended(RemedyStatus::Dismissed), window, snooze, true),
        Reoffer::Never
    );
}

#[test]
fn test_propose_builds_a_valid_record_and_refuses_too_much_autonomy() {
    let kind = TestKind::generic("compute.rent_managed");
    let facts = TestFacts {
        artifact: false,
        evidence_can_judge: false,
        condition_cleared: false,
    };
    assert_eq!(resolve_autonomy(&kind, None), Ok(RemedyAutonomy::Prepare));
    let capped = TestKind {
        highest: RemedyAutonomy::Prepare,
        ..TestKind::generic("inference.upgrade_plan")
    };
    assert!(resolve_autonomy(&capped, Some(RemedyAutonomy::Execute)).is_err());
    assert_eq!(
        resolve_autonomy(&capped, Some(RemedyAutonomy::Recommend)),
        Ok(RemedyAutonomy::Recommend)
    );
    let new = |configured_autonomy| NewRemedy {
        id: id(1),
        pool: "any".into(),
        condition: "balance:deficit:any:compute".into(),
        configured_autonomy,
    };
    let remedy = propose(&kind, &facts, new(None), at(1)).expect("valid record");
    assert_eq!(remedy.kind, RemedyCategory::Compute);
    assert_eq!(remedy.options.len(), 2);
    assert_eq!((remedy.created_at, remedy.updated_at), (at(1), at(1)));
    remedy.validate().expect("valid");
    assert!(propose(&capped, &facts, new(Some(RemedyAutonomy::Execute)), at(1)).is_err());
    let unnamed = TestKind::generic("rent");
    assert!(propose(&unnamed, &facts, new(None), at(1)).is_err());
}

// ---------------------------------------------------------------------------
// Ranking
// ---------------------------------------------------------------------------

/// A candidate that relieves its pool's bottleneck, free with no decision,
/// in a pool with a 10-session deficit.
fn candidate(remedy: &Remedy) -> RankCandidate<'_> {
    RankCandidate {
        remedy,
        cost: CostClass::FreeNoDecision,
        needs_operator_time: false,
        relieves_bottleneck: true,
        perishable: false,
        pool_deficit: Some(10.0),
        operator_binds: false,
        penalised: false,
    }
}

fn order_of(candidates: &[RankCandidate<'_>]) -> Vec<RemedyId> {
    rank(candidates, 10).expect("rankable").order
}

#[test]
fn test_ranking_orders_by_cost_class_first() {
    let a = record(1, "compute.rent_managed", "any", RemedyStatus::Proposed);
    let b = record(2, "backlog.plan", "any", RemedyStatus::Proposed);
    let c = record(3, "inference.sign_in", "any", RemedyStatus::Proposed);
    // Costing a, free-with-decision b, free c; the costing one has the
    // biggest effect but the free ones cover the deficit of its capacity.
    let mut free_compute = record(4, "compute.reclaim", "any", RemedyStatus::Proposed);
    free_compute.options = vec![option(10.0, 6000)];
    let candidates = [
        RankCandidate {
            cost: CostClass::Costing,
            ..candidate(&a)
        },
        RankCandidate {
            cost: CostClass::FreeWithDecision,
            ..candidate(&b)
        },
        candidate(&c),
        RankCandidate {
            cost: CostClass::FreeWithDecision,
            ..candidate(&free_compute)
        },
    ];
    // Free with no decision first; the two free-with-decision ones by
    // throughput; the costing one last although its effect is as big.
    assert_eq!(order_of(&candidates), vec![id(3), id(4), id(2), id(1)]);
}

#[test]
fn test_operator_time_ranks_after_free_remedies_while_the_operator_binds() {
    let interview = record(1, "operator.interview", "any", RemedyStatus::Proposed);
    let plan = record(2, "backlog.plan", "any", RemedyStatus::Proposed);
    let mut interview_candidate = RankCandidate {
        cost: CostClass::FreeNoDecision,
        needs_operator_time: true,
        ..candidate(&interview)
    };
    let plan_candidate = RankCandidate {
        cost: CostClass::FreeWithDecision,
        ..candidate(&plan)
    };
    // Not binding: the interview's class (free, no decision) wins.
    assert_eq!(
        order_of(&[plan_candidate, interview_candidate]),
        vec![id(1), id(2)]
    );
    interview_candidate.operator_binds = true;
    let plan_candidate = RankCandidate {
        operator_binds: true,
        ..plan_candidate
    };
    assert_eq!(
        order_of(&[interview_candidate, plan_candidate]),
        vec![id(2), id(1)]
    );
}

/// Remedies.md § Ranking rule 1 (amended 2026-11-25): cost class "orders
/// the ways of growing the same capacity; it never holds back a costing
/// remedy that the free ones do not cover". Inside the compute capacity the
/// free reclaim ranks ahead of the paid rental although the rental adds
/// more; the rental, which the reclaim does not cover, still ranks ahead of
/// another capacity's worse free remedy (an interview while the operator
/// binds). Once free compute covers the deficit, the rental ranks last.
#[test]
fn test_a_costing_remedy_the_free_ones_do_not_cover_is_not_held_back() {
    // Compute deficit of 10; the only free compute remedy adds 2.
    let mut rent = record(1, "compute.rent_managed", "any", RemedyStatus::Proposed);
    rent.options = vec![option(10.0, 600)];
    let mut reclaim = record(2, "compute.reclaim", "any", RemedyStatus::Proposed);
    reclaim.options = vec![option(2.0, 600)];
    let mut interview = record(3, "operator.interview", "any", RemedyStatus::Proposed);
    interview.options = vec![option(5.0, 600)];
    let rent_candidate = RankCandidate {
        cost: CostClass::Costing,
        operator_binds: true,
        ..candidate(&rent)
    };
    let reclaim_candidate = RankCandidate {
        cost: CostClass::FreeWithDecision,
        operator_binds: true,
        ..candidate(&reclaim)
    };
    let interview_candidate = RankCandidate {
        cost: CostClass::FreeWithDecision,
        needs_operator_time: true,
        operator_binds: true,
        ..candidate(&interview)
    };
    assert_eq!(
        order_of(&[interview_candidate, rent_candidate, reclaim_candidate]),
        vec![id(2), id(1), id(3)],
        "free compute first; the uncovered rental before the interview"
    );
    // Once the free compute remedy covers the deficit, cost class holds the
    // rental back behind every free remedy.
    let mut big_reclaim = reclaim.clone();
    big_reclaim.options = vec![option(10.0, 600)];
    let big_reclaim_candidate = RankCandidate {
        cost: CostClass::FreeWithDecision,
        operator_binds: true,
        ..candidate(&big_reclaim)
    };
    assert_eq!(
        order_of(&[rent_candidate, big_reclaim_candidate, interview_candidate]),
        vec![id(2), id(3), id(1)]
    );
}

/// § Ranking rule 1 (amended 2026-11-25): a free remedy that frees a
/// resource other than the one in deficit "ranks after the remedies that
/// relieve the bottleneck". Here it would win on every later key (it is
/// free with no decision and perishable, the rental costs money), so only
/// the relief key puts the rental first.
#[test]
fn test_a_free_remedy_off_the_bottleneck_ranks_after_those_on_it() {
    let reclaim_disk = record(1, "backlog.reclaim_disk", "any", RemedyStatus::Proposed);
    let rent = record(2, "compute.rent_managed", "any", RemedyStatus::Proposed);
    let candidates = [
        RankCandidate {
            relieves_bottleneck: false,
            perishable: true,
            ..candidate(&reclaim_disk)
        },
        RankCandidate {
            cost: CostClass::Costing,
            ..candidate(&rent)
        },
    ];
    assert_eq!(order_of(&candidates), vec![id(2), id(1)]);
    assert_eq!(
        candidates[0].throughput(),
        0.0,
        "it gains nothing by rule 3"
    );
}

#[test]
fn test_perishable_then_throughput_then_time_then_a_stable_tie_break() {
    let mut small = record(1, "inference.sign_in", "any", RemedyStatus::Proposed);
    small.options = vec![option(2.0, 60)];
    let mut big = record(2, "inference.sign_in_b", "any", RemedyStatus::Proposed);
    big.options = vec![option(30.0, 600)];
    let mut perishable = record(3, "backlog.plan", "any", RemedyStatus::Proposed);
    perishable.options = vec![option(1.0, 6000)];
    let mut also_big = record(4, "inference.sign_in_c", "any", RemedyStatus::Proposed);
    also_big.options = vec![option(12.0, 60)];
    let candidates = [
        candidate(&small),
        candidate(&big),
        RankCandidate {
            perishable: true,
            ..candidate(&perishable)
        },
        candidate(&also_big),
    ];
    // Perishable first; then big and also_big tie on throughput (both capped
    // at the 10-session deficit) and also_big is quicker; then small.
    assert_eq!(order_of(&candidates), vec![id(3), id(4), id(2), id(1)]);
    assert_eq!(candidates[1].throughput(), 10.0);

    // Equal on every rule: older first, then the id, whatever the input
    // order.
    let mut older = record(9, "backlog.hunt", "any", RemedyStatus::Proposed);
    older.created_at = at(-5);
    let twin_a = record(5, "backlog.hunt_a", "any", RemedyStatus::Proposed);
    let twin_b = record(6, "backlog.hunt_b", "any", RemedyStatus::Proposed);
    let forward = [candidate(&twin_b), candidate(&older), candidate(&twin_a)];
    let backward = [candidate(&twin_a), candidate(&older), candidate(&twin_b)];
    assert_eq!(order_of(&forward), vec![id(9), id(5), id(6)]);
    assert_eq!(order_of(&forward), order_of(&backward));
}

/// The unverified penalty (approved by agent-upgrades 2026-12-10): a
/// penalised action ranks after the unpenalised remedies of its own cost
/// class only. Against a free unpenalised remedy that adds less, it loses;
/// against a costing verified remedy that adds more, it still wins.
#[test]
fn test_an_unverified_action_ranks_last_within_its_cost_class_only() {
    let penalised = record(1, "inference.sign_in", "any", RemedyStatus::Proposed);
    let mut weaker = record(2, "backlog.plan", "any", RemedyStatus::Proposed);
    weaker.options = vec![option(1.0, 6000)];
    let penalised_candidate = RankCandidate {
        penalised: true,
        ..candidate(&penalised)
    };
    assert_eq!(
        order_of(&[penalised_candidate, candidate(&weaker)]),
        vec![id(2), id(1)],
        "the same class: the unpenalised one first"
    );
    // A costing rental the free compute remedies cover ranks after every
    // free remedy, the penalised one included.
    let mut rent = record(3, "compute.rent_managed", "any", RemedyStatus::Proposed);
    rent.options = vec![option(10.0, 60)];
    let mut reclaim = record(4, "compute.reclaim", "any", RemedyStatus::Proposed);
    reclaim.options = vec![option(10.0, 6000)];
    assert_eq!(
        order_of(&[
            RankCandidate {
                cost: CostClass::Costing,
                ..candidate(&rent)
            },
            penalised_candidate,
            RankCandidate {
                cost: CostClass::FreeWithDecision,
                ..candidate(&reclaim)
            },
        ]),
        vec![id(1), id(4), id(3)],
        "a free unverified remedy beats a costing verified one"
    );
}

/// "Never holds back a costing remedy the free ones do not cover" is judged
/// per pool and capacity kind (approved by agent-upgrades 2026-12-10). Free
/// compute that covers pool `any` does not cover a macOS rental, and a free
/// backlog remedy that covers `any`'s deficit does not cover an `any`
/// rental: both rentals, uncovered, rank ahead of an interview, a free
/// remedy of a worse class elsewhere.
#[test]
fn test_never_held_back_is_judged_per_pool_and_kind() {
    let interview = record(9, "operator.interview", "any", RemedyStatus::Proposed);
    let interview_candidate = RankCandidate {
        needs_operator_time: true,
        operator_binds: true,
        ..candidate(&interview)
    };
    // Per pool: free compute covers `any`, not `macos`.
    let mut reclaim_any = record(1, "compute.reclaim", "any", RemedyStatus::Proposed);
    reclaim_any.options = vec![option(10.0, 600)];
    let rent_mac = record(2, "compute.rent_managed", "macos", RemedyStatus::Proposed);
    assert_eq!(
        order_of(&[
            interview_candidate,
            RankCandidate {
                cost: CostClass::Costing,
                ..candidate(&rent_mac)
            },
            candidate(&reclaim_any),
        ]),
        vec![id(1), id(2), id(9)],
        "the macOS rental is not covered by `any`'s free compute"
    );
    // Per kind: free backlog work covers `any`'s deficit, not its compute.
    let mut plan_any = record(3, "backlog.plan", "any", RemedyStatus::Proposed);
    plan_any.options = vec![option(10.0, 600)];
    let rent_any = record(4, "compute.rent_spot", "any", RemedyStatus::Proposed);
    assert_eq!(
        order_of(&[
            interview_candidate,
            RankCandidate {
                cost: CostClass::Costing,
                ..candidate(&rent_any)
            },
            candidate(&plan_any),
        ]),
        vec![id(3), id(4), id(9)],
        "the compute rental is not covered by free backlog work"
    );
}

/// Release remedies are ranked in their own list, and at most one is
/// offered beside the top offer-count (approved by agent-upgrades
/// 2026-12-10): with four remedies and two releases, the top three
/// remedies and the better release are offered.
#[test]
fn test_release_remedies_have_their_own_single_offer() {
    let remedies: Vec<Remedy> = (1..=4)
        .map(|n| {
            let mut remedy = record(n, "backlog.plan", "any", RemedyStatus::Proposed);
            remedy.options = vec![option(f64::from(10 - n), 600)];
            remedy
        })
        .collect();
    let mut stop_short = record(5, "release.stop_rented", "any", RemedyStatus::Proposed);
    stop_short.options = vec![option(1.0, 60)];
    let mut stop_long = record(6, "release.cancel_plan", "any", RemedyStatus::Proposed);
    stop_long.options = vec![option(1.0, 6000)];
    let mut candidates: Vec<RankCandidate<'_>> = remedies.iter().map(candidate).collect();
    for release in [&stop_long, &stop_short] {
        candidates.push(RankCandidate {
            relieves_bottleneck: false,
            ..candidate(release)
        });
    }
    let ranking = rank(&candidates, 3).expect("rankable");
    assert_eq!(ranking.offered, vec![id(1), id(2), id(3), id(5)]);
    assert_eq!(
        ranking.order,
        vec![id(1), id(2), id(3), id(4), id(5), id(6)],
        "the remedies, then the releases"
    );
    assert!(ranking.events.contains(&(id(5), RemedyEvent::RankedIn)));
    assert!(!ranking.events.iter().any(|(event_id, _)| *event_id == id(6)));
}

#[test]
fn test_offer_count_offers_the_top_and_ranking_out_keeps_the_id() {
    let config = RemedyConfig::default();
    assert_eq!(config.offer_count, 3);
    let mut remedies: Vec<Remedy> = (1..=4)
        .map(|n| {
            let mut remedy = record(n, "backlog.plan", "any", RemedyStatus::Proposed);
            remedy.options = vec![option(f64::from(10 - n), 600)];
            remedy
        })
        .collect();

    let ranking = rank(
        &remedies.iter().map(candidate).collect::<Vec<_>>(),
        config.offer_count,
    )
    .expect("rankable");
    assert_eq!(ranking.offered, vec![id(1), id(2), id(3)]);
    assert_eq!(
        ranking.events,
        vec![
            (id(1), RemedyEvent::RankedIn),
            (id(2), RemedyEvent::RankedIn),
            (id(3), RemedyEvent::RankedIn),
        ]
    );
    for (event_id, event) in &ranking.events {
        let remedy = remedies
            .iter_mut()
            .find(|remedy| &remedy.id == event_id)
            .expect("ranked record");
        apply(remedy, event, at(1)).expect("allowed");
    }

    // A better remedy arrives: the third offer ranks out to proposed under
    // the same id, and the newcomer ranks in.
    let mut better = record(5, "backlog.plan", "any", RemedyStatus::Proposed);
    better.options = vec![option(10.0, 60)];
    remedies.push(better);
    let ranking = rank(
        &remedies.iter().map(candidate).collect::<Vec<_>>(),
        config.offer_count,
    )
    .expect("rankable");
    assert_eq!(ranking.offered, vec![id(5), id(1), id(2)]);
    assert_eq!(
        ranking.events,
        vec![
            (id(5), RemedyEvent::RankedIn),
            (id(3), RemedyEvent::RankedOut),
        ]
    );
    for (event_id, event) in &ranking.events {
        let remedy = remedies
            .iter_mut()
            .find(|remedy| &remedy.id == event_id)
            .expect("ranked record");
        apply(remedy, event, at(2)).expect("allowed");
    }
    let third = remedies.iter().find(|remedy| remedy.id == id(3)).expect("still there");
    assert_eq!(third.status, RemedyStatus::Proposed);

    // The newcomer's condition clears: the third ranks back in, same id.
    let newcomer = remedies.iter_mut().find(|remedy| remedy.id == id(5)).expect("newcomer");
    apply(newcomer, &RemedyEvent::ConditionCleared, at(3)).expect("allowed");
    let open: Vec<&Remedy> = remedies.iter().filter(|remedy| remedy.status.is_open()).collect();
    let ranking = rank(
        &open.iter().map(|remedy| candidate(remedy)).collect::<Vec<_>>(),
        config.offer_count,
    )
    .expect("rankable");
    assert_eq!(ranking.events, vec![(id(3), RemedyEvent::RankedIn)]);

    // Only proposed and offered records are ranked.
    let accepted = record(7, "backlog.plan", "any", RemedyStatus::Accepted);
    assert_eq!(
        rank(&[candidate(&accepted)], 3),
        Err(RankError::NotRankable {
            id: id(7),
            status: RemedyStatus::Accepted
        })
    );
}

// ---------------------------------------------------------------------------
// Near the practical limit
// ---------------------------------------------------------------------------

/// Conditions 1 to 3 hold: the operator binds `any`, the manager resolved
/// 45 of 50 answered items (0.9 ≥ 0.8), and the operator was active 30 h
/// over 7 days (≥ 25).
fn near_limit_operator() -> OperatorNumbers {
    OperatorNumbers {
        binds_any: true,
        answered_without_operator: 45,
        answered: 50,
        active_hours: 30.0,
        span: Duration::days(7),
    }
}

/// A remedy with no standing rule and the default 24-hour snooze.
fn standing(remedy: &Remedy) -> StandingRemedy<'_> {
    StandingRemedy {
        remedy,
        standing_rule: false,
        snooze: RemedyConfig::default().snooze,
    }
}

#[test]
fn test_near_limit_is_withheld_while_another_pool_has_a_remedy() {
    let config = RemedyConfig::default();
    let operator = near_limit_operator();
    let mac_rental = record(1, "compute.rent_managed", "macos", RemedyStatus::Offered);
    let delegate_done = record(2, "operator.delegate", "any", RemedyStatus::Done);
    let remedies = [standing(&mac_rental), standing(&delegate_done)];
    assert_eq!(
        near_limit(&operator, &remedies, &config, at(0)),
        NearLimit::RemediesLeft,
        "a compute remedy open in the macOS pool keeps the fleet at remedies-left"
    );
    // Control: without it the reasonable remedies are exhausted.
    assert_eq!(
        near_limit(&operator, &remedies[1..], &config, at(0)),
        NearLimit::NearPracticalLimit
    );
}

#[test]
fn test_condition_4_counts_remedies_as_written() {
    let config = RemedyConfig::default();
    let now = at(60);
    let exhausted = |remedies: &[StandingRemedy<'_>]| reasonable_remedies_exhausted(remedies, now);
    let one = |action: &str, status| record(1, action, "any", status);

    // Remedies of another kind: open ones count, in any pool and any open
    // status; backlog.unblock and release.* never count.
    for status in [
        RemedyStatus::Proposed,
        RemedyStatus::Offered,
        RemedyStatus::Accepted,
        RemedyStatus::InProgress,
        RemedyStatus::WaitingOnPerson,
        RemedyStatus::Done,
    ] {
        for action in [
            "inference.upgrade_plan",
            "compute.rent_managed",
            "backlog.hunt",
            "operator.away_work",
        ] {
            assert!(
                !exhausted(&[standing(&one(action, status))]),
                "{action} {status}"
            );
        }
        assert!(exhausted(&[standing(&one("backlog.unblock", status))]));
        assert!(exhausted(&[standing(&one("release.stop_rented", status))]));
    }
    for status in [
        RemedyStatus::Verified,
        RemedyStatus::Unverified,
        RemedyStatus::Inconclusive,
        RemedyStatus::Failed,
        RemedyStatus::Dismissed,
        RemedyStatus::Expired,
    ] {
        assert!(
            exhausted(&[standing(&one("compute.rent_managed", status))]),
            "{status}"
        );
    }

    // Steering reductions. Addressed: done, verified, unverified, or a
    // standing rule. Every other status is unaddressed (agent-upgrades
    // 2026-12-10), but a dismissal whose own snooze is over.
    for status in [
        RemedyStatus::Proposed,
        RemedyStatus::Offered,
        RemedyStatus::Accepted,
        RemedyStatus::InProgress,
        RemedyStatus::WaitingOnPerson,
        RemedyStatus::Failed,
        RemedyStatus::Expired,
        RemedyStatus::Inconclusive,
    ] {
        assert!(
            !exhausted(&[standing(&one("operator.interview", status))]),
            "operator.interview {status} is unaddressed"
        );
    }
    for status in [
        RemedyStatus::Done,
        RemedyStatus::Verified,
        RemedyStatus::Unverified,
    ] {
        assert!(exhausted(&[standing(&one("operator.interview", status))]));
    }
    let failed = one("operator.interview", RemedyStatus::Failed);
    assert!(exhausted(&[StandingRemedy {
        standing_rule: true,
        ..standing(&failed)
    }]));

    // A dismissal is unaddressed while the action's own snooze runs: a
    // 7-day snooze dismissed 2 days ago still counts, though the default
    // 24 hours is over.
    let mut dismissed = one("operator.interview", RemedyStatus::Dismissed);
    dismissed.updated_at = now - config.snooze + Duration::minutes(1);
    assert!(!exhausted(&[standing(&dismissed)]), "inside the snooze");
    dismissed.updated_at = now - config.snooze;
    assert!(exhausted(&[standing(&dismissed)]), "the snooze is over");
    dismissed.updated_at = now - Duration::days(2);
    assert!(!exhausted(&[StandingRemedy {
        snooze: Duration::days(7),
        ..standing(&dismissed)
    }]));

    // Only the latest record of an action and pool counts: a failed
    // interview superseded by a done one is addressed, and the reverse is
    // not.
    let mut old_failed = record(1, "operator.interview", "any", RemedyStatus::Failed);
    old_failed.updated_at = at(10);
    let mut new_done = record(2, "operator.interview", "any", RemedyStatus::Done);
    new_done.updated_at = at(20);
    assert!(exhausted(&[standing(&old_failed), standing(&new_done)]));
    new_done.updated_at = at(5);
    assert!(!exhausted(&[standing(&old_failed), standing(&new_done)]));
}

#[test]
fn test_near_limit_needs_conditions_1_to_3() {
    let config = RemedyConfig::default();
    let mac_rental = record(1, "compute.rent_managed", "macos", RemedyStatus::Offered);
    let open = [standing(&mac_rental)];
    let check = |operator: OperatorNumbers| {
        (
            near_limit(&operator, &[], &config, at(0)),
            near_limit(&operator, &open, &config, at(0)),
        )
    };
    let normal = (NearLimit::Normal, NearLimit::Normal);
    let base = near_limit_operator();
    assert_eq!(
        check(base),
        (NearLimit::NearPracticalLimit, NearLimit::RemediesLeft)
    );
    assert_eq!(
        check(OperatorNumbers {
            binds_any: false,
            ..base
        }),
        normal
    );
    // Too few answered items, or too few resolved without the operator.
    assert_eq!(
        check(OperatorNumbers {
            answered_without_operator: 19,
            answered: 19,
            ..base
        }),
        normal
    );
    assert_eq!(
        check(OperatorNumbers {
            answered_without_operator: 39,
            ..base
        }),
        normal
    );
    assert_eq!(
        check(OperatorNumbers {
            answered_without_operator: 40,
            ..base
        })
        .0,
        NearLimit::NearPracticalLimit,
        "exactly 0.8"
    );
    // The full load scales with the span: 25 h per 7 days is 50 h per 14.
    assert_eq!(
        check(OperatorNumbers {
            active_hours: 24.9,
            ..base
        }),
        normal
    );
    assert_eq!(
        check(OperatorNumbers {
            active_hours: 49.0,
            span: Duration::days(14),
            ..base
        }),
        normal
    );
    assert_eq!(
        check(OperatorNumbers {
            active_hours: 50.0,
            span: Duration::days(14),
            ..base
        })
        .0,
        NearLimit::NearPracticalLimit
    );
}

#[test]
fn test_remedy_config_defaults_and_validation() {
    let config = RemedyConfig::default();
    assert_eq!(config.verify_window, Duration::hours(2));
    assert_eq!(config.verify_window_campaign, Duration::hours(24));
    assert_eq!(config.verify_window_operator, Duration::days(7));
    assert_eq!(config.offer_count, 3);
    assert_eq!(config.snooze, Duration::hours(24));
    config.validate().expect("defaults are valid");
    assert!(
        RemedyConfig {
            snooze: Duration::zero(),
            ..RemedyConfig::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        RemedyConfig {
            near_limit_autonomy: 1.5,
            ..RemedyConfig::default()
        }
        .validate()
        .is_err()
    );
}

// ---------------------------------------------------------------------------
// Gaps the verifier's mutation round found (evidence/verify-m4b-report.md)
// ---------------------------------------------------------------------------

/// V1: the growth counts only inside the verify window, which starts at
/// `done`. A peak between acceptance and `done` that is gone by `done` does
/// not verify the remedy.
#[test]
fn test_a_move_before_done_does_not_verify() {
    let config = RemedyConfig::default();
    let kind = TestKind::generic("compute.rent_managed");
    let facts = TestFacts {
        artifact: true,
        evidence_can_judge: true,
        condition_cleared: false,
    };
    let done_at = at(60);
    let remedy = run_to_done(&kind, 1, &facts, done_at);
    let sample = |minute: i64, supply: f64| SupplySample {
        at: at(minute),
        supply,
    };
    let supply = SupplyEvidence {
        samples: vec![
            sample(0, 10.0),
            sample(30, 14.0),
            sample(50, 10.0),
            sample(90, 10.0),
        ],
    };
    let ends = done_at + config.verify_window;
    let (outcome, _) = verify(&kind, &remedy, &facts, &supply, &config, ends).expect("done record");
    assert_eq!(outcome, VerificationOutcome::Unverified);
}

/// V5: the threshold is half the *chosen* option's effect. Option 1 adds 8,
/// so a growth of 3 is not enough; against option 0 (4) it is.
#[test]
fn test_verification_uses_the_chosen_option() {
    let config = RemedyConfig::default();
    let kind = TestKind::generic("compute.rent_managed");
    let facts = TestFacts {
        artifact: true,
        evidence_can_judge: true,
        condition_cleared: false,
    };
    let done_at = at(10);
    let larger = run_option_to_done(&kind, 1, &facts, done_at, 1);
    assert_eq!(larger.chosen_option().map(|o| o.effect_sessions), Some(8.0));
    let supply = supply_moved(done_at);
    let ends = done_at + config.verify_window;
    let judge = |remedy: &Remedy, now| {
        verify(&kind, remedy, &facts, &supply, &config, now).expect("done record").0
    };
    assert_eq!(judge(&larger, at(100)), VerificationOutcome::Pending);
    assert_eq!(judge(&larger, ends), VerificationOutcome::Unverified);
    let smaller = run_option_to_done(&kind, 2, &facts, done_at, 0);
    assert_eq!(judge(&smaller, at(100)), VerificationOutcome::Verified);
}

/// V6: an accepted option that grows nothing has no growth to measure; it
/// needs its action's own verification.
#[test]
fn test_an_option_that_grows_nothing_cannot_be_verified_by_supply() {
    let config = RemedyConfig::default();
    let kind = TestKind::generic("release.stop_rented");
    let facts = TestFacts {
        artifact: true,
        evidence_can_judge: true,
        condition_cleared: false,
    };
    let done_at = at(10);
    let mut remedy = run_to_done(&kind, 1, &facts, done_at);
    remedy.options[0].effect_sessions = 0.0;
    assert_eq!(
        verify(
            &kind,
            &remedy,
            &facts,
            &supply_moved(done_at),
            &config,
            at(100)
        ),
        Err(VerifyError::NoGrowthToMeasure(remedy.id.clone()))
    );
}

/// V8: a campaign's verify window is 24 hours.
#[test]
fn test_a_campaign_verifies_over_24_hours() {
    let config = RemedyConfig::default();
    let kind = CampaignKind(TestKind::generic("backlog.hunt"));
    let facts = TestFacts {
        artifact: true,
        evidence_can_judge: true,
        condition_cleared: false,
    };
    let done_at = at(10);
    let remedy = run_option_to_done(&kind, 1, &facts, done_at, 0);
    let (_, window) = verify(
        &kind,
        &remedy,
        &facts,
        &supply_moved(done_at),
        &config,
        at(100),
    )
    .expect("done record");
    assert_eq!(window.ends_at, done_at + Duration::hours(24));
}

/// V10: a catalogue default above the action's highest level does not leak
/// through; the highest is used.
#[test]
fn test_a_default_above_the_highest_resolves_to_the_highest() {
    let kind = TestKind {
        highest: RemedyAutonomy::Prepare,
        default: RemedyAutonomy::Execute,
        ..TestKind::generic("inference.upgrade_plan")
    };
    assert_eq!(resolve_autonomy(&kind, None), Ok(RemedyAutonomy::Prepare));
}

/// V11 and V12: an own verification's `verified` and `unverified` ends
/// reach the outcome as they are (Away-Hours.md § Lifecycle).
#[test]
fn test_an_own_verification_can_end_verified_or_unverified() {
    let config = RemedyConfig::default();
    let kind = TestKind::with_own_verification("operator.away_work");
    let done_at = at(10);
    let ends = done_at + config.verify_window_operator;
    let judge = |facts: &TestFacts, now| {
        let remedy = run_to_done(&kind, 1, facts, done_at);
        verify(&kind, &remedy, facts, &supply_moved(done_at), &config, now)
            .expect("done record")
            .0
    };
    let cleared = TestFacts {
        artifact: true,
        evidence_can_judge: true,
        condition_cleared: true,
    };
    assert_eq!(judge(&cleared, at(100)), VerificationOutcome::Verified);
    let still_holds = TestFacts {
        condition_cleared: false,
        ..cleared
    };
    assert_eq!(judge(&still_holds, ends), VerificationOutcome::Unverified);
}

/// V17: a standing rule holds back the action whatever the previous record's
/// end, not only after a dismissal.
#[test]
fn test_a_standing_rule_holds_after_any_end() {
    for status in [
        RemedyStatus::Verified,
        RemedyStatus::Unverified,
        RemedyStatus::Failed,
        RemedyStatus::Inconclusive,
    ] {
        let ended = record(1, "compute.rent_managed", "any", status);
        assert_eq!(
            reoffer_after(&ended, Duration::hours(2), Duration::hours(24), true),
            Reoffer::Never,
            "{status}"
        );
    }
}

/// N6 and N9: condition 2 holds at exactly 20 answered items; a zero span
/// measures nothing and the state is `normal`.
#[test]
fn test_near_limit_at_20_answered_and_with_a_zero_span() {
    let config = RemedyConfig::default();
    let at_twenty = OperatorNumbers {
        answered_without_operator: 16,
        answered: 20,
        ..near_limit_operator()
    };
    assert_eq!(
        near_limit(&at_twenty, &[], &config, at(0)),
        NearLimit::NearPracticalLimit
    );
    let zero_span = OperatorNumbers {
        span: Duration::zero(),
        ..near_limit_operator()
    };
    assert_eq!(
        near_limit(&zero_span, &[], &config, at(0)),
        NearLimit::Normal
    );
}

/// C1: a negative or non-finite number of healthy active hours is refused.
#[test]
fn test_remedy_config_refuses_bad_healthy_hours() {
    for hours in [-1.0, f64::NAN] {
        assert!(
            RemedyConfig {
                healthy_active_hours: hours,
                ..RemedyConfig::default()
            }
            .validate()
            .is_err(),
            "{hours}"
        );
    }
}

/// K3: `Remedy::validate` refuses an option whose effect is not a finite
/// number, infinities included (`InvalidRemedy::Effect`): an in-process
/// kind's options are validated by `propose`, and JSON cannot carry them.
#[test]
fn test_validate_refuses_an_infinite_effect() {
    for effect in [f64::INFINITY, f64::NEG_INFINITY] {
        let mut remedy = record(1, "compute.rent_managed", "any", RemedyStatus::Proposed);
        remedy.options[0].effect_sessions = effect;
        assert!(
            matches!(
                remedy.validate(),
                Err(InvalidRemedy::Effect { index: 0, .. })
            ),
            "{effect}"
        );
    }
}

/// R5 (agent-upgrades 2026-12-10): rule 3 gains nothing in a pool with no
/// deficit, so such remedies rank by rules 1, 2 and 4 alone: the quicker
/// first, though the other would add more.
#[test]
fn test_with_no_deficit_throughput_gains_nothing() {
    let mut big_slow = record(1, "backlog.plan", "any", RemedyStatus::Proposed);
    big_slow.options = vec![option(9.0, 6000)];
    let mut small_quick = record(2, "backlog.hunt", "any", RemedyStatus::Proposed);
    small_quick.options = vec![option(1.0, 60)];
    let candidates = [
        RankCandidate {
            pool_deficit: None,
            ..candidate(&big_slow)
        },
        RankCandidate {
            pool_deficit: None,
            ..candidate(&small_quick)
        },
    ];
    assert_eq!(candidates[0].throughput(), 0.0);
    assert_eq!(order_of(&candidates), vec![id(2), id(1)]);
}

/// R7 (agent-upgrades 2026-12-10): rules 3 and 4 judge one option, the one
/// with the greatest throughput gained, ties going to the quicker. A remedy
/// whose big option is slow and whose quick option is small is judged by the
/// big, slow one, and ranks after a remedy as big and quicker.
#[test]
fn test_rules_3_and_4_judge_one_option() {
    let mut mixed = record(1, "compute.rent_managed", "any", RemedyStatus::Proposed);
    mixed.options = vec![option(2.0, 60), option(10.0, 6000)];
    let mut steady = record(2, "compute.rent_spot", "any", RemedyStatus::Proposed);
    steady.options = vec![option(10.0, 600)];
    assert_eq!(
        order_of(&[candidate(&mixed), candidate(&steady)]),
        vec![id(2), id(1)],
        "the mixed remedy is judged by its 10-session option, taking 6000 s"
    );
    // Equal gains: the quicker option is the judged one.
    let mut tied = record(3, "compute.rent_large", "any", RemedyStatus::Proposed);
    tied.options = vec![option(12.0, 6000), option(10.0, 300)];
    assert_eq!(
        order_of(&[candidate(&steady), candidate(&tied)]),
        vec![id(3), id(2)],
        "both options gain the deficit's 10; the 300 s one is judged"
    );
}

/// F9: the verify window starts when the record became `done`, its
/// `updated_at`; the caller cannot move it.
#[test]
fn test_the_verify_window_starts_at_done() {
    let config = RemedyConfig::default();
    let kind = TestKind::generic("compute.rent_managed");
    let facts = TestFacts {
        artifact: true,
        evidence_can_judge: true,
        condition_cleared: false,
    };
    let done_at = at(45);
    let remedy = run_to_done(&kind, 1, &facts, done_at);
    assert_eq!(remedy.updated_at, done_at);
    let (_, window) = verify(
        &kind,
        &remedy,
        &facts,
        &supply_moved(done_at),
        &config,
        at(50),
    )
    .expect("done record");
    assert_eq!(window.starts_at, done_at);
    assert_eq!(window.ends_at, done_at + config.verify_window);
}

/// An own verification that says `unverified` before its window ends is
/// read as not judged yet: the lifecycle would refuse the step until then.
#[test]
fn test_an_early_own_unverified_is_pending() {
    let config = RemedyConfig::default();
    let kind = EarlyUnverifiedKind(TestKind::generic("operator.delegate"));
    let facts = TestFacts {
        artifact: true,
        evidence_can_judge: true,
        condition_cleared: false,
    };
    let done_at = at(10);
    let remedy = run_option_to_done(&kind, 1, &facts, done_at, 0);
    let ends = done_at + config.verify_window_operator;
    let judge = |now| {
        verify(&kind, &remedy, &facts, &supply_moved(done_at), &config, now)
            .expect("done record")
            .0
    };
    assert_eq!(judge(at(100)), VerificationOutcome::Pending);
    assert_eq!(judge(ends), VerificationOutcome::Unverified);
}

/// [`TestKind`] whose own verification always says `unverified`, also
/// before its window ends: a catalogue that judges too early.
struct EarlyUnverifiedKind(TestKind);

impl RemedyKind for EarlyUnverifiedKind {
    type Facts = TestFacts;

    fn action(&self) -> &str {
        self.0.action()
    }

    fn summary(&self, facts: &TestFacts) -> String {
        self.0.summary(facts)
    }

    fn options(&self, facts: &TestFacts) -> Vec<RemedyOption> {
        self.0.options(facts)
    }

    fn artifact_exists(&self, remedy: &Remedy, facts: &TestFacts) -> bool {
        self.0.artifact_exists(remedy, facts)
    }

    fn highest_autonomy(&self) -> RemedyAutonomy {
        self.0.highest_autonomy()
    }

    fn own_verification(
        &self,
        _remedy: &Remedy,
        _facts: &TestFacts,
        _window: VerifyWindow,
        _now: DateTime<Utc>,
    ) -> Option<OwnVerdict> {
        Some(OwnVerdict::Unverified)
    }
}
