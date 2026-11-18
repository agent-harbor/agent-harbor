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
//! - `fake_agent_cli` binary, for `launcher_forwards_passthrough_args_verbatim`:
//!   another package's binary, which `-p launcher-commands-e2e` does not
//!   build, so nextest's `build-workspace-bin-fake-agent-cli` setup script
//!   (`.config/nextest.toml`) builds it and the test takes it only from there
//!   (`ah_test_paths::require_workspace_binary`), never a stale copy
//!
//! `launcher_forwards_passthrough_args_verbatim` (Host-Home Launch
//! Composition HL2) replaces each agent CLI with `ah-agents`'
//! `fake_agent_cli` through the agent's own binary override
//! (`AH_CLAUDE_BINARY`, …). That stand-in is justified because the assertion
//! is about the argv Agent Harbor hands the agent, which a real agent CLI does
//! not report, and because a real CLI would need a live login per agent. Every
//! Agent Harbor layer between the command line and the agent's `exec` is the
//! real one: `ah` is the built binary, run as a process, through both the
//! recorder re-exec and the `--no-record` path. The provider credentials are
//! fake, non-secret values that only satisfy the adapters' launch-time checks.
//!
//! A recorded launch starts the local daemon (`ah daemon serve`, with no idle
//! timeout), which outlives it. Every launch here therefore runs with the
//! test's own `HOME`, `AH_HOME` (where that daemon writes `daemon.log`), pid
//! file, sockets and database (`launcher_commands_e2e::private_daemon_env`), a
//! `PrivateDaemonStop` stops the daemon when the case ends, pass or fail, and
//! each case fails if that daemon survived or wrote the caller's real log
//! directory (`PrivateDaemonStop::stop_and_verify`).

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::Result;
use launcher_commands_e2e::{
    PrivateDaemonStop, ProxyHandle, apply_env, private_daemon_env, resolve_ah_bin,
    resolve_scenario_file,
};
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
        std::process::Command::new(&bin).arg("--version").reliable_output().is_ok(),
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
    let git_init = Command::new("git").args(["init"]).current_dir(workspace).reliable_output()?;
    assert!(git_init.status.success(), "git init failed");
    let _ = Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(workspace)
        .reliable_output();
    let _ = Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(workspace)
        .reliable_output();
    std::fs::write(workspace.join(".gitkeep"), "")?;
    let _ = Command::new("git").args(["add", "."]).current_dir(workspace).reliable_output();
    let _ = Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(workspace)
        .reliable_output();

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
    // `private_daemon_env` makes `<root>/home` the launch's HOME; the host-home
    // override names the same directory.
    let fake_home = workspace.join("home");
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

    // The recorded launch starts the local daemon, which outlives it: give it
    // this test's own HOME, AH_HOME (and daemon.log), pid file, sockets and
    // database, and stop it when the test ends, pass or fail. Declared after
    // `tmp`, so the daemon is stopped before its directory is removed.
    apply_env(cmd.as_std_mut(), &private_daemon_env(workspace, &ah_home));
    let mut daemon_stop = PrivateDaemonStop::new(&ah_home);
    let child = cmd
        .env("NO_COLOR", "1")
        .env("_AH_TEST_HOME", &fake_home)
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
    let daemon_leak = daemon_stop.stop_and_verify();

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

    if let Err(leak) = daemon_leak {
        panic!("ah {launcher} left its local daemon behind:\n{leak}");
    }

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

/// One agent of the host-home composition and how its launch is pointed at the
/// stand-in.
struct PassthroughAgent {
    /// The `ah <launcher>` subcommand and the name the stand-in is installed as.
    launcher: &'static str,
    /// The adapter's binary override variable.
    binary_env: &'static str,
    /// Fake credentials that satisfy the adapter's launch-time auth check in an
    /// empty home. Never real keys.
    fake_env: &'static [(&'static str, &'static str)],
}

