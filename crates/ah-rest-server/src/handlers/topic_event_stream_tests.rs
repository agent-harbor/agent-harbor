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
    let (reader, reads, _) = counted_history(events);
    (reader, reads)
}

/// A history reader serving `events` at their ids a page at a time, as a
/// source that reads ranges does: it counts its reads and the events it
/// read (HHP-M6).
fn counted_history(
    events: Vec<(EventId, SessionEvent)>,
) -> (HistoryReader, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let reads = Arc::new(AtomicUsize::new(0));
    let decoded = Arc::new(AtomicUsize::new(0));
    let (counted_reads, counted_events) = (Arc::clone(&reads), Arc::clone(&decoded));
    let events = Arc::new(events);
    let reader: HistoryReader = Arc::new(move |_, _, range| {
        counted_reads.fetch_add(1, Ordering::SeqCst);
        let page = page_of(&events, range);
        counted_events.fetch_add(page.events.len(), Ordering::SeqCst);
        Box::pin(async move { Some(page) })
    });
    (reader, reads, decoded)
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

/// A direct session's topic entered after a restart, sequenced from an
/// upload mark (50) that trails its log (uploads 1..=80): what a restart
/// finds when the mark was persisted before the last uploads were.
fn topic_behind_its_log() -> (Arc<ActiveSession>, HistoryReader) {
    let producer = Arc::new(ActiveSession::new(
        ActiveSessionMeta::new(session("s-mark", SessionStatus::Running)),
        SEQ_UNKNOWN,
        ActiveSessionConfig::default(),
    ));
    producer.fix_numbering(Numbering::Producer);
    producer.sequence_producer_from(50, 0);
    let logged: Vec<_> = (1..=80).map(|n| (EventId::from(n), log(n))).collect();
    let (history, _) = history_with_ids(logged);
    (producer, history)
}

fn cursor_ahead_count(outcome: &str) -> u64 {
    ah_hub_metrics::hub().event_stream_cursor_ahead_total.with(&[outcome]).get()
}

/// REST-Service/API.md, "Resume by id" (hotfix hff26): after a restart, a
/// follower naming an id past the upload mark its session's topic was
/// sequenced from is resumed at that id, not replayed. Production
/// 2026-12-06: every such stream replayed its session from the start, 2.7 to
/// 10 million events, 35 to 54 minutes each.
///
/// Revert check: the catch-up re-subscribes from the start for a cursor past
/// the mark ("a follower ahead of the restart's mark is not replayed").
#[tokio::test]
async fn a_follower_past_a_restarts_upload_mark_resumes_at_its_id() {
    let (producer, history) = topic_behind_its_log();
    let resumed_before = cursor_ahead_count("resumed");

    let mut resumed = follow(&producer, &history, cursor(Some(70), None)).await;
    assert_eq!(
        ids(&mut resumed, 10).await,
        strings(71..=80),
        "a follower ahead of the restart's mark is not replayed"
    );
    producer.publish_producer(81, log(81), 1);
    assert_eq!(ids(&mut resumed, 1).await, strings([81]), "then live, once");
    assert!(
        cursor_ahead_count("resumed") > resumed_before,
        "counted as resumed"
    );
}

/// "Resume by id" (hff26): an id past everything the session holds (the
/// recording's last event and every event published) is clamped to the
/// latest: a `lagged` frame names it and the live events after it arrive.
/// The stream never waits for an id that does not come.
///
/// Revert check: the clamp removed, the follower's id kept ("a follower
/// genuinely ahead is clamped to the latest").
#[tokio::test]
async fn a_follower_past_everything_the_session_holds_is_clamped_to_the_latest() {
    let (producer, history) = topic_behind_its_log();
    let clamped_before = cursor_ahead_count("clamped");

    let mut clamped = follow(&producer, &history, cursor(Some(500), None)).await;
    producer.publish_producer(81, log(81), 1);
    let first = tokio::time::timeout(WAIT, clamped.next()).await;
    assert!(
        matches!(
            first,
            Ok(Some(Frame::Lagged { after: Some(after), .. })) if after == EventId::from(80)
        ),
        "a follower genuinely ahead is clamped to the latest"
    );
    assert_eq!(ids(&mut clamped, 1).await, strings([81]), "then live");
    assert!(
        cursor_ahead_count("clamped") > clamped_before,
        "counted as clamped"
    );
}

/// "Resume by id" (hff26): one history read that fails ends the stream that
/// read it, after a `lagged` frame naming its last id, and leaves the topic
/// serving its followers: the next stream of the session reads its gap.
/// Before, it turned the topic history-only for its life.
///
/// Revert check: a failed read turns the topic history-only ("one failed
/// history read does not turn the topic history-only").
#[tokio::test]
async fn one_failed_history_read_ends_only_its_stream() {
    let topic = topic(ActiveSessionConfig {
        ring_max_events: 3,
        ..Default::default()
    });
    let events: Vec<_> = (1..=10).map(log).collect();
    for (seq, event) in (1..).zip(&events) {
        topic.publish_as(seq, event.clone(), 1);
    }
    let numbered: Arc<Vec<_>> = Arc::new((1..).map(EventId::from).zip(events).collect());
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    // The first read fails; later ones are served.
    let history: HistoryReader = Arc::new(move |_, _, range| {
        let call = counted.fetch_add(1, Ordering::SeqCst);
        let page = (call > 0).then(|| page_of(&numbered, range));
        Box::pin(async move { page })
    });

    let failed = follow_topic(
        Arc::clone(&topic),
        Arc::clone(&history),
        no_positions(),
        cursor(Some(2), None),
        RedactionPolicy::None,
    )
    .await;
    assert!(
        topic.history_only().is_none(),
        "one failed history read does not turn the topic history-only"
    );
    let mut failed = failed.expect("the failed read's stream is served, to end it");
    assert!(
        matches!(next(&mut failed).await, Frame::Lagged { after: Some(after), .. } if after == EventId::from(2)),
        "the failed stream names the last id it passed"
    );
    assert!(
        tokio::time::timeout(WAIT, failed.next()).await.expect("ends").is_none(),
        "and ends, for its client to reconnect"
    );
    // HF-catch-up-queue: the stream reads its first page itself, so the
    // failed read has happened only now.
    assert!(
        topic.history_only().is_none(),
        "one failed history read does not turn the topic history-only"
    );

    let mut next_stream = follow(&topic, &history, cursor(Some(2), None)).await;
    assert_eq!(ids(&mut next_stream, 8).await, strings(3..=10));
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

/// A topic entered after a restart: it knows the session's next seq
/// (10,001) and holds no event, so its ring covers no cursor.
fn cold_topic_of_10k() -> (Arc<ActiveSession>, Vec<(EventId, SessionEvent)>) {
    let topic = Arc::new(ActiveSession::new(
        ActiveSessionMeta::new(session("s10k", SessionStatus::Running)),
        10_001,
        ActiveSessionConfig::default(),
    ));
    let history = (1..=10_000).map(|n| (EventId::from(n), log(n))).collect();
    (topic, history)
}

/// HHP-M6: a reconnect to a cold ring with its cursor at 9,900 of a 10,000
/// event session reads the 100 events after its cursor, not the session,
/// and hands over to live events with no gap and no duplicate.
///
/// @tag ah-rest-server
/// @tag performance
/// @tag unit
#[tokio::test]
async fn a_cursor_reconnect_to_a_cold_ring_reads_only_the_events_after_it() {
    let (topic, events) = cold_topic_of_10k();
    let (history, _, decoded) = counted_history(events);
    let mut resumed = follow(&topic, &history, cursor(Some(9_900), None)).await;
    assert_eq!(ids(&mut resumed, 100).await, strings(9_901..=10_000));
    topic.publish_as(10_001, log(10_001), 1);
    assert_eq!(ids(&mut resumed, 1).await, strings([10_001]));
    assert_eq!(
        decoded.load(Ordering::SeqCst),
        100,
        "the events after the cursor, not the history"
    );
}

/// HHP-M6: a follow from the start of a cold 10,000-event session still
/// replays all of it, in pages: its first frame costs one page, each page is
/// read when the one before was taken, every event is read once, and the
/// handover to live events has no gap and no duplicate.
///
/// @tag ah-rest-server
/// @tag performance
/// @tag unit
#[tokio::test]
async fn a_follow_from_the_start_replays_the_session_in_pages() {
    let (topic, events) = cold_topic_of_10k();
    let (history, reads, decoded) = counted_history(events);
    let mut replay = follow(&topic, &history, cursor(None, None)).await;
    assert_eq!(ids(&mut replay, 1).await, strings([1]));
    assert!(
        decoded.load(Ordering::SeqCst) <= HISTORY_PAGE,
        "the first frame costs one page, not {} events",
        decoded.load(Ordering::SeqCst)
    );
    assert_eq!(ids(&mut replay, 9_999).await, strings(2..=10_000));
    topic.publish_as(10_001, log(10_001), 1);
    assert_eq!(ids(&mut replay, 1).await, strings([10_001]));
    assert_eq!(
        decoded.load(Ordering::SeqCst),
        10_000,
        "every event read once"
    );
    assert_eq!(
        reads.load(Ordering::SeqCst),
        10_000_usize.div_ceil(HISTORY_PAGE)
    );
}

/// The pages of a history: in order, at most `limit` each, bounded by
/// `through`, with `more` until the range's last.
#[test]
fn a_history_page_holds_the_range_in_order_and_says_whether_more_follow() {
    let history: Vec<_> = (1..=10).map(|n| (EventId::from(n), log(n))).collect();
    let page = |after: Option<u64>, through: Option<u64>, limit| {
        let page = page_of(
            &history,
            HistoryRange {
                after: after.map(EventId::from),
                through: through.map(EventId::from),
                limit,
                high_water: None,
            },
        );
        let ids: Vec<u64> = page.events.iter().map(|(id, _)| id.seq).collect();
        (ids, page.more)
    };
    assert_eq!(page(None, None, 4), (vec![1, 2, 3, 4], true));
    assert_eq!(page(Some(4), None, 4), (vec![5, 6, 7, 8], true));
    assert_eq!(page(Some(8), None, 4), (vec![9, 10], false));
    assert_eq!(page(Some(2), Some(6), 4), (vec![3, 4, 5, 6], false));
    assert_eq!(page(Some(2), Some(7), 4), (vec![3, 4, 5, 6], true));
    assert_eq!(page(Some(10), None, 4), (vec![], false));
}

/// HHP-M6: a store-numbered gap is paged from the store's key only when the
/// recording's current summary counts exactly the topic's high-water seq of
/// events; more is uploads (history-only); fewer (a mirror write that failed
/// in the middle of a 10,000-event session), a summary behind the file, a
/// store without payloads, or anything unknown reads the whole history.
#[test]
fn a_store_gap_is_ranged_only_when_the_recording_counts_exactly_the_topics_events() {
    let current = GapEvidence {
        pages: true,
        high_water: Some(10_000),
        recording_len: Some(4_096),
        folded: Some((4_096, 10_000)),
    };
    assert_eq!(gap_source_of(current), GapSource::Ranged);
    assert_eq!(
        gap_source_of(GapEvidence {
            folded: Some((4_096, 10_003)),
            ..current
        }),
        GapSource::Unnumbered,
        "uploads the store did not number"
    );
    assert_eq!(
        gap_source_of(GapEvidence {
            folded: Some((4_096, 9_999)),
            ..current
        }),
        GapSource::Whole,
        "a mirror write failed mid-session: the count is short"
    );
    assert_eq!(
        gap_source_of(GapEvidence {
            recording_len: Some(4_200),
            ..current
        }),
        GapSource::Whole,
        "the summary is behind the file"
    );
    assert_eq!(
        gap_source_of(GapEvidence {
            pages: false,
            ..current
        }),
        GapSource::Whole
    );
    assert_eq!(
        gap_source_of(GapEvidence {
            high_water: None,
            ..current
        }),
        GapSource::Whole
    );
    assert_eq!(
        gap_source_of(GapEvidence {
            recording_len: None,
            ..current
        }),
        GapSource::Whole
    );
    assert_eq!(
        gap_source_of(GapEvidence {
            folded: None,
            ..current
        }),
        GapSource::Whole
    );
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
    let unnumbered: HistoryReader = Arc::new(|_, _, _| {
        Box::pin(async {
            Some(HistoryPage {
                unnumbered: true,
                ..HistoryPage::default()
            })
        })
    });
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
    assert_eq!(recorded.history_only(), Some(HistoryOnlyReason::Unnumbered));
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

/// HF-sse-body: the events of the large session the stall test streams.
const LARGE_HISTORY: u64 = 20_000;

/// The longest a single poll may hold the async worker (HF-sse-body). With
/// the fix a poll is well under it, though a loaded host (a combined gate
/// run at load ~45) measured 78 ms once; the whole read inline, the defect,
/// measured 136 ms on 20,000 events.
const MAX_HOLD: Duration = Duration::from_millis(100);

/// A hub over a file database whose session store keeps topics, with a
/// session of [`LARGE_HISTORY`] durable events and a topic for it that has
/// published nothing (so a follower's gap is the whole history, read whole).
async fn large_session_state(dir: &std::path::Path, id: &str) -> AppState {
    let deps =
        crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
            .await
            .expect("mock dependencies");
    let mut state = deps.into_state();
    let url = format!("sqlite:{}", dir.join("hub.sqlite").display());
    state.db = Arc::new(
        ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("a file database"),
    );
    state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
        &state.db,
    )));
    store_rows(&state, id, (1..=LARGE_HISTORY).map(|n| (n, log(n)))).await;
    state
        .session_store
        .active_sessions()
        .expect("the store keeps topics")
        .get_or_enter(id, || {
            (
                ActiveSessionMeta::new(session(id, SessionStatus::Running)),
                SEQ_UNKNOWN,
            )
        });
    state
}

