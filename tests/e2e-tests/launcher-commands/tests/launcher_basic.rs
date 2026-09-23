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

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::Result;
use launcher_commands_e2e::{ProxyHandle, resolve_ah_bin, resolve_scenario_file};
use tokio::process::Command as TokioCommand;

fn test_log_path(launcher: &str) -> std::path::PathBuf {
    let log_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/test-logs/launcher-commands");
    std::fs::create_dir_all(&log_dir).expect("create launcher test log directory");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock should be after Unix epoch")
        .as_nanos();
    log_dir.join(format!(
        "{launcher}-basic-{}-{nonce}.log",
        std::process::id(),
    ))
}

fn log_failure_hint(path: &Path) -> String {
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("test log: {} ({size} bytes)", path.display())
}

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

fn require_agent_binary(agent_binary: &str) {
    assert!(
        which::which(agent_binary).is_ok(),
        "{agent_binary} must be on PATH (provided by the Nix dev-shell). \
         Enter the dev-shell with `nix develop` or `direnv allow` before running tests."
    );
}

fn init_git_workspace(workspace: &Path) -> Result<()> {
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

    Ok(())
}

fn file_count_recursive(path: &Path) -> Result<usize> {
    if !path.exists() {
        return Ok(0);
    }

    let mut count = 0;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            count += file_count_recursive(&path)?;
        } else {
            count += 1;
        }
    }
    Ok(count)
}

/// Directory holding this suite's mock AntiGravity CLI.
///
/// Resolved from the working directory because the test is run both from the
/// crate root (`cargo test` inside `launcher-commands`) and from the workspace
/// root (`cargo nextest run` for the whole workspace).
fn agy_mock_bin_dir() -> Result<std::path::PathBuf> {
    let current = std::env::current_dir()?;
    Ok(if current.ends_with("launcher-commands") {
        current.join("mock-bin")
    } else {
        current.join("tests/e2e-tests/launcher-commands/mock-bin")
    })
}

/// The mock AntiGravity program the production launch path can actually spawn.
///
/// The mock is an extension-less `#!/usr/bin/env python3` script. Windows has
/// no shebang support, so `CreateProcess` on it fails with
/// ERROR_BAD_EXE_FORMAT (193, "%1 is not a valid Win32 application") and
/// `ah agy` dies before reaching the proxy. `mock-bin/agy.cmd` is a shim that
/// runs the same script through a Python interpreter off `PATH`, and Rust's
/// `std::process::Command` dispatches `.cmd` programs through `cmd.exe`, so it
/// is spawnable by the unmodified product launch path.
fn agy_mock_program(mock_bin: &Path) -> std::path::PathBuf {
    if cfg!(windows) {
        mock_bin.join("agy.cmd")
    } else {
        mock_bin.join("agy")
    }
}