const PASSTHROUGH_AGENTS: &[PassthroughAgent] = &[
    PassthroughAgent {
        launcher: "claude",
        binary_env: "AH_CLAUDE_BINARY",
        fake_env: &[("ANTHROPIC_API_KEY", "test-key-not-a-real-credential")],
    },
    PassthroughAgent {
        launcher: "codex",
        binary_env: "AH_CODEX_BINARY",
        fake_env: &[("OPENAI_API_KEY", "test-key-not-a-real-credential")],
    },
    PassthroughAgent {
        launcher: "gemini",
        binary_env: "AH_GEMINI_BINARY",
        fake_env: &[("GEMINI_API_KEY", "test-key-not-a-real-credential")],
    },
    PassthroughAgent {
        launcher: "agy",
        binary_env: "AH_ANTIGRAVITY_BINARY",
        fake_env: &[],
    },
    PassthroughAgent {
        launcher: "grok",
        binary_env: "AH_GROK_BINARY",
        fake_env: &[("XAI_API_KEY", "test-key-not-a-real-credential")],
    },
    PassthroughAgent {
        launcher: "opencode",
        binary_env: "AH_OPENCODE_BINARY",
        fake_env: &[],
    },
    PassthroughAgent {
        launcher: "amp",
        binary_env: "AH_AMP_BINARY",
        fake_env: &[("AMP_API_KEY", "test-key-not-a-real-credential")],
    },
];

/// A `KEY=VALUE` token placed after `--`. It must reach the agent as an
/// argument and must NOT become an environment variable, which is what the
/// pre-HL2 join-and-split path did with every such token.
const PASSTHROUGH_ENV_PROBE: &str = "HL2_PASSTHROUGH_PROBE";

/// What the wrapper in the host-home composition puts after `--`, plus every
/// shape the old join-and-split path mangled: `--flag=value` (exported as a
/// variable named `--flag`), a `KEY=VALUE` token (exported, never forwarded),
/// arguments containing spaces and quotes (re-split), and a literal `--`.
fn passthrough_args() -> Vec<String> {
    [
        "--permission-mode",
        "plan",
        "--verbose",
        "--flag=value",
        &format!("{PASSTHROUGH_ENV_PROBE}=from-passthrough"),
        "two words",
        "quote\"d 'arg'",
        "--",
        "after-inner-separator",
    ]
    .iter()
    .map(|arg| (*arg).to_string())
    .collect()
}

