// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the D-Bus back-end tests share: a private `dbus-daemon` bus and a
//! test `org.freedesktop.login1` service. Each test file states why it
//! substitutes the OS service it talks to.
// Each test crate uses only part of this module.
#![allow(dead_code)]

use std::process::{Child, Command};
use std::time::{Duration, Instant};
use zbus::interface;
use zbus::zvariant::OwnedObjectPath;

/// The test logind's one session.
pub const SESSION_PATH: &str = "/org/freedesktop/login1/session/_31";

/// The private bus daemon, stopped when the test ends.
pub struct Bus(Child);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn start_bus(dir: &std::path::Path) -> (Bus, String) {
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

pub struct TestManager;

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

/// A session whose logind exposes no `LockedHint` (older logind).
pub struct TestSessionWithoutLock;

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
