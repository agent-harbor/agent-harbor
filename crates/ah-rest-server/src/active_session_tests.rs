// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the active-session topic (HHP-M4's interface).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::redaction::RedactionPolicy;
use ah_rest_api_contract::*;
use axum::body::Bytes;
use chrono::Utc;

use super::*;

/// A session row for a test topic (shared with the stream tests).
pub(crate) fn session(id: &str, status: SessionStatus) -> Session {
    let now = Utc::now();
    Session {
        cost: None,
        id: id.to_string(),
        org_id: Some("00000000-0000-0000-0000-000000000000".to_string()),
        project_id: None,
        task: TaskInfo {
            prompt: "active session".to_string(),
            attachments: HashMap::new(),
            labels: HashMap::new(),
        },
        agent: AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "m".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: WorkspaceInfo {
            branch_id: None,
            continuous_snapshots: None,
            transport: None,
            snapshot_provider: "vm".to_string(),
            snapshot_preference: Vec::new(),
            mount_path: "/w".to_string(),
            host: None,
            devcontainer_details: None,
            bound_clone: None,
        },
        vcs: VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        },
        sandbox: None,
        llm_provider: None,
        status,
        created_at: now,
        updated_at: now,
        started_at: Some(now),
        ended_at: None,
        parent_session_ids: Vec::new(),
        continues_from: None,
        forked_from: None,
        agentharborfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        activity: Default::default(),
        description: None,
        handle: None,
        withheld: Vec::new(),
        manager: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{id}"),
            events: format!("/api/v1/sessions/{id}/events"),
            logs: format!("/api/v1/sessions/{id}/logs"),
        },
        priority: Default::default(),
        origin_front_end: Default::default(),
        allowed_tools: None,
    }
}

fn event(n: u64) -> SessionEvent {
    SessionEvent::log(SessionLogLevel::Info, format!("event {n}"), None, n)
}

fn topic(config: ActiveSessionConfig) -> ActiveSession {
    ActiveSession::new(
        ActiveSessionMeta::new(session("s1", SessionStatus::Running)),
        1,
        config,
    )
}

fn id(seq: EventSeq) -> EventId {
    EventId::from(seq)
}

fn seqs(events: &[Arc<EncodedEvent>]) -> Vec<EventSeq> {
    events.iter().map(|e| e.seq()).collect()
}

#[test]
fn publish_numbers_events_and_bounds_the_ring_by_count_and_bytes() {
    let t = topic(ActiveSessionConfig {
        ring_max_events: 4,
        ring_max_bytes: 1000,
        ..Default::default()
    });
    assert_eq!(t.last_seq(), None);
    for n in 1..=6 {
        assert_eq!(t.publish(event(n), 10).seq(), n);
    }
    assert_eq!(t.last_seq(), Some(6));
    assert_eq!(t.meta().events_published, 6);
    assert_eq!(seqs(&t.subscribe(Some(id(0))).backlog), vec![3, 4, 5, 6]);

    // By bytes: a large event evicts older ones, and is kept alone even when
    // it exceeds the bound.
    t.publish(event(7), 995);
    assert_eq!(seqs(&t.subscribe(None).backlog), vec![7]);
    t.publish(event(8), 2000);
    assert_eq!(seqs(&t.subscribe(None).backlog), vec![8]);
}

#[test]
fn subscribe_serves_the_ring_after_the_cursor_and_names_the_history_gap() {
    let t = topic(ActiveSessionConfig {
        ring_max_events: 3,
        ..Default::default()
    });
    for n in 1..=5 {
        t.publish(event(n), 1);
    }
    // Within the ring: exactly the missed events, no history.
    let sub = t.subscribe(Some(id(3)));
    assert_eq!(sub.history, None);
    assert_eq!(seqs(&sub.backlog), vec![4, 5]);
    assert_eq!(sub.last_id(), Some(id(5)));

    // Caught up: nothing to send.
    let sub = t.subscribe(Some(id(5)));
    assert_eq!(sub.history, None);
    assert!(sub.backlog.is_empty());
    assert_eq!(sub.last_id(), Some(id(5)));

    // Older than the ring: the gap (after 1, before 3), then the ring.
    let sub = t.subscribe(Some(id(1)));
    assert_eq!(
        sub.history,
        Some(HistoryGap {
            after: Some(id(1)),
            through: Some(id(2))
        })
    );
    assert_eq!(seqs(&sub.backlog), vec![3, 4, 5]);

    // From the beginning.
    let sub = t.subscribe(None);
    assert_eq!(
        sub.history,
        Some(HistoryGap {
            after: None,
            through: Some(id(2))
        })
    );
}

