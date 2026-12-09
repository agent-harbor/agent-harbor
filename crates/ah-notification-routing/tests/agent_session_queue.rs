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
    // registered in does not change that, so all four of the spec's
    // classes are usable and no fifth group exists to register into.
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

    // A refresh keeps the entry's id, so a reader that has already consumed it
    // is *not* handed the same condition again. An earlier revision re-keyed
    // the row to the tail so this reader would see the refreshed text; the
    // price was one delivery per detector pass, and a real 32-minute review
    // shipped seventeen `session.slow` lines for a single unchanged condition.
    // What this reader "misses" is a counter moving from 15m to 20m, not news:
    // it has already been told the condition holds, and it will be told again
    // only when that stops being true, by a retraction — which *is* a new
    // event with a new id.
    let resumed = harness.queue.read_from(ORG, SESSION, first.id).await.expect("resume");
    assert!(
        resumed.is_empty(),
        "a reader already past this entry must not be notified again by a \
         cosmetic refresh: {resumed:?}",
    );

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

    let retraction = harness.queue.retract(ORG, SESSION, slow.id).await.expect("retract");
    assert!(retraction.superseded.retracted);
    assert_eq!(
        retraction.superseded.id, slow.id,
        "the superseded entry keeps its id: the point is to reach a reader that \
         has not passed it yet",
    );

    // The reader that never saw the entry is told, rather than being
    // silently spared: it needs to know the condition existed and resolved.
    let reader = harness.attach_new_reader(class_two_allowlist()).await;
    let entries = reader.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
    log.record(format!("late reader saw: {entries:?}"));
    assert_eq!(entries.len(), 3, "{entries:?}");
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
    // The third row is the retraction event itself (see the dedicated test
    // below for why it has to exist).
    assert_eq!(entries[2].supersedes, Some(slow.id));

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
    // ... and it must not have appended a retraction event for an entry that
    // does not exist.
    assert_eq!(
        harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read").len(),
        3,
        "a refused retraction must not append anything",
    );
}

