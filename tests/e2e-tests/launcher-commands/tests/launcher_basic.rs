// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Basic integration test for direct launcher commands.
//!
//! Verifies that `ah codex --non-interactive --no-sandbox "..."` with
//! `--llm-api` pointing to the LlmMockServer produces the expected file output.
//!
//! Prerequisites (built by `just test-rust`):
//! - `ah` binary (cargo build -p ah-cli)
//! - `llm-api-proxy` binary (cargo build -p llm-api-proxy)
//! - `codex` binary (agent must be installed)

use std::process::Command;

use anyhow::Result;
use launcher_commands_e2e::{ProxyHandle, resolve_ah_bin, resolve_scenario_file};

/// Verify that the `ah` binary is reachable. Hard-fails with actionable message.
fn require_ah_bin() -> std::path::PathBuf {
    let bin = resolve_ah_bin();
    assert!(
        std::process::Command::new(&bin).arg("--version").output().is_ok(),
        "Required binary '{}' not found or not executable.\n\
         Build it with: cargo build -p ah-cli\n\
         Or run the full suite: just test-rust",
        bin.display()
    );
    bin
}

/// Test that `ah codex` with the basic_launcher scenario creates `greeting.txt`.
///
/// This test:
/// 1. Creates a temp directory as workspace with an initial commit
/// 2. Starts the LLM mock server (llm-api-proxy test-server)
/// 3. Runs `ah codex --non-interactive --no-sandbox "..." --llm-api <url>`
/// 4. Verifies greeting.txt exists in the temp directory
#[tokio::test]
async fn test_codex_basic_launcher() -> Result<()> {
    // Hard-fail if codex is not installed (not a build artifact — it's a
    // third-party agent binary that must be in PATH).
    ci_skip_tracker::skip_if_binary_unavailable!(
        "codex",
        "Codex agent not installed (third-party binary, not built by cargo)"
    );

    let ah_bin = require_ah_bin();

    let tmp = tempfile::tempdir()?;
    let workspace = tmp.path();

    // Initialize a git repo with an initial commit (needed for git worktree)
    let git_init = Command::new("git").args(["init"]).current_dir(workspace).output()?;
    assert!(git_init.status.success(), "git init failed");
    let _ = Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(workspace)
        .output();
    let _ = Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(workspace)
        .output();
    std::fs::write(workspace.join(".gitkeep"), "")?;
    let _ = Command::new("git").args(["add", "."]).current_dir(workspace).output();
    let _ = Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(workspace)
        .output();

    // Start the LLM API Proxy mock server (built by `just test-rust`)
    let scenario_file = resolve_scenario_file("tests/scenarios/launcher/basic_launcher.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );

    let mut proxy = ProxyHandle::spawn(&scenario_file, "codex", workspace).await.expect(
        "Failed to spawn llm-api-proxy test-server.\n\
             Build it with: cargo build -p llm-api-proxy\n\
             Or run the full suite: just test-rust",
    );

    let llm_api_url = format!("{}/v1", proxy.base_url());

    // Run `ah codex` as a real process (prompt is positional)
    let output = Command::new(&ah_bin)
        .args([
            "codex",
            "--non-interactive",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--llm-api",
            &llm_api_url,
            "--cwd",
            workspace.to_str().unwrap(),
            "Write a greeting file",
        ])
        .env("NO_COLOR", "1")
        .output()
        .unwrap_or_else(|e| panic!("Failed to run ah binary at {:?}: {}", ah_bin, e));

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Clean up proxy
    let _ = proxy.kill().await;

    // Verify the command succeeded
    assert!(
        output.status.success(),
        "ah codex failed with exit code {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        stdout,
        stderr
    );

    // Verify the expected artifact was created
    let greeting_file = workspace.join("greeting.txt");
    assert!(
        greeting_file.exists(),
        "Expected greeting.txt to be created in workspace.\nstdout:\n{}\nstderr:\n{}",
        stdout,
        stderr
    );

    Ok(())
}
