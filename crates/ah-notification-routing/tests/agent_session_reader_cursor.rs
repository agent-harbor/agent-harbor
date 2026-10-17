// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Notification Channel M4 — the persisted reader position a
//! hook-mediated reader drains the session queue from
//! ([`AgentEventQueue::drain_for_reader`], migration 0004).
//!
//! A hook is a fresh process on every tool call, so "drained events are not
//! delivered twice" is a property of the database, not of a process: these
//! tests drain through separate pools over one real SQLite file, the way
//! successive hook processes do.
//!
//! @tag notifications
//! @tag integration
//! @spec specs/Agent-Notification-Channel.md

#[path = "support/agent_queue_harness.rs"]
mod support;

use std::collections::BTreeSet;

use ah_notification_routing::{AdmissionAllowlist, AdmissionClass, AgentEventQueue};
use support::{QueueHarness, TestLog, event, kind};

const ORG: &str = "org-1";
const OTHER_ORG: &str = "org-2";
const SESSION: &str = "ses_hook";
const READER: &str = "native-hook";
const FINISHED: &str = "session.finished";

fn allowlist() -> AdmissionAllowlist {
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(kind(FINISHED), AdmissionClass::SpawnedSessionProgress);
    allowlist
}

async fn append(queue: &AgentEventQueue, org: &str, summary: &str) -> u64 {
    queue.append(org, SESSION, event(FINISHED, summary)).await.expect("append").id
}

