// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's notification-injection wake: the daemon holds a wait for
//! the session's queue, and the recorder looks at the queue when the wait
//! answers, not every [`crate::notification_inject::OFFER_INTERVAL`]
//! (`specs/Auto-Daemonization.md` § "Work that runs once per host", RA-M4).
//!
//! A waiter task asks the daemon's `tui-inject` route to hold a wait
//! ([`DrainRequest::watch`]) and nudges the recorder when the queue changed.
//! While the task holds a wait ([`WakeWaiter::holding`]) the recorder polls
//! nothing; whenever it does not — no daemon route here, the daemon refuses
//! or does not support the wait, the daemon is away — the recorder polls at
//! the old interval, so an injection is never later than it was.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_notification_routing::drain_endpoint::{
    DrainClientError, DrainRequest, DrainResponse, MAX_WAIT,
};
use ah_notification_routing::session_reader::{
    DaemonQueueReader, DaemonQueueRoute, DrainRoute, exchange_route,
};
use tokio::sync::mpsc;
use tracing::debug;

const COMPONENT: &str = "ah-tui";
const OPERATION: &str = "tui_inject_wake";

/// How long the task waits before asking a daemon that did not answer again.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// The waiter task of one recording, and what it tells the recorder.
#[derive(Debug)]
pub struct WakeWaiter {
    wakes: mpsc::Receiver<()>,
    holding: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl WakeWaiter {
    /// The waiter on the daemon of this process's session, `None` when the
    /// environment holds no route to it (the recorder then polls).
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let route = DaemonQueueRoute::from_env(DaemonQueueReader::TuiInject)?;
        Some(Self::spawn(DrainRoute::Daemon(route)))
    }

    /// A waiter over `route`.
    #[must_use]
    pub fn spawn(route: DrainRoute) -> Self {
        Self::spawn_with(move |request| {
            let route = route.clone();
            async move { exchange_route(&route, &request).await }
        })
    }

    /// A waiter over `exchange`, which answers one request.
    pub fn spawn_with<F, Fut>(exchange: F) -> Self
    where
        F: FnMut(DrainRequest) -> Fut + Send + 'static,
        Fut: Future<Output = Result<DrainResponse, DrainClientError>> + Send + 'static,
    {
        let (nudge, wakes) = mpsc::channel(1);
        let holding = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(run(exchange, nudge, Arc::clone(&holding), RETRY_AFTER));
        Self {
            wakes,
            holding,
            task,
        }
    }

    /// Whether the daemon holds a wait right now, so that nothing needs to
    /// poll.
    #[must_use]
    pub fn holding(&self) -> bool {
        self.holding.load(Ordering::Acquire)
    }

    /// The next time the queue may have changed (or the wait was lost).
    /// Pending forever once the task has ended.
    pub async fn changed(&mut self) {
        if self.wakes.recv().await.is_none() {
            std::future::pending::<()>().await;
        }
    }
}

