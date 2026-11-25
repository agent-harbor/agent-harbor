// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Idle shutdown of the per-user daemon.
//!
//! Normative text: Auto-Daemonization.md §_Activity and idle shutdown_. The
//! per-user daemon (`ah server start --no-access-point-loop`) exits once it has
//! been idle for `daemon.idle-timeout-secs`; a full `ah server start` (the fleet
//! access point) never idles out. "Idle" means that **none** of these holds:
//!
//! * an IPC connection is open on one of the daemon's sockets
//!   ([`hold_while_connected`]);
//! * a REST request is in flight, counted until its response body has been
//!   sent or dropped, so an open SSE stream counts
//!   ([`DaemonActivity`] implements the REST server's
//!   [`RequestActivityObserver`]). The tray's own feed and polls, tagged
//!   `X-AH-Client: tray`, never reach the observer: the REST middleware
//!   excludes them (`ah_rest_server::request_activity::is_tray_traffic`);
//! * an [`IdleHold`] reports a reason to stay up: a running session the
//!   daemon's REST executor launched, or an active fleet enrollment
//!   (the product owner's 2026-11-04 decision, "Enrolled stays up").
//!
//! The timer restarts a full window when the last of them ends. Nothing here
//! terminates the process: [`wait_until_idle`] returns, and the runtime runs its
//! ordinary graceful shutdown sequence.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_server::request_activity::{ActivityToken, RequestActivityObserver};
use serde_json::Value;
use tokio::time::Instant;
use tracing::{info, warn};

/// JSON pointer of `daemon.idle-timeout-secs` in the merged configuration.
pub const IDLE_TIMEOUT_POINTER: &str = "/daemon/idle-timeout-secs";

/// The camelCase spelling earlier drafts of Auto-Daemonization.md used. Never
/// read; its presence is reported.
const UNREAD_CAMEL_CASE_POINTER: &str = "/daemon/idleTimeoutSecs";

/// The window when neither the key nor `--idle-timeout` sets one: 24 h.
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 86_400;

/// The longest the watcher sleeps between looks at the holds, so a hold that
/// ends is noticed promptly even under a 24 h window.
const MAX_POLL: Duration = Duration::from_secs(5);

/// The shortest poll, so a test's sub-second window does not spin.
const MIN_POLL: Duration = Duration::from_millis(100);

/// Whether, and after how long, a unified-server process shuts itself down for
/// idleness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleShutdownPolicy {
    /// Never idle out: the full `ah server start`, whose work arrives over the
    /// fleet transport that no idle timer observes.
    Never,
    /// The per-user daemon. `timeout_override_secs` is the `--idle-timeout`
    /// flag when one was given; it wins over `daemon.idle-timeout-secs`.
    PerUserDaemon { timeout_override_secs: Option<u64> },
}

impl IdleShutdownPolicy {
    /// The idle window this process runs with, or `None` when it never idles
    /// out (the policy is [`Self::Never`], or the resolved timeout is `0`).
    ///
    /// `resolved_config` is the merged configuration of the host's own layers;
    /// `None` when it could not be loaded, which leaves the default in force.
    pub fn window(self, resolved_config: Option<&Value>) -> Option<Duration> {
        let IdleShutdownPolicy::PerUserDaemon {
            timeout_override_secs,
        } = self
        else {
            return None;
        };
        let secs = timeout_override_secs
            .or_else(|| resolved_config.and_then(idle_timeout_secs_from_resolved))
            .unwrap_or(DEFAULT_IDLE_TIMEOUT_SECS);
        (secs > 0).then_some(Duration::from_secs(secs))
    }
}

/// Read `daemon.idle-timeout-secs` out of an already-merged configuration.
///
/// A non-negative integer is the value. A string holding one is accepted too,
/// because `ah config set` writes a key the configuration schema does not
/// describe as a string. Anything else is a configuration mistake: it is
/// logged and `None` is returned, so the default applies rather than a guess.
pub fn idle_timeout_secs_from_resolved(resolved_json: &Value) -> Option<u64> {
    if resolved_json.pointer(UNREAD_CAMEL_CASE_POINTER).is_some() {
        // The spelling earlier drafts of the spec used. It was never read and
        // is not accepted, so a user who set it must hear that it does
        // nothing (Configuration.md, `daemon.idle-timeout-secs`).
        warn!(
            key = "daemon.idleTimeoutSecs",
            use_instead = "daemon.idle-timeout-secs",
            "daemon.idleTimeoutSecs is not a configuration key and is ignored; \
             set daemon.idle-timeout-secs instead"
        );
    }
    let value = resolved_json.pointer(IDLE_TIMEOUT_POINTER)?;
    let parsed = match value {
        Value::Null => return None,
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    };
    if parsed.is_none() {
        warn!(
            key = "daemon.idle-timeout-secs",
            value = %value,
            default = DEFAULT_IDLE_TIMEOUT_SECS,
            "daemon.idle-timeout-secs is not a non-negative integer; using the default"
        );
    }
    parsed
}

