// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Container enforcement test orchestrator
//!
//! This binary runs container-related tests within the sandbox environment
//! to verify that:
//! - Docker sockets are hidden from sandbox processes
//! - Podman containers work WITH `--allow-containers` and fail WITHOUT it
//! - Resource limits (memory, PIDs, CPU) are enforced when cgroups are available

use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::sleep;
use tracing::{error, info};

#[derive(Debug)]
struct TestResult {
    name: String,
    passed: bool,
    output: String,
}

async fn run_test(test_name: &str, command: &mut Command) -> TestResult {
    info!("Running test: {}", test_name);

    let output = command.stdout(Stdio::piped()).stderr(Stdio::piped()).output().await;

    match output {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let full_output = format!("stdout: {}\nstderr: {}", stdout, stderr);

            let passed = output.status.success();
            if passed {
                info!("✓ Test '{}' passed", test_name);
            } else {
                error!("✗ Test '{}' failed", test_name);
            }

            TestResult {
                name: test_name.to_string(),
                passed,
                output: full_output,
            }
        }
        Err(e) => {
            error!("✗ Test '{}' failed to execute: {}", test_name, e);
            TestResult {
                name: test_name.to_string(),
                passed: false,
                output: format!("Execution error: {}", e),
            }
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Initialize tracing
    tracing_subscriber::fmt::init();

    info!("Starting container enforcement tests");

    let mut results = Vec::new();

    // Locate sibling test binaries. They live in the same directory as this
    // executable (both are placed in target/debug/ by Cargo).
    let exe_path = std::env::current_exe()?;
    let exe_dir = exe_path.parent().unwrap_or(exe_path.as_path());

    // Primary: check in exe_dir directly (same Cargo target directory).
    // Fallback: navigate to project root and look under target/debug.
    let find_binary = |name: &str| -> std::path::PathBuf {
        let in_exe_dir = exe_dir.join(name);
        if in_exe_dir.exists() {
            return in_exe_dir;
        }
        // Fallback: honor CARGO_TARGET_DIR so a relocated build directory is
        // still searched under `<target>/debug`.
        if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR") {
            return std::path::PathBuf::from(target_dir).join("debug").join(name);
        }
        in_exe_dir
    };

    let podman_tester_path = find_binary("podman_container_tester");
    let resource_tester_path = find_binary("container_resource_tester");
    let socket_tester_path = find_binary("docker_socket_tester");

    // Test 1: Verify podman container behavior (positive + negative tests)
    let mut podman_test = Command::new(&podman_tester_path);
    results.push(run_test("podman_container_tests", &mut podman_test).await);

    // Wait a bit between tests
    sleep(Duration::from_secs(2)).await;

    // Test 2: Verify cgroup resource limits are enforced (or clearly skipped)
    let mut resource_test = Command::new(&resource_tester_path);
    results.push(run_test("container_resource_limits", &mut resource_test).await);

    // Wait a bit between tests
    sleep(Duration::from_secs(2)).await;

    // Test 3: Verify Docker socket access is prohibited inside sandbox
    let mut docker_socket_test = Command::new(&socket_tester_path);
    results.push(run_test("docker_socket_prohibition", &mut docker_socket_test).await);

    // Summary
    let passed_count = results.iter().filter(|r| r.passed).count();
    let total_count = results.len();

    info!("=== Container Test Results ===");
    for result in &results {
        if result.passed {
            info!(test = %result.name, "PASS");
        } else {
            error!(test = %result.name, output = %result.output, "FAIL");
        }
    }
    info!(passed = passed_count, total = total_count, "Summary");

    if passed_count == total_count {
        info!("All container tests passed!");
        std::process::exit(0);
    } else {
        error!("Some container tests failed!");
        std::process::exit(1);
    }
}
