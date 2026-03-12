// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the devcontainer lifecycle manager.
//!
//! These tests require a working Docker or Podman installation and are
//! skipped at runtime (not via `#[ignore]`) when no container runtime
//! is available. This keeps the test suite green on CI machines that
//! lack Docker/Podman while still exercising the full lifecycle on
//! capable hosts.
//!
//! ## Prerequisites
//!
//! - Docker or Podman installed and running
//! - Network access to pull `alpine:latest` (or the image already cached)
//!
//! ## Test Logging
//!
//! Each test creates a dedicated log file in the system temp directory.
//! On success, only minimal output is printed. On failure, the log file
//! path and size are included in the panic message so developers can
//! inspect the full output.
//!
//! ## Container Startup Workaround
//!
//! The [`ContainerConfig`] from `ah-container-runtime` does not expose a
//! `command` field, so calling `start()` with alpine causes the container
//! to exit immediately (alpine's default CMD is `/bin/sh` which exits in
//! detached mode). Integration tests work around this by starting the
//! container manually via CLI with `sleep infinity` and injecting the
//! container ID into the manager via [`DevcontainerManager::set_container_id_for_testing`].

use std::io::Write;
use std::path::PathBuf;

use ah_devcontainer::config::DevcontainerConfig;
use ah_devcontainer::manager::DevcontainerManager;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Check whether Docker or Podman is available and functional on this host.
///
/// Runs `docker info` (or `podman info`) synchronously. Returns `true` only
/// if the command succeeds, which implies the daemon is running and the
/// current user has permission to interact with it.
fn docker_or_podman_available() -> bool {
    let docker_ok = std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if docker_ok {
        return true;
    }

    std::process::Command::new("podman")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Detect which container runtime binary is available on this host.
///
/// Returns `"docker"` or `"podman"`, preferring Docker.
fn detect_runtime_binary() -> &'static str {
    let docker_ok = std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if docker_ok { "docker" } else { "podman" }
}

/// Create a log file for the test and return the path and file writer.
///
/// The log file is placed in the system temp directory with the test name
/// as part of the filename, following the project convention of per-test logs.
fn create_test_log(test_name: &str) -> (PathBuf, std::fs::File) {
    let path = std::env::temp_dir().join(format!("ah-test-{test_name}.log"));
    let file = std::fs::File::create(&path).expect("failed to create test log file");
    (path, file)
}

