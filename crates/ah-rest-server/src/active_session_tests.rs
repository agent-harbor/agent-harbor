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

fn session(id: &str, status: SessionStatus) -> Session {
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
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{id}"),
            events: format!("/api/v1/sessions/{id}/events"),
            logs: format!("/api/v1/sessions/{id}/logs"),
        },
        priority: Default::default(),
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
    assert_eq!(seqs(&t.subscribe(Some(0)).backlog), vec![3, 4, 5, 6]);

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
    let sub = t.subscribe(Some(3));
    assert_eq!(sub.history, None);
    assert_eq!(seqs(&sub.backlog), vec![4, 5]);
    assert_eq!(sub.last_seq(), Some(5));

    // Caught up: nothing to send.
    let sub = t.subscribe(Some(5));
    assert_eq!(sub.history, None);
    assert!(sub.backlog.is_empty());
    assert_eq!(sub.last_seq(), Some(5));

    // Older than the ring: the gap (after 1, before 3), then the ring.
    let sub = t.subscribe(Some(1));
    assert_eq!(
        sub.history,
        Some(HistoryGap {
            after: Some(1),
            before: Some(3)
        })
    );
    assert_eq!(seqs(&sub.backlog), vec![3, 4, 5]);

    // From the beginning.
    let sub = t.subscribe(None);
    assert_eq!(
        sub.history,
        Some(HistoryGap {
            after: None,
            before: Some(3)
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
            before: Some(100)
        })
    );
    assert!(sub.backlog.is_empty());
    assert_eq!(sub.last_seq(), Some(99));
    assert_eq!(t.publish(event(100), 1).seq(), 100);
    // A cursor already past the ring start needs no history.
    assert_eq!(t.subscribe(Some(99)).history, None);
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
    let mut early = t.subscribe(Some(10));
    assert_eq!(
        early.history,
        Some(HistoryGap {
            after: Some(10),
            before: None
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
    early.mark_delivered(41);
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
            before: Some(41)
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
    let mut sub = t.subscribe(Some(50));
    assert!(sub.cursor_ahead);
    assert_eq!(sub.history, None);
    assert!(sub.backlog.is_empty());
    assert_eq!(sub.last_seq(), Some(3));
    // Live events after the latest still arrive.
    t.publish(event(4), 1);
    let Some(Delivery::Event(e)) = sub.recv().await else {
        panic!("the live event arrives");
    };
    assert_eq!(e.seq(), 4);
    assert!(!t.subscribe(Some(4)).cursor_ahead);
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
    assert_eq!(seqs(&topic.subscribe(Some(4)).backlog), vec![5, 6]);
}

#[tokio::test]
async fn publish_as_renumbers_a_topic_the_store_disagrees_with() {
    let topic = topic(ActiveSessionConfig::default());
    topic.publish(event(1), 1);
    topic.publish(event(2), 1);
    let mut follower = topic.subscribe(Some(2));
    let renumbers = topic_renumbers_total();

    // The store says this is its 10th event: the topic missed some.
    assert_eq!(topic.publish_as(10, event(10), 1).seq(), 10);
    assert_eq!(topic_renumbers_total(), renumbers + 1);
    // The follower's cursor came from the old numbering: it is told it
    // lagged, and then follows the new numbering.
    assert!(matches!(
        follower.recv().await,
        Some(Delivery::Lagged { after: Some(2) })
    ));
    topic.publish_as(11, event(11), 1);
    match follower.recv().await {
        Some(Delivery::Event(e)) => assert_eq!(e.seq(), 11),
        other => panic!("expected event 11, got {other:?}"),
    }
    // The ring holds only the new numbering; a subscriber from before it
    // reads the rest from history.
    let late = topic.subscribe(Some(2));
    assert_eq!(seqs(&late.backlog), vec![10, 11]);
    assert_eq!(
        late.history,
        Some(HistoryGap {
            after: Some(2),
            before: Some(10)
        })
    );
}
