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

    let helper_name = if cfg!(windows) {
        format!("{}.exe", name)
    } else {
        name.to_string()
    };

    let direct = root.join(&helper_name);
    if direct.exists() {
        return direct;
    }

    let deps = root.join("deps").join(&helper_name);
    if deps.exists() {
        return deps;
    }

    panic!(
        "helper binary '{}' not found; run cargo build -p ah-command-trace-e2e-tests",
        name
    );
}

#[cfg(windows)]
fn count_command_starts_for(requests: &[Request], needle: &str) -> usize {
    requests
        .iter()
        .filter_map(|req| {
            if let Request::CommandStart(start) = req {
                Some(String::from_utf8_lossy(&start.executable).to_lowercase())
            } else {
                None
            }
        })
        .filter(|exe| exe.contains(needle))
        .count()
}

/// Verifies that shim forwards forked child output to server.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    ignore
)]
#[tokio::test]
async fn shim_forwards_indirect_child_output() {
    // fork(2) + LD_PRELOAD work on every modern Linux/macOS CI runner.
    // The earlier `skip_in_ci_async!("fork/LD_PRELOAD not available in CI
    // environment")` guard was over-cautious — there is nothing CI-specific
    // about either primitive. Lifted in M14 follow-up.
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
            for req in &requests {
                if let Request::CommandChunk(chunk) = req {
                    if chunk.stream_type == 0 {
                        stdout.extend_from_slice(&chunk.data);
                    } else if chunk.stream_type == 1 {
                        stderr.extend_from_slice(&chunk.data);
                    }
                }
            }

            let out = String::from_utf8_lossy(&stdout);
            #[cfg(not(windows))]
            let err = String::from_utf8_lossy(&stderr);

            #[cfg(not(windows))]
            {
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

            #[cfg(windows)]
            {
                // Verify propagation by observing parent output and child/grandchild starts.
                assert!(
                    out.contains("parent:before-fork") && out.contains("parent:after-wait"),
                    "expected parent stdout markers, got: {}",
                    out
                );
                let starts = count_command_starts_for(&requests, "fork_writer");
                assert!(
                    starts >= 3,
                    "expected at least parent/child/grandchild CommandStart events, got {} from {:?}",
                    starts,
                    requests
                );
            }
        }
        Err(_) => panic!("fork forwarding test timed out"),
    }
}
