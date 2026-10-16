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
