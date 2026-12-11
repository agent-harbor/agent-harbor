// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The OS login session's lock state and idle time, as ah-background reports
//! them for presence (Notification-Routing A.12; `specs/Notification-Routing.md`
//! § Whereabouts, "Lock and idle from ah-background";
//! `specs/UI-Introspection-and-Steering-Broker.md` § Client Attention Reports).
//!
//! [`OsAttention`] reads the state once ([`OsAttention::state`]) and follows
//! its changes ([`OsAttention::changes`]). Each back-end answers what its OS
//! can tell and says "unknown" for the rest; it never reports a guess:
//!
//! The sources are specified in `specs/UI-Introspection-and-Steering-Broker.md`
//! § Client Attention Reports (the ah-background bullet):
//!
//! - **Linux, logind** ([`logind::LogindAttention`]): the login session's
//!   `LockedHint`, `IdleHint` and `IdleSinceHint`. On a Wayland session the
//!   idle time is unknown: Wayland compositors report idleness to logind
//!   unreliably, and the spec counts an unknown idle time as never active.
//!   Where logind exposes no `LockedHint`, the lock is unknown, never
//!   unlocked.
//! - **Linux, `org.freedesktop.ScreenSaver`**
//!   ([`screensaver::ScreenSaverAttention`]), for each field logind leaves
//!   unknown ([`Fallback`]): an active screensaver is `locked: true`, an
//!   inactive one unknown; `GetSessionIdleTime`, never on Wayland.
//! - **macOS** (`macos::MacAttention`): `CGSSessionScreenIsLocked` and
//!   `CGEventSourceSecondsSinceLastEventType`, polled every second.
//! - **Windows** (`windows::WindowsAttention`): the WTS session flags and
//!   `GetLastInputInfo`, polled every second.
//!
//! [`own_session`] picks the platform's back-end; elsewhere it is
//! [`UnknownAttention`], which reports every field as unknown.

use futures::StreamExt as _;
use futures::stream::BoxStream;

/// What the OS says about the login session now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OsAttentionState {
    /// Whether the session's screen is locked; `None` where the OS cannot tell.
    pub locked: Option<bool>,
    /// Seconds since the last input anywhere in the session; `None` where the
    /// OS cannot tell (a Wayland session, or no idle information at all).
    pub idle_secs: Option<u64>,
}

/// Why the state could not be read.
#[derive(Debug, thiserror::Error)]
pub enum OsAttentionError {
    /// The OS service did not answer, or answered something malformed.
    #[error("the OS attention service failed: {0}")]
    Service(String),
}

/// The lock state and idle time of one OS login session.
#[async_trait::async_trait]
pub trait OsAttention: Send + Sync {
    /// The OS's id of the session, which ah-background reports and hands to
    /// the clients it links (`os_session_id`); `None` where the OS names no
    /// session.
    fn os_session_id(&self) -> Option<String>;

    /// The state now.
    async fn state(&self) -> Result<OsAttentionState, OsAttentionError>;

    /// The state again each time the OS says it changed. The stream ends when
    /// the OS service goes away.
    async fn changes(&self) -> Result<BoxStream<'static, OsAttentionState>, OsAttentionError>;
}

#[cfg(target_os = "linux")]
pub mod logind;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "linux")]
pub mod screensaver;
#[cfg(target_os = "windows")]
pub mod windows;

/// How long without input before new input counts as a change (the spec's
/// report interval: a smaller gap reaches the hub with the next 20 s report).
pub const RETURN_AFTER_SECS: u64 = 20;

/// Whether `next` is a change from `prev` worth reporting at once: the lock
/// changed, the idle time became known or unknown, or input arrived after
/// [`RETURN_AFTER_SECS`] or more without any. The idle time growing is not
/// a change.
pub fn is_change(prev: &OsAttentionState, next: &OsAttentionState) -> bool {
    if prev.locked != next.locked {
        return true;
    }
    match (prev.idle_secs, next.idle_secs) {
        (Some(before), Some(now)) => now < before && before >= RETURN_AFTER_SECS,
        (before, now) => before.is_some() != now.is_some(),
    }
}

/// A change stream for a back-end the OS does not notify: `read` runs every
/// `every` on a thread of its own, and each state that [`is_change`] from the
/// last one sent comes out. A `None` from `read` (the OS did not answer)
/// sends nothing. The thread ends once the stream is dropped.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) fn poll_changes<F>(
    mut read: F,
    every: std::time::Duration,
) -> BoxStream<'static, OsAttentionState>
where
    F: FnMut() -> Option<OsAttentionState> + Send + 'static,
{
    let (tx, rx) = futures::channel::mpsc::unbounded();
    std::thread::spawn(move || {
        let mut last = read();
        while !tx.is_closed() {
            std::thread::sleep(every);
            let Some(now) = read() else { continue };
            if last.is_none_or(|before| is_change(&before, &now)) {
                if tx.unbounded_send(now).is_err() {
                    break;
                }
                last = Some(now);
            } else if let Some(before) = last.as_mut() {
                // Keep the idle time current, so the next comparison sees
                // input against the latest gap rather than the first one.
                before.idle_secs = now.idle_secs;
            }
        }
    });
    rx.boxed()
}

