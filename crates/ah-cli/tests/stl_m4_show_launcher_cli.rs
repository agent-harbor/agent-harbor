// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M4: the real `ah server show-launcher` binary against the Background
//! Process's control endpoint.
//!
//! Mocks: the Background Process is replaced by the real
//! `LauncherControlServer` with a handler that counts requests, because the
//! real process needs a display; the window itself is covered by
//! `crates/ah-background/tests/stl_m4_show_launcher.rs`. The `ah` binary, the
//! socket and the environment-based path discovery are real. `AH_HOME` and
//! the endpoint variable point into a temporary directory, so nothing touches
//! the developer's own Background Process.
#![cfg(unix)]

use std::{
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use ah_core::resident::launcher_control::LauncherControlServer;
use ah_process_output::ReliableOutput;

fn ah(home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .env("AH_HOME", home)
        .env_remove("AH_BACKGROUND_LAUNCHER_SOCK")
        .env_remove("AH_BACKGROUND_INSTANCE_LOCK")
        .env_remove("AH_DAEMON_PID_FILE")
        .args(["server", "show-launcher"]);
    command
}

#[test]
fn show_launcher_command_fails_clearly_when_no_background_process_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = ah(dir.path()).reliable_output().expect("run ah");
    assert!(
        !output.status.success(),
        "nothing is running, so it must fail"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Background Process is not running"),
        "{stderr}"
    );
    assert!(
        !dir.path().join("server.pid").exists(),
        "the command starts nothing (no daemon either)"
    );
}

#[test]
fn show_launcher_command_asks_the_running_background_process() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("ah-background.sock");
    let shown = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&shown);
    let _server = LauncherControlServer::start(
        &socket,
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    )
    .expect("start");

    // Found beside the instance lock, the way a redirected state directory
    // redirects the Background Process.
    let output = ah(dir.path())
        .env(
            "AH_BACKGROUND_INSTANCE_LOCK",
            dir.path().join("ah-background.lock"),
        )
        .reliable_output()
        .expect("run ah");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(shown.load(Ordering::SeqCst), 1);

    // And through the explicit endpoint variable.
    let output = ah(dir.path())
        .env("AH_BACKGROUND_LAUNCHER_SOCK", &socket)
        .reliable_output()
        .expect("run ah");
    assert!(output.status.success());
    assert_eq!(shown.load(Ordering::SeqCst), 2);
}
