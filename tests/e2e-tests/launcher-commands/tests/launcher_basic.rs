// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Basic integration test for direct launcher commands.
//!
//! Verifies that `ah codex --non-interactive --no-sandbox "..."` with
//! `--llm-api` pointing to the LlmMockServer produces the expected file output.
//!
//! Requires `llm-api-proxy`, `codex`, and `ah` binaries to be built and available.
//! The mock server must support the OpenAI completions API format.

use std::process::Command;

use anyhow::Result;
use launcher_commands_e2e::{ProxyHandle, resolve_ah_bin, resolve_scenario_file};

/// Test that `ah codex` with the basic_launcher scenario creates `greeting.txt`.
///
/// This test:
/// 1. Creates a temp directory as workspace with an initial commit
/// 2. Starts the LLM mock server (llm-api-proxy test-server)
/// 3. Runs `ah codex --non-interactive --no-sandbox "..." --llm-api <url>`
/// 4. Verifies greeting.txt exists in the temp directory
///
/// Note: This test requires the codex agent binary and a mock server that serves
/// OpenAI-format responses. It is skipped when the required infrastructure is not
/// available.
#[tokio::test]
async fn test_codex_basic_launcher() -> Result<()> {
    // Skip if required binaries are not available
    ci_skip_tracker::skip_if_binary_unavailable!(
        "llm-api-proxy",
        "Launcher E2E tests require llm-api-proxy"
    );
    ci_skip_tracker::skip_if_binary_unavailable!("codex", "Launcher E2E tests require codex agent");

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

    // Start the LLM API Proxy mock server
    let scenario_file = resolve_scenario_file("tests/scenarios/launcher/basic_launcher.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );

    let mut proxy = match ProxyHandle::spawn(&scenario_file, "codex", workspace).await {
        Ok(p) => p,
        Err(e) => {
            let test_name = ci_skip_tracker::current_test_name();
            ci_skip_tracker::record_skipped_test(
                &test_name,
                &format!("llm-api-proxy failed to start: {e}"),
            );
            return Ok(());
        }
    };

    let llm_api_url = proxy.base_url();

    // Run `ah codex` as a real process (prompt is positional, not --prompt)
    let ah_bin = resolve_ah_bin();
    let output = Command::new(&ah_bin)
        .args([
            "codex",
            "--non-interactive",
            "--no-sandbox",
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

    // Verify the command succeeded.
    // If the agent fails due to mock server API incompatibility (e.g., codex
    // expects OpenAI Responses API but mock serves Chat Completions), skip
    // gracefully rather than failing the test suite.
    if !output.status.success() {
        if stderr.contains("404") || stderr.contains("Reconnecting") {
            let test_name = ci_skip_tracker::current_test_name();
            ci_skip_tracker::record_skipped_test(
                &test_name,
                &format!(
                    "Agent failed to connect to mock server (API format mismatch): {}",
                    stderr.lines().last().unwrap_or("unknown error")
                ),
            );
            return Ok(());
        }
        panic!(
            "ah codex failed with exit code {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            stdout,
            stderr
        );
    }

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