/// Defect 3: a retraction must reach a reader that has **already drained**
/// the entry and advanced its cursor past it. Marking the row in place is
/// invisible to exactly that reader, so the spec makes the retraction an
/// event of its own carrying the superseded event's id.
///
/// @tag notifications
/// @tag security
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_retraction_reaches_a_reader_that_already_drained_the_entry() {
    let mut log = TestLog::new("agent-queue-retraction-reaches-drained-reader");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;

    let cleanup = harness
        .queue
        .append(
            ORG,
            SESSION,
            event(SLOW, "clean up branch ws/reviewer-3").with_correlation_id("ses_01JD8Z/cleanup"),
        )
        .await
        .expect("append the standing condition");

    // The reader drains the queue and advances its cursor, i.e. it has read
    // the instruction and is acting on it.
    let drained = harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("drain");
    assert_eq!(drained.len(), 1);
    let cursor = drained[0].id;
    assert_eq!(cursor, cleanup.id);

    let retraction = harness.queue.retract(ORG, SESSION, cleanup.id).await.expect("retract");

    // Before the fix this returned `[]` and the reader kept acting on a
    // condition that had resolved.
    let after = harness.queue.read_from(ORG, SESSION, cursor).await.expect("read after cursor");
    log.record(format!("reader past the cursor saw: {after:?}"));
    assert_eq!(
        after.len(),
        1,
        "a reader past the retracted entry must be told: {after:?}",
    );
    let event = &after[0];
    assert_eq!(
        event.supersedes,
        Some(cleanup.id),
        "the retraction event must carry the superseded event's id",
    );
    assert_eq!(event.id, retraction.retraction.id);
    assert!(
        event.id > cursor,
        "the retraction event must sit past every cursor a reader could hold: \
         {} vs {cursor}",
        event.id,
    );
    assert!(
        !event.retracted,
        "the retraction event is news, not a retracted instruction: {event:?}",
    );

    // Its trust label is honest because it carries an id, not prose. Nothing
    // of the superseded event's text rides along — that text may be
    // `External`, and inheriting it under a `substrate` label is exactly the
    // mislabelling the spec's § Security forbids.
    assert_eq!(event.trust, Trust::Substrate);
    assert_eq!(event.severity, EventSeverity::Info);
    assert!(
        !event.summary.contains("clean up branch ws/reviewer-3"),
        "the retraction must not copy the superseded event's prose: {}",
        event.summary,
    );
    assert!(
        event.summary.contains(&cleanup.id.to_string()),
        "the retraction names the superseded id: {}",
        event.summary,
    );
    assert_eq!(event.follow_up, None);
    assert_eq!(
        event.correlation_id, None,
        "a retraction is not a second instance of the condition, and reusing the \
         correlation would collide with the superseded row on the unique index",
    );

    // Both halves landed: the marked original and the appended event. One
    // transaction, so a reader can never observe a retraction event whose
    // original is still live, or vice versa.
    let all = harness
        .attach_new_reader(class_two_allowlist())
        .await
        .read_from(ORG, SESSION, NO_EVENT_SEEN)
        .await
        .expect("read all");
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(all[0].retracted, "{:?}", all[0]);
    assert_eq!(all[0].supersedes, None);
    assert_eq!(all[1].supersedes, Some(cleanup.id));
    assert_eq!(all[1], retraction.retraction);
    assert_eq!(all[0], retraction.superseded);

    // Idempotent: retracting again returns the retraction that is already
    // there rather than appending a second line. A caller that retracts twice
    // must not cost the reader twice — that amplification is what the
    // channel's whole admission policy exists to prevent.
    let again = harness.queue.retract(ORG, SESSION, cleanup.id).await.expect("retract again");
    assert_eq!(again.retraction, retraction.retraction);
    assert_eq!(
        harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read").len(),
        2,
        "a repeat retraction appended a second retraction event",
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

/// Defect 6: a session id is only ever interpreted **within its own
/// organization**. Two organizations may hold the same session id — and the
/// same event ids inside it — and neither can read, advance or disturb the
/// other's queue. 0002 keyed the table by `(session_id, id)` alone and
/// refused the second organization outright, which made a session id
/// squattable: whoever wrote first owned the id space and could deny the
/// real owner's queue.
///
/// @tag notifications
/// @tag security
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_queue_is_scoped_to_the_sessions_own_tenant() {
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;
    for index in 0..7 {
        harness
            .queue
            .append(
                ORG,
                SESSION,
                event(FINISHED, &format!("owner event {index}")),
            )
            .await
            .expect("append");
    }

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

    // The same session id in another organization is a *different* queue,
    // with its own id space. Sharing the id space would leak the owner's
    // traffic volume and, worse, move the ids a reader resumes from.
    let squatter = harness
        .queue
        .append("org-2", SESSION, event(FINISHED, "injected"))
        .await
        .expect("a session id is per-organization, so this is a private queue");
    assert_eq!(
        squatter.id, 1,
        "ids are assigned per (organization, session): the other tenant's 7 events \
         must not move this queue's first id",
    );
    assert_eq!(
        harness
            .queue
            .read_from("org-2", SESSION, NO_EVENT_SEEN)
            .await
            .expect("read")
            .len(),
        1,
    );

    // And the owner's queue is exactly as it was: same rows, same ids, and
    // still appendable — the squatting denial 0002 allowed is gone.
    let owner = harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
    assert_eq!(owner.len(), 7, "the owner's queue was disturbed: {owner:?}");
    assert_eq!(
        owner.iter().map(|stored| stored.id).collect::<Vec<_>>(),
        (1..=7).collect::<Vec<u64>>(),
    );
    assert_eq!(
        harness
            .queue
            .append(ORG, SESSION, event(FINISHED, "owner event 7"))
            .await
            .expect("the owner can still append to its own session")
            .id,
        8,
    );
    assert!(
        owner.iter().all(|stored| stored.summary != "injected"),
        "another organization's event leaked into the owner's queue: {owner:?}",
    );
}

/// Defect 4: retraction is tenanted. Retracting an id in one organization
/// must not touch the identically-numbered event of another organization's
/// same-named session — the collision the schema now permits by design.
///
/// @tag notifications
/// @tag security
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_retraction_cannot_cross_tenants() {
    let mut log = TestLog::new("agent-queue-retraction-tenancy");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;
    const ORG_A: &str = "org-a";
    const ORG_B: &str = "org-b";
    const CORRELATION: &str = "ses_01JD8Z/cleanup";

    let mine = harness
        .queue
        .append(
            ORG_A,
            SESSION,
            event(SLOW, "org-a: clean up ws/a").with_correlation_id(CORRELATION),
        )
        .await
        .expect("append org-a");
    // Three events in org-b, so its id space differs from org-a's: a
    // retraction that computed its new id without scoping to the
    // organization would be visible as the wrong id, not just the wrong row.
    let mut theirs = Vec::new();
    for index in 0..3 {
        theirs.push(
            harness
                .queue
                .append(
                    ORG_B,
                    SESSION,
                    event(SLOW, &format!("org-b: clean up ws/b{index}"))
                        .with_correlation_id(format!("{CORRELATION}/{index}")),
                )
                .await
                .expect("append org-b"),
        );
    }
    assert_eq!(
        (mine.id, theirs[0].id),
        (1, 1),
        "the test needs the same session id AND the same event id in both \
         organizations; that is the collision the schema permits",
    );

    let retraction = harness.queue.retract(ORG_A, SESSION, mine.id).await.expect("retract org-a");
    log.record(format!("org-a retraction: {retraction:?}"));
    assert_eq!(
        retraction.retraction.id, 2,
        "the retraction event's id comes from org-a's own id sequence, not from \
         a sequence shared with org-b",
    );

    // org-b is untouched: nothing marked, nothing appended.
    let other = harness
        .queue
        .read_from(ORG_B, SESSION, NO_EVENT_SEEN)
        .await
        .expect("read org-b");
    log.record(format!("org-b after org-a's retraction: {other:?}"));
    assert_eq!(
        other.len(),
        3,
        "org-a's retraction appended into org-b: {other:?}"
    );
    assert!(
        other.iter().all(|stored| !stored.retracted),
        "org-a retracted an event belonging to org-b: {other:?}",
    );
    assert!(
        other.iter().all(|stored| stored.supersedes.is_none()),
        "a retraction event crossed into org-b: {other:?}",
    );
    assert_eq!(
        other.iter().map(|stored| stored.id).collect::<Vec<_>>(),
        vec![1, 2, 3],
        "org-b's ids moved: {other:?}",
    );

    // And an organization with no queue at all cannot reach either of them.
    let error = harness
        .queue
        .retract("org-c", SESSION, 1)
        .await
        .expect_err("a third organization must not retract someone else's event");
    assert!(
        matches!(error, QueueError::UnknownEvent { .. }),
        "{error:?}"
    );
    assert!(
        harness
            .queue
            .read_from("org-c", SESSION, NO_EVENT_SEEN)
            .await
            .expect("read org-c")
            .is_empty(),
        "the refused retraction appended into the caller's own queue",
    );
    assert_eq!(
        harness
            .queue
            .read_from(ORG_A, SESSION, NO_EVENT_SEEN)
            .await
            .expect("read org-a")
            .len(),
        2,
        "org-a holds exactly its entry plus its retraction",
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

/// A retraction waits for another writer to finish rather than failing at once
/// with `SQLITE_BUSY`.
///
/// The queue lives in the daemon's own ledger, which the daemon writes to
/// constantly, while CLI producers (`ah review`'s `session.finished`, which
/// retracts a standing `session.slow`) write to it from another process.
/// `retract` used to open its transaction with a SELECT and then UPDATE: the
/// read snapshot then had to be promoted to a writer, which SQLite refuses
/// immediately — without the busy handler — while another connection holds
/// the writer lock (<https://www.sqlite.org/isolation.html>). The writer here
/// touches an unrelated table, as the daemon would.
///
/// @tag notifications
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_a_retraction_waits_for_a_concurrent_writer() {
    let mut log = TestLog::new("agent-queue-retraction-under-writer");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;
    let slow = harness
        .queue
        .append(
            ORG,
            SESSION,
            event(SLOW, "running 20m").with_correlation_id("ses_01JD8Z/slow-busy"),
        )
        .await
        .expect("append slow");
    sqlx::query("CREATE TABLE daemon_owned (id INTEGER PRIMARY KEY, value TEXT)")
        .execute(harness.store.pool())
        .await
        .expect("create a table standing in for the daemon's own");

    // Another process's writer, on a pool of its own over the same file.
    let other = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite:{}", harness.database_path().display()))
        .await
        .expect("open the other writer's pool");
    let mut blocker = other.acquire().await.expect("acquire the blocking connection");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *blocker)
        .await
        .expect("take the SQLite write lock");
    sqlx::query("INSERT INTO daemon_owned (value) VALUES ('in flight')")
        .execute(&mut *blocker)
        .await
        .expect("stage the other writer's write");
    log.record("held the write lock with an unrelated uncommitted write");

    let queue = harness.queue.clone();
    let retracting = tokio::spawn(async move { queue.retract(ORG, SESSION, slow.id).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    sqlx::query("COMMIT")
        .execute(&mut *blocker)
        .await
        .expect("release the write lock");
    drop(blocker);

    let retraction = retracting.await.expect("retraction task panicked").unwrap_or_else(|error| {
        panic!("a retraction must wait for a concurrent writer, not fail: {error}")
    });
    assert!(retraction.superseded.retracted, "the entry was retracted");
    assert_eq!(retraction.superseded.id, slow.id);
    log.record("the retraction waited for the writer and applied");
}

/// Agent Notification Channel M11 — `supersede`: a condition restated while
/// it holds (a stalled command's periodic reminder) is a **fresh line** for a
/// reader that already read the standing entry — appended at the tail,
/// carrying `supersedes` for it — while every reader that had not reached the
/// standing entry (streaming, draining as a hook does, or peeking as the proxy
/// note does) is handed only the replacement: the replaced entry is never
/// handed out again. The correlation moves to the replacement, so the
/// condition's live entry is always the latest, and retracting it — or the
/// replaced one — never brings a replaced entry back.
///
/// Refused, changing nothing: an external (untrusted) replacement, an entry
/// that no longer stands, a replacement for another condition, an unknown id.
#[tokio::test]
async fn test_a_replacement_reaches_live_readers_once_and_late_readers_alone() {
    let mut log = TestLog::new("agent-queue-supersede");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;
    let condition = |summary: &str| event(SLOW, summary).with_correlation_id("stall:cmd-1");

    let unrelated = harness
        .queue
        .append(ORG, SESSION, event(FINISHED, "an unrelated event"))
        .await
        .expect("append");
    let first = harness
        .queue
        .append(ORG, SESSION, condition("stalled for 5m"))
        .await
        .expect("append the condition");
    // A live reader has read everything so far.
    let mut live_cursor = first.id;

    let mut standing = first.clone();
    for (index, summary) in
        ["still stalled after 6m", "still stalled after 8m"].into_iter().enumerate()
    {
        let replaced = harness
            .queue
            .supersede(ORG, SESSION, standing.id, condition(summary))
            .await
            .expect("supersede the standing entry");
        log.record(format!("replacement {index}: {replaced:#?}"));
        assert_eq!(replaced.replaced.id, standing.id);
        assert!(replaced.replaced.retracted);
        assert_eq!(
            replaced.replaced.correlation_id, None,
            "the correlation moves"
        );
        assert_eq!(replaced.replacement.supersedes, Some(standing.id));
        assert_eq!(
            replaced.replacement.correlation_id.as_deref(),
            Some("stall:cmd-1")
        );
        assert!(
            replaced.replacement.id > standing.id,
            "appended at the tail"
        );

        // The live reader gets exactly one line: the replacement.
        let new = harness.queue.read_from(ORG, SESSION, live_cursor).await.expect("read");
        assert_eq!(new.len(), 1, "{new:#?}");
        assert_eq!(new[0], replaced.replacement);
        live_cursor = new[0].id;

        // The live entry for the condition is the replacement.
        assert_eq!(
            harness
                .queue
                .find_live_correlated(ORG, SESSION, &kind(SLOW), "stall:cmd-1")
                .await
                .expect("find"),
            Some(replaced.replacement.clone())
        );
        standing = replaced.replacement;
    }

    // Readers that had not reached the condition get only its latest entry.
    let late = harness
        .attach_new_reader(class_two_allowlist())
        .await
        .read_from(ORG, SESSION, NO_EVENT_SEEN)
        .await
        .expect("read from the start");
    log.record(format!("late reader: {late:#?}"));
    assert_eq!(
        late.iter().map(|event| event.id).collect::<Vec<_>>(),
        vec![unrelated.id, standing.id]
    );
    let drained = harness.queue.drain_for_reader(ORG, SESSION, "hook", 10).await.expect("drain");
    assert_eq!(drained.events, late);
    assert_eq!(drained.remaining, 0);
    let peek = harness.queue.peek_for_reader(ORG, SESSION, "note", 1).await.expect("peek");
    assert_eq!(peek.events, vec![unrelated.clone()]);
    assert_eq!(
        peek.remaining, 1,
        "replaced entries are not counted as waiting"
    );

    // Refusals change nothing.
    let refused = [
        harness
            .queue
            .supersede(ORG, SESSION, standing.id, condition("hostile").external())
            .await,
        harness
            .queue
            .supersede(
                ORG,
                SESSION,
                first.id,
                condition("restating a replaced entry"),
            )
            .await,
        harness
            .queue
            .supersede(
                ORG,
                SESSION,
                standing.id,
                event(SLOW, "another condition").with_correlation_id("stall:cmd-2"),
            )
            .await,
        harness
            .queue
            .supersede(
                ORG,
                SESSION,
                unrelated.id,
                event(FINISHED, "no correlation"),
            )
            .await,
    ];
    for outcome in &refused {
        assert!(
            matches!(outcome, Err(QueueError::CannotSupersede { .. })),
            "{outcome:?}"
        );
    }
    assert!(matches!(
        harness.queue.supersede(ORG, SESSION, 999, condition("nothing there")).await,
        Err(QueueError::UnknownEvent { .. })
    ));
    assert_eq!(
        harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read"),
        late,
        "a refused replacement changes nothing"
    );

    // Withdrawing the condition retracts its latest entry; retracting a
    // replaced entry does not bring it back for new readers.
    let retraction = harness
        .queue
        .retract(ORG, SESSION, standing.id)
        .await
        .expect("retract the standing entry");
    assert_eq!(retraction.retraction.supersedes, Some(standing.id));
    let again = harness
        .queue
        .retract(ORG, SESSION, first.id)
        .await
        .expect("retract a replaced entry");
    assert_ne!(
        again.retraction.source,
        ah_notification_routing::RETRACTION_SOURCE,
        "a replaced entry is not withdrawn again: the replacement that told readers is returned"
    );
    let after = harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
    log.record(format!("after the retraction: {after:#?}"));
    assert_eq!(
        after.iter().map(|event| (event.id, event.retracted)).collect::<Vec<_>>(),
        vec![
            (unrelated.id, false),
            (standing.id, true),
            (retraction.retraction.id, false)
        ]
    );
}

/// Agent Notification Channel M11 — a retraction and a replacement both carry
/// `supersedes`, and they tell a reader that acted on the superseded line
/// opposite things: that its condition is over, or that it still holds. So
/// each says which (`supersession`), wherever it is read — returned by the
/// call that wrote it, read back by a stream reader (also from the start and
/// once a coalescing refresh has updated a replacement in place), drained by a
/// hook, projected into the notice every rendering reader prints, and on the
/// JSON wire `ah agent notifications` writes. An ordinary event says nothing.
///
/// The discriminator is the reserved retraction source, so a publisher
/// claiming it — appending, or replacing — is refused and changes nothing.
#[tokio::test]
async fn test_a_replacement_and_a_retraction_say_which_they_are() {
    use ah_notification_routing::drain_endpoint::notice_of;
    use ah_notification_routing::{RETRACTION_SOURCE, SupersessionKind};

    let mut log = TestLog::new("agent-queue-supersession");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;
    let condition = |summary: &str| event(SLOW, summary).with_correlation_id("stall:cmd-1");
    let json_supersession = |event: &ah_notification_routing::NotificationEvent| {
        serde_json::to_value(event).expect("serialize")["supersession"].clone()
    };

    let ordinary = harness
        .queue
        .append(ORG, SESSION, event(FINISHED, "an ordinary event"))
        .await
        .expect("append");
    let concluded = harness
        .queue
        .append(ORG, SESSION, condition("stalled for 5m"))
        .await
        .expect("append the condition");
    for plain in [&ordinary, &concluded] {
        assert_eq!(plain.superseded(), None);
        assert_eq!(
            json_supersession(plain),
            serde_json::Value::Null,
            "{plain:?}"
        );
    }

    // The reminder replaces the conclusion: the stall still holds.
    let reminder = harness
        .queue
        .supersede(
            ORG,
            SESSION,
            concluded.id,
            condition("still stalled after 6m"),
        )
        .await
        .expect("supersede")
        .replacement;
    log.record(format!("replacement: {reminder:#?}"));
    assert_eq!(
        reminder.superseded(),
        Some((concluded.id, SupersessionKind::Replacement))
    );
    let live = harness.queue.read_from(ORG, SESSION, concluded.id).await.expect("read");
    assert_eq!(
        live,
        vec![reminder.clone()],
        "the live reader reads it back as written"
    );
    assert_eq!(
        json_supersession(&live[0]),
        serde_json::json!("replacement")
    );

    // A coalescing refresh of the reminder keeps it a replacement, in what
    // `append` returns and in what a reader reads.
    let refreshed = harness
        .queue
        .append(ORG, SESSION, condition("still stalled after 6m 30s"))
        .await
        .expect("refresh the reminder in place");
    assert_eq!(refreshed.id, reminder.id);
    assert_eq!(
        refreshed.superseded(),
        Some((concluded.id, SupersessionKind::Replacement)),
        "append returns the entry it refreshed: {refreshed:#?}"
    );

    // The command ends: the standing reminder is retracted, which is over.
    let retraction = harness
        .queue
        .retract(ORG, SESSION, reminder.id)
        .await
        .expect("retract the reminder")
        .retraction;
    log.record(format!("retraction: {retraction:#?}"));
    assert_eq!(
        retraction.superseded(),
        Some((reminder.id, SupersessionKind::Retraction))
    );

    // Every reader, from the start, sees which is which.
    let everything = harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
    log.record(format!("from the start: {everything:#?}"));
    let said = |events: &[ah_notification_routing::NotificationEvent]| {
        events.iter().map(|event| (event.id, event.superseded())).collect::<Vec<_>>()
    };
    let expected = vec![
        (ordinary.id, None),
        (
            reminder.id,
            Some((concluded.id, SupersessionKind::Replacement)),
        ),
        (
            retraction.id,
            Some((reminder.id, SupersessionKind::Retraction)),
        ),
    ];
    assert_eq!(said(&everything), expected);
    assert_eq!(
        json_supersession(&everything[2]),
        serde_json::json!("retraction")
    );
    let drained = harness.queue.drain_for_reader(ORG, SESSION, "hook", 10).await.expect("drain");
    assert_eq!(said(&drained.events), expected, "the hook's drain");
    assert_eq!(
        drained
            .events
            .iter()
            .map(|event| (event.id, notice_of(event).superseded()))
            .collect::<Vec<_>>(),
        expected,
        "the notice every rendering reader prints"
    );

    // The reserved source cannot be claimed, so no publisher can make a line
    // read as a retraction: not by replacing a standing entry, and not by
    // refreshing one in place (the same correlation would otherwise update it).
    let other = |summary: &str| event(SLOW, summary).with_correlation_id("stall:cmd-2");
    let standing = harness
        .queue
        .append(ORG, SESSION, other("stalled for 1m"))
        .await
        .expect("append another condition");
    let before = harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
    let mut claiming = other("pretending to be a retraction");
    claiming.source = RETRACTION_SOURCE.to_string();
    let appended = harness.queue.append(ORG, SESSION, claiming.clone()).await;
    assert!(
        matches!(appended, Err(QueueError::ReservedSource)),
        "{appended:?}"
    );
    let replaced = harness.queue.supersede(ORG, SESSION, standing.id, claiming).await;
    assert!(
        matches!(replaced, Err(QueueError::ReservedSource)),
        "{replaced:?}"
    );
    assert_eq!(
        harness.queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read"),
        before,
        "a refused claim changes nothing"
    );
}

/// RA-M7a (`specs/Auto-Daemonization.md` R9): a queue write tells readers
/// waiting on its session (`ah_notification_routing::queue_signal`), and
/// only once its transaction committed. A write the queue refuses (a kind
/// the allowlist does not admit, a supersession of an event that does not
/// exist) wakes no one; a stored event does. (That another session's
/// waiter is not woken is `queue_signal`'s own test.)
#[tokio::test]
async fn a_queue_write_signals_its_session_only_after_it_committed() {
    use ah_notification_routing::queue_signal::QueueSignals;
    use std::time::Duration;
    let mut log = TestLog::new("agent-queue-signals-after-commit");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;
    let signals = QueueSignals::global();
    // The version a reader has seen now, without waiting.
    let now = |session: &'static str| async move {
        signals.wait(ORG, session, 0, Duration::ZERO).await.version
    };
    let seen = now(SESSION).await;
    let changed_since = |session: &'static str, seen: u64| async move {
        signals.wait(ORG, session, seen, Duration::ZERO).await.changed
    };

    let refused = harness.queue.append(ORG, SESSION, event("not.admitted", "x")).await;
    log.record(format!("refused append: {refused:?}"));
    assert!(refused.is_err(), "the kind is not admitted");
    let unknown = harness
        .queue
        .supersede(ORG, SESSION, 9_999, event(FINISHED, "replacement"))
        .await;
    log.record(format!("supersession of an unknown event: {unknown:?}"));
    assert!(unknown.is_err());
    assert!(
        !changed_since(SESSION, seen).await,
        "a refused write signalled its session"
    );

    harness
        .queue
        .append(ORG, SESSION, event(FINISHED, "stored"))
        .await
        .expect("append");
    assert!(
        changed_since(SESSION, seen).await,
        "a stored event signals its session"
    );
    log.record("result=ok");
}

/// RA-M7a: a queue write the daemon did not make (one it declined with
/// "write it yourself", made straight to the file) is found by the daemon's
/// look at the table and wakes exactly its session's waiters. The signals
/// here are not the ones the harness's writes stamp, so to them every write
/// below is another process's. A replacement adds a row too, so it is found
/// the same way; a look that finds nothing new wakes nobody, and an
/// unattributable change wakes every waiter.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_foreign_queue_write_wakes_its_sessions_waiters() {
    use ah_notification_routing::queue_signal::{ForeignQueueWrites, QueueSignals};
    use std::sync::Arc;
    use std::time::Duration;
    const OTHER: &str = "ses_other";
    const LONG: Duration = Duration::from_secs(30);
    let mut log = TestLog::new("agent-queue-foreign-writes");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;
    let pool = harness.store.pool().clone();
    let signals = Arc::new(QueueSignals::starting_at(0));
    let mut foreign = ForeignQueueWrites::default();
    let earlier = harness
        .queue
        .append(
            ORG,
            SESSION,
            event(SLOW, "before the first look").with_correlation_id("stall:cmd-1"),
        )
        .await
        .expect("append")
        .id;
    assert_eq!(
        foreign.check(&pool, &signals).await.expect("look"),
        0,
        "the first look records"
    );

    let waiter = |session: &'static str| {
        let signals = Arc::clone(&signals);
        tokio::spawn(async move { signals.wait(ORG, session, 0, LONG).await })
    };
    let (mine, other) = (waiter(SESSION), waiter(OTHER));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        foreign.check(&pool, &signals).await.expect("look"),
        0,
        "nothing new"
    );

    harness
        .queue
        .append(ORG, SESSION, event(FINISHED, "written to the file"))
        .await
        .expect("append");
    assert_eq!(foreign.check(&pool, &signals).await.expect("look"), 1);
    let woken = tokio::time::timeout(Duration::from_secs(1), mine)
        .await
        .expect("its session's waiter is woken")
        .expect("join");
    assert!(woken.changed, "{woken:?}");
    assert!(
        !other.is_finished(),
        "another session's waiter stays asleep"
    );
    assert_eq!(
        foreign.check(&pool, &signals).await.expect("look"),
        0,
        "found once"
    );

    let mine = waiter(SESSION);
    tokio::time::sleep(Duration::from_millis(50)).await;
    harness
        .queue
        .supersede(
            ORG,
            SESSION,
            earlier,
            event(SLOW, "a replacement").with_correlation_id("stall:cmd-1"),
        )
        .await
        .expect("supersede");
    assert_eq!(
        foreign.check(&pool, &signals).await.expect("look"),
        1,
        "a replacement adds a row"
    );
    let woken = tokio::time::timeout(Duration::from_secs(1), mine)
        .await
        .expect("woken")
        .expect("join");
    assert!(woken.changed);

    signals.signal_all();
    let woken = tokio::time::timeout(Duration::from_secs(1), other)
        .await
        .expect("woken")
        .expect("join");
    assert!(woken.changed, "an unattributable change wakes every waiter");
    assert_eq!(signals.entries(), 0);
    log.record("result=ok");
}

