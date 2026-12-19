// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `org.freedesktop.ScreenSaver` back-end, on the session bus: the
//! desktop's screensaver
//! (<https://specifications.freedesktop.org/idle-inhibit-spec/latest/>, the
//! interface KDE and GNOME expose). The spec's rules
//! (`specs/UI-Introspection-and-Steering-Broker.md` § Client Attention
//! Reports, the ah-background bullet; approved 2026-12-07 by ZK,
//! notif-routing question 11):
//!
//! - `GetActive` true reports `locked: true`: an active screensaver means
//!   nobody is watching, so away is right whether or not it locked. False
//!   reports the lock as unknown, never unlocked, since a desktop can blank
//!   its screen without locking it. `ActiveChanged` announces changes.
//! - `GetSessionIdleTime` (seconds) is the idle time where the desktop
//!   implements it (KDE does; GNOME answers with an error), and never on a
//!   Wayland session, whose idle time stays unknown.
//!
//! On Linux it fills what logind leaves unknown ([`crate::Fallback`]).

use crate::logind::service;
use crate::{OsAttention, OsAttentionError, OsAttentionState};
use futures::StreamExt as _;
use futures::stream::BoxStream;
use zbus::Connection;
use zbus::proxy;

#[proxy(
    interface = "org.freedesktop.ScreenSaver",
    default_service = "org.freedesktop.ScreenSaver",
    default_path = "/org/freedesktop/ScreenSaver",
    gen_blocking = false
)]
trait ScreenSaver {
    /// Whether the screensaver (or lock screen) is showing.
    fn get_active(&self) -> zbus::Result<bool>;
    /// Seconds since the last input in the session.
    fn get_session_idle_time(&self) -> zbus::Result<u32>;
    /// The screensaver started or stopped.
    #[zbus(signal)]
    fn active_changed(&self, active: bool) -> zbus::Result<()>;
}

/// The session's screensaver.
#[derive(Clone)]
pub struct ScreenSaverAttention {
    proxy: ScreenSaverProxy<'static>,
    /// A Wayland session: the idle time is never read.
    wayland: bool,
}

impl ScreenSaverAttention {
    /// The screensaver on the bus `connection` reaches; an error when none
    /// answers there.
    pub async fn for_connection(
        connection: &Connection,
        wayland: bool,
    ) -> Result<Self, OsAttentionError> {
        let proxy = ScreenSaverProxy::new(connection).await.map_err(service)?;
        // The proxy is created without asking anyone; ask once, so a bus
        // without a screensaver is an error now rather than unknown forever.
        proxy.get_active().await.map_err(service)?;
        Ok(Self { proxy, wayland })
    }

    /// The screensaver of the caller's desktop session, on the session bus.
    pub async fn own_session(wayland: bool) -> Result<Self, OsAttentionError> {
        let connection = Connection::session().await.map_err(service)?;
        Self::for_connection(&connection, wayland).await
    }
}

#[async_trait::async_trait]
impl OsAttention for ScreenSaverAttention {
    fn os_session_id(&self) -> Option<String> {
        // The screensaver names no login session.
        None
    }

    async fn state(&self) -> Result<OsAttentionState, OsAttentionError> {
        let locked = matches!(self.proxy.get_active().await, Ok(true)).then_some(true);
        let idle_secs = if self.wayland {
            None
        } else {
            self.proxy.get_session_idle_time().await.ok().map(u64::from)
        };
        Ok(OsAttentionState { locked, idle_secs })
    }

    async fn changes(&self) -> Result<BoxStream<'static, OsAttentionState>, OsAttentionError> {
        let signals = self.proxy.receive_active_changed().await.map_err(service)?;
        let this = self.clone();
        let stream = signals
            .then(move |_| {
                let this = this.clone();
                async move { this.state().await.ok() }
            })
            .filter_map(futures::future::ready);
        Ok(stream.boxed())
    }
}
