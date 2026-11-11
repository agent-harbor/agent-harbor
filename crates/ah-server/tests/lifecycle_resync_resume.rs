// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The lifecycle sync's resync against a slow or changing server
//! (agent-harbor #674 and #675, `ah_server::lifecycle_sync`): a dropped
//! resync resumes where it stopped, after a backoff, and the session list
//! moving meanwhile loses nothing.
//!
//! A server too busy to answer its health probe used to be re-listed from
//! page 1 by every daemon each time the probe failed, which kept it busy.
//! These tests run the stand-in of `support/lifecycle_hub.rs` with six
//! sessions, read three at a time. Each page after the first starts one
//! session inside the one before (an `offset`), so they start at 0, 2 and 4.

#[path = "support/lifecycle_hub.rs"]
mod lifecycle_hub;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_server::lifecycle_sync::LifecycleSync;
use ah_server::server_pool::{ConnectionState, FailureKind};
use lifecycle_hub::{
    Hub, RESYNC_CURSOR, RETRY_FLOOR, TestLog, eventually, follow, real_sessions, resynced, retried,
    start_hub, sync_config,
};
use tokio::time::Instant;

/// Wait for the resync to finish, then name the sessions the server lists
/// that the index lacks.
async fn missing_after_resync(sync: &LifecycleSync, hub: &Hub) -> Vec<String> {
    eventually(Duration::from_secs(20), "the resync finishing", || {
        sync.index()
            .sync_status_of("hub")
            .is_some_and(|status| status.full_resyncs >= 1)
    })
    .await;
    hub.session_ids()
        .into_iter()
        .filter(|id| sync.index().get_on("hub", id).is_none())
        .collect()
}

