// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A traced command whose command-trace bridge goes away while it runs (the
//! recorder exited) prints exactly what it prints untraced and exits the
//! same way (`specs/Clickable-Identifiers.md` § "When tracing fails"): the
//! shim's sends to the closed socket raise no `SIGPIPE` in the command and
//! write nothing on its standard error.
//!
//! The command runs under the real shim (`LD_PRELOAD`) with `SIGPIPE` at its
//! default disposition (a `/bin/sh` loop). Linux only: macOS strips
//! `DYLD_INSERT_LIBRARIES` from the protected `/bin/sh`, so the shim would not
//! load there. The bridge is the command-trace server's own test server,
//! which answers the shim's handshake, running on its own runtime so that
//! dropping that runtime closes the listener and every connection at once, as
//! a recorder's exit does. The recorder itself is not used: its exit also
//! hangs up the agent's terminal, which would end the command for a reason
//! that has nothing to do with tracing.

#![cfg(target_os = "linux")]

use ah_command_trace_server::test_utils::TestServer;
use std::time::Duration;

/// Prints numbered lines on both streams, pausing between them, so the bridge
/// goes away in the middle of its output.
const SCRIPT: &str = "i=0; while [ $i -lt 40 ]; do echo out-$i; echo err-$i 1>&2; \
                      i=$((i+1)); sleep 0.05; done; echo done";

#[cfg(target_os = "linux")]
const PRELOAD: &str = "LD_PRELOAD";

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_traced_command_keeps_its_output_when_its_bridge_goes_away() {
    let untraced = tokio::process::Command::new("/bin/sh")
        .args(["-c", SCRIPT])
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove(PRELOAD)
        .env("STACKABLE_HOOKS_LOG", "0")
        .output()
        .await
        .expect("run the command untraced");

    let dir = tempfile::Builder::new().prefix("ahs").tempdir().expect("socket dir");
    let socket = dir.path().join("t.sock");
    let server = TestServer::new(&socket);
    let received = server.clone();
    // Its own runtime, so dropping it closes the listener and every
    // connection, as the recorder's exit does.
    let bridge = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("bridge runtime");
    bridge.spawn(async move { server.run().await });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let traced = tokio::process::Command::new("/bin/sh")
        .args(["-c", SCRIPT])
        .env(PRELOAD, ah_command_trace_e2e_tests::find_shim_path())
        .env("AH_CMDTRACE_SOCKET", &socket)
        .env_remove("AH_CMDTRACE_LOG")
        // The test suite turns the hook library's debug lines on
        // (`scripts/run-test-suite.sh`); they are not the shim's reports.
        .env("STACKABLE_HOOKS_LOG", "0")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run the command traced");
    // Let it trace a few lines, then take the bridge away mid-command.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let traced_before = received.get_requests().await.len();
    tokio::task::spawn_blocking(move || bridge.shutdown_timeout(Duration::from_secs(5)))
        .await
        .expect("drop the bridge");
    let traced = tokio::time::timeout(Duration::from_secs(30), traced.wait_with_output())
        .await
        .expect("the command must finish without its bridge")
        .expect("wait for the command");

    assert!(
        traced_before > 0,
        "the command was traced before its bridge went away"
    );
    assert!(
        traced.status.success(),
        "the command exits as it does untraced (a SIGPIPE from the shim's send would end it): \
         {:?}",
        traced.status
    );
    assert_eq!(
        String::from_utf8_lossy(&traced.stdout),
        String::from_utf8_lossy(&untraced.stdout),
        "stdout is byte-identical to the untraced run"
    );
    assert_eq!(
        String::from_utf8_lossy(&traced.stderr),
        String::from_utf8_lossy(&untraced.stderr),
        "stderr is byte-identical to the untraced run: the shim reports nothing there"
    );
}