/// Return the size of the log file at the given path, or 0 if unavailable.
fn log_size(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Build a minimal devcontainer config using `alpine:latest`.
fn minimal_alpine_config() -> DevcontainerConfig {
    DevcontainerConfig::from_json(r#"{ "image": "alpine:latest" }"#)
        .expect("should parse minimal config")
}

/// Guard that removes a container on drop, ensuring cleanup even on test failure.
struct CleanupGuard {
    bin: String,
    name: String,
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new(&self.bin)
            .args(["rm", "-f", &self.name])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Start a long-running alpine container via CLI and return a cleanup guard.
///
/// Uses `sleep infinity` to keep the container running for the duration of the test.
/// Returns the container name on success, or panics with the log path on failure.
fn start_alpine_container(
    bin: &str,
    log_file: &mut std::fs::File,
    log_path: &std::path::Path,
) -> (String, CleanupGuard) {
    let container_name = format!("ah-test-{}", uuid::Uuid::new_v4());
    writeln!(log_file, "Container name: {container_name}").ok();

    let start_output = std::process::Command::new(bin)
        .args([
            "run",
            "-d",
            "--name",
            &container_name,
            "alpine:latest",
            "sleep",
            "infinity",
        ])
        .output();

    match &start_output {
        Ok(o) if o.status.success() => {
            writeln!(log_file, "Container started via CLI").ok();
        }
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr);
            writeln!(log_file, "FAIL: CLI start failed: {stderr}").ok();
            panic!(
                "failed to start test container: {stderr}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: CLI start error: {e}").ok();
            panic!("failed to run {bin}: {e}");
        }
    }

    let guard = CleanupGuard {
        bin: bin.to_string(),
        name: container_name.clone(),
    };
    (container_name, guard)
}

/// Set the container ID on a DevcontainerManager for testing purposes.
///
/// Uses the `set_container_id_for_testing` method exposed by the crate for
/// integration test support.
fn set_container_id(manager: &mut DevcontainerManager, name: &str) {
    manager.set_container_id_for_testing(ah_container_runtime::ContainerId(name.to_string()));
}

/// Clear the container ID to prevent the Drop handler from trying to clean up
/// (the CleanupGuard handles container removal).
fn clear_container_id(manager: &mut DevcontainerManager) {
    manager.clear_container_id_for_testing();
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Integration test: verify Docker/Podman runtime detection through
/// [`DevcontainerManager::new()`].
///
/// This test creates a DevcontainerManager and verifies the runtime is
/// detected and default values are correct. Skipped if no container
/// runtime is available.
#[tokio::test]
async fn test_devcontainer_runtime_detection() {
    let (log_path, mut log_file) = create_test_log("devcontainer_runtime_detection");

    if !docker_or_podman_available() {
        writeln!(
            log_file,
            "SKIP: neither Docker nor Podman is available on this host"
        )
        .ok();
        return;
    }

    writeln!(
        log_file,
        "Docker/Podman detected, testing DevcontainerManager::new()"
    )
    .ok();

    let config = minimal_alpine_config();
    let workspace = std::env::temp_dir().join("ah-test-devcontainer-detect");
    std::fs::create_dir_all(&workspace).ok();

    match DevcontainerManager::new(config, workspace) {
        Ok(manager) => {
            writeln!(
                log_file,
                "DevcontainerManager created successfully: {:?}",
                manager
            )
            .ok();

            // Verify that the manager reports the expected default access point port.
            assert_eq!(
                manager.access_point_port(),
                9080,
                "default access point port should be 9080"
            );

            // Verify that no container is running yet.
            assert!(
                manager.container_id().is_none(),
                "no container should be running before start()"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: DevcontainerManager::new() failed: {e}").ok();
            panic!(
                "DevcontainerManager::new() failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    writeln!(log_file, "Runtime detection test PASSED").ok();
}

/// Integration test: execute a command inside a devcontainer.
///
/// Starts a container from a minimal devcontainer config with `alpine:latest`,
/// executes `echo hello` inside it, verifies stdout contains "hello", and
/// cleans up. Skipped if no Docker/Podman is available.
#[tokio::test]
async fn test_devcontainer_exec() {
    if cfg!(windows) {
        ci_skip_tracker::skip_void!(
            "Linux container images not available on Windows container host"
        );
    }

    let (log_path, mut log_file) = create_test_log("devcontainer_exec");

    if !docker_or_podman_available() {
        writeln!(
            log_file,
            "SKIP: neither Docker nor Podman is available on this host"
        )
        .ok();
        return;
    }

    writeln!(log_file, "Docker/Podman detected, starting exec test").ok();

    let config = minimal_alpine_config();
    let workspace = std::env::temp_dir().join("ah-test-devcontainer-exec");
    std::fs::create_dir_all(&workspace).ok();

    let mut manager = match DevcontainerManager::new(config, workspace) {
        Ok(m) => m,
        Err(e) => {
            writeln!(log_file, "SKIP: DevcontainerManager::new() failed: {e}").ok();
            return;
        }
    };

    let bin = detect_runtime_binary();
    let (container_name, _guard) = start_alpine_container(bin, &mut log_file, &log_path);
    set_container_id(&mut manager, &container_name);

    // Wait briefly for the container to fully start.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // Execute `echo hello` inside the container.
    writeln!(log_file, "Executing 'echo hello' inside container...").ok();
    match manager.exec(&["echo", "hello"]).await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            writeln!(log_file, "Exec exit code: {}", output.exit_code).ok();
            writeln!(log_file, "Exec stdout: {}", stdout.trim()).ok();

            assert_eq!(output.exit_code, 0, "echo should exit with 0");
            assert!(
                stdout.contains("hello"),
                "stdout should contain 'hello', got: {stdout}"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: exec failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "exec failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // Clear the container_id so the Drop handler doesn't try to clean up
    // (the CleanupGuard handles that).
    clear_container_id(&mut manager);

    writeln!(log_file, "Exec test PASSED").ok();
}

/// Integration test: full container lifecycle (start, is_running, stop, verify stopped).
///
/// Skipped if no Docker/Podman is available.
#[tokio::test]
async fn test_devcontainer_lifecycle() {
    if cfg!(windows) {
        ci_skip_tracker::skip_void!(
            "Linux container images not available on Windows container host"
        );
    }

    let (log_path, mut log_file) = create_test_log("devcontainer_lifecycle");

    if !docker_or_podman_available() {
        writeln!(
            log_file,
            "SKIP: neither Docker nor Podman is available on this host"
        )
        .ok();
        return;
    }

    writeln!(log_file, "Docker/Podman detected, starting lifecycle test").ok();

    let config = minimal_alpine_config();
    let workspace = std::env::temp_dir().join("ah-test-devcontainer-lifecycle");
    std::fs::create_dir_all(&workspace).ok();

    let mut manager = match DevcontainerManager::new(config, workspace) {
        Ok(m) => m,
        Err(e) => {
            writeln!(log_file, "SKIP: DevcontainerManager::new() failed: {e}").ok();
            return;
        }
    };

    let bin = detect_runtime_binary();
    let (container_name, _guard) = start_alpine_container(bin, &mut log_file, &log_path);
    set_container_id(&mut manager, &container_name);

    // Wait for the container to be fully running.
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;

    // --- VERIFY RUNNING ---
    writeln!(log_file, "Checking is_running()...").ok();
    match manager.is_running().await {
        Ok(health) => {
            writeln!(log_file, "Health check: {:?}", health).ok();
            assert_eq!(
                health.status,
                ah_container_runtime::lifecycle::ContainerStatus::Running,
                "container should be running, got: {:?}",
                health.status
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: is_running() failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "is_running() failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // --- STOP ---
    writeln!(log_file, "Stopping container...").ok();
    match manager.stop().await {
        Ok(()) => {
            writeln!(log_file, "Container stopped successfully").ok();
        }
        Err(e) => {
            writeln!(log_file, "FAIL: stop() failed: {e}").ok();
            panic!(
                "stop() failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // After stop(), the container_id should be cleared.
    assert!(
        manager.container_id().is_none(),
        "container_id should be None after stop()"
    );

    writeln!(log_file, "Lifecycle test PASSED").ok();
}

/// Integration test: file transfer into and out of a devcontainer.
///
/// - Creates a temp file on the host, copies it into the container, execs
///   `cat` to verify contents.
/// - Creates a file inside the container via exec, copies it out, verifies
///   contents on the host.
///
/// Skipped if no Docker/Podman is available.
#[tokio::test]
async fn test_devcontainer_file_transfer() {
    if cfg!(windows) {
        ci_skip_tracker::skip_void!(
            "Linux container images not available on Windows container host"
        );
    }

    let (log_path, mut log_file) = create_test_log("devcontainer_file_transfer");

    if !docker_or_podman_available() {
        writeln!(
            log_file,
            "SKIP: neither Docker nor Podman is available on this host"
        )
        .ok();
        return;
    }

    writeln!(
        log_file,
        "Docker/Podman detected, starting file transfer test"
    )
    .ok();

    let config = minimal_alpine_config();
    let workspace = std::env::temp_dir().join("ah-test-devcontainer-filetransfer");
    std::fs::create_dir_all(&workspace).ok();

    let mut manager = match DevcontainerManager::new(config, workspace) {
        Ok(m) => m,
        Err(e) => {
            writeln!(log_file, "SKIP: DevcontainerManager::new() failed: {e}").ok();
            return;
        }
    };

    let bin = detect_runtime_binary();
    let (container_name, _guard) = start_alpine_container(bin, &mut log_file, &log_path);
    set_container_id(&mut manager, &container_name);

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // --- COPY IN: host -> container ---
    writeln!(log_file, "Testing copy_in (host -> container)...").ok();

    // Create a temp file on the host with known content.
    let temp_dir = tempfile::tempdir().expect("failed to create temp dir");
    let host_file = temp_dir.path().join("test-input.txt");
    let test_content = "Hello from Agent Harbor devcontainer test!\n";
    std::fs::write(&host_file, test_content).expect("failed to write test file");

    // Copy the file into the container.
    let container_path = std::path::Path::new("/tmp/test-input.txt");
    match manager.copy_in(&host_file, container_path).await {
        Ok(()) => {
            writeln!(log_file, "copy_in succeeded").ok();
        }
        Err(e) => {
            writeln!(log_file, "FAIL: copy_in failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "copy_in failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // Verify the file contents inside the container via exec.
    match manager.exec(&["cat", "/tmp/test-input.txt"]).await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            writeln!(log_file, "cat output: {}", stdout.trim()).ok();
            assert_eq!(output.exit_code, 0, "cat should succeed");
            assert_eq!(
                stdout.trim(),
                test_content.trim(),
                "file contents should match"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: exec cat failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "exec cat failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // --- COPY OUT: container -> host ---
    writeln!(log_file, "Testing copy_out (container -> host)...").ok();

    // Create a file inside the container via exec.
    let container_out_content = "Response from inside the container";
    match manager
        .exec(&[
            "sh",
            "-c",
            &format!("echo '{}' > /tmp/test-output.txt", container_out_content),
        ])
        .await
    {
        Ok(output) => {
            assert_eq!(
                output.exit_code, 0,
                "writing file inside container should succeed"
            );
            writeln!(log_file, "File created inside container").ok();
        }
        Err(e) => {
            writeln!(log_file, "FAIL: exec write failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "exec write failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // Copy the file from the container to the host.
    let host_out_file = temp_dir.path().join("test-output.txt");
    let container_out_path = std::path::Path::new("/tmp/test-output.txt");
    match manager.copy_out(container_out_path, &host_out_file).await {
        Ok(()) => {
            writeln!(log_file, "copy_out succeeded").ok();
        }
        Err(e) => {
            writeln!(log_file, "FAIL: copy_out failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "copy_out failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // Verify the copied file contents on the host.
    let copied_content =
        std::fs::read_to_string(&host_out_file).expect("failed to read copied file");
    writeln!(log_file, "Copied content: {}", copied_content.trim()).ok();
    assert_eq!(
        copied_content.trim(),
        container_out_content,
        "copied file contents should match"
    );

    // Clear container_id to prevent Drop from double-removing.
    clear_container_id(&mut manager);

    writeln!(log_file, "File transfer test PASSED").ok();
}