/// The longest any poll held the runtime's only worker while `work` ran on
/// it: a 5 ms ticker on the same worker measures how late it wakes.
async fn longest_hold<T: Send + 'static>(
    work: impl std::future::Future<Output = T> + Send + 'static,
) -> (T, Duration) {
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ticker = tokio::spawn({
        let done = Arc::clone(&done);
        async move {
            let mut worst = Duration::ZERO;
            while !done.load(Ordering::Relaxed) {
                let asleep = Instant::now();
                tokio::time::sleep(Duration::from_millis(5)).await;
                worst = worst.max(asleep.elapsed().saturating_sub(Duration::from_millis(5)));
            }
            worst
        }
    });
    // Spawned, so it runs on the worker (the test's own future does not).
    let result = tokio::spawn(work).await.expect("the work");
    done.store(true, Ordering::Relaxed);
    (result, ticker.await.expect("the ticker"))
}

/// HF-sse-body: a follower whose gap is a large session's whole history (a
/// source read whole, as a direct session's always is) catches up from it,
/// and a lag that cannot resume places its id in the legacy numbering from
/// it, without any single poll holding the async worker for more than
/// [`MAX_HOLD`]: the read and its decode, merge and numbering run on the
/// blocking pool. Production 0.6.18: such polls held a worker 7-35 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn reading_a_large_history_whole_never_holds_the_async_worker() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "hf-sse-body-large";
    let state = large_session_state(tmp.path(), id).await;

    let follow_state = state.clone();
    let (received, held) = longest_hold(async move {
        let streams = topic_event_stream(
            &follow_state,
            id,
            StreamCursor::default(),
            RedactionPolicy::None,
        )
        .await
        .expect("the session is served from its topic");
        let mut timeline = streams.timeline;
        let mut received = 0u64;
        while received < LARGE_HISTORY {
            match tokio::time::timeout(Duration::from_secs(120), timeline.next()).await {
                Ok(Some(Ok(_))) => {
                    received += 1;
                    // A response body hands each frame to the connection,
                    // whose write yields; the stall measured is the
                    // stream's own, not this loop's.
                    tokio::task::yield_now().await;
                }
                other => panic!("the catch-up ended early after {received}: {other:?}"),
            }
        }
        received
    })
    .await;
    assert_eq!(
        received, LARGE_HISTORY,
        "the whole history is replayed, in order"
    );
    assert!(
        held < MAX_HOLD,
        "a catch-up poll held the async worker for {held:?}"
    );

    let positions = state_positions(&state);
    let (position, held) = longest_hold(async move {
        positions(
            id.to_string(),
            Numbering::Store,
            EventId::from(LARGE_HISTORY - 1),
        )
        .await
    })
    .await;
    assert_eq!(
        position,
        Some(EventId::from(LARGE_HISTORY - 1)),
        "the same legacy position"
    );
    assert!(
        held < MAX_HOLD,
        "placing a lag in the legacy numbering held the worker for {held:?}"
    );
}

