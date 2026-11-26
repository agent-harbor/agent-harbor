// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the topic-served event stream (HHP-M4): resume by id from the
//! ring and from history, the `lagged` handover, and the `?kinds=` filter.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_rest_api_contract::{SessionLogLevel, SessionStatus};
use futures::StreamExt as _;

use super::*;
use crate::active_session::tests::session;
use crate::active_session::{ActiveSessionConfig, ActiveSessionMeta, SEQ_UNKNOWN};

const WAIT: Duration = Duration::from_secs(5);

fn log(n: u64) -> SessionEvent {
    SessionEvent::log(SessionLogLevel::Info, format!("line {n}"), None, n)
}

fn status(n: u64) -> SessionEvent {
    SessionEvent::status(SessionStatus::Running, n)
}

fn topic(config: ActiveSessionConfig) -> Arc<ActiveSession> {
    Arc::new(ActiveSession::new(
        ActiveSessionMeta::new(session("s1", SessionStatus::Running)),
        1,
        config,
    ))
}

/// A history reader serving `events` (the store's, at positions 1..) and
/// counting its reads.
fn history_of(events: Vec<SessionEvent>) -> (HistoryReader, Arc<AtomicUsize>) {
    history_with_ids((1..).map(EventId::from).zip(events).collect())
}

/// A history reader serving `events` at their ids, counting its reads.
fn history_with_ids(events: Vec<(EventId, SessionEvent)>) -> (HistoryReader, Arc<AtomicUsize>) {
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    let reader: HistoryReader = Arc::new(move |_, _| {
        counted.fetch_add(1, Ordering::SeqCst);
        let events = events.clone();
        Box::pin(async move { Some(events) })
    });
    (reader, reads)
}

/// A position reader that places nothing (the tests that do not switch).
fn no_positions() -> PositionReader {
    Arc::new(|_, _, _| Box::pin(async { None }))
}

fn cursor(after: Option<u64>, kinds: Option<&str>) -> StreamCursor {
    StreamCursor {
        after: after.map(EventId::from),
        kinds: kinds.map(|k| Arc::new(EventKinds::parse(k).expect("kinds"))),
    }
}

async fn follow(
    topic: &Arc<ActiveSession>,
    history: &HistoryReader,
    cursor: StreamCursor,
) -> futures::stream::BoxStream<'static, Frame> {
    follow_topic(
        Arc::clone(topic),
        Arc::clone(history),
        no_positions(),
        cursor,
        RedactionPolicy::None,
    )
    .await
    .expect("the topic serves the stream")
}

async fn next(stream: &mut futures::stream::BoxStream<'static, Frame>) -> Frame {
    tokio::time::timeout(WAIT, stream.next())
        .await
        .expect("a frame within the wait")
        .expect("the stream is open")
}

/// The ids of the next `n` session frames (a `lagged` frame is "lagged").
async fn ids(stream: &mut futures::stream::BoxStream<'static, Frame>, n: usize) -> Vec<String> {
    let mut ids = Vec::new();
    while ids.len() < n {
        ids.push(match next(stream).await {
            Frame::Session { id, .. } => id.to_string(),
            Frame::Lagged { .. } => "lagged".to_string(),
        });
    }
    ids
}

fn strings(values: impl IntoIterator<Item = u64>) -> Vec<String> {
    values.into_iter().map(|n| n.to_string()).collect()
}

#[tokio::test]
async fn reconnect_with_last_event_id_is_served_from_the_ring() {
    let topic = topic(ActiveSessionConfig::default());
    let events: Vec<_> = (1..=6).map(log).collect();
    for (seq, event) in (1..).zip(&events) {
        topic.publish_as(seq, event.clone(), 1);
    }
    let (history, reads) = history_of(events);

    let mut resumed = follow(&topic, &history, cursor(Some(3), None)).await;
    assert_eq!(
        ids(&mut resumed, 3).await,
        strings(4..=6),
        "exactly the missed events"
    );
    topic.publish_as(7, log(7), 1);
    assert_eq!(
        ids(&mut resumed, 1).await,
        strings([7]),
        "then live, no duplicate"
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0, "no history read");
}

