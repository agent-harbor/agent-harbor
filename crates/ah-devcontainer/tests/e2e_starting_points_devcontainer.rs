// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end test for the devcontainer starting point workflow.
//!
//! This test exercises the complete lifecycle of using a starting point inside
//! a devcontainer:
//!
//! 1. Create a git repository on the host with test files (simulating a
//!    starting point snapshot).
//! 2. Prepare a workspace from that repo (clone to a separate directory).
//! 3. Mount the workspace into a container via a bind volume.
//! 4. Execute a simulated task inside the container (write a marker file).
//! 5. Verify the marker file is visible on the host (workspace modified
//!    through the container mount).
//! 6. Verify the original starting point (source repo) is NOT modified
//!    (isolation between starting point and workspace).
//! 7. Stop and remove the container.
//! 8. Verify no leftover containers remain.
//!
//! ## Platform Requirement
//!
//! This test requires Docker or Podman. It is automatically skipped at runtime
//! when no container runtime is available.
//!
//! ## Test Logging
//!
//! A dedicated log file is created in the system temp directory. On success
//! only minimal output is printed. On failure the log file path and size are
//! included in the panic message.

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::{Path, PathBuf};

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
fn log_size(path: &Path) -> u64 {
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

/// Start a long-running alpine container via CLI with a bind-mount volume.
///
/// Uses `sleep infinity` to keep the container running for the duration of
/// the test. The `volume_mount` parameter, if provided, should be in
/// `host_path:container_path` format (e.g. `/tmp/workspace:/workspace`).
///
/// Returns the container name on success, or panics with the log path on
/// failure.
fn start_alpine_container_with_volume(
    bin: &str,
    volume_mount: Option<&str>,
    log_file: &mut std::fs::File,
    log_path: &Path,
) -> (String, CleanupGuard) {
    let container_name = format!("ah-test-e2e-sp-dc-{}", uuid::Uuid::new_v4());
    writeln!(log_file, "Container name: {container_name}").ok();

    let mut args = vec![
        "run".to_string(),
        "-d".to_string(),
        "--name".to_string(),
        container_name.clone(),
    ];

    if let Some(mount) = volume_mount {
        args.push("-v".to_string());
        args.push(mount.to_string());
    }

    args.push("alpine:latest".to_string());
    args.push("sleep".to_string());
    args.push("infinity".to_string());

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let start_output = std::process::Command::new(bin).args(&arg_refs).reliable_output();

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
fn set_container_id(manager: &mut DevcontainerManager, name: &str) {
    manager.set_container_id_for_testing(ah_container_runtime::ContainerId(name.to_string()));
}

/// Clear the container ID to prevent the Drop handler from trying to clean up.
fn clear_container_id(manager: &mut DevcontainerManager) {
    manager.clear_container_id_for_testing();
}

/// Run a git command in the given directory, panicking on failure.
fn run_git(dir: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .reliable_output()
        .expect("git command failed to execute");
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Create a temporary git repo with test files. Returns the temp dir and
/// the HEAD commit hash.
///
/// The repo contains:
/// - `README.md` — a simple readme
/// - `src/main.rs` — a placeholder source file
/// - `config.toml` — a configuration file
fn create_test_repo(base_dir: &Path) -> (PathBuf, String) {
    let repo_dir = base_dir.join("starting-point-repo");
    std::fs::create_dir_all(&repo_dir).expect("create repo dir");

    run_git(&repo_dir, &["init"]);
    run_git(&repo_dir, &["config", "user.email", "test@test.com"]);
    run_git(&repo_dir, &["config", "user.name", "Test"]);
    // Disable GPG signing to avoid failures in CI and developer environments
    // where a signing key may be configured globally but requires TTY interaction.
    run_git(&repo_dir, &["config", "commit.gpgSign", "false"]);

    // Create tracked files.
    std::fs::write(repo_dir.join("README.md"), "# Devcontainer E2E Test\n")
        .expect("write README.md");
    std::fs::create_dir_all(repo_dir.join("src")).expect("create src dir");
    std::fs::write(
        repo_dir.join("src/main.rs"),
        "fn main() { println!(\"hello\"); }\n",
    )
    .expect("write main.rs");
    std::fs::write(
        repo_dir.join("config.toml"),
        "[project]\nname = \"e2e-test\"\n",
    )
    .expect("write config.toml");

    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "initial commit"]);

    // Get the commit hash.
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&repo_dir)
        .reliable_output()
        .expect("git rev-parse");
    let commit = String::from_utf8(output.stdout).expect("valid utf8").trim().to_string();

    (repo_dir, commit)
}