/// HF-sse-resume: the stored events of the large session the resume gate
/// follows (production: ~250k events re-read whole on every lag).
const RESUME_HISTORY: u64 = 250_000;
/// The events published while its follower does not read: more than the
/// topic's channel and ring hold, so the follower lags past the ring.
const RESUME_MISSED: u64 = 3_000;
/// The ring budget each published event takes in the gate, so the ring
/// (4 MiB) keeps about 2,000 of them.
const RESUME_EVENT_BYTES: usize = 2_048;

/// Store `events` for `id` as rows `seq` (one transaction).
async fn store_rows(
    state: &AppState,
    id: &str,
    events: impl IntoIterator<Item = (u64, SessionEvent)>,
) {
    let mut tx = state.db.pool().begin().await.expect("a transaction");
    for (seq, event) in events {
        let (kind, payload) =
            ah_rest_api_contract::durable_session_event(&event).expect("a durable event");
        sqlx::query(
            "INSERT INTO session_events (session_id, seq, kind, payload, created_at) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(i64::try_from(seq).expect("a seq"))
        .bind(kind)
        .bind(payload)
        .bind("2026-12-01T00:00:00Z")
        .execute(&mut *tx)
        .await
        .expect("an event row");
    }
    tx.commit().await.expect("commit");
}

/// HF-sse-resume: a follower of a 250,000-event store-numbered session that
/// lags past the topic's ring resumes from the store at its cursor: it reads
/// about the events it missed (plus a page), never the whole history, and
/// still gets every event once, in order. Production 0.6.18: each such lag
/// re-read ~250k events whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lagged_follower_resumes_from_the_store_at_its_cursor() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "hf-sse-resume-large";
    let deps =
        crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
            .await
            .expect("mock dependencies");
    let mut state = deps.into_state();
    let url = format!("sqlite:{}", tmp.path().join("hub.sqlite").display());
    state.db = Arc::new(
        ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("a file database"),
    );
    state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
        &state.db,
    )));
    store_rows(&state, id, (1..=RESUME_HISTORY).map(|n| (n, log(n)))).await;

    // A topic sequenced at the stored history's end, and a follower caught
    // up to it: its catch-up reads nothing.
    let topic = state
        .session_store
        .active_sessions()
        .expect("the store keeps topics")
        .get_or_enter(id, || {
            (
                ActiveSessionMeta::new(session(id, SessionStatus::Running)),
                RESUME_HISTORY + 1,
            )
        });
    topic.fix_numbering(Numbering::Store);
    let loads_before = crate::handlers::sessions::history_loads_of(id);
    let gap_rows = || ah_hub_metrics::hub().history_gap_read_events_total.with(&[]).get();
    let mut follower = follow_topic(
        Arc::clone(&topic),
        state_history(&state),
        state_positions(&state),
        cursor(Some(RESUME_HISTORY), None),
        RedactionPolicy::None,
    )
    .await
    .expect("the session is served from its topic");
    let rows_before = gap_rows();

    // Events stored, then published at their seq (the append path's order),
    // while the follower does not read: it falls behind the channel and the
    // ring.
    let missed = RESUME_HISTORY + 1..=RESUME_HISTORY + RESUME_MISSED;
    store_rows(&state, id, missed.clone().map(|n| (n, log(n)))).await;
    for n in missed.clone() {
        topic.publish_as(n, log(n), RESUME_EVENT_BYTES);
    }

    let mut received = ids(&mut follower, 1).await;
    assert_eq!(
        received,
        vec!["lagged".to_string()],
        "the follower is told it lagged"
    );
    received = ids(&mut follower, RESUME_MISSED as usize).await;
    assert_eq!(
        received,
        strings(missed),
        "every missed event once, in order"
    );

    let rows = gap_rows() - rows_before;
    assert!(
        rows <= RESUME_MISSED + HISTORY_PAGE as u64,
        "the resume read {rows} rows for {RESUME_MISSED} missed events"
    );
    assert_eq!(
        crate::handlers::sessions::history_loads_of(id),
        loads_before,
        "no whole-history load for a lag"
    );
}

