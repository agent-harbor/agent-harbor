// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet Connect M3's presence-semantics verification entry.
//!
//! Executor-Enrollment.md §6.7.1 ("Auto-enrolled desktops are expected to
//! disappear") and §2.4.4 ("Presence semantics") together say two things that
//! pull in opposite directions, and this file pins both:
//!
//! 1. **The alerting differs.** An `auto` executor's whole
//!    `Degraded → Lost → Reaped` walk is "the normal consequence of a closed
//!    laptop lid or a daemon idle-shutdown, and the server MUST NOT raise the
//!    operator alert it raises for an `operator`-enrolled host vanishing".
//! 2. **Nothing else differs.** "The transitions still happen — new placements
//!    stop immediately, running sessions are handled per their `RestartPolicy`."
//!
//! A change that silenced the alert by *not transitioning* the laptop would
//! satisfy (1) and break (2); a change that treated provenance as irrelevant
//! would satisfy (2) and break (1). Every assertion below is therefore made for
//! both provenances, on the same registry, driven by the same ticks.
//!
//! The clock is supplied rather than slept on: `tick_all` takes the `now` it
//! should evaluate against, so the walk runs in microseconds and the thresholds
//! being crossed are the ones `PresenceConfig` names, not whatever the host's
//! scheduler happened to deliver.

use std::time::{Duration, Instant};

use ah_local_db::placement::PlacementCandidate;
use ah_rest_server::executor_presence::{
    EnrollmentProvenance, ExecutorPresence, ExecutorPresenceRegistry, PresenceConfig,
    PresenceScope, TransitionOutcome, accepts_new_placements, raises_operator_alert,
};
use ah_rest_server::placement::drop_executors_not_accepting_placements;

/// The laptop: enrolled by its owner's daemon because they signed in (§2.4).
const AUTO_EXECUTOR: &str = "laptop-auto";
/// The build machine: enrolled by a human who asserted it belongs to the fleet
/// (§2.3).
const OPERATOR_EXECUTOR: &str = "build-host-operator";
/// A host whose issuance row could not be read. Provenance unknown, and §2.4.4
/// hangs an alerting decision off provenance — so it must alert.
const UNKNOWN_EXECUTOR: &str = "opaque-host-unknown";

fn candidate(executor_id: &str) -> PlacementCandidate {
    PlacementCandidate {
        executor_id: executor_id.to_string(),
        score: 1.0,
    }
}

fn outcome_for<'a>(outcomes: &'a [TransitionOutcome], executor_id: &str) -> &'a TransitionOutcome {
    outcomes
        .iter()
        .find(|outcome| outcome.executor_id == executor_id)
        .unwrap_or_else(|| {
            panic!(
                "{executor_id} must have transitioned on this tick; outcomes={:?}",
                outcomes.iter().map(|o| (&o.executor_id, o.to)).collect::<Vec<_>>()
            )
        })
}

