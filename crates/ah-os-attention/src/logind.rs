// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The logind back-end: a login session's lock and idle hints, from
//! `org.freedesktop.login1`
//! (<https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.login1.html>).
//!
//! - `LockedHint` is the session's lock state, set by the screen locker.
//! - `IdleHint` says the session is idle, and `IdleSinceHint` (microseconds
//!   of `CLOCK_REALTIME`) since when. While the session is not idle, its idle
//!   time is reported as 0.
//! - `Type` is `wayland` on a Wayland session, where the idle time is
//!   reported as unknown.
//!
//! Changes come as `PropertiesChanged` signals, which the session proxy's
//! property streams follow.

use crate::{OsAttention, OsAttentionError, OsAttentionState};
use futures::StreamExt as _;
use futures::stream::BoxStream;
use std::time::{SystemTime, UNIX_EPOCH};
use zbus::Connection;
use zbus::proxy;
use zbus::zvariant::OwnedObjectPath;

#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1",
    gen_blocking = false
)]
trait Manager {
    /// The object path of a session, by its id (`$XDG_SESSION_ID`), or of
    /// the caller's own session for `auto`.
    fn get_session(&self, session_id: &str) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.login1.Session",
    default_service = "org.freedesktop.login1",
    gen_blocking = false
)]
trait Session {
    #[zbus(property)]
    fn locked_hint(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn idle_hint(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn idle_since_hint(&self) -> zbus::Result<u64>;
    #[zbus(property, name = "Type")]
    fn session_type(&self) -> zbus::Result<String>;
    #[zbus(property, name = "Id")]
    fn id(&self) -> zbus::Result<String>;
}

/// A D-Bus failure, as the trait reports it.
pub(crate) fn service(e: zbus::Error) -> OsAttentionError {
    OsAttentionError::Service(e.to_string())
}

/// One logind session's lock and idle state.
#[derive(Clone)]
pub struct LogindAttention {
    session: SessionProxy<'static>,
    /// logind's id of the session (its `Id`), even when it was found as
    /// `auto`.
    id: String,
}

impl LogindAttention {
    /// The session `session_id` names, on the bus `connection` reaches.
    pub async fn for_session(
        connection: &Connection,
        session_id: &str,
    ) -> Result<Self, OsAttentionError> {
        let manager = ManagerProxy::new(connection).await.map_err(service)?;
        let path = manager.get_session(session_id).await.map_err(service)?;
        let session = SessionProxy::builder(connection)
            .path(path)
            .map_err(service)?
            .build()
            .await
            .map_err(service)?;
        let id = session.id().await.map_err(service)?;
        Ok(Self { session, id })
    }

    /// The caller's own session on the system bus: `$XDG_SESSION_ID`, else
    /// logind's `auto` (the session of the calling process).
    pub async fn own_session() -> Result<Self, OsAttentionError> {
        let connection = Connection::system().await.map_err(service)?;
        let id = std::env::var("XDG_SESSION_ID").unwrap_or_else(|_| "auto".to_string());
        Self::for_session(&connection, &id).await
    }

    /// Whether the session is a Wayland one (its `Type`), whose idle time
    /// counts as unknown.
    pub async fn is_wayland(&self) -> bool {
        self.session.session_type().await.is_ok_and(|t| t == "wayland")
    }
}

/// Microseconds of `CLOCK_REALTIME` now.
fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[async_trait::async_trait]
impl OsAttention for LogindAttention {
    fn os_session_id(&self) -> Option<String> {
        Some(self.id.clone())
    }

    async fn state(&self) -> Result<OsAttentionState, OsAttentionError> {
        // A session that cannot tell its lock state reports it as unknown.
        let locked = self.session.locked_hint().await.ok();
        let idle_secs = if self.is_wayland().await {
            None
        } else {
            match self.session.idle_hint().await {
                Ok(false) => Some(0),
                Ok(true) => match self.session.idle_since_hint().await {
                    // 0 means logind does not know since when.
                    Ok(0) | Err(_) => None,
                    Ok(since) => Some(now_micros().saturating_sub(since) / 1_000_000),
                },
                Err(_) => None,
            }
        };
        Ok(OsAttentionState { locked, idle_secs })
    }

    async fn changes(&self) -> Result<BoxStream<'static, OsAttentionState>, OsAttentionError> {
        let locked = self.session.receive_locked_hint_changed().await.map(|_| ());
        let idle = self.session.receive_idle_hint_changed().await.map(|_| ());
        let since = self.session.receive_idle_since_hint_changed().await.map(|_| ());
        let this = self.clone();
        let stream = futures::stream::select_all([locked.boxed(), idle.boxed(), since.boxed()])
            .then(move |()| {
                let this = this.clone();
                async move { this.state().await.ok() }
            })
            .filter_map(futures::future::ready);
        Ok(stream.boxed())
    }
}