/// HF-sse-producer: a direct session's recording, `events` written with
/// their `event_idx`, closed with a terminal status (which flushes it).
fn record_direct_session(
    dir: &std::path::Path,
    id: &str,
    events: impl IntoIterator<Item = (u32, SessionEvent)>,
) -> std::path::PathBuf {
    let registry = crate::ahr_events::AhrEventWriterRegistry::new(
        dir.to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    let mut last = 0;
    for (event_idx, event) in events {
        registry.write_event(id, &event, event_idx).expect("recorded");
        last = event_idx;
    }
    registry
        .write_event(id, &status(u64::from(last) + 1), last + 1)
        .expect("the terminal status");
    drop(registry);
    crate::ahr_events::events_ahr_path(dir, id)
}

fn stored(event: &SessionEvent, anchor: Option<u64>) -> String {
    let payload = serde_json::to_string(event).expect("a payload");
    match anchor {
        Some(anchor) => crate::models::with_stream_anchor(payload, anchor),
        None => payload,
    }
}

/// Every page of a gap, `limit` at a time, from `after` through `through`.
fn pages_of(
    mut read: impl FnMut(HistoryRange) -> HistoryPage,
    after: Option<EventId>,
    through: Option<EventId>,
    limit: usize,
) -> Vec<Vec<(EventId, SessionEvent)>> {
    let mut pages = Vec::new();
    let mut after = after;
    loop {
        let page = read(HistoryRange {
            after,
            through,
            limit,
            high_water: None,
        });
        after = page.events.last().map(|(id, _)| *id).or(after);
        let more = page.more;
        pages.push(page.events);
        if !more {
            return pages;
        }
    }
}

/// HF-sse-producer: the streamed history of a direct session is exactly the
/// whole read's, page for page: the hub's own events at `p.k` among the
/// uploads, a mirror of a stored event dropped, of two events sharing an id
/// the first, and a range cut at both ends.
#[test]
fn a_streamed_producer_history_is_the_assembled_history() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "hf-sse-producer-exact";
    let hub_event = log(1001);
    let rows = vec![
        (1, stored(&hub_event, Some(3))),
        (2, stored(&log(1002), Some(3))),
        (3, stored(&log(1003), None)),
        (4, stored(&log(1004), Some(15))),
    ];
    let mut recorded: Vec<(u32, SessionEvent)> = (1..=20).map(|n| (n, log(u64::from(n)))).collect();
    recorded.push((20, log(9_999)));
    recorded.push((21, hub_event.clone()));
    let path = record_direct_session(tmp.path(), id, recorded);

    let mut from_file = Vec::new();
    crate::ahr_events::visit_indexed_session_events(&path, |idx, event| {
        from_file.push((idx, event))
    })
    .expect("the recording");
    let whole = assemble_producer_history(rows.clone(), from_file);
    for (after, through, limit) in [
        (None, None, 4),
        (Some(EventId::from(3)), None, 5),
        (Some(EventId::from(10)), Some(EventId::from(15)), 3),
        (Some(EventId::new(3, 1)), Some(EventId::new(15, 1)), 100),
    ] {
        let expected = pages_of(|range| page_of(&whole, range), after, through, limit);
        let mut stream = ProducerStream::new(rows.clone(), Some(&path));
        let streamed = pages_of(|range| stream.page(range), after, through, limit);
        assert_eq!(
            streamed, expected,
            "after {after:?} through {through:?} limit {limit}"
        );
    }
}

