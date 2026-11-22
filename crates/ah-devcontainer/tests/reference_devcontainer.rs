// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the reference devcontainer configuration.
//!
//! These tests validate the reference `devcontainer.json` located at
//! `infra/devcontainer/reference/devcontainer.json`. They ensure:
//!
//! - The configuration can be parsed and a container can be started from it
//! - The image is an Agent Harbor devcontainer base image, the entrypoint stays
//!   PID 1 and no capability or device is requested
//! - Port forwarding, environment variables, and mounts are properly set up
//!
//! ## Test Categories
//!
//! - **`test_reference_devcontainer_opens`**: Platform-conditional integration
//!   test that actually builds and starts a container from the reference config.
//!   Requires Docker or Podman.
//!
//! - **`test_ah_available_in_container`**: Config-validation test that parses the
//!   reference devcontainer.json and verifies it starts from an Agent Harbor
//!   base image with no lifecycle command, `overrideCommand: false` and no
//!   added capability. Does not require Docker.
//!
//! - **`test_ah_health_in_container`**: Config-validation test that verifies the
//!   REST access point port (9080) is forwarded, environment variables are set,
//!   and volume mounts are configured. Does not require Docker.
//!
//! ## Test Logging
//!
//! Each test creates a dedicated log file in the system temp directory. On
//! success only minimal output is printed. On failure the log file path and
//! size are included in the panic message.

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::PathBuf;

use ah_devcontainer::config::{DevcontainerConfig, MountEntry};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Resolve the path to the reference devcontainer.json relative to this crate.
///
/// The crate lives at `crates/ah-devcontainer/`, so the workspace root is
/// two directories up, and the reference config is at
/// `infra/devcontainer/reference/devcontainer.json`.
fn reference_devcontainer_path() -> PathBuf {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    crate_dir
        .join("..")
        .join("..")
        .join("infra")
        .join("devcontainer")
        .join("reference")
        .join("devcontainer.json")
}

/// Parse the reference devcontainer.json and return the configuration.
///
/// Panics with a clear error if the file cannot be found or parsed.
fn load_reference_config() -> DevcontainerConfig {
    let path = reference_devcontainer_path();
    DevcontainerConfig::from_file(&path).unwrap_or_else(|e| {
        panic!(
            "failed to parse reference devcontainer.json at {}: {e}",
            path.display()
        )
    })
}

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
fn create_test_log(test_name: &str) -> (PathBuf, std::fs::File) {
    let path = std::env::temp_dir().join(format!("ah-test-{test_name}.log"));
    let file = std::fs::File::create(&path).expect("failed to create test log file");
    (path, file)
}

