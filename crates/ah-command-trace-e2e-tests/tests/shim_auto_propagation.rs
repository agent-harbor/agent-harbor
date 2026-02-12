// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// Verifies that the production shim auto-propagates itself into indirect
// children so CommandStart/CommandChunk events keep flowing beyond the first
// fork/exec hop.

use ah_command_trace_e2e_tests::{find_shim_path, platform::inject_shim_and_run};
#[cfg(not(windows))]
use ah_command_trace_proto::CommandChunk;
use ah_command_trace_proto::Request;
use ah_command_trace_server::test_utils::TestServer;
use tempfile::TempDir;
use tokio::task::JoinHandle;
use tokio::time::{Duration, sleep};

#[cfg(not(windows))]
fn chunk_contains(requests: &[Request], needle: &str) -> bool {
    requests.iter().any(|r| {
        if let Request::CommandChunk(CommandChunk { data, .. }) = r {
            String::from_utf8_lossy(data).contains(needle)
        } else {
            false
        }
    })
}

#[cfg(windows)]
fn has_command_start_executable(requests: &[Request], needle: &str) -> bool {
    requests.iter().any(|r| {
        if let Request::CommandStart(start) = r {
            String::from_utf8_lossy(&start.executable)
                .to_lowercase()
                .contains(needle)
        } else {
            false
        }
    })
}

/// Verifies that shim propagates to grandchild processes automatically.
#[cfg_attr(
    target_os = "macos",
    ignore = "shim dylib arch mismatch on macOS CI/local (arm64e)"
)]
#[tokio::test]
async fn indirect_children_keep_the_shim_loaded() {
    // Bring up the real SSZ server
    let tmp = TempDir::new().expect("tmpdir");
    let socket_path = tmp.path().join("trace.sock");
    let server = TestServer::new(&socket_path);
    let server_handle = server.clone();
    let server_task: JoinHandle<anyhow::Result<()>> =
        tokio::spawn(async move { server.run().await.map_err(|e| anyhow::anyhow!(e)) });

    // Give the server a moment to bind before the shim tries to connect.
    sleep(Duration::from_millis(75)).await;

    let shim = find_shim_path();

    // python (shim-loaded) -> python (shim-propagated) -> stdout marker
    #[cfg(not(windows))]
    let script = r#"
import subprocess, sys
subprocess.run([sys.executable, "-c", "print('AUTO_PROP_GRANDCHILD')"], check=True)
sys.stderr.flush()
"#;
    #[cfg(windows)]
    let cmd_exe =
        std::env::var("ComSpec").unwrap_or_else(|_| "C:\\Windows\\System32\\cmd.exe".to_string());
    #[cfg(windows)]
    let output = inject_shim_and_run(
        &shim,
        socket_path.to_string_lossy().as_ref(),
        &cmd_exe,
        &["/C", "cmd /C echo AUTO_PROP_GRANDCHILD"],
    )
    .await
    .expect("cmd launch");

    #[cfg(not(windows))]
    let output = inject_shim_and_run(
        &shim,
        socket_path.to_string_lossy().as_ref(),
        "python3",
        &["-c", script],
    )
    .await
    .expect("python launch");

    assert!(
        output.status.success(),
        "launcher should succeed: stdout={:?}, stderr={:?}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Let the shim flush any pending messages.
    sleep(Duration::from_millis(150)).await;

    let requests = server_handle.get_requests().await;
    server_task.abort();

    #[cfg(windows)]
    assert!(
        has_command_start_executable(&requests, "cmd.exe"),
        "expected propagated CommandStart from cmd grandchild; saw {:?}",
        requests
    );
    #[cfg(not(windows))]
    assert!(
        chunk_contains(&requests, "AUTO_PROP_GRANDCHILD"),
        "expected stdout chunk from grandchild; saw {:?}",
        requests
    );
}