/// HF-sse-producer's events: a direct session of this many uploads.
const DIRECT_HISTORY: u32 = 50_000;
/// How far its lagged follower is behind.
const DIRECT_LAG: u32 = 2_000;

/// HF-sse-producer: a lagged follower of a 50,000-event direct session
/// resumes through the production history reader with no whole read: it
/// gets every event after its cursor, once and in order, while the reader
/// holds at most one block of the recording and one page. Revert check:
/// with the whole read, the history is loaded (and held) whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lagged_follower_of_a_direct_session_streams_its_gap() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "hf-sse-producer-lag";
    let path = record_direct_session(
        tmp.path(),
        id,
        (1..=DIRECT_HISTORY).map(|n| (n, log(u64::from(n)))),
    );
    let mut largest_block = 0;
    let mut blocks = crate::ahr_events::IndexedEventBlocks::open(&path).expect("open");
    while let Some(block) = blocks.next_block().expect("a block") {
        largest_block = largest_block.max(block.len());
    }

    let config = crate::ServerConfig {
        recordings_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };
    let deps = crate::mock_dependencies::MockServerDependencies::new(config)
        .await
        .expect("mock dependencies");
    let mut state = deps.into_state();
    state.db = Arc::new(
        ah_local_db::Database::open(
            &format!("sqlite:{}", tmp.path().join("hub.sqlite").display()),
            &Default::default(),
        )
        .await
        .expect("a file database"),
    );

    MOST_STREAM_BUFFERED.store(0, Ordering::Relaxed);
    let loads_before = crate::handlers::sessions::history_loads_of(id);
    let history = state_history(&state);
    let mut after = Some(EventId::from(u64::from(DIRECT_HISTORY - DIRECT_LAG)));
    let mut received = Vec::new();
    loop {
        let page = history(
            id.to_string(),
            Numbering::Producer,
            HistoryRange {
                after,
                through: None,
                limit: HISTORY_PAGE,
                high_water: None,
            },
        )
        .await
        .expect("a page");
        after = page.events.last().map(|(id, _)| *id).or(after);
        received.extend(page.events.into_iter().map(|(id, _)| id));
        if !page.more {
            break;
        }
    }
    let expected: Vec<EventId> = (DIRECT_HISTORY - DIRECT_LAG + 1..=DIRECT_HISTORY + 1)
        .map(|n| EventId::from(u64::from(n)))
        .collect();
    assert_eq!(
        received, expected,
        "every event after the cursor, once, in order"
    );
    assert_eq!(
        crate::handlers::sessions::history_loads_of(id),
        loads_before,
        "no whole read of the history"
    );
    let most = MOST_STREAM_BUFFERED.load(Ordering::Relaxed);
    assert!(
        most > 0 && most <= largest_block + HISTORY_PAGE + 1,
        "the reader held {most} events (a block holds at most {largest_block}, a page \
         {HISTORY_PAGE}) of a {DIRECT_HISTORY}-event history"
    );
}

/// HF-catch-up-bound: the catch-ups of each kind in the bound test.
const CATCH_UPS_PER_KIND: usize = 6;
/// The events of each session the bound test's catch-ups read: three pages
/// of [`CATCH_UP_PAGE`], so a catch-up holds its history across pages.
const CATCH_UP_EVENTS: u64 = 12;
/// The bound test's page: small, so each gap spans several pages.
const CATCH_UP_PAGE: usize = 4;

