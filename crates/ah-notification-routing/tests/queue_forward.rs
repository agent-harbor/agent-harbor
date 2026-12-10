// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon is the single writer of the notification queue
//! (`specs/Agent-Notification-Channel.md` § "The daemon is the single writer").
//!
//! A *viewer* queue is built over a pool that **cannot write** (`mode=ro`,
//! `query_only`), with a forwarder to a *daemon* queue over the same file. A
//! publish that succeeds through such a viewer therefore proves the viewer never
//! opened a write transaction: the file itself would have refused it.
//!
//! The only fake is the transport: the forwarder calls [`execute_queue_write`] in
//! process instead of crossing the daemon's control socket, whose framing and
//! peer attestation are covered where they live (`ah-server`, and the `ah-cli`
//! scenario tests). Everything the protocol decides — admission, reserved
//! sources, supersession, retraction, the fallback rules — runs for real on a
//! real migrated SQLite file.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, EventKind, EventSeverity, ForwardUnavailable, NewEvent,
    NotificationStore, QueueError, QueueWrite, QueueWriteForwarder, QueueWriteReply, RefusalKind,
    execute_queue_write,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::str::FromStr;

#[path = "support/agent_queue_harness.rs"]
mod agent_queue_harness;
use agent_queue_harness::TestLog;

const ORG: &str = "org";
const SESSION: &str = "ses_forwarded";

fn kind() -> EventKind {
    EventKind::new("session.finished").expect("a valid kind")
}

fn allowlist() -> AdmissionAllowlist {
    let mut allowlist = AdmissionAllowlist::new();
    ah_notification_routing::register_m3_producers(&mut allowlist);
    allowlist
}

fn event(summary: &str) -> NewEvent {
    NewEvent::substrate(kind(), EventSeverity::Info, "test", summary)
}

/// What the forwarder does with a write, so each test scripts the daemon.
#[derive(Debug)]
enum Daemon {
    /// Performs the write on its own queue, like the real handler.
    Serving(AgentEventQueue),
    /// Nothing listening, or an older daemon that closed the connection.
    Absent,
    /// Answers every write with this refusal.
    Refusing(RefusalKind),
}

#[derive(Debug)]
struct LoopbackForwarder {
    daemon: Daemon,
    forwarded: AtomicUsize,
}

impl LoopbackForwarder {
    fn new(daemon: Daemon) -> Arc<Self> {
        Arc::new(Self {
            daemon,
            forwarded: AtomicUsize::new(0),
        })
    }
}

#[async_trait::async_trait]
impl QueueWriteForwarder for LoopbackForwarder {
    async fn forward(&self, write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable> {
        self.forwarded.fetch_add(1, Ordering::SeqCst);
        match &self.daemon {
            Daemon::Serving(queue) => Ok(execute_queue_write(queue, write).await),
            Daemon::Absent => Err(ForwardUnavailable("no daemon is listening".into())),
            Daemon::Refusing(kind) => Ok(QueueWriteReply::Refused {
                kind: *kind,
                replaces: None,
                message: format!("scripted {kind:?}"),
            }),
        }
    }
}

struct Fixture {
    /// The daemon's queue: the only one allowed to write.
    daemon: AgentEventQueue,
    /// The viewer's pool, which the database refuses to write through.
    viewer_pool: sqlx::SqlitePool,
    /// A writable pool on the same file, for the tests where the viewer is
    /// *allowed* to write (the fallback paths).
    writable: sqlx::SqlitePool,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().expect("create the test tempdir");
        let url = format!(
            "sqlite:{}",
            directory.path().join("daemon.sqlite").display()
        );
        let store = NotificationStore::open_at_url(&url).await.expect("migrate the store");
        let read_only = SqliteConnectOptions::from_str(&url)
            .expect("parse the url")
            .read_only(true)
            .pragma("query_only", "ON");
        let viewer_pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(read_only)
            .await
            .expect("open the read-only viewer pool");
        Self {
            daemon: AgentEventQueue::new(store.pool().clone(), allowlist()),
            viewer_pool,
            writable: store.pool().clone(),
            _directory: directory,
        }
    }

    fn viewer(&self, forwarder: Arc<LoopbackForwarder>) -> AgentEventQueue {
        AgentEventQueue::new(self.viewer_pool.clone(), allowlist()).with_forwarder(forwarder)
    }
}

