// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real OpenSSH client, run under the command-trace shim with a recorder
//! listening, moves its bytes intact.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "2. Fail-Open Connection
//! Strategy" (the shim never writes to, reads from or closes a descriptor it
//! no longer owns). `ssh` calls `closefrom(STDERR_FILENO + 1)` at the top of
//! `main`, which closed the recorder connection the shim had opened in its
//! constructor, and its TCP socket to the server then took that descriptor
//! number: the 0.6.16 shim wrote its trace frames into the encrypted stream
//! and the server dropped the connection. Fixed by 788872cd6a; the issue,
//! `issues/2026-11-04-the-command-trace-shim-writes-trace-frames-into-a-reused-fd-corrupting-ssh-sessions.org`,
//! was closed in f4d50a7e22. The shim crate's `recorder_fd_ownership` tests
//! pin the mechanism (each way a program can close the descriptor); this one
//! checks the program the bug was found with.
//!
//! `ssh_under_the_shim_transfers_bytes_intact`: `ssh` downloads 2 MB from a
//! private `sshd` this test starts on a free loopback port (and kills); the
//! bytes match. Skipped, and recorded as skipped, without `ssh`, `sshd` or
//! `ssh-keygen`.
//!
//! The shim under test is `AH_CMDTRACE_SHIM` when set (the
//! `build-cmdtrace-shim` nextest setup script exports the one it built;
//! pointing it at another build checks that build), otherwise the one in the
//! target directory. Run from inside an `ah` session, the test process
//! inherits that session's shim and recorder; `ssh` and `sshd` get none of
//! them, and `ssh` gets only the test's own shim (see `run_traced`).

#![cfg(target_os = "linux")]
#![allow(clippy::print_stderr, clippy::disallowed_methods)]

use ah_command_trace_server::test_utils::TestServer;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tempfile::TempDir;

#[path = "support/private_sshd.rs"]
mod private_sshd;

use private_sshd::{OPENSSH_BINARIES, PrivateSshd};

/// The shim to test: `AH_CMDTRACE_SHIM`, as the nextest setup script and
/// the shim crate's own tests name it, or the one in the target directory.
fn shim_under_test() -> PathBuf {
    std::env::var_os("AH_CMDTRACE_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(ah_command_trace_e2e_tests::find_shim_path)
}

/// Run `program args` with the shim preloaded and a recorder listening;
/// returns its output.
///
/// The program's preload and recorder are the test's alone: it starts
/// outside any `ah` session the test runs in
/// (`private_sshd::command_outside_the_session`), with `LD_PRELOAD` naming
/// only the shim under test and `AH_CMDTRACE_SOCKET` the test's recorder.
async fn run_traced(socket_dir: &Path, program: &Path, args: &[&str]) -> std::process::Output {
    let socket_path = socket_dir.join("trace.sock");
    let server = TestServer::new(&socket_path);
    let shim = shim_under_test();
    let run = async {
        // The server binds inside `run`; give it a moment, as the other
        // shim tests do.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut command = private_sshd::command_outside_the_session(
            program,
            &[
                ("LD_PRELOAD", shim.as_os_str()),
                ("AH_CMDTRACE_SOCKET", socket_path.as_os_str()),
            ],
        );
        command.args(args).env_remove("STACKABLE_HOOKS_LOG");
        let output = tokio::process::Command::from(command)
            .stdin(Stdio::null())
            .output()
            .await
            .expect("run the traced program");
        // Let the recorder read the last frames.
        tokio::time::sleep(Duration::from_millis(300)).await;
        output
    };
    tokio::time::timeout(Duration::from_secs(60), async {
        tokio::select! {
            output = run => output,
            result = server.run() => panic!("the test recorder stopped early: {result:?}"),
        }
    })
    .await
    .expect("traced program timed out")
}

#[tokio::test]
async fn ssh_under_the_shim_transfers_bytes_intact() -> anyhow::Result<()> {
    for binary in OPENSSH_BINARIES {
        ci_skip_tracker::skip_if_binary_unavailable!(
            binary,
            "the ssh regression drives the real OpenSSH client against a private sshd"
        );
    }
    let dir = TempDir::new()?;
    let sshd = PrivateSshd::start(dir.path());

    // 2 MB that no transport would produce by accident.
    let payload: Vec<u8> =
        (0u32..2_000_000).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let payload_path = dir.path().join("payload");
    std::fs::write(&payload_path, &payload)?;

    let ssh = private_sshd::find_on_path("ssh").expect("ssh on PATH");
    let config = sshd.client_config.display().to_string();
    let remote = format!("cat {}", payload_path.display());
    let output = run_traced(dir.path(), &ssh, &["-F", &config, "t", &remote]).await;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "ssh under the shim failed: {:?}; stderr: {stderr}",
        output.status
    );
    assert_eq!(
        output.stdout.len(),
        payload.len(),
        "ssh under the shim delivered a different number of bytes; stderr: {stderr}"
    );
    assert!(
        output.stdout == payload,
        "ssh under the shim corrupted the transfer"
    );
    Ok(())
}
