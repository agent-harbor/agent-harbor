// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Daemon-side background vault credential sync (milestone M14).
//!
//! The Platform Login & Credential Sync design
//! (`specs/Public/Platform-Login-and-Credential-Sync.md`, §"Sync Protocol" →
//! "Transport") runs credential sync "on a background interval in the daemon",
//! so an enrolled, logged-in host keeps its synced credentials fresh without an
//! explicit `ah credentials sync`. This module wires the reusable
//! [`ah_vault_sync_client::run_interval`] driver into the daemon's lifecycle:
//!
//! - [`PeriodicSyncConfig`] carries the config-driven interval.
//! - [`PeriodicSyncHandle`] is the shutdown control: dropping it (or calling
//!   [`PeriodicSyncHandle::shutdown`]) flips a [`watch`] cancel channel so the
//!   driver stops cleanly at the next tick boundary, then the spawned task is
//!   awaited to completion.
//! - [`spawn_periodic_sync`] starts the driver on the current tokio runtime,
//!   running a caller-supplied async **sync pass** every interval until
//!   shutdown. The daemon's startup wiring supplies a pass that builds a
//!   [`ah_vault_sync_client::VaultSyncClient`] and calls
//!   [`sync_once`](ah_vault_sync_client::VaultSyncClient::sync_once); tests
//!   inject a fake pass so the behaviour is verified deterministically under
//!   paused/virtual time (no wall-clock flakiness).
//!
//! The driver is intentionally decoupled from how a single pass is performed:
//! the daemon owns "when" (the interval + clean shutdown) while the pass owns
//! "what" (open the vault, run `sync_once`). That keeps this module free of any
//! credential/crypto logic and makes it trivially testable.

use std::future::Future;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use ah_vault_sync_client::run_interval;

/// Configuration for the daemon's background credential sync.
#[derive(Debug, Clone)]
pub struct PeriodicSyncConfig {
    /// How often to run a sync pass. Config-driven (the
    /// `credentials.sync-interval` key per the design's "Storage Layout and
    /// Configuration"); the daemon resolves it from config and passes it here.
    pub interval: Duration,
}

impl PeriodicSyncConfig {
    /// Build a config from an interval.
    pub fn new(interval: Duration) -> Self {
        Self { interval }
    }
}

/// A running background-sync driver's shutdown control.
///
/// The driver stops when this handle is told to shut down (or dropped): the
/// cancel signal flips, the [`run_interval`] loop exits at its next select
/// boundary, and the spawned task finishes. [`shutdown`](Self::shutdown) awaits
/// that finish and returns the number of passes the driver ran, which the test
/// asserts on.
pub struct PeriodicSyncHandle {
    cancel: watch::Sender<bool>,
    task: Option<JoinHandle<usize>>,
}

impl PeriodicSyncHandle {
    /// Signal the driver to stop and await its completion, returning the number
    /// of sync passes it performed. Idempotent: a second call returns 0.
    pub async fn shutdown(mut self) -> usize {
        // Flip the cancel flag; ignore the error that occurs if the driver
        // already exited (its receiver was dropped).
        let _ = self.cancel.send(true);
        match self.task.take() {
            Some(task) => match task.await {
                Ok(count) => {
                    info!(passes = count, "vault background sync stopped");
                    count
                }
                Err(err) => {
                    warn!(error = %err, "vault background sync task join failed");
                    0
                }
            },
            None => 0,
        }
    }
}

impl Drop for PeriodicSyncHandle {
    fn drop(&mut self) {
        // Best-effort: flip the cancel flag so a handle dropped without an
        // explicit `shutdown().await` still stops the driver. We cannot await
        // the task in `Drop`; the driver observes the flag and exits.
        let _ = self.cancel.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Spawn the daemon's periodic credential-sync driver.
///
/// Runs `pass` immediately and then every `config.interval` until the returned
/// [`PeriodicSyncHandle`] is shut down (or dropped). `pass` performs one sync
/// pass and returns its `Result`; a failed pass is logged and does **not** stop
/// the driver (a transient platform/network error must not kill background
/// sync — the next tick retries), matching the daemon uploader's
/// retry-not-fatal policy.
///
/// `pass` is a `FnMut` returning a future, so the daemon supplies a closure that
/// builds a [`ah_vault_sync_client::VaultSyncClient`] from the host's enrolled
/// session and calls
/// [`sync_once`](ah_vault_sync_client::VaultSyncClient::sync_once); tests supply
/// a fake pass (e.g. incrementing a counter) to verify the interval + shutdown
/// behaviour deterministically.
pub fn spawn_periodic_sync<F, Fut>(config: PeriodicSyncConfig, pass: F) -> PeriodicSyncHandle
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = ah_vault_sync_client::Result<()>> + Send,
{
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let interval = config.interval;

    let task = tokio::spawn(async move {
        info!(
            interval_secs = interval.as_secs_f64(),
            "starting vault background sync"
        );
        run_interval(interval, cancel_rx, pass, |result| {
            if let Err(err) = result {
                // A failed pass is logged but never fatal to the driver.
                warn!(error = %err, "vault background sync pass failed; will retry next tick");
            } else {
                debug!("vault background sync pass ok");
            }
        })
        .await
    });

    PeriodicSyncHandle {
        cancel: cancel_tx,
        task: Some(task),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The driver runs the injected pass on its interval and stops cleanly on
    /// shutdown. Uses paused/virtual time so the assertion is deterministic and
    /// not wall-clock-flaky: we advance time by several intervals, then shut the
    /// driver down and assert the reported pass count matches the observed
    /// invocations.
    #[tokio::test(start_paused = true)]
    async fn periodic_sync_runs_on_interval_and_stops_on_shutdown() {
        let counter = Arc::new(AtomicUsize::new(0));
        let c = counter.clone();

        let handle = spawn_periodic_sync(
            PeriodicSyncConfig::new(Duration::from_secs(60)),
            move || {
                let c = c.clone();
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        );

        // The first tick fires immediately; let it run.
        tokio::task::yield_now().await;
        // Advance several intervals under virtual time.
        for _ in 0..4 {
            tokio::time::advance(Duration::from_secs(60)).await;
            tokio::task::yield_now().await;
        }

        let passes = handle.shutdown().await;
        assert!(
            passes >= 3,
            "expected several passes over the advanced intervals, got {passes}"
        );
        assert_eq!(
            passes,
            counter.load(Ordering::SeqCst),
            "reported passes must match the injected pass invocations"
        );
    }

    /// A failing pass does not stop the driver: it keeps ticking and the failure
    /// is surfaced via the result callback (logged), so background sync survives
    /// transient platform/network errors.
    #[tokio::test(start_paused = true)]
    async fn failing_pass_does_not_stop_the_driver() {
        let counter = Arc::new(AtomicUsize::new(0));
        let c = counter.clone();

        let handle = spawn_periodic_sync(
            PeriodicSyncConfig::new(Duration::from_secs(10)),
            move || {
                let c = c.clone();
                async move {
                    let n = c.fetch_add(1, Ordering::SeqCst);
                    if n.is_multiple_of(2) {
                        Err(ah_vault_sync_client::SyncError::Sse("simulated".into()))
                    } else {
                        Ok(())
                    }
                }
            },
        );

        tokio::task::yield_now().await;
        for _ in 0..4 {
            tokio::time::advance(Duration::from_secs(10)).await;
            tokio::task::yield_now().await;
        }

        let passes = handle.shutdown().await;
        // Despite alternating failures, the driver kept running every interval.
        assert!(
            passes >= 3,
            "driver must keep ticking through failures, got {passes}"
        );
    }
}
