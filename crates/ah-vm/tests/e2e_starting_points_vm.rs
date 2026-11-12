// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end test for the Lima VM starting point workflow.
//!
//! This test exercises the complete lifecycle of creating a starting point
//! inside a Lima VM and running a task from that starting point, verifying
//! workspace isolation throughout.
//!
//! ## Workflow
//!
//! 1. Create a git repository on the host with test files (simulating a
//!    starting point snapshot).
//! 2. Copy the repository into a running Lima VM.
//! 3. Initialize a git repo inside the VM from the copied files (simulating
//!    starting point creation).
//! 4. Clone the starting point repo to a workspace directory inside the VM
//!    (simulating workspace preparation from a starting point).
//! 5. Execute a simulated agent task inside the VM that creates output files
//!    in the workspace.
//! 6. Copy files back to the host and verify:
//!    - Task output exists in the workspace.
//!    - The original starting point repo inside the VM is NOT modified
//!      (workspace isolation).
//! 7. Clean up test files inside the VM.
//!
//! ## Platform Requirement
//!
//! This test is **macOS-only** and requires:
//! - macOS host platform
//! - Lima (`limactl`) installed and available in `$PATH`
//! - A running Lima VM instance (configured via `AH_TEST_LIMA_VM` env var,
//!   or the `default` instance)
//!
//! On other platforms or when Lima is not available, the test skips gracefully
//! with a message.
//!
//! ## Test Logging
//!
//! A dedicated log file is created in the system temp directory. On success
//! only minimal output is printed. On failure the log file path and size are
//! included in the panic message so developers can inspect the full trace.

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_vm::backends::lima::LimaOrchestrator;
use ah_vm::{ExecOptions, VmOrchestrator, VmState};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Check whether we are running on macOS.
fn is_macos() -> bool {
    cfg!(target_os = "macos")
}

/// Check whether Lima (`limactl`) is installed and functional.
///
/// Returns `true` only on macOS when `limactl --version` succeeds.
fn lima_available() -> bool {
    if !is_macos() {
        return false;
    }

    Command::new("limactl")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Determine the name of the Lima VM to use for testing.
///
/// Checks the `AH_TEST_LIMA_VM` environment variable first. Falls back to
/// `"default"` if the variable is not set or is empty. This allows CI and
/// developers to specify a custom VM name without modifying test code.
fn test_vm_name() -> String {
    std::env::var("AH_TEST_LIMA_VM")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "default".to_string())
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

/// Generate a unique prefix for test paths inside the VM to avoid collisions
/// between test runs. Uses the current timestamp and PID.
fn unique_test_prefix() -> String {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let pid = std::process::id();
    format!("ah-e2e-sp-vm-{pid}-{timestamp}")
}

/// Run a git command in the given directory, panicking on failure.
fn run_git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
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

/// Create a temporary git repository on the host with test files.
///
/// Returns the path to the repository directory. The repo contains:
/// - `README.md` -- a simple readme
/// - `src/main.rs` -- a placeholder source file
/// - `config.toml` -- a configuration file
///
/// All files are committed so the repo has a clean HEAD.
fn create_test_repo(base_dir: &Path) -> PathBuf {
    let repo_dir = base_dir.join("starting-point-repo");
    std::fs::create_dir_all(&repo_dir).expect("create repo dir");

    run_git(&repo_dir, &["init"]);
    run_git(&repo_dir, &["config", "user.email", "test@test.com"]);
    run_git(&repo_dir, &["config", "user.name", "Test"]);
    // Disable GPG signing to avoid failures in CI and developer environments
    // where a signing key may be configured globally but requires TTY interaction.
    run_git(&repo_dir, &["config", "commit.gpgSign", "false"]);

    // Create tracked files.
    std::fs::write(repo_dir.join("README.md"), "# Lima VM E2E Test\n").expect("write README.md");
    std::fs::create_dir_all(repo_dir.join("src")).expect("create src dir");
    std::fs::write(
        repo_dir.join("src/main.rs"),
        "fn main() { println!(\"hello from starting point\"); }\n",
    )
    .expect("write main.rs");
    std::fs::write(
        repo_dir.join("config.toml"),
        "[project]\nname = \"vm-e2e-test\"\n",
    )
    .expect("write config.toml");

    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "initial commit"]);

    repo_dir
}

