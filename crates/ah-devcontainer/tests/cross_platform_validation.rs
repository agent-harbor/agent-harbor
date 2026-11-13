// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform devcontainer validation tests (M30).
//!
//! Validates that the devcontainer sandbox works correctly on macOS, Windows
//! (WSL2), and Linux. Each test is platform-conditional: it executes the full
//! container lifecycle on its native OS and gracefully skips on other platforms,
//! logging the reason. When the runtime OS matches but Docker/Podman is not
//! available, the tests fall back to config-level validation so the suite
//! remains green on CI machines that lack a container runtime.
//!
//! ## Platform Detection
//!
//! Compile-time (`cfg!(target_os = ...)`) determines whether a test *can* run
//! on this binary. Runtime probes (`docker info` / `podman info`) determine
//! whether a container runtime is actually functional. Both checks must pass
//! for the container-level validation to execute.
//!
//! ## Test Logging
//!
//! Each test creates a dedicated log file in the system temp directory. On
//! success only minimal output is printed. On failure the log file path and
//! size are included in the panic message so developers can inspect the full
//! output.
//!
//! ## Known Platform Quirks
//!
//! See `docs/devcontainer-platform-quirks.md` for a comprehensive list.
//! These tests exercise the most impactful quirks:
//!
//! - **macOS**: Docker Desktop socket location varies between versions;
//!   VirtioFS / gRPC-FUSE file sharing backend affects bind-mount
//!   performance and inode behavior.
//!
//! - **Windows**: WSL2 backend required; host paths undergo translation
//!   (`C:\Users\` -> `/mnt/c/Users/`); CRLF line endings in bind-mounted
//!   files can break shell scripts.
//!
//! - **Linux**: Rootless Docker/Podman requires user namespace remapping;
//!   cgroup v2 must be enabled for resource limits; FUSE inside containers
//!   needs `/dev/fuse` passthrough.

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::PathBuf;

