// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end check that the readiness handshake survives a real `fork`+`exec`
//! via [`ah_daemon::spawn::spawn_detached`] — the exact mechanism the
//! cold-start launcher and the upgrade hand-off coordinator rely on.
//!
//! The unit tests in `ah_ipc::readiness` already cover the primitive in
//! isolation (across a bare `fork`). These tests close the remaining gap: that
//! the write FD is actually inherited *through an `exec`* (CLOEXEC cleared on the
//! channel's write end), that the FD number transported in
//! [`ah_daemon::client::READY_TOKEN_ENV`] is valid in the spawned program, and
//! that the launcher's waiter observes `Ready` / `Died` accordingly.
//!
//! The "daemon" here is a trivial `/bin/sh` invocation: it signals readiness by
//! writing one byte to the inherited FD whose number it reads back from the
//! environment token — mirroring what `signal_readiness_if_requested` does in the
//! real daemon, without needing a control socket or PID file.

#![cfg(unix)]

use std::ffi::OsString;
use std::time::Duration;

use ah_daemon::client::READY_TOKEN_ENV;
use ah_daemon::spawn::spawn_detached;
use ah_ipc::{ReadinessChannel, ReadinessError};

fn base_env_with_token(token: &str) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    // Drop any inherited stale token, then add the fresh one (last wins anyway).
    env.retain(|(k, _)| k != OsString::from(READY_TOKEN_ENV).as_os_str());
    env.push((READY_TOKEN_ENV.into(), token.into()));
    env
}

#[test]
fn ready_byte_is_delivered_through_spawn_detached() {
    let ch = ReadinessChannel::new().expect("create readiness channel");
    let token = ch.token().to_string();
    let env = base_env_with_token(&token);

    // `printf x >&N` writes a byte to inherited FD N (the token == the write FD
    // number). A short sleep first so the launcher is already parked in `wait`.
    let script = "sleep 0.2; printf x >&$AH_DAEMON_READY_TOKEN";
    let args: Vec<OsString> = vec!["/bin/sh".into(), "-c".into(), script.into()];

    spawn_detached(args, env).expect("spawn detached readiness child");

    let waiter = ch.into_waiter();
    let res = waiter.wait(Duration::from_secs(10));
    assert!(
        res.is_ok(),
        "expected Ready across spawn_detached, got {res:?}"
    );
}

#[test]
fn child_exit_without_signal_is_detected_as_died() {
    let ch = ReadinessChannel::new().expect("create readiness channel");
    let token = ch.token().to_string();
    let env = base_env_with_token(&token);

    // Exit promptly WITHOUT writing the ready byte. The inherited write FD is
    // closed on exit, so the launcher must observe EOF -> `Died` (not a timeout).
    let args: Vec<OsString> = vec!["/bin/sh".into(), "-c".into(), "exit 0".into()];

    spawn_detached(args, env).expect("spawn detached readiness child");

    let waiter = ch.into_waiter();
    let res = waiter.wait(Duration::from_secs(10));
    assert!(
        matches!(res, Err(ReadinessError::Died)),
        "expected Died when the child exits without signalling, got {res:?}"
    );
}
