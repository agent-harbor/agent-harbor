// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Notification-Routing A.12: the logind back-end reports a session's lock
//! state and idle time, and follows their changes within a second
//! (`milestones/Notification-Routing.milestones.org` § A.12,
//! `logind_locked_hint_is_reported`).
//!
//! **The one substituted component, and why.** logind is a test
//! `org.freedesktop.login1` service on a private `dbus-daemon` session bus:
//! a CI runner cannot lock, idle or switch the type of a real logind session,
//! and must not touch the host's. It exposes the same interface the
//! production code reads (`Manager.GetSession`, and the session's
//! `LockedHint`, `IdleHint`, `IdleSinceHint` and `Type` properties) and
//! announces changes with `PropertiesChanged`, as logind does. The bus daemon
//! and the back-end are the production ones.
//!
//! Needs `dbus-daemon` on `PATH`.
#![cfg(target_os = "linux")]

use ah_os_attention::logind::LogindAttention;
use ah_os_attention::{OsAttention, OsAttentionState};
use futures::StreamExt as _;
use std::process::{Child, Command};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zbus::connection::Builder;
use zbus::interface;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedObjectPath;

const SESSION_PATH: &str = "/org/freedesktop/login1/session/_31";

/// The private bus daemon, stopped when the test ends.
struct Bus(Child);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_bus(dir: &std::path::Path) -> (Bus, String) {
    let socket = dir.join("bus");
    let config = dir.join("bus.conf");
    std::fs::write(
        &config,
        format!(
            "<busconfig><type>session</type><listen>unix:path={}</listen><auth>EXTERNAL</auth>\
             <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
             <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
            socket.display()
        ),
    )
    .expect("bus config");
    let child = Command::new("dbus-daemon")
        .args(["--nofork", "--config-file"])
        .arg(&config)
        .spawn()
        .expect("start dbus-daemon (needed on PATH)");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !socket.exists() {
        assert!(Instant::now() < deadline, "the private bus did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    (Bus(child), format!("unix:path={}", socket.display()))
}

struct TestManager;

#[interface(name = "org.freedesktop.login1.Manager")]
impl TestManager {
    async fn get_session(&self, session_id: String) -> zbus::fdo::Result<OwnedObjectPath> {
        if session_id == "31" {
            OwnedObjectPath::try_from(SESSION_PATH)
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
        } else {
            Err(zbus::fdo::Error::Failed(format!("no session {session_id}")))
        }
    }
}

struct TestSession {
    locked: bool,
    idle: bool,
    idle_since_us: u64,
    session_type: String,
}

#[interface(name = "org.freedesktop.login1.Session")]
impl TestSession {
    #[zbus(property)]
    async fn locked_hint(&self) -> bool {
        self.locked
    }
    #[zbus(property)]
    async fn idle_hint(&self) -> bool {
        self.idle
    }
    #[zbus(property)]
    async fn idle_since_hint(&self) -> u64 {
        self.idle_since_us
    }
    #[zbus(property, name = "Type")]
    async fn session_type(&self) -> String {
        self.session_type.clone()
    }
    #[zbus(property, name = "Id")]
    async fn id(&self) -> String {
        "31".to_string()
    }
}

fn now_us() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros()).unwrap()
}

/// Start the test logind on a private bus with one session of `session_type`,
/// and the production back-end on a second connection to that bus.
async fn setup(
    dir: &std::path::Path,
    session_type: &str,
) -> (Bus, zbus::Connection, LogindAttention) {
    let (bus, address) = start_bus(dir);
    let service = Builder::address(address.as_str())
        .expect("bus address")
        .name("org.freedesktop.login1")
        .expect("login1 name")
        .serve_at("/org/freedesktop/login1", TestManager)
        .expect("serve the manager")
        .serve_at(
            SESSION_PATH,
            TestSession {
                locked: false,
                idle: false,
                idle_since_us: 0,
                session_type: session_type.to_string(),
            },
        )
        .expect("serve the session")
        .build()
        .await
        .expect("connect the test logind");
    let client = Builder::address(address.as_str())
        .expect("bus address")
        .build()
        .await
        .expect("connect the client");
    let attention =
        LogindAttention::for_session(&client, "31").await.expect("the session resolves");
    (bus, service, attention)
}

/// Change the test session and announce it, as logind does.
async fn update(service: &zbus::Connection, change: impl FnOnce(&mut TestSession)) {
    let iface = service
        .object_server()
        .interface::<_, TestSession>(SESSION_PATH)
        .await
        .expect("the test session is served");
    let emitter: &SignalEmitter<'_> = iface.signal_emitter();
    {
        let mut session = iface.get_mut().await;
        change(&mut session);
    }
    let session = iface.get().await;
    session.locked_hint_changed(emitter).await.expect("announce LockedHint");
    session.idle_hint_changed(emitter).await.expect("announce IdleHint");
    session.idle_since_hint_changed(emitter).await.expect("announce IdleSinceHint");
}