/// Run one host-home launch of `agent` against the stand-in and return the
/// argv it recorded. `record` selects the recorder re-exec path; otherwise the
/// launch passes `--no-record`.
async fn run_passthrough_launch(
    ah_bin: &Path,
    fake_agent_cli: &Path,
    agent: &PassthroughAgent,
    record: bool,
) -> Result<()> {
    let path_label = if record { "recorded" } else { "no-record" };
    let log_path = test_log_path(&format!("{}-passthrough-{path_label}", agent.launcher));
    let tmp = tempfile::tempdir()?;
    let workspace = tmp.path().join("workspace");
    let fake_home = tmp.path().join("home");
    let ah_home = tmp.path().join("ah-home");
    let stand_in_dir = tmp.path().join("stand-in");
    for dir in [&workspace, &fake_home, &ah_home, &stand_in_dir] {
        std::fs::create_dir_all(dir)?;
    }
    init_git_workspace(&workspace)?;

    let argv_log = tmp.path().join("argv.log");
    let env_log = tmp.path().join("env.log");
    let stand_in = ah_agents::fake_agent_cli::install(
        fake_agent_cli,
        &stand_in_dir,
        agent.launcher,
        &ah_agents::fake_agent_cli::FakeAgentCli {
            argv_log: Some(argv_log.clone()),
            append_log: Some(ah_agents::fake_agent_cli::FakeAppendLog::new(
                &env_log,
                vec![(
                    PASSTHROUGH_ENV_PROBE,
                    ah_agents::fake_agent_cli::FakeLogValue::Env(PASSTHROUGH_ENV_PROBE.to_string()),
                )],
            )),
            // Version probes read this; the launch itself ignores it.
            stdout: "0.0.0".to_string(),
            ..Default::default()
        },
    )?;

    // The wrapper's composition: no sandbox, the workspace in place, no FS
    // snapshots, the caller's own HOME (redirected to a temp dir by
    // `_AH_TEST_HOME`). Interactive and without a prompt, as the wrapper runs
    // the agent's TUI.
    let passthrough = passthrough_args();
    let mut cmd = TokioCommand::new(ah_bin);
    cmd.arg(agent.launcher);
    if !record {
        cmd.arg("--no-record");
    }
    cmd.args([
        "--no-sandbox",
        "--working-copy",
        "in-place",
        "--fs-snapshots",
        "disable",
        "--home-isolation",
        "host",
        "--cwd",
    ])
    .arg(&workspace)
    .arg("--")
    .args(&passthrough)
    .current_dir(&workspace)
    .env(agent.binary_env, &stand_in)
    .env("_AH_TEST_HOME", &fake_home)
    // Request capture would put a proxy between `ah` and the agent; whether
    // each agent tolerates it is HL3's subject, not this test's.
    .env("AH_REQUEST_CAPTURE", "0")
    .env("NO_COLOR", "1")
    .env_remove(PASSTHROUGH_ENV_PROBE)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .kill_on_drop(true);
    for (key, value) in agent.fake_env {
        cmd.env(key, value);
    }
    // A recorded launch starts the local daemon; see `run_basic_launcher_scenario`.
    apply_env(cmd.as_std_mut(), &private_daemon_env(tmp.path(), &ah_home));
    let mut daemon_stop = PrivateDaemonStop::new(&ah_home);

    let child = cmd.spawn()?;
    let output =
        match tokio::time::timeout(Duration::from_secs(120), child.wait_with_output()).await {
            Ok(result) => result?,
            Err(_) => panic!(
                "`ah {}` ({path_label}) timed out after 120 seconds",
                agent.launcher
            ),
        };
    let daemon_leak = daemon_stop.stop_and_verify();
    let recorded_argv = std::fs::read_to_string(&argv_log).unwrap_or_default();
    let recorded_env = std::fs::read_to_string(&env_log).unwrap_or_default();
    std::fs::write(
        &log_path,
        format!(
            "launcher={}\npath={path_label}\nstatus={:?}\npassthrough={passthrough:?}\n\
             argv.log:\n{recorded_argv}\nenv.log:\n{recorded_env}\nstdout:\n{}\nstderr:\n{}\n",
            agent.launcher,
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ),
    )?;

    assert!(
        output.status.success(),
        "ah {} ({path_label}) failed with exit code {:?}; {}",
        agent.launcher,
        output.status.code(),
        log_failure_hint(&log_path)
    );
    // `fake_agent_cli` writes one argument per line, so an argument that the
    // launch split or joined shows up as a different sequence of lines.
    let argv: Vec<&str> = recorded_argv.lines().collect();
    assert!(
        argv.windows(passthrough.len()).any(|window| window == passthrough.as_slice()),
        "ah {} ({path_label}): the arguments after `--` must reach the agent's argv \
         verbatim, contiguous and in order; {}",
        agent.launcher,
        log_failure_hint(&log_path)
    );
    assert!(
        !recorded_env.is_empty() && !recorded_env.contains("from-passthrough"),
        "ah {} ({path_label}): a KEY=VALUE token after `--` must not become an environment \
         variable of the agent; {}",
        agent.launcher,
        log_failure_hint(&log_path)
    );
    if let Err(leak) = daemon_leak {
        panic!(
            "ah {} ({path_label}) left its local daemon behind:\n{leak}",
            agent.launcher
        );
    }
    Ok(())
}

/// HL2: `ah <agent> … -- <args>` hands the agent its arguments verbatim and in
/// order, for all seven agents of the host-home composition, on both the
/// recorded path (the launcher re-execs itself under the recorder) and the
/// `--no-record` path.
///
/// Fails on the pre-HL2 code for every agent and both paths: nothing after
/// `--` reached the agent's argv, and the `KEY=VALUE` token reached its
/// environment instead.
#[tokio::test]
async fn launcher_forwards_passthrough_args_verbatim() -> Result<()> {
    let ah_bin = require_ah_bin();
    // Built by the nextest setup script, so every recipe (the focused one
    // included) runs the current `fake_agent_cli`.
    let fake_agent_cli = ah_test_paths::require_workspace_binary("fake_agent_cli");
    for agent in PASSTHROUGH_AGENTS {
        for record in [true, false] {
            run_passthrough_launch(&ah_bin, &fake_agent_cli, agent, record).await?;
        }
    }
    Ok(())
}