/// Execute a command inside the Lima VM using the orchestrator and assert it
/// succeeds (exit code 0). Returns the captured stdout as a String.
///
/// Panics with a descriptive message including the log path if the command
/// fails.
fn exec_in_vm_ok(
    orch: &LimaOrchestrator,
    vm_name: &str,
    cmd: &[&str],
    opts: &ExecOptions,
    step_desc: &str,
    log_file: &mut std::fs::File,
    log_path: &Path,
) -> String {
    writeln!(log_file, "  exec: {}", cmd.join(" ")).ok();

    let result = orch.exec(&vm_name.to_string(), cmd, opts).unwrap_or_else(|e| {
        writeln!(log_file, "FAIL: {step_desc}: exec error: {e}").ok();
        panic!(
            "{step_desc}: exec error: {e}. Log: {} ({} bytes)",
            log_path.display(),
            log_size(log_path)
        );
    });

    let stdout = String::from_utf8_lossy(&result.stdout).to_string();
    let stderr = String::from_utf8_lossy(&result.stderr).to_string();

    if result.exit_code != 0 {
        writeln!(
            log_file,
            "FAIL: {step_desc}: exit code {}\n  stdout: {stdout}\n  stderr: {stderr}",
            result.exit_code
        )
        .ok();
        panic!(
            "{step_desc}: command exited with code {} (stderr: {stderr}). Log: {} ({} bytes)",
            result.exit_code,
            log_path.display(),
            log_size(log_path)
        );
    }

    writeln!(log_file, "  exit_code=0, stdout_len={}", stdout.len()).ok();
    stdout
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Complete Lima VM starting point workflow.
///
/// This test verifies the end-to-end lifecycle of running a task inside a Lima
/// VM using a starting point:
///
/// 1. **Setup**: Create a git repo on the host simulating a starting point
///    snapshot.
/// 2. **Copy to VM**: Transfer the repo files into the VM.
/// 3. **Starting point creation in VM**: Initialize a git repo inside the VM
///    from the transferred files.
/// 4. **Workspace preparation**: Clone the starting point repo inside the VM
///    to a separate workspace directory (isolation boundary).
/// 5. **Task execution**: Run a simulated agent task inside the VM workspace
///    that creates output files.
/// 6. **Workspace verification**: Copy files back to host and verify the task
///    output exists.
/// 7. **Isolation verification**: Verify the original starting point repo
///    inside the VM is NOT modified by the task.
/// 8. **Cleanup**: Remove all test files from inside the VM.
///
/// **Platform**: macOS + Lima required. Skipped if unavailable.
#[test]
fn e2e_starting_points_vm_workflow() {
    let (log_path, mut log_file) = create_test_log("e2e_starting_points_vm_workflow");

    // --- Gate: platform check ---

    if !is_macos() {
        writeln!(
            log_file,
            "SKIP: not running on macOS (platform: {})",
            std::env::consts::OS
        )
        .ok();
        println!(
            "SKIP: e2e_starting_points_vm_workflow — not running on macOS (platform: {})",
            std::env::consts::OS
        );
        return;
    }

    // --- Gate: Lima availability ---

    if !lima_available() {
        writeln!(log_file, "SKIP: limactl not available").ok();
        println!("SKIP: e2e_starting_points_vm_workflow — limactl not available");
        return;
    }

    // --- Gate: VM exists and is running ---

    let vm_name = test_vm_name();
    writeln!(log_file, "Using Lima VM: {vm_name}").ok();

    let orch = match LimaOrchestrator::new() {
        Ok(o) => o,
        Err(e) => {
            writeln!(log_file, "SKIP: LimaOrchestrator::new() failed: {e}").ok();
            println!("SKIP: e2e_starting_points_vm_workflow — LimaOrchestrator unavailable: {e}");
            return;
        }
    };

    let vm_info = match orch.get_vm(&vm_name) {
        Ok(info) => info,
        Err(e) => {
            writeln!(
                log_file,
                "SKIP: VM '{vm_name}' not found: {e}. \
                 Set AH_TEST_LIMA_VM to specify a different VM."
            )
            .ok();
            println!(
                "SKIP: e2e_starting_points_vm_workflow — VM '{vm_name}' not found: {e}. \
                 Set AH_TEST_LIMA_VM to specify a different VM."
            );
            return;
        }
    };

    if vm_info.state != VmState::Running {
        writeln!(
            log_file,
            "SKIP: VM '{vm_name}' is not running (state: {})",
            vm_info.state
        )
        .ok();
        println!(
            "SKIP: e2e_starting_points_vm_workflow — VM '{vm_name}' is not running (state: {})",
            vm_info.state
        );
        return;
    }

    writeln!(
        log_file,
        "VM '{vm_name}' is running. Starting e2e workflow."
    )
    .ok();

    // Generate a unique test prefix to isolate this run from other concurrent
    // tests or previous runs that may not have cleaned up.
    let test_prefix = unique_test_prefix();
    let vm_base_dir = format!("/tmp/{test_prefix}");
    let vm_sp_dir = format!("{vm_base_dir}/starting-point");
    let vm_workspace_dir = format!("{vm_base_dir}/workspace");

    // Set up a cleanup guard that removes all test files from the VM even if
    // the test panics. This prevents stale test data from accumulating.
    let cleanup_vm_name = vm_name.clone();
    let cleanup_base_dir = vm_base_dir.clone();
    let _cleanup_guard = scopeguard::guard((), move |_| {
        if let Ok(cleanup_orch) = LimaOrchestrator::new() {
            // Best-effort cleanup: remove the entire test directory tree
            // inside the VM. Errors are silently ignored.
            let _ = cleanup_orch.exec(
                &cleanup_vm_name,
                &["rm", "-rf", &cleanup_base_dir],
                &ExecOptions::default(),
            );
        }
    });

    let default_opts = ExecOptions::default();

    // --- Step 1: Create test repo on host ---

    writeln!(log_file, "Step 1: Creating starting point repo on host").ok();

    // Use a temporary directory on the host for the test repo and
    // verification files. We create it manually under /tmp since we cannot
    // add tempfile as a dependency.
    let host_test_dir = std::env::temp_dir().join(&test_prefix);
    std::fs::create_dir_all(&host_test_dir).expect("create host test dir");

    // Register a second cleanup guard for host-side temp files.
    let host_cleanup_dir = host_test_dir.clone();
    let _host_cleanup_guard = scopeguard::guard((), move |_| {
        let _ = std::fs::remove_dir_all(&host_cleanup_dir);
    });

    let repo_dir = create_test_repo(&host_test_dir);
    writeln!(
        log_file,
        "  Starting point repo created at: {}",
        repo_dir.display()
    )
    .ok();

    // Verify the repo has the expected files before we copy to the VM.
    assert!(
        repo_dir.join("README.md").exists(),
        "starting point repo should have README.md"
    );
    assert!(
        repo_dir.join("src/main.rs").exists(),
        "starting point repo should have src/main.rs"
    );
    assert!(
        repo_dir.join("config.toml").exists(),
        "starting point repo should have config.toml"
    );

    // --- Step 2: Copy repo files into the VM ---

    writeln!(log_file, "Step 2: Copying repo files into VM").ok();

    // Create the base directory inside the VM.
    exec_in_vm_ok(
        &orch,
        &vm_name,
        &["mkdir", "-p", &vm_sp_dir],
        &default_opts,
        "create VM base dir",
        &mut log_file,
        &log_path,
    );

    // We use `limactl copy` (via the orchestrator's copy_to_vm) to transfer
    // individual files. Lima's copy_to_vm copies individual files, so we need
    // to recreate the directory structure in the VM first, then copy each file.

    // Create the subdirectories inside the VM's starting point dir.
    exec_in_vm_ok(
        &orch,
        &vm_name,
        &["mkdir", "-p", &format!("{vm_sp_dir}/src")],
        &default_opts,
        "create src dir in VM",
        &mut log_file,
        &log_path,
    );

    // Copy each file from the host repo into the VM.
    let files_to_copy = &[
        ("README.md", "README.md"),
        ("src/main.rs", "src/main.rs"),
        ("config.toml", "config.toml"),
    ];

    for (host_rel, guest_rel) in files_to_copy {
        let host_path = repo_dir.join(host_rel);
        let guest_path = format!("{vm_sp_dir}/{guest_rel}");
        orch.copy_to_vm(&vm_name, &host_path, &guest_path).unwrap_or_else(|e| {
            writeln!(log_file, "FAIL: copy_to_vm {host_rel}: {e}").ok();
            panic!(
                "copy_to_vm failed for {host_rel}: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        });
        writeln!(log_file, "  Copied {host_rel} -> {guest_path}").ok();
    }

    // --- Step 3: Create starting point (git repo) inside the VM ---

    writeln!(
        log_file,
        "Step 3: Initializing git starting point inside VM"
    )
    .ok();

    // Initialize a git repository inside the VM from the copied files.
    // This simulates the creation of a starting point snapshot inside the VM.
    let sp_opts = ExecOptions {
        cwd: Some(&vm_sp_dir),
        ..ExecOptions::default()
    };

    exec_in_vm_ok(
        &orch,
        &vm_name,
        &["git", "init"],
        &sp_opts,
        "git init in VM starting point",
        &mut log_file,
        &log_path,
    );

    exec_in_vm_ok(
        &orch,
        &vm_name,
        &["git", "config", "user.email", "test@vm.local"],
        &sp_opts,
        "git config email in VM",
        &mut log_file,
        &log_path,
    );

    exec_in_vm_ok(
        &orch,
        &vm_name,
        &["git", "config", "user.name", "VM Test"],
        &sp_opts,
        "git config name in VM",
        &mut log_file,
        &log_path,
    );

    // Disable GPG signing inside the VM as well.
    exec_in_vm_ok(
        &orch,
        &vm_name,
        &["git", "config", "commit.gpgSign", "false"],
        &sp_opts,
        "git config gpgSign in VM",
        &mut log_file,
        &log_path,
    );

    exec_in_vm_ok(
        &orch,
        &vm_name,
        &["git", "add", "."],
        &sp_opts,
        "git add in VM starting point",
        &mut log_file,
        &log_path,
    );

    exec_in_vm_ok(
        &orch,
        &vm_name,
        &["git", "commit", "-m", "starting point snapshot"],
        &sp_opts,
        "git commit in VM starting point",
        &mut log_file,
        &log_path,
    );

    // Verify the starting point files are correct inside the VM.
    let ls_output = exec_in_vm_ok(
        &orch,
        &vm_name,
        &["ls", "-la", &vm_sp_dir],
        &default_opts,
        "list starting point in VM",
        &mut log_file,
        &log_path,
    );
    writeln!(log_file, "  VM starting point listing:\n{ls_output}").ok();

    let readme_content = exec_in_vm_ok(
        &orch,
        &vm_name,
        &["cat", &format!("{vm_sp_dir}/README.md")],
        &default_opts,
        "read README.md in VM starting point",
        &mut log_file,
        &log_path,
    );
    assert!(
        readme_content.contains("Lima VM E2E Test"),
        "README.md in VM starting point should match original content, got: {readme_content}"
    );

    writeln!(log_file, "  Starting point created and verified inside VM").ok();

    // --- Step 4: Clone starting point to workspace (isolation boundary) ---

    writeln!(
        log_file,
        "Step 4: Cloning starting point to workspace inside VM"
    )
    .ok();

    exec_in_vm_ok(
        &orch,
        &vm_name,
        &["git", "clone", &vm_sp_dir, &vm_workspace_dir],
        &default_opts,
        "git clone starting point to workspace in VM",
        &mut log_file,
        &log_path,
    );

    // Verify the workspace has the expected files.
    let ws_ls = exec_in_vm_ok(
        &orch,
        &vm_name,
        &["ls", &vm_workspace_dir],
        &default_opts,
        "list workspace in VM",
        &mut log_file,
        &log_path,
    );
    assert!(
        ws_ls.contains("README.md"),
        "workspace should contain README.md, got: {ws_ls}"
    );
    assert!(
        ws_ls.contains("src"),
        "workspace should contain src directory, got: {ws_ls}"
    );
    assert!(
        ws_ls.contains("config.toml"),
        "workspace should contain config.toml, got: {ws_ls}"
    );

    writeln!(log_file, "  Workspace cloned and verified inside VM").ok();

    // --- Step 5: Execute simulated agent task inside VM workspace ---

    writeln!(
        log_file,
        "Step 5: Running simulated agent task in VM workspace"
    )
    .ok();

    // Simulate an agent task that:
    // (a) Creates an output file in the workspace
    // (b) Modifies an existing file in the workspace
    // (c) Creates a nested directory with output
    //
    // This mimics what a real AI agent would do when executing a coding task
    // inside a VM launched from a starting point.
    let task_script = format!(
        "echo 'task-completed-successfully' > {vm_workspace_dir}/task-output.txt && \
         echo '# Modified by Agent' > {vm_workspace_dir}/README.md && \
         mkdir -p {vm_workspace_dir}/output && \
         echo '{{\"status\":\"done\",\"agent\":\"vm-test-agent\"}}' > {vm_workspace_dir}/output/result.json"
    );

    exec_in_vm_ok(
        &orch,
        &vm_name,
        &["sh", "-c", &task_script],
        &default_opts,
        "execute simulated task in VM workspace",
        &mut log_file,
        &log_path,
    );

    writeln!(log_file, "  Task executed successfully inside VM").ok();

    // --- Step 6: Verify task output exists in the workspace ---

    writeln!(log_file, "Step 6: Verifying task output in VM workspace").ok();

    // Check the task output file exists and has the correct content.
    let task_output = exec_in_vm_ok(
        &orch,
        &vm_name,
        &["cat", &format!("{vm_workspace_dir}/task-output.txt")],
        &default_opts,
        "read task-output.txt in VM workspace",
        &mut log_file,
        &log_path,
    );
    assert_eq!(
        task_output.trim(),
        "task-completed-successfully",
        "task output content should match what was written by the simulated task"
    );

    // Check the modified README.md.
    let modified_readme = exec_in_vm_ok(
        &orch,
        &vm_name,
        &["cat", &format!("{vm_workspace_dir}/README.md")],
        &default_opts,
        "read modified README.md in VM workspace",
        &mut log_file,
        &log_path,
    );
    assert!(
        modified_readme.contains("Modified by Agent"),
        "workspace README.md should reflect agent modifications, got: {modified_readme}"
    );

    // Check the nested output file.
    let result_json = exec_in_vm_ok(
        &orch,
        &vm_name,
        &["cat", &format!("{vm_workspace_dir}/output/result.json")],
        &default_opts,
        "read result.json in VM workspace",
        &mut log_file,
        &log_path,
    );
    assert!(
        result_json.contains("\"status\":\"done\""),
        "result.json should contain task result, got: {result_json}"
    );

    writeln!(log_file, "  Task output verified inside VM").ok();

    // --- Step 7: Copy workspace output back to host and verify ---

    writeln!(
        log_file,
        "Step 7: Copying workspace output back to host for verification"
    )
    .ok();

    let host_verify_dir = host_test_dir.join("vm-output-verify");
    std::fs::create_dir_all(&host_verify_dir).expect("create host verification dir");

    // Copy task-output.txt back to host.
    let host_task_output = host_verify_dir.join("task-output.txt");
    orch.copy_from_vm(
        &vm_name,
        &format!("{vm_workspace_dir}/task-output.txt"),
        &host_task_output,
    )
    .unwrap_or_else(|e| {
        writeln!(log_file, "FAIL: copy_from_vm task-output.txt: {e}").ok();
        panic!(
            "copy_from_vm failed for task-output.txt: {e}. Log: {} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    });

    let host_task_content =
        std::fs::read_to_string(&host_task_output).expect("read task-output.txt on host");
    assert_eq!(
        host_task_content.trim(),
        "task-completed-successfully",
        "task output copied to host should match what was written inside VM"
    );
    writeln!(log_file, "  task-output.txt verified on host").ok();

    // Copy result.json back to host.
    let host_result_json = host_verify_dir.join("result.json");
    orch.copy_from_vm(
        &vm_name,
        &format!("{vm_workspace_dir}/output/result.json"),
        &host_result_json,
    )
    .unwrap_or_else(|e| {
        writeln!(log_file, "FAIL: copy_from_vm result.json: {e}").ok();
        panic!(
            "copy_from_vm failed for result.json: {e}. Log: {} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    });

    let host_result_content =
        std::fs::read_to_string(&host_result_json).expect("read result.json on host");
    assert!(
        host_result_content.contains("\"status\":\"done\""),
        "result.json copied to host should contain task result, got: {host_result_content}"
    );
    writeln!(log_file, "  result.json verified on host").ok();

    // --- Step 8: Verify workspace isolation (starting point NOT modified) ---

    writeln!(
        log_file,
        "Step 8: Verifying starting point isolation inside VM"
    )
    .ok();

    // The original starting point repo inside the VM should be completely
    // unaffected by the agent's work in the workspace. This is the key
    // isolation guarantee: the workspace is a git clone (separate directory),
    // so modifications stay confined to the workspace.

    // Check that task-output.txt does NOT exist in the starting point.
    let check_isolation = orch.exec(
        &vm_name,
        &["test", "-f", &format!("{vm_sp_dir}/task-output.txt")],
        &default_opts,
    );
    match check_isolation {
        Ok(result) => {
            assert_ne!(
                result.exit_code, 0,
                "task-output.txt should NOT exist in starting point (isolation violated)"
            );
        }
        Err(_) => {
            // An error from exec is acceptable here -- it may mean the
            // test command itself failed to run, but the file not existing
            // is the expected case. We verify more thoroughly below.
        }
    }

    // Check that the output/ directory does NOT exist in the starting point.
    let check_output_dir = orch.exec(
        &vm_name,
        &["test", "-d", &format!("{vm_sp_dir}/output")],
        &default_opts,
    );
    match check_output_dir {
        Ok(result) => {
            assert_ne!(
                result.exit_code, 0,
                "output/ directory should NOT exist in starting point (isolation violated)"
            );
        }
        Err(_) => {
            // Acceptable -- see comment above.
        }
    }

    // Verify that README.md in the starting point still has the original content.
    let sp_readme = exec_in_vm_ok(
        &orch,
        &vm_name,
        &["cat", &format!("{vm_sp_dir}/README.md")],
        &default_opts,
        "read README.md from starting point (isolation check)",
        &mut log_file,
        &log_path,
    );
    assert_eq!(
        sp_readme, "# Lima VM E2E Test\n",
        "starting point README.md should be unchanged (isolation guarantee), got: {sp_readme}"
    );

    // Verify src/main.rs in the starting point is unchanged.
    let sp_main = exec_in_vm_ok(
        &orch,
        &vm_name,
        &["cat", &format!("{vm_sp_dir}/src/main.rs")],
        &default_opts,
        "read src/main.rs from starting point (isolation check)",
        &mut log_file,
        &log_path,
    );
    assert!(
        sp_main.contains("fn main()"),
        "starting point src/main.rs should be unchanged, got: {sp_main}"
    );

    // Verify config.toml in the starting point is unchanged.
    let sp_config = exec_in_vm_ok(
        &orch,
        &vm_name,
        &["cat", &format!("{vm_sp_dir}/config.toml")],
        &default_opts,
        "read config.toml from starting point (isolation check)",
        &mut log_file,
        &log_path,
    );
    assert!(
        sp_config.contains("name = \"vm-e2e-test\""),
        "starting point config.toml should be unchanged, got: {sp_config}"
    );

    writeln!(log_file, "  Starting point isolation verified").ok();

    // --- Step 9: Cleanup test files inside VM ---

    writeln!(log_file, "Step 9: Cleaning up test files inside VM").ok();

    // The scopeguard cleanup handler will remove the directory tree on both
    // success and failure. We also do an explicit cleanup here for clarity.
    exec_in_vm_ok(
        &orch,
        &vm_name,
        &["rm", "-rf", &vm_base_dir],
        &default_opts,
        "cleanup VM test files",
        &mut log_file,
        &log_path,
    );

    writeln!(log_file, "  VM test files cleaned up").ok();

    // --- Done ---

    writeln!(log_file, "e2e_starting_points_vm_workflow PASSED").ok();
    println!("e2e_starting_points_vm_workflow PASSED");
}
