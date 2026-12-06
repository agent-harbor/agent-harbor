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
//! - **Linux, logind** ([`logind::LogindAttention`]): the login session's
//!   `LockedHint`, `IdleHint` and `IdleSinceHint`. On a Wayland session the
//!   idle time is unknown: Wayland compositors report idleness to logind
//!   unreliably, and the spec counts an unknown idle time as never active.
//!   Where logind exposes no `LockedHint`, the lock is unknown, never
//!   unlocked.
//!
//! [`own_session`] picks the platform's back-end. Until macOS and Windows have
//! theirs, it is [`UnknownAttention`] there, which reports every field as
//! unknown. The `org.freedesktop.ScreenSaver` fallback is a further A.12
//! deliverable.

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

/// A back-end that knows nothing: every field unknown, no session id, and no
/// changes. For the platforms whose back-end does not exist yet (macOS,
/// Windows), so a caller can report "unknown" rather than guess.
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

/// The caller's own login session on this platform: logind on Linux, and
/// [`UnknownAttention`] on the platforms without a back-end yet. On Linux an
/// error means logind could not be reached; the caller decides whether to
/// fall back to [`UnknownAttention`].
pub async fn own_session() -> Result<Box<dyn OsAttention>, OsAttentionError> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(logind::LogindAttention::own_session().await?))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(Box::new(UnknownAttention))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