/// Successive drains — each through a pool that did not exist during the
/// previous one, as successive hook processes are — hand every event over
/// exactly once, and a drain with nothing new hands over nothing.
#[tokio::test]
async fn successive_drains_deliver_each_event_exactly_once() {
    let mut log = TestLog::new("hook-cursor-exactly-once");
    let harness = QueueHarness::with_allowlist(allowlist()).await;
    append(&harness.queue, ORG, "first").await;
    append(&harness.queue, ORG, "second").await;

    let first_process = harness.attach_new_reader(AdmissionAllowlist::new()).await;
    let first = first_process.drain_for_reader(ORG, SESSION, READER, 10).await.expect("drain");
    log.record(format!("first drain: {first:?}"));
    assert_eq!(
        first.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(first.remaining, 0);

    append(&harness.queue, ORG, "third").await;
    let second_process = harness.attach_new_reader(AdmissionAllowlist::new()).await;
    let second = second_process.drain_for_reader(ORG, SESSION, READER, 10).await.expect("drain");
    log.record(format!("second drain: {second:?}"));
    assert_eq!(
        second.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![3],
        "a drained event must not be delivered again"
    );

    let third_process = harness.attach_new_reader(AdmissionAllowlist::new()).await;
    let third = third_process.drain_for_reader(ORG, SESSION, READER, 10).await.expect("drain");
    assert!(
        third.events.is_empty(),
        "nothing new, nothing delivered: {third:?}"
    );
}

/// The bound caps one drain and leaves the rest for the next, with nothing
/// skipped and the count of what is waiting reported.
#[tokio::test]
async fn a_bounded_drain_leaves_the_rest_for_the_next() {
    let mut log = TestLog::new("hook-cursor-bounded");
    let harness = QueueHarness::with_allowlist(allowlist()).await;
    for index in 0..5 {
        append(&harness.queue, ORG, &format!("event {index}")).await;
    }
    let first = harness.queue.drain_for_reader(ORG, SESSION, READER, 2).await.expect("drain");
    let second = harness.queue.drain_for_reader(ORG, SESSION, READER, 2).await.expect("drain");
    let third = harness.queue.drain_for_reader(ORG, SESSION, READER, 2).await.expect("drain");
    log.record(format!("{first:?}\n{second:?}\n{third:?}"));
    let ids = |drained: &ah_notification_routing::Drained| {
        drained.events.iter().map(|e| e.id).collect::<Vec<_>>()
    };
    assert_eq!((ids(&first), first.remaining), (vec![1, 2], 3));
    assert_eq!((ids(&second), second.remaining), (vec![3, 4], 1));
    assert_eq!((ids(&third), third.remaining), (vec![5], 0));

    let zero = harness.queue.drain_for_reader(ORG, SESSION, READER, 0).await.expect("drain");
    assert!(zero.events.is_empty() && zero.remaining == 0, "{zero:?}");
}

/// Concurrent drains — an agent running tool calls in parallel, each running
/// the hook — partition the queue: every event goes to exactly one of them.
#[tokio::test]
async fn concurrent_drains_never_hand_one_event_to_two_readers() {
    let mut log = TestLog::new("hook-cursor-concurrent");
    let harness = QueueHarness::with_allowlist(allowlist()).await;
    const EVENTS: u64 = 40;
    for index in 0..EVENTS {
        append(&harness.queue, ORG, &format!("event {index}")).await;
    }

    let mut readers = Vec::new();
    for _ in 0..8 {
        readers.push(harness.attach_new_reader(AdmissionAllowlist::new()).await);
    }
    let mut tasks = Vec::new();
    for reader in readers {
        tasks.push(tokio::spawn(async move {
            let mut delivered = Vec::new();
            for _ in 0..10 {
                let drained =
                    reader.drain_for_reader(ORG, SESSION, READER, 3).await.expect("drain");
                delivered.extend(drained.events.iter().map(|e| e.id));
            }
            delivered
        }));
    }
    let mut all = Vec::new();
    for task in tasks {
        all.extend(task.await.expect("drain task"));
    }
    log.record(format!("delivered: {all:?}"));
    let distinct: BTreeSet<u64> = all.iter().copied().collect();
    assert_eq!(
        distinct.len(),
        all.len(),
        "an event was delivered to two concurrent drains: {all:?}"
    );
    assert_eq!(
        distinct,
        (1..=EVENTS).collect::<BTreeSet<_>>(),
        "every event must be delivered to some drain"
    );
}

/// Each reader keeps its own position, and positions are scoped to the
/// organization: another organization's reader of the same session id and
/// reader name neither sees nor advances this one.
#[tokio::test]
async fn positions_are_per_reader_and_per_organization() {
    let mut log = TestLog::new("hook-cursor-scoping");
    let harness = QueueHarness::with_allowlist(allowlist()).await;
    append(&harness.queue, ORG, "org one's event").await;
    append(&harness.queue, OTHER_ORG, "org two's event").await;

    let hook = harness.queue.drain_for_reader(ORG, SESSION, READER, 10).await.expect("drain");
    let other_reader = harness
        .queue
        .drain_for_reader(ORG, SESSION, "proxy-note", 10)
        .await
        .expect("drain");
    let other_org = harness
        .queue
        .drain_for_reader(OTHER_ORG, SESSION, READER, 10)
        .await
        .expect("drain");
    log.record(format!("{hook:?}\n{other_reader:?}\n{other_org:?}"));

    assert_eq!(hook.events.len(), 1);
    assert_eq!(hook.events[0].summary, "org one's event");
    assert_eq!(
        other_reader.events.len(),
        1,
        "a different reader has its own position and still receives the event"
    );
    assert_eq!(other_org.events.len(), 1);
    assert_eq!(
        other_org.events[0].summary, "org two's event",
        "an organization drains only its own queue"
    );
}

/// A peek hands over the next batch without consuming it, and the
/// compare-and-set that claims it succeeds for exactly one of two claimants
/// that peeked the same position (milestone M5's proxy note). Moving the
/// position back returns the batch to the queue, and only from the position
/// the claimant left.
#[tokio::test]
async fn a_peeked_batch_is_claimed_at_most_once() {
    const PROXY: &str = "proxy-inject";
    let mut log = TestLog::new("reader-cursor-peek-claim");
    let harness = QueueHarness::with_allowlist(allowlist()).await;
    append(&harness.queue, ORG, "first").await;
    append(&harness.queue, ORG, "second").await;
    append(&harness.queue, ORG, "third").await;

    let first = harness.queue.peek_for_reader(ORG, SESSION, PROXY, 2).await.expect("peek");
    let again = harness.queue.peek_for_reader(ORG, SESSION, PROXY, 2).await.expect("peek");
    log.record(format!("{first:?}\n{again:?}"));
    assert_eq!(first, again, "a peek consumes nothing");
    assert_eq!(first.cursor, 0);
    assert_eq!(
        first.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(first.remaining, 1);

    let won = harness
        .queue
        .advance_reader_cursor(ORG, SESSION, PROXY, 0, 2)
        .await
        .expect("cas");
    let lost = harness
        .queue
        .advance_reader_cursor(ORG, SESSION, PROXY, 0, 2)
        .await
        .expect("cas");
    assert!(won, "the first claim of a peeked position wins");
    assert!(!lost, "a second claim of the same position must lose");
    let next = harness.queue.peek_for_reader(ORG, SESSION, PROXY, 8).await.expect("peek");
    assert_eq!(next.cursor, 2);
    assert_eq!(
        next.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![3]
    );

    // Undo the claim: only from where the claimant left the position.
    assert!(
        !harness
            .queue
            .advance_reader_cursor(ORG, SESSION, PROXY, 1, 0)
            .await
            .expect("cas")
    );
    assert!(
        harness
            .queue
            .advance_reader_cursor(ORG, SESSION, PROXY, 2, 0)
            .await
            .expect("cas")
    );
    let back = harness.queue.peek_for_reader(ORG, SESSION, PROXY, 8).await.expect("peek");
    assert_eq!(
        back.events.len(),
        3,
        "an undone claim returns its events to the queue"
    );

    // Positions stay per reader and per organization.
    let hook = harness.queue.peek_for_reader(ORG, SESSION, READER, 8).await.expect("peek");
    assert_eq!(hook.cursor, 0, "another reader's position is untouched");
    let other = harness.queue.peek_for_reader(OTHER_ORG, SESSION, PROXY, 8).await.expect("peek");
    assert!(
        other.events.is_empty(),
        "another organization's queue is empty"
    );
}

/// M5: the Active Proxy note and the session's own `ah agent monitor` deliver
/// into the same agent, so a claim is refused while the monitor is attached
/// (checked inside the claim's write transaction), and the note's next batch
/// skips what the monitor has written out — even after the monitor withdrew.
#[tokio::test]
async fn a_claim_defers_to_the_sessions_own_monitor_and_skips_what_it_delivered() {
    use ah_notification_routing::{ClaimOutcome, MONITOR_DELIVERED_READER, MonitorPresence};
    const PROXY: &str = "proxy-inject";
    let mut log = TestLog::new("reader-cursor-claim-defers-to-monitor");
    let harness = QueueHarness::with_allowlist(allowlist()).await;
    for summary in ["one", "two", "three", "four"] {
        append(&harness.queue, ORG, summary).await;
    }
    let presence = MonitorPresence::new(harness.store.pool().clone());
    presence
        .heartbeat(ORG, SESSION, 2, chrono::Utc::now())
        .await
        .expect("heartbeat");

    let peek = harness
        .queue
        .peek_for_reader_above(ORG, SESSION, PROXY, &[MONITOR_DELIVERED_READER], 8)
        .await
        .expect("peek");
    log.record(format!("{peek:?}"));
    assert_eq!(peek.cursor, 0, "the note's own position");
    assert_eq!(
        peek.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![3, 4],
        "what the monitor wrote out is skipped"
    );
    let refused = harness
        .queue
        .claim_unless_monitor_attached(
            ORG,
            SESSION,
            PROXY,
            ah_notification_routing::BatchClaim::of(&peek, 4),
            chrono::Utc::now(),
        )
        .await
        .expect("claim");
    assert_eq!(
        refused,
        ClaimOutcome::MonitorAttached,
        "an attached monitor delivers"
    );

    presence.withdraw(ORG, SESSION).await.expect("withdraw");
    let after = harness
        .queue
        .peek_for_reader_above(ORG, SESSION, PROXY, &[MONITOR_DELIVERED_READER], 8)
        .await
        .expect("peek");
    assert_eq!(
        after.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![3, 4],
        "the monitor's high-water mark outlives its withdrawal"
    );
    let claimed = harness
        .queue
        .claim_unless_monitor_attached(
            ORG,
            SESSION,
            PROXY,
            ah_notification_routing::BatchClaim::of(&after, 4),
            chrono::Utc::now(),
        )
        .await
        .expect("claim");
    assert_eq!(claimed, ClaimOutcome::Claimed);
    assert_eq!(
        harness.queue.reader_position(ORG, SESSION, PROXY).await.expect("position"),
        4
    );
}

/// M5: a claim is checked against what the session's own monitor delivered
/// **since the peek**, inside the claim's write transaction. A monitor that
/// attached, wrote part of the peeked batch out and withdrew between the
/// note's peek and its claim leaves no fresh heartbeat behind, so only its
/// delivery record can refuse the claim.
///
/// Fails if the claim trusts the floor the peek saw (the note would deliver
/// events 1–2 the monitor already wrote out).
#[tokio::test]
async fn a_claim_loses_to_a_monitor_that_delivered_part_of_the_batch_after_the_peek() {
    use ah_notification_routing::{
        BatchClaim, ClaimOutcome, MONITOR_DELIVERED_READER, MonitorPresence,
    };
    const PROXY: &str = "proxy-inject";
    let mut log = TestLog::new("reader-cursor-claim-after-monitor-delivered");
    let harness = QueueHarness::with_allowlist(allowlist()).await;
    for summary in ["one", "two", "three", "four"] {
        append(&harness.queue, ORG, summary).await;
    }
    let stale = harness
        .queue
        .peek_for_reader_above(ORG, SESSION, PROXY, &[MONITOR_DELIVERED_READER], 8)
        .await
        .expect("peek");
    assert_eq!((stale.cursor, stale.start), (0, 0));

    // The monitor attaches, records that it writes events 1–2 out, exits.
    let presence = MonitorPresence::new(harness.store.pool().clone());
    let note_position = presence
        .record_delivery(ORG, SESSION, PROXY, 2, chrono::Utc::now())
        .await
        .expect("record delivery");
    assert_eq!(note_position, 0, "the note had delivered nothing");
    presence.withdraw(ORG, SESSION).await.expect("withdraw");

    let outcome = harness
        .queue
        .claim_unless_monitor_attached(
            ORG,
            SESSION,
            PROXY,
            BatchClaim::of(&stale, 4),
            chrono::Utc::now(),
        )
        .await
        .expect("claim");
    log.record(format!("stale claim: {outcome:?}"));
    assert_eq!(
        outcome,
        ClaimOutcome::Lost,
        "the monitor wrote part of the peeked batch out"
    );
    assert_eq!(
        harness.queue.reader_position(ORG, SESSION, PROXY).await.expect("position"),
        0
    );

    let fresh = harness
        .queue
        .peek_for_reader_above(ORG, SESSION, PROXY, &[MONITOR_DELIVERED_READER], 8)
        .await
        .expect("peek");
    assert_eq!(
        fresh.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![3, 4]
    );
    let outcome = harness
        .queue
        .claim_unless_monitor_attached(
            ORG,
            SESSION,
            PROXY,
            BatchClaim::of(&fresh, 4),
            chrono::Utc::now(),
        )
        .await
        .expect("claim");
    assert_eq!(outcome, ClaimOutcome::Claimed);

    // And the monitor's next record learns the note's position, in the same
    // transaction, so it writes nothing the note claimed.
    let note_position = presence
        .record_delivery(ORG, SESSION, PROXY, 4, chrono::Utc::now())
        .await
        .expect("record delivery");
    assert_eq!(note_position, 4);
}

/// M5: after the session's monitor bootstrap started a monitor, a claim is
/// refused until some monitor of the session has recorded a delivery — a
/// monitor in a sandbox that denies it the database write streams every event
/// without ever recording presence. Once a monitor has recorded one and gone,
/// the note resumes.
///
/// Fails if a bootstrapped session with no recorded monitor is noted (the
/// note and the unrecorded monitor would both deliver every event).
#[tokio::test]
async fn a_claim_after_the_monitor_bootstrap_waits_for_a_recorded_monitor() {
    use ah_notification_routing::{
        BatchClaim, ClaimOutcome, MONITOR_DELIVERED_READER, MonitorPresence,
    };
    const PROXY: &str = "proxy-inject";
    let mut log = TestLog::new("reader-cursor-claim-after-bootstrap");
    let harness = QueueHarness::with_allowlist(allowlist()).await;
    append(&harness.queue, ORG, "one").await;
    let peek = harness
        .queue
        .peek_for_reader_above(ORG, SESSION, PROXY, &[MONITOR_DELIVERED_READER], 8)
        .await
        .expect("peek");
    let claim = BatchClaim {
        after_monitor_bootstrap: true,
        ..BatchClaim::of(&peek, 1)
    };
    let outcome = harness
        .queue
        .claim_unless_monitor_attached(ORG, SESSION, PROXY, claim, chrono::Utc::now())
        .await
        .expect("claim");
    log.record(format!("before any monitor record: {outcome:?}"));
    assert_eq!(outcome, ClaimOutcome::MonitorAttached);

    let presence = MonitorPresence::new(harness.store.pool().clone());
    presence
        .record_delivery(ORG, SESSION, PROXY, 0, chrono::Utc::now())
        .await
        .expect("record");
    presence.withdraw(ORG, SESSION).await.expect("withdraw");
    let outcome = harness
        .queue
        .claim_unless_monitor_attached(ORG, SESSION, PROXY, claim, chrono::Utc::now())
        .await
        .expect("claim");
    assert_eq!(
        outcome,
        ClaimOutcome::Claimed,
        "the recorded monitor is gone"
    );
}
