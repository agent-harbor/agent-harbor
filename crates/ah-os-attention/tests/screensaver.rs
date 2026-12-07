// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Notification-Routing A.12: the `org.freedesktop.ScreenSaver` back-end, and
//! its use for each field logind leaves unknown
//! (`specs/UI-Introspection-and-Steering-Broker.md` § Client Attention
//! Reports, the ah-background bullet; approved 2026-12-07 by ZK,
//! notif-routing question 11). An active screensaver reports
//! `locked: true` and an inactive one `locked: null`; the idle time is
//! `GetSessionIdleTime` where the desktop implements it, never on Wayland.
//!
//! **The substituted components, and why.** The screensaver is a test
//! `org.freedesktop.ScreenSaver` service, and logind a test
//! `org.freedesktop.login1` service, on a private `dbus-daemon` bus: a CI
//! runner has no desktop whose screensaver it could start, and must not
//! touch the host's session. They expose the same methods and signal the
//! production code uses (`GetActive`, `GetSessionIdleTime`, `ActiveChanged`;
//! logind as in `tests/logind.rs`). The bus daemon and the back-ends are the
//! production ones.
//!
//! Needs `dbus-daemon` on `PATH`.
#![cfg(target_os = "linux")]

use ah_os_attention::logind::LogindAttention;
use ah_os_attention::screensaver::ScreenSaverAttention;
use ah_os_attention::{Fallback, OsAttention, OsAttentionState};
use futures::StreamExt as _;
use std::time::Duration;
use zbus::connection::Builder;
use zbus::interface;
use zbus::object_server::SignalEmitter;

mod common;
use common::{Bus, SESSION_PATH, TestManager, TestSessionWithoutLock, start_bus};

const SCREENSAVER_PATH: &str = "/org/freedesktop/ScreenSaver";

struct TestScreenSaver {
    active: bool,
    /// `None` answers `GetSessionIdleTime` with an error, as GNOME does.
    idle_secs: Option<u32>,
}

#[interface(name = "org.freedesktop.ScreenSaver")]
impl TestScreenSaver {
    async fn get_active(&self) -> bool {
        self.active
    }

    async fn get_session_idle_time(&self) -> zbus::fdo::Result<u32> {
        self.idle_secs
            .ok_or_else(|| zbus::fdo::Error::NotSupported("no idle time here".to_string()))
    }

    #[zbus(signal)]
    async fn active_changed(emitter: &SignalEmitter<'_>, active: bool) -> zbus::Result<()>;
}

/// The test screensaver on its own connection to the bus at `address`.
async fn serve_screensaver(address: &str, screensaver: TestScreenSaver) -> zbus::Connection {
    Builder::address(address)
        .expect("bus address")
        .name("org.freedesktop.ScreenSaver")
        .expect("screensaver name")
        .serve_at(SCREENSAVER_PATH, screensaver)
        .expect("serve the screensaver")
        .build()
        .await
        .expect("connect the test screensaver")
}

async fn client(address: &str) -> zbus::Connection {
    Builder::address(address)
        .expect("bus address")
        .build()
        .await
        .expect("connect the client")
}

fn scratch() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("os-attention-")
        .tempdir_in("/tmp")
        .expect("scratch dir")
}

/// A private bus with the test screensaver, and the back-end reading it.
async fn setup(
    dir: &std::path::Path,
    screensaver: TestScreenSaver,
    wayland: bool,
) -> (Bus, zbus::Connection, ScreenSaverAttention) {
    let (bus, address) = start_bus(dir);
    let service = serve_screensaver(&address, screensaver).await;
    let attention = ScreenSaverAttention::for_connection(&client(&address).await, wayland)
        .await
        .expect("the screensaver answers");
    (bus, service, attention)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_active_screensaver_reports_locked_and_an_inactive_one_unknown() {
    let dir = scratch();
    let (_bus, service, attention) = setup(
        dir.path(),
        TestScreenSaver {
            active: false,
            idle_secs: Some(42),
        },
        false,
    )
    .await;

    assert_eq!(
        attention.os_session_id(),
        None,
        "the screensaver names no session"
    );
    assert_eq!(
        attention.state().await.expect("state"),
        OsAttentionState {
            locked: None,
            idle_secs: Some(42)
        },
        "inactive: the lock is unknown, never unlocked; the idle time is read"
    );

    let mut changes = attention.changes().await.expect("follow changes");
    let iface = service
        .object_server()
        .interface::<_, TestScreenSaver>(SCREENSAVER_PATH)
        .await
        .expect("the test screensaver is served");
    iface.get_mut().await.active = true;
    TestScreenSaver::active_changed(iface.signal_emitter(), true)
        .await
        .expect("announce ActiveChanged");

    let seen = tokio::time::timeout(Duration::from_secs(1), changes.next())
        .await
        .expect("the change within 1 s")
        .expect("the stream lives");
    assert_eq!(seen.locked, Some(true), "active: locked");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_desktop_without_session_idle_time_reports_idle_unknown() {
    let dir = scratch();
    let (_bus, _service, attention) = setup(
        dir.path(),
        TestScreenSaver {
            active: true,
            idle_secs: None,
        },
        false,
    )
    .await;
    assert_eq!(
        attention.state().await.expect("state"),
        OsAttentionState {
            locked: Some(true),
            idle_secs: None
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wayland_session_never_reads_the_screensavers_idle_time() {
    let dir = scratch();
    let (_bus, _service, attention) = setup(
        dir.path(),
        TestScreenSaver {
            active: false,
            idle_secs: Some(42),
        },
        true,
    )
    .await;
    assert_eq!(
        attention.state().await.expect("state").idle_secs,
        None,
        "Wayland idle stays unknown"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bus_without_a_screensaver_is_an_error() {
    let dir = scratch();
    let (_bus, address) = start_bus(dir.path());
    assert!(
        ScreenSaverAttention::for_connection(&client(&address).await, false)
            .await
            .is_err()
    );
}

/// The test logind with one session that has no `LockedHint`, on its own
/// connection to the bus at `address`.
async fn serve_logind_without_lock(address: &str) -> zbus::Connection {
    Builder::address(address)
        .expect("bus address")
        .name("org.freedesktop.login1")
        .expect("login1 name")
        .serve_at("/org/freedesktop/login1", TestManager)
        .expect("serve the manager")
        .serve_at(SESSION_PATH, TestSessionWithoutLock)
        .expect("serve the session")
        .build()
        .await
        .expect("connect the test logind")
}

#[tokio::test(flavor = "multi_thread")]
async fn screensaver_fills_what_logind_leaves_unknown() {
    let dir = scratch();
    let (_bus, address) = start_bus(dir.path());
    let _logind = serve_logind_without_lock(&address).await;
    let _screensaver = serve_screensaver(
        &address,
        TestScreenSaver {
            active: true,
            idle_secs: Some(42),
        },
    )
    .await;
    let conn = client(&address).await;
    let logind = LogindAttention::for_session(&conn, "31").await.expect("the session resolves");
    let screensaver = ScreenSaverAttention::for_connection(&conn, false)
        .await
        .expect("the screensaver answers");
    let both = Fallback::new(Box::new(logind), Box::new(screensaver));

    assert_eq!(
        both.os_session_id().as_deref(),
        Some("31"),
        "logind names the session"
    );
    assert_eq!(
        both.state().await.expect("state"),
        OsAttentionState {
            locked: Some(true),
            idle_secs: Some(0)
        },
        "the lock comes from the screensaver, which logind cannot tell; the idle time stays logind's"
    );
}