/// Two back-ends, field by field: each field from `primary` where it knows,
/// else from `secondary` (Linux: logind first, then the screensaver). The
/// session id is the primary's where it names one. When the primary fails,
/// the secondary answers alone.
pub struct Fallback {
    primary: Box<dyn OsAttention>,
    secondary: Box<dyn OsAttention>,
}

impl Fallback {
    pub fn new(primary: Box<dyn OsAttention>, secondary: Box<dyn OsAttention>) -> Self {
        Self { primary, secondary }
    }
}

/// `first`'s known fields, with `second` filling the unknown ones.
fn fill(first: OsAttentionState, second: OsAttentionState) -> OsAttentionState {
    OsAttentionState {
        locked: first.locked.or(second.locked),
        idle_secs: first.idle_secs.or(second.idle_secs),
    }
}

/// `primary`'s state, with `secondary` filling the unknown fields.
async fn merged(
    primary: &dyn OsAttention,
    secondary: &dyn OsAttention,
) -> Result<OsAttentionState, OsAttentionError> {
    let secondary_state = secondary.state().await;
    match primary.state().await {
        Ok(first) => Ok(match secondary_state {
            Ok(second) => fill(first, second),
            Err(_) => first,
        }),
        Err(e) => secondary_state.map_err(|_| e),
    }
}

#[async_trait::async_trait]
impl OsAttention for Fallback {
    fn os_session_id(&self) -> Option<String> {
        self.primary.os_session_id().or_else(|| self.secondary.os_session_id())
    }

    async fn state(&self) -> Result<OsAttentionState, OsAttentionError> {
        merged(self.primary.as_ref(), self.secondary.as_ref()).await
    }

    async fn changes(&self) -> Result<BoxStream<'static, OsAttentionState>, OsAttentionError> {
        // Either side changing changes the merged state; each change of one
        // side is merged with the other's current state.
        let primary = self.primary.changes().await?;
        let secondary = self.secondary.changes().await?;
        let (first, second) = (
            self.primary.state().await.ok(),
            self.secondary.state().await.ok(),
        );
        let current = std::sync::Arc::new(std::sync::Mutex::new((first, second)));
        let tagged =
            futures::stream::select(primary.map(|s| (true, s)), secondary.map(|s| (false, s)));
        let stream = tagged.map(move |(from_primary, state)| {
            let mut both = current.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if from_primary {
                both.0 = Some(state);
            } else {
                both.1 = Some(state);
            }
            match *both {
                (Some(first), Some(second)) => fill(first, second),
                (Some(only), None) | (None, Some(only)) => only,
                (None, None) => state,
            }
        });
        Ok(stream.boxed())
    }
}

/// A back-end that knows nothing: every field unknown, no session id, and no
/// changes. For a platform without a back-end, or a caller whose
/// [`own_session`] failed, so it can report "unknown" rather than guess.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnknownAttention;

#[async_trait::async_trait]
impl OsAttention for UnknownAttention {
    fn os_session_id(&self) -> Option<String> {
        None
    }

    async fn state(&self) -> Result<OsAttentionState, OsAttentionError> {
        Ok(OsAttentionState {
            locked: None,
            idle_secs: None,
        })
    }

    async fn changes(&self) -> Result<BoxStream<'static, OsAttentionState>, OsAttentionError> {
        // Nothing will ever change; the stream stays open rather than ending,
        // because an ended stream means the OS service went away.
        Ok(futures::stream::pending().boxed())
    }
}