/// The next state on `changes`, if one comes within a second.
async fn next(
    changes: &mut futures::stream::BoxStream<'static, OsAttentionState>,
) -> Result<Option<OsAttentionState>, tokio::time::error::Elapsed> {
    tokio::time::timeout(Duration::from_secs(1), changes.next()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn logind_locked_hint_is_reported() {
    let dir = tempfile::Builder::new()
        .prefix("os-attention-")
        .tempdir_in("/tmp")
        .expect("scratch dir");
    let (_bus, service, attention) = setup(dir.path(), "x11").await;

    // The id ah-background hands its clients is logind's own session id.
    assert_eq!(attention.os_session_id().as_deref(), Some("31"));
    assert_eq!(
        attention.state().await.expect("state"),
        OsAttentionState {
            locked: Some(false),
            idle_secs: Some(0)
        },
        "an active, unlocked session"
    );

    let mut changes = attention.changes().await.expect("follow changes");

    // The screen locks: reported within a second.
    update(&service, |s| s.locked = true).await;
    let mut seen = next(&mut changes)
        .await
        .expect("a change within 1 s")
        .expect("the stream lives");
    while seen.locked != Some(true) {
        seen = next(&mut changes)
            .await
            .expect("the lock within 1 s")
            .expect("the stream lives");
    }

    // 90 s without input: the idle time follows IdleSinceHint.
    update(&service, |s| {
        s.locked = false;
        s.idle = true;
        s.idle_since_us = now_us() - 90_000_000;
    })
    .await;
    let mut seen = next(&mut changes)
        .await
        .expect("a change within 1 s")
        .expect("the stream lives");
    while seen.idle_secs.is_none_or(|i| i < 80) {
        seen = next(&mut changes)
            .await
            .expect("the idle time within 1 s")
            .expect("the stream lives");
    }
    assert!(
        seen.idle_secs.is_some_and(|i| (88..=95).contains(&i)),
        "idle about 90 s: {seen:?}"
    );
    assert_eq!(seen.locked, Some(false));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wayland_sessions_idle_time_is_unknown() {
    let dir = tempfile::Builder::new()
        .prefix("os-attention-")
        .tempdir_in("/tmp")
        .expect("scratch dir");
    let (_bus, service, attention) = setup(dir.path(), "wayland").await;
    update(&service, |s| {
        s.idle = true;
        s.idle_since_us = now_us() - 600_000_000;
    })
    .await;
    let state = attention.state().await.expect("state");
    assert_eq!(
        state.idle_secs, None,
        "Wayland idle counts as unknown, never as active"
    );
    assert_eq!(state.locked, Some(false), "the lock is still known");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_session_is_an_error() {
    let dir = tempfile::Builder::new()
        .prefix("os-attention-")
        .tempdir_in("/tmp")
        .expect("scratch dir");
    let (bus, address) = start_bus(dir.path());
    let _service = Builder::address(address.as_str())
        .unwrap()
        .name("org.freedesktop.login1")
        .unwrap()
        .serve_at("/org/freedesktop/login1", TestManager)
        .unwrap()
        .build()
        .await
        .unwrap();
    let client = Builder::address(address.as_str()).unwrap().build().await.unwrap();
    assert!(LogindAttention::for_session(&client, "99").await.is_err());
    drop(bus);
}

/// A session whose logind exposes no `LockedHint` (older logind).
struct TestSessionWithoutLock;

#[interface(name = "org.freedesktop.login1.Session")]
impl TestSessionWithoutLock {
    #[zbus(property)]
    async fn idle_hint(&self) -> bool {
        false
    }
    #[zbus(property)]
    async fn idle_since_hint(&self) -> u64 {
        0
    }
    #[zbus(property, name = "Type")]
    async fn session_type(&self) -> String {
        "x11".to_string()
    }
    #[zbus(property, name = "Id")]
    async fn id(&self) -> String {
        "31".to_string()
    }
}

/// Where the OS exposes no lock state, the lock is unknown, never unlocked
/// (A.12, agreed with the ah-background owner 2026-12-04).
#[tokio::test(flavor = "multi_thread")]
async fn a_session_without_locked_hint_reports_the_lock_as_unknown() {
    let dir = tempfile::Builder::new()
        .prefix("os-attention-")
        .tempdir_in("/tmp")
        .expect("scratch dir");
    let (_bus, address) = start_bus(dir.path());
    let _service = Builder::address(address.as_str())
        .unwrap()
        .name("org.freedesktop.login1")
        .unwrap()
        .serve_at("/org/freedesktop/login1", TestManager)
        .unwrap()
        .serve_at(SESSION_PATH, TestSessionWithoutLock)
        .unwrap()
        .build()
        .await
        .unwrap();
    let client = Builder::address(address.as_str()).unwrap().build().await.unwrap();
    let attention =
        LogindAttention::for_session(&client, "31").await.expect("the session resolves");
    let state = attention.state().await.expect("state");
    assert_eq!(
        state.locked, None,
        "no LockedHint: the lock is unknown, not unlocked"
    );
    assert_eq!(state.idle_secs, Some(0), "the idle hint is still read");
}
