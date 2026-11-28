// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The readers' cursor writes and the monitor's presence writes also go through
//! the daemon (`specs/Agent-Notification-Channel.md` § "The daemon is the
//! single writer"): drain, claim, advance, heartbeat, record-delivery and
//! withdraw.
//!
//! Same construction as `queue_forward.rs`: the viewer's pool is read-only, so
//! an operation that succeeds through it was performed by the daemon's queue
//! over the same file, not by the viewer. The only fake is the in-process
//! transport (`execute_queue_write` instead of the control socket), whose
//! framing and peer checks are covered in `ah-server` and the `ah-cli`
//! scenarios.

use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, BatchClaim, ClaimOutcome, EventKind, EventSeverity,
    ForwardUnavailable, MonitorPresence, NewEvent, NotificationStore, QueueWrite,
    QueueWriteForwarder, QueueWriteReply, execute_queue_write,
};
use chrono::Utc;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

const ORG: &str = "org";
const SESSION: &str = "ses_cursors";
const READER: &str = "native-hook";

#[derive(Debug)]
struct Loopback {
    daemon: Option<AgentEventQueue>,
    forwarded: AtomicUsize,
}

#[async_trait::async_trait]
impl QueueWriteForwarder for Loopback {
    async fn forward(&self, write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable> {
        self.forwarded.fetch_add(1, Ordering::SeqCst);
        match &self.daemon {
            Some(queue) => Ok(execute_queue_write(queue, write).await),
            None => Err(ForwardUnavailable("no daemon is listening".into())),
        }
    }
}

struct Fixture {
    daemon: AgentEventQueue,
    daemon_pool: sqlx::SqlitePool,
    viewer_pool: sqlx::SqlitePool,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().expect("tempdir");
        let url = format!(
            "sqlite:{}",
            directory.path().join("daemon.sqlite").display()
        );
        let store = NotificationStore::open_at_url(&url).await.expect("migrate");
        let mut allowlist = AdmissionAllowlist::new();
        ah_notification_routing::register_m3_producers(&mut allowlist);
        let read_only = SqliteConnectOptions::from_str(&url)
            .expect("url")
            .read_only(true)
            .pragma("query_only", "ON");
        let viewer_pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(read_only)
            .await
            .expect("read-only pool");
        Self {
            daemon: AgentEventQueue::new(store.pool().clone(), allowlist),
            daemon_pool: store.pool().clone(),
            viewer_pool,
            _directory: directory,
        }
    }

    fn forwarder(&self, serving: bool) -> Arc<Loopback> {
        Arc::new(Loopback {
            daemon: serving.then(|| self.daemon.clone()),
            forwarded: AtomicUsize::new(0),
        })
    }

    fn viewer(&self, forwarder: Arc<Loopback>) -> AgentEventQueue {
        self.daemon_allowlist_queue().with_forwarder(forwarder)
    }

    fn daemon_allowlist_queue(&self) -> AgentEventQueue {
        AgentEventQueue::new(self.viewer_pool.clone(), self.daemon.allowlist().clone())
    }
}

fn event(summary: &str) -> NewEvent {
    NewEvent::substrate(
        EventKind::new("session.finished").expect("kind"),
        EventSeverity::Info,
        "test",
        summary,
    )
}

/// A hook's drain, a note's claim and a proxy's cursor advance each move a
/// cursor row; through the daemon they work although the viewer cannot write.
#[tokio::test]
async fn a_viewer_that_cannot_write_drains_claims_and_advances_through_the_daemon() {
    let fixture = Fixture::new().await;
    for round in 0..3 {
        fixture
            .daemon
            .append(
                ORG,
                SESSION,
                event(&format!("e{round}")).with_correlation_id(format!("c{round}")),
            )
            .await
            .expect("seed");
    }
    let forwarder = fixture.forwarder(true);
    let viewer = fixture.viewer(forwarder.clone());

    let drained = viewer
        .drain_for_reader(ORG, SESSION, READER, 2)
        .await
        .expect("drain through the daemon");
    assert_eq!(drained.events.len(), 2);
    assert_eq!(drained.remaining, 1);
    // The cursor the daemon wrote is the one a second drain starts from.
    let rest = viewer.drain_for_reader(ORG, SESSION, READER, 5).await.expect("second drain");
    assert_eq!(rest.events.len(), 1);

    let peek = viewer.peek_for_reader(ORG, SESSION, "proxy-inject", 5).await.expect("peek");
    let last = peek.events.last().expect("a batch").id;
    let outcome = viewer
        .claim_unless_monitor_attached(
            ORG,
            SESSION,
            "proxy-inject",
            BatchClaim::of(&peek, last),
            Utc::now(),
        )
        .await
        .expect("claim through the daemon");
    assert_eq!(outcome, ClaimOutcome::Claimed);
    let moved = viewer
        .advance_reader_cursor(ORG, SESSION, "proxy-inject", last, last - 1)
        .await
        .expect("advance back through the daemon");
    assert!(moved, "the compare-and-set ran on the daemon's cursor row");
    assert_eq!(forwarder.forwarded.load(Ordering::SeqCst), 4);
}

/// The monitor's heartbeat, delivery record and withdrawal go through the
/// daemon, and the claim it races sees them.
#[tokio::test]
async fn a_viewer_that_cannot_write_keeps_its_presence_through_the_daemon() {
    let fixture = Fixture::new().await;
    let forwarder = fixture.forwarder(true);
    let presence =
        MonitorPresence::new(fixture.viewer_pool.clone()).with_forwarder(forwarder.clone());

    presence.heartbeat(ORG, SESSION, 0, Utc::now()).await.expect("heartbeat");
    assert!(
        presence.attached(ORG, SESSION, Utc::now()).await.expect("attached"),
        "the daemon recorded the heartbeat the viewer reads"
    );
    let furthest = presence
        .record_delivery_above(ORG, SESSION, &["proxy-inject"], 3, Utc::now())
        .await
        .expect("record delivery");
    assert_eq!(
        furthest, 0,
        "no injecting reader has delivered anything yet"
    );
    presence.withdraw(ORG, SESSION).await.expect("withdraw");
    assert!(!presence.attached(ORG, SESSION, Utc::now()).await.expect("attached"));
    assert_eq!(forwarder.forwarded.load(Ordering::SeqCst), 3);
}

/// With no daemon, a viewer that *can* write does exactly what it always did.
#[tokio::test]
async fn without_a_daemon_cursor_and_presence_writes_fall_back_to_direct() {
    let fixture = Fixture::new().await;
    let forwarder = fixture.forwarder(false);
    let writable = AgentEventQueue::new(
        // The daemon's own pool stands for a viewer of an older arrangement.
        fixture.daemon_pool.clone(),
        fixture.daemon.allowlist().clone(),
    )
    .with_forwarder(forwarder.clone());
    writable.append(ORG, SESSION, event("direct")).await.expect("append");
    let drained = writable.drain_for_reader(ORG, SESSION, READER, 5).await.expect("direct drain");
    assert_eq!(drained.events.len(), 1);

    let presence =
        MonitorPresence::new(fixture.daemon_pool.clone()).with_forwarder(forwarder.clone());
    presence.heartbeat(ORG, SESSION, 1, Utc::now()).await.expect("direct heartbeat");
    assert!(presence.attached(ORG, SESSION, Utc::now()).await.expect("attached"));
    assert!(
        forwarder.forwarded.load(Ordering::SeqCst) >= 3,
        "each was offered to the daemon first"
    );
}