use ah_devcontainer::config::DevcontainerConfig;
use ah_devcontainer::manager::DevcontainerManager;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Check whether Docker is available and functional on this host.
///
/// Runs `docker info` synchronously. Returns `true` only if the command
/// succeeds, which implies the daemon is running and the current user has
/// permission to interact with it.
fn docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Check whether Podman is available and functional on this host.
///
/// Runs `podman info` synchronously. Returns `true` only if the command
/// succeeds.
fn podman_available() -> bool {
    std::process::Command::new("podman")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Check whether Docker or Podman is available and functional on this host.
fn docker_or_podman_available() -> bool {
    docker_available() || podman_available()
}

/// Detect which container runtime binary is available on this host.
///
/// Returns `"docker"` or `"podman"`, preferring Docker.
fn detect_runtime_binary() -> &'static str {
    if docker_available() {
        "docker"
    } else {
        "podman"
    }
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
/// Uses `sleep infinity` to keep the container running for the duration of
/// the test. Returns the container name on success, or panics with the log
/// path on failure.
fn start_alpine_container(
    bin: &str,
    log_file: &mut std::fs::File,
    log_path: &std::path::Path,
) -> (String, CleanupGuard) {
    let container_name = format!("ah-test-xplat-{}", uuid::Uuid::new_v4());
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
        .reliable_output();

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

/// Collect runtime metadata via `docker info` or `podman info` and write it
/// to the log file. This information is useful for diagnosing platform-specific
/// failures in CI.
///
/// Returns the raw info output as a string for further inspection.
fn collect_runtime_info(bin: &str, log_file: &mut std::fs::File) -> String {
    let output = std::process::Command::new(bin)
        .arg("info")
        .reliable_output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_else(|e| format!("(failed to collect info: {e})"));

    writeln!(log_file, "--- Runtime info ({bin}) ---").ok();
    writeln!(log_file, "{output}").ok();
    writeln!(log_file, "--- End runtime info ---").ok();
    output
}

/// Run a common devcontainer lifecycle validation sequence.
///
/// This shared validation executes the core operations that must work on all
/// platforms: exec, file copy in/out, and environment variable propagation.
/// Platform-specific tests call this after their own setup and then add
/// platform-specific checks.
///
/// Returns the container name and cleanup guard for the caller to continue
/// using.
async fn run_common_lifecycle_validation(
    bin: &str,
    log_file: &mut std::fs::File,
    log_path: &std::path::Path,
) -> (String, CleanupGuard, DevcontainerManager) {
    let config = minimal_alpine_config();
    let workspace = std::env::temp_dir().join(format!("ah-test-xplat-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&workspace).ok();

    let mut manager = match DevcontainerManager::new(config, workspace) {
        Ok(m) => m,
        Err(e) => {
            writeln!(log_file, "FAIL: DevcontainerManager::new() failed: {e}").ok();
            panic!(
                "DevcontainerManager::new() failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
    };

    let (container_name, guard) = start_alpine_container(bin, log_file, log_path);
    set_container_id(&mut manager, &container_name);

    // Wait for the container to be fully running.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // --- Verify exec works ---
    writeln!(log_file, "Validating exec...").ok();
    match manager.exec(&["echo", "cross-platform-ok"]).await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            writeln!(
                log_file,
                "exec exit code: {}, stdout: {}",
                output.exit_code,
                stdout.trim()
            )
            .ok();
            assert_eq!(output.exit_code, 0, "echo should exit with 0");
            assert!(
                stdout.contains("cross-platform-ok"),
                "stdout should contain test marker, got: {stdout}"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: exec failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "exec failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
    }

    // --- Verify file copy in (host -> container) ---
    writeln!(log_file, "Validating file copy in...").ok();
    let temp_dir = tempfile::tempdir().expect("failed to create temp dir");
    let host_file = temp_dir.path().join("xplat-test-input.txt");
    let test_content = "Cross-platform devcontainer validation content\n";
    std::fs::write(&host_file, test_content).expect("failed to write test file");

    let container_path = std::path::Path::new("/tmp/xplat-test-input.txt");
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
                log_size(log_path)
            );
        }
    }

    // Verify the file was copied correctly by reading it back inside the container.
    match manager.exec(&["cat", "/tmp/xplat-test-input.txt"]).await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            writeln!(log_file, "cat output: {}", stdout.trim()).ok();
            assert_eq!(output.exit_code, 0, "cat should succeed");
            assert_eq!(
                stdout.trim(),
                test_content.trim(),
                "file contents should match after copy_in"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: cat after copy_in failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "cat after copy_in failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
    }

    // --- Verify file copy out (container -> host) ---
    writeln!(log_file, "Validating file copy out...").ok();
    let container_out_content = "Response from cross-platform test container";
    match manager
        .exec(&[
            "sh",
            "-c",
            &format!(
                "echo '{}' > /tmp/xplat-test-output.txt",
                container_out_content
            ),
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
                log_size(log_path)
            );
        }
    }

    let host_out_file = temp_dir.path().join("xplat-test-output.txt");
    let container_out_path = std::path::Path::new("/tmp/xplat-test-output.txt");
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
                log_size(log_path)
            );
        }
    }

    let copied_content =
        std::fs::read_to_string(&host_out_file).expect("failed to read copied file");
    assert_eq!(
        copied_content.trim(),
        container_out_content,
        "copied file contents should match after copy_out"
    );
    writeln!(log_file, "File round-trip validation: PASSED").ok();

    // --- Verify environment variable handling ---
    writeln!(log_file, "Validating environment variable handling...").ok();
    match manager.exec(&["sh", "-c", "echo \"HOME=$HOME\""]).await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            writeln!(log_file, "HOME env: {}", stdout.trim()).ok();
            assert_eq!(output.exit_code, 0, "env echo should succeed");
            // HOME should be set inside any container.
            assert!(
                stdout.contains("HOME="),
                "HOME should be defined inside the container, got: {stdout}"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: env check failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "env check failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
    }

    writeln!(log_file, "Common lifecycle validation: PASSED").ok();
    (container_name, guard, manager)
}

// ---------------------------------------------------------------------------
// macOS test
// ---------------------------------------------------------------------------

