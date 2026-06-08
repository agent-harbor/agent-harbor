// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M22 integration tests for the structured progress event stream
//! (`RemoteExecEvent`) and the per-call `ExecOptions::timeout`.
//!
//! These tests exercise the event surface through `MockRemoteExecutor`
//! (no real SSH required) to keep the test suite hermetic. The
//! SSH-backed path uses the exact same `events::emit()` helper and
//! event grammar, so coverage transfers; the real-SSH integration
//! tests in `ssh_integration.rs` confirm the SSH path end-to-end
//! against a localhost SSH server when one is available.

use ah_remote_exec::{
    ExecOptions, MockRemoteExecutor, RemoteExecEvent, RemoteExecutor, ScriptedResponse,
};
use std::time::Duration;
use tokio::sync::mpsc;

/// integration_ah_remote_exec_emits_structured_progress_events
///
/// Per the M22 verification table: when an event channel is provided,
/// `exec_with_options()` MUST emit `RemoteExecEvent` structs in the
/// documented sequence — ConnectStart → ConnectOk → CommandStart →
/// CommandStdout* → CommandStderr* → CommandEnd.
#[tokio::test]
async fn integration_ah_remote_exec_emits_structured_progress_events() {
    let mut mock = MockRemoteExecutor::new("test-host", "agent");
    mock.script_response(
        "echo hello",
        ScriptedResponse::success_with_stderr("hello\nworld\n", "note\n"),
    );

    let (tx, mut rx) = mpsc::channel::<RemoteExecEvent>(64);
    let opts = ExecOptions::new(Duration::from_secs(30)).with_events(tx);

    let output = mock.exec_with_options("echo hello", opts).await.unwrap();
    assert!(output.is_success());

    let mut events = Vec::new();
    while let Ok(e) = rx.try_recv() {
        events.push(e);
    }

    // First three events: connect + command start.
    assert!(matches!(events[0], RemoteExecEvent::ConnectStart { .. }));
    assert!(matches!(events[1], RemoteExecEvent::ConnectOk { .. }));
    assert!(
        matches!(&events[2], RemoteExecEvent::CommandStart { command } if command == "echo hello")
    );

    // Stdout lines streamed.
    let stdout_events: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            RemoteExecEvent::CommandStdout { line } => Some(line.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        stdout_events,
        vec!["hello".to_string(), "world".to_string()]
    );

    // Stderr line streamed.
    let stderr_events: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            RemoteExecEvent::CommandStderr { line } => Some(line.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(stderr_events, vec!["note".to_string()]);

    // Final event: CommandEnd with exit_code=0.
    match events.last().expect("at least one event") {
        RemoteExecEvent::CommandEnd { exit_code, .. } => assert_eq!(*exit_code, 0),
        e => panic!("expected CommandEnd, got {:?}", e),
    }
}

/// integration_ah_remote_exec_per_command_timeout_enforced
///
/// Per the M22 verification table: the per-call timeout from
/// `ExecOptions::timeout` MUST override the global default. The mock's
/// `ScriptedResponse::Timeout` always returns `CommandTimeout(d)` with
/// the per-call duration the executor was asked to honour — so we
/// assert the error round-trips that exact duration.
#[tokio::test]
async fn integration_ah_remote_exec_per_command_timeout_enforced() {
    let mut mock = MockRemoteExecutor::new("test-host", "agent");
    mock.script_response("sleep 60", ScriptedResponse::timeout());

    // Short per-call timeout (2s).
    let opts_short = ExecOptions::new(Duration::from_secs(2));
    let err_short = mock
        .exec_with_options("sleep 60", opts_short)
        .await
        .expect_err("expected CommandTimeout");
    match err_short {
        ah_remote_exec::RemoteExecError::CommandTimeout(d) => {
            assert_eq!(
                d,
                Duration::from_secs(2),
                "per-call timeout must round-trip"
            );
        }
        other => panic!("expected CommandTimeout(2s), got {:?}", other),
    }

    // Long per-call timeout (10m) on the SAME executor — proves the
    // per-call parameter overrides per-call without reconfiguring the
    // executor.
    let opts_long = ExecOptions::new(Duration::from_secs(600));
    let err_long = mock
        .exec_with_options("sleep 60", opts_long)
        .await
        .expect_err("expected CommandTimeout");
    match err_long {
        ah_remote_exec::RemoteExecError::CommandTimeout(d) => {
            assert_eq!(d, Duration::from_secs(600));
        }
        other => panic!("expected CommandTimeout(600s), got {:?}", other),
    }
}

/// Default-impl coverage: when `ExecOptions::event_tx` is None, the
/// call MUST behave identically to legacy `exec()` and return the same
/// `ExecOutput`. Important regression-safety net since the trait
/// default impl forwards to `exec()` for non-SSH implementations.
#[tokio::test]
async fn integration_ah_remote_exec_options_without_events_matches_legacy_exec() {
    let mut mock = MockRemoteExecutor::new("test-host", "agent");
    mock.script_response("uname -a", ScriptedResponse::success("Linux test\n"));

    let opts = ExecOptions::new(Duration::from_secs(5));
    let from_options = mock.exec_with_options("uname -a", opts).await.unwrap();

    let from_legacy = mock.exec("uname -a", Duration::from_secs(5)).await.unwrap();

    assert_eq!(from_options.stdout, from_legacy.stdout);
    assert_eq!(from_options.exit_code, from_legacy.exit_code);
}

/// Closed-channel + slow-consumer regression: emit() MUST drop events
/// silently when the receiver is gone, so observability never blocks
/// command execution.
#[tokio::test]
async fn integration_ah_remote_exec_events_dont_block_on_dropped_receiver() {
    let mut mock = MockRemoteExecutor::new("test-host", "agent");
    mock.script_response("echo x", ScriptedResponse::success("x\n"));

    let (tx, rx) = mpsc::channel::<RemoteExecEvent>(1);
    // Drop the receiver before the call — every emit() must turn into
    // a debug log + drop, NOT a panic / hang.
    drop(rx);

    let opts = ExecOptions::new(Duration::from_secs(5)).with_events(tx);
    let out = mock.exec_with_options("echo x", opts).await.unwrap();
    assert!(out.is_success());
}
