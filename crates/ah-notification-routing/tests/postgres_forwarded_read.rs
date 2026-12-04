// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The forwarded read and peek a daemon serves on its control socket
//! (`specs/Agent-Notification-Channel.md` § "The forwarded read"; FHA-M4),
//! against a real PostgreSQL: the queue of a hub whose queue is in
//! PostgreSQL, which its unsandboxed readers reach only through the daemon.
//!
//! * `a_read_states_the_lifecycle_and_caps_its_page`: the lifecycle (live,
//!   ended, no such session), the 200-event page with `more`, the byte cap,
//!   and the newest id.
//! * `a_forwarded_peek_answers_what_the_queue_peek_answers`: `peek` is
//!   exactly `peek_for_reader_above`, and consumes nothing.
//! * `a_version_from_before_a_daemon_restart_is_answered_with_data` and
//!   `a_version_above_a_restarted_daemons_counter_is_answered_with_data`
//!   (ra-cli-start's review of the readers, ruled by hub-ha): a reader keeps
//!   the version it last saw across a daemon restart, and its first request
//!   to the new daemon is answered with the events written since, not after
//!   the held wait, whether the new daemon's counter has caught up with the
//!   old one's or (a clock that stepped back) starts below it.
//! * `an_idle_long_poll_reads_nothing_and_a_write_wakes_it` (ra-cli-start's
//!   condition, RA-M7a): an idle reader that sends the version it last saw
//!   costs no queue reads over a minute of held waits (only its session
//!   record, once per held wait, since a session's end is not a queue
//!   change), and a
//!   write ends the held wait at once. Statements are counted as the driver
//!   logs them (`support/statement_log.rs`), with a control that an ordinary
//!   read is counted.
//!
//! # Mocks
//!
//! None. `DATABASE_URL` names the throwaway cluster
//! `scripts/with-ephemeral-postgres.sh` starts (the tests refuse to pass
//! without it). The `sessions` table is `ah-local-db`'s and this crate does not
//! migrate it, so each test creates the columns the session resolver reads,
//! as the resolver's own unit tests do.

#[path = "support/agent_queue_harness.rs"]
mod harness;
#[path = "support/ephemeral_postgres.rs"]
mod pg;
#[path = "support/statement_log.rs"]
#[allow(dead_code)]
mod statement_log;

use std::time::{Duration, Instant};

use ah_notification_routing::queue_signal::QueueSignals;
use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, AgentEventQueue, NotificationStore, QueueWrite,
    QueueWriteReply, READ_MAX_BYTES, READ_MAX_EVENTS, ReadLifecycle, execute_queue_read,
    execute_queue_write,
};
use harness::{TestLog, event, kind};

const ORG: &str = "org-1";
const LIVE: &str = "ses_live";
const ENDED: &str = "ses_ended";