/// The caller's own login session on this platform: on Linux logind, with
/// the session's screensaver filling what logind leaves unknown; on macOS
/// and Windows their back-ends; elsewhere [`UnknownAttention`]. An error
/// means no source could be reached (on Linux, neither logind nor a
/// screensaver); the caller decides whether to fall back to
/// [`UnknownAttention`].
pub async fn own_session() -> Result<Box<dyn OsAttention>, OsAttentionError> {
    #[cfg(target_os = "linux")]
    {
        let logind = logind::LogindAttention::own_session().await;
        let wayland = match &logind {
            Ok(session) => session.is_wayland().await,
            Err(_) => std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t == "wayland"),
        };
        let screensaver = screensaver::ScreenSaverAttention::own_session(wayland).await;
        match (logind, screensaver) {
            (Ok(logind), Ok(screensaver)) => Ok(Box::new(Fallback::new(
                Box::new(logind),
                Box::new(screensaver),
            ))),
            (Ok(logind), Err(_)) => Ok(Box::new(logind)),
            (Err(_), Ok(screensaver)) => Ok(Box::new(screensaver)),
            (Err(e), Err(_)) => Err(e),
        }
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::MacAttention))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::WindowsAttention))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Ok(Box::new(UnknownAttention))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(locked: Option<bool>, idle_secs: Option<u64>) -> OsAttentionState {
        OsAttentionState { locked, idle_secs }
    }

    #[test]
    fn a_change_is_the_lock_the_idle_times_knownness_or_a_return() {
        assert!(
            is_change(&at(Some(false), Some(0)), &at(Some(true), Some(0))),
            "the lock"
        );
        assert!(
            is_change(&at(None, Some(0)), &at(Some(false), Some(0))),
            "the lock becoming known"
        );
        assert!(
            is_change(&at(None, Some(3)), &at(None, None)),
            "the idle time becoming unknown"
        );
        assert!(
            is_change(&at(None, None), &at(None, Some(3))),
            "the idle time becoming known"
        );
        assert!(
            is_change(&at(None, Some(20)), &at(None, Some(0))),
            "input after 20 s without any"
        );
        assert!(
            !is_change(&at(None, Some(19)), &at(None, Some(0))),
            "input after a shorter gap"
        );
        assert!(
            !is_change(&at(None, Some(5)), &at(None, Some(600))),
            "the idle time growing"
        );
        assert!(
            !is_change(&at(Some(true), None), &at(Some(true), None)),
            "nothing"
        );
    }

    async fn next(stream: &mut BoxStream<'static, OsAttentionState>) -> Option<OsAttentionState> {
        tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("a state within 5 s")
    }

    /// The poller sends the first state, then only changes; growing idle
    /// times keep its comparison current, so a return after a long gap made
    /// of short polls is still seen.
    #[tokio::test]
    async fn polling_sends_only_changes() {
        let reads = vec![
            None, // the OS did not answer at first
            Some(at(Some(false), Some(0))),
            Some(at(Some(false), Some(10))),
            Some(at(Some(false), Some(25))),
            Some(at(Some(false), Some(1))), // input after 25 s: a change
            Some(at(Some(false), Some(2))),
            Some(at(Some(true), Some(3))), // locked: a change
        ];
        let mut reads = reads.into_iter();
        let mut stream = poll_changes(move || reads.next().flatten(), Duration::from_millis(5));
        assert_eq!(next(&mut stream).await, Some(at(Some(false), Some(0))));
        assert_eq!(next(&mut stream).await, Some(at(Some(false), Some(1))));
        assert_eq!(next(&mut stream).await, Some(at(Some(true), Some(3))));
    }

    /// A fixed state, or a failing back-end.
    struct Fixed(Option<OsAttentionState>, Option<&'static str>);

    #[async_trait::async_trait]
    impl OsAttention for Fixed {
        fn os_session_id(&self) -> Option<String> {
            self.1.map(str::to_string)
        }
        async fn state(&self) -> Result<OsAttentionState, OsAttentionError> {
            self.0.ok_or_else(|| OsAttentionError::Service("down".to_string()))
        }
        async fn changes(&self) -> Result<BoxStream<'static, OsAttentionState>, OsAttentionError> {
            Ok(futures::stream::pending().boxed())
        }
    }

    #[tokio::test]
    async fn the_fallback_fills_only_unknown_fields() {
        let both = Fallback::new(
            Box::new(Fixed(Some(at(Some(false), None)), Some("31"))),
            Box::new(Fixed(Some(at(Some(true), Some(7))), None)),
        );
        assert_eq!(
            both.state().await.unwrap(),
            at(Some(false), Some(7)),
            "a known lock is kept"
        );
        assert_eq!(both.os_session_id().as_deref(), Some("31"));

        let primary_down = Fallback::new(
            Box::new(Fixed(None, Some("31"))),
            Box::new(Fixed(Some(at(Some(true), None)), None)),
        );
        assert_eq!(
            primary_down.state().await.unwrap(),
            at(Some(true), None),
            "the secondary answers alone"
        );

        let both_down = Fallback::new(Box::new(Fixed(None, None)), Box::new(Fixed(None, None)));
        assert!(both_down.state().await.is_err());
    }

    #[tokio::test]
    async fn the_unknown_backend_reports_nothing_as_known() {
        let unknown = UnknownAttention;
        assert_eq!(unknown.os_session_id(), None);
        assert_eq!(
            unknown.state().await.unwrap(),
            OsAttentionState {
                locked: None,
                idle_secs: None
            }
        );
    }
}
