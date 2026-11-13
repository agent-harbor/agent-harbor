// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression test for the Stage-A close-session RPC
//! (Milestone 1, 2026-06-01).
//!
//! Exercises the full RPC round-trip end-to-end:
//!   1. Spawn the `agentharborfs-daemon` binary on a temporary unix socket.
//!   2. Connect a client.
//!   3. Create a blank branch — the simulated "session begin".
//!   4. Verify the branch appears in `branch_list`.
//!   5. Verify a public branch id learned from branch_list is not a valid
//!      close_session capability.
//!   6. Call `close_session(cleanup_token)` — the simulated "session end".
//!   7. Verify the branch no longer appears in `branch_list`.
//!   8. Call `close_session` AGAIN with the same token; verify the
//!      handler is idempotent (returns success).
//!   9. Call `close_session` with an unknown / garbage token; verify
//!      the handler is idempotent there too.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use agentharborfs_client::{AgentHarborFsClient, ClientConfig};
use agentharborfs_e2e_tests::find_daemon_path;
use ah_process_output::ReliableWaitWithOutput;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Full round-trip regression test for `Request::CloseSession`.
#[test]
fn close_session_drops_branch_and_is_idempotent() {
    let daemon_path = find_daemon_path();

    let socket_dir = tempfile::Builder::new()
        .prefix("agentharborfs-close-session-")
        .tempdir()
        .expect("failed to create temporary directory for daemon socket");
    let socket_path = socket_dir.path().join("agentharborfs.sock");

    let repo_dir = tempfile::Builder::new()
        .prefix("agentharborfs-close-session-repo-")
        .tempdir()
        .expect("failed to create temporary repository");
    fs::write(
        repo_dir.path().join("README.md"),
        "close_session regression test\n",
    )
    .expect("failed to write repository marker");

    let child = Command::new(&daemon_path)
        .arg(socket_path.to_string_lossy().to_string())
        .arg("--lower-dir")
        .arg(repo_dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn agentharborfs-daemon process");

    wait_for_socket(&socket_path, Duration::from_secs(5))
        .expect("agentharborfs-daemon did not create socket in time");

    let client_config =
        ClientConfig::builder("close-session-regression", env!("CARGO_PKG_VERSION"))
            .feature("control-plane")
            .read_timeout(Duration::from_secs(5))
            .write_timeout(Duration::from_secs(5))
            .build()
            .expect("failed to build AgentHarborFS client configuration");

    let mut client =
        AgentHarborFsClient::connect(&socket_path, &client_config).expect("failed to connect");
    let _ = writeln!(io::stdout(), "close_session: connected to daemon");

    // Simulated session-begin: allocate a blank branch — this is
    // exactly what the interpose-mode workspace prep does.
    let branch = client
        .branch_create_blank(Some("close-session-regression".to_string()))
        .expect("branch_create_blank failed");
    let branch_id = branch.id.clone();
    let cleanup_token = branch
        .cleanup_token
        .clone()
        .expect("branch_create_blank should return a cleanup token");
    let _ = writeln!(io::stdout(), "close_session: created branch {}", branch_id);

    // Confirm the branch is visible to branch_list before
    // close_session.
    let branches_before = client.branch_list().expect("branch_list failed");
    assert!(
        branches_before.iter().any(|b| b.id == branch_id),
        "expected freshly-created branch {} to appear in branch_list, got {:?}",
        branch_id,
        branches_before.iter().map(|b| &b.id).collect::<Vec<_>>(),
    );

    // A public branch id is observable through branch_list, so it must not act as
    // a close_session capability. This used to drop the victim branch.
    client
        .close_session(&branch_id)
        .expect("close_session with public branch id must be idempotent");
    let branches_after_public_id =
        client.branch_list().expect("branch_list failed after public-id close attempt");
    assert!(
        branches_after_public_id.iter().any(|b| b.id == branch_id),
        "public branch id must not close branch {}; got {:?}",
        branch_id,
        branches_after_public_id.iter().map(|b| &b.id).collect::<Vec<_>>(),
    );

    // First close_session with the private cleanup token: should succeed and
    // drop the branch.
    client.close_session(&cleanup_token).expect("close_session (first call) failed");
    let _ = writeln!(io::stdout(), "close_session: first close succeeded");

    // The branch must be gone after close_session.  This is what
    // distinguishes a real session drop from a tombstone — the
    // branch entry is REMOVED from `FsCore::branches`, not just
    // marked deleted.
    let branches_after = client.branch_list().expect("branch_list failed after close");
    assert!(
        branches_after.iter().all(|b| b.id != branch_id),
        "expected branch {} to be gone after close_session, got {:?}",
        branch_id,
        branches_after.iter().map(|b| &b.id).collect::<Vec<_>>(),
    );

    // Second close_session with the same token must also succeed
    // (idempotent across the "session already dropped" case — this
    // is the contract the launcher depends on for partial-failure
    // retries).
    client
        .close_session(&cleanup_token)
        .expect("close_session (second call, same token) must be idempotent");
    let _ = writeln!(
        io::stdout(),
        "close_session: second close (same token) succeeded"
    );

    // Close-session with a totally unknown token must succeed too
    // (idempotent across the "daemon never saw this session" case —
    // happens after a daemon restart).
    client
        .close_session("deadbeefdeadbeef")
        .expect("close_session (unknown token, parseable) must be idempotent");
    let _ = writeln!(
        io::stdout(),
        "close_session: third close (unknown but parseable token) succeeded"
    );

    // Close-session with garbage that doesn't parse as BranchId must
    // ALSO succeed (idempotent across "stale on-disk metadata"
    // scenarios where the launcher's cleanup_token isn't even a
    // valid BranchId encoding).
    client
        .close_session("not-a-valid-branch-id")
        .expect("close_session (garbage token) must be idempotent");
    let _ = writeln!(
        io::stdout(),
        "close_session: fourth close (garbage token) succeeded"
    );

    terminate_child(child);
}

/// Wait for `path` to appear on disk; returns Err on timeout.
fn wait_for_socket(path: &Path, timeout: Duration) -> std::io::Result<()> {
    let start = Instant::now();
    while !path.exists() {
        if start.elapsed() > timeout {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("socket {} not created within {:?}", path.display(), timeout),
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Kill the daemon process and surface its stdout/stderr for
/// debugging on test failure.
fn terminate_child(mut child: Child) {
    let _ = child.kill();
    match child.reliable_wait_with_output() {
        Ok(output) => {
            if !output.stdout.is_empty() {
                let _ = writeln!(
                    io::stdout(),
                    "agentharborfs-daemon stdout:\n{}",
                    String::from_utf8_lossy(&output.stdout)
                );
            }
            if !output.stderr.is_empty() {
                let _ = writeln!(
                    io::stderr(),
                    "agentharborfs-daemon stderr:\n{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
        Err(err) => {
            let _ = writeln!(
                io::stderr(),
                "failed to gather agentharborfs-daemon output: {err}"
            );
        }
    }
}
