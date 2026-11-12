// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The lifecycle sync reads one session list at a time per daemon
//! (agent-harbor #674, `ah_server::lifecycle_sync`), and one stuck server
//! does not hold up the others. Runs the stand-in of
//! `support/lifecycle_hub.rs`.

#[path = "support/lifecycle_hub.rs"]
mod lifecycle_hub;

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_server::lifecycle_sync::LifecycleSyncConfig;
use lifecycle_hub::{
    Hub, TestLog, entry, eventually, follow, real_sessions, resynced, start_hub, sync_config,
};

/// Two servers asking for a resync at once are listed one after the other:
/// a daemon never reads two session lists at the same time.
#[tokio::test(flavor = "current_thread")]
async fn a_daemon_reads_one_session_list_at_a_time() {
    let _log = TestLog::new("one-at-a-time");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        page_delay: Mutex::new(Duration::from_millis(150)),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    let (_pool, sync) = follow(&[("hub-a", &url), ("hub-b", &url)], sync_config());

    eventually(Duration::from_secs(15), "both resyncs finishing", || {
        resynced(&sync, "hub-a", &hub) && resynced(&sync, "hub-b", &hub)
    })
    .await;
    assert_eq!(
        hub.starts().len(),
        6,
        "three pages each: {:?}",
        hub.starts()
    );
    assert_eq!(
        hub.most_listing.load(Ordering::SeqCst),
        1,
        "the two resyncs overlapped"
    );
}

/// A server whose page never comes back, on a connection that stays up,
/// does not keep another server's resync waiting: the page times out and
/// the other server's resync runs.
#[tokio::test(flavor = "current_thread")]
async fn a_stuck_page_does_not_hold_up_another_server() {
    let _log = TestLog::new("stuck-page");
    let sessions = real_sessions().await;
    let stuck = Arc::new(Hub {
        sessions: Mutex::new(sessions.clone()),
        hang_start: Mutex::new(Some(0)),
        ..Hub::default()
    });
    let healthy = Arc::new(Hub {
        sessions: Mutex::new(sessions),
        ..Hub::default()
    });
    let (stuck_url, _stuck_server) = start_hub(stuck.clone());
    let (healthy_url, _healthy_server) = start_hub(healthy.clone());
    let config = LifecycleSyncConfig {
        list_page_timeout: Duration::from_secs(2),
        ..sync_config()
    };
    let (pool, sync) = follow(&[("hub-a", &stuck_url)], config);

    // `hub-b` joins while `hub-a`'s resync waits on its stuck page.
    eventually(Duration::from_secs(10), "hub-a's page 1 stuck", || {
        stuck.starts() == [0] && stuck.listing.load(Ordering::SeqCst) == 1
    })
    .await;
    pool.reconcile(&BTreeMap::from([
        ("hub-a".to_string(), entry(&stuck_url)),
        ("hub-b".to_string(), entry(&healthy_url)),
    ]));

    eventually(
        Duration::from_secs(15),
        "the healthy server's resync",
        || resynced(&sync, "hub-b", &healthy),
    )
    .await;
    eventually(
        Duration::from_secs(20),
        "the stuck server's resync, retried",
        || resynced(&sync, "hub-a", &stuck),
    )
    .await;
}

/// A page slower than the page timeout is not given up on for good: the
/// attempt after a timeout allows the same page twice as long, and reads it.
#[tokio::test(flavor = "current_thread")]
async fn a_page_slower_than_the_timeout_is_read_on_a_later_attempt() {
    let _log = TestLog::new("slow-page");
    let hub = Arc::new(Hub {
        sessions: Mutex::new(real_sessions().await),
        page_delay: Mutex::new(Duration::from_millis(1500)),
        ..Hub::default()
    });
    let (url, _server) = start_hub(hub.clone());
    // One page, answered in 1.5 s: the first attempt's 1 s bound misses it,
    // the second's 2 s does not.
    let config = LifecycleSyncConfig {
        list_page_size: 100,
        list_page_timeout: Duration::from_secs(1),
        ..sync_config()
    };
    let (_pool, sync) = follow(&[("hub", &url)], config);

    eventually(Duration::from_secs(20), "the slow page read", || {
        resynced(&sync, "hub", &hub)
    })
    .await;
    assert_eq!(
        hub.starts(),
        vec![0, 0],
        "one timeout, then the page is read"
    );
}