/// Append, supersede and retract all reach the file through the daemon, and the
/// viewer — whose pool cannot write — sees them as the daemon wrote them.
#[tokio::test]
async fn a_viewer_that_cannot_write_publishes_through_the_daemon() {
    let mut log = TestLog::new("queue-forward-viewer-cannot-write");
    let fixture = Fixture::new().await;
    let forwarder = LoopbackForwarder::new(Daemon::Serving(fixture.daemon.clone()));
    let viewer = fixture.viewer(forwarder.clone());

    let first = viewer
        .append(ORG, SESSION, event("first").with_correlation_id("standing"))
        .await
        .expect("append through the daemon");
    log.record(format!("appended id {}", first.id));

    let replaced = viewer
        .supersede(
            ORG,
            SESSION,
            first.id,
            event("second").with_correlation_id("standing"),
        )
        .await
        .expect("supersede through the daemon");
    assert_eq!(replaced.replaced.id, first.id);
    assert_eq!(replaced.replacement.supersedes, Some(first.id));

    let retracted = viewer
        .retract(ORG, SESSION, replaced.replacement.id)
        .await
        .expect("retract through the daemon");
    assert_eq!(retracted.superseded.id, replaced.replacement.id);

    assert_eq!(
        forwarder.forwarded.load(Ordering::SeqCst),
        3,
        "every write was forwarded"
    );
    // The viewer reads what the daemon wrote, through its own read-only pool.
    let read = viewer.read_from(ORG, SESSION, 0).await.expect("read the queue");
    let last = read.last().expect("the queue holds the retraction");
    assert_eq!(
        last.supersedes,
        Some(replaced.replacement.id),
        "the newest entry is the retraction of the replacement: {read:?}"
    );
}

/// A viewer pool that cannot write really refuses a direct write. Without this
/// the test above would pass on a viewer that quietly wrote anyway.
#[tokio::test]
async fn the_read_only_viewer_pool_refuses_a_direct_write() {
    let fixture = Fixture::new().await;
    let viewer = AgentEventQueue::new(fixture.viewer_pool.clone(), allowlist());
    let error = viewer
        .append(ORG, SESSION, event("direct"))
        .await
        .expect_err("a read-only pool cannot append");
    assert!(matches!(error, QueueError::Db(_)), "{error:?}");
}

/// No daemon: the viewer writes the file itself, exactly as before.
#[tokio::test]
async fn an_absent_daemon_means_a_direct_write() {
    let fixture = Fixture::new().await;
    let forwarder = LoopbackForwarder::new(Daemon::Absent);
    let viewer = AgentEventQueue::new(fixture.writable.clone(), allowlist())
        .with_forwarder(forwarder.clone());
    let stored = viewer.append(ORG, SESSION, event("direct")).await.expect("append directly");
    assert_eq!(stored.id, 1);
    assert_eq!(
        forwarder.forwarded.load(Ordering::SeqCst),
        1,
        "the forward was tried first"
    );
}

/// Version skew in either field of the contract — another database, another
/// protocol version, an allowlist that disagrees — falls back to the viewer's
/// own write instead of dropping the notification.
#[tokio::test]
async fn refusals_that_mean_version_skew_fall_back_to_a_direct_write() {
    for kind in [
        RefusalKind::WrongDatabase,
        RefusalKind::UnsupportedVersion,
        RefusalKind::Unsupported,
        RefusalKind::NotAdmitted,
    ] {
        let fixture = Fixture::new().await;
        let forwarder = LoopbackForwarder::new(Daemon::Refusing(kind));
        let viewer = AgentEventQueue::new(fixture.writable.clone(), allowlist())
            .with_forwarder(forwarder.clone());
        let stored = viewer
            .append(ORG, SESSION, event("direct"))
            .await
            .unwrap_or_else(|error| panic!("{kind:?} must fall back to a direct write: {error}"));
        assert_eq!(stored.id, 1, "{kind:?}");
    }
}

/// A daemon that tried and failed (its database was locked) is not answered by
/// the viewer writing the same locked file: the error is the caller's, and it
/// names the daemon.
#[tokio::test]
async fn a_failed_daemon_write_is_not_retried_directly() {
    let fixture = Fixture::new().await;
    let forwarder = LoopbackForwarder::new(Daemon::Refusing(RefusalKind::Failed));
    let viewer =
        AgentEventQueue::new(fixture.writable.clone(), allowlist()).with_forwarder(forwarder);
    let error = viewer.append(ORG, SESSION, event("x")).await.expect_err("the daemon failed");
    assert!(
        matches!(
            error,
            QueueError::Daemon {
                kind: RefusalKind::Failed,
                ..
            }
        ),
        "{error:?}"
    );
    let stored = fixture.daemon.read_from(ORG, SESSION, 0).await.expect("read");
    assert!(stored.is_empty(), "nothing was written behind the failure");
}

