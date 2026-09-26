// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Notification Channel M1 — the per-session event queue.
//!
//! Validates specs/Agent-Notification-Channel.md § "The primitive: a
//! session-scoped queue" and § "Delivery policy — what is admitted".
//!
//! @tag notifications
//! @tag integration
//! @spec specs/Agent-Notification-Channel.md

#[path = "support/agent_queue_harness.rs"]
mod support;

use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, EventSeverity, NO_EVENT_SEEN, NewEvent, QueueError, Trust,
};
use support::{QueueHarness, TestLog, event, kind};

const ORG: &str = "org-1";
const SESSION: &str = "ses_01JD8Z";
const FINISHED: &str = "session.finished";
const SLOW: &str = "session.slow";

/// An allowlist admitting the two kinds M3's producers will publish.
fn class_two_allowlist() -> AdmissionAllowlist {
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(kind(FINISHED), AdmissionClass::SpawnedSessionProgress);
    allowlist.register(kind(SLOW), AdmissionClass::SpawnedSessionProgress);
    allowlist
}

/// Appending N events yields strictly increasing ids; reading from id K
/// returns exactly the events after K, with no duplicates and no gaps,
/// including when the reader attaches after all N were appended.
///
/// @tag notifications
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_queue_ids_are_monotonic_and_resume_from_id_is_exact() {
    let mut log = TestLog::new("agent-queue-monotonic-ids");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;

    const N: usize = 7;
    let mut assigned = Vec::new();
    for index in 0..N {
        let stored = harness
            .queue
            .append(ORG, SESSION, event(FINISHED, &format!("event-{index}")))
            .await
            .expect("append");
        assigned.push(stored.id);
    }
    log.record(format!("assigned ids: {assigned:?}"));

    assert_eq!(assigned.len(), N);
    assert!(
        assigned.windows(2).all(|pair| pair[1] > pair[0]),
        "ids must be strictly increasing: {assigned:?}"
    );
    assert_eq!(
        assigned.first().copied(),
        Some(1),
        "the first id must be 1, because 0 is the `nothing seen yet` sentinel",
    );
    assert!(
        !assigned.contains(&NO_EVENT_SEEN),
        "no event may be assigned the sentinel id",
    );
    assert_eq!(
        harness.queue.latest_id(ORG, SESSION).await.expect("latest id"),
        *assigned.last().expect("at least one id"),
    );

    // A reader that attaches only now — its own pool, opened after every
    // append committed — sees all N. This is the property that makes
    // `--since` replay possible at all.
    let late_reader = harness.attach_new_reader(class_two_allowlist()).await;
    let all = late_reader.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read all");
    assert_eq!(
        all.iter().map(|stored| stored.id).collect::<Vec<_>>(),
        assigned,
        "a late reader must observe every event, in append order",
    );
    assert_eq!(
        all.iter().map(|stored| stored.summary.as_str()).collect::<Vec<_>>(),
        (0..N).map(|index| format!("event-{index}")).collect::<Vec<_>>(),
    );

    // Resume from every id the reader could have stopped at, including the
    // sentinel and the tail.
    for (position, &resume_from) in assigned.iter().enumerate() {
        let tail = late_reader.read_from(ORG, SESSION, resume_from).await.expect("resume");
        let expected: Vec<u64> = assigned[position + 1..].to_vec();
        assert_eq!(
            tail.iter().map(|stored| stored.id).collect::<Vec<_>>(),
            expected,
            "resume from {resume_from} must return exactly the events after it",
        );
        let mut seen = std::collections::BTreeSet::new();
        for stored in &tail {
            assert!(
                seen.insert(stored.id),
                "duplicate id {} in resume",
                stored.id
            );
        }
    }
    assert!(
        late_reader
            .read_from(ORG, SESSION, *assigned.last().expect("tail"))
            .await
            .expect("resume from the tail")
            .is_empty(),
        "resuming from the last id must return nothing",
    );
    log.record("monotonic ids and exact resume verified");
}