async fn run_basic_launcher_scenario(
    launcher: &str,
    proxy_agent_type: &str,
    extra_args: &[&str],
) -> Result<()> {
    let log_path = test_log_path(launcher);
    if launcher == "agy" {
        let mock_bin = agy_mock_bin_dir()?;
        let program = agy_mock_program(&mock_bin);
        assert!(
            program.exists(),
            "mock AntiGravity CLI missing at {}",
            program.display()
        );
        // Prepend the mock directory using the platform's own `PATH` separator
        // (`;` on Windows, `:` elsewhere). Hand-splicing `:` produced a single
        // bogus `<mock-bin>:C:\...` entry on Windows, which silently left the
        // mock unreachable and let `require_agent_binary` below pass only
        // because a real `agy` happened to be installed on the machine.
        let existing = std::env::var_os("PATH").unwrap_or_default();
        let mut entries = vec![mock_bin];
        entries.extend(std::env::split_paths(&existing));
        let new_path = std::env::join_paths(entries)?;
        std::env::set_var("PATH", &new_path);
    }
    require_agent_binary(launcher);
    let ah_bin = require_ah_bin();

    let tmp = tempfile::tempdir()?;
    let workspace = tmp.path();
    let fake_home = workspace.join(".test-home");
    let ah_home = workspace.join(".test-ah-home");
    std::fs::create_dir_all(&fake_home)?;
    std::fs::create_dir_all(&ah_home)?;
    init_git_workspace(workspace)?;

    let scenario_file = resolve_scenario_file("tests/scenarios/launcher/basic_launcher.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );

    let mut proxy = ProxyHandle::spawn(&scenario_file, proxy_agent_type, workspace).await.expect(
        "Failed to spawn llm-api-proxy test-server.\n\
             Build it with: cargo build -p llm-api-proxy\n\
             Or run the full suite: just test-rust",
    );

    let llm_api_url = format!("{}/v1", proxy.base_url());

    // Run `ah <launcher>` as a real process (prompt is positional) with a bounded
    // wait so a hung child does not hang the test runner. `kill_on_drop`
    // ensures the child is killed cross-platform when the future holding
    // its handle is dropped (e.g. when the timeout below fires).
    let mut cmd = TokioCommand::new(&ah_bin);
    cmd.args([
        launcher,
        "--non-interactive",
        "--no-sandbox",
        "--working-copy",
        "in-place",
        "--llm-api",
        &llm_api_url,
        "--cwd",
        workspace.to_str().unwrap(),
    ]);
    cmd.args(extra_args);
    cmd.arg("Write a greeting file");

    if launcher == "agy" {
        let mock_bin = agy_mock_bin_dir().expect("resolve mock AntiGravity directory");
        cmd.env("AH_ANTIGRAVITY_BINARY", agy_mock_program(&mock_bin));
    }

    let child = cmd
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
            Err(_) => panic!("`ah {launcher}` timed out after 120 seconds"),
        };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Clean up proxy
    let _ = proxy.kill().await;

    let greeting_file = workspace.join("greeting.txt");
    let greeting = std::fs::read_to_string(&greeting_file).ok();
    let request_count = file_count_recursive(proxy.agent_requests_dir())?;
    std::fs::write(
        &log_path,
        format!(
            "launcher={launcher}\nstatus={:?}\nworkspace={}\nrequest_dir={}\nrequest_count={request_count}\nstdout:\n{stdout}\nstderr:\n{stderr}\n",
            output.status.code(),
            workspace.display(),
            proxy.agent_requests_dir().display(),
        ),
    )?;

    // Verify the command succeeded
    assert!(
        output.status.success(),
        "ah {launcher} failed with exit code {:?}; {}",
        output.status.code(),
        log_failure_hint(&log_path)
    );

    // Verify the expected artifact was created
    assert!(
        greeting_file.exists(),
        "Expected greeting.txt to be created in workspace; {}",
        log_failure_hint(&log_path)
    );
    let greeting = greeting.expect("greeting file existence checked above");
    assert!(
        greeting.contains("Hello from launcher test"),
        "greeting.txt should contain the scripted proxy response; {}",
        log_failure_hint(&log_path)
    );

    assert!(
        request_count > 0,
        "expected llm-api-proxy to archive at least one {proxy_agent_type} request under {}, \
         proving --llm-api was used by ah {launcher}; {}",
        proxy.agent_requests_dir().display(),
        log_failure_hint(&log_path)
    );

    Ok(())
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
    run_basic_launcher_scenario("codex", "codex", &[]).await
}

/// Verifies that `ah grok` executes the basic launcher scenario through the
/// LLM API proxy and writes the expected file artifact.
#[tokio::test]
async fn test_launcher_grok_basic_scenario() -> Result<()> {
    run_basic_launcher_scenario("grok", "grok", &["--llm-api-key", "xai-test-key"]).await
}

/// Verifies that `ah agy` executes the basic launcher scenario through the
/// LLM API proxy and writes the expected file artifact.
#[tokio::test]
async fn test_launcher_agy_basic_scenario() -> Result<()> {
    run_basic_launcher_scenario("agy", "antigravity", &["--llm-api-key", "agy-test-key"]).await
}
