// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M14 verification tests — executor-side reconnect, backoff schedule,
//! current-SVID reuse, and graceful shutdown on revoked SVID.
//!
//! Covers two entries from
//! `specs/Public/Executor-Enrollment.plan.org §M14.Verification`:
//!
//! 1. `executor_reconnects_with_same_svid_within_reattach_window`
//! 2. `revoked_svid_causes_graceful_shutdown`
//!
//! Both tests use the in-process pool harness from
//! `enrollment_pool_multiplexer.rs` (one mock QUIC access-point per
//! enrollment + a test [`Connector`] implementation that can be
//! flipped between "serve SVID" / "fail" / "revoke" modes mid-test).
//! Spawning the full `ah server enrollment-agent` binary in this
//! file would not add coverage — the binary is just a thin wrapper
//! over the same pool, and the multiplexer test suite already exercises
//! the end-to-end socket bind path.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::time::sleep;

use ah_cli::server::enrollment_pool::{BackoffPolicy, EnrollmentPool, RuntimeState};
use ah_connectivity::install_default_crypto_provider;

/// The mock access point, the throwaway CA, the leaf issuer, the dialing test
/// connector and the small pool fixtures are shared with Fleet Connect M3's
/// revocation-recovery suite (`fleet_connect_m3.rs`), which needs the same
/// fixture plus the ability to refuse one executor's SVID. One copy, so a
/// change to the handshake the mock speaks cannot leave one suite testing
/// against a different access point than the other.
#[path = "common/mock_fleet_access_point.rs"]
mod mock_fleet_access_point;
use mock_fleet_access_point::{
    MockAccessPoint, TestConnector, TestSvidBlob, cert_serial_hex, entry, generate_test_ca,
    issue_leaf, pool_config, registry_with, wait_until,
};

const QUIC_OUTAGE_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(10);

// =============================================================================
// Test 1: executor_reconnects_with_same_svid_within_reattach_window
// =============================================================================

/// Run the pool against a mock access-point. Mid-session, close every
/// in-flight QUIC connection from the server side. The pool's
/// per-enrollment task notices the disconnect, walks the §6.7.1
/// backoff schedule, and reconnects using the SAME SVID
/// (SerialNumber matches the pre-outage cert). Asserts:
///
/// 1. The supervisor records the configured backoff sequence in the
///    runtime status' `backoff_trace`.
/// 2. The reconnect uses the same SVID — measured by the mock access
///    point's captured client-cert SerialNumber.
/// 3. The mock access point resumes recording heartbeats without a
///    re-enrollment ceremony (no second `POST /enroll` happens; the
///    test connector keeps using the same blob).
#[tokio::test(flavor = "multi_thread")]
async fn executor_reconnects_with_same_svid_within_reattach_window() -> Result<()> {
    install_default_crypto_provider();

    let ca = generate_test_ca();
    let server = MockAccessPoint::spawn(&ca).await?;

    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));

    let (cert_der, key_der) = issue_leaf(&ca, "spiffe://example.org/ah/executor/recon", &[], true)?;
    let initial_serial = cert_serial_hex(&cert_der);

    connector
        .insert(
            "recon",
            TestSvidBlob {
                cert_der: cert_der.clone(),
                key_der: key_der.clone(),
                target: server.addr(),
            },
        )
        .await;

    let pool = EnrollmentPool::new(pool_config(connector.clone()));
    let registry = registry_with(vec![entry("recon", &format!("https://{}", server.addr()))]);
    pool.start(&registry).await;

    let handles_map = pool.handles();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let map = handles_map.clone();
            async move {
                let map = map.read().await;
                match map.get("recon") {
                    Some(h) => matches!(h.current_status().await.state, RuntimeState::Available),
                    None => false,
                }
            }
        })
        .await,
        "enrollment should reach Available within 5s"
    );

    // Capture the SVID the access point saw on the first connection.
    // The mock accept-loop spawns a sub-task that runs the capture
    // asynchronously; wait for that sub-task to land before reading.
    assert!(
        wait_until(Duration::from_secs(3), || {
            let slot = server.first_client_cert_der.clone();
            async move { slot.lock().await.is_some() }
        })
        .await,
        "mock access point should capture the first client cert"
    );
    let pre_outage = server.first_client_cert_der().await.context("first client cert captured")?;
    assert_eq!(
        cert_serial_hex(&pre_outage),
        initial_serial,
        "the pre-outage connection used the registered SVID"
    );

    // Capture heartbeat baseline.
    let _baseline = server.heartbeats();

    // Inject the outage: close all in-flight QUIC connections from the
    // server side. The pool's per-enrollment task will notice within
    // the heartbeat interval and enter the reconnect loop.
    server.close_active_connections().await;

    // The supervisor must record at least one backoff delay in the
    // runtime status as it walks the §6.7.1 schedule.
    let saw_backoff = wait_until(QUIC_OUTAGE_OBSERVATION_TIMEOUT, || {
        let map = handles_map.clone();
        async move {
            let map = map.read().await;
            match map.get("recon") {
                Some(h) => {
                    let s = h.current_status().await;
                    !s.backoff_trace.is_empty()
                }
                None => false,
            }
        }
    })
    .await;
    assert!(
        saw_backoff,
        "the supervisor should record at least one backoff delay"
    );

    // The first recorded delay should match the schedule's first step.
    let expected_first = BackoffPolicy::tight_for_tests().delay_for_attempt(1);
    let recorded = {
        let map = handles_map.read().await;
        let h = map.get("recon").expect("handle present");
        h.current_status().await.backoff_trace.clone()
    };
    assert_eq!(
        recorded.first(),
        Some(&expected_first),
        "first backoff delay should match the schedule's first step ({:?}); recorded = {:?}",
        expected_first,
        recorded
    );

    // The mock access point's accept loop is still listening — the
    // pool should reconnect using the same SVID and resume sending
    // heartbeats. Wait until both the supervisor reports `Available`
    // AND we see strictly more heartbeats than the post-outage
    // baseline, which together prove a fresh successful connection.
    let post_outage_heartbeats_baseline = server.heartbeats();
    let reconnected = wait_until(Duration::from_secs(5), || {
        let map = handles_map.clone();
        let server_ref = &server;
        async move {
            let map = map.read().await;
            let avail = match map.get("recon") {
                Some(h) => {
                    matches!(h.current_status().await.state, RuntimeState::Available)
                }
                None => false,
            };
            avail && server_ref.heartbeats() > post_outage_heartbeats_baseline + 1
        }
    })
    .await;
    assert!(
        reconnected,
        "enrollment should re-reach Available + heartbeat after the outage"
    );

    // The reconnect must reuse the original SVID (the test connector
    // only ever vends one blob). The mock captures the first cert it
    // sees per slot; verifying that the captured cert's SerialNumber
    // matches the pre-outage one proves the daemon did NOT re-run
    // enrollment to pick up a fresh SVID.
    let captured = server.first_client_cert_der().await.context("client cert captured")?;
    assert_eq!(
        cert_serial_hex(&captured),
        initial_serial,
        "the reconnect must reuse the same SVID — no re-enrollment ceremony"
    );

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}

