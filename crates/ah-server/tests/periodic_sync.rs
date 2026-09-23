// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test for the daemon's background credential-sync driver
//! (milestone M14): the daemon wires `ah-vault-sync-client::run_interval` into
//! its lifecycle so an enrolled, logged-in host syncs on a config-driven
//! interval and stops cleanly on shutdown.
//!
//! The driver is deliberately decoupled from *how* a single pass syncs (the
//! daemon's production wiring builds a `VaultSyncClient` and calls `sync_once`),
//! so this test injects a **fake** sync pass and uses tokio's
//! paused/virtual time — the assertion is deterministic, not wall-clock-flaky.

#![allow(clippy::disallowed_methods)] // Test prints diagnostics.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_server::vault_sync::{PeriodicSyncConfig, spawn_periodic_sync};

/// test_daemon_runs_periodic_sync — the daemon's background-sync driver invokes
/// sync on its interval and halts on shutdown.
///
/// Under paused time we start the driver with a 30s interval and a fake pass
/// that counts invocations, advance virtual time by several intervals (asserting
/// the pass count grows with the ticks), then shut the driver down and assert it
/// (a) reports a pass count matching the observed invocations and (b) performs
/// no further passes after shutdown.
#[tokio::test(start_paused = true)]
async fn test_daemon_runs_periodic_sync() {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = counter.clone();

    // Start the daemon background-sync driver with an injected fake sync pass.
    let handle = spawn_periodic_sync(
        PeriodicSyncConfig::new(Duration::from_secs(30)),
        move || {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        },
    );

    // The first tick fires immediately on start.
    tokio::task::yield_now().await;
    let after_start = counter.load(Ordering::SeqCst);
    assert!(
        after_start >= 1,
        "an immediate sync pass should run on start, got {after_start}"
    );

    // Advance virtual time by several intervals; each tick runs another pass.
    for _ in 0..5 {
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::task::yield_now().await;
    }
    let after_ticks = counter.load(Ordering::SeqCst);
    assert!(
        after_ticks > after_start,
        "the driver must run additional passes on its interval ({after_ticks} > {after_start})"
    );

    // Shut the driver down cleanly; it reports the number of passes it ran.
    let reported = handle.shutdown().await;
    let final_count = counter.load(Ordering::SeqCst);
    assert_eq!(
        reported, final_count,
        "reported passes must match the injected pass invocations"
    );
    assert!(reported >= 3, "expected several passes, got {reported}");

    // After shutdown the driver halts: advancing time runs no further passes.
    for _ in 0..3 {
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(
        counter.load(Ordering::SeqCst),
        final_count,
        "no further passes may run after shutdown"
    );
}