#[test]
fn topic_entered_mid_session_names_its_earlier_events_as_history() {
    let t = ActiveSession::new(
        ActiveSessionMeta::new(session("s1", SessionStatus::Running)),
        100,
        ActiveSessionConfig::default(),
    );
    let sub = t.subscribe(None);
    assert_eq!(
        sub.history,
        Some(HistoryGap {
            after: None,
            through: Some(id(99))
        })
    );
    assert!(sub.backlog.is_empty());
    assert_eq!(sub.last_id(), Some(id(99)));
    assert_eq!(t.publish(event(100), 1).seq(), 100);
    // A cursor already past the ring start needs no history.
    assert_eq!(t.subscribe(Some(id(99))).history, None);
}

#[tokio::test]
async fn unsequenced_topic_sends_subscribers_to_history_until_sequenced() {
    let map = ActiveSessions::default();
    let t = map.get_or_enter("s1", || {
        (
            ActiveSessionMeta::new(session("s1", SessionStatus::Running)),
            SEQ_UNKNOWN,
        )
    });
    assert!(!t.is_sequenced());
    assert_eq!(t.last_seq(), None);

    // Before the first publish: everything after the cursor is history,
    // open-ended.
    let mut early = t.subscribe(Some(id(10)));
    assert_eq!(
        early.history,
        Some(HistoryGap {
            after: Some(id(10)),
            through: None
        })
    );
    assert!(early.backlog.is_empty());
    assert!(!early.cursor_ahead);

    // The publish path sequences the topic from the durable log (40 stored
    // events), once.
    assert!(t.sequence_from(41));
    assert!(!t.sequence_from(7), "a sequenced topic keeps its numbering");
    assert!(t.is_sequenced());
    assert_eq!(t.publish(event(41), 1).seq(), 41);
    assert_eq!(t.publish(event(42), 1).seq(), 42);

    // The early subscriber's history read happened to return up to 41: the
    // live 41 is dropped as a duplicate, 42 is delivered.
    early.mark_delivered(id(41));
    let Some(Delivery::Event(e)) = early.recv().await else {
        panic!("the live event after the history read arrives");
    };
    assert_eq!(e.seq(), 42);

    // A later subscriber sees the usual gap before the ring.
    let late = t.subscribe(None);
    assert_eq!(
        late.history,
        Some(HistoryGap {
            after: None,
            through: Some(id(40))
        })
    );
    assert_eq!(seqs(&late.backlog), vec![41, 42]);
}