/// A hub store on a fresh database with the two sessions recorded, and an
/// appending queue over it.
async fn hub() -> (String, NotificationStore, AgentEventQueue) {
    let url = pg::fresh_database("nrread").await;
    let mut connection = pg::connect(&url).await;
    sqlx::query(
        "CREATE TABLE sessions (id TEXT NOT NULL, status TEXT NOT NULL, \
         started_at TEXT NOT NULL, ended_at TEXT, org_id TEXT NOT NULL, \
         PRIMARY KEY (org_id, id))",
    )
    .execute(&mut connection)
    .await
    .expect("create sessions");
    for (id, status) in [(LIVE, "running"), (ENDED, "completed")] {
        sqlx::query(
            "INSERT INTO sessions (id, status, started_at, org_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(status)
        .bind("2026-12-01T00:00:00Z")
        .bind(ORG)
        .execute(&mut connection)
        .await
        .expect("record session");
    }
    let store = NotificationStore::open_postgres_hub(&url).await.expect("hub store");
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(
        kind("session.finished"),
        AdmissionClass::SpawnedSessionProgress,
    );
    let queue = AgentEventQueue::new(store.queue_pool(), allowlist);
    (url, store, queue)
}

/// A reader's queue over the same store: it appends nothing.
fn reader(store: &NotificationStore) -> AgentEventQueue {
    AgentEventQueue::new(store.queue_pool(), AdmissionAllowlist::new())
}

async fn read(
    queue: &AgentEventQueue,
    session: &str,
    after: u64,
    since: Option<u64>,
    wait: Duration,
) -> (ReadLifecycle, Vec<u64>, bool, u64, bool, u64) {
    match execute_queue_read(
        queue,
        &QueueSignals::default(),
        ORG,
        session,
        after,
        since,
        wait,
    )
    .await
    {
        QueueWriteReply::Read {
            lifecycle,
            events,
            more,
            version,
            unchanged,
            latest,
        } => (
            lifecycle,
            events.iter().map(|event| event.id).collect(),
            more,
            version,
            unchanged,
            latest,
        ),
        other => panic!("a read answers Read, not {other:?}"),
    }
}

#[tokio::test]
async fn a_read_states_the_lifecycle_and_caps_its_page() {
    let mut log = TestLog::new("pg-forwarded-read-page");
    let (_url, store, queue) = hub().await;
    let reader = reader(&store);

    let (lifecycle, ids, more, _, _, latest) = read(&reader, LIVE, 0, None, Duration::ZERO).await;
    assert_eq!(
        (lifecycle, ids.len(), more, latest),
        (ReadLifecycle::Live, 0, false, 0)
    );
    let (lifecycle, ..) = read(&reader, ENDED, 0, None, Duration::ZERO).await;
    assert_eq!(lifecycle, ReadLifecycle::Ended);
    let (lifecycle, ..) = read(&reader, "ses_nobody", 0, None, Duration::ZERO).await;
    assert_eq!(lifecycle, ReadLifecycle::NoSuchSession);

    // 250 small events: a page of 200, then the rest.
    for n in 0..250 {
        queue
            .append(ORG, LIVE, event("session.finished", &format!("e{n}")))
            .await
            .expect("append");
    }
    let (_, ids, more, _, _, latest) = read(&reader, LIVE, 0, None, Duration::ZERO).await;
    assert_eq!((ids.len(), more, latest), (READ_MAX_EVENTS, true, 250));
    assert_eq!(ids.first(), Some(&1));
    let (_, rest, more, ..) = read(
        &reader,
        LIVE,
        *ids.last().expect("ids"),
        None,
        Duration::ZERO,
    )
    .await;
    assert_eq!((rest.len(), more), (50, false));

    // Events of about 4 KiB each: the byte cap cuts the page first.
    let big = "x".repeat(4096);
    for _ in 0..100 {
        queue.append(ORG, ENDED, event("session.finished", &big)).await.expect("append");
    }
    let (_, ids, more, ..) = read(&reader, ENDED, 0, None, Duration::ZERO).await;
    assert!(ids.len() < 100 && more, "{} events, more {more}", ids.len());
    assert!(ids.len() * 4096 <= READ_MAX_BYTES, "{} events", ids.len());
    log.record("result=ok");
}

#[tokio::test]
async fn a_forwarded_peek_answers_what_the_queue_peek_answers() {
    let mut log = TestLog::new("pg-forwarded-peek");
    let (_url, store, queue) = hub().await;
    for n in 0..5 {
        queue
            .append(ORG, LIVE, event("session.finished", &format!("e{n}")))
            .await
            .expect("append");
    }
    let reader = reader(&store);
    reader
        .advance_reader_cursor(ORG, LIVE, "monitor-delivered", 0, 2)
        .await
        .expect("floor");
    let direct = reader
        .peek_for_reader_above(ORG, LIVE, "proxy-inject", &["monitor-delivered"], 2)
        .await
        .expect("peek");
    let forwarded = execute_queue_write(
        &reader,
        QueueWrite::Peek {
            org_id: ORG.to_string(),
            session_id: LIVE.to_string(),
            reader: "proxy-inject".to_string(),
            floors: vec!["monitor-delivered".to_string()],
            max_events: 2,
        },
    )
    .await;
    assert_eq!(
        forwarded,
        QueueWriteReply::Peeked {
            peek: direct.clone()
        }
    );
    assert_eq!(
        (direct.start, direct.events.len(), direct.remaining),
        (2, 2, 1)
    );
    // Nothing was consumed: the reader's position is where it was.
    assert_eq!(
        reader.reader_position(ORG, LIVE, "proxy-inject").await.expect("position"),
        0
    );
    log.record("result=ok");
}

/// A held read from `since` on the daemon whose signals are `signals`: what
/// came back, and how long it took.
async fn first_request_after_restart(
    reader: &AgentEventQueue,
    signals: &QueueSignals,
    since: u64,
) -> (Vec<u64>, bool, Duration) {
    let started = Instant::now();
    let reply = execute_queue_read(
        reader,
        signals,
        ORG,
        LIVE,
        0,
        Some(since),
        Duration::from_secs(30),
    )
    .await;
    let took = started.elapsed();
    match reply {
        QueueWriteReply::Read {
            events, unchanged, ..
        } => (
            events.iter().map(|event| event.id).collect(),
            unchanged,
            took,
        ),
        other => panic!("a read answers Read, not {other:?}"),
    }
}

/// The version a reader last saw from the daemon whose signals are
/// `signals`, after that daemon handed out `signalled` versions.
async fn version_seen(reader: &AgentEventQueue, signals: &QueueSignals, signalled: u32) -> u64 {
    for n in 0..signalled {
        signals.signal(ORG, &format!("ses_elsewhere_{n}"));
    }
    match execute_queue_read(reader, signals, ORG, LIVE, 0, None, Duration::ZERO).await {
        QueueWriteReply::Read { version, .. } => version,
        other => panic!("a read answers Read, not {other:?}"),
    }
}

#[tokio::test]
async fn a_version_from_before_a_daemon_restart_is_answered_with_data() {
    let mut log = TestLog::new("pg-forwarded-read-restart");
    let (_url, store, queue) = hub().await;
    let reader = reader(&store);
    // The old daemon handed out three versions; the reader saw the last.
    let since = version_seen(&reader, &QueueSignals::new(), 3).await;
    // The daemon restarts, a moment later, and hands out as many before the
    // reader's next request; meanwhile the session gained an event.
    std::thread::sleep(Duration::from_millis(5));
    let restarted = QueueSignals::new();
    for n in 0..3 {
        restarted.signal(ORG, &format!("ses_elsewhere_{n}"));
    }
    let written = queue
        .append(ORG, LIVE, event("session.finished", "while restarting"))
        .await
        .expect("append")
        .id;
    let (ids, unchanged, took) = first_request_after_restart(&reader, &restarted, since).await;
    log.record(format!("answered after {took:?}"));
    assert_eq!(
        (ids, unchanged),
        (vec![written], false),
        "the first request after the restart returns the event (after {took:?})"
    );
    assert!(took < Duration::from_secs(2), "answered in {took:?}");
    log.record("result=ok");
}

#[tokio::test]
async fn a_version_above_a_restarted_daemons_counter_is_answered_with_data() {
    let mut log = TestLog::new("pg-forwarded-read-clock-back");
    let (_url, store, queue) = hub().await;
    let reader = reader(&store);
    let since = version_seen(&reader, &QueueSignals::new(), 3).await;
    // The new daemon's clock stepped back: its counter starts below the
    // version the reader holds.
    let restarted = QueueSignals::starting_at(since.saturating_sub(1_000_000));
    let written = queue
        .append(ORG, LIVE, event("session.finished", "after the step back"))
        .await
        .expect("append")
        .id;
    let (ids, unchanged, took) = first_request_after_restart(&reader, &restarted, since).await;
    log.record(format!("answered after {took:?}"));
    assert_eq!(
        (ids, unchanged),
        (vec![written], false),
        "the first request reads (after {took:?})"
    );
    assert!(took < Duration::from_secs(2), "answered in {took:?}");
    log.record("result=ok");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_long_poll_reads_nothing_and_a_write_wakes_it() {
    let statements = statement_log::capture();
    let mut log = TestLog::new("pg-forwarded-read-idle");
    let (_url, store, queue) = hub().await;
    let reader = reader(&store);
    let signals = QueueSignals::global();
    statements.take();

    // Control: a full read is logged.
    let first = execute_queue_read(&reader, signals, ORG, LIVE, 0, None, Duration::ZERO).await;
    let QueueWriteReply::Read { version, .. } = first else {
        panic!("{first:?}")
    };
    let control = statements.take();
    assert!(
        control.iter().any(|s| s.contains("from agent_session_events"))
            && control.iter().any(|s| s.contains("from sessions")),
        "an ordinary read must be logged, or this test proves nothing: {control:?}"
    );

    // Idle: two held waits of 30 s, a minute in all, with the version seen.
    let idle_started = Instant::now();
    for _ in 0..2 {
        let reply = execute_queue_read(
            &reader,
            signals,
            ORG,
            LIVE,
            0,
            Some(version),
            Duration::from_secs(30),
        )
        .await;
        assert!(
            matches!(
                reply,
                QueueWriteReply::Read {
                    unchanged: true,
                    ..
                }
            ),
            "an idle wait answers unchanged: {reply:?}"
        );
    }
    assert!(
        idle_started.elapsed() >= Duration::from_secs(60),
        "the waits were held"
    );
    let idle = statements.take();
    // The session record is read once per held wait (its end is not a queue
    // change); the queue is not read at all.
    let reads: Vec<&String> = idle.iter().filter(|s| s.contains("agent_session_events")).collect();
    log.record(format!("statements while idle: {}", idle.len()));
    assert!(reads.is_empty(), "an idle reader read the queue: {reads:?}");

    // A write ends a held wait at once.
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        queue
            .append(ORG, LIVE, event("session.finished", "wake"))
            .await
            .expect("append")
    });
    let waited = Instant::now();
    let reply = execute_queue_read(
        &reader,
        signals,
        ORG,
        LIVE,
        0,
        Some(version),
        Duration::from_secs(30),
    )
    .await;
    let latency = waited.elapsed();
    let written = writer.await.expect("join");
    match reply {
        QueueWriteReply::Read {
            events, unchanged, ..
        } => {
            assert!(!unchanged);
            assert_eq!(
                events.iter().map(|e| e.id).collect::<Vec<_>>(),
                vec![written.id]
            );
        }
        other => panic!("{other:?}"),
    }
    log.record(format!("woken after {latency:?}"));
    assert!(
        latency < Duration::from_secs(2),
        "the write woke the wait in {latency:?}"
    );
    log.record("result=ok");
}