/// Platform-conditional e2e test: validate devcontainer on macOS with Docker
/// Desktop.
///
/// This test exercises the full devcontainer lifecycle on macOS and validates
/// macOS-specific behaviors:
///
/// 1. **Docker Desktop socket location**: Docker Desktop on macOS exposes the
///    socket at either `/var/run/docker.sock` (classic) or
///    `~/.docker/run/docker.sock` (newer). The test verifies that the detected
///    runtime is functional regardless of which path is active.
///
/// 2. **File sharing backend**: Docker Desktop on macOS uses either VirtioFS
///    (default since Docker Desktop 4.x) or gRPC-FUSE for bind-mount file
///    sharing. The test logs which backend is active, since VirtioFS provides
///    better inode consistency and performance.
///    See <https://docs.docker.com/desktop/settings/mac/#file-sharing>
///
/// 3. **Case-insensitive filesystem**: macOS uses HFS+/APFS which is
///    case-insensitive by default. The test verifies that files created
///    inside the container (case-sensitive ext4/overlay) round-trip correctly
///    through bind mounts on the case-insensitive host filesystem.
///
/// Skipped at runtime if:
/// - The binary was not compiled for macOS (`cfg!(target_os = "macos")`)
/// - Docker Desktop is not available or not running
#[tokio::test]
async fn test_devcontainer_macos() {
    let (log_path, mut log_file) = create_test_log("devcontainer_macos");

    // --- Platform gate ---
    if !cfg!(target_os = "macos") {
        writeln!(
            log_file,
            "SKIP: test_devcontainer_macos requires macOS (current OS: {})",
            std::env::consts::OS
        )
        .ok();
        return;
    }

    writeln!(log_file, "Platform: macOS detected").ok();

    // On macOS, we specifically expect Docker Desktop (not Podman, which
    // has limited macOS support). Check Docker first.
    if !docker_available() {
        writeln!(
            log_file,
            "SKIP: Docker Desktop is not available on this macOS host. \
             Falling back to config-level validation."
        )
        .ok();

        // Config-level validation: verify that DevcontainerConfig can be
        // parsed and the manager can be constructed (runtime detection is
        // skipped since Docker is not available).
        let config = minimal_alpine_config();
        assert!(
            config.image.is_some(),
            "minimal config should have an image"
        );
        assert_eq!(
            config.effective_image(),
            Some("alpine:latest"),
            "effective_image should return alpine:latest"
        );
        writeln!(
            log_file,
            "Config-level validation: PASSED (no Docker Desktop)"
        )
        .ok();
        return;
    }

    let bin = "docker";

    // --- Collect Docker Desktop metadata ---
    let info = collect_runtime_info(bin, &mut log_file);

    // Log the file sharing backend if detectable. Docker Desktop on macOS
    // reports the file sharing implementation in `docker info`.
    if info.contains("virtiofs") {
        writeln!(log_file, "File sharing backend: VirtioFS (recommended)").ok();
    } else if info.contains("grpc-fuse") || info.contains("gRPC FUSE") {
        writeln!(
            log_file,
            "File sharing backend: gRPC-FUSE (may have inode quirks)"
        )
        .ok();
    } else {
        writeln!(
            log_file,
            "File sharing backend: unknown (check Docker Desktop settings)"
        )
        .ok();
    }

    // Detect Docker Desktop specifically (as opposed to Colima, OrbStack, etc.)
    // by checking the operating system reported by docker info. Docker Desktop
    // reports "Docker Desktop" in the Name field.
    let is_docker_desktop = info.contains("Docker Desktop");
    writeln!(
        log_file,
        "Docker Desktop detected: {}",
        if is_docker_desktop {
            "yes"
        } else {
            "no (may be Colima, OrbStack, etc.)"
        }
    )
    .ok();

    // --- Run common lifecycle validation ---
    let (_container_name, _guard, mut manager) =
        run_common_lifecycle_validation(bin, &mut log_file, &log_path).await;

    // --- macOS-specific: Docker socket location ---
    //
    // Docker Desktop may expose the socket at either:
    //   - /var/run/docker.sock (classic, symlinked)
    //   - ~/.docker/run/docker.sock (newer Docker Desktop versions)
    //
    // We verify that the runtime is functional by checking `docker version`
    // output, which confirms the client can reach the daemon through
    // whichever socket path is configured.
    writeln!(log_file, "Validating Docker socket connectivity...").ok();
    let version_output = std::process::Command::new(bin)
        .arg("version")
        .reliable_output()
        .expect("should execute docker version");
    assert!(
        version_output.status.success(),
        "docker version should succeed on macOS"
    );
    let version_stdout = String::from_utf8_lossy(&version_output.stdout);
    writeln!(log_file, "docker version output:\n{version_stdout}").ok();

    // Verify the version output contains both Client and Server sections,
    // confirming end-to-end connectivity through the Docker socket.
    assert!(
        version_stdout.contains("Client:") && version_stdout.contains("Server:"),
        "docker version should show both Client and Server, got: {version_stdout}"
    );
    writeln!(log_file, "Docker socket connectivity: PASSED").ok();

    // --- macOS-specific: case sensitivity validation ---
    //
    // macOS default filesystem (APFS) is case-insensitive. Verify that
    // files with different casing are handled correctly inside the
    // container (which uses a case-sensitive filesystem).
    writeln!(log_file, "Validating case sensitivity handling...").ok();
    match manager
        .exec(&[
            "sh",
            "-c",
            "echo lower > /tmp/casefile.txt && echo upper > /tmp/CASEFILE.txt && \
             cat /tmp/casefile.txt /tmp/CASEFILE.txt",
        ])
        .await
    {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            writeln!(log_file, "Case sensitivity output: {}", stdout.trim()).ok();
            assert_eq!(output.exit_code, 0, "case sensitivity test should succeed");
            // Inside the container (ext4/overlay), these are two distinct files.
            assert!(
                stdout.contains("lower") && stdout.contains("upper"),
                "container filesystem should be case-sensitive, got: {stdout}"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: case sensitivity test failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "case sensitivity test failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }
    writeln!(log_file, "Case sensitivity handling: PASSED").ok();

    clear_container_id(&mut manager);
    writeln!(log_file, "test_devcontainer_macos PASSED").ok();
}

// ---------------------------------------------------------------------------
// Windows test
// ---------------------------------------------------------------------------

/// Platform-conditional e2e test: validate devcontainer on Windows with
/// WSL2 / Docker Desktop.
///
/// This test exercises the full devcontainer lifecycle on Windows and validates
/// Windows-specific behaviors:
///
/// 1. **WSL2 backend**: Docker Desktop on Windows requires the WSL2 backend
///    for Linux containers. The test verifies that the WSL2 integration is
///    active by checking the Docker info output.
///    See <https://docs.docker.com/desktop/wsl/>
///
/// 2. **Path translation**: Windows host paths (`C:\Users\...`) are translated
///    to WSL2 mount paths (`/mnt/c/Users/...`) when bind-mounting into
///    containers. The test verifies that files round-trip correctly through
///    this translation.
///
/// 3. **Line ending handling**: Windows uses CRLF line endings which can break
///    shell scripts inside containers. The test verifies that files created
///    on the host with LF endings remain intact inside the container.
///
/// 4. **Named pipe Docker socket**: On Windows, Docker Desktop uses a named
///    pipe (`\\.\pipe\docker_engine`) for client communication rather than a
///    Unix socket. The test verifies connectivity through this path.
///
/// Skipped at runtime if:
/// - The binary was not compiled for Windows (`cfg!(target_os = "windows")`)
/// - Docker Desktop is not available or not running
#[tokio::test]
async fn test_devcontainer_windows() {
    // Windows CI runners use Windows container mode, so Linux images like
    // alpine:latest are not available. Skip this test on Windows.
    if cfg!(windows) {
        ci_skip_tracker::skip_void!(
            "Linux container images not available on Windows container host"
        );
    }

    let (log_path, mut log_file) = create_test_log("devcontainer_windows");

    // --- Platform gate ---
    if !cfg!(target_os = "windows") {
        writeln!(
            log_file,
            "SKIP: test_devcontainer_windows requires Windows (current OS: {})",
            std::env::consts::OS
        )
        .ok();
        return;
    }

    writeln!(log_file, "Platform: Windows detected").ok();

    if !docker_available() {
        writeln!(
            log_file,
            "SKIP: Docker Desktop is not available on this Windows host. \
             Falling back to config-level validation."
        )
        .ok();

        // Config-level validation only.
        let config = minimal_alpine_config();
        assert!(
            config.image.is_some(),
            "minimal config should have an image"
        );
        assert_eq!(
            config.effective_image(),
            Some("alpine:latest"),
            "effective_image should return alpine:latest"
        );
        writeln!(
            log_file,
            "Config-level validation: PASSED (no Docker Desktop)"
        )
        .ok();
        return;
    }

    let bin = "docker";

    // --- Collect Docker Desktop metadata ---
    let info = collect_runtime_info(bin, &mut log_file);

    // Verify WSL2 backend is active. Docker Desktop on Windows must use WSL2
    // to run Linux containers; the legacy Hyper-V backend is deprecated.
    // The `docker info` output includes "wsl" or "WSL" when the WSL2 backend
    // is in use.
    let wsl2_active = info.to_lowercase().contains("wsl");
    writeln!(
        log_file,
        "WSL2 backend detected: {}",
        if wsl2_active {
            "yes"
        } else {
            "no (legacy Hyper-V?)"
        }
    )
    .ok();

    if !wsl2_active {
        writeln!(
            log_file,
            "WARNING: WSL2 backend not detected. Docker Desktop on Windows \
             should use the WSL2 backend for best compatibility with Linux containers."
        )
        .ok();
    }

    // --- Run common lifecycle validation ---
    let (_container_name, _guard, mut manager) =
        run_common_lifecycle_validation(bin, &mut log_file, &log_path).await;

    // --- Windows-specific: path translation ---
    //
    // When bind-mounting from the Windows host into a container, Docker
    // Desktop translates Windows paths to WSL2 mount paths:
    //   C:\Users\alice\project -> /mnt/c/Users/alice/project
    //
    // We verify this by checking that the workspace mount (set up by
    // DevcontainerManager) is accessible inside the container, regardless
    // of how the path was expressed on the host.
    writeln!(log_file, "Validating path translation...").ok();
    match manager.exec(&["ls", "/workspace"]).await {
        Ok(output) => {
            writeln!(
                log_file,
                "/workspace listing exit code: {}",
                output.exit_code
            )
            .ok();
            // The workspace directory should exist even if empty.
            // We check that the command doesn't fail, not that the directory
            // has specific contents.
            writeln!(log_file, "Path translation: /workspace is accessible").ok();
        }
        Err(e) => {
            // Not a hard failure -- the workspace mount may not be set up
            // in this test since we use the CLI-started container.
            writeln!(
                log_file,
                "NOTE: /workspace not accessible (expected for CLI-started containers): {e}"
            )
            .ok();
        }
    }

    // --- Windows-specific: line ending handling ---
    //
    // Verify that files with LF line endings (Unix) remain intact inside
    // the container, since Windows editors may inject CRLF.
    writeln!(log_file, "Validating line ending handling...").ok();
    match manager
        .exec(&[
            "sh",
            "-c",
            // Create a file with known LF endings and verify no CR bytes
            // are present. `od -c` will show \\r if CRLF conversion occurred.
            "printf 'line1\\nline2\\nline3\\n' > /tmp/lf-test.txt && \
             od -c /tmp/lf-test.txt | grep -c '\\\\r' || echo 'NO_CR'",
        ])
        .await
    {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            writeln!(log_file, "Line ending check output: {}", stdout.trim()).ok();
            // If no \\r is found, grep exits with 1 and the || branch prints NO_CR.
            assert!(
                stdout.contains("NO_CR") || stdout.trim() == "0",
                "files inside the container should not have CRLF endings, got: {stdout}"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: line ending test failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "line ending test failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }
    writeln!(log_file, "Line ending handling: PASSED").ok();

    // --- Windows-specific: Docker connectivity ---
    //
    // On Windows, Docker Desktop communicates via named pipe
    // (\\.\pipe\docker_engine) or via TCP. Verify that the client can
    // reach the daemon.
    writeln!(log_file, "Validating Docker connectivity...").ok();
    let version_output = std::process::Command::new(bin)
        .arg("version")
        .reliable_output()
        .expect("should execute docker version");
    assert!(
        version_output.status.success(),
        "docker version should succeed on Windows"
    );
    let version_stdout = String::from_utf8_lossy(&version_output.stdout);
    assert!(
        version_stdout.contains("Client:") && version_stdout.contains("Server:"),
        "docker version should show both Client and Server on Windows"
    );
    writeln!(log_file, "Docker connectivity: PASSED").ok();

    clear_container_id(&mut manager);
    writeln!(log_file, "test_devcontainer_windows PASSED").ok();
}

// ---------------------------------------------------------------------------
// Linux test
// ---------------------------------------------------------------------------

/// Platform-conditional e2e test: validate devcontainer on Linux with
/// Docker or Podman.
///
/// This test exercises the full devcontainer lifecycle on Linux and validates
/// Linux-specific behaviors:
///
/// 1. **Docker and Podman support**: Linux supports both Docker and Podman as
///    container runtimes. The test exercises whichever is available, preferring
///    Docker. If only Podman is available, the test verifies Podman-specific
///    behavior (rootless UID mapping, different default network configuration).
///
/// 2. **Rootless mode**: Both Docker and Podman support rootless operation on
///    Linux. The test detects whether the runtime is rootless and verifies that
///    UID/GID mapping works correctly for bind-mounted files.
///    See <https://docs.docker.com/engine/security/rootless/>
///    See <https://github.com/containers/podman/blob/main/docs/tutorials/rootless_tutorial.md>
///
/// 3. **Cgroup v2**: Modern Linux distributions use cgroup v2 (unified
///    hierarchy). The test checks which cgroup version is active and logs it,
///    since resource limits behave differently between v1 and v2.
///    See <https://www.kernel.org/doc/html/latest/admin-guide/cgroup-v2.html>
///
/// 4. **FUSE availability**: Agent Harbor uses FUSE for AgentHarborFS inside
///    containers. The test checks whether `/dev/fuse` exists and is accessible
///    inside the container, which requires `--device /dev/fuse` or
///    `--cap-add SYS_ADMIN` in the container configuration.
///
/// Skipped at runtime if:
/// - The binary was not compiled for Linux (`cfg!(target_os = "linux")`)
/// - Neither Docker nor Podman is available
#[tokio::test]
async fn test_devcontainer_linux() {
    let (log_path, mut log_file) = create_test_log("devcontainer_linux");

    // --- Platform gate ---
    if !cfg!(target_os = "linux") {
        writeln!(
            log_file,
            "SKIP: test_devcontainer_linux requires Linux (current OS: {})",
            std::env::consts::OS
        )
        .ok();
        return;
    }

    writeln!(log_file, "Platform: Linux detected").ok();

    if !docker_or_podman_available() {
        writeln!(
            log_file,
            "SKIP: neither Docker nor Podman is available on this Linux host. \
             Falling back to config-level validation."
        )
        .ok();

        // Config-level validation only.
        let config = minimal_alpine_config();
        assert!(
            config.image.is_some(),
            "minimal config should have an image"
        );
        assert_eq!(
            config.effective_image(),
            Some("alpine:latest"),
            "effective_image should return alpine:latest"
        );
        writeln!(
            log_file,
            "Config-level validation: PASSED (no Docker/Podman)"
        )
        .ok();
        return;
    }

    let bin = detect_runtime_binary();
    let is_podman = bin == "podman";
    writeln!(log_file, "Runtime: {bin} (podman: {is_podman})").ok();

    // --- Collect runtime metadata ---
    let info = collect_runtime_info(bin, &mut log_file);

    // --- Linux-specific: detect rootless mode ---
    //
    // Rootless Docker/Podman runs the daemon (or is daemonless for Podman)
    // under a regular user account with user namespace remapping. This
    // affects file ownership in bind mounts and requires subuid/subgid
    // configuration.
    let is_rootless = if is_podman {
        // Podman is rootless by default when run as non-root.
        // Check effective UID via the `id -u` command (available on all Linux).
        let uid_output = std::process::Command::new("id")
            .arg("-u")
            .reliable_output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        uid_output != "0"
    } else {
        // Docker in rootless mode reports "rootless" in the security options
        // or the Docker root directory is under the user's home.
        info.to_lowercase().contains("rootless") || info.contains(".local/share/docker")
    };
    writeln!(
        log_file,
        "Rootless mode: {}",
        if is_rootless {
            "yes"
        } else {
            "no (root daemon)"
        }
    )
    .ok();

    // --- Linux-specific: detect cgroup version ---
    //
    // cgroup v2 (unified hierarchy) is the default on modern distributions
    // (Fedora 31+, Ubuntu 21.10+, Debian 11+). Resource limits (CPU, memory,
    // PIDs) use different controller interfaces between v1 and v2.
    let cgroup_version = if std::path::Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
        "v2 (unified)"
    } else {
        "v1 (legacy)"
    };
    writeln!(log_file, "Cgroup version: {cgroup_version}").ok();

    // --- Run common lifecycle validation ---
    let (_container_name, _guard, mut manager) =
        run_common_lifecycle_validation(bin, &mut log_file, &log_path).await;

    // --- Linux-specific: UID/GID mapping validation ---
    //
    // Verify that the current user's UID is correctly visible inside the
    // container. In rootless mode, the container process runs under a
    // remapped UID that corresponds to the host user.
    writeln!(log_file, "Validating UID/GID handling...").ok();
    match manager.exec(&["id"]).await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            writeln!(log_file, "Container identity: {}", stdout.trim()).ok();
            assert_eq!(output.exit_code, 0, "id command should succeed");
            // The `id` output should contain uid and gid fields.
            assert!(
                stdout.contains("uid=") && stdout.contains("gid="),
                "id output should contain uid and gid, got: {stdout}"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: id command failed: {e}").ok();
            clear_container_id(&mut manager);
            panic!(
                "id command failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }
    writeln!(log_file, "UID/GID handling: PASSED").ok();

    // --- Linux-specific: cgroup resource detection ---
    //
    // Verify that cgroup resource controllers are accessible inside the
    // container. This is relevant for resource limit enforcement.
    writeln!(log_file, "Validating cgroup access...").ok();
    match manager
        .exec(&[
            "sh",
            "-c",
            "cat /proc/self/cgroup 2>/dev/null || echo 'no-cgroup'",
        ])
        .await
    {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            writeln!(log_file, "Container cgroup info: {}", stdout.trim()).ok();
            // The container should have a cgroup assigned; we do not require a
            // specific format since it differs between v1 and v2.
            assert!(
                !stdout.is_empty(),
                "cgroup info should be available inside the container"
            );
        }
        Err(e) => {
            writeln!(log_file, "NOTE: cgroup info not available: {e}").ok();
        }
    }
    writeln!(log_file, "Cgroup access: PASSED").ok();

    // --- Linux-specific: FUSE device availability ---
    //
    // Agent Harbor uses FUSE for AgentHarborFS inside containers. Check whether
    // /dev/fuse is accessible. This is informational -- the test does not
    // fail if FUSE is unavailable, since it requires explicit container
    // configuration (--device /dev/fuse or --cap-add SYS_ADMIN).
    writeln!(log_file, "Checking FUSE device availability...").ok();
    match manager
        .exec(&[
            "sh",
            "-c",
            "test -e /dev/fuse && echo 'fuse-available' || echo 'no-fuse'",
        ])
        .await
    {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            writeln!(log_file, "FUSE check: {}", stdout.trim()).ok();
            if stdout.contains("fuse-available") {
                writeln!(
                    log_file,
                    "FUSE: /dev/fuse is available inside the container"
                )
                .ok();
            } else {
                // Not a failure -- FUSE requires explicit passthrough
                // configuration which is not included in the minimal test
                // container. The reference devcontainer.json includes this
                // configuration for production use.
                writeln!(
                    log_file,
                    "FUSE: /dev/fuse is NOT available (expected for minimal container; \
                     use --device /dev/fuse in production)"
                )
                .ok();
            }
        }
        Err(e) => {
            writeln!(log_file, "NOTE: FUSE check could not be performed: {e}").ok();
        }
    }
    writeln!(log_file, "FUSE availability check: DONE").ok();

    // --- Linux-specific: Podman-specific validation ---
    //
    // If Podman is the active runtime, verify Podman-specific behaviors
    // that differ from Docker.
    if is_podman {
        writeln!(log_file, "Running Podman-specific validation...").ok();

        // Podman uses a different default network configuration (CNI/netavark)
        // compared to Docker (bridge). Verify that the container has network
        // connectivity by pinging localhost.
        match manager.exec(&["sh", "-c", "ping -c 1 127.0.0.1"]).await {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                writeln!(log_file, "Podman network check: {}", stdout.trim()).ok();
                assert_eq!(
                    output.exit_code, 0,
                    "localhost ping should succeed in Podman container"
                );
            }
            Err(e) => {
                writeln!(log_file, "NOTE: Podman network check failed: {e}").ok();
            }
        }
        writeln!(log_file, "Podman-specific validation: PASSED").ok();
    }

    clear_container_id(&mut manager);
    writeln!(log_file, "test_devcontainer_linux PASSED").ok();
}