#[tokio::test]
async fn a_cursor_older_than_the_ring_reads_history_once_and_hands_over_without_a_gap() {
    let topic = topic(ActiveSessionConfig {
        ring_max_events: 3,
        ..Default::default()
    });
    let events: Vec<_> = (1..=10).map(log).collect();
    for (seq, event) in (1..).zip(&events) {
        topic.publish_as(seq, event.clone(), 1);
    }
    let (history, reads) = history_of(events);

    let mut resumed = follow(&topic, &history, cursor(Some(2), None)).await;
    assert_eq!(ids(&mut resumed, 8).await, strings(3..=10));
    topic.publish_as(11, log(11), 1);
    assert_eq!(ids(&mut resumed, 1).await, strings([11]));
    assert_eq!(
        reads.load(Ordering::SeqCst),
        1,
        "history read once, for the gap"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_consumer_is_told_lagged_and_does_not_stall_others() {
    let topic = topic(ActiveSessionConfig {
        channel_capacity: 4,
        ..Default::default()
    });
    let (history, _) = history_of(Vec::new());
    let mut fast = follow(&topic, &history, cursor(None, None)).await;
    let mut slow = follow(&topic, &history, cursor(None, None)).await;

    let mut worst = Duration::ZERO;
    for seq in 1..=40 {
        let started = Instant::now();
        // The publisher never waits: publishing does not await anything.
        topic.publish_as(seq, log(seq), 1);
        assert_eq!(ids(&mut fast, 1).await, strings([seq]));
        worst = worst.max(started.elapsed());
    }
    assert!(
        worst < Duration::from_millis(20),
        "the fast follower's worst latency was {worst:?}"
    );

    // The slow follower read nothing while 40 events went by its channel of 4.
    match next(&mut slow).await {
        Frame::Lagged { after, .. } => assert_eq!(after, None, "it had received nothing"),
        other => panic!("expected the slow follower to be told it lagged, got {other:?}"),
    }
    // It resumes from the ring: every event once, in order.
    assert_eq!(ids(&mut slow, 40).await, strings(1..=40));
}

#[tokio::test]
async fn a_filtered_stream_resumes_strictly_after_its_id_across_skipped_events() {
    let topic = topic(ActiveSessionConfig::default());
    let events = vec![log(1), status(2), log(3), status(4), log(5)];
    for (seq, event) in (1..).zip(&events) {
        topic.publish_as(seq, event.clone(), 1);
    }
    let (history, _) = history_of(events);
    let mut logs = follow(&topic, &history, cursor(None, Some("log"))).await;
    assert_eq!(ids(&mut logs, 3).await, strings([1, 3, 5]));

    // A reconnect after the second log line: the skipped status 4 is not
    // replayed, and the next log line is not lost.
    let mut resumed = follow(&topic, &history, cursor(Some(3), Some("log"))).await;
    topic.publish_as(6, status(6), 1);
    topic.publish_as(7, log(7), 1);
    assert_eq!(ids(&mut resumed, 2).await, strings([5, 7]));
}

#[tokio::test]
async fn a_filtered_stream_resumes_strictly_after_its_id_across_a_lag() {
    let topic = topic(ActiveSessionConfig {
        channel_capacity: 2,
        ..Default::default()
    });
    let (history, _) = history_of(Vec::new());
    let mut logs = follow(&topic, &history, cursor(None, Some("log"))).await;
    topic.publish_as(1, log(1), 1);
    assert_eq!(ids(&mut logs, 1).await, strings([1]));
    for seq in 2..=12 {
        let event = if seq % 2 == 0 { status(seq) } else { log(seq) };
        topic.publish_as(seq, event, 1);
    }
    match next(&mut logs).await {
        // The last id the stream passed: 1 (nothing after it reached it).
        Frame::Lagged { after, .. } => assert_eq!(after, Some(EventId::from(1))),
        other => panic!("expected lagged, got {other:?}"),
    }
    assert_eq!(
        ids(&mut logs, 5).await,
        strings([3, 5, 7, 9, 11]),
        "each kept event once"
    );
}

#[tokio::test]
async fn event_is_serialized_once_for_many_subscribers() {
    let topic = topic(ActiveSessionConfig::default());
    let (history, _) = history_of(Vec::new());
    let mut followers = Vec::new();
    for _ in 0..50 {
        followers.push(follow(&topic, &history, cursor(None, None)).await);
    }
    let before = crate::active_session::frame_encodings_total();
    topic.publish_as(1, log(1), 1);
    let mut data = None;
    for follower in &mut followers {
        match next(follower).await {
            Frame::Session { id, data: bytes } => {
                assert_eq!(id, EventId::from(1));
                assert!(data.get_or_insert(bytes.clone()) == &bytes);
            }
            other => panic!("expected the event, got {other:?}"),
        }
    }
    assert_eq!(crate::active_session::frame_encodings_total() - before, 1);
}

#[tokio::test]
async fn a_producer_topic_hands_over_from_history_to_live_without_a_gap_or_duplicate() {
    // A direct session entered after a restart: 56 uploads and the hub's
    // own event 10 (after upload 56) are in its log, not its ring.
    let producer = Arc::new(ActiveSession::new(
        ActiveSessionMeta::new(session("s2", SessionStatus::Running)),
        SEQ_UNKNOWN,
        ActiveSessionConfig::default(),
    ));
    producer.fix_numbering(Numbering::Producer);
    producer.sequence_producer_from(56, 10);
    let mut logged: Vec<_> = (1..=56).map(|n| (EventId::from(n), log(n))).collect();
    logged.push((EventId::new(56, 10), status(100)));
    let (history, reads) = history_with_ids(logged);

    // A follower holding upload 54 reconnects; then upload 57 and a hub event.
    let mut resumed = follow(&producer, &history, cursor(Some(54), None)).await;
    assert_eq!(
        ids(&mut resumed, 3).await,
        ["55", "56", "56.10"],
        "from history, by producer ids"
    );
    producer.publish_producer(57, log(57), 1);
    producer.publish_as(11, status(101), 1);
    assert_eq!(
        ids(&mut resumed, 2).await,
        ["57", "57.11"],
        "then live, numbered alike"
    );
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    // A follower holding the hub's event resumes strictly after it.
    let mut after_hub = follow(
        &producer,
        &history,
        StreamCursor {
            after: Some(EventId::new(56, 10)),
            kinds: None,
        },
    )
    .await;
    assert_eq!(ids(&mut after_hub, 2).await, ["57", "57.11"]);
}

#[tokio::test]
async fn a_history_only_topic_is_left_to_the_legacy_stream() {
    let (history, reads) = history_of(Vec::new());
    let gapped = topic(ActiveSessionConfig::default());
    gapped.fix_numbering(Numbering::Producer);
    gapped.publish_producer(1, log(1), 1);
    // A restarted producer (a new recording generation) leaves the topic
    // history-only (a gap no longer does, HHP-M4 2b.1).
    gapped.producer_restarted();
    assert!(
        follow_topic(
            gapped,
            history,
            no_positions(),
            cursor(None, None),
            RedactionPolicy::None
        )
        .await
        .is_none()
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[test]
fn a_direct_sessions_history_gives_uploads_their_event_idx_and_hub_events_p_dot_k() {
    let hub = status(100);
    let anchored = crate::models::with_stream_anchor(serde_json::to_string(&hub).unwrap(), 2);
    let before_topics = serde_json::to_string(&status(99)).unwrap();
    let rows = vec![(1, before_topics), (5, anchored)];
    // The recording: uploads 1..=3, and the hub's mirror of its event,
    // numbered by the hub's own count (which repeats upload 1's number).
    let recorded = vec![(1, log(1)), (2, log(2)), (1, hub.clone()), (3, log(3))];
    let history = assemble_producer_history(rows, recorded);
    let ids: Vec<String> = history.iter().map(|(id, _)| id.to_string()).collect();
    assert_eq!(ids, ["0.1", "1", "2", "2.5", "3"], "the mirror is dropped");
    assert_eq!(history[3].1, hub);
}

#[test]
fn the_cursor_takes_from_then_after_then_last_event_id_and_the_kinds_filter() {
    let parsed = parse_stream_cursor(Some("7"), Some("3"), Some("2"), None).expect("cursor");
    assert_eq!(parsed.after, Some(EventId::from(7)));
    let parsed = parse_stream_cursor(None, Some("3.2"), Some("2"), None).expect("cursor");
    assert_eq!(parsed.after, Some(EventId::new(3, 2)));
    let parsed = parse_stream_cursor(None, None, Some("2"), None).expect("cursor");
    assert_eq!(parsed.after, Some(EventId::from(2)));
    // An explicit malformed query cursor starts from the first event, and so
    // does 0, as positional cursors did.
    assert_eq!(
        parse_stream_cursor(None, Some("x"), Some("5"), None).expect("cursor").after,
        None
    );
    assert_eq!(
        parse_stream_cursor(Some("0"), None, None, None).expect("cursor").after,
        None
    );

    let usage = parse_stream_cursor(None, None, None, Some("llm_usage, status")).expect("kinds");
    assert!(usage.keeps(&status(1)) && !usage.keeps(&log(1)) && usage.keeps_usage());
    let error =
        parse_stream_cursor(None, None, None, Some("llm_usage,nope")).expect_err("unknown kind");
    assert!(
        error.contains("nope") && error.contains("llm_usage") && error.contains("status"),
        "{error}"
    );
    assert!(
        parse_stream_cursor(None, None, None, Some(" , ")).is_err(),
        "an empty list"
    );
}

#[test]
fn the_kinds_are_the_wire_type_names() {
    let kinds = session_event_kinds();
    for name in ["status", "log", "llm_usage", "session_started", "tool_use"] {
        assert!(kinds.contains(&name), "{name} in {kinds:?}");
    }
    for event in [log(1), status(1)] {
        let wire = serde_json::to_value(&event).expect("json")["type"]
            .as_str()
            .expect("type")
            .to_string();
        assert_eq!(
            crate::gateway_event_ingest::session_event_kind(&event),
            wire
        );
        assert!(kinds.contains(&wire.as_str()));
    }
}

#[tokio::test]
async fn a_history_the_topic_cannot_number_turns_the_topic_history_only() {
    // A recorded session entered by its first follower: its history holds
    // uploads the store did not number, so the reader cannot give ids.
    let recorded = Arc::new(ActiveSession::new(
        ActiveSessionMeta::new(session("s3", SessionStatus::Running)),
        SEQ_UNKNOWN,
        ActiveSessionConfig::default(),
    ));
    recorded.fix_numbering(Numbering::Store);
    let unnumbered: HistoryReader = Arc::new(|_, _| Box::pin(async { None }));
    assert!(
        follow_topic(
            Arc::clone(&recorded),
            unnumbered,
            no_positions(),
            cursor(None, None),
            RedactionPolicy::None
        )
        .await
        .is_none()
    );
    assert_eq!(
        recorded.history_only(),
        Some(HistoryOnlyReason::SourceChanged)
    );
}

#[test]
fn the_legacy_position_of_a_topic_event_walks_both_histories_in_step() {
    // The store's events 1..=3; the merged history interleaves two uploads.
    let numbered: Vec<_> = (1..=3).map(|n| (EventId::from(n), log(n))).collect();
    let merged = vec![log(1), status(90), log(2), status(91), log(3)];
    assert_eq!(
        legacy_position(&numbered, &merged, EventId::from(2)),
        Some(EventId::from(3))
    );
    assert_eq!(
        legacy_position(&numbered, &merged, EventId::from(3)),
        Some(EventId::from(5))
    );
    assert_eq!(
        legacy_position(&numbered, &merged, EventId::new(1, 4)),
        Some(EventId::from(1))
    );
    assert_eq!(legacy_position(&numbered, &[], EventId::from(1)), None);
}