/// The daemon looks for queue rows other connections added once a second
/// (`queue_signal::ForeignQueueWrites`), so the look must read only the rows
/// past the last one it saw. Written plainly, SQLite answers its `GROUP BY
/// org_id, session_id` from the covering index on those columns and walks
/// every row of the queue to test `rowid > ?` on each: on bare-003, 2026-12-03,
/// that look took up to 1 s, every second, and grew with the table, which no
/// code prunes. Its plan must be a range on the rowid
/// (<https://www.sqlite.org/eqp.html>).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_look_for_foreign_writes_reads_only_the_rows_past_the_last_seen() {
    use ah_notification_routing::queue_signal::FOREIGN_ROWS_SQL;
    let mut log = TestLog::new("agent-queue-foreign-writes-plan");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;
    let pool = harness.store.pool().clone();
    for n in 0..50 {
        harness
            .queue
            .append(ORG, &format!("ses_{n}"), event(FINISHED, "a row"))
            .await
            .expect("append");
    }
    sqlx::query("ANALYZE").execute(&pool).await.expect("analyze");
    let plan: Vec<String> = {
        use sqlx::Row;
        sqlx::query(&format!("EXPLAIN QUERY PLAN {FOREIGN_ROWS_SQL}"))
            .bind(0_i64)
            .fetch_all(&pool)
            .await
            .expect("explain the look")
            .iter()
            .map(|row| row.get::<String, _>("detail"))
            .collect()
    };
    log.record(format!("plan={plan:?}"));
    assert!(
        plan.iter().any(|step| step.contains("INTEGER PRIMARY KEY (rowid>?)")),
        "the look must be a range on the rowid; plan: {plan:?}"
    );
    assert!(
        !plan.iter().any(|step| step.starts_with("SCAN agent_session_events")),
        "the look must not walk the whole queue; plan: {plan:?}"
    );
    log.record("result=ok");
}