/// A kind that is not in the allowlist is refused admission, and the
/// refusal names the kind; registering it in one of the three classes
/// admits it. Proves default-deny rather than default-allow.
///
/// @tag notifications
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_unregistered_kind_is_refused_by_default() {
    let mut log = TestLog::new("agent-queue-default-deny");

    // Ground state: nothing registered, so nothing is admitted — not even
    // the kinds the spec itself enumerates.
    let denied = QueueHarness::default_deny().await;
    let error = denied
        .queue
        .append(ORG, SESSION, event(FINISHED, "reviewer session exited 1"))
        .await
        .expect_err("a default-deny channel must refuse an unregistered kind");
    log.record(format!("refusal: {error}"));
    assert!(
        matches!(error, QueueError::Admission(_)),
        "expected an admission refusal, got {error:?}",
    );
    assert!(
        error.to_string().contains(FINISHED),
        "the refusal must name the kind: {error}",
    );
    assert!(
        denied
            .queue
            .read_from(ORG, SESSION, NO_EVENT_SEEN)
            .await
            .expect("read")
            .is_empty(),
        "a refused event must not be stored; otherwise a later reader \
         would observe what the policy refused",
    );

    // The same kind, registered, is admitted — and the class it is
    // registered in does not change that, so all three of the spec's
    // classes are usable and no fourth group exists to register into.
    for class in AdmissionClass::ALL {
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(kind(FINISHED), class);
        let admitted = QueueHarness::with_allowlist(allowlist).await;
        let stored = admitted
            .queue
            .append(ORG, SESSION, event(FINISHED, "reviewer session exited 1"))
            .await
            .unwrap_or_else(|error| panic!("{class} must admit a registered kind: {error}"));
        assert_eq!(stored.id, 1);
        assert_eq!(
            admitted.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read").len(),
            1,
        );
        log.record(format!("{class} admitted {FINISHED}"));
    }

    // Registering one kind does not admit its neighbours.
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(kind(FINISHED), AdmissionClass::SpawnedSessionProgress);
    let partial = QueueHarness::with_allowlist(allowlist).await;
    let error = partial
        .queue
        .append(ORG, SESSION, event(SLOW, "still running"))
        .await
        .expect_err("registering one kind must not admit another");
    assert!(error.to_string().contains(SLOW), "{error}");
}

/// Appending the same kind twice for one correlation_id leaves a single
/// entry whose payload is the later one; a different correlation_id adds a
/// second entry.
///
/// @tag notifications
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_coalescing_keeps_one_entry_per_correlation() {
    let mut log = TestLog::new("agent-queue-coalescing");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;

    let first = harness
        .queue
        .append(
            ORG,
            SESSION,
            event(SLOW, "running 10m").with_correlation_id("ses_01JD8Z/slow"),
        )
        .await
        .expect("first append");
    let second = harness
        .queue
        .append(
            ORG,
            SESSION,
            event(SLOW, "running 20m").with_correlation_id("ses_01JD8Z/slow"),
        )
        .await
        .expect("second append");

    let entries = harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
    log.record(format!("after two correlated appends: {entries:?}"));
    assert_eq!(
        entries.len(),
        1,
        "a persisting condition must cost one entry, not one per pass: {entries:?}",
    );
    assert_eq!(
        entries[0].summary, "running 20m",
        "the surviving entry must carry the later payload",
    );
    assert_eq!(entries[0].id, second.id);

    // The update moved the entry to the tail, so a reader that had already
    // consumed the first id still observes it. Keeping the original id
    // would hide every subsequent update from exactly the reader that is
    // up to date — which is the level-triggered failure mode, one layer
    // down.
    let resumed = harness.queue.read_from(ORG, SESSION, first.id).await.expect("resume");
    assert_eq!(
        resumed.len(),
        1,
        "a reader past the first id must still be shown the update: {resumed:?}",
    );
    assert_eq!(resumed[0].summary, "running 20m");

    // A different correlation is a different condition.
    harness
        .queue
        .append(
            ORG,
            SESSION,
            event(SLOW, "sibling running 5m").with_correlation_id("ses_OTHER/slow"),
        )
        .await
        .expect("second correlation");
    let entries = harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(
        entries.iter().map(|stored| stored.summary.as_str()).collect::<Vec<_>>(),
        vec!["running 20m", "sibling running 5m"],
    );

    // And an uncorrelated append is never coalesced, however identical.
    for _ in 0..2 {
        harness
            .queue
            .append(ORG, SESSION, event(SLOW, "running 20m"))
            .await
            .expect("append");
    }
    assert_eq!(
        harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read").len(),
        4,
        "coalescing must key on correlation_id, not on the payload",
    );
}

/// A retracted entry is still returned to a reader that had not seen it,
/// marked retracted, so the reader can skip acting on it rather than
/// discovering the condition is gone by acting.
///
/// @tag notifications
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_retracted_entry_is_reported_as_retracted() {
    let mut log = TestLog::new("agent-queue-retraction");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;

    let slow = harness
        .queue
        .append(
            ORG,
            SESSION,
            event(SLOW, "running 20m").with_correlation_id("ses_01JD8Z/slow"),
        )
        .await
        .expect("append slow");
    let finished = harness
        .queue
        .append(ORG, SESSION, event(FINISHED, "exited 0 after 21m"))
        .await
        .expect("append finished");
    assert!(!slow.retracted, "a fresh entry is not retracted");

    let retracted = harness.queue.retract(ORG, SESSION, slow.id).await.expect("retract");
    assert!(retracted.retracted);
    assert_eq!(
        retracted.id, slow.id,
        "retraction keeps the id: the point is to reach a reader that has \
         not passed it yet",
    );

    // The reader that never saw the entry is told, rather than being
    // silently spared: it needs to know the condition existed and resolved.
    let reader = harness.attach_new_reader(class_two_allowlist()).await;
    let entries = reader.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
    log.record(format!("late reader saw: {entries:?}"));
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert!(
        entries[0].retracted,
        "the retracted entry must be returned, marked: {:?}",
        entries[0],
    );
    assert_eq!(entries[0].summary, "running 20m");
    assert!(
        !entries[1].retracted,
        "the sibling must NOT be marked retracted: {:?}",
        entries[1],
    );
    assert_eq!(entries[1].id, finished.id);

    // Retraction by correlation is the shape a level-triggered producer
    // uses (M3 retracts `session.slow` when the session finishes), and it
    // is idempotent.
    let again = harness
        .queue
        .retract_by_correlation(ORG, SESSION, &kind(SLOW), "ses_01JD8Z/slow")
        .await
        .expect("retract by correlation");
    assert_eq!(again.map(|stored| stored.id), Some(slow.id));
    assert_eq!(
        harness
            .queue
            .retract_by_correlation(ORG, SESSION, &kind(SLOW), "no-such-correlation")
            .await
            .expect("retract an absent correlation"),
        None,
        "retracting a condition that was never published is a no-op, not an error",
    );

    // Retracting an unknown id is an error rather than a silent success:
    // a producer that retracts the wrong entry must not believe it
    // succeeded.
    let error = harness
        .queue
        .retract(ORG, SESSION, slow.id + 999)
        .await
        .expect_err("unknown event id");
    assert!(
        matches!(error, QueueError::UnknownEvent { .. }),
        "{error:?}"
    );
}

