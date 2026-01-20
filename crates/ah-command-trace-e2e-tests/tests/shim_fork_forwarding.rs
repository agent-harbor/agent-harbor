// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verify stdout/stderr from forked descendants are forwarded by the shim.

use ah_command_trace_proto::Request;
use ah_command_trace_server::test_utils::TestServer;
use std::path::PathBuf;
use tempfile::TempDir;

fn find_helper(name: &str) -> PathBuf {
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join(&profile);

    let direct = root.join(name);
    if direct.exists() {
        return direct;
    }

    let deps = root.join("deps").join(name);
    if deps.exists() {
        return deps;
    }

    panic!(
        "helper binary '{}' not found; run cargo build -p ah-command-trace-e2e-tests",
        name
    );
}

/// Verifies that shim forwards forked child output to server.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[allow(clippy::disallowed_methods)] // println! used for explicit skip messaging
#[tokio::test]
async fn shim_forwards_indirect_child_output() {
    // CI environments often disallow fork/LD_PRELOAD; keep parity with other shim e2e skips.
    if std::env::var("CI").is_ok() {
        println!("⚠️  Skipping fork forwarding test in CI environment");
        return;
    }

    let temp_dir = TempDir::new().expect("temp dir");
    let socket_path = temp_dir.path().join("trace.sock");
    let server = TestServer::new(&socket_path);
    let server_future = server.run();

    let helper_path = find_helper("fork_writer");

    let test_future = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let output = ah_command_trace_e2e_tests::execute_test_scenario(
            &socket_path.to_string_lossy(),
            &helper_path.to_string_lossy(),
            &[],
        )
        .await
        .expect("helper run");

        assert!(output.status.success(), "helper failed: {:?}", output);
    };

    let joined = tokio::time::timeout(std::time::Duration::from_secs(40), async {
        tokio::join!(server_future, test_future)
    })
    .await;

    match joined {
        Ok((server_result, ())) => {
            server_result.expect("server run");
            let requests = server.get_requests().await;

            // Capture stdout/stderr payloads from all chunks.
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            for req in requests {
                if let Request::CommandChunk(chunk) = req {
                    if chunk.stream_type == 0 {
                        stdout.extend_from_slice(&chunk.data);
                    } else if chunk.stream_type == 1 {
                        stderr.extend_from_slice(&chunk.data);
                    }
                }
            }

            let out = String::from_utf8_lossy(&stdout);
            let err = String::from_utf8_lossy(&stderr);

            assert!(
                out.contains("child:direct-stdout") && out.contains("grandchild:stdout"),
                "stdout should include child and grandchild output, got: {}",
                out
            );
            assert!(
                err.contains("child:direct-stderr") && err.contains("grandchild:stderr"),
                "stderr should include child and grandchild output, got: {}",
                err
            );
        }
        Err(_) => panic!("fork forwarding test timed out"),
    }
}