/// A resync whose connection is cut after 2 of its 3 pages resumes with the
/// third, never at the top of the list. The retry waits out the resync
/// backoff, and the feed reopens from the resync's own cursor, so the server
/// is not asked for a second resync.
#[tokio::test(flavor = "current_thread")]
async fn an_interrupted_resync_resumes_at_the_next_page() {
    let _log = TestLog::new("resume");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        hang_start: Mutex::new(Some(4)),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (_pool, sync) = follow(&[("hub", &url)], sync_config());

    eventually(
        Duration::from_secs(10),
        "the resync reaching its last page",
        || hub.starts().contains(&4),
    )
    .await;
    let cut_at = Instant::now();
    hub.cut().await;

    eventually(Duration::from_secs(20), "the resync finishing", || {
        resynced(&sync, "hub", &hub)
    })
    .await;
    assert_eq!(
        hub.starts(),
        vec![0, 2, 4, 4],
        "after 2 pages the resync resumes with the third"
    );
    let (_, again) = retried(&hub.page_requests(), 4);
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
/// stopped; the pages read before the probe failed are not read again.
#[tokio::test(flavor = "current_thread")]
async fn a_probe_timeout_during_a_page_does_not_restart_the_resync() {
    let _log = TestLog::new("probe-timeout");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        hang_start: Mutex::new(Some(4)),
        hang_stalls_probe: AtomicBool::new(true),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (pool, sync) = follow(&[("hub", &url)], sync_config());

    eventually(
        Duration::from_secs(10),
        "the probe failing during the last page",
        || {
            hub.starts().contains(&4)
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
        hub.starts(),
        vec![0, 2, 4, 4],
        "the resync resumes where the probe timeout dropped it"
    );
    let status = sync.index().sync_status_of("hub").expect("sync status");
    assert_eq!(status.full_resyncs, 1, "{status:?}");
}

/// Sessions deleted from the pages already read, while the resync waits,
/// pull the next ones up onto them. The resumed resync's page starts with a
/// session it has not read, so it reads further up the list: the index ends
/// up with every session the server still lists.
#[tokio::test(flavor = "current_thread")]
async fn a_deletion_while_the_resync_waits_loses_no_session() {
    let _log = TestLog::new("deletion");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        hang_start: Mutex::new(Some(4)),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (_pool, sync) = follow(&[("hub", &url)], sync_config());

    eventually(
        Duration::from_secs(10),
        "the resync reaching its last page",
        || hub.starts().contains(&4),
    )
    .await;
    // Sessions 0..=4 are read. Without sessions 0 and 1, session 5 (never
    // read) is at 3, and the page at 4 is empty.
    let moved = hub.session_ids()[5].clone();
    hub.delete(&[0, 1]);
    hub.cut().await;

    let missing = missing_after_resync(&sync, &hub).await;
    assert!(
        missing.is_empty(),
        "sessions the resync missed: {missing:?}"
    );
    assert!(
        sync.index().get_on("hub", &moved).is_some(),
        "the moved session"
    );
    assert_eq!(
        hub.starts(),
        vec![0, 2, 4, 4, 1],
        "the page at 4, then one further up"
    );
}

/// More than a page of deletions while the resync waits moves sessions up
/// past the page before the one it resumes at: it reads further up until a
/// page starts with a session it has read, here the top of the list.
#[tokio::test(flavor = "current_thread")]
async fn deletions_past_a_page_send_the_resync_further_up() {
    let _log = TestLog::new("deletions-further-up");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        hang_start: Mutex::new(Some(4)),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (_pool, sync) = follow(&[("hub", &url)], sync_config());

    eventually(
        Duration::from_secs(10),
        "the resync reaching its last page",
        || hub.starts().contains(&4),
    )
    .await;
    // Left: sessions 3, 4 and 5, at 0..=2; session 5 was never read.
    hub.delete(&[0, 1, 2]);
    hub.cut().await;

    let missing = missing_after_resync(&sync, &hub).await;
    assert!(
        missing.is_empty(),
        "sessions the resync missed: {missing:?}"
    );
    assert_eq!(
        hub.starts(),
        vec![0, 2, 4, 4, 0],
        "the page at 4, then the top"
    );
}

/// A session deleted from a page already read while the resync reads the
/// next one, with no interruption, pulls a session up onto the page read
/// (agent-harbor #675). The next page starts with a session not read, so the
/// resync reads further up before going on.
#[tokio::test(flavor = "current_thread")]
async fn a_deletion_during_the_resync_loses_no_session() {
    let _log = TestLog::new("deletion-during");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        // Sessions 0..=2 are read; without session 0, session 3 moves up to
        // 2, onto the page read.
        delete_before_start: Mutex::new(vec![(2, vec![0])]),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (_pool, sync) = follow(&[("hub", &url)], sync_config());

    let missing = missing_after_resync(&sync, &hub).await;
    assert!(
        missing.is_empty(),
        "sessions the resync missed: {missing:?}"
    );
    assert_eq!(hub.starts(), vec![0, 2, 0, 2], "the top again, then on");
}

/// More than a page of sessions deleted while the resync reads the next page
/// moves sessions past every page read: the next page is empty, and the
/// resync reads from the top again.
#[tokio::test(flavor = "current_thread")]
async fn deletions_of_more_than_a_page_during_the_resync_lose_no_session() {
    let _log = TestLog::new("deletions-during");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        // Left: sessions 4 and 5, neither read.
        delete_before_start: Mutex::new(vec![(2, vec![0, 1, 2, 3])]),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (_pool, sync) = follow(&[("hub", &url)], sync_config());

    let missing = missing_after_resync(&sync, &hub).await;
    assert!(
        missing.is_empty(),
        "sessions the resync missed: {missing:?}"
    );
    assert_eq!(hub.starts(), vec![0, 2, 0], "the top again");
}

/// Fifteen sessions: the six of [`real_sessions`] over and over, each with
/// an id of its own.
async fn fifteen_sessions() -> Vec<ah_rest_api_contract::Session> {
    let sessions = real_sessions().await;
    (0..15)
        .map(|n| {
            let mut session = sessions[n % sessions.len()].clone();
            session.id = format!("{}-{n}", session.id);
            session
        })
        .collect()
}

/// Deletions before two pages in a row: the first page that does not start
/// with a session read is put aside, so its sessions cannot vouch for the
/// next one, which starts with one of them while a session above it was
/// never read.
#[tokio::test(flavor = "current_thread")]
async fn deletions_before_two_pages_in_a_row_lose_no_session() {
    let _log = TestLog::new("deletions-in-a-row");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(fifteen_sessions().await),
        delete_before_start: Mutex::new(vec![
            // Sessions 0..=10 are read; without 8 and 9 the page at 10
            // starts with 12, and 11 (now at 9) was skipped.
            (10, vec![8, 9]),
            // The resync goes back to 7. Without 0, 1 and 2 the page there
            // starts with 12 again, and 11 is at 6.
            (7, vec![0, 1, 2]),
        ]),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (_pool, sync) = follow(&[("hub", &url)], sync_config());

    let missing = missing_after_resync(&sync, &hub).await;
    assert!(
        missing.is_empty(),
        "sessions the resync missed: {missing:?}"
    );
    assert_eq!(hub.starts(), vec![0, 2, 4, 6, 8, 10, 7, 4, 6, 8]);
}

/// A server from before `offset` is read by page number. A resync of it
/// that is cut resumes by reading its last page again, as before #675.
#[tokio::test(flavor = "current_thread")]
async fn a_server_without_offset_is_read_by_page() {
    let _log = TestLog::new("by-page");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        hang_start: Mutex::new(Some(3)),
        by_page: AtomicBool::new(true),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (_pool, sync) = follow(&[("hub", &url)], sync_config());

    eventually(
        Duration::from_secs(10),
        "the resync reaching page 2",
        || hub.starts().contains(&3),
    )
    .await;
    hub.cut().await;

    let missing = missing_after_resync(&sync, &hub).await;
    assert!(
        missing.is_empty(),
        "sessions the resync missed: {missing:?}"
    );
    assert_eq!(hub.starts(), vec![0, 3, 0, 3], "page 1 again, then page 2");
}