impl Drop for WakeWaiter {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The waiter task: hold waits on the queue version, nudge on a change, and
/// nudge when a held wait is lost so the recorder's poll takes over at once.
async fn run<F, Fut>(
    mut exchange: F,
    nudge: mpsc::Sender<()>,
    holding: Arc<AtomicBool>,
    retry_after: Duration,
) where
    F: FnMut(DrainRequest) -> Fut,
    Fut: Future<Output = Result<DrainResponse, DrainClientError>>,
{
    let mut version = 0;
    loop {
        if nudge.is_closed() {
            return;
        }
        match exchange(DrainRequest::watch(version, MAX_WAIT)).await {
            Ok(DrainResponse::Waited {
                changed,
                version: seen,
            }) => {
                holding.store(true, Ordering::Release);
                version = seen;
                if changed {
                    let _ = nudge.try_send(());
                }
            }
            Ok(answer) => {
                // The daemon does not hold this wait (an older daemon, a
                // refusal): the recorder polls for the rest of the recording.
                debug!(
                    component = COMPONENT,
                    operation = OPERATION,
                    "the daemon does not hold a queue wait ({answer:?}); the recorder polls"
                );
                holding.store(false, Ordering::Release);
                let _ = nudge.try_send(());
                return;
            }
            Err(error) => {
                debug!(
                    component = COMPONENT,
                    operation = OPERATION,
                    "the daemon's queue wait failed ({error}); the recorder polls meanwhile"
                );
                let was_holding = holding.swap(false, Ordering::AcqRel);
                if was_holding {
                    let _ = nudge.try_send(());
                }
                tokio::time::sleep(retry_after).await;
                // Whatever changed while the daemon was away is read once it
                // is back.
                version = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn waited(changed: bool, version: u64) -> Result<DrainResponse, DrainClientError> {
        Ok(DrainResponse::Waited { changed, version })
    }

    fn away() -> Result<DrainResponse, DrainClientError> {
        Err(DrainClientError::Exchange {
            socket: "test".into(),
            reason: "down".into(),
        })
    }

    /// A scripted daemon: answers the requests in order, then holds forever.
    fn scripted(
        script: Vec<Result<DrainResponse, DrainClientError>>,
    ) -> (WakeWaiter, Arc<Mutex<Vec<DrainRequest>>>) {
        let script = Arc::new(Mutex::new(
            script.into_iter().collect::<std::collections::VecDeque<_>>(),
        ));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let waiter = WakeWaiter::spawn_with(move |request| {
            log.lock().unwrap().push(request);
            let next = script.lock().unwrap().pop_front();
            async move {
                match next {
                    Some(answer) => answer,
                    None => std::future::pending().await,
                }
            }
        });
        (waiter, seen)
    }

    async fn nudged(waiter: &mut WakeWaiter) -> bool {
        tokio::time::timeout(Duration::from_millis(300), waiter.changed()).await.is_ok()
    }

    /// A held wait nudges on a change only, carries the version it saw into
    /// the next wait, and says it is holding.
    #[tokio::test]
    async fn a_held_wait_nudges_on_a_change_and_not_on_a_timeout() {
        let (mut waiter, seen) = scripted(vec![waited(false, 4), waited(true, 5)]);
        assert!(nudged(&mut waiter).await, "the change after the timeout");
        assert!(waiter.holding());
        assert!(
            !nudged(&mut waiter).await,
            "the held wait after it makes no noise"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0], DrainRequest::watch(0, MAX_WAIT));
        assert_eq!(seen[1], DrainRequest::watch(4, MAX_WAIT));
        assert_eq!(seen[2], DrainRequest::watch(5, MAX_WAIT));
    }

    /// A daemon that does not hold the wait leaves the recorder polling, and
    /// the task stops asking.
    #[tokio::test]
    async fn a_refused_wait_leaves_the_recorder_polling() {
        let (mut waiter, seen) = scripted(vec![Ok(DrainResponse::Refused {
            reason: "no such reader".into(),
        })]);
        assert!(nudged(&mut waiter).await, "the poll takes over at once");
        assert!(!waiter.holding());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(seen.lock().unwrap().len(), 1, "no second ask");
    }

    /// A lost wait nudges the recorder, which polls until the daemon is back.
    #[tokio::test(start_paused = true)]
    async fn a_lost_wait_hands_over_to_the_poll_and_comes_back() {
        let (mut waiter, seen) = scripted(vec![waited(false, 7), away(), waited(false, 1)]);
        tokio::task::yield_now().await;
        assert!(nudged(&mut waiter).await, "the held wait was lost");
        assert!(!waiter.holding());
        tokio::time::sleep(RETRY_AFTER + Duration::from_millis(10)).await;
        assert!(waiter.holding(), "the daemon is back");
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[2],
            DrainRequest::watch(0, MAX_WAIT),
            "reads from the start"
        );
    }
}