/// Return the size of the log file at the given path, or 0 if unavailable.
fn log_size(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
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

/// The REST access point port that must be forwarded from the container.
const REST_ACCESS_POINT_PORT: u16 = 9080;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Integration test: verify the reference devcontainer.json can be parsed and
/// a container can be started from it.
///
/// This test:
/// 1. Parses the reference devcontainer.json
/// 2. Starts a container from the parsed image (with `sleep infinity` instead
///    of the real postCreateCommand, since the install script requires network
///    access to real package repositories)
/// 3. Verifies the container is running
/// 4. Cleans up the container
///
/// Skipped at runtime if no Docker/Podman is available.
#[tokio::test]
async fn test_reference_devcontainer_opens() {
    if cfg!(windows) {
        ci_skip_tracker::skip_void!(
            "Linux container images not available on Windows container host"
        );
    }

    let (log_path, mut log_file) = create_test_log("reference_devcontainer_opens");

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
        "Docker/Podman detected, testing reference devcontainer opens"
    )
    .ok();

    // Parse the reference devcontainer.json to validate its syntax.
    let config = load_reference_config();
    writeln!(log_file, "Parsed reference devcontainer.json successfully").ok();
    writeln!(log_file, "Image: {:?}", config.image).ok();
    writeln!(log_file, "Name: {:?}", config.name).ok();

    // Extract the image from the config.
    let image = config.effective_image().expect("reference config should specify an image");
    writeln!(log_file, "Effective image: {image}").ok();

    // Start a container from the reference image with `sleep infinity` as
    // its command; the image's entrypoint starts the branch provider first.
    let bin = detect_runtime_binary();
    let container_name = format!("ah-test-ref-devcontainer-{}", uuid::Uuid::new_v4());
    writeln!(log_file, "Container name: {container_name}").ok();
    writeln!(log_file, "Runtime: {bin}").ok();

    // Pre-pull the base image in its own step so the timed `run` below is just a
    // local container start. On a cold host the reference image (an Agent
    // Harbor devcontainer base) is a large pull; folding it
    // into `docker run` makes the whole test's wall-clock dominated by network
    // throughput, which under load can blow the nextest slow-timeout. Pulling
    // first keeps the failure modes distinct (network vs. container start) and
    // lets a warm image cache make reruns fast. A pull failure is non-fatal
    // here: `run` will surface a clear error if the image is truly unavailable.
    writeln!(log_file, "Pre-pulling image: {image}").ok();
    let pull_output = std::process::Command::new(bin).args(["pull", image]).reliable_output();
    match &pull_output {
        Ok(o) if o.status.success() => {
            writeln!(log_file, "Image pull succeeded").ok();
        }
        Ok(o) => {
            writeln!(
                log_file,
                "Image pull returned non-zero (continuing, run will retry): {}",
                String::from_utf8_lossy(&o.stderr)
            )
            .ok();
        }
        Err(e) => {
            writeln!(log_file, "Image pull failed to execute (continuing): {e}").ok();
        }
    }

    // The Agent Harbor base image is published by the image pipeline; on a
    // host that can neither pull it nor has it built locally there is
    // nothing to open, which is an environment gap, not a defect here.
    let image_present = std::process::Command::new(bin)
        .args(["image", "inspect", image])
        .reliable_output()
        .is_ok_and(|o| o.status.success());
    if !image_present {
        writeln!(
            log_file,
            "SKIP: {image} is neither pullable nor present locally"
        )
        .ok();
        ci_skip_tracker::skip_void!(
            "the reference's Agent Harbor base image is neither pullable nor built locally"
        );
    }

    let start_output = std::process::Command::new(bin)
        .args([
            "run",
            "-d",
            "--name",
            &container_name,
            image,
            "sleep",
            "infinity",
        ])
        .reliable_output();

    // Ensure cleanup happens regardless of test outcome.
    let _guard = CleanupGuard {
        bin: bin.to_string(),
        name: container_name.clone(),
    };

    match &start_output {
        Ok(o) if o.status.success() => {
            writeln!(log_file, "Container started successfully").ok();
        }
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr);
            writeln!(log_file, "FAIL: container start failed: {stderr}").ok();
            panic!(
                "failed to start container from reference image '{image}': {stderr}. \
                 Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: runtime error: {e}").ok();
            panic!(
                "failed to execute {bin}: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // Wait briefly for the container to fully initialize.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // Verify the container is running by inspecting its state.
    let inspect_output = std::process::Command::new(bin)
        .args(["inspect", "--format", "{{.State.Running}}", &container_name])
        .reliable_output();

    match inspect_output {
        Ok(o) if o.status.success() => {
            let state = String::from_utf8_lossy(&o.stdout);
            writeln!(log_file, "Container running state: {}", state.trim()).ok();
            assert_eq!(
                state.trim(),
                "true",
                "container should be running after start"
            );
        }
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr);
            writeln!(log_file, "FAIL: inspect failed: {stderr}").ok();
            panic!(
                "failed to inspect container: {stderr}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: inspect runtime error: {e}").ok();
            panic!(
                "failed to execute {bin} inspect: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // Verify we can execute a simple command inside the container.
    let exec_output = std::process::Command::new(bin)
        .args(["exec", &container_name, "echo", "devcontainer-ok"])
        .reliable_output();

    match exec_output {
        Ok(o) if o.status.success() => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            writeln!(log_file, "Exec output: {}", stdout.trim()).ok();
            assert!(
                stdout.contains("devcontainer-ok"),
                "exec should return expected output, got: {stdout}"
            );
        }
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr);
            writeln!(log_file, "FAIL: exec failed: {stderr}").ok();
            panic!(
                "exec failed inside container: {stderr}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: exec runtime error: {e}").ok();
            panic!(
                "failed to execute {bin} exec: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    writeln!(log_file, "test_reference_devcontainer_opens PASSED").ok();
}

/// Config-validation test: verify the reference devcontainer.json starts from
/// an Agent Harbor devcontainer base image, which provides `ah`
/// (`specs/Nix-Devcontainer/Devcontainer-Design.md` § Requirements on a
/// devcontainer definition, items 4, 7 and 8).
///
/// Validates:
/// - The image is an Agent Harbor devcontainer base; no lifecycle command
/// - `overrideCommand: false`; no runArgs, capability or device
/// - The config has a human-readable name
/// - The `containerEnv` section is present
///
/// This test does NOT require Docker/Podman -- it validates the configuration
/// structure only.
#[test]
fn test_ah_available_in_container() {
    let (log_path, mut log_file) = create_test_log("ah_available_in_container");

    let config = load_reference_config();
    writeln!(log_file, "Parsed reference devcontainer.json successfully").ok();

    // Verify the config has a human-readable name.
    assert!(
        config.name.is_some(),
        "reference devcontainer should have a name field"
    );
    writeln!(log_file, "Name: {:?}", config.name).ok();

    // Verify a base image is specified.
    let image = config.image.as_deref();
    assert!(
        image.is_some(),
        "reference devcontainer should specify a base image"
    );
    writeln!(log_file, "Image: {:?}", image).ok();

    // Verify the effective image is resolvable (no build section overriding it).
    assert!(
        config.effective_image().is_some(),
        "effective_image() should return the image (no build section expected)"
    );

    // The image is an Agent Harbor devcontainer base, which provides `ah`,
    // the accounts and the entrypoint (Devcontainer-Design.md § Requirements
    // on a devcontainer definition): nothing is installed by a lifecycle
    // command, which Agent Harbor would not run (item 4).
    let image = image.unwrap_or_default();
    assert!(
        image.contains("agent-harbor") && image.contains("devcontainer-base"),
        "the reference must start from an Agent Harbor devcontainer base image, got {image}"
    );
    assert!(
        config.post_create_command.is_none() && config.post_start_command.is_none(),
        "an agent session must not need a lifecycle command"
    );

    // Items 4 and 7: the image's entrypoint stays PID 1, and no capability,
    // device or relaxed confinement is requested. These keys are not part of
    // `DevcontainerConfig`, so the raw text is checked.
    let text = std::fs::read_to_string(reference_devcontainer_path()).unwrap();
    assert!(
        text.contains("\"overrideCommand\": false"),
        "the reference must keep the image's entrypoint as PID 1"
    );
    for forbidden in [
        "\"runArgs\"",
        "\"capAdd\"",
        "\"privileged\"",
        "\"securityOpt\"",
        "/dev/fuse",
    ] {
        assert!(
            !text.contains(forbidden),
            "the reference must not request {forbidden} (item 7)"
        );
    }
    assert_eq!(config.remote_user.as_deref(), Some("agent"));

    // Verify containerEnv is populated (at minimum AH_LOG_LEVEL should be set).
    assert!(
        !config.container_env.is_empty(),
        "reference devcontainer should have containerEnv entries"
    );
    assert!(
        config.container_env.contains_key("AH_LOG_LEVEL"),
        "containerEnv should include AH_LOG_LEVEL, found keys: {:?}",
        config.container_env.keys().collect::<Vec<_>>()
    );
    writeln!(log_file, "containerEnv: {:?}", config.container_env).ok();

    writeln!(log_file, "test_ah_available_in_container PASSED").ok();
    let _ = log_size(&log_path); // Suppress unused-variable warning.
}

/// Config-validation test: verify the reference devcontainer.json is configured
/// to support `ah health --self-check`.
///
/// For the health check to work inside a devcontainer, the following must hold:
/// - Port 9080 (REST access point) is forwarded from the container
/// - Environment variables are configured (AH_LOG_LEVEL at minimum)
/// - Volume mounts include the config directory and cache directory
/// - A remote user is set (for correct file ownership)
///
/// This test does NOT require Docker/Podman -- it validates the configuration
/// structure only.
#[test]
fn test_ah_health_in_container() {
    let (log_path, mut log_file) = create_test_log("ah_health_in_container");

    let config = load_reference_config();
    writeln!(log_file, "Parsed reference devcontainer.json successfully").ok();

    // --- Port forwarding ---
    // The REST access point port must be forwarded so the host orchestrator
    // can communicate with agents inside the container, and so
    // `ah health --self-check` can verify the access point is reachable.
    assert!(
        config.forward_ports.contains(&REST_ACCESS_POINT_PORT),
        "forwardPorts should include the REST access point port {REST_ACCESS_POINT_PORT}, \
         found: {:?}",
        config.forward_ports
    );
    writeln!(
        log_file,
        "forwardPorts: {:?} (includes {REST_ACCESS_POINT_PORT})",
        config.forward_ports
    )
    .ok();

    // --- Environment variables ---
    // At minimum, AH_LOG_LEVEL should be set. This is required for the agent
    // to produce meaningful diagnostic output during health checks.
    assert!(
        config.container_env.contains_key("AH_LOG_LEVEL"),
        "containerEnv should include AH_LOG_LEVEL"
    );
    writeln!(
        log_file,
        "AH_LOG_LEVEL: {:?}",
        config.container_env.get("AH_LOG_LEVEL")
    )
    .ok();

    // --- Volume mounts ---
    // Verify that the config directory and cache directory are mounted.
    // The config mount propagates credentials; the cache mount persists snapshots.
    assert!(
        !config.mounts.is_empty(),
        "reference devcontainer should define volume mounts"
    );
    writeln!(log_file, "Mount count: {}", config.mounts.len()).ok();

    // Check for the config directory mount (bind mount from host).
    let has_config_mount =
        config.mounts.iter().any(|m| mount_contains_path(m, ".config/agent-harbor"));
    assert!(
        has_config_mount,
        "mounts should include a bind mount for ~/.config/agent-harbor"
    );
    writeln!(log_file, "Config directory mount: present").ok();

    // Check for the cache directory mount (named volume or bind).
    let has_cache_mount = config.mounts.iter().any(|m| {
        mount_contains_path(m, ".cache/agent-harbor") || mount_contains_path(m, "ah-cache")
    });
    assert!(
        has_cache_mount,
        "mounts should include a mount for the AH cache directory"
    );
    writeln!(log_file, "Cache directory mount: present").ok();

    // --- Remote user ---
    // A remote user should be set for correct file ownership in the
    // mounted directories.
    assert!(
        config.remote_user.is_some(),
        "reference devcontainer should specify a remoteUser"
    );
    writeln!(log_file, "remoteUser: {:?}", config.remote_user).ok();

    writeln!(log_file, "test_ah_health_in_container PASSED").ok();
    let _ = log_size(&log_path); // Suppress unused-variable warning.
}

/// Check whether a mount entry's source or target contains a given path substring.
///
/// Handles both `MountEntry::String` (Docker mount syntax) and
/// `MountEntry::Object` (structured mount) variants.
fn mount_contains_path(mount: &MountEntry, path_fragment: &str) -> bool {
    match mount {
        MountEntry::String(s) => s.contains(path_fragment),
        MountEntry::Object { source, target, .. } => {
            source.contains(path_fragment) || target.contains(path_fragment)
        }
    }
}