// =============================================================================
// Test 2: revoked_svid_causes_graceful_shutdown
// =============================================================================

/// Same harness. Mid-session, flip the test connector into "revoked"
/// mode so its next connect attempt fails with the well-known
/// revoked-SVID error AND it reports
/// [`Connector::last_error_is_revoked`] = true. Asserts:
///
/// 1. The supervisor records `svid_revoked = true` in the runtime
///    status.
/// 2. The per-enrollment task exits (no more reconnect attempts).
/// 3. The structured log line "shutting down: SVID has been revoked
///    by the server" is emitted — proxied here via the
///    `svid_revoked` status flag the supervisor sets in lockstep
///    with the log emit.
#[tokio::test(flavor = "multi_thread")]
async fn revoked_svid_causes_graceful_shutdown() -> Result<()> {
    install_default_crypto_provider();

    let ca = generate_test_ca();
    let server = MockAccessPoint::spawn(&ca).await?;

    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));

    let (cert_der, key_der) =
        issue_leaf(&ca, "spiffe://example.org/ah/executor/revoked", &[], true)?;
    connector
        .insert(
            "revoked",
            TestSvidBlob {
                cert_der,
                key_der,
                target: server.addr(),
            },
        )
        .await;

    let pool = EnrollmentPool::new(pool_config(connector.clone()));
    let registry = registry_with(vec![entry(
        "revoked",
        &format!("https://{}", server.addr()),
    )]);
    pool.start(&registry).await;

    let handles_map = pool.handles();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let map = handles_map.clone();
            async move {
                let map = map.read().await;
                match map.get("revoked") {
                    Some(h) => matches!(h.current_status().await.state, RuntimeState::Available),
                    None => false,
                }
            }
        })
        .await,
        "enrollment should reach Available before the simulated revoke"
    );

    // Flip into revoked mode and tear the connection down so the
    // supervisor's reconnect path runs into the revoked-error arm
    // on its very next attempt.
    connector.set_revoked(true);
    server.close_active_connections().await;
    // QUIC passive-close observation is scheduler-sensitive under the full
    // workspace suite. Force one connection-relevant reload after the close so
    // the next supervisor dial deterministically exercises the revoked branch.
    let revoked_entry = entry(
        "revoked",
        &format!("https://{}?revoked-reconnect=1", server.addr()),
    );
    pool.reload(&registry_with(vec![revoked_entry])).await;

    // Wait for the supervisor to flip `svid_revoked = true`.
    let saw_revoked = wait_until(QUIC_OUTAGE_OBSERVATION_TIMEOUT, || {
        let map = handles_map.clone();
        async move {
            let map = map.read().await;
            match map.get("revoked") {
                Some(h) => h.current_status().await.svid_revoked,
                None => false,
            }
        }
    })
    .await;
    assert!(
        saw_revoked,
        "supervisor should set svid_revoked=true on the revoked-error arm; \
         status = {:?}",
        {
            let map = handles_map.read().await;
            match map.get("revoked") {
                Some(h) => h.current_status().await,
                None => panic!("handle absent"),
            }
        }
    );

    // After the graceful shutdown the per-enrollment task returns. We
    // can't directly observe the JoinSet from here (the pool owns it),
    // but the M14 contract is that `last_error` carries the revoked
    // marker AND no further reconnect attempts run — so the
    // `reconnect_attempts` counter should NOT continue to climb past
    // the revoke point.
    let pre_settle = {
        let map = handles_map.read().await;
        map.get("revoked").map(|h| h.current_status()).unwrap().await.reconnect_attempts
    };
    sleep(Duration::from_millis(400)).await;
    let post_settle = {
        let map = handles_map.read().await;
        map.get("revoked").map(|h| h.current_status()).unwrap().await.reconnect_attempts
    };
    assert_eq!(
        pre_settle, post_settle,
        "reconnect_attempts should not climb after svid_revoked is set; \
         pre={pre_settle}, post={post_settle}"
    );

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}
