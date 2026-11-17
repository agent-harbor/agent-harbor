// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hub that accepts every connection and then drops it must be retried on the
//! climbing §6.7.1 schedule, not on its first step every time.
//!
//! 2026-11-13: a daemon redialled such a hub about once a second for two days
//! (the schedule restarted at 1 s after every accepted connection) and leaked a
//! UDP socket per redial until the host ran out of ephemeral ports
//! (`issues/2026-11-14-the-enrollment-pool-leaks-a-quic-udp-socket-per-reconnect.org`).
//!
//! No new mocks: this reuses the mock access point and test connector the
//! reconnect suite (`enrollment_daemon_reconnect.rs`) already runs the real pool
//! against, for the same reason given there.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Result;

use ah_cli::server::enrollment_pool::{EnrollmentPool, RuntimeState};
use ah_connectivity::install_default_crypto_provider;

#[path = "common/mock_fleet_access_point.rs"]
mod mock_fleet_access_point;
use mock_fleet_access_point::{
    MockAccessPoint, TestConnector, TestSvidBlob, entry, generate_test_ca, issue_leaf, pool_config,
    registry_with, wait_until,
};

#[tokio::test(flavor = "multi_thread")]
async fn a_hub_that_drops_every_connection_is_retried_on_the_climbing_schedule() -> Result<()> {
    install_default_crypto_provider();
    let ca = generate_test_ca();
    let server = MockAccessPoint::spawn(&ca).await?;
    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));
    let (cert_der, key_der) = issue_leaf(&ca, "spiffe://example.org/ah/executor/flap", &[], true)?;
    connector
        .insert(
            "flap",
            TestSvidBlob {
                cert_der,
                key_der,
                target: server.addr(),
            },
        )
        .await;

    // Default stability window (60 s): every connection here lives milliseconds.
    let pool = EnrollmentPool::new(pool_config(connector.clone()));
    let registry = registry_with(vec![entry("flap", &format!("https://{}", server.addr()))]);
    pool.start(&registry).await;
    let handles = pool.handles();

    // Heartbeat count at the last close issued; the next close needs a newer one.
    let closed_at = AtomicU64::new(0);
    for round in 0..3usize {
        // Wait until the previous `round` drops have been noticed (one backoff is
        // recorded per drop) and the enrollment is connected again, then have the
        // hub drop that connection. Not keyed on `stable_id`: quinn derives it from
        // an allocation address, which a new connection can reuse.
        assert!(
            wait_until(Duration::from_secs(10), || {
                let handles = handles.clone();
                async move {
                    let map = handles.read().await;
                    let Some(h) = map.get("flap") else {
                        return false;
                    };
                    let s = h.current_status().await;
                    matches!(s.state, RuntimeState::Available) && s.backoff_trace.len() >= round
                }
            })
            .await,
            "round {round}: the enrollment reconnects"
        );
        // Drop the connection only once the hub has seen a heartbeat on it: that
        // proves the Hello exchange is over, so the pool classes the end of this
        // connection as a dropped connection (the `Disconnected` outcome), not a
        // failed Hello (which retries at the first step by design). The same gate
        // covers the mock registering a connection from its own sub-task: a close
        // issued earlier can find nothing to close. A close only repeats if the
        // pool has not noticed it and a further heartbeat arrived.
        assert!(
            wait_until(Duration::from_secs(15), || {
                let handles = handles.clone();
                let server = &server;
                let closed_at = &closed_at;
                async move {
                    let map = handles.read().await;
                    let Some(h) = map.get("flap") else {
                        return false;
                    };
                    if h.current_status().await.backoff_trace.len() > round {
                        return true;
                    }
                    let heartbeats = server.heartbeats();
                    if heartbeats > closed_at.load(Ordering::SeqCst) {
                        closed_at.store(heartbeats, Ordering::SeqCst);
                        server.close_active_connections().await;
                    }
                    false
                }
            })
            .await,
            "round {round}: the drop is noticed"
        );
    }

    // Each drop is the same outage continuing, so the waits climb the schedule.
    assert!(
        wait_until(Duration::from_secs(10), || {
            let handles = handles.clone();
            async move {
                let map = handles.read().await;
                match map.get("flap") {
                    Some(h) => h.current_status().await.backoff_trace.len() >= 3,
                    None => false,
                }
            }
        })
        .await,
        "three drops record three waits"
    );
    let trace = handles.read().await.get("flap").unwrap().current_status().await.backoff_trace;
    // Not an exact sequence: a transient failure between drops would add or
    // reset an entry. What matters is that the waits climb past the first step
    // (10 ms here): a schedule that restarts at its first step after every
    // dropped connection never does, whatever the timing.
    assert_eq!(trace[0], Duration::from_millis(10), "{trace:?}");
    assert!(
        trace.iter().any(|d| *d >= Duration::from_millis(20)),
        "the schedule restarted at its first step after every dropped connection: {trace:?}"
    );
    Ok(())
}