/// HF-catch-up-bound: 12 catch-ups that each hold a history, six of a
/// store-numbered session read whole (no topic high water, so its gap's
/// source is `Whole`) and six of a direct (producer-numbered) session
/// streamed by [`ProducerStream`], all through the production reader
/// ([`state_history`], one per stream). Each reads its first page, then
/// waits on a gate the test opens only when all 12 have read one, or when 8
/// have and the hold's permits are all taken (the other 4 wait for one).
/// At most [`HELD_CATCH_UPS`] are mid-gap at the gate and the gauge never
/// counts more; then every catch-up reaches the end of its gap.
///
/// Revert check: with no [`HeldCatchUp`] on the producer path, and the whole
/// path holding its permit only during the read (as before, under
/// `WHOLE_HISTORY_PERMITS`), all 12 read their first page and hold their
/// history at the gate at once: 12 held.
///
/// It reports on stderr how long the catch-ups beyond the bound waited for
/// their first page (the spec's wave delay).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// A measurement's report on stderr (the wave's delay, for the spec): the gate
// runs this test with its output shown.
#[allow(clippy::disallowed_methods)]
async fn at_most_eight_catch_ups_hold_a_history_at_once() {
    MOST_HELD_CATCH_UPS.store(0, Ordering::SeqCst);
    let tmp = tempfile::tempdir().expect("tempdir");
    let (store_id, direct_id) = ("hf-catch-up-bound-store", "hf-catch-up-bound-direct");
    // The direct session's recording: uploads 1..=12 and its terminal status
    // at 13.
    record_direct_session(
        tmp.path(),
        direct_id,
        (1..=u32::try_from(CATCH_UP_EVENTS).expect("a u32")).map(|n| (n, log(u64::from(n)))),
    );
    let config = crate::ServerConfig {
        recordings_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };
    let deps = crate::mock_dependencies::MockServerDependencies::new(config)
        .await
        .expect("mock dependencies");
    let mut state = deps.into_state();
    state.db = Arc::new(
        ah_local_db::Database::open(
            &format!("sqlite:{}", tmp.path().join("hub.sqlite").display()),
            &Default::default(),
        )
        .await
        .expect("a file database"),
    );
    state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
        &state.db,
    )));
    store_rows(&state, store_id, (1..=CATCH_UP_EVENTS).map(|n| (n, log(n)))).await;

    let first_pages = Arc::new(AtomicUsize::new(0));
    let (open_gate, gate) = tokio::sync::watch::channel(false);
    let mut catch_ups = Vec::new();
    for n in 0..2 * CATCH_UPS_PER_KIND {
        let (id, numbering) = if n % 2 == 0 {
            (store_id, Numbering::Store)
        } else {
            (direct_id, Numbering::Producer)
        };
        let history = state_history(&state);
        let first_pages = Arc::clone(&first_pages);
        let mut gate = gate.clone();
        catch_ups.push(tokio::spawn(async move {
            let spawned = Instant::now();
            let mut first_page_after = None;
            let mut after = None;
            let mut received = Vec::new();
            loop {
                let page = history(
                    id.to_string(),
                    numbering,
                    HistoryRange {
                        after,
                        through: None,
                        limit: CATCH_UP_PAGE,
                        high_water: None,
                    },
                )
                .await
                .expect("a page");
                after = page.events.last().map(|(id, _)| *id).or(after);
                received.extend(page.events.iter().map(|(id, _)| id.to_string()));
                // How long this catch-up waited for its hold and its first
                // page (the 9th to 12th wait for a permit).
                first_page_after.get_or_insert_with(|| spawned.elapsed());
                if !page.more {
                    return (numbering, received, first_page_after.unwrap_or_default());
                }
                if received.len() == CATCH_UP_PAGE {
                    // Mid-gap, holding its history: wait for the gate.
                    first_pages.fetch_add(1, Ordering::SeqCst);
                    gate.wait_for(|open| *open).await.expect("the gate");
                }
            }
        }));
    }

    // Open the gate when no further catch-up can read its first page before
    // it: all 12 have, or 8 have and every permit of the hold is taken.
    let deadline = Instant::now() + WAIT;
    let mid_gap = loop {
        let mid_gap = first_pages.load(Ordering::SeqCst);
        if mid_gap == 2 * CATCH_UPS_PER_KIND
            || (mid_gap >= HELD_CATCH_UPS && HELD_CATCH_UP_PERMITS.available_permits() == 0)
        {
            break mid_gap;
        }
        assert!(
            Instant::now() < deadline,
            "only {mid_gap} catch-ups read a first page within {WAIT:?}"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    };
    open_gate.send(true).expect("the catch-ups wait");

    let most = MOST_HELD_CATCH_UPS.load(Ordering::SeqCst);
    assert!(
        mid_gap <= HELD_CATCH_UPS && most <= HELD_CATCH_UPS,
        "at most eight catch-ups hold a history at once: {mid_gap} were mid-gap together, \
         the hold counted {most}"
    );
    assert_eq!(
        mid_gap, HELD_CATCH_UPS,
        "the catch-ups overlapped up to the bound"
    );

    let finished = tokio::time::timeout(
        Duration::from_secs(60),
        futures::future::join_all(catch_ups),
    )
    .await
    .expect("every catch-up finishes once the others pass their gaps");
    let mut waits = Vec::new();
    for catch_up in finished {
        let (numbering, received, waited) = catch_up.expect("a catch-up");
        waits.push(waited);
        let last = match numbering {
            Numbering::Store => CATCH_UP_EVENTS,
            // The recording's terminal status.
            Numbering::Producer => CATCH_UP_EVENTS + 1,
        };
        assert_eq!(
            received,
            strings(1..=last),
            "a {numbering:?} catch-up reaches the end of its gap"
        );
    }
    assert!(
        MOST_HELD_CATCH_UPS.load(Ordering::SeqCst) <= HELD_CATCH_UPS,
        "at most eight catch-ups hold a history at once, also after the gate"
    );
    // The wave's delay, for the spec: how long the catch-ups past the bound
    // waited for their first page, against the first eight.
    waits.sort();
    let (first, beyond) = waits.split_at(HELD_CATCH_UPS);
    eprintln!(
        "HF-catch-up-bound wave: the first {} catch-ups' first page after {:?} at most; the {} \
         beyond the bound waited {:?} (each until a held catch-up passed its gap)",
        first.len(),
        first.last().copied().unwrap_or_default(),
        beyond.len(),
        beyond
    );
}