/// The merged configuration of the host's own layers (system, user,
/// environment) that `daemon.idle-timeout-secs` is read from.
///
/// Never a workspace's or a repository's: the daemon is shared by every `ah`
/// client on the host, so the directory it happened to be started from must
/// not decide when it exits. `crate::config::load_config` would detect a
/// workspace from the working directory; this resolves with none. `None` when
/// the configuration cannot be loaded, which leaves the default in force.
pub fn host_resolved_config() -> Option<Value> {
    match crate::config::load_host_config() {
        Ok(config) => Some(config.resolved_json),
        Err(error) => {
            warn!(
                error = %format!("{error:#}"),
                "could not load the host configuration; daemon.idle-timeout-secs takes its default"
            );
            None
        }
    }
}

/// The daemon's record of client activity: how many connections and requests
/// are open, and when the last one began or ended.
///
/// Cheap to clone; every clone shares one record.
#[derive(Clone)]
pub struct DaemonActivity {
    inner: Arc<ActivityInner>,
}

struct ActivityInner {
    in_flight: AtomicUsize,
    last_activity: Mutex<Instant>,
}

impl Default for DaemonActivity {
    fn default() -> Self {
        Self::new()
    }
}

impl DaemonActivity {
    /// A record whose last activity is now: a daemon that has just started has
    /// a full window before it may idle out.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ActivityInner {
                in_flight: AtomicUsize::new(0),
                last_activity: Mutex::new(Instant::now()),
            }),
        }
    }

    /// Record activity now, restarting the idle window.
    pub fn touch(&self) {
        let mut last =
            self.inner.last_activity.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *last = Instant::now();
    }

    /// Record the start of a connection or request that stays open until the
    /// returned guard is dropped. The daemon is not idle while any guard lives.
    pub fn begin(&self) -> ActivityGuard {
        self.inner.in_flight.fetch_add(1, Ordering::SeqCst);
        self.touch();
        ActivityGuard {
            activity: self.clone(),
        }
    }

    pub(crate) fn in_flight(&self) -> usize {
        self.inner.in_flight.load(Ordering::SeqCst)
    }

    fn last_activity(&self) -> Instant {
        *self.inner.last_activity.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// An open connection or request; see [`DaemonActivity::begin`].
pub struct ActivityGuard {
    activity: DaemonActivity,
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        // Touch before the count drops, so the watcher never sees "nothing
        // open" together with a last-activity time older than this guard's end.
        self.activity.touch();
        self.activity.inner.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

impl RequestActivityObserver for DaemonActivity {
    fn request_started(&self) -> ActivityToken {
        Box::new(self.begin())
    }
}

/// A reason the daemon must stay up that is not a connection or a request:
/// it answers `Some(reason)` while it holds the daemon up.
pub type IdleHold =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Option<&'static str>> + Send>> + Send + Sync>;

/// Build an [`IdleHold`] from an async closure.
pub fn idle_hold<F, Fut>(hold: F) -> IdleHold
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Option<&'static str>> + Send + 'static,
{
    Arc::new(
        move || -> Pin<Box<dyn Future<Output = Option<&'static str>> + Send>> { Box::pin(hold()) },
    )
}

/// Wrap a listener's handler so that each accepted connection counts as
/// activity from accept until the handler returns (the connection closed).
pub fn hold_while_connected(
    mut listener: ah_server::lifecycle::BoundListenerWithHandler,
    activity: DaemonActivity,
) -> ah_server::lifecycle::BoundListenerWithHandler {
    let handler = listener.accept_handler;
    listener.accept_handler = Box::new(move |stream, peer| {
        let guard = activity.begin();
        let connection = handler(stream, peer);
        Box::pin(async move {
            connection.await;
            drop(guard);
        })
    });
    listener
}

/// Return once the daemon has been idle for `window`, counted from this call
/// at the earliest.
///
/// Every poll (at most [`MAX_POLL`], at most a quarter of the window) the
/// watcher counts open connections and requests as activity, and, when there
/// are none, asks each hold whether it keeps the daemon up; a hold that does is
/// activity too. A hold starting and ending is logged, so the daemon log says
/// why a daemon did not idle out.
pub async fn wait_until_idle(activity: &DaemonActivity, window: Duration, holds: &[IdleHold]) {
    // The first window starts now, when the daemon is serving: its startup
    // (which can take longer than a short window) is not idleness.
    activity.touch();
    let poll = (window / 4).clamp(MIN_POLL, MAX_POLL);
    let mut held_by: Option<&'static str> = None;
    loop {
        let reason = if activity.in_flight() > 0 {
            None
        } else {
            let mut reason = None;
            for hold in holds {
                if let Some(found) = hold().await {
                    reason = Some(found);
                    break;
                }
            }
            reason
        };
        if reason != held_by {
            match reason {
                Some(reason) => info!(reason, "daemon held up past its idle timer"),
                None => info!(
                    previous = held_by,
                    window_secs = window.as_secs(),
                    "daemon no longer held up; its idle window restarts"
                ),
            }
            held_by = reason;
        }
        if activity.in_flight() > 0 || reason.is_some() {
            activity.touch();
        }

        let idle_for = Instant::now().saturating_duration_since(activity.last_activity());
        // Re-check the open connections last: one accepted while the holds were
        // being asked about is activity, and returning now would shut it down.
        if idle_for >= window && activity.in_flight() == 0 {
            info!(
                idle_secs = idle_for.as_secs(),
                window_secs = window.as_secs(),
                "daemon idle timeout reached; shutting down"
            );
            return;
        }
        tokio::time::sleep(window.saturating_sub(idle_for).min(poll)).await;
    }
}

#[cfg(test)]
mod tests {
    //! The watcher runs on tokio's paused clock, so each test covers windows of
    //! minutes in no wall time and asserts exact virtual durations. Nothing is
    //! mocked: the holds are the same closure type the runtime installs.

    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    const WINDOW: Duration = Duration::from_secs(60);

    fn flag_hold(flag: Arc<AtomicBool>) -> IdleHold {
        idle_hold(move || {
            let held = flag.load(Ordering::SeqCst);
            async move { held.then_some("test hold") }
        })
    }

    #[tokio::test(start_paused = true)]
    async fn idles_out_after_the_window_without_activity() {
        let activity = DaemonActivity::new();
        let start = Instant::now();
        wait_until_idle(&activity, WINDOW, &[]).await;
        assert_eq!(start.elapsed(), WINDOW);
    }

    #[tokio::test(start_paused = true)]
    async fn an_open_connection_holds_the_daemon_and_its_end_restarts_the_window() {
        let activity = DaemonActivity::new();
        let guard = activity.begin();
        let watcher = wait_until_idle(&activity, WINDOW, &[]);
        tokio::pin!(watcher);
        assert!(
            tokio::time::timeout(WINDOW * 10, &mut watcher).await.is_err(),
            "an open connection is activity"
        );
        let ended = Instant::now();
        drop(guard);
        watcher.await;
        assert!(
            ended.elapsed() >= WINDOW,
            "the window restarts when it closes"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_hold_keeps_the_daemon_up_and_its_release_restarts_the_window() {
        let activity = DaemonActivity::new();
        let flag = Arc::new(AtomicBool::new(true));
        let holds = [flag_hold(flag.clone())];
        let watcher = wait_until_idle(&activity, WINDOW, &holds);
        tokio::pin!(watcher);
        assert!(
            tokio::time::timeout(WINDOW * 10, &mut watcher).await.is_err(),
            "an active hold (an enrollment, a running session) keeps the daemon up"
        );
        let released = Instant::now();
        flag.store(false, Ordering::SeqCst);
        watcher.await;
        let after = released.elapsed();
        // The watcher notices the release at its next poll (a quarter window).
        assert!(after >= WINDOW - WINDOW / 4, "released {after:?} ago");
        assert!(after <= WINDOW + WINDOW / 4, "released {after:?} ago");
    }

    #[tokio::test(start_paused = true)]
    async fn a_touch_restarts_the_window() {
        let activity = DaemonActivity::new();
        let watcher = wait_until_idle(&activity, WINDOW, &[]);
        tokio::pin!(watcher);
        assert!(tokio::time::timeout(WINDOW / 2, &mut watcher).await.is_err());
        let touched = Instant::now();
        activity.touch();
        watcher.await;
        assert_eq!(touched.elapsed(), WINDOW);
    }

    #[test]
    fn the_flag_wins_over_the_key_and_zero_disables() {
        let config = json!({"daemon": {"idle-timeout-secs": 120}});
        let daemon = |flag| IdleShutdownPolicy::PerUserDaemon {
            timeout_override_secs: flag,
        };
        assert_eq!(
            daemon(None).window(Some(&config)),
            Some(Duration::from_secs(120))
        );
        assert_eq!(
            daemon(Some(5)).window(Some(&config)),
            Some(Duration::from_secs(5))
        );
        assert_eq!(daemon(Some(0)).window(Some(&config)), None);
        assert_eq!(
            daemon(None).window(Some(&json!({"daemon": {"idle-timeout-secs": 0}}))),
            None
        );
        assert_eq!(
            daemon(None).window(None),
            Some(Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS))
        );
        assert_eq!(IdleShutdownPolicy::Never.window(Some(&config)), None);
    }

    #[test]
    fn the_key_accepts_integers_and_integer_strings_only() {
        let read = |value: Value| {
            idle_timeout_secs_from_resolved(&json!({"daemon": {"idle-timeout-secs": value}}))
        };
        assert_eq!(read(json!(30)), Some(30));
        assert_eq!(read(json!("45")), Some(45));
        assert_eq!(read(json!(-1)), None);
        assert_eq!(read(json!(1.5)), None);
        assert_eq!(read(json!(true)), None);
        assert_eq!(read(json!("soon")), None);
        assert_eq!(idle_timeout_secs_from_resolved(&json!({})), None);
        // The camelCase spelling an earlier spec draft used is not read.
        assert_eq!(
            idle_timeout_secs_from_resolved(&json!({"daemon": {"idleTimeoutSecs": 30}})),
            None
        );
    }
}
