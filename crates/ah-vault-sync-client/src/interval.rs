// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Background sync interval driver.
//!
//! The design (§"Sync Protocol", "Transport") runs sync "on a background
//! interval in the daemon". This module exposes a small, reusable driver so the
//! daemon (or any long-running host) can call [`run_interval`] to sync every
//! `interval`, falling back to polling when SSE invalidations are unavailable
//! (see [`crate::sse`]). It is deliberately transport/host-agnostic: the caller
//! supplies a closure that performs one sync pass, so the same driver works in
//! the daemon, in tests, or behind an SSE wake-up.
//!
//! ## What is tested vs deferred
//!
//! The driver mechanism (interval tick → invoke the pass → continue until the
//! cancel signal) is unit-tested here against an in-memory counter. Wiring it
//! into the live `ah-daemon` event loop is deferred (the daemon wiring is heavy
//! and out of this milestone's required-test scope); the driver is the reusable
//! `sync_once`/interval seam the design asks for, and the e2e test exercises the
//! `sync_once` path directly through the CLI.

use std::future::Future;
use std::time::Duration;

use tokio::sync::watch;

use crate::error::Result;

/// Run `pass` immediately and then every `interval` until `cancel` flips to
/// `true`. Each pass's `Result` is reported through `on_result` so the caller
/// can log/aggregate without the driver imposing a logging policy. Returns the
/// number of passes performed.
///
/// This is the reusable background seam: the daemon constructs a closure that
/// builds a [`VaultSyncClient`](crate::VaultSyncClient) and calls
/// [`sync_once`](crate::VaultSyncClient::sync_once), and hands it here.
pub async fn run_interval<F, Fut, R>(
    interval: Duration,
    mut cancel: watch::Receiver<bool>,
    mut pass: F,
    mut on_result: R,
) -> usize
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<()>>,
    R: FnMut(&Result<()>),
{
    let mut ticker = tokio::time::interval(interval);
    // The first tick fires immediately; subsequent ticks honour the interval.
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut count = 0usize;
    loop {
        if *cancel.borrow() {
            break;
        }
        tokio::select! {
            _ = ticker.tick() => {
                let result = pass().await;
                on_result(&result);
                count += 1;
            }
            changed = cancel.changed() => {
                if changed.is_err() || *cancel.borrow() {
                    break;
                }
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The driver runs the pass on each tick and stops on cancel. With a tiny
    /// interval, a few ticks elapse before we cancel, and the recorded count
    /// matches the number of passes the driver reports.
    #[tokio::test(start_paused = true)]
    async fn interval_runs_until_cancelled() {
        let (tx, rx) = watch::channel(false);
        let counter = Arc::new(AtomicUsize::new(0));
        let c2 = counter.clone();

        let driver = tokio::spawn(async move {
            run_interval(
                Duration::from_millis(10),
                rx,
                move || {
                    let c = c2.clone();
                    async move {
                        c.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }
                },
                |_res| {},
            )
            .await
        });

        // Let several intervals elapse under paused time.
        for _ in 0..5 {
            tokio::time::advance(Duration::from_millis(10)).await;
            tokio::task::yield_now().await;
        }
        tx.send(true).expect("send cancel");
        tokio::time::advance(Duration::from_millis(10)).await;

        let passes = driver.await.expect("driver joins");
        assert!(passes >= 3, "expected several passes, got {passes}");
        assert_eq!(
            passes,
            counter.load(Ordering::SeqCst),
            "reported passes match the closure invocations"
        );
    }
}