/// HF-catch-up-bound: the producer mirror keyed by a hash drops repeats as
/// the encoding-keyed one did. Stored: event A twice and event B once (the
/// hub's own events, anchored at upload 5). Recorded: the uploads, A's
/// mirror twice, B's mirror once, a third A (beyond A's stored copies) and an
/// event C that was never stored. Each mirror is dropped once per stored
/// copy; the third A and C are kept. The streamed history equals the whole
/// assembly and the expected list.
///
/// Revert check: a mirror that drops every recorded copy of a stored event
/// (a set, not a count) loses the third A; one that drops nothing (keys that
/// never match) keeps A's and B's mirrors.
#[test]
fn the_producer_mirror_drops_repeats_as_before() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "hf-catch-up-bound-mirror";
    let (a, b, c) = (log(1001), log(1002), log(1003));
    let rows = vec![
        (1, stored(&a, Some(5))),
        (2, stored(&a, Some(5))),
        (3, stored(&b, Some(5))),
    ];
    // The hub mirrors its events numbered by its own count (1, 2, 3), among
    // the uploads; the kept recorded events rise by `event_idx`.
    let recorded = vec![
        (1, log(1)),
        (2, log(2)),
        (1, a.clone()),
        (3, log(3)),
        (2, a.clone()),
        (4, log(4)),
        (3, b.clone()),
        (5, log(5)),
        (6, a.clone()),
        (7, c.clone()),
        (8, log(8)),
    ];
    let path = record_direct_session(tmp.path(), id, recorded);

    let mut from_file = Vec::new();
    crate::ahr_events::visit_indexed_session_events(&path, |idx, event| {
        from_file.push((idx, event))
    })
    .expect("the recording");
    let whole = assemble_producer_history(rows.clone(), from_file);
    let mut stream = ProducerStream::new(rows, Some(&path));
    let streamed: Vec<_> = pages_of(|range| stream.page(range), None, None, 3)
        .into_iter()
        .flatten()
        .collect();

    let expected = vec![
        (EventId::from(1), log(1)),
        (EventId::from(2), log(2)),
        (EventId::from(3), log(3)),
        (EventId::from(4), log(4)),
        (EventId::from(5), log(5)),
        (EventId::new(5, 1), a.clone()),
        (EventId::new(5, 2), a.clone()),
        (EventId::new(5, 3), b),
        (EventId::from(6), a),
        (EventId::from(7), c),
        (EventId::from(8), log(8)),
        // The recording's terminal status.
        (EventId::from(9), status(9)),
    ];
    assert_eq!(
        (&streamed, &whole),
        (&expected, &expected),
        "the producer mirror drops each repeat once per stored copy"
    );
}

/// The bytes a mirror key takes: its own size, plus the heap it owns.
trait MirrorKeyBytes {
    fn key_bytes(&self) -> usize;
}

impl MirrorKeyBytes for u64 {
    fn key_bytes(&self) -> usize {
        std::mem::size_of::<u64>()
    }
}

/// The encoding-keyed mirror (before HF-catch-up-bound), so the revert
/// compiles and fails on the size, not on the type.
impl MirrorKeyBytes for Vec<u8> {
    fn key_bytes(&self) -> usize {
        std::mem::size_of::<Vec<u8>>() + self.capacity()
    }
}

/// HF-catch-up-bound: a direct session's stream keys each stored row of its
/// mirror by 8 bytes (a hash of its encoding), not by the encoding: 64
/// stored rows of 10 KiB of text each take 512 bytes of keys, not ~640 KiB.
/// Production 2026-12-06: such keys were held per catch-up for its whole
/// gap.
///
/// Revert check: with the JSON encoding as the key (`HashMap<Vec<u8>,
/// usize>`), the keys take each row's encoding (over 10 KiB a row).
#[test]
fn the_producer_mirror_keys_are_eight_bytes() {
    const ROWS: u64 = 64;
    let text = "x".repeat(10 * 1024);
    let rows: Vec<(u64, String)> = (1..=ROWS)
        .map(|n| {
            let event = SessionEvent::log(SessionLogLevel::Info, format!("{n} {text}"), None, n);
            (n, stored(&event, Some(1)))
        })
        .collect();
    let encoded: usize = rows.iter().map(|(_, payload)| payload.len()).sum();
    let stream = ProducerStream::new(rows, None);

    let rows = usize::try_from(ROWS).expect("a usize");
    assert_eq!(
        stream.mirrored.len(),
        rows,
        "one key per distinct stored row"
    );
    let key_bytes: usize = stream.mirrored.keys().map(MirrorKeyBytes::key_bytes).sum();
    assert_eq!(
        key_bytes,
        rows * 8,
        "the producer mirror keys a row by 8 bytes, not its encoding ({encoded} bytes \
         encoded)"
    );
    // The same event, decoded again, has the same key.
    let event = log(7);
    assert_eq!(mirror_key(&event), mirror_key(&event.clone()));
}

