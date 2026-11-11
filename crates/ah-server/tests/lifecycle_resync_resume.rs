// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The lifecycle sync's resync against a slow server (agent-harbor #674,
//! `ah_server::lifecycle_sync`): a dropped resync resumes where it stopped,
//! after a backoff, and the session list moving meanwhile loses nothing.
//!
//! A server too busy to answer its health probe used to be re-listed from
//! page 1 by every daemon each time the probe failed, which kept it busy.
//! These tests run the stand-in of `support/lifecycle_hub.rs`, three pages
//! of two sessions each.

#[path = "support/lifecycle_hub.rs"]
mod lifecycle_hub;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_server::server_pool::{ConnectionState, FailureKind};
use lifecycle_hub::{
    Hub, RESYNC_CURSOR, RETRY_FLOOR, TestLog, eventually, follow, real_sessions, resynced, retried,
    start_hub, sync_config,
};
use tokio::time::Instant;

/// A resync whose connection is cut after 2 of its 3 pages resumes there:
/// it reads page 2 again (the overlap that catches deletions) and then page
/// 3, never page 1. The retry waits out the resync backoff, and the feed
/// reopens from the resync's own cursor, so the server is not asked for a
/// second resync.
#[tokio::test(flavor = "current_thread")]
async fn an_interrupted_resync_resumes_at_the_next_page() {
    let _log = TestLog::new("resume");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        hang_page: Mutex::new(Some(3)),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (_pool, sync) = follow(&[("hub", &url)], sync_config());

    eventually(
        Duration::from_secs(10),
        "the resync reaching page 3",
        || hub.pages().contains(&3),
    )
    .await;
    let cut_at = Instant::now();
    hub.cut().await;

    eventually(Duration::from_secs(20), "the resync finishing", || {
        resynced(&sync, "hub", &hub)
    })
    .await;
    assert_eq!(
        hub.pages(),
        vec![1, 2, 3, 2, 3],
        "after 2 pages the resync resumes with page 2 again and page 3, not at page 1"
    );
    let (_, again) = retried(&hub.page_requests(), 3);
    assert!(
        again.duration_since(cut_at) >= RETRY_FLOOR,
        "the retry waits out the resync backoff ({RETRY_FLOOR:?} at least), it waited {:?}",
        again.duration_since(cut_at)
    );
    eventually(Duration::from_secs(5), "the feed reopened", || {
        hub.feeds().len() == 2
    })
    .await;
    assert_eq!(
        hub.feeds(),
        vec![None, Some(RESYNC_CURSOR.to_string())],
        "the feed resumes from the resync's cursor instead of asking for another resync"
    );
    let status = sync.index().sync_status_of("hub").expect("sync status");
    assert_eq!(status.full_resyncs, 1, "{status:?}");
    assert_eq!(status.cursor.as_deref(), Some(RESYNC_CURSOR), "{status:?}");
}

/// A server that stops answering its health probe while a resync page is in
/// flight is marked offline by the pool, and the connection under the page
/// is then cut. When the server comes back, the resync resumes where it
/// stopped; page 1, read before the probe failed, is not read again.
#[tokio::test(flavor = "current_thread")]
async fn a_probe_timeout_during_a_page_does_not_restart_the_resync() {
    let _log = TestLog::new("probe-timeout");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        hang_page: Mutex::new(Some(3)),
        hang_stalls_probe: AtomicBool::new(true),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (pool, sync) = follow(&[("hub", &url)], sync_config());

    eventually(
        Duration::from_secs(10),
        "the probe failing during page 3",
        || {
            hub.pages().contains(&3)
                && pool.status_of("hub").is_some_and(|status| {
                    status.state == ConnectionState::Offline
                        && status.last_failure == Some(FailureKind::ProbeFailed)
                })
        },
    )
    .await;
    hub.cut().await;
    hub.stalled.store(false, Ordering::SeqCst);

    eventually(Duration::from_secs(20), "the resync finishing", || {
        resynced(&sync, "hub", &hub)
    })
    .await;
    assert_eq!(
        hub.pages(),
        vec![1, 2, 3, 2, 3],
        "the resync resumes where the probe timeout dropped it"
    );
    let status = sync.index().sync_status_of("hub").expect("sync status");
    assert_eq!(status.full_resyncs, 1, "{status:?}");
}

/// A session deleted from a page already read, while the resync waits,
/// pulls the next one up onto that page. The resumed resync's overlap reads
/// it there: the index ends up with every session the server still lists.
#[tokio::test(flavor = "current_thread")]
async fn a_deletion_while_the_resync_waits_loses_no_session() {
    let _log = TestLog::new("deletion");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        hang_page: Mutex::new(Some(3)),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (_pool, sync) = follow(&[("hub", &url)], sync_config());

    eventually(
        Duration::from_secs(10),
        "the resync reaching page 3",
        || hub.pages().contains(&3),
    )
    .await;
    // Sessions 0..6 were on pages [0 1] [2 3] [4 5]; without session 0 they
    // are on [1 2] [3 4] [5], so session 4 is now on page 2, already read.
    let moved = hub.session_ids()[4].clone();
    hub.delete(&[0]);
    hub.cut().await;

    eventually(Duration::from_secs(20), "the resync finishing", || {
        resynced(&sync, "hub", &hub)
    })
    .await;
    assert!(
        sync.index().get_on("hub", &moved).is_some(),
        "the moved session"
    );
    assert_eq!(hub.pages(), vec![1, 2, 3, 2, 3]);
}

/// More than a page of deletions moves sessions past every page read: the
/// overlap page no longer starts with a session the resync read, so the
/// resync starts over from page 1 instead of keeping a gap.
#[tokio::test(flavor = "current_thread")]
async fn deletions_past_the_overlap_restart_the_resync() {
    let _log = TestLog::new("deletions-restart");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        hang_page: Mutex::new(Some(3)),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (_pool, sync) = follow(&[("hub", &url)], sync_config());

    eventually(
        Duration::from_secs(10),
        "the resync reaching page 3",
        || hub.pages().contains(&3),
    )
    .await;
    // Left: sessions 3, 4 and 5, on pages [3 4] [5]. Page 2 starts with 5,
    // which the resync never read; 4 would be missed without a restart.
    hub.delete(&[0, 1, 2]);
    hub.cut().await;

    eventually(Duration::from_secs(20), "the resync finishing", || {
        resynced(&sync, "hub", &hub)
    })
    .await;
    assert_eq!(
        hub.pages(),
        vec![1, 2, 3, 2, 1, 2],
        "the overlap, then from page 1"
    );
}