/// Fleet Connect M3 verification entry.
///
/// An `auto` executor reaching `Lost` emits no operator alert while an
/// `operator` executor reaching `Lost` does; both stop receiving placements at
/// `Degraded`.
#[tokio::test(flavor = "multi_thread")]
async fn test_auto_executor_loss_does_not_raise_operator_alert() {
    let cfg = PresenceConfig::tight_for_tests();
    let degraded_after = cfg.degraded_after;
    let lost_after = cfg.lost_after;
    let registry = ExecutorPresenceRegistry::new(cfg);

    let t0 = Instant::now();
    registry
        .register_with_source(AUTO_EXECUTOR, AUTO_EXECUTOR, EnrollmentProvenance::Auto, t0)
        .await;
    registry
        .register_with_source(
            OPERATOR_EXECUTOR,
            OPERATOR_EXECUTOR,
            EnrollmentProvenance::Operator,
            t0,
        )
        .await;
    registry
        .register_with_source(
            UNKNOWN_EXECUTOR,
            UNKNOWN_EXECUTOR,
            EnrollmentProvenance::Unknown,
            t0,
        )
        .await;

    // --- Premise: all three are Available and eligible for work --------------
    //
    // Without this the "stop receiving placements" assertion below would be
    // satisfied by a registry that never accepted placements at all.
    for executor in [AUTO_EXECUTOR, OPERATOR_EXECUTOR, UNKNOWN_EXECUTOR] {
        assert_eq!(
            registry.accepts_new_placements(executor).await,
            Some(true),
            "{executor} must start out eligible for new placements"
        );
    }
    let all = vec![
        candidate(AUTO_EXECUTOR),
        candidate(OPERATOR_EXECUTOR),
        candidate(UNKNOWN_EXECUTOR),
    ];
    let eligible = drop_executors_not_accepting_placements(
        all.clone(),
        Some(&registry),
        &PresenceScope::Unscoped,
    )
    .await;
    assert_eq!(
        eligible.len(),
        3,
        "the placement gate must pass every Available executor through; kept={:?}",
        eligible.iter().map(|c| &c.executor_id).collect::<Vec<_>>()
    );

    // --- Degraded: placement stops for everyone, nobody is alerted yet -------
    let degraded_at = t0 + degraded_after + Duration::from_millis(20);
    let outcomes = registry.tick_all(degraded_at).await;
    for executor in [AUTO_EXECUTOR, OPERATOR_EXECUTOR, UNKNOWN_EXECUTOR] {
        let outcome = outcome_for(&outcomes, executor);
        assert_eq!(
            outcome.to,
            ExecutorPresence::Degraded,
            "{executor} must reach Degraded on the same tick, regardless of source"
        );
        assert!(
            !outcome.operator_alert,
            "`Degraded` is not the operator alert — §6.7.1 raises it on a host being \
             LOST, and alerting on every 15-second network blip would make the signal \
             useless ({executor})"
        );
        assert_eq!(
            registry.accepts_new_placements(executor).await,
            Some(false),
            "§6.7.1: `Degraded` is 'no new placements', and it says nothing about how \
             the executor was enrolled ({executor})"
        );
    }
    let eligible = drop_executors_not_accepting_placements(
        all.clone(),
        Some(&registry),
        &PresenceScope::Unscoped,
    )
    .await;
    assert!(
        eligible.is_empty(),
        "the placement gate must withhold work from every Degraded executor, auto or \
         operator; kept={:?}",
        eligible.iter().map(|c| &c.executor_id).collect::<Vec<_>>()
    );

    // --- Lost: the transitions are identical, the telling is not ------------
    let lost_at = t0 + lost_after + Duration::from_millis(20);
    let outcomes = registry.tick_all(lost_at).await;

    let auto = outcome_for(&outcomes, AUTO_EXECUTOR);
    assert_eq!(
        auto.to,
        ExecutorPresence::Lost,
        "an auto executor still walks the state machine — silence is not the same as \
         staying Available"
    );
    assert_eq!(auto.source, EnrollmentProvenance::Auto);
    assert!(
        !auto.operator_alert,
        "§6.7.1: a closed laptop lid MUST NOT raise the operator alert an \
         `operator`-enrolled host vanishing raises"
    );

    let operator = outcome_for(&outcomes, OPERATOR_EXECUTOR);
    assert_eq!(operator.to, ExecutorPresence::Lost);
    assert_eq!(operator.source, EnrollmentProvenance::Operator);
    assert!(
        operator.operator_alert,
        "an operator-enrolled host vanishing IS the incident the alert exists for; \
         without this half, 'the alerting differs' would be satisfied by never alerting"
    );

    let unknown = outcome_for(&outcomes, UNKNOWN_EXECUTOR);
    assert_eq!(unknown.to, ExecutorPresence::Lost);
    assert!(
        unknown.operator_alert,
        "unreadable provenance must fail TOWARD alerting: a spurious page about a \
         laptop costs less than a real fleet host going dark unnoticed"
    );

    // …and being Lost keeps them all out of placement, which is what makes the
    // suppressed alert a reporting decision rather than a scheduling one.
    let eligible =
        drop_executors_not_accepting_placements(all, Some(&registry), &PresenceScope::Unscoped)
            .await;
    assert!(
        eligible.is_empty(),
        "a Lost executor must receive no placements whatever its provenance; kept={:?}",
        eligible.iter().map(|c| &c.executor_id).collect::<Vec<_>>()
    );
}