/// The hold's permits taken by the test (a fresh semaphore per test process:
/// nextest runs each test alone).
async fn take_all_holds() -> Vec<HeldCatchUp> {
    let mut held = Vec::new();
    for n in 0..HELD_CATCH_UPS {
        held.push(
            tokio::time::timeout(WAIT, HeldCatchUp::take(&format!("held-{n}")))
                .await
                .expect("a free permit")
                .expect("a permit"),
        );
    }
    assert_eq!(HELD_CATCH_UP_PERMITS.available_permits(), 0);
    held
}

async fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !cond() {
        assert!(Instant::now() < deadline, "{what} within {WAIT:?}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// HF-catch-up-queue (a): the catch-ups waiting for a hold are counted
/// (`ah_hub_event_stream_catch_up_waiters`), one that gets a permit leaves
/// the count, and a hold dropped by its stream is released as `disconnect`.
///
/// Revert check: the waiter is never counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_catch_up_queue_is_observed() {
    let mut held = take_all_holds().await;
    let waiters: Vec<_> = (0..2)
        .map(|n| tokio::spawn(async move { HeldCatchUp::take(&format!("waiting-{n}")).await }))
        .collect();
    let deadline = Instant::now() + WAIT;
    while catch_up_waiters() < 2 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(
        catch_up_waiters(),
        2,
        "the catch-up queue's waiters are not observed"
    );

    drop(held.pop());
    wait_for("one waiter takes the freed permit", || {
        catch_up_waiters() == 1
    })
    .await;
    assert!(
        RELEASED_CATCH_UPS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|(reason, _, _)| *reason == "disconnect"),
        "a hold its stream dropped is released as a disconnect"
    );
    drop(held);
    for waiter in waiters {
        drop(tokio::time::timeout(WAIT, waiter).await.expect("served").expect("joined"));
    }
    assert_eq!(catch_up_waiters(), 0);
}

/// HF-catch-up-queue (a), lead's note 3: a catch-up whose stream ends while
/// it waits (its client left before a permit freed) leaves the waiter count,
/// and takes no permit.
///
/// Revert check: a wait dropped before its permit stays counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiter_that_leaves_before_its_permit_is_not_counted() {
    let held = take_all_holds().await;
    let waiters: Vec<_> = (0..2)
        .map(|n| tokio::spawn(async move { HeldCatchUp::take(&format!("leaving-{n}")).await }))
        .collect();
    wait_for("both waiters counted", || catch_up_waiters() == 2).await;
    for waiter in &waiters {
        waiter.abort();
    }
    for waiter in waiters {
        let _ = waiter.await;
    }
    assert_eq!(
        catch_up_waiters(),
        0,
        "a waiter that left before its permit is still counted"
    );
    assert_eq!(
        HELD_CATCH_UP_PERMITS.available_permits(),
        0,
        "and it took no permit"
    );
    drop(held);
    assert_eq!(HELD_CATCH_UP_PERMITS.available_permits(), HELD_CATCH_UPS);
}

/// HF-catch-up-queue (b): a stream whose gap must wait for a hold is
/// answered at once and waits inside the stream (so its client gets the
/// response and the keep-alive while it waits); no frame comes before its
/// gap, and when a permit frees, the gap arrives in order, then the live
/// events.
///
/// Revert check: the stream is answered only after its first page (as
/// before): `follow_topic` does not return while every permit is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_stream_is_answered_before_its_hold() {
    let topic = topic(ActiveSessionConfig {
        ring_max_events: 3,
        ..Default::default()
    });
    let events: Vec<_> = (1..=10).map(log).collect();
    for (seq, event) in (1..).zip(&events) {
        topic.publish_as(seq, event.clone(), 1);
    }
    let numbered: Arc<Vec<_>> = Arc::new((1..).map(EventId::from).zip(events).collect());
    // A reader that holds a permit for each page, as the production reader
    // does for a whole or producer gap.
    let history: HistoryReader = Arc::new(move |_, _, range| {
        let numbered = Arc::clone(&numbered);
        Box::pin(async move {
            // As the production reader: a read before the stream is answered
            // defers when no hold is free; the answered stream then waits.
            let _hold = match HeldCatchUp::take_or_defer("waiting-stream").await? {
                Hold::Held(hold) => hold,
                Hold::Deferred => return Some(HistoryPage::deferred()),
            };
            Some(page_of(&numbered, range))
        })
    });
    let held = take_all_holds().await;

    let answered = tokio::time::timeout(
        Duration::from_secs(1),
        follow_topic(
            Arc::clone(&topic),
            history,
            no_positions(),
            cursor(Some(2), None),
            RedactionPolicy::None,
        ),
    )
    .await
    .expect("a waiting stream sent no headers before its permit");
    let stream = answered.expect("the topic serves the stream");
    // Its client reads: the stream waits for a hold inside, sending nothing.
    let reader = tokio::spawn(async move {
        let mut stream = stream;
        let gap = ids(&mut stream, 8).await;
        (gap, stream)
    });
    wait_for("the stream waits for a hold", || catch_up_waiters() == 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !reader.is_finished(),
        "no frame before its gap while it waits"
    );

    drop(held);
    let (gap, mut stream) = tokio::time::timeout(WAIT, reader)
        .await
        .expect("its gap once a hold frees")
        .expect("the reader");
    assert_eq!(gap, strings(3..=10));
    topic.publish_as(11, log(11), 1);
    assert_eq!(ids(&mut stream, 1).await, strings([11]));
}