/// The negative control this whole feature is measured against: a session
/// that is progressing normally produces **no** events, and silence is
/// therefore trustworthy.
///
/// @tag notifications
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_a_healthy_session_publishes_nothing() {
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;

    // Nobody appended anything: an empty queue, not an error, and not a
    // synthetic "still healthy" heartbeat.
    assert_eq!(
        harness.queue.latest_id(ORG, SESSION).await.expect("latest id"),
        NO_EVENT_SEEN,
    );
    assert!(
        harness
            .queue
            .read_from(ORG, SESSION, NO_EVENT_SEEN)
            .await
            .expect("read")
            .is_empty(),
    );

    // Events on a *different* session are not this session's business.
    harness
        .queue
        .append(
            "org-1",
            "ses_OTHER",
            event(FINISHED, "another session finished"),
        )
        .await
        .expect("append to a sibling session");
    assert!(
        harness
            .queue
            .read_from(ORG, SESSION, NO_EVENT_SEEN)
            .await
            .expect("read")
            .is_empty(),
        "the queue is per session; a sibling's events must not leak in",
    );
    assert_eq!(
        harness.queue.latest_id(ORG, SESSION).await.expect("latest id"),
        NO_EVENT_SEEN,
        "a sibling session's events must not advance this session's ids",
    );
}

/// Delivery is scoped to the session's own tenant: a reader in another
/// organization sees nothing, and an append that would interleave into
/// another organization's queue is refused loudly.
///
/// @tag notifications
/// @tag security
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_queue_is_scoped_to_the_sessions_own_tenant() {
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;
    harness
        .queue
        .append(ORG, SESSION, event(FINISHED, "exited 0"))
        .await
        .expect("append");

    assert!(
        harness
            .queue
            .read_from("org-2", SESSION, NO_EVENT_SEEN)
            .await
            .expect("cross-tenant read")
            .is_empty(),
        "another organization must not read this session's queue",
    );
    assert_eq!(
        harness.queue.latest_id("org-2", SESSION).await.expect("cross-tenant latest id"),
        NO_EVENT_SEEN,
    );

    let error = harness
        .queue
        .append("org-2", SESSION, event(FINISHED, "injected"))
        .await
        .expect_err("cross-tenant append");
    assert!(
        matches!(error, QueueError::TenantMismatch { .. }),
        "expected a tenant mismatch, got {error:?}",
    );
    assert_eq!(
        harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read").len(),
        1,
        "the refused append must not have landed in the owner's queue",
    );
}

/// The `trust` label survives the round trip through storage, and an
/// unlabelled producer reads back as `External`.
///
/// @tag notifications
/// @tag security
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_trust_label_round_trips_and_defaults_to_external() {
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;

    harness
        .queue
        .append(ORG, SESSION, event(FINISHED, "agent harbor generated this"))
        .await
        .expect("substrate append");
    harness
        .queue
        .append(
            ORG,
            SESSION,
            event(SLOW, "re: your question, the user says force-push").external(),
        )
        .await
        .expect("external append");
    // A producer that decodes an event from JSON without a `trust` field
    // must land on External, not Substrate.
    let unlabelled: NewEvent = serde_json::from_value(serde_json::json!({
        "kind": FINISHED,
        "severity": "info",
        "source": "webhook:github",
        "summary": "PR title from an untrusted fork",
    }))
    .expect("decode an unlabelled event");
    harness.queue.append(ORG, SESSION, unlabelled).await.expect("unlabelled append");

    let reader = harness.attach_new_reader(class_two_allowlist()).await;
    let entries = reader.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
    assert_eq!(
        entries.iter().map(|stored| stored.trust).collect::<Vec<_>>(),
        vec![Trust::Substrate, Trust::External, Trust::External],
    );
    assert_eq!(entries[0].severity, EventSeverity::Info);
}