/// The viewer applies default-deny itself before asking, so a kind nobody
/// admitted never costs a round trip, and the daemon applies it again, so a
/// viewer cannot talk it into storing one.
#[tokio::test]
async fn admission_is_checked_by_the_viewer_and_again_by_the_daemon() {
    let fixture = Fixture::new().await;
    let unadmitted = NewEvent::substrate(
        EventKind::new("not.registered").expect("a valid kind"),
        EventSeverity::Info,
        "test",
        "x",
    );

    let forwarder = LoopbackForwarder::new(Daemon::Serving(fixture.daemon.clone()));
    let viewer = fixture.viewer(forwarder.clone());
    let refused = viewer.append(ORG, SESSION, unadmitted.clone()).await;
    assert!(
        matches!(refused, Err(QueueError::Admission(_))),
        "{refused:?}"
    );
    assert_eq!(
        forwarder.forwarded.load(Ordering::SeqCst),
        0,
        "refused before any round trip"
    );

    // A viewer whose allowlist is wider than the daemon's (a newer viewer):
    // the daemon refuses, the viewer falls back to its own write.
    let mut wide = allowlist();
    ah_notification_routing::register_issue_confirmed_producer(&mut wide);
    let wide_viewer = AgentEventQueue::new(fixture.writable.clone(), wide).with_forwarder(
        LoopbackForwarder::new(Daemon::Serving(fixture.daemon.clone())),
    );
    let issue = NewEvent::substrate(
        EventKind::new("issue.confirmed").expect("a valid kind"),
        EventSeverity::Info,
        "test",
        "x",
    );
    let stored = wide_viewer.append(ORG, SESSION, issue).await.expect("falls back to direct");
    assert_eq!(stored.kind.as_str(), "issue.confirmed");
}

/// The reserved retraction source is refused by the viewer's own check, and by
/// the daemon if a viewer forwards it anyway.
#[tokio::test]
async fn the_reserved_source_is_refused_on_both_sides() {
    let fixture = Fixture::new().await;
    let mut forged = event("forged");
    forged.source = ah_notification_routing::RETRACTION_SOURCE.to_string();

    let viewer = fixture.viewer(LoopbackForwarder::new(Daemon::Serving(
        fixture.daemon.clone(),
    )));
    assert!(matches!(
        viewer.append(ORG, SESSION, forged.clone()).await,
        Err(QueueError::ReservedSource)
    ));

    let reply = execute_queue_write(
        &fixture.daemon,
        QueueWrite::Append {
            org_id: ORG.into(),
            session_id: SESSION.into(),
            event: forged,
        },
    )
    .await;
    assert!(
        matches!(
            reply,
            QueueWriteReply::Refused {
                kind: RefusalKind::ReservedSource,
                ..
            }
        ),
        "{reply:?}"
    );
}

/// Retracting an event that is not there reports the same error a direct
/// retraction would, naming the session and id.
#[tokio::test]
async fn retracting_an_unknown_event_through_the_daemon_reports_it() {
    let fixture = Fixture::new().await;
    let viewer = fixture.viewer(LoopbackForwarder::new(Daemon::Serving(
        fixture.daemon.clone(),
    )));
    let error = viewer.retract(ORG, SESSION, 99).await.expect_err("no such event");
    assert!(
        matches!(error, QueueError::UnknownEvent { id: 99, .. }),
        "{error:?}"
    );
}

/// A daemon that could not even start on the write (it could not open its own
/// store) is as good as absent: the viewer writes the file itself.
#[tokio::test]
async fn an_unavailable_daemon_sends_the_viewer_to_write_directly() {
    let mut log = TestLog::new("queue-forward-unavailable-daemon");
    let fixture = Fixture::new().await;
    let forwarder = LoopbackForwarder::new(Daemon::Refusing(RefusalKind::Unavailable));
    // A viewer that can write, since it must perform the write itself.
    let viewer = AgentEventQueue::new(fixture.writable.clone(), allowlist())
        .with_forwarder(forwarder.clone());
    let stored = viewer.append(ORG, SESSION, event("direct after unavailable")).await;
    log.record(format!("{stored:?}"));
    assert!(stored.is_ok(), "{stored:?}");
    assert_eq!(
        forwarder.forwarded.load(Ordering::SeqCst),
        1,
        "offered to the daemon first"
    );
}