/// The alert decision as a pure function, across every (source, state) pair.
///
/// The registry test above exercises the two states an executor actually
/// reaches during one outage. This pins the whole matrix, including `Reaped`,
/// which the registry only reaches through an epilogue that revokes SVIDs and
/// applies `RestartPolicy` — side effects that have nothing to do with the
/// question being asked here.
#[test]
fn operator_alert_matrix_covers_every_source_and_state() {
    use EnrollmentProvenance::{Auto, Operator, Unknown};
    use ExecutorPresence::{Available, Degraded, Lost, Reaped};

    for source in [Auto, Operator, Unknown] {
        for state in [Available, Degraded] {
            assert!(
                !raises_operator_alert(source, state),
                "{source:?} reaching {state:?} is not an incident for anyone"
            );
        }
    }
    for state in [Lost, Reaped] {
        assert!(
            !raises_operator_alert(Auto, state),
            "an auto executor reaching {state:?} is a closed laptop lid (§6.7.1)"
        );
        assert!(
            raises_operator_alert(Operator, state),
            "an operator executor reaching {state:?} is a fleet incident"
        );
        assert!(
            raises_operator_alert(Unknown, state),
            "unknown provenance alerts: the evidence for 'this is a laptop' is missing"
        );
    }

    // Placement is deliberately NOT a function of provenance — see
    // `accepts_new_placements`, which takes a presence and nothing else. This
    // asserts the observable consequence of that signature.
    assert!(accepts_new_placements(Available));
    for state in [Degraded, Lost, Reaped] {
        assert!(
            !accepts_new_placements(state),
            "§6.7.1 stops new placements at Degraded and never resumes them before a \
             heartbeat restores Available ({state:?})"
        );
    }
}

/// An executor the registry has never heard of is "no opinion", not "refused".
///
/// Most deployments place work on executors that never complete a fleet QUIC
/// `Hello` against this process, so their registry is empty. Reading "absent" as
/// "degraded" there would refuse every placement in the name of a liveness
/// signal nobody is producing — a behaviour change charged to a feature that
/// deployment does not use.
#[tokio::test(flavor = "multi_thread")]
async fn placement_gate_keeps_executors_the_presence_registry_does_not_track() {
    let registry = ExecutorPresenceRegistry::new(PresenceConfig::tight_for_tests());
    let candidates = vec![candidate("never-said-hello")];

    let kept = drop_executors_not_accepting_placements(
        candidates.clone(),
        Some(&registry),
        &PresenceScope::Unscoped,
    )
    .await;
    assert_eq!(
        kept.len(),
        1,
        "an executor with no presence row must be kept"
    );

    // …and with no registry at all the gate is a pass-through.
    let kept =
        drop_executors_not_accepting_placements(candidates, None, &PresenceScope::Unscoped).await;
    assert_eq!(kept.len(), 1, "no registry means no opinion");
}

/// Hosted-Tenant-Isolation M6 (Batch 11c): presence gates placement per
/// organization. An attested executor id is the cloud instance id, which is not
/// unique across organizations, so two organizations' executors can be present
/// under one id on one gateway. Org A's degraded executor withholds org A's
/// placements only; org B's available executor under the same id keeps taking
/// org B's. When presence was keyed by the executor id alone, the second
/// registration replaced the first and one organization's health decided the
/// other's placements.
#[tokio::test(flavor = "multi_thread")]
async fn placement_gate_reads_the_placing_orgs_executor_under_a_shared_id() {
    let cfg = PresenceConfig::tight_for_tests();
    let registry = ExecutorPresenceRegistry::new(cfg);
    let start = Instant::now();
    for org in ["org-a", "org-b"] {
        registry
            .register_in_org(
                "i-0shared",
                org,
                "i-0shared",
                EnrollmentProvenance::Operator,
                start,
            )
            .await;
    }
    // Only org B's executor keeps heartbeating.
    let later = start + cfg.degraded_after + Duration::from_millis(10);
    registry
        .record_heartbeat_for(
            &ah_local_db::OwnedExecutor::in_org("i-0shared", "org-b"),
            later,
        )
        .await;
    registry.tick_all(later).await;

    let placed = |org: &'static str| {
        let registry = &registry;
        async move {
            drop_executors_not_accepting_placements(
                vec![candidate("i-0shared")],
                Some(registry),
                &PresenceScope::org(org),
            )
            .await
            .into_iter()
            .map(|candidate| candidate.executor_id)
            .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        placed("org-a").await,
        Vec::<String>::new(),
        "org A's degraded executor receives no new placement"
    );
    assert_eq!(
        placed("org-b").await,
        vec!["i-0shared".to_string()],
        "org A's degraded executor does not withhold org B's placement on its own executor"
    );
    assert_eq!(
        placed("org-c").await,
        vec!["i-0shared".to_string()],
        "an organization with no presence row of its own gets no opinion, not another org's"
    );
}