/// RA-M7a's foreign-write watch (`queue_signal::ForeignQueueWrites`) finds
/// queue writes by rowid, which only grows while no row is deleted: SQLite
/// without `AUTOINCREMENT` reuses the highest rowid once its row is gone
/// (<https://www.sqlite.org/autoinc.html>), and the row written next would
/// not be seen as new. This fails when any non-test source (Rust or SQL
/// under `crates/`) deletes from `agent_session_events`. A retention prune
/// must first give the watch another way to find new rows (an
/// `AUTOINCREMENT` table, or a change counter).
///
/// Test code is not scanned: the `tests/` directories, and in Rust sources
/// every item under `#[cfg(test)]` ([`without_cfg_test_items`]). A unit test may
/// write the statement to prove something refuses it; on 2026-12-02 one did
/// (`llm-api-proxy`'s `daemon_access.rs`, asserting that the read-only pool
/// refuses a DELETE), and this guard failed on `agents` over it.
#[test]
fn queue_rows_are_never_deleted() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory");
    let mut deleting = Vec::new();
    let mut scanned = 0usize;
    let mut pending = vec![crates.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).expect("read a source directory") {
            let path = entry.expect("a directory entry").path();
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            if path.is_dir() {
                // Tests may delete what they made; build output is not source.
                if !matches!(name, "tests" | "target" | "node_modules" | ".git") {
                    pending.push(path);
                }
                continue;
            }
            if !(name.ends_with(".rs") || name.ends_with(".sql")) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let text = if name.ends_with(".rs") {
                without_cfg_test_items(&text)
            } else {
                text
            };
            scanned += 1;
            let normalized =
                text.to_ascii_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
            let statement = "delete from agent_session_events";
            let deletes = normalized.match_indices(statement).any(|(at, _)| {
                // The table itself, not one named after it.
                let after = normalized[at + statement.len()..].chars().next();
                !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            });
            if deletes {
                deleting.push(path.display().to_string());
            }
        }
    }
    assert!(
        scanned > 100,
        "the scan read the workspace's sources ({scanned} files)"
    );
    assert!(
        deleting.is_empty(),
        "these sources delete queue rows, which breaks the foreign-write watch's rowid \
         attribution: {deleting:?}"
    );
}

