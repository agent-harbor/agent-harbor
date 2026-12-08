// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Notification-Routing A.12: the macOS and Windows back-ends read the real
//! session's state (`milestones/Notification-Routing.milestones.org` § A.12,
//! `macos_and_windows_backends_read_real_os_state`; the sources are in
//! `specs/UI-Introspection-and-Steering-Broker.md` § Client Attention
//! Reports, the ah-background bullet).
//!
//! Nothing is substituted: the test reads the OS. It must run inside an
//! unlocked desktop session (not a bare SSH session, which has no GUI
//! session to read) and nobody may touch the keyboard or mouse for its
//! few seconds.
#![cfg(any(target_os = "macos", target_os = "windows"))]

use ah_os_attention::own_session;
use std::time::Duration;

#[tokio::test]
async fn macos_and_windows_backends_read_real_os_state() {
    let attention = own_session().await.expect("the platform back-end");
    let session = attention.os_session_id();
    assert!(session.is_some(), "the session id is read");

    let first = attention.state().await.expect("state");
    assert_eq!(
        first.locked,
        Some(false),
        "an unlocked session reads locked=false: {first:?}"
    );
    let before = first.idle_secs.expect("the idle time is known");

    tokio::time::sleep(Duration::from_secs(3)).await;
    let second = attention.state().await.expect("state");
    let after = second.idle_secs.expect("the idle time is known");
    assert!(
        after >= before + 2,
        "the idle time advances without input: {before} s, then {after} s"
    );
    println!("session {session:?}: {first:?}, then {second:?}");
}
