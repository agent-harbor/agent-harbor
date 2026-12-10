// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The answer `ah session popup` and `ah session switch-account` print (M9e):
//! one compact JSON line, `{"outcome":"delivered",...}` or
//! `{"outcome":"no-viewer"}`, as `ah tui open` prints its own. The desktop app
//! reads exactly that line (`electron-app/src/main/session-intent.ts`), so an
//! answer spread over several lines reads as a failed delivery there, and the
//! app would open the task page even when a viewer took the popup.
//!
//! What is real: the built `ah` binary. It runs in a private home whose control
//! socket does not exist, so the daemon client answers `no-viewer` without a
//! daemon (`dashboard_lease::deliver_to_viewers`); nothing is started.
#![cfg(unix)]

use std::process::Command;

use ah_process_output::ReliableOutput;

/// Runs the built `ah` with `args` in a private home with no daemon.
fn ah_without_a_daemon(args: &[&str]) -> std::process::Output {
    let home = tempfile::tempdir().expect("a private home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.path())
        .env("AH_HOME", home.path().join("ah"))
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("XDG_STATE_HOME", home.path().join("state"))
        .env("XDG_DATA_HOME", home.path().join("data"))
        .env("AH_DAEMON_CONTROL_SOCK", home.path().join("no-daemon.sock"))
        .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
        .env("RUST_LOG", "off");
    let output = command.reliable_output().expect("run ah");
    drop(home);
    output
}

fn assert_one_line_answer(args: &[&str]) {
    let output = ah_without_a_daemon(args);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{args:?} exits 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        stdout, "{\"outcome\":\"no-viewer\"}\n",
        "{args:?} prints its answer as one compact JSON line"
    );
}

#[test]
fn a_session_popup_answers_on_one_json_line() {
    assert_one_line_answer(&["session", "popup", "m9e-answer-1", "cost"]);
}

#[test]
fn an_account_switch_answers_on_one_json_line() {
    assert_one_line_answer(&[
        "session",
        "switch-account",
        "m9e-answer-1",
        "--to",
        "claude:work",
    ]);
}
