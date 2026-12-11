// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the remote proxy's two outboxes to the hub share: the usage feed
//! ([`super::usage_feed`], LRC-AREQ1) and the limit-observation outbox
//! ([`super::limit_outbox`], `specs/Account-Limits-Dashboard.md` AL17 sink (c),
//! "Delivery to the hub"). Both wait the same way after a failed post
//! ([`RetryPolicy`]), on a clock a test can drive ([`FeedClock`]), and keep
//! what the hub has not taken in an owner-only file of the state directory,
//! written atomically at most every [`SPILL_INTERVAL`] (`write_owner_only`).

use std::fmt;
use std::path::Path;
use std::time::Duration;

use futures::future::BoxFuture;

use super::state::write_atomic;

/// The mode of an outbox's file: it may hold account names and session ids,
/// so only the proxy's user reads it.
pub(crate) const OUTBOX_FILE_MODE: u32 = 0o600;

/// The shortest time between two writes of an outbox's backlog file: what a
/// crash during an outage can lose at most, against rewriting a file of up to
/// its byte bound on every record.
pub const SPILL_INTERVAL: Duration = Duration::from_secs(5);

/// How an outbox waits between posts that got no answer or a transient one
/// (the usage feed, [`super::usage_feed`] "The backlog"; the limit-observation
/// outbox, [`super::limit_outbox`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// The wait after the first failed post; each later one waits twice the
    /// one before, up to [`Self::max_backoff`].
    pub first_backoff: Duration,
    /// The longest wait between two posts: how long a hub that answers again
    /// waits at most for the proxy's next post.
    pub max_backoff: Duration,
}

impl Default for RetryPolicy {
    /// 1 second, doubling to 30 seconds: a hub restart of a few seconds is
    /// caught within a few seconds, and an outage of hours costs one refused
    /// connection every 30 seconds.
    fn default() -> Self {
        Self {
            first_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(30),
        }
    }
}

impl RetryPolicy {
    /// The wait after failed post number `failures` in a row (1 for the
    /// first).
    pub(crate) fn backoff(&self, failures: u32) -> Duration {
        let factor = 1u32.checked_shl(failures.saturating_sub(1)).unwrap_or(u32::MAX);
        self.first_backoff.saturating_mul(factor).min(self.max_backoff)
    }
}

/// The time an outbox waits on: tokio's clock in the proxy
/// ([`TokioClock`]), or a test's, so a test can run an outage of minutes
/// against a real server without pausing tokio's clock under real network
/// I/O.
pub trait FeedClock: Send + Sync + fmt::Debug {
    /// The time since an origin of the clock's choosing; never decreases.
    fn now(&self) -> Duration;
    /// Complete once `wait` has passed on this clock.
    fn sleep(&self, wait: Duration) -> BoxFuture<'static, ()>;
}

/// [`FeedClock`] on tokio's clock (`tokio::time`).
#[derive(Debug, Clone, Copy)]
pub struct TokioClock {
    origin: tokio::time::Instant,
}

impl TokioClock {
    /// A clock whose origin is now.
    pub fn new() -> Self {
        Self {
            origin: tokio::time::Instant::now(),
        }
    }
}

impl Default for TokioClock {
    fn default() -> Self {
        Self::new()
    }
}

impl FeedClock for TokioClock {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep(&self, wait: Duration) -> BoxFuture<'static, ()> {
        Box::pin(tokio::time::sleep(wait))
    }
}

/// Complete after `wait` on `clock`; never without one.
pub(crate) async fn sleep_for(clock: &dyn FeedClock, wait: Option<Duration>) {
    match wait {
        Some(wait) => clock.sleep(wait).await,
        None => futures::future::pending().await,
    }
}

/// Write `bytes` to `path` atomically with mode `0600` (`write_atomic`) on a
/// blocking thread. The error is a description fit for a log line: it names
/// the failure, never the content.
pub(crate) async fn write_owner_only(path: &Path, bytes: Vec<u8>) -> Result<(), String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        write_atomic(&path, &bytes, OUTBOX_FILE_MODE).map_err(|error| error.to_string())
    })
    .await
    .unwrap_or_else(|error| Err(format!("writer failed: {error}")))
}