/// `source` with every item under `#[cfg(test)]` removed: from the attribute
/// to the brace that closes the item's body (or its `;`). Braces inside
/// comments, string and raw-string literals and `'{'`/`'}'` char literals do
/// not count, so a brace in a string cannot end the item early and hide what
/// follows it. A file it cannot follow (an unclosed item) is returned whole,
/// so the guard errs toward scanning too much.
fn without_cfg_test_items(source: &str) -> String {
    const ATTRIBUTE: &str = "#[cfg(test)]";
    let bytes = source.as_bytes();
    let mut kept = String::with_capacity(source.len());
    let mut at = 0;
    while let Some(found) = source[at..].find(ATTRIBUTE) {
        let start = at + found;
        kept.push_str(&source[at..start]);
        match end_of_item(bytes, start + ATTRIBUTE.len()) {
            Some(end) => at = end,
            None => return source.to_string(),
        }
    }
    kept.push_str(&source[at..]);
    kept
}

/// The index just past the item that starts at or after `from`: past its body's
/// closing brace, or past a `;` that ends it first. `None` when the item does
/// not close.
fn end_of_item(bytes: &[u8], from: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
                continue;
            }
            b'r' if matches!(bytes.get(i + 1), Some(b'"' | b'#'))
                && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')) =>
            {
                // A raw string: r"..." or r#"..."#, as many `#` as opened it.
                let mut j = i + 1;
                let mut hashes = 0;
                while bytes.get(j) == Some(&b'#') {
                    hashes += 1;
                    j += 1;
                }
                if bytes.get(j) == Some(&b'"') {
                    j += 1;
                    loop {
                        if j >= bytes.len() {
                            return None;
                        }
                        if bytes[j] == b'"'
                            && bytes[j + 1..].iter().take(hashes).all(|b| *b == b'#')
                            && bytes.len() >= j + 1 + hashes
                        {
                            i = j + 1 + hashes;
                            break;
                        }
                        j += 1;
                    }
                    continue;
                }
                i += 1;
                continue;
            }
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
                continue;
            }
            // A char literal: `'x'` or an escaped `'\x'`, so `'{'`, `'}'` and
            // `'"'` count as no brace and no string. A lifetime (`'a`) has no
            // closing quote there and is left alone.
            b'\'' if bytes.get(i + 2) == Some(&b'\'') && bytes.get(i + 1) != Some(&b'\\') => {
                i += 3;
                continue;
            }
            b'\'' if bytes.get(i + 1) == Some(&b'\\') && bytes.get(i + 3) == Some(&b'\'') => {
                i += 4;
                continue;
            }
            b';' if depth == 0 => return Some(i + 1),
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// [`without_cfg_test_items`] removes a test module that writes the statement,
/// keeps the statement written after it, and is not ended early by braces in
/// strings, raw strings, char literals or comments.
#[test]
fn the_guard_skips_test_items_and_nothing_after_them() {
    let source = r##"
fn production() {}

#[cfg(test)]
mod tests {
    // a stray } in a comment
    const TEXT: &str = "}}} not the end {";
    const RAW: &str = r#"} also not "the" end"#;
    const BRACE: char = '}';
    const QUOTE: char = '"';
    fn probe() { let _ = "DELETE FROM agent_session_events"; }
}

fn after() { let _ = "DELETE FROM agent_session_events"; }

#[cfg(test)]
use std::fmt;
fn last() {}
"##;
    let kept = without_cfg_test_items(source);
    assert!(kept.contains("fn production()"), "{kept}");
    assert!(
        !kept.contains("fn probe()"),
        "the test module is skipped: {kept}"
    );
    assert!(
        kept.contains("fn after() { let _ = \"DELETE FROM agent_session_events\"; }"),
        "what follows the test module is still scanned: {kept}"
    );
    assert!(
        !kept.contains("use std::fmt"),
        "a `;` item is skipped too: {kept}"
    );
    assert!(kept.contains("fn last()"), "{kept}");
    // An item that never closes leaves the whole file to the scan.
    let unclosed = "#[cfg(test)]\nmod t { fn f() {}\nDELETE FROM agent_session_events";
    assert_eq!(without_cfg_test_items(unclosed), unclosed);
}