#[tokio::test]
async fn cursor_ahead_of_the_topic_is_clamped_and_reported() {
    let t = topic(ActiveSessionConfig::default());
    for n in 1..=3 {
        t.publish(event(n), 1);
    }
    let mut sub = t.subscribe(Some(id(50)));
    assert!(sub.cursor_ahead);
    assert_eq!(sub.history, None);
    assert!(sub.backlog.is_empty());
    assert_eq!(sub.last_id(), Some(id(3)));
    // Live events after the latest still arrive.
    t.publish(event(4), 1);
    let Some(Delivery::Event(e)) = sub.recv().await else {
        panic!("the live event arrives");
    };
    assert_eq!(e.seq(), 4);
    assert!(!t.subscribe(Some(id(4))).cursor_ahead);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_joiner_has_no_gap_and_no_duplicate_under_concurrent_appends() {
    const TOTAL: u64 = 1000;
    let t = Arc::new(topic(ActiveSessionConfig {
        ring_max_events: 2 * TOTAL as usize,
        ring_max_bytes: usize::MAX,
        channel_capacity: 2 * TOTAL as usize,
        ..Default::default()
    }));
    let publisher = {
        let t = Arc::clone(&t);
        std::thread::spawn(move || {
            for n in 1..=TOTAL {
                t.publish(event(n), 16);
                if n % 50 == 0 {
                    std::thread::yield_now();
                }
            }
        })
    };
    // Join while the publisher runs.
    while t.last_seq().unwrap_or(0) < TOTAL / 4 {
        tokio::task::yield_now().await;
    }
    let mut sub = t.subscribe(None);
    assert_eq!(sub.history, None);
    let mut got = seqs(&sub.backlog);
    while got.last().copied().unwrap_or(0) < TOTAL {
        match tokio::time::timeout(Duration::from_secs(10), sub.recv()).await {
            Ok(Some(Delivery::Event(e))) => got.push(e.seq()),
            other => panic!("unexpected delivery: {other:?}"),
        }
    }
    publisher.join().unwrap();
    assert_eq!(got, (1..=TOTAL).collect::<Vec<_>>());
}

#[tokio::test]
async fn slow_consumer_is_told_it_lagged_and_resumes_from_the_ring() {
    let t = topic(ActiveSessionConfig {
        ring_max_events: 64,
        channel_capacity: 4,
        ..Default::default()
    });
    let mut slow = t.subscribe(None);
    let mut fast = t.subscribe(None);
    let lagged_before = lagged_subscriptions_total();
    for n in 1..=10 {
        // The publisher never waits, whoever reads.
        t.publish(event(n), 1);
        match fast.recv().await {
            Some(Delivery::Event(e)) => assert_eq!(e.seq(), n),
            other => panic!("fast subscriber got {other:?}"),
        }
    }
    let Some(Delivery::Lagged { after }) = slow.recv().await else {
        panic!("the slow subscriber is told it lagged");
    };
    assert_eq!(after, None);
    assert!(lagged_subscriptions_total() > lagged_before);
    let resumed = t.subscribe(after);
    assert_eq!(resumed.history, None);
    assert_eq!(seqs(&resumed.backlog), (1..=10).collect::<Vec<_>>());
}

/// HHP-M4 2c (D1): a follower that never reads cannot grow what the topic
/// holds for it: the channel stays at its capacity and the ring at its
/// bound however many events are published, and the follower is told it
/// lagged.
#[tokio::test]
async fn a_follower_that_never_reads_cannot_grow_the_topic_beyond_its_bounds() {
    let t = topic(ActiveSessionConfig {
        ring_max_events: 8,
        channel_capacity: 4,
        ..Default::default()
    });
    let mut stalled = t.subscribe(None);
    for n in 1..=1000 {
        t.publish(event(n), 1);
        assert!(
            t.queued_events() <= 4,
            "the channel holds {} after {n}",
            t.queued_events()
        );
        assert!(
            t.subscribe(None).backlog.len() <= 8,
            "the ring stays bounded"
        );
    }
    let Some(Delivery::Lagged { .. }) = stalled.recv().await else {
        panic!("the stalled follower is told it lagged");
    };
    assert_eq!(
        seqs(&t.subscribe(None).backlog),
        (993..=1000).collect::<Vec<_>>()
    );
}

#[test]
fn event_is_serialized_once_for_many_subscribers() {
    let t = topic(ActiveSessionConfig::default());
    let subs: Vec<_> = (0..50).map(|_| t.subscribe(None)).collect();
    let published = t.publish(event(1), 1);
    let encodes = AtomicUsize::new(0);
    let encode = |e: &SessionEvent, _: RedactionPolicy| {
        encodes.fetch_add(1, Ordering::SeqCst);
        Bytes::from(serde_json::to_vec(e).unwrap())
    };
    let mut frames = Vec::new();
    for mut sub in subs {
        let Ok(Delivery::Event(e)) = sub.rx.try_recv().map(Delivery::Event) else {
            panic!("every subscriber has the event");
        };
        frames.push(e.frame(RedactionPolicy::None, encode));
    }
    assert_eq!(encodes.load(Ordering::SeqCst), 1);
    assert!(frames.iter().all(|f| f == &frames[0]));
    // Another policy is encoded once more, and then shared too.
    published.frame(RedactionPolicy::SecretsOnly, encode);
    published.frame(RedactionPolicy::SecretsOnly, encode);
    assert_eq!(encodes.load(Ordering::SeqCst), 2);
}

/// HHP-M4 2c.1: the sweep frees an evicted topic's ring outside the map's
/// locks. The map gives the caller the last reference to each topic it
/// evicts (so the ring is freed when the caller drops it, with no shard
/// locked), and lookups of the other sessions answer meanwhile, including
/// one on the same shard.
#[test]
fn an_evicted_topic_is_freed_outside_the_maps_locks() {
    let map = ActiveSessions::new(ActiveSessionConfig {
        linger_after_end: Duration::ZERO,
        ..Default::default()
    });
    let enter = |id: &str, status| {
        map.get_or_enter(id, || (ActiveSessionMeta::new(session(id, status)), 0))
    };
    let ending = enter("full", SessionStatus::Running);
    // A full ring: the default bound, 4096 events.
    for n in 1..=4096 {
        ending.publish(event(n), 1024);
    }
    ending.set_session(session("full", SessionStatus::Completed));
    // Sessions that stay, one of them on the evicted topic's shard: found
    // as a key that cannot be read while that shard is write-locked.
    let neighbour = {
        let _shard = map.topics.get_mut("full").unwrap();
        (0..)
            .map(|n| format!("stay-{n}"))
            .find(|id| map.topics.try_get(id.as_str()).is_locked())
            .unwrap()
    };
    let staying = enter(&neighbour, SessionStatus::Running);
    enter("other", SessionStatus::Running);
    drop(ending);

    let evicted = map.take_ended(Instant::now());
    assert_eq!(evicted.len(), 1);
    assert_eq!(
        Arc::strong_count(&evicted[0]),
        1,
        "the caller holds the last reference: the ring is freed outside the map"
    );
    assert_eq!(evicted[0].subscribe(None).backlog.len(), 4096);
    // No shard is locked while the caller holds the evicted ring.
    assert!(map.topics.try_get(neighbour.as_str()).is_present());
    assert!(Arc::ptr_eq(&map.get(&neighbour).unwrap(), &staying));
    assert!(map.get("other").is_some() && map.get("full").is_none());
    drop(evicted);
    assert_eq!(map.len(), 2);
}

#[test]
fn ended_topics_are_evicted_after_they_linger() {
    let map = ActiveSessions::new(ActiveSessionConfig {
        linger_after_end: Duration::from_secs(60),
        ..Default::default()
    });
    let running = map.get_or_enter("run", || {
        (
            ActiveSessionMeta::new(session("run", SessionStatus::Running)),
            1,
        )
    });
    let ending = map.get_or_enter("end", || {
        (
            ActiveSessionMeta::new(session("end", SessionStatus::Running)),
            1,
        )
    });
    assert_eq!(map.len(), 2);
    ending.update_meta(|m| {
        let mut s = (*m.session).clone();
        s.status = SessionStatus::Completed;
        m.session = Arc::new(s);
    });
    let now = Instant::now();
    assert_eq!(map.evict_ended(now), 0, "within the linger");
    assert_eq!(map.evict_ended(now + Duration::from_secs(61)), 1);
    assert!(map.get("end").is_none());
    assert!(Arc::ptr_eq(&map.get("run").unwrap(), &running));
    // A session leaving a terminal status (resumed) is no longer ended.
    running.set_session(session("run", SessionStatus::Stopped));
    assert!(running.meta().ended.is_some());
    running.set_session(session("run", SessionStatus::Running));
    assert!(running.meta().ended.is_none());
}

#[test]
fn get_or_enter_initializes_a_topic_once() {
    let map = ActiveSessions::default();
    let inits = AtomicUsize::new(0);
    let init = || {
        inits.fetch_add(1, Ordering::SeqCst);
        (
            ActiveSessionMeta::new(session("s1", SessionStatus::Running)),
            7,
        )
    };
    let a = map.get_or_enter("s1", init);
    let b = map.get_or_enter("s1", init);
    assert!(Arc::ptr_eq(&a, &b));
    assert_eq!(inits.load(Ordering::SeqCst), 1);
    assert_eq!(a.publish(event(1), 1).seq(), 7);
    assert_eq!(map.snapshot().len(), 1);
    assert!(map.remove("s1").is_some());
    assert!(map.is_empty());
}

#[tokio::test]
async fn metadata_watchers_are_told_of_changes() {
    let t = topic(ActiveSessionConfig::default());
    let mut watcher = t.watch_meta();
    t.publish(event(1), 1);
    tokio::time::timeout(Duration::from_secs(5), watcher.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watcher.borrow().events_published, 1);
}

#[test]
fn durable_offset_only_advances_and_writer_slot_swaps() {
    let t = topic(ActiveSessionConfig::default());
    t.advance_durable_offset(100);
    t.advance_durable_offset(50);
    assert_eq!(t.durable_offset(), 100);
    assert!(t.writer().is_none());
    assert!(t.set_writer(None).is_none());
}

#[test]
fn publish_as_sequences_an_unsequenced_topic_and_ignores_a_retried_publish() {
    let topic = ActiveSession::new(
        ActiveSessionMeta::new(session("s1", SessionStatus::Running)),
        SEQ_UNKNOWN,
        ActiveSessionConfig::default(),
    );
    assert_eq!(topic.publish_as(5, event(5), 1).seq(), 5);
    assert_eq!(topic.publish_as(6, event(6), 1).seq(), 6);
    let renumbers = topic_renumbers_total();
    // A retried delivery projection publishes the same event again.
    let again = topic.publish_as(5, event(5), 1);
    assert_eq!(again.seq(), 5);
    assert_eq!(topic.last_seq(), Some(6));
    assert_eq!(topic.meta().events_published, 2);
    assert_eq!(topic_renumbers_total(), renumbers);
    assert_eq!(seqs(&topic.subscribe(Some(id(4))).backlog), vec![5, 6]);
}

#[tokio::test]
async fn publish_as_renumbers_a_topic_the_store_disagrees_with() {
    let topic = topic(ActiveSessionConfig::default());
    topic.publish(event(1), 1);
    topic.publish(event(2), 1);
    let mut follower = topic.subscribe(Some(id(2)));
    let renumbers = topic_renumbers_total();

    // The store says this is its 10th event: the topic missed some.
    assert_eq!(topic.publish_as(10, event(10), 1).seq(), 10);
    assert_eq!(topic_renumbers_total(), renumbers + 1);
    // The follower's cursor came from the old numbering: it is told it
    // lagged, and then follows the new numbering.
    match follower.recv().await {
        Some(Delivery::Lagged { after }) => assert_eq!(after, Some(id(2))),
        other => panic!("expected the follower to be told it lagged, got {other:?}"),
    }
    topic.publish_as(11, event(11), 1);
    match follower.recv().await {
        Some(Delivery::Event(e)) => assert_eq!(e.seq(), 11),
        other => panic!("expected event 11, got {other:?}"),
    }
    // The ring holds only the new numbering; a subscriber from before it
    // reads the rest from history.
    let late = topic.subscribe(Some(id(2)));
    assert_eq!(seqs(&late.backlog), vec![10, 11]);
    assert_eq!(
        late.history,
        Some(HistoryGap {
            after: Some(id(2)),
            through: Some(id(9))
        })
    );
}

#[test]
fn event_ids_are_ordered_and_written_as_seq_or_seq_dot_sub() {
    let producer = EventId::new(7, 0);
    let hub_after_it = EventId::new(7, 2);
    assert!(EventId::new(6, 9) < producer && producer < EventId::new(7, 1));
    assert!(hub_after_it < EventId::new(8, 0));
    assert_eq!(producer.to_string(), "7");
    assert_eq!(hub_after_it.to_string(), "7.2");
    assert_eq!("7".parse(), Ok(producer));
    assert_eq!("7.0".parse(), Ok(producer));
    assert_eq!("7.2".parse(), Ok(hub_after_it));
    for bad in [
        "",
        ".",
        "7.",
        ".2",
        "-1",
        "+7",
        "7.2.1",
        "7 ",
        "x",
        "99999999999999999999",
    ] {
        assert_eq!(bad.parse::<EventId>(), Err(EventIdParseError), "{bad:?}");
    }
}

fn producer_topic() -> ActiveSession {
    let topic = topic(ActiveSessionConfig::default());
    assert_eq!(
        topic.fix_numbering(Numbering::Producer),
        Numbering::Producer
    );
    topic
}

fn ids(events: &[Arc<EncodedEvent>]) -> Vec<String> {
    events.iter().map(|e| e.id().to_string()).collect()
}

#[test]
fn producer_topic_numbers_uploads_by_their_seq_and_hub_events_as_p_dot_k() {
    let topic = producer_topic();
    // The registration's status, before any upload: the store's first event.
    assert_eq!(topic.publish_as(1, event(100), 1).id().to_string(), "0.1");
    for seq in 1..=2 {
        let published = topic.publish_producer(seq, event(seq), 1).expect("published");
        assert_eq!(published.id(), id(seq));
    }
    // A hub event after upload 2, the store's 4th event.
    assert_eq!(topic.publish_as(4, event(101), 1).id().to_string(), "2.4");
    topic.publish_producer(3, event(3), 1).expect("published");

    assert_eq!(
        ids(&topic.subscribe(None).backlog),
        ["0.1", "1", "2", "2.4", "3"]
    );
    // A resume across the hub's event inside the ring delivers it once.
    assert_eq!(
        ids(&topic.subscribe(Some(id(1))).backlog),
        ["2", "2.4", "3"]
    );
    assert_eq!(
        ids(&topic.subscribe(Some(EventId::new(2, 4))).backlog),
        ["3"]
    );
    assert_eq!(topic.history_only(), None);
}

#[test]
fn a_retransmitted_upload_is_not_published_again() {
    let topic = producer_topic();
    let first = topic.publish_producer(1, event(1), 1).expect("published");
    topic.publish_producer(2, event(2), 1).expect("published");
    let again = topic.publish_producer(1, event(1), 1).expect("the ring's copy");
    assert!(Arc::ptr_eq(&first, &again));
    assert_eq!(topic.meta().events_published, 2);
    assert_eq!(ids(&topic.subscribe(None).backlog), ["1", "2"]);
}

#[tokio::test]
async fn increasing_producer_numbers_with_gaps_are_published() {
    // An uploader that numbers every frame (PTY data too): its agent
    // events' numbers increase with gaps.
    let topic = producer_topic();
    topic.publish_producer(3, event(3), 1).expect("published");
    let mut follower = topic.subscribe(Some(id(3)));
    topic.publish_producer(7, event(7), 1).expect("published past a gap");
    match follower.recv().await {
        Some(Delivery::Event(e)) => assert_eq!(e.id(), id(7)),
        other => panic!("expected event 7 live, got {other:?}"),
    }
    assert_eq!(
        topic.history_only(),
        None,
        "a gap is no reason to serve from history"
    );
    assert_eq!(ids(&topic.subscribe(None).backlog), ["3", "7"]);
    // A retransmission is still not published again.
    assert!(topic.publish_producer(5, event(5), 1).is_none());
    assert_eq!(topic.meta().events_published, 2);
}

#[test]
fn producer_frames_on_a_store_numbered_topic_turn_it_history_only() {
    let topic = topic(ActiveSessionConfig::default());
    topic.publish_as(1, event(1), 1);
    assert_eq!(topic.numbering(), Some(Numbering::Store));
    assert!(topic.publish_producer(1, event(1), 1).is_none());
    assert_eq!(topic.history_only(), Some(HistoryOnlyReason::SourceChanged));
    // The numbering never changes while the topic lives.
    assert_eq!(topic.fix_numbering(Numbering::Producer), Numbering::Store);
}

#[test]
fn a_producer_topic_entered_after_a_restart_names_its_earlier_events_as_history() {
    let topic = ActiveSession::new(
        ActiveSessionMeta::new(session("s1", SessionStatus::Running)),
        SEQ_UNKNOWN,
        ActiveSessionConfig::default(),
    );
    assert_eq!(
        topic.fix_numbering(Numbering::Producer),
        Numbering::Producer
    );
    // 56 uploads so far; the store holds 10 events (the hub's own among them).
    assert!(topic.sequence_producer_from(56, 10));
    let sub = topic.subscribe(Some(id(50)));
    assert_eq!(
        sub.history,
        Some(HistoryGap {
            after: Some(id(50)),
            through: Some(EventId::new(56, 10))
        })
    );
    assert!(!sub.cursor_ahead);
    // A client holding a hub event of before the restart is not ahead.
    assert!(!topic.subscribe(Some(EventId::new(56, 9))).cursor_ahead);

    assert_eq!(topic.publish_as(11, event(11), 1).id().to_string(), "56.11");
    assert_eq!(
        topic.publish_producer(57, event(57), 1).expect("published").id(),
        id(57)
    );
    let resumed = topic.subscribe(Some(EventId::new(56, 10)));
    assert_eq!(resumed.history, None);
    assert_eq!(ids(&resumed.backlog), ["56.11", "57"]);
}

#[tokio::test]
async fn a_restarted_producer_turns_its_topic_history_only() {
    let topic = producer_topic();
    topic.publish_producer(1, event(1), 1).expect("published");
    let mut follower = topic.subscribe(Some(id(1)));
    topic.producer_restarted();
    assert_eq!(
        topic.history_only(),
        Some(HistoryOnlyReason::ProducerRestarted)
    );
    assert!(matches!(
        follower.recv().await,
        Some(Delivery::Lagged { .. })
    ));
}

/// HHP-M5: a new recording generation (ingest's generation-change path,
/// `ingest_facts::generation_changed`) both invalidates the topic's ingest
/// facts and turns a producer-numbered topic history-only, since the new
/// generation's uploads number from 1 again; a store-numbered topic keeps
/// its ring.
#[tokio::test]
async fn a_generation_change_invalidates_the_facts_and_restarts_the_producer() {
    let producer = producer_topic();
    producer.publish_producer(1, event(1), 1).expect("published");
    let mut follower = producer.subscribe(Some(id(1)));
    let version = producer.ingest().version();
    crate::ingest_facts::generation_changed_on(&producer);
    assert!(
        !producer.ingest().still(version),
        "the facts were invalidated"
    );
    assert_eq!(producer.ingest().snapshot().1, None);
    assert_eq!(
        producer.history_only(),
        Some(HistoryOnlyReason::ProducerRestarted)
    );
    assert!(matches!(
        follower.recv().await,
        Some(Delivery::Lagged { .. })
    ));

    let store = topic(ActiveSessionConfig::default());
    assert_eq!(store.fix_numbering(Numbering::Store), Numbering::Store);
    store.publish_as(1, event(1), 1);
    let version = store.ingest().version();
    crate::ingest_facts::generation_changed_on(&store);
    assert!(!store.ingest().still(version), "the facts were invalidated");
    assert_eq!(
        store.history_only(),
        None,
        "a store-numbered topic keeps its ring"
    );
    assert_eq!(seqs(&store.subscribe(None).backlog), [1]);
}

#[tokio::test]
async fn the_eviction_task_sweeps_ended_topics() {
    let topics = Arc::new(ActiveSessions::new(ActiveSessionConfig {
        linger_after_end: Duration::ZERO,
        ..ActiveSessionConfig::default()
    }));
    let ended = topics.get_or_enter("ended", || {
        (
            ActiveSessionMeta::new(session("ended", SessionStatus::Running)),
            1,
        )
    });
    topics.get_or_enter("running", || {
        (
            ActiveSessionMeta::new(session("running", SessionStatus::Running)),
            1,
        )
    });
    ended.update_meta(|meta| Arc::make_mut(&mut meta.session).status = SessionStatus::Completed);

    let sweeper = topics.spawn_eviction(Duration::from_millis(10));
    let deadline = Instant::now() + Duration::from_secs(5);
    while topics.get("ended").is_some() {
        assert!(Instant::now() < deadline, "the ended topic was swept");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(topics.get("running").is_some(), "a running topic stays");
    sweeper.abort();
}

#[tokio::test]
async fn warmth_updates_reach_their_sessions_topic_only() {
    let topics = Arc::new(ActiveSessions::default());
    let a = topics.get_or_enter("a", || {
        (
            ActiveSessionMeta::new(session("a", SessionStatus::Running)),
            1,
        )
    });
    let b = topics.get_or_enter("b", || {
        (
            ActiveSessionMeta::new(session("b", SessionStatus::Running)),
            1,
        )
    });
    let (updates, _) = tokio::sync::broadcast::channel(16);
    let router = topics.spawn_warmth_router(updates.subscribe());
    let mut a_changes = a.watch_warmth();
    let b_changes = b.watch_warmth();

    let update = ah_rest_api_contract::SessionCacheWarmthEvent {
        session_id: "a".into(),
        cache_warmth: serde_json::from_value(serde_json::json!({
            "state": "warm",
            "confidence": "estimated",
        }))
        .expect("a warmth estimate"),
    };
    updates.send(update.clone()).expect("a router listens");
    tokio::time::timeout(Duration::from_secs(5), a_changes.changed())
        .await
        .expect("a's topic is told")
        .expect("open");
    assert_eq!(a_changes.borrow().as_deref(), Some(&update));
    assert!(
        !b_changes.has_changed().expect("open"),
        "b's topic is not woken"
    );
    router.abort();
}

/// The `count` of a `prevented_halts` publication.
fn halts_count(publication: Option<&SessionEvent>) -> Option<u64> {
    match publication? {
        SessionEvent::PreventedHalts(level) => Some(level.count),
        other => panic!("expected a prevented_halts publication, got {other:?}"),
    }
}

/// `specs/Prevented-Halts-Metric.md` PHM-AREQ1: the topic owns the session's
/// prevented-halts level. A topic holding the session from its first event
/// knows it (zero) and folds each event it publishes, carrying the level on
/// the events that change it; its subscription snapshots the level with the
/// ring. A topic entered mid-session knows it only once seeded with the
/// events before its next one (a seed that would not end where the topic
/// does is refused), and a renumbered topic forgets it.
#[test]
fn the_topic_folds_the_prevented_halts_level_and_is_seeded_when_entered_mid_session() {
    let stall = |ts| SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", ts);
    let restart = SessionEvent::dispatcher_restarted("camp-1", 1, 14);

    let from_start = topic(ActiveSessionConfig::default());
    assert!(from_start.knows_prevented_halts(), "nothing before event 1");
    assert_eq!(
        halts_count(from_start.subscribe(None).prevented_halts.as_ref()),
        Some(0)
    );
    assert_eq!(
        halts_count(from_start.publish(stall(1), 1).prevented_halts_after()),
        Some(1)
    );
    // A retried record of the same episode changes nothing.
    assert_eq!(
        from_start.publish(stall(2), 1).prevented_halts_after(),
        None
    );
    assert_eq!(
        from_start.publish(event(3), 1).prevented_halts_after(),
        None
    );
    let mid = from_start.subscribe(Some(id(1)));
    assert_eq!(seqs(&mid.backlog), vec![2, 3]);
    assert_eq!(halts_count(mid.prevented_halts.as_ref()), Some(1));
    assert_eq!(
        halts_count(from_start.prevented_halts_at(Some(id(3))).as_ref()),
        Some(1)
    );
    assert_eq!(
        from_start.prevented_halts_at(Some(id(2))),
        None,
        "not for a follower behind the topic's latest event"
    );

    // Entered mid-session, unsequenced: nothing is known until seeded.
    let entered = ActiveSession::new(
        ActiveSessionMeta::new(session("s1", SessionStatus::Running)),
        SEQ_UNKNOWN,
        ActiveSessionConfig::default(),
    );
    assert!(!entered.knows_prevented_halts());
    let history = [event(1), stall(2), stall(3), event(4)];
    let seed = || TopicPreventedHalts::of_history("s1", &history);
    assert!(entered.seed_prevented_halts(5, seed()));
    assert!(
        !entered.seed_prevented_halts(5, seed()),
        "a topic that knows its level keeps it"
    );
    assert_eq!(
        halts_count(entered.publish_as(5, restart.clone(), 1).prevented_halts_after()),
        Some(2)
    );
    let late = entered.subscribe(Some(id(4)));
    assert_eq!(seqs(&late.backlog), vec![5]);
    assert_eq!(halts_count(late.prevented_halts.as_ref()), Some(2));

    // A seed for another next event than the topic's is refused.
    let sequenced = ActiveSession::new(
        ActiveSessionMeta::new(session("s1", SessionStatus::Running)),
        6,
        ActiveSessionConfig::default(),
    );
    assert!(
        !sequenced.knows_prevented_halts(),
        "events 1..=5 are unknown to it"
    );
    assert_eq!(sequenced.subscribe(Some(id(5))).prevented_halts, None);
    assert!(!sequenced.seed_prevented_halts(5, seed()));
    assert!(sequenced.seed_prevented_halts(6, seed()));
    assert_eq!(
        halts_count(sequenced.subscribe(Some(id(5))).prevented_halts.as_ref()),
        Some(1)
    );

    // Renumbered: the topic missed events, so it forgets its level.
    sequenced.publish_as(6, event(6), 1);
    sequenced.publish_as(10, event(10), 1);
    assert!(!sequenced.knows_prevented_halts());
    assert_eq!(sequenced.subscribe(Some(id(10))).prevented_halts, None);
}
