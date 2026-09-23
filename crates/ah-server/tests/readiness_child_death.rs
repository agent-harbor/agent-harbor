// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform regression coverage for "the spawned daemon died before
//! signalling readiness".
//!
//! `readiness_handshake.rs` covers the same ground, but it is `#![cfg(unix)]`
//! because it drives the handshake through `/bin/sh`. That left the case
//! untested on exactly the platform where it was broken: the Windows readiness
//! backend waits on an event object, and a dying child never signals one, so a
//! dead daemon was indistinguishable from a hung one and every launcher burned
//! its **entire** discovery budget before giving up.
//!
//! That was not a hypothetical on Windows: `ah daemon serve` could not run
//! there at all (`run_unified_server` in `ah-cli` was `#[cfg(unix)]` and the
//! Windows stub bailed immediately), so every `ah agent record` invocation —
//! i.e. every cell of the agent version matrices — spawned a daemon that died
//! instantly and then waited out the backstop. The daemon serves on Windows now
//! (see `ah-cli/tests/daemon_serves_on_every_platform.rs`), but prompt death
//! detection remains load-bearing: a daemon can still fail to start for other
//! reasons, and a launcher must learn that in milliseconds, not minutes.
//!
//! These tests therefore assert on *promptness*, not just on the final verdict:
//! a correct implementation reports the death as an event, so it must return in
//! a small fraction of the timeout it was given. Timing assertions use budgets
//! wide enough to survive a loaded CI host while still being nowhere near the
//! multi-minute stall they exist to catch.

use std::ffi::OsString;
use std::time::{Duration, Instant};

use ah_ipc::{ReadinessChannel, ReadinessError};
use ah_server::client::{EnsureDaemonOptions, READY_TOKEN_ENV, ensure_daemon_running};
use ah_server::spawn::spawn_detached;

/// The generous backstop a real launcher passes. Nothing here should get
/// anywhere near it — that is the whole point.
const GENEROUS_BACKSTOP: Duration = Duration::from_secs(60);

/// How long "promptly" is allowed to be. Death detection is event-driven, so
/// the real cost is process spawn plus scheduling; 15 s leaves room for a
/// heavily loaded host while staying far below [`GENEROUS_BACKSTOP`], so a
/// regression to timeout-driven detection cannot pass.
const PROMPT: Duration = Duration::from_secs(15);

/// Argv for a child that exits immediately without signalling readiness.
fn immediately_exiting_child() -> Vec<OsString> {
    if cfg!(windows) {
        vec!["cmd".into(), "/c".into(), "exit".into(), "0".into()]
    } else {
        vec!["/bin/sh".into(), "-c".into(), "exit 0".into()]
    }
}

fn env_with_token(token: &str) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    env.retain(|(k, _)| k != OsString::from(READY_TOKEN_ENV).as_os_str());
    env.push((READY_TOKEN_ENV.into(), token.into()));
    env
}

/// The primitive: once the waiter has been armed with the child's process
/// handle, a child that exits without signalling is reported as
/// [`ReadinessError::Died`] — promptly, on every platform.
#[test]
fn armed_waiter_reports_child_death_promptly() {
    let ch = ReadinessChannel::new().expect("create readiness channel");
    let env = env_with_token(ch.token());

    let child =
        spawn_detached(immediately_exiting_child(), env).expect("spawn detached readiness child");
    let mut waiter = ch.into_waiter();
    waiter.watch_child(&child).expect("arm child-death detection");
    drop(child);

    let started = Instant::now();
    let res = waiter.wait(GENEROUS_BACKSTOP);
    let elapsed = started.elapsed();

    assert!(
        matches!(res, Err(ReadinessError::Died)),
        "a child that exits without signalling must be reported as Died, got {res:?}"
    );
    assert!(
        elapsed < PROMPT,
        "death must be observed as an event, not inferred from the backstop: \
         took {elapsed:?} of a {GENEROUS_BACKSTOP:?} budget"
    );
}

/// The launcher: a daemon that can never start must fail discovery quickly
/// rather than at the deadline.
///
/// The bounded respawn loop still runs (a crash during init is retried, because
/// under load it is usually transient), so this is not asserting a single
/// attempt — only that the total is governed by the attempts and their small
/// backoffs rather than by `overall_timeout`.
#[tokio::test]
async fn ensure_daemon_running_fails_fast_when_the_daemon_cannot_start() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut opts = EnsureDaemonOptions::new(
        dir.path().join("server.pid"),
        dir.path().join("control.sock"),
    );
    opts.spawn_args = immediately_exiting_child();
    opts.overall_timeout = GENEROUS_BACKSTOP;

    let started = Instant::now();
    let res = ensure_daemon_running(opts).await;
    let elapsed = started.elapsed();

    assert!(
        res.is_err(),
        "discovery must fail when the daemon exits before signalling readiness"
    );
    let msg = format!("{:#}", res.err().expect("err"));
    assert!(
        msg.contains("exited during initialisation"),
        "the failure must be reported as a death during init, not as a timeout: {msg}"
    );
    assert!(
        elapsed < PROMPT,
        "discovery of an unstartable daemon must be bounded by the respawn attempts, \
         not by overall_timeout: took {elapsed:?} of a {GENEROUS_BACKSTOP:?} budget"
    );
}

/// The recorder: once discovery has failed, queueing more events must not
/// re-run the whole spawn storm for each one.
///
/// `DaemonSessionClient` sends session metadata, a running status, and a
/// terminal status, then flushes on close. Each of those went through
/// `reconnect` -> `ensure_daemon_running`, so an unreachable daemon multiplied
/// one already-expensive failure by four. The backoff window has to gate
/// *attempts*, not merely space them out.
#[tokio::test]
async fn recorder_does_not_repeat_discovery_for_every_queued_event() {
    use ah_rest_api_contract::types::SessionStatus;
    use ah_server::recorder::DaemonSessionClient;

    let dir = tempfile::tempdir().expect("tempdir");
    let mut client = DaemonSessionClient::open(
        "session-under-test".to_string(),
        dir.path().join("server.pid"),
        dir.path().join("control.sock"),
        immediately_exiting_child(),
        std::env::vars_os().collect(),
    );

    let status_event =
        |at: u64| ah_rest_api_contract::types::SessionEvent::status(SessionStatus::Running, at);

    // First send pays for discovery: spawn attempts plus their backoffs.
    let first_started = Instant::now();
    let _ = client.send(status_event(1)).await;
    let first = first_started.elapsed();
    assert!(
        first > Duration::from_millis(50),
        "expected the first send to actually attempt discovery, but it took only {first:?}"
    );

    // Everything after it arrives inside the backoff window and must be cheap.
    let rest_started = Instant::now();
    let _ = client.send(status_event(2)).await;
    let _ = client.send(status_event(3)).await;
    let _ = client.close().await;
    let rest = rest_started.elapsed();

    assert!(
        rest < first,
        "two more sends plus close must cost less than the single discovery that \
         already failed ({rest:?} vs {first:?}); a longer time means each event is \
         re-running discovery"
    );
    assert!(
        rest < Duration::from_secs(2),
        "sends inside the backoff window must return immediately, took {rest:?}"
    );
}