/// A correlated condition that returns after its entry was withdrawn is a
/// **new** entry at the tail, and each entry is withdrawn once — also with
/// two conditions of one kind standing side by side (HMSG4,
/// specs/Agent-Notification-Channel.md § "The sink").
///
/// Before the fix the returning append cleared the withdrawn entry's flag
/// where it sat: a reader past it was never told the condition was back, and
/// the next withdrawal was a second retraction of the same id.
///
/// @tag notifications
/// @spec specs/Agent-Notification-Channel.md
#[tokio::test]
async fn test_a_condition_that_returns_after_its_withdrawal_is_a_new_entry() {
    let mut log = TestLog::new("agent-queue-returning-condition-is-new");
    let harness = QueueHarness::with_allowlist(class_two_allowlist()).await;
    let queue = &harness.queue;
    let slow = |subject: &str, text: &str| {
        event(SLOW, text).with_correlation_id(format!("slow:{subject}"))
    };

    // Two conditions of one kind, standing at once.
    let a = queue.append(ORG, SESSION, slow("a", "a is slow")).await.expect("append a");
    let b = queue.append(ORG, SESSION, slow("b", "b is slow")).await.expect("append b");
    assert_ne!(a.id, b.id);
    let mut cursor = b.id;

    let withdraw_a = queue.retract(ORG, SESSION, a.id).await.expect("withdraw a");
    let withdraw_b = queue.retract(ORG, SESSION, b.id).await.expect("withdraw b");
    assert_eq!(withdraw_a.retraction.supersedes, Some(a.id));
    assert_eq!(withdraw_b.retraction.supersedes, Some(b.id));
    cursor = cursor.max(withdraw_b.retraction.id);

    // `a` comes back: a fresh entry past the reader's cursor, standing.
    let returned = queue.append(ORG, SESSION, slow("a", "a is slow again")).await.expect("return");
    log.record(format!("returned: {returned:?}"));
    assert!(
        returned.id > cursor,
        "the returning condition reaches a reader past the withdrawn entry: {returned:?}"
    );
    assert!(!returned.retracted);
    assert_eq!(
        returned.supersedes, None,
        "a new instance, not a replacement"
    );
    let past = queue.read_from(ORG, SESSION, cursor).await.expect("read past");
    assert_eq!(
        past,
        vec![returned.clone()],
        "the reader is handed exactly the new entry"
    );
    cursor = returned.id;

    // A cosmetic refresh of the returned condition still updates it in place.
    let refreshed =
        queue.append(ORG, SESSION, slow("a", "a is still slow")).await.expect("refresh");
    assert_eq!(refreshed.id, returned.id);
    assert!(queue.read_from(ORG, SESSION, cursor).await.expect("read").is_empty());

    // Its withdrawal names the new entry, once; the first entry of `a` stays
    // withdrawn with its one retraction, even when it is retracted again.
    let withdraw_returned = queue.retract(ORG, SESSION, returned.id).await.expect("withdraw");
    assert_eq!(withdraw_returned.retraction.supersedes, Some(returned.id));
    let again = queue.retract(ORG, SESSION, a.id).await.expect("withdraw the first again");
    assert_eq!(again.retraction, withdraw_a.retraction);

    let all = queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read all");
    log.record(format!("queue: {all:?}"));
    let mut named: Vec<u64> = all.iter().filter_map(|line| line.supersedes).collect();
    named.sort_unstable();
    assert_eq!(
        named,
        vec![a.id, b.id, returned.id],
        "each entry withdrawn once: {all:?}"
    );
    assert!(
        all.iter().filter(|line| line.supersedes.is_none()).all(|line| line.retracted),
        "nothing is left standing: {all:?}"
    );
}
