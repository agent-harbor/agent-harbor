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
use std::time::Duration;

use anyhow::Result;
use launcher_commands_e2e::{ProxyHandle, resolve_ah_bin, resolve_scenario_file};
use tokio::process::Command as TokioCommand;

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
    // The Codex agent is provided unconditionally by the project's Nix
    // dev-shell (see flake/devshell). Per M14 strict-test rules we assert
    // its presence rather than gracefully skip.
    assert!(
        which::which("codex").is_ok(),
        "codex must be on PATH (provided by the Nix dev-shell). \
         Enter the dev-shell with `nix develop` or `direnv allow` before running tests."
    );

    let ah_bin = require_ah_bin();

    let tmp = tempfile::tempdir()?;
    let workspace = tmp.path();
    let fake_home = workspace.join(".test-home");
    let ah_home = workspace.join(".test-ah-home");
    std::fs::create_dir_all(&fake_home)?;
    std::fs::create_dir_all(&ah_home)?;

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

    // Run `ah codex` as a real process (prompt is positional) with a bounded
    // wait so a hung child does not hang the test runner. `kill_on_drop`
    // ensures the child is killed cross-platform when the future holding
    // its handle is dropped (e.g. when the timeout below fires).
    let child = TokioCommand::new(&ah_bin)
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
        .env("_AH_TEST_HOME", &fake_home)
        .env("AH_HOME", &ah_home)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap_or_else(|e| panic!("Failed to spawn ah binary at {:?}: {}", ah_bin, e));

    let output =
        match tokio::time::timeout(Duration::from_secs(120), child.wait_with_output()).await {
            Ok(wait_result) => wait_result
                .unwrap_or_else(|e| panic!("Failed to run ah binary at {:?}: {}", ah_bin, e)),
            Err(_) => panic!("`ah codex` timed out after 120 seconds"),
        };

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