/// Clone a git repo to simulate preparing a workspace from a starting point.
///
/// Returns the path to the cloned workspace directory.
fn prepare_workspace_from_repo(repo_dir: &Path, workspace_dir: &Path) {
    let output = std::process::Command::new("git")
        .args([
            "clone",
            &repo_dir.to_string_lossy(),
            &workspace_dir.to_string_lossy(),
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .reliable_output()
        .expect("git clone failed to execute");
    assert!(
        output.status.success(),
        "git clone failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Check whether a container exists (running or stopped) with the given name.
///
/// Uses `docker inspect` / `podman inspect` to determine if the container
/// is present in any state.
fn container_exists(bin: &str, name: &str) -> bool {
    std::process::Command::new(bin)
        .args(["inspect", name])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Complete devcontainer starting point workflow.
///
/// This test verifies the end-to-end lifecycle of running a task inside a
/// devcontainer using a starting point:
///
/// 1. **Setup**: Create a git repo on the host simulating a starting point
///    snapshot. Clone it into a workspace directory (simulating
///    `prepare_workspace`).
/// 2. **Container launch**: Start an alpine container with the workspace
///    bind-mounted at `/workspace`.
/// 3. **Starting point creation inside container**: Verify the mounted files
///    are visible and correct inside the container.
/// 4. **Task execution**: Run a simulated agent task inside the container
///    that creates output files, simulating real agent work.
/// 5. **Workspace verification**: Confirm the task output is visible on the
///    host through the bind mount.
/// 6. **Isolation verification**: Confirm the original starting point repo
///    is NOT modified by the container task (the workspace is an isolated
///    clone).
/// 7. **Container cleanup**: Stop and remove the container.
/// 8. **Cleanup verification**: Confirm no leftover container exists.
///
/// **Platform**: Requires Docker or Podman. Skipped if unavailable.
#[tokio::test]
async fn e2e_starting_points_devcontainer_workflow() {
    // Earlier revisions guarded this with `skip_in_ci_async!("Docker bind
    // mounts not reliable in CI runners")`, but Docker bind mounts work
    // reliably on standard GitHub Actions / GitLab CI Linux runners. The
    // body still has a runtime-availability check (`docker_or_podman_
    // available()` below) that early-returns when no container runtime is
    // present, which is the genuine portability gate. M14 follow-up.

    let (log_path, mut log_file) = create_test_log("e2e_starting_points_devcontainer_workflow");

    // --- Gate: skip if no container runtime available ---

    if !docker_or_podman_available() {
        writeln!(
            log_file,
            "SKIP: Docker/Podman not available — skipping devcontainer workflow test"
        )
        .ok();
        eprintln!("SKIP: e2e_starting_points_devcontainer_workflow — no Docker/Podman available");
        return;
    }

    let bin = detect_runtime_binary();
    writeln!(log_file, "Using container runtime: {bin}").ok();

    // --- Step 1: Create a git repo (starting point) and prepare workspace ---

    writeln!(
        log_file,
        "Step 1: Creating starting point repo and workspace"
    )
    .ok();

    let test_base = tempfile::TempDir::new().expect("create temp dir for test");
    let (repo_dir, commit) = create_test_repo(test_base.path());
    writeln!(
        log_file,
        "  Starting point repo at: {} (commit: {commit})",
        repo_dir.display()
    )
    .ok();

    // Clone the repo into a workspace directory, simulating what
    // `HostFsStartingPointProvider::prepare_workspace` would do.
    let workspace_dir = test_base.path().join("agent-workspace");
    prepare_workspace_from_repo(&repo_dir, &workspace_dir);
    writeln!(
        log_file,
        "  Workspace prepared at: {}",
        workspace_dir.display()
    )
    .ok();

    // Verify the workspace has the expected files before mounting.
    assert!(
        workspace_dir.join("README.md").exists(),
        "workspace should have README.md before container launch"
    );
    assert!(
        workspace_dir.join("src/main.rs").exists(),
        "workspace should have src/main.rs before container launch"
    );
    assert!(
        workspace_dir.join("config.toml").exists(),
        "workspace should have config.toml before container launch"
    );
    writeln!(log_file, "  Workspace files verified on host").ok();

    // --- Step 2: Start container with workspace mounted ---

    writeln!(
        log_file,
        "Step 2: Starting container with workspace volume mount"
    )
    .ok();

    let volume_spec = format!("{}:/workspace", workspace_dir.display());
    let (container_name, _cleanup_guard) =
        start_alpine_container_with_volume(bin, Some(&volume_spec), &mut log_file, &log_path);

    // Create a DevcontainerManager to interact with the container using
    // the higher-level exec API.
    let dc_config = minimal_alpine_config();
    let manager_workspace = std::env::temp_dir().join("ah-test-e2e-sp-dc-mgr");
    std::fs::create_dir_all(&manager_workspace).ok();

    let mut manager = DevcontainerManager::new(dc_config, manager_workspace)
        .expect("should create DevcontainerManager");
    set_container_id(&mut manager, &container_name);

    // Allow the container to fully initialize.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    writeln!(log_file, "  Container running: {container_name}").ok();

    // --- Step 3: Verify starting point files are visible inside container ---

    writeln!(
        log_file,
        "Step 3: Verifying starting point files inside container"
    )
    .ok();

    // Check that the mounted workspace is accessible and contains the
    // expected files from the starting point snapshot.
    let ls_output = manager
        .exec(&["ls", "/workspace"])
        .await
        .expect("should list workspace in container");
    assert_eq!(
        ls_output.exit_code, 0,
        "listing /workspace should succeed inside container"
    );
    let listing = String::from_utf8_lossy(&ls_output.stdout);
    writeln!(log_file, "  /workspace contents: {}", listing.trim()).ok();

    assert!(
        listing.contains("README.md"),
        "container workspace should contain README.md, got: {listing}"
    );
    assert!(
        listing.contains("src"),
        "container workspace should contain src directory, got: {listing}"
    );
    assert!(
        listing.contains("config.toml"),
        "container workspace should contain config.toml, got: {listing}"
    );

    // Verify the content of a file to ensure the mount is correct, not just
    // the listing. This catches issues where a stale or empty mount might
    // show file names but have wrong content.
    let cat_output = manager
        .exec(&["cat", "/workspace/README.md"])
        .await
        .expect("should read README.md in container");
    assert_eq!(cat_output.exit_code, 0, "cat README.md should succeed");
    let readme_content = String::from_utf8_lossy(&cat_output.stdout);
    assert!(
        readme_content.contains("Devcontainer E2E Test"),
        "README.md content should match the starting point, got: {readme_content}"
    );
    writeln!(log_file, "  README.md content verified inside container").ok();

    // Verify the nested file as well.
    let cat_src = manager
        .exec(&["cat", "/workspace/src/main.rs"])
        .await
        .expect("should read src/main.rs in container");
    assert_eq!(cat_src.exit_code, 0, "cat src/main.rs should succeed");
    let src_content = String::from_utf8_lossy(&cat_src.stdout);
    assert!(
        src_content.contains("fn main()"),
        "src/main.rs content should contain 'fn main()', got: {src_content}"
    );
    writeln!(log_file, "  src/main.rs content verified inside container").ok();

    // --- Step 4: Execute simulated task inside container ---

    writeln!(
        log_file,
        "Step 4: Running simulated agent task in container"
    )
    .ok();

    // Simulate an agent task that:
    // (a) Creates an output file in the workspace
    // (b) Modifies an existing file in the workspace
    // (c) Creates a nested directory with output
    //
    // This mimics what a real AI agent would do when executing a coding task
    // inside a devcontainer launched from a starting point.

    let task_cmd = "\
        echo 'task-completed-successfully' > /workspace/task-output.txt && \
        echo '# Modified by Agent' > /workspace/README.md && \
        mkdir -p /workspace/output && \
        echo '{\"status\":\"done\",\"agent\":\"test-agent\"}' > /workspace/output/result.json";

    let task_output = manager
        .exec(&["sh", "-c", task_cmd])
        .await
        .expect("should execute task inside container");

    if task_output.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&task_output.stderr);
        writeln!(log_file, "FAIL: task execution failed: {stderr}").ok();
        clear_container_id(&mut manager);
        panic!(
            "simulated task failed with exit code {}: {stderr}. Log: {} ({} bytes)",
            task_output.exit_code,
            log_path.display(),
            log_size(&log_path)
        );
    }
    writeln!(log_file, "  Task executed successfully inside container").ok();

    // --- Step 5: Verify task output visible on host ---

    writeln!(
        log_file,
        "Step 5: Verifying task output is visible on the host"
    )
    .ok();

    // The bind mount means files written inside the container should be
    // visible on the host filesystem at the workspace directory.
    assert!(
        workspace_dir.join("task-output.txt").exists(),
        "task-output.txt should exist on host after container task execution"
    );
    let task_result = std::fs::read_to_string(workspace_dir.join("task-output.txt"))
        .expect("read task-output.txt on host");
    assert_eq!(
        task_result.trim(),
        "task-completed-successfully",
        "task output content should match what was written inside the container"
    );
    writeln!(log_file, "  task-output.txt verified on host").ok();

    // Verify the modified file is updated on the host.
    let modified_readme = std::fs::read_to_string(workspace_dir.join("README.md"))
        .expect("read modified README.md on host");
    assert!(
        modified_readme.contains("Modified by Agent"),
        "README.md on host should reflect agent modifications, got: {modified_readme}"
    );
    writeln!(log_file, "  Modified README.md verified on host").ok();

    // Verify nested output directory and file.
    assert!(
        workspace_dir.join("output/result.json").exists(),
        "output/result.json should exist on host"
    );
    let result_json = std::fs::read_to_string(workspace_dir.join("output/result.json"))
        .expect("read result.json on host");
    assert!(
        result_json.contains("\"status\":\"done\""),
        "result.json should contain the task result, got: {result_json}"
    );
    writeln!(log_file, "  output/result.json verified on host").ok();

    // --- Step 6: Verify starting point isolation ---

    writeln!(
        log_file,
        "Step 6: Verifying starting point repo is NOT modified"
    )
    .ok();

    // The original starting point repo should be completely unaffected by
    // the agent's work inside the container workspace. This is the key
    // isolation guarantee: the workspace is a clone, and the bind mount
    // only exposes the clone, not the original repo.

    assert!(
        !repo_dir.join("task-output.txt").exists(),
        "task-output.txt should NOT exist in the starting point repo (isolation violated)"
    );
    assert!(
        !repo_dir.join("output").exists(),
        "output/ directory should NOT exist in the starting point repo (isolation violated)"
    );

    let original_readme = std::fs::read_to_string(repo_dir.join("README.md"))
        .expect("read README.md from starting point repo");
    assert_eq!(
        original_readme, "# Devcontainer E2E Test\n",
        "starting point README.md should be unchanged, got: {original_readme}"
    );

    let original_main = std::fs::read_to_string(repo_dir.join("src/main.rs"))
        .expect("read src/main.rs from starting point repo");
    assert!(
        original_main.contains("fn main()"),
        "starting point src/main.rs should be unchanged, got: {original_main}"
    );

    let original_config = std::fs::read_to_string(repo_dir.join("config.toml"))
        .expect("read config.toml from starting point repo");
    assert!(
        original_config.contains("name = \"e2e-test\""),
        "starting point config.toml should be unchanged, got: {original_config}"
    );

    writeln!(log_file, "  Starting point isolation verified").ok();

    // --- Step 7: Container cleanup ---

    writeln!(log_file, "Step 7: Stopping and removing container").ok();

    // Clear the manager's container ID so its Drop handler does not
    // interfere with our explicit cleanup verification below.
    clear_container_id(&mut manager);

    // Explicitly stop and remove the container via CLI.
    let stop_output = std::process::Command::new(bin)
        .args(["rm", "-f", &container_name])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .reliable_output()
        .expect("should run docker rm -f");
    assert!(
        stop_output.status.success(),
        "docker rm -f should succeed: {}",
        String::from_utf8_lossy(&stop_output.stderr)
    );
    writeln!(log_file, "  Container removed via `{bin} rm -f`").ok();

    // Disarm the cleanup guard since we've already removed the container.
    // The CleanupGuard will attempt rm -f again on drop, which is harmless
    // (it ignores errors for non-existent containers), but we verify cleanup
    // explicitly in step 8 below.

    // --- Step 8: Verify cleanup ---

    writeln!(log_file, "Step 8: Verifying container cleanup").ok();

    // The container should no longer exist after explicit removal.
    assert!(
        !container_exists(bin, &container_name),
        "container {container_name} should not exist after cleanup"
    );
    writeln!(log_file, "  No leftover container found — cleanup verified").ok();

    writeln!(log_file, "e2e_starting_points_devcontainer_workflow PASSED").ok();
}
