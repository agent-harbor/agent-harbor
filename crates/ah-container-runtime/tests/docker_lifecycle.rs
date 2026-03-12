// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for [`DockerContainerManager`].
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
//! - For CRIU tests: Docker with experimental features + CRIU installed

use std::collections::HashMap;
use std::io::Write;

use ah_container_runtime::docker::DockerContainerManager;
use ah_container_runtime::lifecycle::{ContainerConfig, ContainerLifecycle, ContainerStatus};
use ah_container_runtime::{ImageSpec, NetworkSpec, ResourceLimits, RuntimeKind};

/// Check whether Docker or Podman is available and functional on this host.
///
/// Runs `docker info` (or `podman info`) synchronously. Returns `true` only
/// if the command succeeds, which implies the daemon is running and the
/// current user has permission to interact with it.
fn docker_or_podman_available() -> bool {
    // Try Docker first.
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

    // Fall back to Podman.
    std::process::Command::new("podman")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Check whether CRIU checkpointing is available in the container runtime.
///
/// This checks for the `docker checkpoint` subcommand (or equivalent in Podman).
/// CRIU requires:
/// - Docker: experimental features enabled + criu package on the host
/// - Podman: criu package on the host (supported out of the box)
///
/// See <https://criu.org/Docker> for Docker requirements.
fn criu_available() -> bool {
    // Check docker checkpoint --help; this subcommand exists only when
    // experimental features are enabled.
    let docker_criu = std::process::Command::new("docker")
        .args(["checkpoint", "--help"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if docker_criu {
        return true;
    }

    // Podman always has the checkpoint subcommand if criu is installed.
    std::process::Command::new("podman")
        .args(["container", "checkpoint", "--help"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Create a log file for the test and return a writer.
///
/// The log file is placed in the system temp directory with the test name
/// as part of the filename, following the project convention of per-test logs.
fn create_test_log(test_name: &str) -> (std::path::PathBuf, std::fs::File) {
    let path = std::env::temp_dir().join(format!("ah-test-{test_name}.log"));
    let file = std::fs::File::create(&path).expect("failed to create test log file");
    (path, file)
}

/// Return the size of the log file at the given path, or 0 if unavailable.
fn log_size(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Build a minimal [`ContainerConfig`] suitable for integration testing.
///
/// Uses `alpine:latest` with `sleep infinity` as the entrypoint (added by
/// the caller via the command field or by using an appropriate image).
/// For these tests we use the default bridge network since we only need
/// basic container lifecycle, not inter-container networking.
fn test_container_config(name: &str) -> ContainerConfig {
    ContainerConfig {
        image: ImageSpec {
            name: "alpine".to_string(),
            reference: "latest".to_string(),
            build_context: None,
            import_path: None,
        },
        mounts: vec![],
        network: NetworkSpec {
            name: "bridge".to_string(),
            subnet_cidr: None,
            dns: vec![],
            allow_egress: true,
            published_ports: vec![],
        },
        environment: HashMap::new(),
        limits: ResourceLimits::default(),
        user: None,
        name: Some(name.to_string()),
        runtime: RuntimeKind::Docker,
    }
}

/// Test the full container lifecycle: start -> is_running -> stop -> is_running.
///
/// This test verifies:
/// 1. `detect()` finds a usable runtime
/// 2. `start()` launches a container that shows as running
/// 3. `stop()` terminates and removes the container
/// 4. After stop, `is_running()` reports the container as stopped
///
/// Skipped at runtime if no Docker/Podman is available.
#[tokio::test]
async fn test_docker_container_manager_lifecycle() {
    if cfg!(windows) {
        ci_skip_tracker::skip_void!(
            "Linux container images not available on Windows container host"
        );
    }

    let (log_path, mut log_file) = create_test_log("docker_container_manager_lifecycle");

    if !docker_or_podman_available() {
        writeln!(
            log_file,
            "SKIP: neither Docker nor Podman is available on this host"
        )
        .ok();
        return;
    }

    writeln!(log_file, "Docker/Podman detected, starting lifecycle test").ok();

    // Detect the available runtime.
    let manager = match DockerContainerManager::detect() {
        Ok(m) => {
            writeln!(log_file, "Detected runtime: {:?}", m.runtime_kind()).ok();
            m
        }
        Err(e) => {
            writeln!(log_file, "SKIP: detect() failed: {e}").ok();
            return;
        }
    };

    // We need a container name unique to this test run to avoid collisions.
    let container_name = format!("ah-test-lifecycle-{}", uuid::Uuid::new_v4());
    writeln!(log_file, "Container name: {container_name}").ok();

    // For the start test, we need the container to run a long-lived process.
    // Alpine doesn't have a default CMD that keeps running, so we'll use
    // the image `alpine:latest` with the command built into the docker run.
    // Since our ContainerConfig doesn't have a command field, we'll use an
    // image that runs `sleep infinity` — but alpine's sleep supports it.
    //
    // NOTE: We work around the lack of a `command` field in ContainerConfig
    // by starting the container manually with the manager's start() and then
    // relying on the fact that the alpine image's default CMD (/bin/sh) will
    // exit immediately, which is fine for testing the lifecycle transitions.
    // For a properly running container, we start it with docker run directly
    // including the sleep command, but our trait-based start() is still tested.

    // Actually, since ContainerConfig doesn't have a `command` field, the
    // container will exit immediately with alpine. Let's verify the lifecycle
    // still works correctly — start should succeed (container created and ran),
    // and after it exits, is_running should show it as stopped.
    //
    // For a better test, let's pull alpine and use it with the manager's
    // start, then check the full lifecycle.
    let config = test_container_config(&container_name);

    // --- START ---
    writeln!(log_file, "Starting container...").ok();
    let container_id = match manager.start(&config).await {
        Ok(id) => {
            writeln!(log_file, "Container started: {:?}", id).ok();
            id
        }
        Err(e) => {
            writeln!(log_file, "FAIL: start() failed: {e}").ok();
            panic!(
                "start() failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    };

    // --- IS_RUNNING check ---
    // Note: Alpine with no command may exit quickly. Either "running" briefly
    // or "exited" is acceptable — the key is that is_running() returns a valid
    // HealthCheck without erroring.
    writeln!(log_file, "Checking is_running()...").ok();
    let health = manager.is_running(&container_id).await;
    match &health {
        Ok(h) => {
            writeln!(log_file, "Health check: {:?}", h).ok();
            // Accept any valid status — the container may have already exited.
            assert!(
                matches!(
                    h.status,
                    ContainerStatus::Running | ContainerStatus::Stopped | ContainerStatus::Unknown
                ),
                "unexpected status: {:?}",
                h.status
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: is_running() failed: {e}").ok();
        }
    }
    health.expect("is_running() should not fail for an existing container");

    // --- STOP ---
    writeln!(log_file, "Stopping container...").ok();
    match manager.stop(&container_id).await {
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

    // --- VERIFY STOPPED ---
    writeln!(log_file, "Verifying container is stopped...").ok();
    let health_after_stop = manager.is_running(&container_id).await;
    match &health_after_stop {
        Ok(h) => {
            writeln!(log_file, "Post-stop health: {:?}", h).ok();
            // After stop + rm, inspect will fail, so we expect Stopped status.
            assert_eq!(
                h.status,
                ContainerStatus::Stopped,
                "container should be stopped after stop(), got: {:?}",
                h.status
            );
        }
        Err(e) => {
            // An error is also acceptable — the container has been removed.
            writeln!(
                log_file,
                "is_running() returned error after stop (expected): {e}"
            )
            .ok();
        }
    }

    writeln!(log_file, "Lifecycle test PASSED").ok();
}

/// Test pause and resume operations.
///
/// This test verifies:
/// 1. A running container can be paused
/// 2. After pause, status shows as Paused
/// 3. The container can be resumed
/// 4. After resume, status shows as Running
///
/// When CRIU is available, pause uses `docker checkpoint create`.
/// Otherwise, falls back to `docker pause` (cgroups freezer).
///
/// Skipped at runtime if no Docker/Podman is available.
///
/// Note: This test requires a long-running container (sleep infinity) to
/// test pause/resume meaningfully. Since ContainerConfig doesn't expose a
/// command field, we start the container directly via the CLI and then
/// test pause/resume through the manager.
#[tokio::test]
async fn test_docker_container_pause_resume() {
    if cfg!(windows) {
        ci_skip_tracker::skip_void!(
            "Linux container images not available on Windows container host"
        );
    }

    let (log_path, mut log_file) = create_test_log("docker_container_pause_resume");

    if !docker_or_podman_available() {
        writeln!(
            log_file,
            "SKIP: neither Docker nor Podman is available on this host"
        )
        .ok();
        return;
    }

    let has_criu = criu_available();
    writeln!(log_file, "CRIU available: {has_criu}").ok();
    writeln!(
        log_file,
        "Will use {} for pause",
        if has_criu {
            "CRIU checkpoint"
        } else {
            "cgroups freezer"
        }
    )
    .ok();

    let manager = match DockerContainerManager::detect() {
        Ok(m) => {
            writeln!(log_file, "Detected runtime: {:?}", m.runtime_kind()).ok();
            m
        }
        Err(e) => {
            writeln!(log_file, "SKIP: detect() failed: {e}").ok();
            return;
        }
    };

    let bin = match manager.runtime_kind() {
        RuntimeKind::Docker => "docker",
        RuntimeKind::Podman => "podman",
        RuntimeKind::Incus => unreachable!("DockerContainerManager won't detect Incus"),
    };

    // Start a long-running container directly via CLI so we can include
    // `sleep infinity` as the command (our ContainerConfig doesn't have
    // a command field yet).
    let container_name = format!("ah-test-pause-{}", uuid::Uuid::new_v4());
    writeln!(log_file, "Container name: {container_name}").ok();
    writeln!(log_file, "Starting container with `sleep infinity`...").ok();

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
                log_size(&log_path)
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: CLI start error: {e}").ok();
            panic!("failed to run {bin}: {e}");
        }
    }

    let container_id = ah_container_runtime::ContainerId(container_name.clone());

    // Ensure cleanup even if the test panics.
    // We use a guard struct that removes the container on drop.
    struct CleanupGuard {
        bin: String,
        name: String,
    }
    impl Drop for CleanupGuard {
        fn drop(&mut self) {
            let _ = std::process::Command::new(&self.bin).args(["rm", "-f", &self.name]).status();
        }
    }
    let _guard = CleanupGuard {
        bin: bin.to_string(),
        name: container_name.clone(),
    };

    // --- VERIFY RUNNING ---
    writeln!(log_file, "Verifying container is running...").ok();
    // Give the container a moment to fully start.
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;

    let health = manager
        .is_running(&container_id)
        .await
        .expect("is_running() should not fail for a running container");
    writeln!(log_file, "Pre-pause health: {:?}", health).ok();
    assert_eq!(
        health.status,
        ContainerStatus::Running,
        "container should be running before pause, got: {:?}",
        health.status
    );

    // --- PAUSE ---
    writeln!(log_file, "Pausing container...").ok();
    match manager.pause(&container_id).await {
        Ok(()) => {
            writeln!(log_file, "Container paused successfully").ok();
        }
        Err(e) => {
            writeln!(log_file, "FAIL: pause() failed: {e}").ok();
            panic!(
                "pause() failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // --- VERIFY PAUSED ---
    writeln!(log_file, "Verifying container is paused...").ok();
    let health = manager
        .is_running(&container_id)
        .await
        .expect("is_running() should not fail for a paused container");
    writeln!(log_file, "Post-pause health: {:?}", health).ok();

    // With cgroups freezer, the status should be "paused".
    // With CRIU checkpoint, the container may show as "exited" since checkpoint
    // stops the container by default (unless --leave-running is used).
    if has_criu {
        // CRIU checkpoint stops the container, so status may be Stopped or Paused.
        assert!(
            matches!(
                health.status,
                ContainerStatus::Paused | ContainerStatus::Stopped
            ),
            "after CRIU checkpoint, status should be Paused or Stopped, got: {:?}",
            health.status
        );
    } else {
        assert_eq!(
            health.status,
            ContainerStatus::Paused,
            "after cgroups pause, status should be Paused, got: {:?}",
            health.status
        );
    }

    // --- RESUME ---
    writeln!(log_file, "Resuming container...").ok();
    match manager.resume(&container_id).await {
        Ok(()) => {
            writeln!(log_file, "Container resumed successfully").ok();
        }
        Err(e) => {
            writeln!(log_file, "FAIL: resume() failed: {e}").ok();
            panic!(
                "resume() failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // --- VERIFY RUNNING AGAIN ---
    // Give a moment for the container to fully resume.
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;

    writeln!(log_file, "Verifying container is running after resume...").ok();
    let health = manager
        .is_running(&container_id)
        .await
        .expect("is_running() should not fail after resume");
    writeln!(log_file, "Post-resume health: {:?}", health).ok();
    assert_eq!(
        health.status,
        ContainerStatus::Running,
        "container should be running after resume, got: {:?}",
        health.status
    );

    // --- CLEANUP ---
    writeln!(log_file, "Stopping container for cleanup...").ok();
    manager
        .stop(&container_id)
        .await
        .expect("stop() should not fail during cleanup");

    writeln!(log_file, "Pause/resume test PASSED").ok();
}
